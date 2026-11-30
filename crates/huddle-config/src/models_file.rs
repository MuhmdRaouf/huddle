//! models.toml: the models the user chooses to show in Claude Code, one list per provider.
//! A provider with no key has no choice yet, which is not the same as an empty list (the user
//! unticked every model). It is a file of its own so the router's 2 s reload of providers.toml
//! never sees it. Every write is locked and atomic, and every key and comment the user added to
//! the file survives it.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use toml_edit::{Array, DocumentMut, Item, Table, TableLike};

use crate::atomic::write_atomic;
use crate::files::{DIR_MODE, FILE_MODE};

/// The file's name inside the config dir.
pub const MODELS_FILE: &str = "models.toml";
/// The file the lock is taken on: the write replaces models.toml's inode, so a lock on it would
/// not survive the rename.
pub const LOCK_FILE: &str = "models.toml.lock";
/// The table that holds one list of model ids per provider id.
const CHOSEN: &str = "chosen";
/// The longest model or provider id, in bytes.
pub const MAX_ID_BYTES: usize = 128;

/// What a new models.toml starts from. `forget` removes the file when only this is left.
const NEW_FILE: &str = "\
# The models huddle shows in Claude Code, per provider. The dashboard's provider page ticks them.
[chosen]
";

/// How long a write waits for the lock. The critical section is a read-modify-write of a short
/// file, so a longer wait hides a stuck writer.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The pause between lock tries.
const LOCK_RETRY: Duration = Duration::from_millis(50);

/// What reading or writing models.toml can refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsFileError {
    /// Any read error other than a missing file: `<file>: <message>`.
    Read { file: String, message: String },
    /// Malformed or wrong-shape file: `<file>: not valid models.toml (<detail>)`.
    Invalid { file: String, detail: String },
    /// A provider id that is not 1 to 128 bytes of printable ASCII with no space.
    BadProvider { id: String },
    /// A model id that is not 1 to 128 bytes of printable ASCII with no space.
    BadModelId { id: String },
    /// The lock is held past the 5 s wait: `<file>: lock held past 5 s`.
    Locked { file: String },
    /// Writing or removing the file failed: `<file>: <message>`.
    Write { file: String, message: String },
}

impl fmt::Display for ModelsFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelsFileError::Read { file, message } => write!(f, "{file}: {message}"),
            ModelsFileError::Invalid { file, detail } => {
                write!(f, "{file}: not valid models.toml ({detail})")
            }
            ModelsFileError::BadProvider { id } => write!(
                f,
                "provider id {id:?} is not 1 to {MAX_ID_BYTES} bytes of printable ASCII with no space"
            ),
            ModelsFileError::BadModelId { id } => write!(
                f,
                "model id {id:?} is not 1 to {MAX_ID_BYTES} bytes of printable ASCII with no space"
            ),
            ModelsFileError::Locked { file } => write!(f, "{file}: lock held past 5 s"),
            ModelsFileError::Write { file, message } => write!(f, "{file}: {message}"),
        }
    }
}

impl std::error::Error for ModelsFileError {}

/// `<config_dir>/models.toml`.
pub fn models_path(dir: &Path) -> PathBuf {
    dir.join(MODELS_FILE)
}

/// The models chosen for `provider`, in the order stored, repeats dropped. `None` when the file
/// or the provider's key is missing: no choice yet.
pub fn chosen(dir: &Path, provider: &str) -> Result<Option<Vec<String>>, ModelsFileError> {
    let path = models_path(dir);
    let file = path.display().to_string();
    let text = match fs::read(&path) {
        Ok(raw) => String::from_utf8_lossy(&raw).into_owned(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ModelsFileError::Read {
                file,
                message: err.to_string(),
            });
        }
    };
    let doc = parse(&text, &file)?;
    match chosen_table(&doc, &file)? {
        None => Ok(None),
        Some(table) => match table.get(provider) {
            None => Ok(None),
            Some(item) => list_of(item, provider, &file).map(|ids| Some(dedup(&ids))),
        },
    }
}

/// Stores `ids` as the models chosen for `provider`, in the order given, repeats dropped. Every
/// id is checked before anything is read or written. No write, and no mtime change, when the
/// stored list is already that.
pub fn set_chosen(dir: &Path, provider: &str, ids: &[String]) -> Result<(), ModelsFileError> {
    check_id(provider).map_err(|id| ModelsFileError::BadProvider { id })?;
    for id in ids {
        check_id(id).map_err(|id| ModelsFileError::BadModelId { id })?;
    }
    let wanted = dedup(ids);
    edit(dir, |doc, file| {
        let table = chosen_table_mut(doc, file)?;
        if let Some(item) = table.get(provider)
            && list_of(item, provider, file)? == wanted
        {
            return Ok(Edit::Unchanged);
        }
        let mut array: Array = wanted.iter().map(String::as_str).collect();
        array.fmt();
        table.insert(provider, toml_edit::value(array));
        Ok(Edit::Write)
    })
}

