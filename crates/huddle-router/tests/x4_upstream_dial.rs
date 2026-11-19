//! X4: the upstream dial races its addresses and a failed dial's line names the target and the
//! address family.

use huddle_config::env::Env;
use huddle_router::anthropic::{PassCtx, pass_through_handler};
use huddle_router::dial::BoxFuture;
use huddle_router::server::{BODY_LIMIT, ServerLimits, bind, serve};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    ports::lease,
};
use rustls::RootCertStore;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

type Lines = Arc<Mutex<Vec<String>>>;

async fn exchange(port: u16, request: String) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(request.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\n\r\n")
}

/// A pass-through to `target` whose resolver answers `addrs`, with its log lines collected.
async fn pass_rig(target: String, addrs: Vec<SocketAddr>) -> (u16, Lines) {
    let client = UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle: Duration::from_secs(5),
    })
    .with_resolver(Arc::new(move |_host, _port| {
        let addrs = addrs.clone();
        Box::pin(async move { Ok::<_, io::Error>(addrs) }) as BoxFuture<io::Result<Vec<SocketAddr>>>
    }));
    let notes: Lines = Arc::default();
    let sink = notes.clone();
    let ctx = Arc::new(PassCtx {
        client: Arc::new(client),
        target: target.parse().expect("target"),
        body_limit: BODY_LIMIT,
        note: Arc::new(move |l: &str| sink.lock().unwrap().push(l.to_string())),
        on_outcome: None,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        let _keep = tx;
        serve(
            listener,
            pass_through_handler(ctx),
            ServerLimits::default(),
            rx,
        )
        .await
        .expect("serve")
    });
    (port, notes)
}

async fn wait_line(lines: &Lines, needle: &str) -> String {
    for _ in 0..400 {
        if let Some(line) = lines.lock().unwrap().iter().find(|l| l.contains(needle)) {
            return line.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no line with {needle}: {:?}", lines.lock().unwrap());
}

#[tokio::test]
async fn x4_a_request_answers_through_the_second_address() {
    let upstream = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    // A leased local port nothing listens on: the dial to it fails without a packet leaving
    // this machine, and the race answers through the second address.
    let hole_lease = lease();
    let hole: SocketAddr = format!("127.0.0.1:{}", hole_lease.port())
        .parse()
        .expect("addr");
    let (port, _notes) = pass_rig(
        format!("http://api.test:{}", upstream.port()),
        vec![hole, upstream.addr()],
    )
    .await;
    let started = Instant::now();
    let answer = exchange(port, get("/v1/x")).await;
    let took = started.elapsed();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(took < Duration::from_secs(1), "answered in {took:?}");
    eprintln!("x4 second-address answer took {took:?}");
}

#[tokio::test]
async fn x4_a_failed_dial_line_names_target_and_family() {
    let dead_lease = lease();
    let dead = dead_lease.port();
    let (port, notes) = pass_rig(
        format!("http://secret-host.test:{dead}"),
        vec![format!("127.0.0.1:{dead}").parse().expect("addr")],
    )
    .await;
    exchange(port, get("/v1/x")).await;
    let line = wait_line(&notes, "anthropic-pass error").await;
    assert!(line.contains("phase=connect"), "{line}");
    assert!(line.contains("target=api family=v4"), "{line}");
    let trace = &line[line.find("phase=").expect("trace suffix")..];
    assert!(!trace.contains("secret-host"), "{trace}");
}
