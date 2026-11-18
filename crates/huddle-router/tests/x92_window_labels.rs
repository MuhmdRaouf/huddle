//! X92: every window a number covers is named where the reader sees it. The Requests head names
//! its span, the Overview cost card says the windows its amounts cover, and a card whose window
//! differs from the selected range says so in its detail line.

const REQUESTS_JS: &str = include_str!("../src/dashboard/pages/requests.js");
const OVERVIEW_JS: &str = include_str!("../src/dashboard/pages/overview.js");

#[test]
fn x92_the_requests_head_names_its_span() {
    let head = REQUESTS_JS
        .lines()
        .find(|l| l.contains("head('Requests'"))
        .expect("requests head line");
    assert!(head.contains("${rangeText()}"), "{head}");
    assert!(
        !REQUESTS_JS.contains("The last 200 model requests"),
        "the ring-span claim never returns"
    );
}

#[test]
fn x92_the_cost_card_names_its_window() {
    let today = OVERVIEW_JS
        .lines()
        .find(|l| l.contains("} today"))
        .expect("the cost card's today line");
    assert!(today.contains("cost_usd"), "{today}");
    let inrange = OVERVIEW_JS
        .lines()
        .find(|l| l.contains("in ${rangeText()}"))
        .expect("the cost card's range line");
    assert!(inrange.contains("cost_usd"), "{inrange}");
}

#[test]
fn x92_a_card_whose_window_differs_says_so() {
    let fetch = OVERVIEW_JS
        .lines()
        .find(|l| l.contains("totals&by=lane"))
        .expect("the health rate's fetch line");
    assert!(
        fetch.contains("range=15m"),
        "the health rate reads its own fixed window: {fetch}"
    );
    let card = OVERVIEW_JS
        .lines()
        .find(|l| l.contains("q('Healthy'"))
        .expect("the Healthy card line");
    assert!(
        card.contains("last 15 minutes"),
        "the card says the window its counts cover: {card}"
    );
}
