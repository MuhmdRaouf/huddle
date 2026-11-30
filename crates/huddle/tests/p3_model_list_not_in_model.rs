//! `huddle provider <p> models` right after an upgrade: the newest built-in model is chosen but
//! `/model` still holds only the rows an earlier huddle wrote. The list says so, and the `add`
//! it names writes the row. Real binary, temp home, a provider list URL nothing listens on.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use huddle_testkit::{ports::free_port, temp_home::TempHome};

/// A made-up key, so the list never asks the OS keystore.
const KEY: &str = "sk-p3-made-up-key-0123456789";

/// What `/model` held before the upgrade: two zai rows, none of them the newest built-in.
const OLD_SETTINGS: &str = r#"{
  "modelPicker": {
    "options": [
      {"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": "claude-opus-5-5"},
      {"model": "glm-5.3-flash", "label": "GLM 5.3 Flash", "behavesAs": "claude-opus-5-5"}
    ]
  }
}
"#;

fn huddle(home: &TempHome, args: &[&str], base_url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("ZAI_BASE_URL", base_url)
        .env("ZAI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn settings(home: &TempHome) -> PathBuf {
    home.root().join(".claude/settings.json")
}

/// The listing's lines without the tick list's link, after checking it ran cleanly.
fn listing(home: &TempHome, url: &str) -> Vec<String> {
    let out = huddle(home, &["provider", "zai", "models"], url);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    let mut lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
    let link = lines.pop().unwrap_or_default();
    assert!(link.starts_with("open in your browser: "), "{stdout}");
    lines
}

#[test]
fn p3_a_just_upgraded_list_says_the_newest_is_not_in_model_yet() {
    let home = TempHome::new();
    let url = format!("http://127.0.0.1:{}", free_port());
    let config = home.root().join(".config/huddle");
    huddle_config::providers_file::set_enabled(&config, "zai", true).expect("enable");
    fs::create_dir_all(home.root().join(".claude")).expect("claude dir");
    fs::write(settings(&home), OLD_SETTINGS).expect("settings");

    let lines = listing(&home, &url);
    let newest: Vec<&String> = lines
        .iter()
        .filter(|line| line.starts_with("[x] glm-5.4"))
        .collect();
    assert_eq!(newest.len(), 1, "{lines:#?}");
    assert!(
        newest[0].contains("  GLM 5.4") && newest[0].ends_with("  not in /model yet"),
        "{lines:#?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("not in /model yet; write it: huddle provider zai models add glm-5.4"),
        "{lines:#?}"
    );
    assert_eq!(
        fs::read_to_string(settings(&home)).expect("settings"),
        OLD_SETTINGS,
        "a listing writes nothing"
    );

    let add = huddle(
        &home,
        &["provider", "zai", "models", "add", "glm-5.4"],
        &url,
    );
    assert_eq!(add.status.code(), Some(0), "{}", text(&add.stderr));

    let lines = listing(&home, &url);
    assert!(
        lines.iter().all(|line| !line.contains("not in /model yet")),
        "{lines:#?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("pick: huddle provider zai models add <id>"),
        "{lines:#?}"
    );
}
