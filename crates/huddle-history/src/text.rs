//! The private store of captured request text: deduplicated parts and, per request, the lists of
//! part hashes that make up its system prompt, tools, messages and answer. It is a file of its
//! own so `huddle.db` never holds text and forgetting the text deletes one file.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
    params_from_iter,
};

use crate::error::HistoryError;
use crate::history::{from_db, to_db};
use huddle_config::files::{PRIVATE_DIR_MODE, PRIVATE_FILE_MODE, create_dir};

const STEPS: &[&str] = &[CREATE_V1, ADD_Z];
const VERSION: i64 = STEPS.len() as i64;
const HASH_LEN: usize = 32;
/// Hashes per `IN` query, well under SQLite's limit on bound variables.
const PARTS_PER_QUERY: usize = 500;

const CREATE_V1: &str = "
CREATE TABLE parts (
    hash BLOB PRIMARY KEY,
    body BLOB NOT NULL,
    raw_len INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE texts (
    capture INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    system BLOB NOT NULL,
    tools BLOB NOT NULL,
    messages BLOB NOT NULL,
    answer BLOB NOT NULL,
    flags INTEGER NOT NULL
);";

const ADD_Z: &str = "ALTER TABLE parts ADD COLUMN z INTEGER NOT NULL DEFAULT 0;";

/// The content hash of one part.
pub type Hash = [u8; HASH_LEN];

/// Where the text store lives under the state folder.
pub fn text_path(state_dir: &Path) -> PathBuf {
    state_dir.join("text").join("text.db")
}

/// One part as the store keeps it: the bytes as given, whether they are zlib-compressed (`z`),
/// and the length of the plain text (`raw_len`). Hashing and compression belong to the caller.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredPart {
    pub body: Vec<u8>,
    pub z: bool,
    pub raw_len: u64,
}

impl StoredPart {
    /// A part stored as it is.
    pub fn plain(body: Vec<u8>) -> StoredPart {
        let raw_len = body.len() as u64;
        StoredPart {
            body,
            z: false,
            raw_len,
        }
    }
}

/// One request's text: the hash lists and the parts the store may not hold yet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredText {
    pub capture: u64,
    pub at_ms: u64,
    pub system: Vec<Hash>,
    pub tools: Vec<Hash>,
    pub messages: Vec<Hash>,
    pub answer: Vec<Hash>,
    pub flags: u8,
    pub parts: Vec<(Hash, StoredPart)>,
}

/// One request's text with every hash resolved to its stored part.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FetchedText {
    pub at_ms: u64,
    pub system: Vec<StoredPart>,
    pub tools: Vec<StoredPart>,
    pub messages: Vec<StoredPart>,
    pub answer: Vec<StoredPart>,
    pub flags: u8,
}

/// One part cut to a read's budget: the plain bytes kept and the part's full plain length. An
/// `unreadable` part is a compressed one that did not unpack: it keeps no bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BoundedPart {
    pub bytes: Vec<u8>,
    pub len: u64,
    pub unreadable: bool,
}

/// Unpacks the plain text of a compressed part: the stored bytes, the plain length and the most
/// plain bytes wanted. None when the part is corrupt.
pub type Unpack<'a> = &'a dyn Fn(&[u8], u64, usize) -> Option<Vec<u8>>;

impl BoundedPart {
    /// True when the part is longer than the bytes kept.
    pub fn cut(&self) -> bool {
        (self.bytes.len() as u64) < self.len
    }
}

/// One request's text read within a byte budget (`TextStore::get_bounded`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BoundedText {
    pub at_ms: u64,
    pub system: Vec<BoundedPart>,
    pub tools: Vec<BoundedPart>,
    pub messages: Vec<BoundedPart>,
    pub answer: Vec<BoundedPart>,
    pub flags: u8,
}

/// The hash lists of one `texts` row, as stored.
struct TextRow {
    at_ms: i64,
    system: Vec<u8>,
    tools: Vec<u8>,
    messages: Vec<u8>,
    answer: Vec<u8>,
    flags: i64,
}

/// What one prune removed. `bytes_freed` is how much the file shrank; `orphan_scans` is how
/// many times the prune read every text's hash lists to find the parts no text uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PruneReport {
    pub texts: usize,
    pub parts: usize,
    pub bytes_freed: u64,
    pub orphan_scans: usize,
}

/// How many of the oldest texts one step of the size cap deletes.
const SIZE_STEP: i64 = 500;

/// The captured request text in one SQLite file.
pub struct TextStore {
    conn: Connection,
}

