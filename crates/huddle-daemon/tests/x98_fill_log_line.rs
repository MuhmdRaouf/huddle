//! X98: the line a wide fill logs holds counts and no id.

use huddle_daemon::history_upkeep::{FillState, WIDE_FILL_WINDOW_MS, fill_report};
use huddle_history::{History, Row};
use huddle_testkit::temp_home::TempHome;

const NOW: u64 = 1_800_000_000_000;

fn row(at_ms: u64, id: &str) -> Row {
    Row {
        at_ms,
        model: "claude-opus-5-5".into(),
        lane: "anthropic".into(),
        status: 200,
        dur_ms: 10,
        upstream_id: Some(id.into()),
        ..Row::default()
    }
}

#[test]
fn x98_the_log_line_holds_counts_and_no_id() {
    let home = TempHome::new();
    let db = home.root().join("huddle.db");
    History::open(&db)
        .expect("open")
        .insert(&[
            row(NOW - 1_000, "req_secret_one"),
            row(NOW - 2 * 86_400_000, "req_secret_two"),
        ])
        .expect("insert");

    let report = fill_report(
        &mut FillState::default(),
        &db,
        &home.root().join("claude"),
        NOW,
        WIDE_FILL_WINDOW_MS,
    )
    .expect("report");
    let line = report.log_line();

    assert!(line.contains("still without tokens"), "line: {line}");
    assert!(
        line.contains("with id 2 (older than a day 1)"),
        "line: {line}"
    );
    assert!(!line.contains("req_secret"), "line: {line}");
}
