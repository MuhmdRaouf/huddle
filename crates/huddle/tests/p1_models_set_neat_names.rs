//! P1: `huddle provider zai models set` writes each picked model to `/model` under a neat name,
//! GLM 5.4 under its plain id, against the real binary in a temp home with a fake list URL.

use std::fs;
use std::process::{Command, Output, Stdio};

use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::temp_home::TempHome;
use serde_json::Value;

/// A made-up key; it must never reach stdout or stderr.
const KEY: &str = "sk-p1-made-up-key-0123456789";
const LIST: &str = r#"{"data":[{"id":"glm-5.4"},{"id":"glm-5.3"},{"id":"glm-5.3-flash"},{"id":"glm-5.3-flashx"}]}"#;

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

#[test]
fn p1_models_set_writes_neat_names_and_the_plain_glm_5_4_id() {
    let home = TempHome::new();
    let fake = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(|_, _| Step::answer(200, LIST)));
    huddle_config::providers_file::set_enabled(&home.root().join(".config/huddle"), "zai", true)
        .expect("enable");

    let args = [
        "provider",
        "zai",
        "models",
        "set",
        "glm-5.4",
        "glm-5.3-flash",
        "glm-5.3-flashx",
    ];
    let out = huddle(&home, &args, &fake.url());
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains(KEY) && !stderr.contains(KEY));

    let settings = fs::read_to_string(home.root().join(".claude/settings.json")).expect("settings");
    assert!(!settings.contains("[1m]"), "{settings}");
    let doc: Value = serde_json::from_str(&settings).expect("json");
    let rows: Vec<(String, String)> = doc["modelPicker"]["options"]
        .as_array()
        .expect("options")
        .iter()
        .map(|row| {
            (
                row["model"].as_str().unwrap_or("").to_string(),
                row["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let want: Vec<(String, String)> = [
        ("glm-5.4", "GLM 5.4"),
        ("glm-5.3-flash", "GLM 5.3 Flash"),
        ("glm-5.3-flashx", "GLM 5.3 Flashx"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(rows, want, "{settings}");

    let agent = fs::read_to_string(home.root().join(".claude/agents/glm-5.4.md")).expect("agent");
    assert!(agent.contains("\nmodel: glm-5.4\n"), "{agent}");
}
