//! S91: a settings file that does not parse is named in the Claude Code session at session start
//! and as the first line of `huddle status` and `huddle router status`: the file, the line and
//! column, and what to do. Never a byte of the file. Both files fine: nothing extra is said.

use huddle_testkit::settle::wait_gone;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::process::Output;
use std::time::Duration;

const KEY: &str = "FAKE-TOKEN-0000";
const BROKEN_CONFIG: &str = "[capture]\nenabled = true\nFAKE-TOKEN-0000 = = 1\n";
const BROKEN_PROVIDERS: &str = "providers = [\"kimi\"\nFAKE-TOKEN-0000 = = 1\n";

fn huddle(home: &TempHome, args: &[&str]) -> Output {
    home.command(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .output()
        .expect("run huddle")
}

fn write(home: &TempHome, name: &str, text: &str) {
    let dir = home.root().join(".config/huddle");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join(name), text).expect("write");
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn all_text(out: &Output) -> String {
    format!("{}{}", stdout(out), String::from_utf8_lossy(&out.stderr))
}

/// Stops the router the hook started, once the detached start that spawned it has ended.
fn settle(home: &TempHome) {
    home.settle_router(Duration::from_secs(10));
    assert!(
        wait_gone(home.root(), "router start --by", Duration::from_secs(10)),
        "the detached router start ended"
    );
    let _ = huddle(home, &["router", "stop"]);
}

#[test]
fn s91_session_start_says_a_config_file_is_broken() {
    let home = TempHome::new();
    let setup = huddle(&home, &["setup", "--install"]);
    assert_eq!(setup.status.code(), Some(0), "{}", all_text(&setup));
    let _ = huddle(&home, &["router", "stop"]);

    let fine = huddle(&home, &["hook", "session-start"]);
    assert_eq!(fine.status.code(), Some(0), "{}", all_text(&fine));
    assert_eq!(stdout(&fine), "", "both files fine: silent");
    settle(&home);

    write(&home, "config.toml", BROKEN_CONFIG);
    write(&home, "providers.toml", BROKEN_PROVIDERS);
    let out = huddle(&home, &["hook", "session-start"]);
    assert_eq!(out.status.code(), Some(0), "{}", all_text(&out));
    let text = stdout(&out);
    assert!(!all_text(&out).contains(KEY), "{text}");
    let message: serde_json::Value =
        serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("one json line: {text}"));
    let said = message["systemMessage"].as_str().expect("systemMessage");
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].starts_with("config.toml does not parse (line 3, column ")
            && lines[0].ends_with(
                ": fix it. Until then huddle serves Claude models only, captures nothing and deletes nothing."
            ),
        "{said}"
    );
    assert!(
        lines[1].starts_with("providers.toml does not parse (line 2, column ")
            && lines[1].ends_with(": fix it. Until then huddle serves Claude models only."),
        "{said}"
    );
    settle(&home);
}

const NEXT_START: &str = ": fix it. At its next start huddle serves Claude models only, captures nothing and deletes nothing.";
const REDUCED: &str =
    ": fix it. Until then huddle serves Claude models only, captures nothing and deletes nothing.";

/// The first stdout line of `huddle status`, run in a fresh git repository of the home.
fn jobs_status_first_line(home: &TempHome) -> String {
    let repo = home.root().join("repo");
    fs::create_dir_all(&repo).expect("mkdir");
    let init = home
        .command("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .output()
        .expect("git init");
    assert!(init.status.success());
    let jobs = home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .arg("status")
        .current_dir(&repo)
        .output()
        .expect("run huddle status");
    assert_eq!(jobs.status.code(), Some(0), "{}", all_text(&jobs));
    assert!(!all_text(&jobs).contains(KEY));
    stdout(&jobs).lines().next().unwrap_or_default().to_owned()
}

fn router_status_first_line(home: &TempHome) -> String {
    let router = huddle(home, &["router", "status"]);
    assert!(!all_text(&router).contains(KEY));
    stdout(&router)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn s91_status_names_the_broken_file() {
    let home = TempHome::new();
    write(&home, "config.toml", BROKEN_CONFIG);

    // No router runs: the sentence says what the next start does.
    for first in [
        router_status_first_line(&home),
        jobs_status_first_line(&home),
    ] {
        assert!(
            first.starts_with("config.toml does not parse (line 3, column ")
                && first.ends_with(NEXT_START),
            "{first}"
        );
    }

    // A router runs on the broken file: both words ask its health answer for the exact mode.
    let start = huddle(&home, &["router", "start"]);
    assert_eq!(start.status.code(), Some(0), "{}", all_text(&start));
    for first in [
        router_status_first_line(&home),
        jobs_status_first_line(&home),
    ] {
        assert!(
            first.starts_with("config.toml does not parse (line 3, column ")
                && first.ends_with(REDUCED),
            "{first}"
        );
    }
    let _ = huddle(&home, &["router", "stop"]);

    write(&home, "config.toml", "[capture]\nenabled = false\n");
    let fine = huddle(&home, &["router", "status"]);
    assert!(
        !all_text(&fine).contains("does not parse"),
        "{}",
        all_text(&fine)
    );
}
