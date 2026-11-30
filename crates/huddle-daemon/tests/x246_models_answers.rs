//! X246: the daemon's dashboard answers the models path. A GET asks the provider's list with the
//! user's key and marks the pick; a POST saves the pick through the command's path, so models.toml,
//! settings.json and the agent files follow it. No key and no upstream text reaches an answer,
//! a log line or a file.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use huddle_config::models_file;
use huddle_config::providers_file::set_enabled;
use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::serve::{ServeOptions, ServeOutcome, run};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "made-up-key-x246-do-not-show";

struct Daemon {
    port: u16,
    paths: Paths,
    lines: Arc<Mutex<Vec<String>>>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<ServeOutcome, huddle_daemon::serve::ServeError>>,
    home: TempHome,
}

impl Daemon {
    /// A daemon in a temp home with kimi set up, its key in the environment and its list URL
    /// moved to `upstream`.
    async fn start(upstream: &FakeUpstream) -> Daemon {
        let home = TempHome::new();
        let root = home.root().to_str().expect("utf8").to_owned();
        let base = upstream.url();
        let env = Env::with(&[
            ("HOME", root.as_str()),
            ("KIMI_API_KEY", KEY),
            ("KIMI_BASE_URL", base.as_str()),
        ]);
        let paths = Paths::from_env(&env).expect("paths");
        set_enabled(&paths.config_dir, "kimi", true).expect("enable kimi");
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
            home,
        };
        daemon.wait_for_kimi().await;
        daemon
    }

    async fn wait_for_kimi(&self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok((200, body)) = self.call("GET", "/huddle-router/health", None).await
                && body.contains("kimi")
            {
                return;
            }
            assert!(Instant::now() < deadline, "the daemon never served kimi");
            sleep(Duration::from_millis(20)).await;
        }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> std::io::Result<(u16, String)> {
        call(self.port, method, path, body).await
    }

    async fn json(&self, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
        let (status, text) = self.call(method, path, body).await.expect("an answer");
        assert!(!text.contains(KEY), "the key is in an answer: {text}");
        let value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("json: {text}"));
        (status, value)
    }

    async fn stop(self) -> (Vec<String>, TempHome) {
        self.stop.send(true).expect("stop");
        timeout(WAIT, self.task)
            .await
            .expect("stopped in 10 s")
            .expect("join")
            .expect("serve");
        let lines = self.lines.lock().expect("lines").clone();
        (lines, self.home)
    }
}

/// One request with the page's own headers; the answer's status and body.
async fn call(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> std::io::Result<(u16, String)> {
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(body) = body {
        head.push_str(&format!(
            "Origin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    head.push_str(body.unwrap_or(""));
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        stream.write_all(head.as_bytes()).await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&raw).into_owned())
    };
    let text = timeout(WAIT, exchange)
        .await
        .map_err(|_| std::io::Error::other("no answer in 10 s"))??;
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    Ok((status, body.to_owned()))
}

async fn listing(status: u16, body: &'static str) -> FakeUpstream {
    FakeUpstream::start(move |_, _| Step::answer(status, body)).await
}

fn ids_of(answer: &Value) -> Vec<(String, bool)> {
    answer["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| {
            (
                m["id"].as_str().expect("id").to_owned(),
                m["picked"].as_bool().expect("picked"),
            )
        })
        .collect()
}

/// Every file under `dir` that holds `needle`.
fn files_holding(dir: &Path, needle: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_holding(&path, needle));
        } else if let Ok(bytes) = std::fs::read(&path)
            && bytes.windows(needle.len()).any(|w| w == needle)
        {
            found.push(path.display().to_string());
        }
    }
    found
}

