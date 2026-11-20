//! X195: no router or dashboard test binds a port number it learned before it bound.

use std::fs;
use std::path::{Path, PathBuf};

/// A test file that calls `free_port` and also binds a number held in a variable picks a port,
/// leaves it unbound, and binds it later: another process can take it in between. A listener comes
/// from `bind(0)` or `listen()` and stays held; the number is read from `local_addr` after the
/// bind. A `free_port` kept for a dead-upstream URL never reaches a bind, so it is allowed.
#[test]
fn x195_no_test_binds_a_port_it_released() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut offenders = Vec::new();
    for dir in ["huddle-router/tests", "huddle-dashboard/tests"] {
        for file in rust_files(&crates.join(dir)) {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("x125_") || name.starts_with("x126_") || name.starts_with("x195_") {
                continue;
            }
            let source = fs::read_to_string(&file).expect("read test file");
            if !source.contains("free_port") {
                continue;
            }
            for (n, line) in source.lines().enumerate() {
                if binds_a_variable(line) {
                    offenders.push(format!("{dir}/{name}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "tests bind a port they picked earlier:\n{}",
        offenders.join("\n")
    );
}

/// Answers whether the line calls `bind(` with a variable port: `bind(port)` or
/// `bind(("127.0.0.1", port))`. `bind(0)` and `bind("127.0.0.1:0")` are fine.
fn binds_a_variable(line: &str) -> bool {
    let Some(at) = line.find("bind(") else {
        return false;
    };
    let arg = &line[at + "bind(".len()..];
    if let Some(tuple) = arg.strip_prefix('(') {
        return tuple
            .split_once(',')
            .is_some_and(|(_, port)| starts_with_letter(port.trim_start()));
    }
    starts_with_letter(arg)
}

fn starts_with_letter(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| p.extension().is_some_and(|e| e == "rs"));
    files.sort();
    files
}
