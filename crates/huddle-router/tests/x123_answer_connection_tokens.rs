//! X123: a header the upstream answer's `Connection` names belongs to that hop only.
//!
//! A counting allocator checks that an answer without such a header costs what a plain copy costs.

use http_body_util::BodyExt;
use huddle_catalog::providers::provider_by_id;
use huddle_config::{env::Env, paths::Paths};
use huddle_keystore::port::SecretString;
use huddle_router::{
    dispatch::{Router, RouterConfig},
    keycache::{KeyRead, KeySources},
    lane::Lane,
    server::{ServerLimits, bind, serve},
    upstream::{IDLE_TIMEOUT, UpstreamClient, UpstreamConfig, response_headers},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use hyper::body::Bytes;
use hyper::header::{CONNECTION, HeaderMap, HeaderValue};
use hyper::{Method, Request};
use rustls::RootCertStore;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static COUNTED: Cell<bool> = const { Cell::new(false) };
}

struct Counting;

fn bump() {
    if COUNTED.try_with(Cell::get).unwrap_or(false) {
        ALLOCS.fetch_add(1, Relaxed);
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Allocations `work` makes on this thread.
fn allocations<T>(work: impl FnOnce() -> T) -> usize {
    ALLOCS.store(0, Relaxed);
    COUNTED.with(|c| c.set(true));
    let kept = work();
    COUNTED.with(|c| c.set(false));
    drop(kept);
    ALLOCS.load(Relaxed)
}

fn map_with(connection: Option<&'static str>) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Some(value) = connection {
        h.insert(CONNECTION, HeaderValue::from_static(value));
    }
    h.append("x-rep", HeaderValue::from_static("a"));
    h.append("x-rep", HeaderValue::from_static("b"));
    h.insert("content-type", HeaderValue::from_static("text/plain"));
    h.insert("request-id", HeaderValue::from_static("req_1"));
    h.insert("x-hop", HeaderValue::from_static("1"));
    h
}

#[test]
fn x123_a_header_named_by_the_answers_connection_is_dropped() {
    let mut h = HeaderMap::new();
    h.insert(CONNECTION, HeaderValue::from_static("close, X-Hop"));
    h.insert("x-hop", HeaderValue::from_static("1"));
    h.insert("x-keep", HeaderValue::from_static("2"));
    let out = response_headers(&h);
    assert!(out.get("x-hop").is_none(), "{out:?}");
    assert_eq!(out.get("x-keep").expect("keep"), "2");
}

#[test]
fn x123_tokens_match_any_case_and_across_several_connection_headers() {
    let mut h = HeaderMap::new();
    h.append(CONNECTION, HeaderValue::from_static("keep-alive, X-ONE"));
    h.append(
        CONNECTION,
        HeaderValue::from_static("  x-Two ,,not a name, "),
    );
    h.insert("x-one", HeaderValue::from_static("1"));
    h.insert("x-two", HeaderValue::from_static("2"));
    h.insert("x-three", HeaderValue::from_static("3"));
    let out = response_headers(&h);
    assert!(out.get("x-one").is_none(), "{out:?}");
    assert!(out.get("x-two").is_none(), "{out:?}");
    assert_eq!(out.get("x-three").expect("three"), "3");
}

#[test]
fn x123_an_answer_without_connection_keeps_every_header_in_order() {
    let h = map_with(None);
    let out = response_headers(&h);
    let reps: Vec<_> = out.get_all("x-rep").iter().map(|v| v.as_bytes()).collect();
    assert_eq!(reps, [b"a" as &[u8], b"b"]);
    assert_eq!(out.get("x-hop").expect("hop"), "1");
    assert_eq!(out.len(), h.len());
}

#[test]
fn x123_an_answer_without_connection_allocates_as_it_did_before() {
    let _serial = serial();
    for connection in [None, Some("keep-alive")] {
        let h = map_with(connection);
        let copy = |h: &HeaderMap| {
            let mut out = HeaderMap::new();
            for (name, value) in h.iter() {
                if name.as_str() == "connection" {
                    continue;
                }
                out.append(name.clone(), value.clone());
            }
            out
        };
        // Warm any lazy state before counting.
        drop(copy(&h));
        drop(response_headers(&h));
        let plain = allocations(|| copy(&h));
        let ours = allocations(|| response_headers(&h));
        assert_eq!(ours, plain, "connection {connection:?}: {ours} vs {plain}");
    }
}

const BODY: &str = r#"{"model":"claude-haiku-5-5","messages":[]}"#;

async fn post(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
        BODY.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out))
        .await
        .expect("timely")
        .expect("read");
    String::from_utf8_lossy(&out).to_lowercase()
}

fn hop_answer(status: u16, content_type: &str) -> Step {
    Step::raw(
        status,
        vec![
            ("connection".into(), "x-hop".into()),
            ("x-hop".into(), "1".into()),
            ("x-keep".into(), "2".into()),
            ("content-type".into(), content_type.into()),
        ],
        b"{\"ok\":true}".to_vec(),
    )
}

#[tokio::test]
async fn x123_the_anthropic_leg_drops_the_named_header() {
    let anthropic = FakeUpstream::start(|_, _| hop_answer(200, "application/json")).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: None,
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(config, &[]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    let out = post(port).await;
    let _ = stop.send(true);
    assert!(out.contains("x-keep: 2"), "{out}");
    assert!(!out.contains("x-hop"), "{out}");
}

async fn through_a_lane(status: u16, content_type: &str) -> hyper::HeaderMap {
    let content_type = content_type.to_string();
    let upstream = FakeUpstream::start(move |_, _| hop_answer(status, &content_type)).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str()), ("ZAI_ROUTER_URL", &upstream.url())]);
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle: IDLE_TIMEOUT,
    }));
    let read: KeyRead = Arc::new(|| Ok(Some(SecretString::new("test-key-test-key".to_string()))));
    let lane = Lane::build(
        provider_by_id("zai").expect("zai"),
        &env,
        KeySources {
            env_key: None,
            os: None,
            file: read,
        },
        client,
        Arc::new(|_| {}),
    )
    .expect("lane");
    let parts = Request::builder()
        .method(Method::POST)
        .uri("/v1/messages")
        .body(())
        .expect("request")
        .into_parts()
        .0;
    let body = Bytes::from_static(br#"{"model":"glm-5.3","messages":[]}"#);
    let response =
        tokio::time::timeout(Duration::from_secs(5), lane.forward(parts, body, "glm-5.3"))
            .await
            .expect("the lane answers within 5 s");
    let (head, body) = response.into_parts();
    let _ = tokio::time::timeout(Duration::from_secs(5), body.collect())
        .await
        .expect("the body collects within 5 s");
    head.headers
}

#[tokio::test]
async fn x123_a_lane_answer_drops_the_named_header() {
    // A 200 is streamed through; a 400 that is no refusal is buffered and sent whole.
    for (status, kind) in [(200, "text/event-stream"), (400, "application/json")] {
        let headers = through_a_lane(status, kind).await;
        assert!(headers.get("x-hop").is_none(), "{status}: {headers:?}");
        assert_eq!(headers.get("x-keep").expect("keep"), "2", "{status}");
    }
}
