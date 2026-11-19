mod common;

use common::*;
use huddle_history::{History, STEPS, Shape, VERSION};
use huddle_testkit::temp_home::TempHome;

const NAMES: [&str; 12] = [
    "msgs",
    "tools",
    "tool_uses",
    "tool_results",
    "system_bytes",
    "last_user_bytes",
    "images",
    "docs",
    "max_tokens",
    "thinking",
    "thinking_budget",
    "answer_tool_calls",
];

fn shape() -> Shape {
    Shape {
        msgs: Some(12),
        tools: Some(3),
        tool_uses: Some(4),
        tool_results: Some(4),
        system_bytes: Some(2_048),
        last_user_bytes: Some(90),
        images: Some(1),
        docs: Some(0),
        max_tokens: Some(8_192),
        thinking: Some(1),
        thinking_budget: Some(4_000),
        answer_tool_calls: Some(2),
    }
}

fn captured(at_ms: u64, capture: u64) -> huddle_history::Row {
    huddle_history::Row {
        capture: Some(capture),
        ..row(at_ms, "claude-opus-5-5")
    }
}

fn read_shape(home: &TempHome, capture: u64) -> Shape {
    open(home)
        .shape(capture)
        .expect("read")
        .expect("a row with that capture id")
}

#[test]
fn x109_set_shape_fills_the_row_with_that_capture_id() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[
            captured(1_000, 41),
            captured(2_000, 42),
            row(3_000, "glm-5.3"),
        ])
        .expect("insert");

    assert_eq!(history.set_shape(42, &shape()).expect("set"), 1);

    assert_eq!(read_shape(&home, 42), shape());
    assert_eq!(read_shape(&home, 41), Shape::default());
}

#[test]
fn x109_a_missing_row_changes_nothing() {
    let home = TempHome::new();
    let mut history = open(&home);
    history.insert(&[captured(1_000, 41)]).expect("insert");

    assert_eq!(history.set_shape(99, &shape()).expect("set"), 0);
    assert_eq!(read_shape(&home, 41), Shape::default());
}

#[test]
fn x109_an_older_database_gains_the_columns_on_open() {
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
    assert_eq!(everything(&history), vec![row(1_000, "glm-5.3")]);
    drop(history);

    let raw = rusqlite::Connection::open(&path).expect("raw");
    let version: i64 = raw
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, VERSION);
    let mut stmt = raw.prepare("PRAGMA table_info(requests)").expect("info");
    let columns: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    for name in NAMES {
        assert!(columns.iter().any(|c| c == name), "no column {name}");
    }
    let nulls: i64 = raw
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM requests WHERE {}",
                NAMES.map(|n| format!("{n} IS NULL")).join(" AND ")
            ),
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(nulls, 1, "the old row reads NULL in every shape column");
}

fn indexes(path: &std::path::Path) -> Vec<String> {
    let raw = rusqlite::Connection::open(path).expect("raw");
    let mut stmt = raw.prepare("PRAGMA index_list(requests)").expect("list");
    stmt.query_map([], |r| r.get(1))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[test]
fn x109_a_fresh_database_has_the_capture_index() {
    let home = TempHome::new();
    drop(open(&home));
    assert!(indexes(&db_path(&home)).contains(&"requests_capture".to_string()));
}

#[test]
fn x109_the_oldest_database_gains_the_capture_index_on_open() {
    let home = TempHome::new();
    let path = db_path(&home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let raw = rusqlite::Connection::open(&path).expect("raw");
    raw.execute_batch(STEPS[0]).expect("first step");
    raw.pragma_update(None, "user_version", 1).expect("version");
    drop(raw);
    assert!(!indexes(&path).contains(&"requests_capture".to_string()));

    drop(History::open(&path).expect("open"));
    assert!(indexes(&path).contains(&"requests_capture".to_string()));
}
