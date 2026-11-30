//! `huddle provider <p> models`: the listing, the picks and their undo, against the real binary
//! in a temp home, with an in-process fake for the provider's list URL.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};

/// A made-up key; it must never reach stdout or stderr.
const KEY: &str = "sk-x238-made-up-key-0123456789";
const LIST: &str = r#"{"data":[{"id":"kimi-k9"},{"id":"kimi-k3.1-pro"},{"id":"moonshot-v1-8k"}]}"#;

fn huddle(home: &TempHome, args: &[&str], base_url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("KIMI_BASE_URL", base_url)
        .env("KIMI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn fake_list(status: u16, body: &'static str) -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| Step::answer(status, body)))
}

/// A base URL nothing listens on.
fn dead_url() -> String {
    format!("http://127.0.0.1:{}", free_port())
}

fn config_dir(home: &TempHome) -> PathBuf {
    home.root().join(".config/huddle")
}

fn enable_kimi(home: &TempHome) {
    huddle_config::providers_file::set_enabled(&config_dir(home), "kimi", true).expect("enable");
}

fn settings(home: &TempHome) -> PathBuf {
    home.root().join(".claude/settings.json")
}

fn agent(home: &TempHome, id: &str) -> PathBuf {
    home.root().join(".claude/agents").join(format!("{id}.md"))
}

fn chosen(home: &TempHome) -> Option<Vec<String>> {
    huddle_config::models_file::chosen(&config_dir(home), "kimi").expect("models.toml")
}

#[test]
fn x238_models_lists_the_live_list() {
    let home = TempHome::new();
    let fake = fake_list(200, LIST);
    let out = huddle(&home, &["provider", "kimi", "models"], &fake.url());
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.contains("list: live from Moonshot Kimi\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("kimi-"), "no id: {stdout}");
    assert!(stdout.contains("[x] Kimi K3.1 Pro\n"), "{stdout}");
    assert!(stdout.contains("[ ] Kimi K9  new\n"), "{stdout}");
    assert!(!stdout.contains("moonshot"), "{stdout}");
    assert!(
        stdout
            .contains("pick: huddle provider kimi models add \"Kimi K9\"\nopen in your browser: "),
        "{stdout}"
    );
    let asked = fake.requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].path, "/v1/models");
    assert_eq!(chosen(&home), None, "a listing writes nothing");
}

#[test]
fn x238_a_dead_upstream_lists_built_in() {
    let home = TempHome::new();
    let out = huddle(&home, &["provider", "kimi", "models"], &dead_url());
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.contains("list: built-in (the live list is unknown)\n"),
        "{stdout}"
    );
    assert!(stdout.contains("[x] Kimi K3.1 Pro\n"), "{stdout}");
    assert!(stdout.contains("[ ] Kimi K2.6\n"), "{stdout}");
}

#[test]
fn x238_add_puts_the_model_in_settings_and_agents() {
    let home = TempHome::new();
    enable_kimi(&home);
    let out = huddle(
        &home,
        &["provider", "kimi", "models", "add", "kimi-k9"],
        &dead_url(),
    );
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert_eq!(
        chosen(&home),
        Some(vec!["kimi-k3.1-pro".to_owned(), "kimi-k9".to_owned()])
    );
    let json = fs::read_to_string(settings(&home)).expect("settings.json");
    assert!(json.contains("\"kimi-k9\""), "{json}");
    assert!(json.contains("\"kimi-k3.1-pro\""), "{json}");
    assert!(agent(&home, "kimi-k9").exists());
    assert!(agent(&home, "kimi-k3.1-pro").exists());
    assert!(
        stdout.ends_with("Restart Claude Code to see the change in /model.\n"),
        "{stdout}"
    );

    let again = huddle(
        &home,
        &["provider", "kimi", "models", "add", "kimi-k9"],
        &dead_url(),
    );
    let again_out = text(&again.stdout);
    assert_eq!(again.status.code(), Some(0));
    assert!(!again_out.contains("Restart Claude Code"), "{again_out}");

    let refused = huddle(
        &home,
        &["provider", "kimi", "models", "add", "glm-5.4"],
        &dead_url(),
    );
    assert_eq!(refused.status.code(), Some(1));
    let line = text(&refused.stderr);
    assert!(
        line.starts_with("model 1 is not a Moonshot Kimi model huddle lists; the names are: ")
            && line.contains("Kimi K3")
            && !line.contains("glm"),
        "{line}"
    );
    assert_eq!(
        chosen(&home),
        Some(vec!["kimi-k3.1-pro".to_owned(), "kimi-k9".to_owned()])
    );

    let json_before = fs::read(settings(&home)).expect("settings.json");
    for bad in ["kimi-a/../b", "kimi-..", "kimi-\"x", "kimi-a\\b"] {
        let refused = huddle(
            &home,
            &["provider", "kimi", "models", "add", "kimi-k2.6", bad],
            &dead_url(),
        );
        assert_eq!(refused.status.code(), Some(1), "{bad}");
        let line = text(&refused.stderr);
        assert!(
            line.starts_with("model 2 is not a Moonshot Kimi model huddle lists; the names are: ")
                && !line.contains(bad),
            "{line}"
        );
        assert!(text(&refused.stdout).is_empty(), "{bad}");
    }
    assert_eq!(
        chosen(&home),
        Some(vec!["kimi-k3.1-pro".to_owned(), "kimi-k9".to_owned()])
    );
    assert_eq!(
        fs::read(settings(&home)).expect("settings.json"),
        json_before
    );
}

