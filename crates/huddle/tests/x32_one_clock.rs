//! X32: the wall clock lives in `huddle-config`; the router keeps none of its own.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_file(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn x32_no_clock_module_or_now_ms_is_left_in_the_router() {
    assert!(workspace_file("crates/huddle-config/src/clock.rs").exists());
    assert!(!workspace_file("crates/huddle-router/src/clock.rs").exists());
    let mut files = Vec::new();
    rust_files(&workspace_file("crates/huddle-router/src"), &mut files);
    assert!(!files.is_empty());
    for file in files {
        let text = fs::read_to_string(&file).expect("read source");
        assert!(
            !text.contains("fn now_ms"),
            "{} defines now_ms",
            file.display()
        );
    }
}

#[test]
fn x32_the_clock_takes_and_gives_u64() {
    assert_eq!(
        huddle_config::clock::iso_utc_ms(0u64),
        "1970-01-01T00:00:00.000Z"
    );
    assert!(huddle_config::clock::now_ms() > 1_700_000_000_000u64);
}
