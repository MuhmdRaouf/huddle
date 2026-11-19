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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};

const PATIENCE: Duration = Duration::from_secs(2);

struct Rig {
    port: u16,
    client: Arc<UpstreamClient>,
    url: Uri,
    /// Pre-dials that have ended, pooled or skipped.
    warmed: Arc<AtomicUsize>,
    // Keeps the CA folder alive for the rig's life.
    _home: TempHome,
}

fn client(roots: rustls::RootCertStore) -> Arc<UpstreamClient> {
    Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots,
        idle: Duration::from_secs(5),
    }))
}

async fn rig(upstream_url: &str) -> Rig {
    rig_with(upstream_url, client(rustls::RootCertStore::empty())).await
}

async fn rig_with(upstream_url: &str, client: Arc<UpstreamClient>) -> Rig {
    let home = TempHome::new();
    let dir = home.root().join(".local/share/huddle/ca");
    load_or_create(&dir, SystemTime::now()).expect("ca");
    let leaf = Arc::new(LeafCache::new(dir, Arc::new(|_: &str| {})));
    let url: Uri = upstream_url.parse().expect("uri");
    let warmed = Arc::new(AtomicUsize::new(0));
    let warm: Warm = {
        let (client, url, warmed) = (Arc::clone(&client), url.clone(), Arc::clone(&warmed));
        Arc::new(move || {
            let (client, url, warmed) = (Arc::clone(&client), url.clone(), Arc::clone(&warmed));
            tokio::spawn(async move {
                client.warm(&url).await;
                warmed.fetch_add(1, Ordering::SeqCst);
            });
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
        warmed,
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

/// The upstream's accept count once it has seen a connection: the fake counts on its own accept
/// thread, which can lag the client's finished dial on a busy machine.
async fn accepted(count: impl Fn() -> usize) -> usize {
    until(|| count() > 0).await;
    count()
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
    assert!(until(|| rig.warmed.load(Ordering::SeqCst) == 10).await);
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
    assert_eq!(accepted(|| fake.connections()).await, 1);
    drop(tunnels);
}

/// A relay in front of the TLS fake that holds its first connection, mid TLS handshake, until
/// `release` fires, and counts every connection it accepts.
struct HeldDial {
    port: u16,
    accepted: Arc<AtomicUsize>,
    release: Arc<Notify>,
}

async fn held_dial(fake: &FakeUpstream) -> HeldDial {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
    let port = listener.local_addr().expect("relay addr").port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let target = fake.addr();
    {
        let (accepted, release) = (Arc::clone(&accepted), Arc::clone(&release));
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let first = accepted.fetch_add(1, Ordering::SeqCst) == 0;
                let release = Arc::clone(&release);
                tokio::spawn(async move {
                    if first {
                        release.notified().await;
                    }
                    let Ok(mut outbound) = TcpStream::connect(target).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
    }
    HeldDial {
        port,
        accepted,
        release,
    }
}

fn trusting(fake: &FakeUpstream) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(fake.ca_der()))
        .expect("trust the fake");
    roots
}

#[tokio::test]
async fn x134_nine_connects_during_a_held_first_dial_never_dial_again() {
    let fake = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let held = held_dial(&fake).await;
    let url = format!("https://localhost:{}", held.port);
    let rig = rig_with(&url, client(trusting(&fake))).await;
    let _first = connect(rig.port, &api_target()).await;
    assert!(until(|| held.accepted.load(Ordering::SeqCst) == 1).await);
    let mut rest = Vec::new();
    for _ in 0..9 {
        rest.push(connect(rig.port, &api_target()).await.0);
    }
    held.release.notify_one();
    assert!(
        until(|| rig.client.idle_sockets(&rig.url) == 1).await,
        "relay {} upstream {}",
        held.accepted.load(Ordering::SeqCst),
        fake.connections()
    );
    for _ in 0..9 {
        rest.push(connect(rig.port, &api_target()).await.0);
    }
    assert!(until(|| rig.warmed.load(Ordering::SeqCst) == 19).await);
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
    assert_eq!(accepted(|| held.accepted.load(Ordering::SeqCst)).await, 1);
    assert_eq!(accepted(|| fake.connections()).await, 1);
}

#[tokio::test]
async fn x134_a_just_pooled_pre_dial_is_never_evicted_as_not_ready() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    rig.client.warm(&rig.url).await;
    // No await between the pool and the look: the socket's connection task has not run yet.
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
    let _tunnels = futures_join(rig.port).await;
    assert!(until(|| rig.warmed.load(Ordering::SeqCst) == 10).await);
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
    assert_eq!(accepted(|| fake.connections()).await, 1);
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
    assert!(until(|| rig.warmed.load(Ordering::SeqCst) == 2).await);
    assert_eq!(accepted(|| fake.connections()).await, 1);
    assert_eq!(rig.client.idle_sockets(&rig.url), 1);
}

#[tokio::test]
async fn x44_a_blind_tunnel_never_pre_dials() {
    let fake = upstream().await;
    let rig = rig(&fake.url()).await;
    // The blind dial points at a closed port: the CONNECT answers 502, and nothing warms.
    let _ = connect_any(rig.port, "example.test:443").await;
    let seen = settled(
        || fake.connections(),
        Duration::from_millis(100),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(seen, 0, "a blind tunnel never pre-dials");
}

/// Polls `count` until it has held one value for `quiet`, at most `limit`, and returns it.
async fn settled(count: impl Fn() -> usize, quiet: Duration, limit: Duration) -> usize {
    let deadline = Instant::now() + limit;
    let mut seen = count();
    let mut since = Instant::now();
    while since.elapsed() < quiet && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let now = count();
        if now != seen {
            seen = now;
            since = Instant::now();
        }
    }
    seen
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
