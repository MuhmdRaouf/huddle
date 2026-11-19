use huddle_config::env::Env;
use huddle_router::anthropic::{PassCtx, pass_through_handler};
use huddle_router::connect::{ConnectCtx, DialFn, TunnelTracker, connect_handler};
use huddle_router::server::{BODY_LIMIT, ServerLimits, bind, serve};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use rustls::RootCertStore;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

const IDLE: Duration = Duration::from_millis(300);

/// A target that echoes and reports when its side of a connection reaches EOF.
async fn target() -> (u16, mpsc::UnboundedReceiver<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (closed_tx, closed_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let closed = closed_tx.clone();
            tokio::spawn(async move {
                let (mut r, mut w) = sock.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = closed.send(());
            });
        }
    });
    (port, closed_rx)
}

async fn tunnel_router(target_port: u16, tunnels: Arc<TunnelTracker>) -> u16 {
    let dial: DialFn = Arc::new(move |_| {
        Box::pin(async move { TcpStream::connect(("127.0.0.1", target_port)).await })
    });
    let ctx = Arc::new(ConnectCtx {
        log: Arc::new(|_| {}),
        env: Env::with(&[]),
        dial: Some(dial),
        tunnels,
        decrypt: None,
        idle: IDLE,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        let _keep = _tx;
        serve(listener, connect_handler(ctx), ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    port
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

async fn expect_eof(s: &mut TcpStream, within: Duration) {
    let mut buf = [0u8; 8];
    let n = tokio::time::timeout(within, s.read(&mut buf))
        .await
        .expect("the tunnel closes within the limit")
        .unwrap_or(0);
    assert_eq!(n, 0, "the tunnel closed without a byte");
}

#[tokio::test]
async fn x47_a_quiet_blind_tunnel_closes_after_the_idle_limit() {
    let (port, mut closed) = target().await;
    let router = tunnel_router(port, TunnelTracker::new()).await;
    let mut client = open_tunnel(router).await;
    expect_eof(&mut client, Duration::from_secs(1)).await;
    tokio::time::timeout(Duration::from_secs(1), closed.recv())
        .await
        .expect("the target sees its socket closed");
}

#[tokio::test]
async fn x47_a_byte_every_100_ms_keeps_a_tunnel_open() {
    let (port, _closed) = target().await;
    let router = tunnel_router(port, TunnelTracker::new()).await;
    let mut client = open_tunnel(router).await;
    for _ in 0..10 {
        client.write_all(b"x").await.expect("write");
        let mut back = [0u8; 1];
        tokio::time::timeout(Duration::from_secs(1), client.read_exact(&mut back))
            .await
            .expect("timely")
            .expect("the tunnel is still open");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn relay_rig(idle: Duration, upstream: FakeUpstream) -> u16 {
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle,
    }));
    let ctx = Arc::new(PassCtx {
        client,
        target: upstream.url().parse().expect("target"),
        body_limit: BODY_LIMIT,
        note: Arc::new(|_: &str| {}),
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
    port
}

async fn open_relay(port: u16) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(b"GET /v1/ws HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .await
        .expect("head");
    let head = read_head(&mut s).await;
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    s
}

#[tokio::test]
async fn x47_a_quiet_websocket_relay_closes() {
    let upstream = FakeUpstream::start(|_, _| Step::upgrade_echo()).await;
    let port = relay_rig(IDLE, upstream).await;
    let mut client = open_relay(port).await;
    expect_eof(&mut client, Duration::from_secs(1)).await;
}

#[tokio::test]
async fn x47_a_busy_relay_stays_open() {
    let upstream = FakeUpstream::start(|_, _| Step::upgrade_echo()).await;
    let port = relay_rig(IDLE, upstream).await;
    let mut client = open_relay(port).await;
    for _ in 0..10 {
        client.write_all(b"x").await.expect("write");
        let mut back = [0u8; 1];
        tokio::time::timeout(Duration::from_secs(1), client.read_exact(&mut back))
            .await
            .expect("timely")
            .expect("the relay is still open");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn x47_a_closed_tunnel_leaves_no_tracked_tunnel() {
    let (port, _closed) = target().await;
    let tunnels = TunnelTracker::new();
    let router = tunnel_router(port, tunnels.clone()).await;
    let mut client = open_tunnel(router).await;
    assert_eq!(tunnels.count(), 1);
    expect_eof(&mut client, Duration::from_secs(1)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tunnels.count() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the tracked tunnel is gone"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A target that writes one byte every 100 ms and reads nothing: traffic flows one way only.
async fn one_way_target() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = sock.split();
                let mut buf = [0u8; 8];
                let write = async {
                    loop {
                        if w.write_all(b"x").await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                tokio::select! {
                    _ = write => {}
                    _ = r.read(&mut buf) => {}
                }
            });
        }
    });
    port
}

/// A long server stream with no client bytes holds the tunnel open past the idle limit.
#[tokio::test]
async fn x152_one_way_traffic_outlives_the_idle_limit() {
    let port = one_way_target().await;
    let router = tunnel_router(port, TunnelTracker::new()).await;
    let mut client = open_tunnel(router).await;
    let end = tokio::time::Instant::now() + IDLE * 4;
    let mut buf = [0u8; 1];
    while tokio::time::Instant::now() < end {
        let n = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
            .await
            .expect("timely")
            .expect("read");
        assert_eq!(n, 1, "the tunnel is still open");
    }
}
