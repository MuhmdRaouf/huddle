mod e2e_support;

use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn huddle(home: &TempHome, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("run")
}

fn config_file(home: &TempHome) -> PathBuf {
    home.root().join(".config/huddle/config.toml")
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn x101_on_off_and_status_edit_the_file() {
    let home = TempHome::new();
    let port = home.router_port();

    let status = huddle(&home, port, &["capture"]);
    assert_eq!(status.status.code(), Some(0), "{}", err(&status));
    assert_eq!(out(&status), "huddle: capture is off\n");

    let on = huddle(&home, port, &["capture", "on"]);
    assert_eq!(on.status.code(), Some(0), "{}", err(&on));
    assert!(
        out(&on).starts_with("huddle: capture is on\n"),
        "{}",
        out(&on)
    );
    let text = fs::read_to_string(config_file(&home)).expect("config");
    assert!(text.starts_with("# huddle settings."), "{text}");
    assert!(text.contains("enabled = true"), "{text}");

    let status = huddle(&home, port, &["capture"]);
    assert_eq!(out(&status), "huddle: capture is on\n");

    let again = huddle(&home, port, &["capture", "on"]);
    assert!(
        out(&again).starts_with("huddle: capture was already on\n"),
        "{}",
        out(&again)
    );

    let off = huddle(&home, port, &["capture", "off"]);
    assert_eq!(out(&off), "huddle: capture is off\n");
    let after = fs::read_to_string(config_file(&home)).expect("config");
    assert!(after.starts_with("# huddle settings."), "{after}");
    assert!(after.contains("enabled = false"), "{after}");
    let again = huddle(&home, port, &["capture", "off"]);
    assert_eq!(out(&again), "huddle: capture was already off\n");
}

#[test]
fn x101_capture_with_a_bad_word_exits_2() {
    let home = TempHome::new();
    let port = home.router_port();
    for args in [&["capture", "maybe"][..], &["capture", "on", "off"][..]] {
        let output = huddle(&home, port, args);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(err(&output), "usage: huddle capture on|off\n");
    }
    assert!(
        !config_file(&home).exists(),
        "a refused word writes nothing"
    );
}

#[test]
fn x101_on_ends_by_saying_where_text_can_be_read_and_who_can_read_it() {
    let home = TempHome::new();
    let port = home.router_port();
    let warning = "anyone who can open those hosts can read it";

    let none = huddle(&home, port, &["capture", "on"]);
    let lines: Vec<String> = out(&none).lines().map(str::to_string).collect();
    assert_eq!(
        &lines[lines.len() - 2..],
        &[
            format!(
                "stored text can be read at http://127.0.0.1:{port}/huddle-router/text?capture=<id>"
            ),
            warning.to_string(),
        ],
        "{lines:?}"
    );

    let added = huddle(&home, port, &["add-dashboard-host", "hub.example.test"]);
    assert_eq!(added.status.code(), Some(0), "{}", err(&added));
    let with = huddle(&home, port, &["capture", "on"]);
    let lines: Vec<String> = out(&with).lines().map(str::to_string).collect();
    assert_eq!(
        &lines[lines.len() - 3..],
        &[
            format!(
                "stored text can be read at http://127.0.0.1:{port}/huddle-router/text?capture=<id>"
            ),
            "stored text can be read at https://hub.example.test/huddle-router/text?capture=<id>"
                .to_string(),
            warning.to_string(),
        ],
        "{lines:?}"
    );
}

#[test]
fn x101_the_running_router_sees_on_within_one_poll() {
    let home = TempHome::new();
    let port = free_port();
    let config_dir = home.root().join(".config/huddle");
    fs::create_dir_all(&config_dir).expect("mkdir");
    fs::write(config_dir.join("providers.toml"), "providers = []\n").expect("providers");
    let state_dir = home.root().join(".local/state/huddle");
    fs::create_dir_all(&state_dir).expect("mkdir state");
    let log = state_dir.join("router.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(["router", "serve"])
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");

    let wait_for = |needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let text = fs::read_to_string(&log).unwrap_or_default();
            if text.contains(needle) {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let started = wait_for("huddle-router: ");
    let on = huddle(&home, port, &["capture", "on"]);
    let seen_on = wait_for("huddle-router: capture on");
    let off = huddle(&home, port, &["capture", "off"]);
    let seen_off = wait_for("huddle-router: capture off");
    let _ = child.kill();
    let _ = child.wait();
    assert!(started, "the router never logged");
    assert_eq!(on.status.code(), Some(0), "{}", err(&on));
    assert_eq!(off.status.code(), Some(0), "{}", err(&off));
    assert!(seen_on, "the router never saw capture on");
    assert!(seen_off, "the router never saw capture off");
}

#[test]
fn x101_a_bad_router_port_leaves_capture_off_and_prints_nothing() {
    let home = TempHome::new();
    let output = Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(["capture", "on"])
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", "nope")
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(output.status.code(), Some(1), "{}", err(&output));
    assert_eq!(out(&output), "");
    let text = fs::read_to_string(config_file(&home)).unwrap_or_default();
    assert!(!text.contains("enabled = true"), "{text}");
    let status = huddle(&home, home.router_port(), &["capture"]);
    assert_eq!(out(&status), "huddle: capture is off\n");
}
