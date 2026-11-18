//! x34: the reload watchers live in the daemon, not the router.

use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn x34_reload_is_a_daemon_module() {
    let root = repo_root();
    assert!(
        root.join("crates/huddle-daemon/src/reload.rs").exists(),
        "crates/huddle-daemon/src/reload.rs must exist"
    );
    // The path is built in parts so this file itself carries no stale module path.
    let router_reload = root.join("crates/huddle-router/src").join("reload.rs");
    assert!(
        !router_reload.exists(),
        "the router must not keep a reload.rs module file"
    );
    let lib = fs::read_to_string(root.join("crates/huddle-router/src/lib.rs"))
        .expect("read huddle-router lib.rs");
    assert!(
        !lib.lines().any(|line| line.trim() == "pub mod reload;"),
        "huddle-router lib.rs must not declare `pub mod reload;`"
    );
}
