//! Q1: a model list shows only the models huddle knows out of the provider's live list, plus a
//! picked one huddle does not know; `add` and the dashboard's tick still take any id the lane
//! claims. Against the real binary in a temp home, with an in-process fake for the list URL.

mod e2e_support;

use std::process::{Command, Output, Stdio};

use e2e_support::{Daemon, Reply, request};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use serde_json::Value;

/// A made-up key; it must never reach an answer or the output.
const KEY: &str = "sk-q1-made-up-key-0123456789";
/// Two ids huddle knows, two it does not, one no lane claims.
const LIST: &str = r#"{"data":[{"id":"kimi-k9"},{"id":"kimi-k3.1-pro"},{"id":"kimi-k8"},{"id":"kimi-k2.6"},{"id":"moonshot-v1-8k"}]}"#;

fn fake_list() -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(|_, _| Step::answer(200, LIST)))
}

fn huddle(home: &TempHome, args: &[&str], base_url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", free_port().to_string())
        .env("KIMI_BASE_URL", base_url)
        .env("KIMI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn q1_the_printed_list_shows_known_ids_and_a_picked_unknown_one() {
    let home = TempHome::new();
    huddle_config::providers_file::set_enabled(&home.root().join(".config/huddle"), "kimi", true)
        .expect("enable kimi");
    let fake = fake_list();

    let add = huddle(
        &home,
        &["provider", "kimi", "models", "add", "kimi-k9"],
        &fake.url(),
    );
    assert_eq!(add.status.code(), Some(0), "{}", text(&add.stderr));
    let refused = huddle(
        &home,
        &["provider", "kimi", "models", "add", "moonshot-v1-8k"],
        &fake.url(),
    );
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stdout));

    let out = huddle(&home, &["provider", "kimi", "models"], &fake.url());
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    let rows: Vec<&str> = stdout.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(
        rows,
        [
            "[x] kimi-k9  no price",
            "[x] kimi-k3.1-pro  Kimi K3.1 Pro  no price",
            "[ ] kimi-k2.6  Kimi K2.6",
        ],
        "{stdout}"
    );
    assert!(!stdout.contains("kimi-k8"), "{stdout}");
    assert!(!stdout.contains(KEY), "{stdout}");
}

fn read_list(port: u16) -> Reply {
    request(port, "GET", "/huddle-router/models?provider=kimi", &[], b"")
}

fn tick(port: u16, body: &str) -> Reply {
    let origin = format!("http://127.0.0.1:{port}");
    request(
        port,
        "POST",
        "/huddle-router/models",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
            ("Sec-Fetch-Site", "same-origin"),
        ],
        body.as_bytes(),
    )
}

fn listed(reply: &Reply) -> Vec<(String, bool)> {
    let json: Value =
        serde_json::from_str(&reply.body).unwrap_or_else(|e| panic!("{e}: {}", reply.body));
    json["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| {
            (
                m["id"].as_str().expect("id").to_owned(),
                m["picked"] == true,
            )
        })
        .collect()
}

#[test]
fn q1_the_dashboard_list_shows_known_ids_and_a_picked_unknown_one() {
    let fake = fake_list();
    let daemon = Daemon::start(
        &["kimi"],
        &[
            ("KIMI_BASE_URL", fake.url()),
            ("KIMI_API_KEY", KEY.to_string()),
        ],
    );

    let opened = read_list(daemon.port);
    assert_eq!(opened.status, 200, "{}", opened.body);
    let ids: Vec<String> = listed(&opened).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["kimi-k3.1-pro", "kimi-k2.6"], "{}", opened.body);

    let ticked = tick(
        daemon.port,
        r#"{"provider":"kimi","ids":["kimi-k3.1-pro","kimi-k9"]}"#,
    );
    assert_eq!(ticked.status, 200, "{}", ticked.body);
    let unclaimed = tick(
        daemon.port,
        r#"{"provider":"kimi","ids":["moonshot-v1-8k"]}"#,
    );
    assert_eq!(unclaimed.status, 400, "{}", unclaimed.body);

    let after = read_list(daemon.port);
    assert_eq!(
        listed(&after),
        [
            ("kimi-k9".to_owned(), true),
            ("kimi-k3.1-pro".to_owned(), true),
            ("kimi-k2.6".to_owned(), false),
        ],
        "{}",
        after.body
    );
    assert!(!after.body.contains("kimi-k8"), "{}", after.body);
    assert!(!after.body.contains(KEY), "{}", after.body);
}
