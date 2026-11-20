use std::fs;
use std::path::PathBuf;

fn router_src(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../huddle-router/src")
        .join(file);
    fs::read_to_string(&path).unwrap_or_default()
}

fn dashboard_src(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../huddle-dashboard/src")
        .join(file);
    fs::read_to_string(&path).unwrap_or_default()
}

#[test]
fn x37_live_rs_is_the_recorder_only() {
    let views = dashboard_src("live_view.rs");
    assert!(
        views.contains("pub fn snapshot"),
        "live_view.rs must hold `pub fn snapshot`"
    );
    let live = router_src("live.rs");
    assert!(!live.is_empty(), "live.rs must exist");
    assert!(
        !live.contains("pub fn snapshot"),
        "live.rs still shapes snapshots"
    );
    assert!(
        !live.contains("pub struct Snapshot"),
        "live.rs still defines Snapshot"
    );
    let code_lines = live
        .lines()
        .take_while(|line| line.trim() != "#[cfg(test)]")
        .count();
    assert!(
        code_lines < 800,
        "live.rs holds {code_lines} lines above its tests"
    );
}
