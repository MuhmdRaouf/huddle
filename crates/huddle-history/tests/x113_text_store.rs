use std::fs;
use std::os::unix::fs::PermissionsExt;

use huddle_history::{Hash, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

fn hash(byte: u8) -> Hash {
    [byte; 32]
}

fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

fn sample() -> StoredText {
    StoredText {
        capture: 7,
        at_ms: 1_000,
        system: vec![hash(1)],
        tools: vec![hash(2)],
        messages: vec![hash(3), hash(4), hash(3)],
        answer: vec![hash(5)],
        flags: 3,
        parts: vec![
            (hash(1), StoredPart::plain(b"system".to_vec())),
            (hash(2), StoredPart::plain(b"tools".to_vec())),
            (hash(3), StoredPart::plain(b"hello".to_vec())),
            (hash(4), StoredPart::plain(b"world".to_vec())),
            (hash(5), StoredPart::plain(b"answer".to_vec())),
        ],
    }
}

#[test]
fn x113_open_makes_a_0700_folder_and_a_0600_file() {
    let home = TempHome::new();
    let path = text_path(home.root());
    drop(TextStore::open(&path).expect("open"));
    assert_eq!(path, home.root().join("text/text.db"));
    assert_eq!(mode(path.parent().expect("parent")), 0o700);
    assert_eq!(mode(&path), 0o600);
}

#[test]
fn x113_the_folder_mode_holds_when_the_parent_is_0755() {
    let home = TempHome::new();
    let state = home.root().join("state");
    fs::create_dir(&state).expect("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = text_path(&state);
    drop(TextStore::open(&path).expect("open"));
    assert_eq!(mode(&state), 0o755);
    assert_eq!(mode(path.parent().expect("parent")), 0o700);
    assert_eq!(mode(&path), 0o600);
}

#[test]
fn x113_put_then_get_round_trips_every_list() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&sample()).expect("put");
    let reader = TextStore::open_read(&path).expect("read");
    let got = reader.get(7).expect("get").expect("found");
    assert_eq!(got.at_ms, 1_000);
    assert_eq!(got.flags, 3);
    let plain = |parts: Vec<&[u8]>| -> Vec<StoredPart> {
        parts
            .into_iter()
            .map(|body| StoredPart::plain(body.to_vec()))
            .collect()
    };
    assert_eq!(got.system, plain(vec![b"system"]));
    assert_eq!(got.tools, plain(vec![b"tools"]));
    assert_eq!(got.messages, plain(vec![b"hello", b"world", b"hello"]));
    assert_eq!(got.answer, plain(vec![b"answer"]));
    assert!(reader.get(8).expect("get").is_none());
}

#[test]
fn x113_a_part_shared_by_two_texts_is_stored_once() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&sample()).expect("first");
    let second = StoredText {
        capture: 8,
        at_ms: 2_000,
        system: vec![hash(1)],
        tools: vec![],
        messages: vec![hash(3)],
        answer: vec![],
        flags: 0,
        parts: vec![
            (hash(1), StoredPart::plain(b"system".to_vec())),
            (hash(3), StoredPart::plain(b"hello".to_vec())),
        ],
    };
    store.put(&second).expect("second");
    drop(store);
    let raw = rusqlite::Connection::open(&path).expect("raw");
    let parts: i64 = raw
        .query_row("SELECT COUNT(*) FROM parts", [], |r| r.get(0))
        .expect("count");
    let seen: i64 = raw
        .query_row(
            "SELECT last_seen_ms FROM parts WHERE hash = ?1",
            [hash(1).to_vec()],
            |r| r.get(0),
        )
        .expect("seen");
    assert_eq!((parts, seen), (5, 2_000));
}

#[test]
fn x113_open_read_of_a_missing_file_is_an_error_and_creates_nothing() {
    let home = TempHome::new();
    let path = text_path(home.root());
    assert!(TextStore::open_read(&path).is_err());
    assert!(!path.exists());
    assert!(!path.parent().expect("parent").exists());
}

#[test]
fn x113_a_newer_schema_is_refused() {
    let home = TempHome::new();
    let path = text_path(home.root());
    drop(TextStore::open(&path).expect("open"));
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.pragma_update(None, "user_version", 3).expect("set");
    drop(raw);
    assert!(TextStore::open(&path).is_err());
}

