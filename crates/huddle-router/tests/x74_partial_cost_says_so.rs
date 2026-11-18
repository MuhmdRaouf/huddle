// X74: a partial cost says how much it left out.
// The Overview card counts unpriced requests by the totals row's priced flag,
// and a partly priced totals cell names how many requests its sum left out.
use huddle_router::dashboard::PAGE;

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const OVERVIEW_JS: &str = include_str!("../src/dashboard/pages/overview.js");

#[test]
fn x74_overview_counts_unpriced_by_the_flag() {
    assert!(
        OVERVIEW_JS.contains("t.priced===false"),
        "the Overview card counts the unpriced by the row's priced flag"
    );
    assert!(
        !OVERVIEW_JS.contains("num(t.cost_usd)==null"),
        "a server cost of 0.0 on an unpriced model is not a missing cost"
    );
}

#[test]
fn x74_a_partial_cost_cell_names_the_unpriced_count() {
    let cell = CORE_JS
        .lines()
        .find(|l| l.starts_with("const costCell="))
        .expect("core.js defines costCell");
    assert!(
        cell.contains("unpriced_n"),
        "a partly priced totals cell names how many requests it left out"
    );
    assert!(
        PAGE.contains("+ ${fmt(n0(t.unpriced_n))} unpriced"),
        "the served page carries the partial-cost note"
    );
}
