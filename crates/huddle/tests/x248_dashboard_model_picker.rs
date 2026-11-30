//! The dashboard's model picker against the real binary: the page's list read and tick reach the
//! router on a test port in a temp home, write what `huddle provider kimi models set` writes, are
//! refused from anywhere but this machine's page, undo byte for byte, and never show the key.

mod e2e_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use e2e_support::{Daemon, Reply, raw_exchange, request, scan_home_for};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use serde_json::Value;

/// A made-up key; it must never reach an answer, the router's output or a file it writes.
const KEY: &str = "sk-x248-made-up-key-0123456789";
const LIST: &str =
    r#"{"data":[{"id":"kimi-k3.1-pro"},{"id":"kimi-k2.6"},{"id":"moonshot-v1-8k"}]}"#;
const PICK: &str = r#"{"provider":"kimi","ids":["kimi-k2.6"]}"#;
const DASHBOARD_HOST: &str = "hub.example.test";

fn fake(status: u16, body: &'static str) -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| Step::answer(status, body)))
}

/// The router for kimi, its key in the environment and its list URL moved to `list`.
fn router(list: &FakeUpstream) -> Daemon {
    Daemon::start(
        &["kimi"],
        &[
            ("KIMI_BASE_URL", list.url()),
            ("KIMI_API_KEY", KEY.to_string()),
        ],
    )
}

fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// The page's list read, as the drawer sends it.
fn read_list(port: u16) -> Reply {
    request(port, "GET", "/huddle-router/models?provider=kimi", &[], b"")
}

