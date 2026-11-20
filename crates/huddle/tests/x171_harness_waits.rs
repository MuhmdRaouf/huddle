//! X171: every wait in the e2e harness stays at or under the epic's ten seconds.

use std::path::Path;

#[test]
fn x171_no_harness_wait_is_over_ten_seconds() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/e2e_support/mod.rs");
    let source = std::fs::read_to_string(&path).expect("read e2e_support/mod.rs");
    let needle = "Duration::from_secs(";
    let mut over = Vec::new();
    for (number, line) in source.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find(needle) {
            let tail = &rest[at + needle.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(secs) = digits.parse::<u64>()
                && secs > 10
            {
                over.push(format!("line {}: Duration::from_secs({secs})", number + 1));
            }
            rest = tail;
        }
    }
    assert!(
        over.is_empty(),
        "the e2e harness holds a wait over ten seconds: {}",
        over.join(", ")
    );
}
