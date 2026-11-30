//! S89 and S90: a config.toml or providers.toml that does not parse never stops the router, and
//! a broken config.toml never deletes anything. A start on a broken file serves Claude models
//! only; a file that breaks while the router runs leaves the last good settings in place; a fixed
//! file ends both without a restart.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use huddle_config::clock::now_ms;
use huddle_config::providers_file::set_enabled;
use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::serve::{ServeError, ServeOptions, ServeOutcome, run};
use huddle_history::{History, Row, StoredPart, StoredText, TextStore, text_path};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "FAKE-TOKEN-0000";
const DAY_MS: u64 = 86_400_000;
const ANSWER: &str = r#"{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"m","stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
const GOOD: &str = "[dashboard]\nhosts = [\"hub.example\"]\n\n[capture]\nenabled = true\n";
const BROKEN: &str =
    "[dashboard]\nhosts = [\"hub.example\"]\n\n[capture]\nenabled = true\nFAKE-TOKEN-0000 = = 1\n";

struct Daemon {
    port: u16,
    paths: Paths,
    lines: Arc<Mutex<Vec<String>>>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<ServeOutcome, ServeError>>,
    anthropic: FakeUpstream,
    kimi: FakeUpstream,
    _home: TempHome,
}

impl Daemon {
    /// A daemon in a temp home with kimi enabled and its key in the environment, both upstreams
    /// faked, and `config` as config.toml; `before` runs on the paths before the start.
    async fn start(config: &str, before: impl FnOnce(&Paths)) -> Daemon {
        let anthropic = FakeUpstream::start(|_, _| Step::answer(200, ANSWER)).await;
        let kimi = FakeUpstream::start(|_, _| Step::answer(200, ANSWER)).await;
        let home = TempHome::new();
        let root = home.root().to_str().expect("utf8").to_owned();
        let (anthropic_url, kimi_url) = (anthropic.url(), kimi.url());
        let env = Env::with(&[
            ("HOME", root.as_str()),
            ("HUDDLE_ROUTER_ANTHROPIC_URL", anthropic_url.as_str()),
            ("KIMI_API_KEY", KEY),
            ("KIMI_BASE_URL", kimi_url.as_str()),
        ]);
        let paths = Paths::from_env(&env).expect("paths");
        set_enabled(&paths.config_dir, "kimi", true).expect("enable kimi");
        write_config(&paths, config);
        before(&paths);
        let port = free_port();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let options = ServeOptions {
            env,
            paths: paths.clone(),
            port,
            version: "test".into(),
            takeover: false,
            by: "test".into(),
            install_mark: None,
            signal: Arc::default(),
            log: Arc::new(move |line| sink.lock().expect("lines").push(line)),
            output: None,
            executable: std::env::current_exe().ok(),
        };
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run(options, stop_rx));
        let daemon = Daemon {
            port,
            paths,
            lines,
            stop,
            task,
            anthropic,
            kimi,
            _home: home,
        };
        daemon.wait_for_health().await;
        daemon
    }

    async fn wait_for_health(&self) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok((200, body)) = self.get("/huddle-router/health", None).await
                && body.contains("huddle-router")
            {
                return body;
            }
            assert!(Instant::now() < deadline, "the daemon never answered");
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until a logged line contains `part`.
    async fn wait_for_line(&self, part: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.logged().iter().any(|line| line.contains(part)) {
            assert!(
                Instant::now() < deadline,
                "no line with {part:?}: {:?}",
                self.logged()
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    fn logged(&self) -> Vec<String> {
        self.lines.lock().expect("lines").clone()
    }

    async fn get(&self, path: &str, host: Option<&str>) -> std::io::Result<(u16, String)> {
        let host = host.map_or_else(|| format!("127.0.0.1:{}", self.port), str::to_owned);
        let head = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        exchange(self.port, head).await
    }

    /// One `POST /v1/messages` for `model`; the status and body.
    async fn message(&self, model: &str) -> (u16, String) {
        let body = format!(r#"{{"model":"{model}","max_tokens":1,"messages":[]}}"#);
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nConnection: close\r\n\r\n{body}",
            self.port,
            body.len()
        );
        exchange(self.port, head).await.expect("an answer")
    }

    /// The status the dashboard state answers when asked under the listed host.
    async fn page_status_for_listed_host(&self) -> u16 {
        self.get("/huddle-router/state", Some("hub.example"))
            .await
            .expect("an answer")
            .0
    }

    async fn stop(self) {
        self.stop.send(true).expect("stop");
        timeout(WAIT, self.task)
            .await
            .expect("stopped in 10 s")
            .expect("join")
            .expect("serve");
    }
}

async fn exchange(port: u16, head: String) -> std::io::Result<(u16, String)> {
    let talk = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        stream.write_all(head.as_bytes()).await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        Ok::<_, std::io::Error>(raw)
    };
    let raw = timeout(WAIT, talk)
        .await
        .map_err(|_| std::io::Error::other("timed out"))??;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map_or(String::new(), |(_, body)| body.to_owned());
    Ok((status, body))
}

/// The model requests a fake received; a probe or a key check is not one.
fn messages(upstream: &FakeUpstream) -> usize {
    upstream
        .requests()
        .iter()
        .filter(|request| request.path.contains("/messages"))
        .count()
}

fn write_config(paths: &Paths, text: &str) {
    std::fs::create_dir_all(&paths.config_dir).expect("mkdir");
    std::fs::write(paths.config_dir.join("config.toml"), text).expect("write config");
}

/// A history row 400 days old and a captured text 30 days old: any prune would delete both.
fn old_rows(paths: &Paths) {
    let now = now_ms();
    History::open(&paths.state_dir.join("huddle.db"))
        .expect("history")
        .insert(&[Row {
            at_ms: now - 400 * DAY_MS,
            model: "claude-old".into(),
            lane: "anthropic".into(),
            status: 200,
            ..Row::default()
        }])
        .expect("insert");
    TextStore::open(&text_path(&paths.state_dir))
        .expect("text store")
        .put(&StoredText {
            capture: 1,
            at_ms: now - 30 * DAY_MS,
            messages: vec![[1; 32]],
            parts: vec![([1; 32], StoredPart::plain(b"old".to_vec()))],
            ..StoredText::default()
        })
        .expect("put");
}

fn history_rows(paths: &Paths) -> i64 {
    rusqlite::Connection::open(paths.state_dir.join("huddle.db"))
        .expect("open")
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE model = 'claude-old'",
            [],
            |r| r.get(0),
        )
        .expect("count")
}

