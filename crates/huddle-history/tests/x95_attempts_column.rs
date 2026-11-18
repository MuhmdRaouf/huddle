mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

#[test]
fn x95_attempts_round_trips() {
    let home = TempHome::new();
    let mut history = open(&home);
    let first = Row {
        attempts: Some(1),
        ..row(3_000, "glm-5.3")
    };
    let retried = Row {
        attempts: Some(2),
        ..row(2_000, "glm-5.3")
    };
    history
        .insert(&[first.clone(), retried.clone(), row(1_000, "glm-5.3")])
        .expect("insert");
    assert_eq!(
        everything(&history),
        vec![first, retried, row(1_000, "glm-5.3")]
    );
}

#[test]
fn x95_a_version_before_the_attempts_column_upgrades_and_keeps_its_rows() {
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
    assert_eq!(rows[0].attempts, None);
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let attempts: Option<i64> = raw
        .query_row("SELECT attempts FROM requests", [], |r| r.get(0))
        .expect("old row");
    assert_eq!(attempts, None);
}
