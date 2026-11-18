//! The private store of captured request text: deduplicated parts and, per request, the lists of
//! part hashes that make up its system prompt, tools, messages and answer. It is a file of its
//! own so `huddle.db` never holds text and forgetting the text deletes one file.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

use crate::error::HistoryError;
use crate::history::{from_db, to_db};
use huddle_config::files::{PRIVATE_DIR_MODE, PRIVATE_FILE_MODE, create_dir};

const STEPS: &[&str] = &[CREATE_V1];
const VERSION: i64 = STEPS.len() as i64;
const HASH_LEN: usize = 32;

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

/// The content hash of one part.
pub type Hash = [u8; HASH_LEN];

/// Where the text store lives under the state folder.
pub fn text_path(state_dir: &Path) -> PathBuf {
    state_dir.join("text").join("text.db")
}

/// One request's text: the hash lists and the bodies of the parts the store may not hold yet.
/// A body is stored as given; hashing and compression belong to the caller.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredText {
    pub capture: u64,
    pub at_ms: u64,
    pub system: Vec<Hash>,
    pub tools: Vec<Hash>,
    pub messages: Vec<Hash>,
    pub answer: Vec<Hash>,
    pub flags: u8,
    pub parts: Vec<(Hash, Vec<u8>)>,
}

/// One request's text with every hash resolved to its stored body.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FetchedText {
    pub at_ms: u64,
    pub system: Vec<Vec<u8>>,
    pub tools: Vec<Vec<u8>>,
    pub messages: Vec<Vec<u8>>,
    pub answer: Vec<Vec<u8>>,
    pub flags: u8,
}

/// The captured request text in one SQLite file.
pub struct TextStore {
    conn: Connection,
}

impl TextStore {
    /// Opens the file, creating its folder (mode 0700), the file (mode 0600) and the schema when
    /// missing. The file never exists with a wider mode, and the folder keeps 0700 whatever the
    /// parent's mode is.
    pub fn open(path: &Path) -> Result<TextStore, HistoryError> {
        if let Some(parent) = path.parent() {
            create_dir(parent, PRIVATE_DIR_MODE)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(PRIVATE_FILE_MODE)
            .open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        migrate(&conn)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "journal_size_limit", 4_194_304)?;
        Ok(TextStore { conn })
    }

    /// Opens an existing file for reading only. A missing file is an error and nothing is created.
    pub fn open_read(path: &Path) -> Result<TextStore, HistoryError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(TextStore { conn })
    }

    /// Stores one request's text in one transaction: new parts first, then the last-seen time of
    /// every part it references, then its row.
    pub fn put(&mut self, text: &StoredText) -> Result<(), HistoryError> {
        let tx = self.conn.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO parts (hash, body, raw_len, last_seen_ms)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (hash, body) in &text.parts {
                insert.execute(params![
                    hash.as_slice(),
                    body,
                    to_db(body.len() as u64),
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
                "INSERT OR REPLACE INTO texts (capture, at_ms, system, tools, messages, answer, flags)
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
        let row = self
            .conn
            .query_row(
                "SELECT at_ms, system, tools, messages, answer, flags FROM texts WHERE capture = ?1",
                [to_db(capture)],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((at_ms, system, tools, messages, answer, flags)) = row else {
            return Ok(None);
        };
        let mut body = self
            .conn
            .prepare("SELECT body FROM parts WHERE hash = ?1")?;
        let mut resolve = |blob: &[u8]| -> Result<Vec<Vec<u8>>, HistoryError> {
            blob.as_chunks::<HASH_LEN>()
                .0
                .iter()
                .map(|hash| Ok(body.query_row([hash.as_slice()], |r| r.get::<_, Vec<u8>>(0))?))
                .collect()
        };
        Ok(Some(FetchedText {
            at_ms: from_db(at_ms),
            system: resolve(&system)?,
            tools: resolve(&tools)?,
            messages: resolve(&messages)?,
            answer: resolve(&answer)?,
            flags: u8::try_from(flags).unwrap_or(0),
        }))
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
