//! A decrypted CONNECT starts one upstream dial in the background when the API host's pool has
//! no idle socket and no pre-dial is running. The 200 never waits for it, and a blind tunnel
//! never starts one.

use huddle_config::env::Env;
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
use huddle_pki::leaf::LeafCache;
use huddle_router::connect::{ConnectCtx, Decrypt, DialFn, TunnelTracker, Warm, connect_handler};
use huddle_router::server::{Handler, ServerLimits, bind, full_body, serve};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use hyper::{Request, Response, Uri};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const PATIENCE: Duration = Duration::from_secs(2);

struct Rig {
    port: u16,
    client: Arc<UpstreamClient>,
    url: Uri,
    // Keeps the CA folder alive for the rig's life.
    _home: TempHome,
}

fn client() -> Arc<UpstreamClient> {
    Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: rustls::RootCertStore::empty(),
        idle: Duration::from_secs(5),
    }))
}

async fn rig(upstream_url: &str) -> Rig {
    let home = TempHome::new();
    let dir = home.root().join(".local/share/huddle/ca");
    load_or_create(&dir, SystemTime::now()).expect("ca");
    let leaf = Arc::new(LeafCache::new(dir, Arc::new(|_: &str| {})));
    let client = client();
    let url: Uri = upstream_url.parse().expect("uri");
    let warm: Warm = {
        let (client, url) = (Arc::clone(&client), url.clone());
        Arc::new(move || {
            let (client, url) = (Arc::clone(&client), url.clone());
            tokio::spawn(async move { client.warm(&url).await });
        })
    };
    let intercept: Handler = Arc::new(|_req: Request<hyper::body::Incoming>| {
        Box::pin(async { Response::new(full_body("{}")) })
    });
    let blind_target = free_port();
    let dial: DialFn = Arc::new(move |_t| {
        Box::pin(async move { TcpStream::connect(("127.0.0.1", blind_target)).await })
    });
    let ctx = Arc::new(ConnectCtx {
        log: Arc::new(|_| {}),
        env: Env::with(&[]),
        dial: Some(dial),
        idle: Duration::from_secs(600),
        tunnels: TunnelTracker::new(),
        decrypt: Some(Arc::new(
            Decrypt::new(leaf, intercept, ServerLimits::default()).with_warm(warm),
        )),
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        serve(listener, connect_handler(ctx), ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        port,
        client,
        url,
        _home: home,
    }
}

async fn upstream() -> FakeUpstream {
    FakeUpstream::start(|_, _| Step::answer(200, "{}")).await
}

/// Sends CONNECT and returns the status line with the time the answer took.
async fn connect(port: u16, target: &str) -> (TcpStream, String, Duration) {
    let started = Instant::now();
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        tokio::time::timeout(PATIENCE, s.read_exact(&mut byte))
            .await
            .expect("head in time")
            .expect("read head");
        head.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&head)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    (s, line, started.elapsed())
}

async fn until<F: Fn() -> bool>(ready: F) -> bool {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ready()
}

fn api_target() -> String {
    format!("{ROUTER_HOST}:443")
}

#[tokio::test]
async fn x44_a_decrypted_connect_pre_dials_once() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    let _tunnel = connect(rig.port, &api_target()).await;
    assert!(
        until(|| fake.connections() == 1 && rig.client.idle_sockets(&rig.url) == 1).await,
        "connections {} idle {}",
        fake.connections(),
        rig.client.idle_sockets(&rig.url)
    );
}

#[tokio::test]
async fn x44_ten_connects_at_once_dial_once() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    let port = rig.port;
    let tunnels = futures_join(port).await;
    assert!(until(|| rig.client.idle_sockets(&rig.url) == 1).await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.connections(), 1);
    drop(tunnels);
}

async fn futures_join(port: u16) -> Vec<TcpStream> {
    let mut tasks = Vec::new();
    for _ in 0..10 {
        tasks.push(tokio::spawn(
            async move { connect(port, &api_target()).await.0 },
        ));
    }
    let mut out = Vec::new();
    for task in tasks {
        out.push(task.await.expect("join"));
    }
    out
}

#[tokio::test]
async fn x44_no_pre_dial_when_a_socket_is_idle() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    let _first = connect(rig.port, &api_target()).await;
    assert!(until(|| rig.client.idle_sockets(&rig.url) == 1).await);
    let _second = connect(rig.port, &api_target()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.connections(), 1);
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
}

#[tokio::test]
async fn x44_a_blind_tunnel_never_pre_dials() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    // The blind dial points at a closed port: the CONNECT answers 502, and nothing warms.
    let _ = connect_any(rig.port, "example.test:443").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.connections(), 0);
}

/// Sends CONNECT and reads whatever head comes back.
async fn connect_any(port: u16, target: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(PATIENCE, s.read(&mut buf))
        .await
        .expect("answer in time")
        .unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

#[tokio::test]
async fn x44_an_unreachable_upstream_never_delays_the_200() {
    let refused = format!("http://127.0.0.1:{}", free_port());
    let rig = rig(&refused).await;
    let (_tunnel, line, took) = connect(rig.port, &api_target()).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    assert!(took < Duration::from_millis(200), "took {took:?}");
}
