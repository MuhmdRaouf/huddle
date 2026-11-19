use huddle_config::env::Env;
use huddle_router::anthropic::{PassCtx, pass_through_handler};
use huddle_router::connect::{ConnectCtx, DialFn, DrainOutcome, TunnelTracker, connect_handler};
use huddle_router::server::{BODY_LIMIT, ServerLimits, bind, serve};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use rustls::RootCertStore;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const IDLE: Duration = Duration::from_millis(300);
const HOLD: Duration = Duration::from_millis(1200);
const STEP: Duration = Duration::from_millis(100);

type Lines = Arc<Mutex<Vec<String>>>;

fn lines_of(lines: &Lines) -> Vec<String> {
    lines.lock().map(|l| l.clone()).unwrap_or_default()
}

/// Which way a target moves bytes: it writes one every `STEP`, reads and drops, or both stay silent.
#[derive(Clone, Copy)]
enum Mode {
    Writer,
    Sink,
    Silent,
}

async fn target(mode: Mode) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = sock.split();
                match mode {
                    Mode::Writer => {
                        let mut buf = [0u8; 8];
                        let write = async {
                            loop {
                                if w.write_all(b"x").await.is_err() {
                                    return;
                                }
                                tokio::time::sleep(STEP).await;
                            }
                        };
                        tokio::select! {
                            _ = write => {}
                            _ = r.read(&mut buf) => {}
                        }
                    }
                    Mode::Sink => {
                        let _ = tokio::io::copy(&mut r, &mut tokio::io::sink()).await;
                    }
                    Mode::Silent => {
                        let mut buf = [0u8; 8];
                        let _ = r.read(&mut buf).await;
                    }
                }
            });
        }
    });
    port
}

async fn tunnel_router(target_port: u16, tunnels: Arc<TunnelTracker>, log: Lines) -> u16 {
    let dial: DialFn = Arc::new(move |_| {
        Box::pin(async move { TcpStream::connect(("127.0.0.1", target_port)).await })
    });
    let ctx = Arc::new(ConnectCtx {
        log: Arc::new(move |line: String| {
            if let Ok(mut l) = log.lock() {
                l.push(line);
            }
        }),
        env: Env::with(&[]),
        dial: Some(dial),
        tunnels,
        decrypt: None,
        idle: IDLE,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        let _keep = tx;
        serve(listener, connect_handler(ctx), ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    port
}

async fn read_head(s: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut byte))
            .await
            .expect("timely")
            .expect("read");
        assert_eq!(n, 1, "closed before head end");
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

async fn open_tunnel(port: u16) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n")
        .await
        .expect("write");
    read_head(&mut s).await;
    s
}

async fn expect_eof(s: &mut TcpStream, within: Duration) {
    let mut buf = [0u8; 8];
    // Bytes the target still had in flight drain first; EOF follows.
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let n = tokio::time::timeout(left, s.read(&mut buf))
            .await
            .expect("the tunnel closes within the limit")
            .unwrap_or(0);
        if n == 0 {
            return;
        }
    }
}

#[tokio::test]
async fn x128_a_server_only_stream_stays_open() {
    let port = target(Mode::Writer).await;
    let log: Lines = Lines::default();
    let router = tunnel_router(port, TunnelTracker::new(), log.clone()).await;
    let mut client = open_tunnel(router).await;
    let end = tokio::time::Instant::now() + HOLD;
    let mut buf = [0u8; 1];
    while tokio::time::Instant::now() < end {
        let n = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
            .await
            .expect("timely")
            .expect("read");
        assert_eq!(n, 1, "the tunnel is still open");
    }
    assert!(
        !lines_of(&log).iter().any(|l| l.contains("reason=idle")),
        "a busy tunnel logs no idle line"
    );
}

#[tokio::test]
async fn x128_a_client_only_upload_stays_open() {
    let port = target(Mode::Sink).await;
    let log: Lines = Lines::default();
    let router = tunnel_router(port, TunnelTracker::new(), log.clone()).await;
    let mut client = open_tunnel(router).await;
    let end = tokio::time::Instant::now() + HOLD;
    while tokio::time::Instant::now() < end {
        client.write_all(b"x").await.expect("the tunnel is open");
        tokio::time::sleep(STEP).await;
    }
    client.write_all(b"x").await.expect("the last write");
    expect_eof(&mut client, Duration::from_secs(1)).await;
    assert_eq!(
        lines_of(&log)
            .iter()
            .filter(|l| l.contains("reason=idle"))
            .count(),
        1,
        "the close after the upload went quiet logs one line"
    );
}

