//! No test is ignored. A timing budget is compiled for the release build only and runs in
//! `mise run test:timing`; every other test runs in every build.

use std::fs;
use std::path::{Path, PathBuf};

// Spelled in pieces so this file does not match itself.
const IGNORE_ATTRIBUTE: &str = concat!("#[", "ignore");
const CFG_ATTR: &str = concat!("cfg_", "attr(");
const IGNORE_WORD: &str = concat!("ign", "ore");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

// A `cfg_attr(` reaches to its closing `)]`, which rustfmt puts on a later line when it wraps one.
fn ignored_lines(path: &Path, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let ignored = line.contains(IGNORE_ATTRIBUTE)
            || line.find(CFG_ATTR).is_some_and(|start| {
                let mut attribute = line[start..].to_string();
                for next in &lines[at + 1..] {
                    if attribute.contains(")]") {
                        break;
                    }
                    attribute.push_str(next);
                }
                let attribute = attribute.split(")]").next().unwrap_or_default();
                attribute.contains(IGNORE_WORD)
            });
        if ignored {
            found.push(format!("{}:{}: {}", path.display(), at + 1, line.trim()));
        }
    }
    found
}

#[test]
fn g05_no_test_in_the_workspace_is_ignored() {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    files.sort();
    let mut found = Vec::new();
    for path in &files {
        let text = fs::read_to_string(path).unwrap();
        let relative = path.strip_prefix(&root).unwrap_or(path);
        found.extend(ignored_lines(relative, &text));
    }
    assert!(
        found.is_empty(),
        "ignored tests: compile a timing budget with #[cfg(not(debug_assertions))] and run it in `mise run test:timing`\n{}",
        found.join("\n")
    );
}

#[test]
fn g05_the_scanner_sees_both_forms_and_passes_a_release_only_test() {
    let path = Path::new("crates/x/tests/a.rs");
    let plain = format!("{IGNORE_ATTRIBUTE}]\nfn a() {{}}\n");
    assert_eq!(
        ignored_lines(path, &plain),
        vec![format!("crates/x/tests/a.rs:1: {IGNORE_ATTRIBUTE}]")]
    );
    let reasoned = format!("#[test]\n{IGNORE_ATTRIBUTE} = \"slow\"]\n");
    assert_eq!(ignored_lines(path, &reasoned).len(), 1);
    let debug_only = format!("#[{CFG_ATTR}debug_assertions, {IGNORE_WORD} = \"release\")]\n");
    assert_eq!(ignored_lines(path, &debug_only).len(), 1);
    let wrapped = format!(
        "#[{CFG_ATTR}\n    debug_assertions,\n    {IGNORE_WORD} = \"a long reason\"\n)]\nfn a() {{}}\n"
    );
    assert_eq!(
        ignored_lines(path, &wrapped),
        vec![format!("crates/x/tests/a.rs:1: #[{CFG_ATTR}")]
    );
    let release_only = "#[test]\n#[cfg(not(debug_assertions))]\nfn budget() {}\n";
    assert!(ignored_lines(path, release_only).is_empty());
}
