//! X41: the dashboard's data feed lives in `huddle-dashboard`; the daemon depends on none of the
//! crates only the feed reads.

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
fn x41_the_daemon_manifest_names_no_feed_crates() {
    let repo = repo();
    let daemon = repo.join("crates/huddle-daemon");
    let manifest = std::fs::read_to_string(daemon.join("Cargo.toml")).expect("daemon manifest");
    for name in ["huddle-harness", "huddle-jobs", "huddle-keystore"] {
        assert!(
            !dependencies_of(&manifest)
                .lines()
                .any(|line| line.starts_with(name)),
            "the daemon depends on {name}"
        );
    }
    assert!(
        !daemon.join("src/dashboard_inputs.rs").exists(),
        "the daemon still has dashboard_inputs.rs"
    );
    assert!(
        !daemon.join("src/checks").exists(),
        "the daemon still has the checks folder"
    );
    assert!(
        repo.join("crates/huddle-dashboard/src/feed").is_dir(),
        "huddle-dashboard has no feed folder"
    );
}
