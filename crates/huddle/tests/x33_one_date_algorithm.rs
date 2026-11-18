//! X33: the clock functions live in one place, `huddle-config`'s `clock` module.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn x33_each_clock_function_is_defined_once() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).expect("crates dir").flatten() {
        rust_files(&entry.path().join("src"), &mut files);
    }
    for name in ["fn now_ms(", "fn civil_from_days(", "fn days_from_civil("] {
        let mut found: Vec<String> = Vec::new();
        for file in &files {
            let text = fs::read_to_string(file).expect("read source");
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for _ in code.lines().filter(|line| line.contains(name)) {
                found.push(file.to_string_lossy().replace('\\', "/"));
            }
        }
        assert_eq!(found.len(), 1, "{name} defined in {found:?}");
        assert!(
            found[0].ends_with("huddle-config/src/clock.rs"),
            "{name} defined in {found:?}"
        );
    }
}
