use std::fs;
use std::path::PathBuf;

fn source(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(rel)).expect("read source")
}

#[test]
fn x35_neither_caller_spells_out_the_sequence() {
    for rel in [
        "crates/huddle/src/words/run.rs",
        "crates/huddle-mcp/src/tools/delegation.rs",
    ] {
        let text = source(rel);
        assert!(text.contains("launch("), "{rel} does not call launch");
        assert!(
            !text.contains("driver::submit"),
            "{rel} spells out the launch sequence"
        );
    }
}