fn old_text_kept(paths: &Paths) -> bool {
    TextStore::open_read(&text_path(&paths.state_dir))
        .expect("open")
        .get(1)
        .expect("get")
        .is_some()
}

#[tokio::test]
async fn s89_a_start_with_a_broken_config_serves_anthropic_only() {
    let daemon = Daemon::start(BROKEN, |_| {}).await;
    let health = daemon.wait_for_health().await;
    assert!(health.contains("\"providers\":[]"), "{health}");

    let (status, _) = daemon.message("claude-test").await;
    assert_eq!(status, 200, "a Claude model is answered");
    assert_eq!(messages(&daemon.anthropic), 1);

    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 400, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(value["type"], "error");
    assert_eq!(value["error"]["type"], "invalid_request_error");
    let message = value["error"]["message"].as_str().expect("message");
    assert!(message.contains("config.toml"), "{message}");
    assert_eq!(messages(&daemon.kimi), 0, "no provider lane serves");

    assert_eq!(
        daemon.page_status_for_listed_host().await,
        421,
        "no dashboard host is trusted"
    );
    assert!(
        !text_path(&daemon.paths.state_dir).exists(),
        "capture is off: no text is stored"
    );
    let logged = daemon.logged();
    assert!(
        logged
            .iter()
            .any(|line| line.contains("config.toml does not parse (line 6, column ")),
        "{logged:?}"
    );
    assert!(logged.iter().all(|line| !line.contains(KEY)), "{logged:?}");
    daemon.stop().await;
}

