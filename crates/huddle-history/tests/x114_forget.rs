//! X114: forgetting deletes `text.db` and its side files, wipes what they held, never creates
//! the store and never follows a symlink.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use huddle_history::{Hash, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

const MARKER: &[u8] = b"X114-UNIQUE-MARKER-0f3c9a7e51d2b8";

fn text(capture: u64, body: &[u8]) -> StoredText {
    let hash: Hash = [capture as u8; 32];
    StoredText {
        capture,
        at_ms: 1_000,
        messages: vec![hash],
        parts: vec![(hash, StoredPart::plain(body.to_vec()))],
        ..StoredText::default()
    }
}

fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn contains(path: &Path, needle: &[u8]) -> bool {
    fs::read(path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
}

#[test]
fn x114_forget_removes_the_three_files_and_reports_bytes() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&text(1, MARKER)).expect("put");
    // The writer stays open, so the WAL and shared-memory files exist beside the database.
    let sizes: u64 = ["", "-wal", "-shm"]
        .iter()
        .map(|s| fs::metadata(side(&path, s)).expect("file exists").len())
        .sum();
    assert!(sizes > 0);
    let freed = TextStore::forget(home.root()).expect("forget");
    assert_eq!(freed, sizes);
    for suffix in ["", "-wal", "-shm"] {
        assert!(!side(&path, suffix).exists(), "text.db{suffix} remains");
    }
}

#[test]
fn x114_forget_with_no_file_reports_nothing_to_remove() {
    let home = TempHome::new();
    assert_eq!(TextStore::forget(home.root()).expect("forget"), 0);
    assert!(
        !home.root().join("text").exists(),
        "forget created the folder"
    );
}

#[test]
fn x114_forget_in_an_empty_text_folder_creates_no_file() {
    let home = TempHome::new();
    fs::create_dir_all(home.root().join("text")).expect("dir");
    assert_eq!(TextStore::forget(home.root()).expect("forget"), 0);
    assert!(!text_path(home.root()).exists());
}

#[test]
fn x114_forget_wipes_the_text_in_place_before_it_unlinks() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let mut store = TextStore::open(&path).expect("open");
    store.put(&text(1, MARKER)).expect("put");
    // A hard link keeps each inode alive after the unlink, so the copy shows what is left on disk.
    let copies: Vec<(PathBuf, PathBuf)> = ["", "-wal", "-shm"]
        .iter()
        .map(|s| {
            let copy = home.root().join(format!("copy{s}"));
            fs::hard_link(side(&path, s), &copy).expect("link");
            (side(&path, s), copy)
        })
        .collect();
    assert!(
        copies.iter().any(|(_, copy)| contains(copy, MARKER)),
        "the marker is on disk before the forget"
    );
    TextStore::forget(home.root()).expect("forget");
    for (_, copy) in &copies {
        assert!(
            !contains(copy, MARKER),
            "{} still holds the text",
            copy.display()
        );
    }
}

#[test]
fn x114_forget_does_not_follow_a_symlinked_store() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let target = home.root().join("elsewhere.db");
    {
        let mut other = TextStore::open(&target).expect("open");
        other.put(&text(1, MARKER)).expect("put");
    }
    let before = fs::read(&target).expect("read");
    symlink(&target, &path).expect("symlink");
    TextStore::forget(home.root()).expect("forget");
    assert!(
        fs::symlink_metadata(&path).is_err(),
        "the link itself is removed"
    );
    assert_eq!(
        fs::read(&target).expect("read"),
        before,
        "the target is untouched"
    );
}

#[test]
fn x114_open_refuses_a_symlink_in_place_of_text_db() {
    let home = TempHome::new();
    let path = text_path(home.root());
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let target = home.root().join("target.db");
    fs::write(&target, b"").expect("target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).expect("mode");
    symlink(&target, &path).expect("symlink");
    assert!(TextStore::open(&path).is_err(), "open followed the link");
    let meta = fs::metadata(&target).expect("meta");
    assert_eq!(meta.mode() & 0o777, 0o644, "the target's mode changed");
    assert_eq!(meta.len(), 0, "a schema ran on the target");
}

#[test]
fn x114_open_read_refuses_a_symlinked_store() {
    let home = TempHome::new();
    let target = home.root().join("target.db");
    {
        let mut other = TextStore::open(&target).expect("open");
        other.put(&text(1, MARKER)).expect("put");
    }
    let link = home.root().join("link.db");
    symlink(&target, &link).expect("symlink");
    assert!(TextStore::open_read(&link).is_err());
}
