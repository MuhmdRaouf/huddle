//! The CI `rust` path filter covers every file the Rust suite reads (ticket S48).
//!
//! The `plan` job of `.github/workflows/ci.yml` turns the test jobs on only when a path of its
//! `rust` filter changed. The e2e and guard tests read the installer, the hooks, the command
//! texts, the README, the docs, the changelog, `release/` and `scripts/`: a change to one of
//! them alone must run the suite.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

/// The patterns listed under `rust:` in the paths-filter `filters` block, quotes removed.
fn rust_filter(workflow: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    let mut indent = None;
    for line in workflow.lines() {
        let trimmed = line.trim();
        let depth = line.len() - line.trim_start().len();
        match indent {
            None if trimmed == "rust:" => indent = Some(depth),
            Some(outer) if depth <= outer => break,
            Some(_) => match trimmed.strip_prefix("- ") {
                Some(pattern) => patterns.push(pattern.trim_matches('\'').to_string()),
                None => break,
            },
            None => {}
        }
    }
    patterns
}

/// Whether `path` matches `pattern`: an exact path, or a `dir/**` prefix.
fn matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix("/**") {
        Some(dir) => path.starts_with(&format!("{dir}/")),
        None => pattern == path,
    }
}

#[test]
fn s48_rust_filter_covers_every_file_the_suite_reads() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let filter = rust_filter(&workflow);
    assert!(!filter.is_empty(), "s48: no `rust:` filter found in ci.yml");
    let read_by_tests = [
        "plugin/dist/run",
        "plugin/hooks/hooks.json",
        "plugin/commands/setup.md",
        "README.md",
        "docs/INCIDENTS.md",
        "CHANGELOG.md",
        "release/e2e-tests",
        "scripts/pins-check.js",
    ];
    let missed: Vec<&str> = read_by_tests
        .into_iter()
        .filter(|path| !filter.iter().any(|pattern| matches(pattern, path)))
        .collect();
    assert!(
        missed.is_empty(),
        "s48: a change to only these files runs no Rust test in CI: {missed:?}; rust filter: {filter:?}"
    );
}
