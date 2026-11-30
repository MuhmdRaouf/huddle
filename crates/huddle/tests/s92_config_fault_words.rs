//! S92: the words that read or write config.toml name a broken file by its key and line, never a
//! value or a key that is not a plain word, and the writers refuse it without changing a byte.

use huddle_testkit::settle::wait_gone;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

const KEY: &str = "FAKE-TOKEN-0000";

fn huddle(home: &TempHome, args: &[&str]) -> Output {
    home.command(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .output()
        .expect("run huddle")
}

fn config(home: &TempHome) -> PathBuf {
    home.root().join(".config/huddle/config.toml")
}

fn write(home: &TempHome, text: &str) {
    fs::create_dir_all(config(home).parent().expect("parent")).expect("mkdir");
    fs::write(config(home), text).expect("write");
}

fn all_text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn s92_the_fault_never_shows_a_value() {
    let cases = [
        (
            "# my settings\n[history]\nkeep_days = \"FAKE-TOKEN-0000\"\n",
            "config.toml: wrong type for \"keep_days\" in [history] (line 3)",
        ),
        (
            "# my settings\n[capture]\n\"FAKE-TOKEN-0000.x\" = 1\n",
            "config.toml: unknown key in [capture] (line 3, column ",
        ),
    ];
    for (text, named) in cases {
        let home = TempHome::new();
        write(&home, text);
        let status = huddle(&home, &["router", "status"]);
        let first = String::from_utf8_lossy(&status.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        assert!(first.starts_with(named), "{}", all_text(&status));

        let shown = huddle(&home, &["capture"]);
        assert_eq!(shown.status.code(), Some(0), "{}", all_text(&shown));
        assert!(all_text(&shown).contains(named), "{}", all_text(&shown));
        for args in [
            &["capture", "on"][..],
            &["capture", "off"][..],
            &["add-dashboard-host", "hub.example"][..],
            &["remove-dashboard-host", "hub.example"][..],
        ] {
            let out = huddle(&home, args);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {}", all_text(&out));
            assert!(
                all_text(&out).contains(named),
                "{args:?}: {}",
                all_text(&out)
            );
            assert!(
                !all_text(&out).contains(KEY),
                "{args:?}: {}",
                all_text(&out)
            );
            assert_eq!(
                fs::read_to_string(config(&home)).expect("read"),
                text,
                "{args:?}"
            );
        }
        for out in [&status, &shown] {
            assert!(!all_text(out).contains(KEY), "{}", all_text(out));
        }
    }
}

#[test]
fn s92_session_start_names_the_unknown_key() {
    let home = TempHome::new();
    let setup = huddle(&home, &["setup", "--install"]);
    assert_eq!(setup.status.code(), Some(0), "{}", all_text(&setup));
    let _ = huddle(&home, &["router", "stop"]);
    write(
        &home,
        // Keys are checked in sorted order: `keepdays` is named before `max_mb`.
        "[capture]\nkeepdays = 30\nmax_mb = \"FAKE-TOKEN-0000\"\n",
    );
    let out = huddle(&home, &["hook", "session-start"]);
    assert_eq!(out.status.code(), Some(0), "{}", all_text(&out));
    let text = all_text(&out);
    assert!(
        text.contains("config.toml: unknown key \\\"keepdays\\\" in [capture] (line 2)"),
        "{text}"
    );
    assert!(!text.contains(KEY), "{text}");
    home.settle_router(Duration::from_secs(10));
    assert!(wait_gone(
        home.root(),
        "router start --by",
        Duration::from_secs(10)
    ));
    let _ = huddle(&home, &["router", "stop"]);
}

#[test]
fn s92_the_writers_keep_a_good_file_and_its_comments() {
    let home = TempHome::new();
    write(
        &home,
        "# hosts I trust\n[dashboard]\nhosts = [] # none yet\n\n[capture]\n# off for now\nenabled = false\n",
    );
    assert_eq!(
        huddle(&home, &["add-dashboard-host", "hub.example"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(huddle(&home, &["capture", "on"]).status.code(), Some(0));
    let text = fs::read_to_string(config(&home)).expect("read");
    assert!(
        text.contains("# hosts I trust") && text.contains("# off for now"),
        "{text}"
    );
    assert!(
        text.contains("\"hub.example\"") && text.contains("enabled = true"),
        "{text}"
    );
    let status = huddle(&home, &["router", "status"]);
    assert!(
        !all_text(&status).contains("does not parse"),
        "{}",
        all_text(&status)
    );
    assert!(
        !all_text(&status).contains("config.toml:"),
        "{}",
        all_text(&status)
    );
}