#[tokio::test]
async fn s89_nothing_is_pruned_while_config_is_broken() {
    let daemon = Daemon::start(BROKEN, old_rows).await;
    // The start's history prune runs at once and the text scan beside the first requests; give
    // both time to finish before looking.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(history_rows(&daemon.paths), 1, "the old history row stayed");
    assert!(old_text_kept(&daemon.paths), "the old captured text stayed");
    daemon.stop().await;
}

#[tokio::test]
async fn s89_a_running_router_keeps_its_last_good_settings() {
    let daemon = Daemon::start(GOOD, |_| {}).await;
    daemon.wait_for_line("capture on").await;
    assert_eq!(daemon.page_status_for_listed_host().await, 200);

    write_config(&daemon.paths, BROKEN);
    daemon
        .wait_for_line("config.toml does not parse (line 6, column ")
        .await;
    assert_eq!(
        daemon.page_status_for_listed_host().await,
        200,
        "the host stays trusted"
    );
    assert!(
        !daemon
            .logged()
            .iter()
            .any(|line| line.ends_with("capture off")),
        "capture stays on: {:?}",
        daemon.logged()
    );
    let (status, _) = daemon.message("kimi-k3").await;
    assert_eq!(status, 200, "the lanes stay");
    assert_eq!(messages(&daemon.kimi), 1);

    write_config(&daemon.paths, GOOD);
    daemon.wait_for_line("config.toml parses again").await;
    daemon.stop().await;
}

#[tokio::test]
async fn s89_fixing_the_file_ends_reduced_mode() {
    let daemon = Daemon::start(BROKEN, |_| {}).await;
    assert_eq!(daemon.message("kimi-k3").await.0, 400);

    write_config(&daemon.paths, GOOD);
    daemon.wait_for_line("now serving kimi").await;
    let health = daemon.wait_for_health().await;
    assert!(health.contains("\"providers\":[\"kimi\"]"), "{health}");
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(messages(&daemon.kimi), 1);
    assert_eq!(daemon.page_status_for_listed_host().await, 200);
    daemon.wait_for_line("capture on").await;
    daemon.stop().await;
}

const BROKEN_PROVIDERS: &str = "providers = [\"kimi\"\nFAKE-TOKEN-0000 = = 1\n";

fn write_providers(paths: &Paths, text: &str) {
    std::fs::write(paths.config_dir.join("providers.toml"), text).expect("write providers");
}

#[tokio::test]
async fn s90_a_running_router_keeps_its_lanes_when_the_file_breaks() {
    let daemon = Daemon::start(GOOD, |_| {}).await;
    write_providers(&daemon.paths, BROKEN_PROVIDERS);
    daemon
        .wait_for_line("providers.toml does not parse (line 2, column ")
        .await;
    let health = daemon.wait_for_health().await;
    assert!(health.contains("\"providers\":[\"kimi\"]"), "{health}");
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 200, "the lane stays: {body}");
    assert_eq!(messages(&daemon.kimi), 1);
    assert!(
        daemon.logged().iter().all(|line| !line.contains(KEY)),
        "{:?}",
        daemon.logged()
    );
    write_providers(&daemon.paths, "providers = [\"kimi\"]\n");
    daemon.wait_for_line("providers.toml parses again").await;
    daemon.stop().await;
}

