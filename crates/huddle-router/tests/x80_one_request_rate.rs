// X80: one request rate on every page.
// rateNow() in core.js is the request rate: the average of the last 60 seconds of PS. The
// sidebar badge, the Overview's Running row and the Router page all read it and every one of
// them says "last minute"; no page averages its own window.
use huddle_router::dashboard::PAGE;

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const ROUTER_JS: &str = include_str!("../src/dashboard/pages/router.js");
const OVERVIEW_JS: &str = include_str!("../src/dashboard/pages/overview.js");

#[test]
fn x80_the_rate_helper_lives_in_core() {
    assert!(
        CORE_JS.contains("const rateNow="),
        "the shared rate helper lives in core.js"
    );
    assert!(
        !ROUTER_JS.contains("const rateNow="),
        "the Router page no longer defines its own rate"
    );
}

#[test]
fn x80_badge_and_overview_use_it() {
    let badge = PAGE
        .lines()
        .find(|l| l.contains("case 'requests':"))
        .expect("the requests badge case");
    assert!(
        badge.contains("rateNow()"),
        "the badge reads the shared rate helper: {badge}"
    );
    assert!(
        !badge.contains("slice(-10)"),
        "the badge no longer averages its own 10 second window: {badge}"
    );
    assert!(
        badge.contains("average of the last minute"),
        "the badge states its window: {badge}"
    );
    assert!(
        OVERVIEW_JS.contains("rateNow()"),
        "the Overview reads the shared rate helper"
    );
    assert!(
        OVERVIEW_JS.contains("last minute"),
        "the Overview states the rate's window"
    );
    assert!(
        ROUTER_JS.contains("rateNow()") && ROUTER_JS.contains("last minute"),
        "the Router page keeps reading the helper and stating its window"
    );
}
