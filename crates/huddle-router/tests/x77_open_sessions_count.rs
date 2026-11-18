// X77: one count of open sessions on every page.
// The sidebar badge counts open sessions (needs you, working, background, your turn) the same
// way on every page, and the Overview's Running row shows working sessions of the open ones.
use huddle_router::dashboard::PAGE;

const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const OVERVIEW_JS: &str = include_str!("../src/dashboard/pages/overview.js");

#[test]
fn x77_the_badge_does_not_depend_on_the_page() {
    let badge = PAGE
        .lines()
        .find(|l| l.contains("case 'sessions':"))
        .expect("the sessions badge case");
    assert!(
        badge.contains("openSessions()"),
        "the badge counts open sessions, on every page"
    );
    assert!(
        !badge.contains("sessShown"),
        "the badge does not fall back to every session while totals load"
    );
}

#[test]
fn x77_open_sessions_are_the_four_waiting_or_busy_states() {
    assert!(
        CORE_JS.contains("OPEN_STATES=['needs_you','working','background','your_turn']"),
        "one helper names the four open states"
    );
}

#[test]
fn x77_overview_counts_working_only() {
    assert!(
        !OVERVIEW_JS.contains("sstate(s)!=='idle'"),
        "a session waiting for your turn is not working"
    );
    assert!(
        OVERVIEW_JS.contains("openSessions()"),
        "the Overview counts sessions with the one open-sessions helper"
    );
    assert!(
        !OVERVIEW_JS.contains("skey(s)==='working'"),
        "the Running row does not re-derive the open states"
    );
}
