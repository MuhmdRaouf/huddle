#![allow(dead_code)]

//! Runs a piece of the joined dashboard page in bun with stubs, for the tests that check what the
//! page's own code does.

use std::io::Write;
use std::process::{Command, Stdio};

use huddle_dashboard::PAGE;
use serde_json::Value;

/// The joined page from the first `from` up to (not including) the next `to` after it.
pub fn between(from: &str, to: &str) -> &'static str {
    let start = PAGE
        .find(from)
        .unwrap_or_else(|| panic!("the page holds {from}"));
    let end = start
        + PAGE[start..]
            .find(to)
            .unwrap_or_else(|| panic!("{to} follows {from}"));
    &PAGE[start..end]
}

/// The one page line that holds `needle`.
pub fn line(needle: &str) -> &'static str {
    PAGE.lines()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("the page holds {needle}"))
}

/// Runs `script` in bun and answers the JSON it prints on its last line.
pub fn run(script: &str) -> Value {
    spawn(script, None)
}

/// Runs `script` in bun with the machine zone `zone` (an IANA name such as `Europe/Berlin`).
pub fn run_in_zone(script: &str, zone: &str) -> Value {
    spawn(script, Some(zone))
}

fn spawn(script: &str, zone: Option<&str>) -> Value {
    let mut bun = Command::new("bun");
    if let Some(zone) = zone {
        bun.env("TZ", zone);
    }
    let mut child = bun
        .args(["run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bun is not installed: run `mise run setup`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write the script");
    let out = child.wait_with_output().expect("bun");
    assert!(
        out.status.success(),
        "bun failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or_default();
    serde_json::from_str(last).unwrap_or_else(|e| panic!("json from bun ({e}): {stdout}"))
}
