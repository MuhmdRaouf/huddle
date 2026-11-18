use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn x38_the_entry_files_name_no_dashboard_type() {
    for file in ["server.rs", "dispatch.rs"] {
        let path = repo_root().join("crates/huddle-router/src").join(file);
        let text = fs::read_to_string(&path).expect("router source");
        for needle in ["Dashboard", "crate::dashboard"] {
            assert!(!text.contains(needle), "{file} still names {needle}");
        }
    }
}
