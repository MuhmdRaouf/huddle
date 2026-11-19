mod common;

use common::*;
use huddle_history::{GroupBy, Row};
use huddle_testkit::temp_home::TempHome;

fn cached(at_ms: u64, cache_write: u64, one_hour: u64) -> Row {
    Row {
        tokens_in: Some(cache_write + 10),
        tokens_out: Some(1),
        cache_read: Some(0),
        cache_write: Some(cache_write),
        cache_write_1h: Some(one_hour),
        ..row(at_ms, "claude-opus-5-5")
    }
}

#[test]
fn x155_one_bad_row_never_shifts_another_rows_cache_writes_to_the_hour_rate() {
    let home = TempHome::new();
    let mut history = open(&home);
    // The first row claims more one-hour tokens than it wrote at all.
    history
        .insert(&[cached(1_000, 100, 500), cached(2_000, 1_000, 0)])
        .expect("insert");
    let totals = history.totals(all(), GroupBy::Model).expect("totals");
    let total = &totals[0];
    assert_eq!(total.cache_write, 1_100);
    assert_eq!(
        total.cache_write_1h, 100,
        "the bad row's hour part is clamped"
    );
    assert_eq!(total.models[0].cache_write_1h, 100);
}
