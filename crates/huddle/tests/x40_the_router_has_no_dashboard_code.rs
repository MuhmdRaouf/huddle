//! X40: the dashboard's answers and views live in `huddle-dashboard`; the router crate has none
//! of them and does not depend on it.

use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn dependencies_of(manifest: &str) -> &str {
    manifest
        .split("[dependencies]")
        .nth(1)
        .map(|rest| rest.split("\n[").next().unwrap_or(""))
        .unwrap_or("")
}

#[test]
fn x40_no_dashboard_module_is_left_in_the_router() {
    let repo = repo();
    let router = repo.join("crates/huddle-router");
    let dashboard = repo.join("crates/huddle-dashboard");
    for module in [
        "dashboard.rs",
        "history_view.rs",
        "history_cache.rs",
        "join.rs",
        "quota.rs",
        "live_view.rs",
    ] {
        assert!(
            !router.join("src").join(module).exists(),
            "the router still has {module}"
        );
        assert!(
            dashboard.join("src").join(module).is_file(),
            "huddle-dashboard has no {module}"
        );
    }

    let router_manifest =
        std::fs::read_to_string(router.join("Cargo.toml")).expect("router manifest");
    assert!(
        !dependencies_of(&router_manifest)
            .lines()
            .any(|line| line.starts_with("huddle-dashboard")),
        "the router depends on huddle-dashboard"
    );
    let dashboard_manifest =
        std::fs::read_to_string(dashboard.join("Cargo.toml")).expect("dashboard manifest");
    assert!(
        dependencies_of(&dashboard_manifest)
            .lines()
            .any(|line| line.starts_with("huddle-router")),
        "huddle-dashboard does not depend on huddle-router"
    );
}
