//! X76: the Errors page and its chart read one source in every range.
//! The table, the groups and the chart come from the history rows, the 15 minute range included.

const ERRORS_JS: &str = include_str!("../src/dashboard/pages/errors.js");

#[test]
fn x76_errors_are_not_read_from_the_ring() {
    assert!(
        !ERRORS_JS.contains("stats().done"),
        "the error rows come from the history search, not the ring"
    );
    assert!(
        !ERRORS_JS.contains("if(liveRange())return;"),
        "loadErrors fetches history in the 15 minute range too"
    );
}

#[test]
fn x76_the_chart_reads_the_same_history_as_the_table() {
    assert!(
        ERRORS_JS.contains("function errSeries("),
        "the chart keeps its series builder"
    );
    assert!(
        ERRORS_JS.contains("EG.bk"),
        "the chart reads the buckets loadErrors fetched"
    );
    assert!(
        ERRORS_JS.contains("buckets&"),
        "loadErrors fetches the history buckets"
    );
    let series = ERRORS_JS
        .split_once("function errSeries(")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    assert!(
        !series.contains("BK.forEach"),
        "errSeries has no live bucket branch"
    );
}
