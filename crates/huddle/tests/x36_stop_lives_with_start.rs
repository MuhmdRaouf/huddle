use std::fs;
use std::path::PathBuf;

fn source(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).unwrap_or_default()
}

#[test]
fn x36_the_stop_core_is_in_the_daemon() {
    let core = source("crates/huddle-daemon/src/stop.rs");
    assert!(core.contains("fn decide"), "the daemon has no stop core");
    let word = source("crates/huddle/src/words/router/stop.rs");
    assert!(!word.contains("fn decide"), "the word still decides");
    assert!(word.lines().count() < 120, "the word is not a thin shell");
}
