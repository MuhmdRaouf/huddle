use std::fs;

use huddle_history::{Hash, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::temp_home::TempHome;

fn hash(n: u16) -> Hash {
    let mut hash = [0u8; 32];
    hash[..2].copy_from_slice(&n.to_be_bytes());
    hash
}

/// A text at `at_ms` whose messages are the parts `ids`, each body `size` bytes.
fn text(capture: u64, at_ms: u64, ids: &[u16], size: usize) -> StoredText {
    StoredText {
        capture,
        at_ms,
        messages: ids.iter().map(|id| hash(*id)).collect(),
        parts: ids
            .iter()
            .map(|id| (hash(*id), StoredPart::plain(vec![(*id % 251) as u8; size])))
            .collect(),
        ..StoredText::default()
    }
}

fn open(home: &TempHome) -> (TextStore, std::path::PathBuf) {
    let path = text_path(home.root());
    (TextStore::open(&path).expect("open"), path)
}

const NO_CAP: u64 = u64::MAX;

#[test]
fn x110_texts_older_than_the_cutoff_are_deleted() {
    let home = TempHome::new();
    let (mut store, _) = open(&home);
    store.put(&text(1, 1_000, &[1], 10)).expect("old");
    store.put(&text(2, 5_000, &[2], 10)).expect("new");
    let report = store.prune(3_000, NO_CAP).expect("prune");
    assert_eq!(report.texts, 1);
    assert!(store.get(1).expect("get").is_none());
    assert!(store.get(2).expect("get").is_some());
}

#[test]
fn x110_a_part_still_used_by_a_kept_text_stays() {
    let home = TempHome::new();
    let (mut store, _) = open(&home);
    store.put(&text(1, 1_000, &[1, 2], 10)).expect("old");
    store.put(&text(2, 5_000, &[2, 3], 10)).expect("new");
    let report = store.prune(3_000, NO_CAP).expect("prune");
    assert_eq!(report.parts, 1, "only part 1 is orphaned");
    let kept = store.get(2).expect("get").expect("kept text");
    assert_eq!(
        kept.messages.len(),
        2,
        "both parts of the kept text resolve"
    );
}

#[test]
fn x110_an_orphan_part_is_deleted() {
    let home = TempHome::new();
    let (mut store, _) = open(&home);
    store.put(&text(1, 1_000, &[1], 10)).expect("old");
    store.put(&text(2, 5_000, &[2], 10)).expect("new");
    store.prune(3_000, NO_CAP).expect("prune");
    // Part 1 is gone: a text that references it cannot be stored again without its body.
    let mut again = text(3, 6_000, &[1], 10);
    again.parts.clear();
    assert!(store.put(&again).is_err(), "part 1 was deleted");
}

#[test]
fn x110_over_the_size_cap_the_oldest_texts_go_first() {
    let home = TempHome::new();
    let (mut store, path) = open(&home);
    for n in 0..600u16 {
        store
            .put(&text(
                u64::from(n) + 1,
                1_000 + u64::from(n),
                &[n + 1],
                8_000,
            ))
            .expect("put");
    }
    let size = |p: &std::path::Path| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    store.prune(0, NO_CAP).expect("checkpoint");
    let before = size(&path);
    assert!(
        before > 4_500_000,
        "the file holds 4.8 MB of parts: {before}"
    );
    let report = store.prune(0, 2_000_000).expect("prune");
    assert!(report.texts > 0 && report.parts > 0);
    assert!(size(&path) <= 2_000_000, "under the cap: {}", size(&path));
    assert!(store.get(1).expect("get").is_none(), "the oldest went");
    assert!(store.get(600).expect("get").is_some(), "the newest stays");
}

#[test]
fn x110_the_file_shrinks_after_a_prune() {
    let home = TempHome::new();
    let (mut store, path) = open(&home);
    for n in 0..20u16 {
        store
            .put(&text(u64::from(n) + 1, 1_000, &[n + 1], 100_000))
            .expect("put");
    }
    store.prune(0, NO_CAP).expect("checkpoint");
    let before = fs::metadata(&path).expect("metadata").len();
    let report = store.prune(2_000, NO_CAP).expect("prune");
    let after = fs::metadata(&path).expect("metadata").len();
    assert_eq!(report.texts, 20);
    assert!(after < before / 10, "before {before}, after {after}");
    assert!(report.bytes_freed >= before - after - 65_536);
}

#[test]
fn s58_a_prune_that_deletes_no_text_reads_no_hash_lists() {
    let home = TempHome::new();
    let (mut store, _) = open(&home);
    store.put(&text(1, 5_000, &[1, 2], 10)).expect("put");
    store.put(&text(2, 6_000, &[2, 3], 10)).expect("put");
    let report = store.prune(1_000, NO_CAP).expect("prune");
    assert_eq!(report.texts, 0);
    assert_eq!(report.orphan_scans, 0, "nothing expired: {report:?}");
}

#[test]
fn s58_the_size_cap_reads_the_hash_lists_once_per_step_that_deleted() {
    let home = TempHome::new();
    let (mut store, _) = open(&home);
    store.put(&text(1, 5_000, &[1], 10)).expect("put");
    store.put(&text(2, 6_000, &[2], 10)).expect("put");
    // No age cutoff hits; a cap of 0 bytes empties the store in one step, then a step deletes none.
    let report = store.prune(1_000, 0).expect("prune");
    assert_eq!(report.texts, 2);
    assert_eq!(report.parts, 2);
    assert_eq!(report.orphan_scans, 1, "{report:?}");
}
