mod common;

use huddle_history::{Row, UnknownCounts};
use huddle_testkit::temp_home::TempHome;

use common::*;

const NOW: u64 = 1_800_000_000_000;

fn anthropic(at_ms: u64, status: u16, id: Option<&str>) -> Row {
    Row {
        lane: "anthropic".into(),
        status,
        upstream_id: id.map(str::to_string),
        ..row(at_ms, "claude-opus-5-5")
    }
}

#[test]
fn x98_counts_split_by_id_and_age() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[
            anthropic(NOW - DAY - 1, 200, Some("req_old")),
            anthropic(NOW - 1_000, 200, Some("req_fresh")),
            anthropic(NOW - 1_000, 200, None),
            anthropic(NOW - 1_000, 499, Some("req_gone")),
            row(NOW - 1_000, "glm-5.3-flash"),
        ])
        .expect("insert");

    let counts = history.unknown_usage_counts(NOW, 30 * DAY).expect("counts");

    assert_eq!(
        counts,
        UnknownCounts {
            with_id: 2,
            older_than_day: 1,
            without_id: 1,
        },
        "the 499 and the zai row are not counted"
    );
}