#[tokio::test]
async fn s90_fixing_a_broken_providers_file_brings_the_lanes_back() {
    let daemon = Daemon::start(GOOD, |paths| write_providers(paths, BROKEN_PROVIDERS)).await;
    let health = daemon.wait_for_health().await;
    assert!(health.contains("\"providers\":[]"), "{health}");
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("providers.toml"), "{body}");
    assert_eq!(messages(&daemon.kimi), 0);

    write_providers(&daemon.paths, "providers = [\"kimi\"]\n");
    daemon.wait_for_line("now serving kimi").await;
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(messages(&daemon.kimi), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn s90_lanes_stay_off_in_reduced_mode_when_providers_change() {
    let daemon = Daemon::start(BROKEN, |_| {}).await;
    write_providers(&daemon.paths, "providers = [\"kimi\", \"zai\"]\n");
    // Two polls of 2 s each read the changed file.
    sleep(Duration::from_secs(5)).await;
    let health = daemon.wait_for_health().await;
    assert!(health.contains("\"providers\":[]"), "{health}");
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("config.toml"), "{body}");
    assert_eq!(messages(&daemon.kimi), 0);
    assert!(
        !daemon
            .logged()
            .iter()
            .any(|line| line.contains("now serving")),
        "{:?}",
        daemon.logged()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn s90_fixing_config_keeps_the_providers_hold() {
    let daemon = Daemon::start(BROKEN, |_| {}).await;
    write_providers(&daemon.paths, "providers = \"FAKE-TOKEN-0000\"\n");
    daemon
        .wait_for_line("providers.toml does not parse (line 1, column ")
        .await;
    write_config(&daemon.paths, GOOD);
    daemon.wait_for_line("config.toml parses again").await;
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("providers.toml"), "{body}");
    assert_eq!(messages(&daemon.kimi), 0);
    assert_eq!(
        messages(&daemon.anthropic),
        0,
        "the provider model never reaches Anthropic"
    );
    assert!(
        daemon.logged().iter().all(|line| !line.contains(KEY)),
        "{:?}",
        daemon.logged()
    );
    write_providers(&daemon.paths, "providers = [\"kimi\"]\n");
    daemon.wait_for_line("now serving kimi").await;
    let (status, body) = daemon.message("kimi-k3").await;
    assert_eq!(status, 200, "{body}");
    daemon.stop().await;
}

#[tokio::test]
async fn s91_the_dashboard_answer_carries_the_fault() {
    let daemon = Daemon::start(BROKEN, |paths| write_providers(paths, BROKEN_PROVIDERS)).await;
    let (status, body) = daemon
        .get("/huddle-router/state", None)
        .await
        .expect("state");
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(KEY), "{body}");
    let state: serde_json::Value = serde_json::from_str(&body).expect("json");
    let faults = state["config_faults"].as_array().expect("config_faults");
    assert_eq!(faults.len(), 2, "{faults:?}");
    assert_eq!(faults[0]["file"], "config.toml");
    assert_eq!(faults[0]["line"], 6);
    assert!(faults[0]["column"].as_u64().is_some(), "{faults:?}");
    assert_eq!(faults[0]["mode"], "reduced");
    let sentence = faults[0]["sentence"].as_str().expect("sentence");
    assert!(
        sentence.starts_with("config.toml does not parse (line 6, column ")
            && sentence.ends_with(
                ": fix it. Until then huddle serves Claude models only, captures nothing and deletes nothing."
            ),
        "{sentence}"
    );
    assert_eq!(faults[1]["file"], "providers.toml");
    assert_eq!(faults[1]["line"], 2);
    assert_eq!(faults[1]["mode"], "reduced");

    let (status, meta) = daemon
        .get("/huddle-router/history?view=meta", None)
        .await
        .expect("meta");
    assert_eq!(status, 200, "{meta}");
    let meta: serde_json::Value = serde_json::from_str(&meta).expect("json");
    assert_eq!(meta["config_fault"], true, "{meta}");
    assert!(
        meta.get("not_pruning").is_none(),
        "one cause, said once: {meta}"
    );

    write_config(&daemon.paths, GOOD);
    write_providers(&daemon.paths, "providers = [\"kimi\"]\n");
    daemon.wait_for_line("now serving kimi").await;
    let (_, body) = daemon
        .get("/huddle-router/state", None)
        .await
        .expect("state");
    let state: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(state["config_faults"], serde_json::json!([]));
    daemon.stop().await;
}

