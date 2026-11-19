use huddle_config::capture::CaptureSettings;
use huddle_daemon::text_upkeep::prune_once;
use huddle_history::{StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

const DAY_MS: u64 = 86_400_000;

fn settings() -> CaptureSettings {
    CaptureSettings {
        enabled: true,
        keep_days: 7,
        max_mb: 2048,
    }
}

fn text(capture: u64, at_ms: u64, id: u8, body: &[u8]) -> StoredText {
    StoredText {
        capture,
        at_ms,
        messages: vec![[id; 32]],
        parts: vec![([id; 32], StoredPart::plain(body.to_vec()))],
        ..StoredText::default()
    }
}

#[test]
fn x110_the_task_prunes_an_existing_store() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let now = 100 * DAY_MS;
    {
        let mut store = TextStore::open(&path).expect("open");
        store
            .put(&text(1, now - 8 * DAY_MS, 1, b"old"))
            .expect("old");
        store
            .put(&text(2, now - DAY_MS, 2, b"recent"))
            .expect("recent");
    }
    let line = prune_once(&path, settings(), now)
        .expect("prune")
        .expect("the store exists");
    assert!(line.contains("texts 1, parts 1"), "{line}");
    let store = TextStore::open_read(&path).expect("open");
    assert!(store.get(1).expect("get").is_none());
    assert!(store.get(2).expect("get").is_some());
}

#[test]
fn x110_the_task_never_creates_text_db() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let outcome = prune_once(&path, settings(), 100 * DAY_MS).expect("prune");
    assert!(outcome.is_none());
    assert!(!path.exists(), "no file");
    assert!(!path.parent().expect("parent").exists(), "no folder");
}

#[test]
fn x110_the_log_line_holds_numbers_only() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let now = 100 * DAY_MS;
    {
        let mut store = TextStore::open(&path).expect("open");
        store
            .put(&text(1, now - 8 * DAY_MS, 1, b"CANARY-prompt-text"))
            .expect("old");
    }
    let line = prune_once(&path, settings(), now)
        .expect("prune")
        .expect("the store exists");
    assert!(!line.contains("CANARY"), "{line}");
    assert!(line.contains("texts 1"), "{line}");
}

#[test]
fn x158_a_text_prune_that_removed_nothing_logs_nothing() {
    let home = TempHome::new();
    let path = text_path(home.root());
    let now = 100 * DAY_MS;
    {
        let mut store = TextStore::open(&path).expect("open");
        store
            .put(&text(1, now - DAY_MS, 1, b"recent"))
            .expect("recent");
    }
    let pruned = prune_once(&path, settings(), now).expect("prune");
    assert!(
        pruned.is_none(),
        "a prune that removed nothing logs a line: {pruned:?}"
    );
}
