// X130: a cost sums the one-hour cache writes at the one-hour rate, and says so when the split
// of a group's cache writes is not all known.
use huddle_dashboard::history_view::{Retention, answer, parse};
use huddle_history::{History, Row};
use huddle_testkit::temp_home::TempHome;
use serde_json::Value;
use std::collections::BTreeMap;

const NOW: u64 = 1_800_000_000_000;
const MODEL: &str = "claude-fable-5-2";

fn write_row(at_ms: u64, cache_write_1h: Option<u64>) -> Row {
    Row {
        at_ms,
        model: MODEL.into(),
        lane: "anthropic".into(),
        status: 200,
        tokens_in: Some(300),
        cache_read: Some(0),
        cache_write: Some(300),
        tokens_out: Some(0),
        cache_write_1h,
        ..Row::default()
    }
}

fn ask(rows: &[Row], query: &str) -> Value {
    let home = TempHome::new();
    let mut history = History::open(&home.root().join("huddle.db")).expect("open");
    history.insert(rows).expect("insert");
    let query = parse(query, NOW, Retention::Days(90)).expect("parse");
    answer(&history, &query, &BTreeMap::new()).expect("answer")
}

fn model_total(rows: &[Row]) -> Value {
    let out = ask(rows, "view=totals&by=model&range=24h");
    out["totals"][0].clone()
}

fn close(got: &Value, want: f64) {
    let got = got.as_f64().expect("a number");
    assert!((got - want).abs() < 1e-12, "{got} != {want}");
}

#[test]
fn x130_a_row_with_null_split_keeps_todays_cost() {
    let out = ask(&[write_row(NOW - 1000, None)], "view=search&range=24h");
    let row = &out["rows"][0];
    close(&row["cost_usd"], 300.0 * 10.0 / 1e6);
    assert_eq!(row["cost_exact"], false);
}

#[test]
fn x130_a_row_with_the_split_is_exact() {
    let out = ask(&[write_row(NOW - 1000, Some(200))], "view=search&range=24h");
    let row = &out["rows"][0];
    close(&row["cost_usd"], 100.0 * 10.0 / 1e6 + 200.0 * 16.0 / 1e6);
    assert_eq!(row["cost_exact"], true);
}

#[test]
fn x130_a_group_mixing_both_is_not_exact() {
    let total = model_total(&[
        write_row(NOW - 2000, Some(200)),
        write_row(NOW - 1000, None),
    ]);
    close(
        &total["cost_usd"],
        (100.0 * 10.0 + 200.0 * 16.0 + 300.0 * 10.0) / 1e6,
    );
    assert_eq!(total["cost_exact"], false);
    assert_eq!(total["cache_write_1h"], 200);
    let alone = model_total(&[write_row(NOW - 1000, Some(200))]);
    assert_eq!(alone["cost_exact"], true);
}
