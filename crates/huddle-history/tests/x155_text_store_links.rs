//! X155: the text store never follows a link: not the file, not its folder, and a prune never
//! brings a forgotten store back.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

use huddle_history::{Hash, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

fn text(capture: u64) -> StoredText {
    let hash: Hash = [capture as u8; 32];
    StoredText {
        capture,
        at_ms: 1_000,
        messages: vec![hash],
        parts: vec![(hash, StoredPart::plain(b"x155 marker".to_vec()))],
        ..StoredText::default()
    }
}

#[test]
fn x155_a_symlink_in_place_of_text_db_is_refused_and_its_target_untouched() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let target = home.root().join("missing-target.db");
    symlink(&target, &path).expect("symlink");
    assert!(TextStore::open(&path).is_err(), "open followed the link");
    assert!(
        !target.exists(),
        "open created the file behind a dangling link"
    );
    assert!(TextStore::open_existing(&path).is_err());
    assert!(!target.exists());
    assert!(TextStore::open_read(&path).is_err());
    assert!(!target.exists());
}

#[test]
fn x155_forget_unlinks_a_link_and_never_its_target() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let target = home.root().join("keep.db");
    {
        let mut other = TextStore::open(&target).expect("open");
        other.put(&text(1)).expect("put");
    }
    let wal = home.root().join("keep.db-wal");
    let before = fs::read(&target).expect("read");
    symlink(&target, &path).expect("symlink");
    let mut side = path.as_os_str().to_owned();
    side.push("-wal");
    symlink(&wal, std::path::PathBuf::from(side)).expect("wal link");
    TextStore::forget(home.root()).expect("forget");
    assert!(fs::symlink_metadata(&path).is_err(), "the link remains");
    assert_eq!(fs::read(&target).expect("read"), before);
}

#[test]
fn x155_a_symlinked_text_folder_is_refused() {
    let home = TempHome::new();
    let outside = home.root().join("outside");
    {
        let mut other = TextStore::open(&outside.join("text.db")).expect("open");
        other.put(&text(1)).expect("put");
    }
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).expect("mode");
    let before = fs::read(outside.join("text.db")).expect("read");
    symlink(&outside, home.root().join("text")).expect("symlink");
    assert!(TextStore::open(&text_path(home.root())).is_err());
    assert!(TextStore::open_existing(&text_path(home.root())).is_err());
    assert!(TextStore::open_read(&text_path(home.root())).is_err());
    assert_eq!(
        fs::metadata(&outside).expect("meta").mode() & 0o777,
        0o755,
        "the folder behind the link was chmod-ed"
    );
    assert!(
        TextStore::forget(home.root()).is_err(),
        "forget says nothing was found"
    );
    assert_eq!(fs::read(outside.join("text.db")).expect("read"), before);
    assert!(
        fs::symlink_metadata(home.root().join("text")).is_ok(),
        "forget leaves the folder link to the owner"
    );
}

#[test]
fn x155_a_prune_never_recreates_a_forgotten_store() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&text(1)).expect("put");
    TextStore::forget(home.root()).expect("forget");
    assert!(store.prune(i64::MAX, u64::MAX).is_err() || !path.exists());
    assert!(
        !path.exists(),
        "a prune of an open handle brought the file back"
    );
    drop(store);
    assert!(!path.exists());
    assert!(TextStore::open_existing(&path).is_err());
    assert!(!path.exists(), "open_existing created the file");
}

/// SQLite itself refuses a link at open time, so a link swapped in after the checks is not opened.
#[test]
fn x155_a_store_swapped_for_a_link_is_not_opened() {
    let home = TempHome::new();
    let root = fs::canonicalize(home.root()).expect("root");
    let target = root.join("real.db");
    drop(TextStore::open(&target).expect("open"));
    assert!(
        rusqlite::Connection::open_with_flags(
            &target,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW
        )
        .is_ok(),
        "the flag lets a real file open"
    );
    let link = root.join("link.db");
    symlink(&target, &link).expect("symlink");
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
    assert!(rusqlite::Connection::open_with_flags(&link, flags).is_err());
    for open in [
        TextStore::open,
        TextStore::open_existing,
        TextStore::open_read,
    ] {
        assert!(open(&link).is_err());
    }
}
