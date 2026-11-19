const ROUTER_JS: &str = include_str!("../src/dashboard/pages/router.js");

#[test]
fn x89_a_failing_providers_check_stays_failing() {
    assert!(
        ROUTER_JS.contains("function routerChecks"),
        "the router page builds its check rows through routerChecks"
    );
    assert!(
        !ROUTER_JS.contains("level:'pass'"),
        "routerChecks never upgrades the daemon's providers check: a fail or warn is shown as it is"
    );
    assert!(
        ROUTER_JS.contains("Lanes serving now: "),
        "live lanes appear as extra detail on a passing providers check"
    );
}
