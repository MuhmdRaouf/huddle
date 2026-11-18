use std::fs;
use std::os::unix::fs::PermissionsExt;

use huddle_history::{Hash, StoredText, TextStore, text_path};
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
            (hash(1), b"system".to_vec()),
            (hash(2), b"tools".to_vec()),
            (hash(3), b"hello".to_vec()),
            (hash(4), b"world".to_vec()),
            (hash(5), b"answer".to_vec()),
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
    assert_eq!(got.system, vec![b"system".to_vec()]);
    assert_eq!(got.tools, vec![b"tools".to_vec()]);
    assert_eq!(
        got.messages,
        vec![b"hello".to_vec(), b"world".to_vec(), b"hello".to_vec()]
    );
    assert_eq!(got.answer, vec![b"answer".to_vec()]);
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
        parts: vec![(hash(1), b"system".to_vec()), (hash(3), b"hello".to_vec())],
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
    raw.pragma_update(None, "user_version", 2).expect("set");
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
