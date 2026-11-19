//! X114: the hourly prune never brings a forgotten store back.

use std::path::PathBuf;

use huddle_config::capture::CaptureSettings;
use huddle_daemon::text_upkeep::prune_once;
use huddle_history::{StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

fn names(dir: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

#[test]
fn x114_a_prune_after_a_forget_creates_no_store() {
    let home = TempHome::new();
    let path = text_path(home.root());
    {
        let mut store = TextStore::open(&path).expect("open");
        store
            .put(&StoredText {
                capture: 1,
                at_ms: 1_000,
                messages: vec![[1; 32]],
                parts: vec![([1; 32], StoredPart::plain(b"text".to_vec()))],
                ..StoredText::default()
            })
            .expect("put");
    }
    TextStore::forget(home.root()).expect("forget");
    let settings = CaptureSettings {
        enabled: true,
        keep_days: 7,
        max_mb: 2048,
    };
    let outcome = prune_once(&path, settings, 10_000).expect("prune");
    assert!(outcome.is_none(), "{outcome:?}");
    let left: Vec<_> = names(path.parent().expect("parent"))
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("text.db"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn x114_open_existing_never_creates_the_file() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let error = TextStore::open_existing(&path)
        .err()
        .expect("missing store");
    assert!(error.to_string().contains("No such file"), "{error}");
    assert!(!path.exists());
    assert!(!home.root().join("text").exists());
}
