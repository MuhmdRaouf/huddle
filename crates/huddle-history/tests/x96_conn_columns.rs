mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

#[test]
fn x96_conn_and_dial_ms_round_trip() {
    let home = TempHome::new();
    let mut history = open(&home);
    let fresh = Row {
        conn: Some(0),
        dial_ms: Some(42),
        ..row(3_000, "glm-5.3")
    };
    let reused = Row {
        conn: Some(1),
        dial_ms: None,
        ..row(2_000, "glm-5.3")
    };
    history
        .insert(&[fresh.clone(), reused.clone(), row(1_000, "glm-5.3")])
        .expect("insert");
    assert_eq!(
        everything(&history),
        vec![fresh, reused, row(1_000, "glm-5.3")]
    );
}

#[test]
fn x96_a_version_before_the_connection_columns_upgrades_and_keeps_its_rows() {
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
    assert_eq!(rows[0].conn, None);
    assert_eq!(rows[0].dial_ms, None);
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let (conn, dial): (Option<i64>, Option<i64>) = raw
        .query_row("SELECT conn, dial_ms FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("old row");
    assert_eq!((conn, dial), (None, None));
}