#[tokio::test]
async fn s91_the_health_answer_carries_each_faults_mode() {
    let daemon = Daemon::start(BROKEN, |_| {}).await;
    let health: serde_json::Value =
        serde_json::from_str(&daemon.wait_for_health().await).expect("json");
    assert_eq!(health["ok"], true, "reduced mode stays healthy");
    assert_eq!(
        health["config_faults"],
        serde_json::json!([{"file": "config.toml", "mode": "reduced"}])
    );
    write_config(&daemon.paths, GOOD);
    daemon.wait_for_line("config.toml parses again").await;
    let health: serde_json::Value =
        serde_json::from_str(&daemon.wait_for_health().await).expect("json");
    assert!(health.get("config_faults").is_none(), "{health}");
    write_config(&daemon.paths, BROKEN);
    daemon
        .wait_for_line("Until then the running router keeps its last good settings")
        .await;
    let health: serde_json::Value =
        serde_json::from_str(&daemon.wait_for_health().await).expect("json");
    assert_eq!(
        health["config_faults"],
        serde_json::json!([{"file": "config.toml", "mode": "last_good"}])
    );
    daemon.stop().await;
}

/// S92: each of these is a broken config.toml: an unknown key, a wrong type, an unknown section,
/// a value out of range. The router starts in reduced mode, deletes nothing, and names the key
/// (a plain word) and line, never a value.
const WRONG: [(&str, &str); 6] = [
    (
        "[capture]\nkeepdays = 30\n",
        "config.toml: unknown key \"keepdays\" in [capture] (line 2)",
    ),
    (
        "[history]\nkeep_days = \"ninety\"\n",
        "config.toml: wrong type for \"keep_days\" in [history] (line 2)",
    ),
    (
        "[router]\nhttp2 = \"no\"\n",
        "config.toml: wrong type for \"http2\" in [router] (line 2)",
    ),
    (
        "[captur]\nenabled = true\n",
        "config.toml: unknown section [captur] (line 1)",
    ),
    (
        "[history]\nkeep_days = 0\n",
        "config.toml: value out of range for \"keep_days\" in [history] (line 2)",
    ),
    (
        "[history]\nkeep_days = \"FAKE-TOKEN-0000\"\n",
        "config.toml: wrong type for \"keep_days\" in [history] (line 2)",
    ),
];

#[tokio::test]
async fn s92_a_wrong_config_is_a_fault() {
    for (text, named) in WRONG {
        let daemon = Daemon::start(text, old_rows).await;
        let (status, body) = daemon.message("kimi-k3").await;
        assert_eq!(status, 400, "{text}: {body}");
        assert!(body.contains("config.toml"), "{text}: {body}");
        assert_eq!(messages(&daemon.kimi), 0, "{text}");
        daemon.wait_for_line(named).await;
        let (_, state) = daemon
            .get("/huddle-router/state", None)
            .await
            .expect("state");
        let parsed: serde_json::Value = serde_json::from_str(&state).expect("json");
        let sentence = parsed["config_faults"][0]["sentence"]
            .as_str()
            .unwrap_or_default();
        assert!(sentence.starts_with(named), "{text}: {sentence}");
        // The start's prunes run at once and beside the first requests.
        sleep(Duration::from_secs(1)).await;
        assert_eq!(history_rows(&daemon.paths), 1, "{text}: the old row stayed");
        assert!(old_text_kept(&daemon.paths), "{text}: the old text stayed");
        let logged = daemon.logged();
        assert!(
            logged
                .iter()
                .all(|line| !line.contains(KEY) && !line.contains("ninety")),
            "{logged:?}"
        );
        assert!(!state.contains(KEY) && !state.contains("ninety"), "{state}");
        daemon.stop().await;
    }
}
