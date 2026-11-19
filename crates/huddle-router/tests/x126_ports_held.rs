//! X126: the remaining tests hold the ports they choose from the moment they are chosen.

/// A router rig learns its port from a listener it already holds, so no other binder can take the
/// number in between. A dead-upstream port stays a leased, unbound number held by a `lease()`
/// guard for the whole test, so connects to it are refused. No file here calls `free_port`.
#[test]
fn x126_the_remaining_tests_bind_no_number_chosen_earlier() {
    let router_files = [
        (
            "x45_telemetry.rs",
            include_str!("../../huddle-dashboard/tests/x45_telemetry.rs"),
        ),
        ("x7_request_budget.rs", include_str!("x7_request_budget.rs")),
        (
            "x3_lane_cancel.rs",
            include_str!("../../huddle-dashboard/tests/x3_lane_cancel.rs"),
        ),
        (
            "x105_identity_to_anthropic.rs",
            include_str!("x105_identity_to_anthropic.rs"),
        ),
        ("dispatch_history.rs", include_str!("dispatch_history.rs")),
        ("connect_decrypt.rs", include_str!("connect_decrypt.rs")),
        ("x4_upstream_dial.rs", include_str!("x4_upstream_dial.rs")),
        (
            "c2_hook_closed_stdout.rs",
            include_str!("../../huddle/tests/c2_hook_closed_stdout.rs"),
        ),
    ];
    for (file, source) in router_files {
        assert!(
            !source.contains("free_port"),
            "{file} still picks a port it does not hold"
        );
    }
    let lifecycle = include_str!("../../huddle-daemon/tests/k16_lifecycle.rs");
    let start = lifecycle.find("fn l82_").expect("the l82 test");
    let rest = &lifecycle[start..];
    let end = rest.find("#[test]").unwrap_or(rest.len());
    assert!(
        !rest[..end].contains("free_port"),
        "k16_lifecycle.rs l82 still picks a port it does not hold"
    );
    let dial = include_str!("x4_upstream_dial.rs");
    assert!(
        dial.contains("let dead_lease = lease();"),
        "x4_upstream_dial.rs holds its dead port with a lease"
    );
}
