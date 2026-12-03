//! N02: the router refuses a message-threads beta on a provider lane before anything goes out.
//! The request is one history row with status 400 and reason `threads beta`, and it counts as a
//! request but never as an error. Every other refusal stays an error.

use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    dispatch::{Router, RouterConfig},
    live::{HistorySink, LaneMeta, LiveCopy},
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

#[derive(Default)]
struct Collect {
    rows: Mutex<Vec<huddle_history::Row>>,
}

impl HistorySink for Collect {
    fn finished(&self, row: huddle_history::Row) {
        self.rows.lock().unwrap().push(row);
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

struct Rig {
    _home: TempHome,
    router: Arc<Router>,
    rows: Arc<Collect>,
    port: u16,
    stop: watch::Sender<bool>,
    _upstreams: (FakeUpstream, FakeUpstream),
}

async fn rig(key: Option<&str>) -> Rig {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let mut vars = vec![
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
    ];
    if let Some(key) = key {
        vars.push(("ZAI_API_KEY", key));
    }
    let env = Env::with(&vars);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(config, &["zai".to_string()]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        _home: home,
        router,
        rows,
        port,
        stop,
        _upstreams: (zai, anthropic),
    }
}

/// Sends one request and returns the status line of the answer.
async fn post(port: u16, beta: Option<&str>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let body = r#"{"model":"glm-5.3","messages":[]}"#;
    let beta = beta.map_or(String::new(), |b| format!("anthropic-beta: {b}\r\n"));
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{beta}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.expect("read");
    String::from_utf8_lossy(&out)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

async fn rows(rig: &Rig, want: usize) -> Vec<huddle_history::Row> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rows = rig.rows.rows.lock().unwrap().clone();
        if rows.len() >= want {
            return rows;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "only {} rows",
            rows.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn copy(rig: &Rig) -> LiveCopy {
    let zai = LaneMeta {
        id: "zai".into(),
        name: "Z.ai".into(),
        enabled: true,
        models: "glm-*".into(),
        setup: None,
        key: Some(true),
    };
    rig.router.live().copy(now_ms(), &[zai])
}

#[tokio::test]
async fn n02_a_threads_refusal_counts_as_a_request_and_never_as_an_error() {
    let rig = rig(Some("test-key-test-key")).await;
    let refused = post(rig.port, Some("message-threads-2026-08-12")).await;
    assert!(
        refused.contains(" 400 "),
        "the client still gets 400: {refused}"
    );
    let answered = post(rig.port, None).await;
    assert!(answered.contains(" 200 "), "{answered}");
    let rows = rows(&rig, 2).await;
    let threads = rows
        .iter()
        .find(|row| row.status == 400)
        .expect("the refusal is a history row");
    assert_eq!(threads.lane, "zai");
    assert_eq!(threads.reason.as_deref(), Some("threads beta"));
    assert_eq!(threads.tokens_in, Some(0), "a refusal costs no tokens");
    assert_eq!(threads.tokens_out, Some(0), "a refusal costs no tokens");
    let copy = copy(&rig);
    let lane = copy
        .lanes
        .iter()
        .find(|lane| lane.id == "zai")
        .expect("zai lane");
    assert_eq!(lane.requests, 2, "both requests count");
    assert_eq!(lane.errors, 0, "the refusal is not an error");
    assert!(
        lane.causes.is_empty(),
        "no failure cause: {:?}",
        lane.causes
    );
    assert_eq!(copy.errors_5m, 0);
    assert_eq!(copy.last_error, None);
    assert_eq!(copy.recent_counts.failed_15m, 0);
    let _ = rig.stop.send(true);
}

#[tokio::test]
async fn n02_a_no_key_refusal_is_still_an_error() {
    let rig = rig(None).await;
    let refused = post(rig.port, None).await;
    assert!(refused.contains(" 400 "), "{refused}");
    let rows = rows(&rig, 1).await;
    assert_eq!(rows[0].status, 400);
    assert_ne!(rows[0].reason.as_deref(), Some("threads beta"));
    let copy = copy(&rig);
    let lane = copy
        .lanes
        .iter()
        .find(|lane| lane.id == "zai")
        .expect("zai lane");
    assert_eq!(lane.requests, 1);
    assert_eq!(lane.errors, 1, "a missing key is an error");
    assert_eq!(copy.errors_5m, 1);
    assert_eq!(copy.recent_counts.failed_15m, 1);
    let _ = rig.stop.send(true);
}