#[tokio::test]
async fn x246_get_then_post_writes_models_toml_and_settings() {
    let upstream = listing(
        200,
        r#"{"object":"list","data":[{"id":"kimi-k9"},{"id":"kimi-k3"},{"id":"moonshot-v1-8k"},{"id":"claude-sonnet-4"}]}"#,
    )
    .await;
    let daemon = Daemon::start(&upstream).await;

    let (status, list) = daemon
        .json("GET", "/huddle-router/models?provider=kimi", None)
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["source"], "live", "{list}");
    assert_eq!(list["error"], Value::Null);
    let ids = ids_of(&list);
    let picked = models_file::chosen(&daemon.paths.config_dir, "kimi").expect("models");
    assert_eq!(picked, None, "nothing picked yet: setup's pick is ticked");
    let ticked: Vec<&(String, bool)> = ids.iter().filter(|(_, on)| *on).collect();
    assert_eq!(ticked.len(), 1, "{list}");
    let states: Vec<(&str, &str)> = list["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|m| {
            (
                m["id"].as_str().expect("id"),
                m["state"].as_str().expect("state"),
            )
        })
        .collect();
    assert_eq!(
        &states[..2],
        [("kimi-k3", "known"), ("kimi-k9", "new")],
        "a known model, then the new one: {list}"
    );
    assert!(ids.iter().all(|(id, _)| id.starts_with("kimi-")), "{list}");
    let asked = upstream.requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );

    let (status, saved) = daemon
        .json(
            "POST",
            "/huddle-router/models",
            Some(r#"{"provider":"kimi","ids":["kimi-k9","kimi-k3"]}"#),
        )
        .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["state"], "applied", "{saved}");
    assert_eq!(saved["changed"], true);
    assert_eq!(saved["failed"], false);
    assert_eq!(saved["restart"], true);
    let config = &daemon.paths.config_dir;
    let picked = vec!["kimi-k9".to_owned(), "kimi-k3".to_owned()];
    assert_eq!(
        models_file::chosen(config, "kimi").expect("models"),
        Some(picked.clone())
    );
    let settings =
        std::fs::read_to_string(daemon.paths.claude_dir.join("settings.json")).expect("settings");
    assert!(settings.contains("kimi-k9"), "{settings}");
    assert!(daemon.paths.claude_dir.join("agents/kimi-k9.md").is_file());

    // A refused id writes nothing and answers the fixed refusal, which never echoes the id.
    let settings_before = settings;
    let (status, refused) = daemon
        .json(
            "POST",
            "/huddle-router/models",
            Some(r#"{"provider":"kimi","ids":["kimi-k8","sk-paste-of-a-secret"]}"#),
        )
        .await;
    assert_eq!(status, 400, "{refused}");
    assert_eq!(
        refused["error"],
        "id 2 is not a Moonshot Kimi model id (ids start with kimi-)"
    );
    for hostile in ["kimi-../../x", "kimi-a b", "kimi-k9[2m]"] {
        let body = serde_json::json!({"provider": "kimi", "ids": [hostile]}).to_string();
        let (status, refused) = daemon
            .json("POST", "/huddle-router/models", Some(&body))
            .await;
        assert_eq!(status, 400, "q4 {hostile}: {refused}");
        assert!(!refused.to_string().contains(hostile), "{refused}");
    }
    assert_eq!(
        models_file::chosen(config, "kimi").expect("models"),
        Some(picked)
    );
    assert_eq!(
        std::fs::read_to_string(daemon.paths.claude_dir.join("settings.json")).expect("settings"),
        settings_before
    );

    let (status, again) = daemon
        .json("GET", "/huddle-router/models?provider=kimi", None)
        .await;
    assert_eq!(status, 200);
    assert!(
        ids_of(&again).contains(&("kimi-k9".to_owned(), true)),
        "{again}"
    );

    for (method, path, body) in [
        ("GET", "/huddle-router/models?provider=qwen", None),
        ("GET", "/huddle-router/models?provider=nobody", None),
        (
            "POST",
            "/huddle-router/models",
            Some(r#"{"provider":"qwen","ids":[]}"#),
        ),
    ] {
        let (status, answer) = daemon.json(method, path, body).await;
        assert_eq!(status, 404, "{method} {path}: {answer}");
        assert_eq!(answer["error"], "unknown provider");
    }
    let (status, _) = daemon
        .json(
            "POST",
            "/huddle-router/models",
            Some(r#"{"provider":"kimi","ids":[],"extra":1}"#),
        )
        .await;
    assert_eq!(status, 400);
    daemon.stop().await;
}

#[tokio::test]
async fn x246_the_key_never_appears_in_any_answer() {
    // The upstream refuses and echoes the key back: none of that text may reach the page.
    let upstream = listing(
        401,
        r#"{"error":{"message":"bad key made-up-key-x246-do-not-show","type":"invalid_authentication_error"}}"#,
    )
    .await;
    let daemon = Daemon::start(&upstream).await;
    let (status, list) = daemon
        .json("GET", "/huddle-router/models?provider=kimi", None)
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["source"], "built-in");
    assert_eq!(list["error"], "list unknown");
    assert!(
        !list.to_string().contains("invalid_authentication"),
        "{list}"
    );
    assert_eq!(upstream.requests().len(), 1, "the key was sent once");

    let (status, saved) = daemon
        .json(
            "POST",
            "/huddle-router/models",
            Some(r#"{"provider":"kimi","ids":["kimi-k3"]}"#),
        )
        .await;
    assert_eq!(status, 200, "{saved}");
    let (lines, home) = daemon.stop().await;
    assert!(lines.iter().all(|line| !line.contains(KEY)), "{lines:?}");
    assert_eq!(
        files_holding(home.root(), KEY.as_bytes()),
        Vec::<String>::new()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x246_picks_at_once_leave_settings_whole() {
    let upstream = listing(200, r#"{"object":"list","data":[{"id":"kimi-k3"}]}"#).await;
    let daemon = Daemon::start(&upstream).await;
    // Lists of different lengths make settings.json bodies of different lengths, so a torn
    // write leaves a longer body's tail behind a shorter one.
    let sent: Vec<Vec<String>> = (1..=8)
        .map(|n| (0..n * 8).map(|i| format!("kimi-x246-{n}-{i}")).collect())
        .collect();
    for round in 0..10 {
        let posts: Vec<_> = sent
            .iter()
            .map(|ids| {
                let body = serde_json::json!({"provider": "kimi", "ids": ids}).to_string();
                let port = daemon.port;
                tokio::spawn(async move {
                    call(port, "POST", "/huddle-router/models", Some(&body)).await
                })
            })
            .collect();
        for post in posts {
            let (status, text) = post.await.expect("join").expect("an answer");
            assert_eq!(status, 200, "round {round}: {text}");
        }
        let settings = std::fs::read_to_string(daemon.paths.claude_dir.join("settings.json"))
            .expect("settings");
        assert!(
            serde_json::from_str::<Value>(&settings).is_ok(),
            "round {round}: settings.json is not JSON:\n{settings}"
        );
        let chosen = models_file::chosen(&daemon.paths.config_dir, "kimi")
            .expect("models")
            .expect("a choice");
        assert!(sent.contains(&chosen), "round {round}: {chosen:?}");
    }
    daemon.stop().await;
}

#[tokio::test]
async fn c01_the_kimi_list_ticks_setups_pick() {
    let upstream = listing(
        200,
        r#"{"object":"list","data":[{"id":"kimi-k9"},{"id":"kimi-k3"},{"id":"moonshot-v1-8k"},{"id":"claude-sonnet-4"}]}"#,
    )
    .await;
    let daemon = Daemon::start(&upstream).await;

    let (status, list) = daemon
        .json("GET", "/huddle-router/models?provider=kimi", None)
        .await;
    assert_eq!(status, 200, "{list}");
    let kimi = huddle_catalog::providers::provider_by_id("kimi").expect("kimi");
    let pick = huddle_catalog::models::newest(kimi).expect("kimi has a built-in model");
    let ticked: Vec<String> = ids_of(&list)
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        ticked,
        [pick.id],
        "nothing picked yet: setup's pick is ticked: {list}"
    );
    daemon.stop().await;
}