/// The page's tick, as the drawer sends it.
fn tick(port: u16, body: &str) -> Reply {
    let origin = origin(port);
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

fn json(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap_or_else(|e| panic!("{e}: {}", reply.body))
}

fn settings(root: &Path) -> PathBuf {
    root.join(".claude/settings.json")
}

fn models_toml(root: &Path) -> PathBuf {
    root.join(".config/huddle/models.toml")
}

/// Every file under `.claude/agents`, by name, with its bytes.
fn agents(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(root.join(".claude/agents"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        found.insert(name, fs::read(entry.path()).expect("agent file"));
    }
    found
}

fn huddle(home: &TempHome, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .env("KIMI_BASE_URL", format!("http://127.0.0.1:{}", free_port()))
        .env("KIMI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// One raw request through the router's entry with the given Host.
fn as_host(port: u16, method: &str, host: &str, extra: &str, body: &str) -> String {
    raw_exchange(
        port,
        &format!(
            "{method} /huddle-router/models?provider=kimi HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// Adds the dashboard host to `config.toml` and waits until the router serves its state to it.
fn add_dashboard_host(daemon: &Daemon) {
    fs::write(
        daemon.config_dir.join("config.toml"),
        format!("[dashboard]\nhosts = [\"{DASHBOARD_HOST}\"]\n"),
    )
    .expect("write config.toml");
    let host = format!("{DASHBOARD_HOST}:{}", daemon.port);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = raw_exchange(
            daemon.port,
            &format!(
                "GET /huddle-router/state HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
            ),
        );
        if reply.starts_with("HTTP/1.1 200") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the router never served {DASHBOARD_HOST}: {reply}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn x248_open_then_tick_puts_the_model_in_settings_and_agents() {
    let list = fake(200, LIST);
    let daemon = router(&list);
    let root = daemon.home.root();

    let opened = read_list(daemon.port);
    assert_eq!(opened.status, 200, "{}", opened.body);
    let listed = json(&opened);
    assert_eq!(listed["source"], "live", "{listed}");
    let ids: Vec<&str> = listed["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| m["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["kimi-k3.1-pro", "kimi-k2.6"], "{listed}");
    assert_eq!(list.requests()[0].path, "/v1/models");

    let ticked = tick(daemon.port, PICK);
    assert_eq!(ticked.status, 200, "{}", ticked.body);
    let answer = json(&ticked);
    assert_eq!(answer["state"], "applied", "{answer}");
    assert_eq!(answer["restart"], true, "{answer}");

    let after = json(&read_list(daemon.port));
    let picked: Vec<&str> = after["models"]
        .as_array()
        .expect("models")
        .iter()
        .filter(|m| m["picked"] == true)
        .map(|m| m["id"].as_str().expect("id"))
        .collect();
    assert_eq!(picked, ["kimi-k2.6"], "{after}");

    let twin = TempHome::new();
    huddle_config::providers_file::set_enabled(&twin.root().join(".config/huddle"), "kimi", true)
        .expect("enable kimi in the twin");
    let set = huddle(
        &twin,
        free_port(),
        &["provider", "kimi", "models", "set", "kimi-k2.6"],
    );
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));

    assert_eq!(
        text(&fs::read(models_toml(root)).expect("models.toml")),
        text(&fs::read(models_toml(twin.root())).expect("twin models.toml"))
    );
    let page_settings = text(&fs::read(settings(root)).expect("settings.json"));
    assert_eq!(
        page_settings,
        text(&fs::read(settings(twin.root())).expect("twin settings.json"))
    );
    assert!(page_settings.contains("\"kimi-k2.6\""), "{page_settings}");
    assert!(!page_settings.contains("kimi-k3.1-pro"), "{page_settings}");
    let page_agents = agents(root);
    assert_eq!(
        page_agents.keys().collect::<Vec<_>>(),
        ["kimi-k2.6.md"],
        "one agent for the one ticked model"
    );
    assert_eq!(page_agents, agents(twin.root()));
}

#[test]
fn x248_a_post_without_origin_or_to_a_dashboard_host_with_a_port_changes_nothing() {
    let list = fake(200, LIST);
    let daemon = router(&list);
    let root = daemon.home.root();
    assert_eq!(
        tick(
            daemon.port,
            r#"{"provider":"kimi","ids":["kimi-k3.1-pro"]}"#
        )
        .status,
        200
    );
    let settings_before = fs::read(settings(root)).expect("settings.json");
    let models_before = fs::read(models_toml(root)).expect("models.toml");
    let agents_before = agents(root);
    add_dashboard_host(&daemon);

    let no_origin = request(
        daemon.port,
        "POST",
        "/huddle-router/models",
        &[("Content-Type", "application/json")],
        PICK.as_bytes(),
    );
    assert_eq!(no_origin.status, 403, "{}", no_origin.body);

    let hub = format!("{DASHBOARD_HOST}:{}", daemon.port);
    let hub_origin =
        format!("Origin: https://{DASHBOARD_HOST}\r\nContent-Type: application/json\r\n");
    let from_hub = as_host(daemon.port, "POST", &hub, &hub_origin, PICK);
    assert!(from_hub.starts_with("HTTP/1.1 421"), "{from_hub}");
    let local_origin = format!(
        "Origin: {}\r\nContent-Type: application/json\r\n",
        origin(daemon.port)
    );
    let hub_with_local_origin = as_host(daemon.port, "POST", &hub, &local_origin, PICK);
    assert!(
        hub_with_local_origin.starts_with("HTTP/1.1 421"),
        "{hub_with_local_origin}"
    );

    let hub_read = as_host(daemon.port, "GET", &hub, "", "");
    assert!(hub_read.starts_with("HTTP/1.1 421"), "{hub_read}");
    assert!(
        hub_read.contains("huddle-router router: wrong Host"),
        "{hub_read}"
    );

    assert_eq!(
        fs::read(settings(root)).expect("settings.json"),
        settings_before
    );
    assert_eq!(
        fs::read(models_toml(root)).expect("models.toml"),
        models_before
    );
    assert_eq!(agents(root), agents_before);
}

#[test]
fn x248_uninstall_after_a_page_pick_restores_settings_bytes() {
    let list = fake(200, LIST);
    let daemon = router(&list);
    let root = daemon.home.root();
    let before =
        b"{ \"theme\":\"dark\" ,\n\n  \"availableModels\" : [\"sonnet\"],\"x\":{\"y\" :1}}\n\n";
    fs::create_dir_all(root.join(".claude")).expect("mkdir .claude");
    fs::write(settings(root), before).expect("write settings");

    for body in [
        r#"{"provider":"kimi","ids":["kimi-k3.1-pro","kimi-k2.6"]}"#,
        PICK,
    ] {
        let ticked = tick(daemon.port, body);
        assert_eq!(ticked.status, 200, "{body}: {}", ticked.body);
    }
    let picked = text(&fs::read(settings(root)).expect("settings.json"));
    assert!(picked.contains("kimi-k2.6"), "{picked}");
    assert_ne!(picked.as_bytes(), before);

    let out = huddle(&daemon.home, daemon.port, &["uninstall"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    assert_eq!(fs::read(settings(root)).expect("settings.json"), before);
    assert!(agents(root).is_empty(), "{:?}", agents(root).keys());
}

#[test]
fn x248_the_key_never_reaches_an_answer_or_the_router_log() {
    let refusing = fake(401, r#"{"error":"bad key sk-x248-made-up-key-0123456789"}"#);
    let daemon = router(&refusing);
    add_dashboard_host(&daemon);
    let hub = format!("{DASHBOARD_HOST}:{}", daemon.port);

    let read = read_list(daemon.port);
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(json(&read)["source"], "built-in", "{}", read.body);
    let answers = [
        read.body,
        tick(daemon.port, PICK).body,
        tick(
            daemon.port,
            &format!(r#"{{"provider":"kimi","ids":["{KEY}"]}}"#),
        )
        .body,
        tick(daemon.port, &format!(r#"{{"provider":"{KEY}","ids":[]}}"#)).body,
        request(
            daemon.port,
            "GET",
            &format!("/huddle-router/models?provider={KEY}"),
            &[],
            b"",
        )
        .body,
        as_host(daemon.port, "GET", &hub, "", ""),
        as_host(
            daemon.port,
            "POST",
            &hub,
            "Content-Type: application/json\r\n",
            PICK,
        ),
    ];
    for answer in &answers {
        assert!(!answer.contains(KEY), "{answer}");
    }
    assert_eq!(
        refusing.requests()[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str()),
        "the list read used the key"
    );
    let output = daemon.output_text();
    assert!(!output.contains(KEY), "{output}");
    assert_eq!(
        scan_home_for(daemon.home.root(), KEY),
        Vec::<PathBuf>::new()
    );
}
