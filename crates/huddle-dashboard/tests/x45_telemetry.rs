//! X45: every request that reached an upstream attempt shows `conn`, `dial_ms` and `router_us`
//! in its live row and in its one log line, on the whole-body and the streamed route.

mod admin_support;
use huddle_dashboard::dashboard::DashboardInputs;

use huddle_config::{env::Env, paths::Paths};
use huddle_router::dispatch::{Router, RouterConfig};
use huddle_router::server::{ServerLimits, bind, serve};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

type Lines = Arc<Mutex<Vec<String>>>;

struct Rig {
    port: u16,
    lines: Lines,
    _home: TempHome,
    _stop: watch::Sender<bool>,
}

async fn rig(anthropic_url: &str) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let lines: Lines = Arc::default();
    let sink = lines.clone();
    let router = Router::new(
        RouterConfig {
            env: env.clone(),
            paths: paths.clone(),
            port,
            anthropic_url: anthropic_url.parse().expect("uri"),
            log: Arc::new(move |l| sink.lock().unwrap().push(l)),
            history: None,
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &[],
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(Some(admin_support::admin_for(
        &router,
        DashboardInputs::default(),
        &env,
        &paths,
    )));
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        port,
        lines,
        _home: home,
        _stop: stop,
    }
}

fn post_of(port: u16, pad_bytes: usize) -> String {
    let pad = "x".repeat(pad_bytes);
    let body = format!(r#"{{"model":"claude-opus-5-5","messages":[],"pad":"{pad}"}}"#);
    format!(
        "POST /v1/messages?secret=q HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nx-api-key: sk-header-secret\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn send(rig: &Rig, request: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", rig.port))
        .await
        .expect("connect");
    s.write_all(request.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

async fn state(port: u16) -> Value {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(
        format!(
            "GET /huddle-router/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .expect("write");
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out))
        .await
        .expect("state answer")
        .expect("read");
    let text = String::from_utf8_lossy(&out).into_owned();
    let body = text.split_once("\r\n\r\n").expect("head").1;
    serde_json::from_str(body).expect("json")
}

/// The finished rows, newest first, once `want` of them are in the live state.
async fn rows(rig: &Rig, want: usize) -> Vec<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = state(rig.port).await;
        let recent = snapshot["recent"].as_array().cloned().unwrap_or_default();
        if recent.len() >= want {
            return recent;
        }
        assert!(std::time::Instant::now() < deadline, "only {recent:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The `POST /v1/messages` lines once their count is stable across one poll, read with a 5 s
/// deadline: a fixed wait reads the log before the request's line is written under load.
async fn request_lines(rig: &Rig) -> Vec<String> {
    let read = || {
        rig.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("POST /v1/messages"))
            .cloned()
            .collect::<Vec<String>>()
    };
    let mut lines = read();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let next = read();
        if !next.is_empty() && next.len() == lines.len() {
            return next;
        }
        lines = next;
    }
    lines
}

#[tokio::test]
async fn x45_a_fresh_then_a_reused_request_show_conn_and_dial() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(&anthropic.url()).await;
    send(&r, &post_of(r.port, 0)).await;
    rows(&r, 1).await;
    send(&r, &post_of(r.port, 0)).await;
    let recent = rows(&r, 2).await;
    let (second, first) = (&recent[0], &recent[1]);
    assert_eq!(first["conn"], "fresh", "{first}");
    assert!(first["dial_ms"].is_u64(), "{first}");
    assert_eq!(second["conn"], "reused", "{second}");
    assert!(second["dial_ms"].is_null(), "{second}");
    for row in [first, second] {
        assert!(row["router_us"].as_u64().unwrap_or(0) > 0, "{row}");
    }
}

#[tokio::test]
async fn x45_the_log_line_of_a_streamed_success_carries_the_three_facts() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(&anthropic.url()).await;
    let answer = send(&r, &post_of(r.port, 300 * 1024)).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let lines = request_lines(&r).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(
        line.contains("-> anthropic 200 conn=fresh dial_ms="),
        "{line}"
    );
    let tail = line.rsplit_once(" router_us=").expect("router_us").1;
    assert!(tail.parse::<u64>().is_ok_and(|us| us > 0), "{line}");
}

#[tokio::test]
async fn x45_a_failed_request_keeps_its_trace_and_adds_router_us() {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", dead.local_addr().expect("addr"));
    drop(dead);
    let r = rig(&url).await;
    let answer = send(&r, &post_of(r.port, 0)).await;
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    let lines = request_lines(&r).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(line.contains("error ECONNREFUSED phase=connect"), "{line}");
    assert!(line.contains(" conn=fresh dns_ms="), "{line}");
    let tail = line.rsplit_once(" router_us=").expect("router_us").1;
    assert!(tail.parse::<u64>().is_ok(), "{line}");
    assert_eq!(line.matches("conn=").count(), 1, "{line}");
}

#[tokio::test]
async fn x45_the_line_holds_no_query_header_or_body_text() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(&anthropic.url()).await;
    send(&r, &post_of(r.port, 0)).await;
    send(&r, &post_of(r.port, 300 * 1024)).await;
    let lines = request_lines(&r).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    for line in lines {
        for secret in ["secret=q", "sk-header-secret", "xxxx", "\"pad\""] {
            assert!(!line.contains(secret), "{secret} in {line}");
        }
    }
}
