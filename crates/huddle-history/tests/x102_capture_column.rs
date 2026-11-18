mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

#[test]
fn x102_capture_round_trips_as_an_integer() {
    let home = TempHome::new();
    let mut history = open(&home);
    let captured = Row {
        capture: Some(1_763_400_000_123_456),
        ..row(2_000, "glm-5.3")
    };
    history
        .insert(&[captured.clone(), row(1_000, "glm-5.3")])
        .expect("insert");
    assert_eq!(everything(&history), vec![captured, row(1_000, "glm-5.3")]);
    drop(history);

    let raw = rusqlite::Connection::open(db_path(&home)).expect("raw");
    let kind: String = raw
        .query_row(
            "SELECT typeof(capture) FROM requests WHERE at_ms = 2000",
            [],
            |r| r.get(0),
        )
        .expect("type");
    assert_eq!(kind, "integer");
}

#[test]
fn x102_a_version_before_the_capture_column_upgrades_and_keeps_its_rows() {
    let home = TempHome::new();
    let path = db_path(&home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let previous = STEPS.len() - 1;
    let raw = rusqlite::Connection::open(&path).expect("raw");
    for step in &STEPS[..previous] {
        raw.execute_batch(step).expect("step");
    }
    raw.pragma_update(None, "user_version", previous as i64)
        .expect("version");
    raw.execute_batch(
        "INSERT INTO requests (at_ms, model, lane, status, dur_ms) VALUES (1000, 'glm-5.3', 'zai', 200, 100)",
    )
    .expect("old row");
    drop(raw);

    let history = History::open(&path).expect("open");
    let rows = everything(&history);
    assert_eq!(rows, vec![row(1_000, "glm-5.3")]);
    assert_eq!(rows[0].capture, None);
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let capture: Option<i64> = raw
        .query_row("SELECT capture FROM requests", [], |r| r.get(0))
        .expect("old row");
    assert_eq!(capture, None);
}

#[test]
fn x102_usage_is_known_when_any_of_the_four_counts_is() {
    let none = row(1, "m");
    assert!(!none.usage_known());
    for known in [
        Row {
            tokens_in: Some(0),
            ..none.clone()
        },
        Row {
            cache_read: Some(1),
            ..none.clone()
        },
        Row {
            cache_write: Some(1),
            ..none.clone()
        },
        Row {
            tokens_out: Some(1),
            ..none.clone()
        },
    ] {
        assert!(known.usage_known(), "{known:?}");
    }
}

#[test]
fn x102_max_capture_reads_the_highest_stored_id() {
    let home = TempHome::new();
    let mut history = open(&home);
    assert_eq!(history.max_capture().expect("max"), None);
    history
        .insert(&[
            Row {
                capture: Some(5 << 32),
                ..row(1_000, "m")
            },
            Row {
                capture: Some((9 << 32) | 3),
                ..row(2_000, "m")
            },
            row(3_000, "m"),
        ])
        .expect("insert");
    assert_eq!(history.max_capture().expect("max"), Some((9 << 32) | 3));
}
