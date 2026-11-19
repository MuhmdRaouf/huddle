//! X125: the ports the router tests choose are held from the moment they are chosen.

/// The k16 and k18 rigs learn their router port from a listener they already hold, so no other
/// binder can take it in between (`bind(0)` plus `local_addr`, no `free_port`). A dead-upstream
/// port must stay unbound for its connects to be refused, so it stays a leased, unbound number:
/// `lease(` names the guard that holds it for the whole test, and the test binds the number only
/// when it serves it, under that lease. The scan allows the lease scheme only at those
/// dead-upstream sites, listed by file and line, and allows `free_port(` nowhere.
#[test]
fn x125_the_router_tests_bind_no_number_chosen_earlier() {
    let dispatch = include_str!("dispatch.rs");
    assert!(
        !dispatch.contains(r#"std::net::TcpListener::bind(("127.0.0.1", taken))"#),
        "dispatch.rs still binds its taken port after choosing it"
    );
    let k18 = include_str!("../../huddle-dashboard/tests/k18_router_events.rs");
    let k16 = include_str!("k16_failure_logs.rs");
    let files = [
        ("k18_router_events.rs", k18, vec![137]),
        ("k16_failure_logs.rs", k16, vec![92, 216, 243]),
    ];
    for (file, source, sites) in files {
        let mut found = numbered_lines(source, "free_port(");
        found.extend(numbered_lines(source, "lease("));
        found.sort_unstable();
        found.dedup();
        assert_eq!(
            found, sites,
            "{file}: the lease scheme appears outside the dead-upstream sites"
        );
        for line in &sites {
            let text = source.lines().nth(line - 1).expect("a listed line");
            assert!(
                text.contains("lease("),
                "{file}:{line}: the dead-upstream site holds its lease"
            );
        }
    }
}

/// The 1-based numbers of the lines of `source` that contain `token`.
fn numbered_lines(source: &str, token: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(token))
        .map(|(n, _)| n + 1)
        .collect()
}