#[tokio::test]
async fn x128_a_quiet_tunnel_logs_one_idle_line_without_the_host() {
    let port = target(Mode::Silent).await;
    let log: Lines = Lines::default();
    let router = tunnel_router(port, TunnelTracker::new(), log.clone()).await;
    let mut client = open_tunnel(router).await;
    expect_eof(&mut client, Duration::from_secs(1)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lines = lines_of(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    for want in ["reason=idle", "kind=tunnel", "idle_s=0", "target=other"] {
        assert!(line.contains(want), "{want} in {line}");
    }
    for never in ["example.test", "443", &port.to_string()] {
        assert!(!line.contains(never), "{never} in {line}");
    }
}

#[tokio::test]
async fn x128_a_quiet_relay_logs_one_idle_line() {
    let upstream = FakeUpstream::start(|_, _| Step::upgrade_echo()).await;
    let upstream_port = upstream
        .url()
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned();
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle: IDLE,
    }));
    let log: Lines = Lines::default();
    let sink = log.clone();
    let ctx = Arc::new(PassCtx {
        client,
        target: upstream.url().parse().expect("target"),
        body_limit: BODY_LIMIT,
        note: Arc::new(move |line: &str| {
            if let Ok(mut l) = sink.lock() {
                l.push(line.to_owned());
            }
        }),
        on_outcome: None,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        let _keep = (tx, upstream);
        serve(
            listener,
            pass_through_handler(ctx),
            ServerLimits::default(),
            rx,
        )
        .await
        .expect("serve")
    });
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(b"GET /v1/ws HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .await
        .expect("head");
    assert!(read_head(&mut s).await.starts_with("HTTP/1.1 101"));
    expect_eof(&mut s, Duration::from_secs(1)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let idle: Vec<String> = lines_of(&log)
        .into_iter()
        .filter(|l| l.contains("reason=idle"))
        .collect();
    assert_eq!(idle.len(), 1, "{idle:?}");
    for want in ["kind=relay", "idle_s=0", "target=api"] {
        assert!(idle[0].contains(want), "{want} in {}", idle[0]);
    }
    for never in ["api.anthropic.com", "/v1/ws", upstream_port.as_str()] {
        assert!(!idle[0].contains(never), "{never} in {}", idle[0]);
    }
}

#[tokio::test]
async fn x128_a_busy_tunnel_and_a_drain_log_no_idle_line() {
    let port = target(Mode::Writer).await;
    let log: Lines = Lines::default();
    let router = tunnel_router(port, TunnelTracker::new(), log.clone()).await;
    let mut client = open_tunnel(router).await;
    let mut buf = [0u8; 1];
    for _ in 0..8 {
        tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
            .await
            .expect("timely")
            .expect("read");
    }
    // The client leaves: a close the router did not choose logs nothing.
    drop(client);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !lines_of(&log).iter().any(|l| l.contains("reason=idle")),
        "{:?}",
        lines_of(&log)
    );
}

/// A tunnel the router itself closes — a drain that runs out of time sets `Phase::Closing` —
/// logs no idle line, however busy it was.
#[tokio::test]
async fn x152_a_drain_logs_no_idle_line() {
    let port = target(Mode::Writer).await;
    let log: Lines = Lines::default();
    let tunnels = TunnelTracker::new();
    let router = tunnel_router(port, Arc::clone(&tunnels), log.clone()).await;
    let mut client = open_tunnel(router).await;
    // The tunnel is streaming when the router decides to close it.
    let mut buf = [0u8; 1];
    tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
        .await
        .expect("timely")
        .expect("read");
    assert_eq!(tunnels.count(), 1);
    let outcome = tunnels.drain(Duration::from_millis(50)).await;
    assert_eq!(outcome, DrainOutcome::TimedOut, "the tunnel was still open");
    expect_eof(&mut client, Duration::from_secs(1)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tunnels.count() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the closed tunnel leaves the count"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !lines_of(&log).iter().any(|l| l.contains("reason=idle")),
        "{:?}",
        lines_of(&log)
    );
}
