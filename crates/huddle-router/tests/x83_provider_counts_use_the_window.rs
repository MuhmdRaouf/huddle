//! X83: under the 15-minute label, a provider lane's counts come from the window's rows.

/// The Providers page's `laneNumbers`.
const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");

/// The `laneNumbers` function, from its start to the next top-level function.
fn lane_numbers_js() -> &'static str {
    let start = PROVIDERS_JS
        .find("function laneNumbers(")
        .expect("laneNumbers");
    let rest = &PROVIDERS_JS[start..];
    let end = rest.find("function provRows(").expect("provRows");
    &rest[..end]
}

/// The live branch, between the range check and the history branch.
fn live_branch_js() -> &'static str {
    let js = lane_numbers_js();
    let live = js.find("if(liveRange())").expect("live branch");
    let rest = &js[live..];
    let end = rest.find("if(!t)return").expect("history branch");
    &rest[..end]
}

#[test]
fn x83_live_lane_counts_come_from_the_window_rows() {
    let live = live_branch_js();
    assert!(
        !live.contains("l.requests") && !live.contains("l.errors"),
        "since-start lane counts may not show under the window label: {live}"
    );
    assert!(
        !live.contains("l.tokens_in") && !live.contains("l.tokens_out"),
        "since-start tokens may not show under the window label: {live}"
    );
    assert!(
        live.contains("MODELS"),
        "the live branch sums the window's model rows: {live}"
    );
}

/// The lane's p50 and p95 come from the lane's last 500 samples since start (`lane_row`
/// in `live.rs`), so they are not window numbers either: the live branch shows none.
#[test]
fn x83_live_lane_percentiles_are_not_since_start() {
    let live = live_branch_js();
    assert!(
        !live.contains("l.ttft_p50") && !live.contains("l.ttft_p95"),
        "since-start percentiles may not show under the window label: {live}"
    );
}