/// Stores `ids` as [`set_chosen`] would, only when `provider` has no entry yet; true when it
/// wrote. The entry is looked for under the same lock as the write, so a pick saved after the
/// caller's read is never overwritten.
pub fn set_chosen_if_absent(
    dir: &Path,
    provider: &str,
    ids: &[String],
) -> Result<bool, ModelsFileError> {
    check_id(provider).map_err(|id| ModelsFileError::BadProvider { id })?;
    for id in ids {
        check_id(id).map_err(|id| ModelsFileError::BadModelId { id })?;
    }
    let wanted = dedup(ids);
    let mut wrote = false;
    edit(dir, |doc, file| {
        let table = chosen_table_mut(doc, file)?;
        if table.contains_key(provider) {
            return Ok(Edit::Unchanged);
        }
        let mut array: Array = wanted.iter().map(String::as_str).collect();
        array.fmt();
        table.insert(provider, toml_edit::value(array));
        wrote = true;
        Ok(Edit::Write)
    })?;
    Ok(wrote)
}

/// Drops `provider`'s key. The file is removed when nothing is left in it that huddle did not
/// write; a missing file or key is no change.
pub fn forget(dir: &Path, provider: &str) -> Result<(), ModelsFileError> {
    if !models_path(dir).exists() {
        return Ok(());
    }
    edit(dir, |doc, file| {
        let table = chosen_table_mut(doc, file)?;
        if table.remove(provider).is_none() {
            return Ok(Edit::Unchanged);
        }
        if doc.to_string() == NEW_FILE {
            return Ok(Edit::Remove);
        }
        Ok(Edit::Write)
    })
}

/// What an edit of the parsed file asks for.
enum Edit {
    Unchanged,
    Write,
    Remove,
}

/// Runs `change` on the current file under the lock, then writes it atomically or removes it.
fn edit(
    dir: &Path,
    change: impl FnOnce(&mut DocumentMut, &str) -> Result<Edit, ModelsFileError>,
) -> Result<(), ModelsFileError> {
    let path = models_path(dir);
    let lock_path = dir.join(LOCK_FILE);
    let file = path.display().to_string();
    let lock_text = lock_path.display().to_string();
    let write_error = |file: &str, err: io::Error| ModelsFileError::Write {
        file: file.to_string(),
        message: err.to_string(),
    };

    crate::files::create_dir(dir, DIR_MODE).map_err(|err| write_error(&file, err))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|err| write_error(&lock_text, err))?;
    take_lock(&lock, &lock_text, LOCK_WAIT)?;

    let text = match fs::read(&path) {
        Ok(raw) => String::from_utf8_lossy(&raw).into_owned(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => NEW_FILE.to_string(),
        Err(err) => {
            return Err(ModelsFileError::Read {
                file,
                message: err.to_string(),
            });
        }
    };
    let mut doc = parse(&text, &file)?;
    match change(&mut doc, &file)? {
        Edit::Unchanged => Ok(()),
        Edit::Write => write_atomic(&path, doc.to_string().as_bytes(), FILE_MODE)
            .map_err(|err| write_error(&file, err)),
        Edit::Remove => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(write_error(&file, err)),
        },
    }
}

fn parse(text: &str, file: &str) -> Result<DocumentMut, ModelsFileError> {
    text.parse::<DocumentMut>()
        .map_err(|err| ModelsFileError::Invalid {
            file: file.to_string(),
            detail: err.message().to_string(),
        })
}

fn not_a_table(file: &str) -> ModelsFileError {
    ModelsFileError::Invalid {
        file: file.to_string(),
        detail: format!("{CHOSEN} is not a table"),
    }
}

fn chosen_table<'a>(
    doc: &'a DocumentMut,
    file: &str,
) -> Result<Option<&'a dyn TableLike>, ModelsFileError> {
    match doc.get(CHOSEN) {
        None => Ok(None),
        Some(item) => item
            .as_table_like()
            .map(Some)
            .ok_or_else(|| not_a_table(file)),
    }
}

/// The `[chosen]` table, added when the file has none.
fn chosen_table_mut<'a>(
    doc: &'a mut DocumentMut,
    file: &str,
) -> Result<&'a mut dyn TableLike, ModelsFileError> {
    doc.entry(CHOSEN)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| not_a_table(file))
}

/// One provider's list, refusing a value that is not a list of strings.
fn list_of(item: &Item, provider: &str, file: &str) -> Result<Vec<String>, ModelsFileError> {
    let wrong = || ModelsFileError::Invalid {
        file: file.to_string(),
        detail: format!("{CHOSEN}.{provider} is not a list of model ids"),
    };
    item.as_array()
        .ok_or_else(wrong)?
        .iter()
        .map(|value| value.as_str().map(str::to_string).ok_or_else(wrong))
        .collect()
}

/// `ids` in their first-seen order, each once.
fn dedup(ids: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        if !kept.contains(id) {
            kept.push(id.clone());
        }
    }
    kept
}

/// An id is 1 to 128 bytes of printable ASCII with no space; the refused id comes back.
fn check_id(id: &str) -> Result<(), String> {
    let fits = (1..=MAX_ID_BYTES).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic());
    if fits { Ok(()) } else { Err(id.to_string()) }
}

/// Takes the file lock, waiting up to `wait` in 50 ms steps. The lock dies with the `File`, so
/// the caller keeps it in scope for the whole critical section.
fn take_lock(file: &fs::File, lock_text: &str, wait: Duration) -> Result<(), ModelsFileError> {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(ModelsFileError::Locked {
                        file: lock_text.to_string(),
                    });
                }
                thread::sleep(LOCK_RETRY);
            }
            Err(fs::TryLockError::Error(err)) => {
                return Err(ModelsFileError::Write {
                    file: lock_text.to_string(),
                    message: err.to_string(),
                });
            }
        }
    }
}
