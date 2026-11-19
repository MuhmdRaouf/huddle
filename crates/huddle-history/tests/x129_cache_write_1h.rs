mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

#[test]
fn x129_the_upgrade_adds_the_column_as_null() {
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
    assert_eq!(rows[0].cache_write_1h, None);
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let column: Option<i64> = raw
        .query_row("SELECT cache_write_1h FROM requests", [], |r| r.get(0))
        .expect("old row");
    assert_eq!(column, None);
}

#[test]
fn x129_the_one_hour_part_round_trips() {
    let home = TempHome::new();
    let mut history = open(&home);
    let split = Row {
        cache_write: Some(300),
        cache_write_1h: Some(200),
        ..row(2_000, "claude-opus-5-5")
    };
    history
        .insert(&[split.clone(), row(1_000, "claude-opus-5-5")])
        .expect("insert");
    assert_eq!(
        everything(&history),
        vec![split, row(1_000, "claude-opus-5-5")]
    );
}
