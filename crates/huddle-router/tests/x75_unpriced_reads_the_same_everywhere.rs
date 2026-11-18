// X75: Providers and Usage show an unpriced share like Projects does.
// A partial cost names how many requests it left out, with costCell's wording everywhere.
use huddle_router::dashboard::PAGE;

const PROVIDERS_JS: &str = include_str!("../src/dashboard/pages/providers.js");
const USAGE_JS: &str = include_str!("../src/dashboard/pages/usage.js");

fn line_with<'a>(source: &'a str, needle: &str) -> Option<&'a str> {
    source.lines().find(|l| l.contains(needle))
}

#[test]
fn x75_the_provider_price_cell_uses_cost_cell() {
    let line = line_with(PROVIDERS_JS, "const priceCell=").expect("providers.js defines priceCell");
    assert!(
        line.contains("costCell("),
        "the price cell draws from the shared cost cell"
    );
    assert!(
        !PROVIDERS_JS.contains("unpriced model"),
        "no second wording for an unpriced cost"
    );
    assert!(
        PAGE.contains("costCell({cost_usd:x.cost"),
        "the served page carries the shared cost cell"
    );
}

#[test]
fn x75_the_lane_numbers_keep_the_priced_flag() {
    let line = line_with(PROVIDERS_JS, "cost=t?{cost:").expect("laneNumbers builds the cost");
    assert!(
        line.contains("priced:t.priced"),
        "laneNumbers keeps the row's priced flag"
    );
    assert!(
        line.contains("unpriced_n"),
        "laneNumbers keeps the row's unpriced count"
    );
}

#[test]
fn x75_the_usage_total_names_the_unpriced_requests() {
    let line = line_with(USAGE_JS, "const costTotal=").expect("usage.js defines costTotal");
    assert!(
        line.contains("unpriced_n"),
        "the usage total names the requests its sum left out"
    );
}
