mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

fn at_version(home: &TempHome, version: usize) -> std::path::PathBuf {
    let path = db_path(home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    for step in &STEPS[..version] {
        raw.execute_batch(step).expect("step");
    }
    raw.pragma_update(None, "user_version", version as i64)
        .expect("version");
    path
}

#[test]
fn x94_req_bytes_and_resp_bytes_round_trip() {
    let home = TempHome::new();
    let mut history = open(&home);
    let sent = Row {
        req_bytes: Some(120),
        resp_bytes: Some(300),
        ..row(2_000, "glm-5.3")
    };
    let refused = Row {
        req_bytes: Some(80),
        resp_bytes: None,
        ..row(1_000, "glm-5.3")
    };
    history
        .insert(&[sent.clone(), refused.clone(), row(500, "glm-5.3")])
        .expect("insert");
    assert_eq!(
        everything(&history),
        vec![sent, refused, row(500, "glm-5.3")]
    );
}

#[test]
fn x94_a_version_before_the_bytes_columns_upgrades_and_keeps_its_rows() {
    let home = TempHome::new();
    let path = at_version(&home, STEPS.len() - 1);
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch(
        "INSERT INTO requests (at_ms, model, lane, status, dur_ms) VALUES (1000, 'glm-5.3', 'zai', 200, 100)",
    )
    .expect("old row");
    drop(raw);

    let history = History::open(&path).expect("open");
    let rows = everything(&history);
    assert_eq!(rows, vec![row(1_000, "glm-5.3")]);
    assert_eq!((rows[0].req_bytes, rows[0].resp_bytes), (None, None));
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let (req, resp): (Option<i64>, Option<i64>) = raw
        .query_row("SELECT req_bytes, resp_bytes FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("old row");
    assert_eq!((req, resp), (None, None));
}

#[test]
fn x94_a_negative_version_is_an_error_not_a_panic() {
    let home = TempHome::new();
    let path = db_path(&home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.pragma_update(None, "user_version", -1).expect("set");
    drop(raw);

    let err = History::open(&path).err().expect("refused");
    assert!(
        err.to_string().contains("not a huddle history file"),
        "{err}"
    );
}