#[test]
fn x113_auto_vacuum_is_incremental() {
    let home = TempHome::new();
    let path = text_path(home.root());
    drop(TextStore::open(&path).expect("open"));
    let raw = rusqlite::Connection::open(&path).expect("raw");
    let vacuum: i64 = raw
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .expect("vacuum");
    let mode: String = raw
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("mode");
    assert_eq!((vacuum, mode.as_str()), (2, "wal"));
}

#[test]
fn x113_a_failed_create_leaves_an_empty_store_that_opens_again() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch("CREATE TABLE texts (x INTEGER)")
        .expect("texts");
    drop(raw);
    assert!(TextStore::open(&path).is_err());
    let raw = rusqlite::Connection::open(&path).expect("raw");
    let parts: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'parts'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!((parts, version), (0, 0));
}

#[test]
fn x113_a_later_open_narrows_a_widened_file() {
    let home = TempHome::new();
    let path = text_path(home.root());
    drop(TextStore::open(&path).expect("open"));
    let dir = path.parent().expect("parent");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("file");
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("dir");
    drop(TextStore::open(&path).expect("reopen"));
    assert_eq!((mode(dir), mode(&path)), (0o700, 0o600));
}

#[test]
fn x113_wal_and_shm_files_are_0600() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&sample()).expect("put");
    let dir = path.parent().expect("parent");
    assert_eq!(mode(&dir.join("text.db-wal")), 0o600);
    assert_eq!(mode(&dir.join("text.db-shm")), 0o600);
}

#[test]
fn x113_put_refuses_a_text_whose_part_is_missing() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    let mut text = sample();
    text.parts.pop();
    assert!(store.put(&text).is_err());
    assert!(store.get(7).expect("get").is_none());
    let raw = rusqlite::Connection::open(&path).expect("raw");
    let parts: i64 = raw
        .query_row("SELECT COUNT(*) FROM parts", [], |r| r.get(0))
        .expect("count");
    assert_eq!(parts, 0);
}

#[test]
fn x115_an_old_store_without_z_opens_and_reads() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    {
        let old = rusqlite::Connection::open(&path).expect("old file");
        old.execute_batch(
            "CREATE TABLE parts (hash BLOB PRIMARY KEY, body BLOB NOT NULL,
                 raw_len INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE texts (capture INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL,
                 system BLOB NOT NULL, tools BLOB NOT NULL, messages BLOB NOT NULL,
                 answer BLOB NOT NULL, flags INTEGER NOT NULL);
             PRAGMA user_version = 1;",
        )
        .expect("v1 schema");
        old.execute(
            "INSERT INTO parts VALUES (?1, ?2, 5, 1)",
            rusqlite::params![hash(3).as_slice(), b"hello".as_slice()],
        )
        .expect("old part");
        old.execute(
            "INSERT INTO texts VALUES (6, 1, x'', x'', ?1, x'', 0)",
            rusqlite::params![hash(3).as_slice()],
        )
        .expect("old text");
    }
    let mut store = TextStore::open(&path).expect("open a v1 store");
    let got = store.get(6).expect("get").expect("found");
    assert_eq!(got.messages, vec![StoredPart::plain(b"hello".to_vec())]);
    store
        .put(&sample())
        .expect("a new text goes in beside the old one");
    drop(store);
    let conn = rusqlite::Connection::open(&path).expect("reopen");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, 2);
}

#[test]
fn x115_put_and_get_keep_the_z_flag_and_raw_len() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    let packed = StoredPart {
        body: vec![1, 2, 3],
        z: true,
        raw_len: 900,
    };
    store
        .put(&StoredText {
            capture: 1,
            at_ms: 1,
            messages: vec![hash(1), hash(2)],
            parts: vec![
                (hash(1), packed.clone()),
                (hash(2), StoredPart::plain(b"short".to_vec())),
            ],
            ..StoredText::default()
        })
        .expect("put");
    let got = store.get(1).expect("get").expect("found");
    assert_eq!(got.messages[0], packed);
    assert!(!got.messages[1].z);
    assert_eq!(got.messages[1].raw_len, 5);
}
