//! X39: the dashboard page and its build live in `huddle-dashboard`, so a page edit never
//! rebuilds the router.

use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn x39_a_page_edit_cannot_rebuild_the_router() {
    let repo = repo();
    let router = repo.join("crates/huddle-router");
    assert!(
        !router.join("build.rs").exists(),
        "the router has a build script"
    );
    assert!(
        !router.join("build_support").exists(),
        "the router keeps build_support"
    );
    assert!(
        !router.join("src/dashboard").exists(),
        "the router keeps the page files"
    );

    let page = repo.join("crates/huddle-dashboard");
    assert!(
        page.join("build.rs").is_file(),
        "huddle-dashboard has no build.rs"
    );
    assert!(
        page.join("src/dashboard/core.js").is_file(),
        "huddle-dashboard has no page files"
    );

    let manifest = std::fs::read_to_string(router.join("Cargo.toml")).expect("router manifest");
    let build_section = manifest
        .split("[build-dependencies]")
        .nth(1)
        .map(|rest| rest.split("\n[").next().unwrap_or(""))
        .unwrap_or("");
    assert!(
        !build_section.contains("flate2"),
        "the router still builds with flate2"
    );
}
