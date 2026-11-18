// X82: a provider's p50 and p95 come from its lane totals row, not from the latency buckets.
use huddle_router::dashboard::PAGE;

const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");

#[test]
fn x82_lane_latency_reads_the_totals_row() {
    assert!(
        PROVIDERS_JS.contains("num(t.ttft_p95)"),
        "the lane's p95 comes from its totals row"
    );
    assert!(
        !PROVIDERS_JS.contains("histLatency"),
        "the bucket-based latency helper is gone"
    );
    assert!(
        !PROVIDERS_JS.contains("buckets"),
        "the providers page fetches no latency buckets"
    );
    assert!(
        PAGE.contains("num(t.ttft_p95)"),
        "the served page reads the totals row"
    );
}