impl TextStore {
    /// Opens the file, creating its folder (mode 0700), the file (mode 0600) and the schema when
    /// missing. The file never exists with a wider mode, and the folder keeps 0700 whatever the
    /// parent's mode is. A symlink in place of the file is an error: nothing behind it is
    /// created, changed or read. Deleted rows are overwritten (`secure_delete`).
    pub fn open(path: &Path) -> Result<TextStore, HistoryError> {
        if let Some(parent) = path.parent() {
            refuse_symlink(parent)?;
            create_dir(parent, PRIVATE_DIR_MODE)?;
            refuse_symlink(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
        refuse_symlink(path)?;
        // `create_new` never follows a link, so nothing is created behind one swapped in after
        // the check; an existing file is opened without `create`, then checked.
        let file = match OpenOptions::new()
            .create_new(true)
            .append(true)
            .mode(PRIVATE_FILE_MODE)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                OpenOptions::new().append(true).open(path)?
            }
            Err(error) => return Err(error.into()),
        };
        refuse_swapped(&file, path)?;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        Self::connect(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    }

    /// Like `open`, but never creates the folder or the file: a missing file is an `Io` error of
    /// kind `NotFound`, also when it goes away while this runs. A symlink in its place is an error.
    pub fn open_existing(path: &Path) -> Result<TextStore, HistoryError> {
        refuse_linked_path(path)?;
        let file = OpenOptions::new().append(true).open(path)?;
        refuse_swapped(&file, path)?;
        Self::connect(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    }

    /// Opens the connection and brings the file to the current schema and settings.
    fn connect(path: &Path, flags: OpenFlags) -> Result<TextStore, HistoryError> {
        let conn = Connection::open_with_flags(resolved(path)?, flags)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        migrate(&conn)?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "journal_size_limit", 4_194_304)?;
        Ok(TextStore { conn })
    }

    /// Opens an existing file for reading only. A missing file or a symlink in its place is an
    /// error and nothing is created.
    pub fn open_read(path: &Path) -> Result<TextStore, HistoryError> {
        refuse_linked_path(path)?;
        refuse_swapped(&File::open(path)?, path)?;
        let conn = Connection::open_with_flags(
            resolved(path)?,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(TextStore { conn })
    }

    /// Stores one request's text in one transaction: new parts first, then the last-seen time of
    /// every part it references, then its row. A capture id that already has a row is refused and
    /// nothing is written, so two requests never share a row.
    pub fn put(&mut self, text: &StoredText) -> Result<(), HistoryError> {
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO parts (hash, body, z, raw_len, last_seen_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (hash, part) in &text.parts {
                insert.execute(params![
                    hash.as_slice(),
                    part.body,
                    part.z,
                    to_db(part.raw_len),
                    to_db(text.at_ms)
                ])?;
            }
            let mut touch = tx.prepare("UPDATE parts SET last_seen_ms = ?2 WHERE hash = ?1")?;
            let referenced: HashSet<&Hash> =
                [&text.system, &text.tools, &text.messages, &text.answer]
                    .into_iter()
                    .flatten()
                    .collect();
            for hash in referenced {
                let touched = touch.execute(params![hash.as_slice(), to_db(text.at_ms)])?;
                if touched != 1 {
                    // A reference to a part the store does not hold would never read back.
                    return Err(rusqlite::Error::StatementChangedRows(touched).into());
                }
            }
            tx.execute(
                "INSERT INTO texts (capture, at_ms, system, tools, messages, answer, flags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    to_db(text.capture),
                    to_db(text.at_ms),
                    join(&text.system),
                    join(&text.tools),
                    join(&text.messages),
                    join(&text.answer),
                    i64::from(text.flags),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// One request's text with its parts resolved, or None when nothing is stored for it. A hash
    /// whose part is gone is an error.
    pub fn get(&self, capture: u64) -> Result<Option<FetchedText>, HistoryError> {
        let Some(row) = self.text_row(capture)? else {
            return Ok(None);
        };
        let wanted: HashSet<Hash> = [&row.system, &row.tools, &row.messages, &row.answer]
            .into_iter()
            .flat_map(|blob| blob.as_chunks::<HASH_LEN>().0.iter().copied())
            .collect();
        let parts = self.parts_of(wanted.into_iter().collect())?;
        let resolve = |blob: &[u8]| -> Result<Vec<StoredPart>, HistoryError> {
            blob.as_chunks::<HASH_LEN>()
                .0
                .iter()
                .map(|hash| {
                    parts
                        .get(hash)
                        .cloned()
                        .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows.into())
                })
                .collect()
        };
        Ok(Some(FetchedText {
            at_ms: from_db(row.at_ms),
            system: resolve(&row.system)?,
            tools: resolve(&row.tools)?,
            messages: resolve(&row.messages)?,
            answer: resolve(&row.answer)?,
            flags: u8::try_from(row.flags).unwrap_or(0),
        }))
    }

    /// The stored parts of `hashes`, read with one `IN` query per `PARTS_PER_QUERY` hashes.
    fn parts_of(&self, hashes: Vec<Hash>) -> Result<HashMap<Hash, StoredPart>, HistoryError> {
        let mut found = HashMap::with_capacity(hashes.len());
        for chunk in hashes.chunks(PARTS_PER_QUERY) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = self.conn.prepare(&format!(
                "SELECT hash, body, z, raw_len FROM parts WHERE hash IN ({marks})"
            ))?;
            let mut rows = stmt.query(params_from_iter(chunk.iter().map(|h| h.as_slice())))?;
            while let Some(r) = rows.next()? {
                let hash: Vec<u8> = r.get(0)?;
                if let Ok(hash) = Hash::try_from(hash.as_slice()) {
                    found.insert(
                        hash,
                        StoredPart {
                            body: r.get(1)?,
                            z: r.get(2)?,
                            raw_len: from_db(r.get(3)?),
                        },
                    );
                }
            }
        }
        Ok(found)
    }

    /// Like `get`, but the plain text is cut to a budget: no part keeps more than `per_part` bytes
    /// and the whole text no more than `total`. Parts are taken in the order system, tools,
    /// messages, answer, and a part past the budget is returned empty with its full length. A cut
    /// part ends on a UTF-8 boundary. A plain part is cut in SQL with `substr`; a compressed part
    /// is read up to twice the budget plus 1 KiB (a deflate stream of the first bytes) and `unpack`
    /// inflates only the bytes kept.
    pub fn get_bounded(
        &self,
        capture: u64,
        per_part: usize,
        total: usize,
        unpack: Unpack<'_>,
    ) -> Result<Option<BoundedText>, HistoryError> {
        let Some(row) = self.text_row(capture)? else {
            return Ok(None);
        };
        let mut body = self.conn.prepare(
            "SELECT z, raw_len,
                    CASE WHEN z = 0 THEN substr(body, 1, ?2)
                         WHEN ?2 = 0 THEN x''
                         ELSE substr(body, 1, 2 * ?2 + 1024) END
             FROM parts WHERE hash = ?1",
        )?;
        let mut left = total;
        let mut resolve = |blob: &[u8]| -> Result<Vec<BoundedPart>, HistoryError> {
            blob.as_chunks::<HASH_LEN>()
                .0
                .iter()
                .map(|hash| {
                    let take = per_part.min(left);
                    let (z, len, stored) =
                        body.query_row(params![hash.as_slice(), to_db(take as u64)], |r| {
                            Ok((
                                r.get::<_, bool>(0)?,
                                from_db(r.get(1)?),
                                r.get::<_, Vec<u8>>(2)?,
                            ))
                        })?;
                    let mut part = BoundedPart {
                        bytes: stored,
                        len,
                        unreadable: false,
                    };
                    if z {
                        match (take, unpack(&part.bytes, len, take)) {
                            (0, _) => part.bytes.clear(),
                            (_, Some(plain)) => part.bytes = plain,
                            (_, None) => {
                                part.bytes.clear();
                                part.unreadable = true;
                            }
                        }
                    }
                    if (part.bytes.len() as u64) < part.len {
                        trim_to_char_boundary(&mut part.bytes);
                    }
                    left = left.saturating_sub(part.bytes.len());
                    Ok(part)
                })
                .collect()
        };
        Ok(Some(BoundedText {
            at_ms: from_db(row.at_ms),
            system: resolve(&row.system)?,
            tools: resolve(&row.tools)?,
            messages: resolve(&row.messages)?,
            answer: resolve(&row.answer)?,
            flags: u8::try_from(row.flags).unwrap_or(0),
        }))
    }

    /// Deletes the store under `state_dir`: the stored text is deleted and overwritten, the WAL is
    /// truncated, then `text.db`, `text.db-wal` and `text.db-shm` are unlinked. Returns the bytes
    /// the three files held. A missing store is `Ok(0)`: nothing is created, and a symlinked
    /// file is unlinked without being followed. A symlinked folder is an error.
    pub fn forget(state_dir: &Path) -> Result<u64, HistoryError> {
        let db = text_path(state_dir);
        if db.parent().is_some_and(is_symlink) {
            return Err(symlink_error());
        }
        let files = [side(&db, "-wal"), side(&db, "-shm"), db.clone()];
        let freed = files.iter().map(|file| regular_len(file)).sum();
        // The overwrite is best effort: a file that cannot be opened is still deleted.
        let _ = wipe(&db);
        for file in &files {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(freed)
    }

    /// The `texts` row of one request: its time, flags and the four hash lists.
    fn text_row(&self, capture: u64) -> Result<Option<TextRow>, HistoryError> {
        Ok(self
            .conn
            .query_row(
                "SELECT at_ms, system, tools, messages, answer, flags FROM texts WHERE capture = ?1",
                [to_db(capture)],
                |r| {
                    Ok(TextRow {
                        at_ms: r.get(0)?,
                        system: r.get(1)?,
                        tools: r.get(2)?,
                        messages: r.get(3)?,
                        answer: r.get(4)?,
                        flags: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Deletes the texts older than `cutoff_ms` with every part no remaining text references,
    /// clears the parts of a store that holds no text, then deletes the oldest texts (with the
    /// parts they leave unused) until the data fits `max_bytes`. Each text delete and its orphan
    /// scan are one transaction, so a failed scan also undoes the delete and the next prune
    /// does both again: no part outlives the texts that used it. Only a delete that removed a
    /// text is followed by the scan, since `put` never leaves a part unreferenced. The freed
    /// pages go back to the disk at the end.
    pub fn prune(&mut self, cutoff_ms: i64, max_bytes: u64) -> Result<PruneReport, HistoryError> {
        let start = self.used_bytes()?;
        let mut report = PruneReport::default();
        self.delete_texts(
            "DELETE FROM texts WHERE at_ms < ?1",
            params![cutoff_ms],
            &mut report,
        )?;
        // The check and the delete share one immediate transaction, so no `put` comes between
        // them; with texts present this is one index step, not a walk over `parts`.
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let empty: bool =
            tx.query_row("SELECT NOT EXISTS (SELECT 1 FROM texts)", [], |r| r.get(0))?;
        if empty {
            report.parts += tx.execute("DELETE FROM parts", [])?;
        }
        tx.commit()?;
        while self.used_bytes()? > max_bytes {
            // The parts hold the bytes: each step frees its orphans before the size is read again.
            let step = self.delete_texts(
                "DELETE FROM texts WHERE capture IN
                 (SELECT capture FROM texts ORDER BY at_ms, capture LIMIT ?1)",
                params![SIZE_STEP],
                &mut report,
            )?;
            if step == 0 {
                break;
            }
        }
        // Each freed page is one step of the pragma, so the rows are drained to free them all.
        let mut vacuum = self.conn.prepare("PRAGMA incremental_vacuum")?;
        let mut steps = vacuum.query([])?;
        while steps.next()?.is_some() {}
        drop(steps);
        drop(vacuum);
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        report.bytes_freed = start.saturating_sub(self.used_bytes()?);
        Ok(report)
    }

    /// The bytes the data pages occupy, free pages not counted.
    fn used_bytes(&self) -> Result<u64, HistoryError> {
        let pages = |pragma: &str| -> Result<u64, HistoryError> {
            let n: i64 = self.conn.query_row(pragma, [], |r| r.get(0))?;
            Ok(from_db(n))
        };
        let in_use = pages("PRAGMA page_count")?.saturating_sub(pages("PRAGMA freelist_count")?);
        Ok(in_use * pages("PRAGMA page_size")?)
    }

    /// Deletes every part no text uses, in one immediate transaction; answers how many went.
    /// The router runs it once at start, so parts an older build left unused do not wait for a
    /// text to expire.
    pub fn delete_unused_parts(&mut self) -> Result<usize, HistoryError> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let deleted = delete_orphans(&tx)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Deletes the texts `sql` selects and, when it removed any, the parts they leave unused,
    /// in one transaction; adds both counts to `report` and answers the texts deleted.
    fn delete_texts(
        &mut self,
        sql: &str,
        args: impl rusqlite::Params,
        report: &mut PruneReport,
    ) -> Result<usize, HistoryError> {
        let tx = self.conn.transaction()?;
        let deleted = tx.execute(sql, args)?;
        let parts = if deleted > 0 { delete_orphans(&tx)? } else { 0 };
        tx.commit()?;
        report.texts += deleted;
        if deleted > 0 {
            report.parts += parts;
            report.orphan_scans += 1;
        }
        Ok(deleted)
    }
}

/// Deletes, inside `tx`, the parts no text lists in any of its four hash lists.
fn delete_orphans(tx: &rusqlite::Transaction<'_>) -> Result<usize, HistoryError> {
    let mut used: HashSet<Hash> = HashSet::new();
    {
        let mut lists = tx.prepare("SELECT system, tools, messages, answer FROM texts")?;
        let mut rows = lists.query([])?;
        while let Some(row) = rows.next()? {
            for column in 0..4 {
                let blob: Vec<u8> = row.get(column)?;
                used.extend(blob.as_chunks::<HASH_LEN>().0.iter().copied());
            }
        }
    }
    let mut orphans: Vec<Vec<u8>> = Vec::new();
    {
        let mut parts = tx.prepare("SELECT hash FROM parts")?;
        let mut rows = parts.query([])?;
        while let Some(row) = rows.next()? {
            let hash: Vec<u8> = row.get(0)?;
            let referenced = <Hash>::try_from(hash.as_slice()).is_ok_and(|h| used.contains(&h));
            if !referenced {
                orphans.push(hash);
            }
        }
    }
    {
        let mut delete = tx.prepare("DELETE FROM parts WHERE hash = ?1")?;
        for hash in &orphans {
            delete.execute([hash.as_slice()])?;
        }
    }
    Ok(orphans.len())
}

/// Fails when `path` is a symlink.
fn refuse_symlink(path: &Path) -> Result<(), HistoryError> {
    if is_symlink(path) {
        return Err(symlink_error());
    }
    Ok(())
}

/// Fails when `path` or its folder is a symlink.
fn refuse_linked_path(path: &Path) -> Result<(), HistoryError> {
    if let Some(parent) = path.parent() {
        refuse_symlink(parent)?;
    }
    refuse_symlink(path)
}

/// `path` with its folder resolved, so SQLite's `NOFOLLOW` (which rejects a link anywhere in the
/// path it is given) judges only the file itself. The folder was already checked not to be a link
/// itself; links above it, such as `/var` on macOS, are the user's own layout.
fn resolved(path: &Path) -> Result<PathBuf, HistoryError> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(fs::canonicalize(parent)?.join(name)),
        _ => Ok(path.to_path_buf()),
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Fails when `path` is no longer the file that was opened: a symlink put there since the check.
fn refuse_swapped(file: &File, path: &Path) -> Result<(), HistoryError> {
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if named.file_type().is_symlink() || (opened.dev(), opened.ino()) != (named.dev(), named.ino())
    {
        return Err(symlink_error());
    }
    Ok(())
}

fn symlink_error() -> HistoryError {
    HistoryError::Io(io::Error::new(
        io::ErrorKind::InvalidInput,
        "the text store is a symlink",
    ))
}

/// The size of a regular file, 0 for anything else or a missing path.
fn regular_len(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file())
        .map_or(0, |meta| meta.len())
}

fn side(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Deletes every row with `secure_delete` on and folds the WAL into the file and truncates it, so
/// no stored text is left in the pages or the log. Never creates the file and never follows a
/// symlink. A path that is not a regular file is left alone.
fn wipe(db: &Path) -> Result<(), HistoryError> {
    if !fs::symlink_metadata(db).is_ok_and(|meta| meta.is_file()) {
        return Ok(());
    }
    let conn = Connection::open_with_flags(
        resolved(db)?,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.execute_batch("DELETE FROM texts; DELETE FROM parts;")?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

/// Drops a trailing, incomplete UTF-8 sequence left by a cut. Bytes that are not UTF-8 anywhere
/// else stay as they are.
fn trim_to_char_boundary(bytes: &mut Vec<u8>) {
    if let Err(e) = std::str::from_utf8(bytes)
        && e.error_len().is_none()
    {
        bytes.truncate(e.valid_up_to());
    }
}

fn join(hashes: &[Hash]) -> Vec<u8> {
    hashes.concat()
}

/// Creates the schema on a new file and refuses one written by a newer huddle. The steps and the
/// version stamp run in one transaction, so a crash or a second process never sees a half-made
/// schema. The vacuum mode is set before the first table exists: it only marks an empty file and
/// cannot change afterwards without a rebuild.
fn migrate(conn: &Connection) -> Result<(), HistoryError> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current == VERSION {
        return Ok(());
    }
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let found: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if found > VERSION {
        return Err(HistoryError::SchemaTooNew {
            found,
            supported: VERSION,
        });
    }
    for step in &STEPS[usize::try_from(found).unwrap_or(0)..] {
        tx.execute_batch(step)?;
    }
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