#[test]
fn x238_remove_the_last_leaves_none() {
    let home = TempHome::new();
    enable_kimi(&home);
    let out = huddle(
        &home,
        &["provider", "kimi", "models", "remove", "kimi-k3.1-pro"],
        &dead_url(),
    );
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert_eq!(chosen(&home), Some(Vec::new()));
    assert!(!agent(&home, "kimi-k3.1-pro").exists());
    let json = fs::read_to_string(settings(&home)).unwrap_or_default();
    assert!(!json.contains("kimi-"), "{json}");
    let listing = huddle(&home, &["provider", "kimi", "models"], &dead_url());
    let listed = text(&listing.stdout);
    assert!(listed.contains("[ ] Kimi K3.1 Pro\n"), "{listed}");
    assert!(!listed.contains("[x]"), "{listed}");
}

#[test]
fn x238_uninstall_after_picks_restores_settings_bytes() {
    let home = TempHome::new();
    enable_kimi(&home);
    let before =
        b"{ \"theme\":\"dark\" ,\n\n  \"availableModels\" : [\"sonnet\"],\"x\":{\"y\" :1}}\n\n";
    fs::write(settings(&home), before).expect("write settings");
    for args in [
        &["provider", "kimi", "models", "add", "kimi-k9", "kimi-k2.6"][..],
        &["provider", "kimi", "models", "set", "kimi-k2.6", "kimi-k8"][..],
        &["provider", "kimi", "models", "remove", "kimi-k8"][..],
    ] {
        let out = huddle(&home, args, &dead_url());
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let picked = fs::read_to_string(settings(&home)).expect("settings.json");
    assert!(picked.contains("kimi-k2.6"), "{picked}");
    let out = huddle(&home, &["uninstall"], &dead_url());
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stdout));
    assert_eq!(fs::read(settings(&home)).expect("settings.json"), before);
    assert!(!agent(&home, "kimi-k2.6").exists());
}

#[test]
fn x238_the_key_never_reaches_stdout_or_stderr() {
    let home = TempHome::new();
    enable_kimi(&home);
    let fake = fake_list(200, LIST);
    let refusing = fake_list(401, "{}");
    let runs = [
        huddle(&home, &["provider", "kimi", "models"], &fake.url()),
        huddle(&home, &["provider", "kimi", "models"], &refusing.url()),
        huddle(
            &home,
            &["provider", "kimi", "models", "add", KEY],
            &fake.url(),
        ),
        huddle(
            &home,
            &["provider", "kimi", "models", "add", "kimi-k9"],
            &fake.url(),
        ),
        huddle(
            &home,
            &["provider", "kimi", "models", "bogus", KEY],
            &fake.url(),
        ),
    ];
    for out in &runs {
        let both = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(!both.contains(KEY), "{both}");
    }
    assert_eq!(
        fake.requests()[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
}
