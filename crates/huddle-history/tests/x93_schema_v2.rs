mod common;

use common::*;
use huddle_history::{History, Row, STEPS, VERSION};
use huddle_testkit::temp_home::TempHome;

const V1: &str = "
CREATE TABLE requests (
    id INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    session TEXT,
    project TEXT,
    agent TEXT,
    model TEXT NOT NULL,
    lane TEXT NOT NULL,
    status INTEGER NOT NULL,
    reason TEXT,
    ttft_ms INTEGER,
    dur_ms INTEGER NOT NULL,
    tokens_in INTEGER,
    cache_read INTEGER,
    cache_write INTEGER,
    tokens_out INTEGER,
    stop TEXT,
    upstream_id TEXT
);
CREATE INDEX requests_at_ms ON requests (at_ms);
CREATE INDEX requests_upstream_id ON requests (upstream_id);
PRAGMA user_version = 1;
INSERT INTO requests (at_ms, model, lane, status, dur_ms) VALUES (1000, 'glm-5.3', 'zai', 200, 100);
";

fn column_names(raw: &rusqlite::Connection) -> Vec<String> {
    let mut stmt = raw.prepare("PRAGMA table_info(requests)").expect("info");
    stmt.query_map([], |r| r.get(1))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[test]
fn x93_a_version_one_file_upgrades_and_keeps_its_rows() {
    let home = TempHome::new();
    let path = db_path(&home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch(V1).expect("v1");
    drop(raw);

    let history = History::open(&path).expect("open");
    let rows = everything(&history);
    assert_eq!(rows, vec![row(1_000, "glm-5.3")]);
    assert_eq!((rows[0].stream, rows[0].router_us), (None, None));
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let columns = column_names(&raw);
    assert!(columns.contains(&"stream".to_string()));
    assert!(columns.contains(&"router_us".to_string()));
    let (stream, router_us): (Option<i64>, Option<i64>) = raw
        .query_row("SELECT stream, router_us FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("old row");
    assert_eq!((stream, router_us), (None, None));
}

#[test]
fn x93_the_session_index_serves_a_session_newest_first() {
    let home = TempHome::new();
    drop(open(&home));
    let raw = rusqlite::Connection::open(db_path(&home)).expect("raw");
    let mut stmt = raw
        .prepare("EXPLAIN QUERY PLAN SELECT at_ms FROM requests WHERE session = ?1 AND at_ms >= ?2")
        .expect("explain");
    let plan: Vec<String> = stmt
        .query_map(rusqlite::params!["s", 0], |r| r.get(3))
        .expect("plan")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert!(
        plan.iter().any(|d| d.contains("requests_session_at_ms")),
        "plan: {plan:?}"
    );
}

#[test]
fn x93_stream_and_router_us_round_trip() {
    let home = TempHome::new();
    let mut history = open(&home);
    let streamed = Row {
        stream: Some(true),
        router_us: Some(1_234),
        ..row(2_000, "glm-5.3")
    };
    let whole = Row {
        stream: Some(false),
        router_us: Some(7),
        ..row(1_000, "glm-5.3")
    };
    history
        .insert(&[streamed.clone(), whole.clone(), row(500, "glm-5.3")])
        .expect("insert");
    let rows = everything(&history);
    assert_eq!(rows, vec![streamed, whole, row(500, "glm-5.3")]);
}

#[test]
fn x93_a_failed_upgrade_leaves_the_file_at_version_one() {
    let home = TempHome::new();
    let path = db_path(&home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch(V1).expect("v1");
    raw.execute_batch("ALTER TABLE requests ADD COLUMN router_us INTEGER")
        .expect("clash");
    drop(raw);

    assert!(History::open(&path).is_err());

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, 1);
    assert!(!column_names(&raw).contains(&"stream".to_string()));
    let rows: i64 = raw
        .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
        .expect("count");
    assert_eq!(rows, 1);
}

#[test]
fn x93_every_version_upgrades_to_the_latest() {
    for version in 0..=STEPS.len() {
        let home = TempHome::new();
        let path = db_path(&home);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let raw = rusqlite::Connection::open(&path).expect("raw");
        for step in &STEPS[..version] {
            raw.execute_batch(step).expect("step");
        }
        raw.pragma_update(None, "user_version", version as i64)
            .expect("version");
        drop(raw);

        let mut history = History::open(&path).expect("open");
        history.insert(&[row(1_000, "glm-5.3")]).expect("insert");
        drop(history);

        let raw = rusqlite::Connection::open(&path).expect("raw");
        let found: i64 = raw
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(found, VERSION, "from version {version}");
    }
}
