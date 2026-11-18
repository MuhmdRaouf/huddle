use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn x31_the_router_manifest_names_no_mcp_crate() {
    let manifest = fs::read_to_string(repo_root().join("crates/huddle-router/Cargo.toml"))
        .expect("router manifest");
    let dependencies: Vec<&str> = manifest
        .lines()
        .skip_while(|line| line.trim() != "[dependencies]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .collect();
    assert!(!dependencies.is_empty(), "no [dependencies] section found");
    let mcp: Vec<&&str> = dependencies
        .iter()
        .filter(|line| line.trim_start().starts_with("huddle-mcp"))
        .collect();
    assert!(mcp.is_empty(), "the router still depends on {mcp:?}");
}

#[test]
fn x31_mcp_http_lives_in_the_daemon() {
    let root = repo_root();
    assert!(root.join("crates/huddle-daemon/src/mcp_http.rs").is_file());
    assert!(!root.join("crates/huddle-router/src/mcp_http.rs").exists());
}
