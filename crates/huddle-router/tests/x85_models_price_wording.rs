// X85: the models table shows prices the way costCell does.
// A model with no list price reads no price in both columns, and the table names
// the requests its totals could not price. The table lives on Usage's By-model
// section since X69.
use huddle_router::dashboard::PAGE;

const USAGE_JS: &str = include_str!("../src/dashboard/pages/usage.js");

fn line_with<'a>(source: &'a str, needle: &str) -> Option<&'a str> {
    source.lines().find(|l| l.contains(needle))
}

#[test]
fn x85_the_price_column_uses_cost_cell() {
    let line = line_with(USAGE_JS, "const modelPrice=").expect("usage.js defines modelPrice");
    assert!(
        line.contains("costCell("),
        "the price column draws from the shared cost cell"
    );
    assert!(
        PAGE.contains("costCell({cost_usd:x.cost"),
        "the served page carries the shared cost cell"
    );
}

#[test]
fn x85_the_table_names_its_unpriced_requests() {
    assert!(
        USAGE_JS.contains("not priced"),
        "the table says how many requests it could not price"
    );
}
