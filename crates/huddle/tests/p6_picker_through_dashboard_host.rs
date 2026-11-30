//! P6: the dashboard's model picker through a configured dashboard host, against the real binary in
//! a temp home. The page's list read and tick pass with that exact Host and the Origin
//! `https://<that host>`; a tick with no Origin, a plain-http Origin or another listed host's
//! Origin changes nothing.

mod e2e_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use e2e_support::{Daemon, raw_exchange};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use serde_json::Value;

const KEY: &str = "sk-p6-made-up-key-0123456789";
const LIST: &str = r#"{"data":[{"id":"kimi-k3.1-pro"},{"id":"kimi-k2.6"}]}"#;
const PICK: &str = r#"{"provider":"kimi","ids":["kimi-k2.6"]}"#;
const HUB: &str = "hub.example.test";
const OTHER: &str = "other.example.test";

fn fake_list() -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(|_, _| Step::answer(200, LIST)))
}

/// The router for kimi with `HUB` and `OTHER` listed, once it serves its state to `HUB`.
fn router_with_hosts(list: &FakeUpstream) -> Daemon {
    let daemon = Daemon::start(
        &["kimi"],
        &[
            ("KIMI_BASE_URL", list.url()),
            ("KIMI_API_KEY", KEY.to_string()),
        ],
    );
    fs::write(
        daemon.config_dir.join("config.toml"),
        format!("[dashboard]\nhosts = [\"{HUB}\", \"{OTHER}\"]\n"),
    )
    .expect("write config.toml");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = raw_exchange(
            daemon.port,
            &format!(
                "GET /huddle-router/state HTTP/1.1\r\nHost: {HUB}\r\nConnection: close\r\n\r\n"
            ),
        );
        if reply.starts_with("HTTP/1.1 200") {
            return daemon;
        }
        assert!(
            Instant::now() < deadline,
            "the router never served {HUB}: {reply}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One request to the picker with `Host: HUB`, as a reverse proxy passes it on.
fn through_hub(port: u16, method: &str, extra: &str, body: &str) -> String {
    raw_exchange(
        port,
        &format!(
            "{method} /huddle-router/models?provider=kimi HTTP/1.1\r\nHost: {HUB}\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// The headers the page's tick sends, with `origin` as its Origin (none when `None`).
fn tick_headers(origin: Option<&str>) -> String {
    let origin = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    format!("{origin}Content-Type: application/json\r\nSec-Fetch-Site: same-origin\r\n")
}

fn body_json(reply: &str) -> Value {
    let body = reply.split("\r\n\r\n").nth(1).unwrap_or("");
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {reply}"))
}

fn settings(root: &Path) -> PathBuf {
    root.join(".claude/settings.json")
}

/// What a pick writes: `settings.json`, `models.toml` and every agent file, by name.
type Written = (Option<Vec<u8>>, Option<Vec<u8>>, BTreeMap<String, Vec<u8>>);

fn written(root: &Path) -> Written {
    let mut agents = BTreeMap::new();
    for entry in fs::read_dir(root.join(".claude/agents"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        agents.insert(name, fs::read(entry.path()).expect("agent file"));
    }
    (
        fs::read(settings(root)).ok(),
        fs::read(root.join(".config/huddle/models.toml")).ok(),
        agents,
    )
}

#[test]
fn p6_a_configured_host_lists_and_ticks() {
    let list = fake_list();
    let daemon = router_with_hosts(&list);
    let root = daemon.home.root();
    let origin = format!("https://{HUB}");

    let read = through_hub(
        daemon.port,
        "GET",
        &format!("Origin: {origin}\r\nSec-Fetch-Site: same-origin\r\n"),
        "",
    );
    assert!(read.starts_with("HTTP/1.1 200"), "{read}");
    let ids: Vec<String> = body_json(&read)["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids, ["kimi-k3.1-pro", "kimi-k2.6"], "{read}");

    let ticked = through_hub(daemon.port, "POST", &tick_headers(Some(&origin)), PICK);
    assert!(ticked.starts_with("HTTP/1.1 200"), "{ticked}");
    assert_eq!(body_json(&ticked)["state"], "applied", "{ticked}");
    let after = String::from_utf8(fs::read(settings(root)).expect("settings.json"))
        .expect("utf-8 settings");
    assert!(after.contains("\"kimi-k2.6\""), "{after}");
    assert!(!after.contains("kimi-k3.1-pro"), "{after}");
    assert!(root.join(".claude/agents/kimi-k2.6.md").is_file());
}

#[test]
fn p6_a_tick_without_the_hosts_own_origin_changes_nothing() {
    let list = fake_list();
    let daemon = router_with_hosts(&list);
    let root = daemon.home.root();
    let before = written(root);

    let other = format!("https://{OTHER}");
    let plain = format!("http://{HUB}");
    let with_port = format!("https://{HUB}:443");
    for origin in [
        None,
        Some("null"),
        Some(other.as_str()),
        Some(plain.as_str()),
        Some(with_port.as_str()),
    ] {
        let reply = through_hub(daemon.port, "POST", &tick_headers(origin), PICK);
        assert!(reply.starts_with("HTTP/1.1 403"), "{origin:?}: {reply}");
        assert!(
            reply.contains("huddle-router router: wrong Origin"),
            "{origin:?}: {reply}"
        );
    }
    assert_eq!(written(root), before, "a refused tick wrote a file");
}
