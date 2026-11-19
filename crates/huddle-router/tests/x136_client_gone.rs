//! A request whose client has left is dropped at once: the upstream call ends, the in-flight
//! row and the pool permit are freed, and exactly one 499 history row is written. Silent
//! upstreams included. A client that is slow but alive is never cut.

use huddle_config::{env::Env, paths::Paths};
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
use huddle_router::{
    dispatch::{Router, RouterConfig, Tuning},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use rustls::{RootCertStore, pki_types::CertificateDer, pki_types::ServerName};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    time::timeout,
};

/// How soon a request must be freed once its client has left.
const LEAVE_LIMIT: Duration = Duration::from_secs(1);
/// How long a test waits for anything else.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long the raw upstream waits for its peer to speak before the thread ends.
const READ_DEADLINE: Duration = Duration::from_secs(5);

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

/// Which leg the request takes: the Anthropic pass-through or the zai lane.
#[derive(Clone, Copy)]
enum Leg {
    Anthropic,
    Lane,
}

impl Leg {
    fn model(self) -> &'static str {
        match self {
            Leg::Anthropic => "claude-sonnet-4",
            Leg::Lane => "glm-5.3",
        }
    }

    fn lane(self) -> &'static str {
        match self {
            Leg::Anthropic => "anthropic",
            Leg::Lane => "zai",
        }
    }
}

/// What the raw upstream does with the one connection it accepts.
#[derive(Clone, Copy)]
enum Mode {
    /// Reads the whole request, then holds the socket without answering.
    SilentAfterRequest,
    /// Answers 200 with an event-stream head and one chunk, then holds the socket.
    HeadAndChunkThenSilence,
    /// Reads the request head, then whatever body arrives, without answering, until the router
    /// closes.
    ReadUntilClose,
}

struct Upstream {
    url: String,
    /// The request head arrived.
    accepted: mpsc::Receiver<()>,
    /// The router closed the connection.
    closed: mpsc::Receiver<()>,
}

fn upstream(mode: Mode) -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let (accepted_tx, accepted) = mpsc::channel();
    let (closed_tx, closed) = mpsc::channel();
    std::thread::spawn(move || {
        // A test that fails before its request arrives must not leave this thread behind.
        let deadline = Instant::now() + PATIENCE;
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        };
        let _ = stream.set_nonblocking(false);
        // Every later read and write fails after the deadline, so a peer that goes silent ends
        // this thread instead of blocking it forever.
        let _ = stream.set_read_timeout(Some(READ_DEADLINE));
        let _ = stream.set_write_timeout(Some(READ_DEADLINE));
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(count) => seen.extend_from_slice(&chunk[..count]),
            }
        };
        let head = String::from_utf8_lossy(&seen[..head_end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if !matches!(mode, Mode::ReadUntilClose) {
            let mut have = seen.len() - head_end;
            while have < length {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => have += count,
                }
            }
        }
        let _ = accepted_tx.send(());
        if matches!(mode, Mode::HeadAndChunkThenSilence) {
            let answer = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\na\r\ndata: hi\n\n\r\n";
            if stream.write_all(answer.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
        }
        while matches!(stream.read(&mut chunk), Ok(count) if count > 0) {}
        let _ = closed_tx.send(());
    });
    Upstream {
        url,
        accepted,
        closed,
    }
}

struct Rig {
    rows: Arc<Collect>,
    router: Arc<Router>,
    port: u16,
    ca_der: Vec<u8>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

/// A router whose Anthropic origin (and, for the lane leg, zai origin) is `upstream_url`. With
/// `roots`, the router trusts them for its upstream TLS connections.
async fn rig(upstream_url: String, leg: Leg, roots: Option<RootCertStore>) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let mut vars = vec![("HOME", root.as_str())];
    if matches!(leg, Leg::Lane) {
        vars.push(("ZAI_ROUTER_URL", upstream_url.as_str()));
        vars.push(("ZAI_API_KEY", "test-key-test-key"));
    }
    let env = Env::with(&vars);
    let paths = Paths::from_env(&env).expect("paths");
    let ca = load_or_create(&paths.ca_dir, SystemTime::now()).expect("ca");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let anthropic_url = match leg {
        Leg::Anthropic => upstream_url,
        Leg::Lane => {
            let idle = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
            let url = idle.url();
            std::mem::forget(idle);
            url
        }
    };
    let lanes: Vec<String> = match leg {
        Leg::Anthropic => Vec::new(),
        Leg::Lane => vec!["zai".to_string()],
    };
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic_url.parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        mcp: None,
        dashboard_hosts: Arc::new(Vec::new),
    };
    let router = match roots {
        Some(roots) => Router::with_roots(
            config,
            &lanes,
            Tuning::default(),
            Arc::new(move || Ok(roots.clone())),
        ),
        None => Router::new(config, &lanes),
    };
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        let _ = serve(listener, handler, ServerLimits::default(), rx).await;
    });
    Rig {
        rows,
        router,
        port,
        ca_der: ca.cert_der().to_vec(),
        _stop: stop,
        _home: home,
    }
}

impl Rig {
    fn in_flight(&self) -> usize {
        self.router.live().copy(0, &[]).in_flight.len()
    }

    fn rows(&self) -> Vec<huddle_history::Row> {
        self.rows.rows.lock().unwrap().clone()
    }

    /// Polls until `done` holds, up to `limit`.
    async fn until(&self, limit: Duration, what: &str, done: impl Fn(&Rig) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < limit, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Expects exactly one 499 row for `leg`, and no second one a moment later.
    async fn expect_one_499(&self, leg: Leg) {
        self.until(LEAVE_LIMIT, "a history row", |r| !r.rows().is_empty())
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let rows = self.rows();
        assert_eq!(rows.len(), 1, "one history row");
        assert_eq!(rows[0].status, 499);
        assert_eq!(rows[0].lane, leg.lane());
    }
}

fn message(leg: Leg, size: usize) -> Vec<u8> {
    let mut body = format!(
        r#"{{"model":"{}","stream":true,"messages":[],"pad":""#,
        leg.model()
    )
    .into_bytes();
    body.resize(size.saturating_sub(2), b'a');
    body.extend_from_slice(b"\"}");
    body
}

/// Sends a small plain-HTTP model request to the router.
async fn start_request(port: u16, leg: Leg) -> TcpStream {
    timeout(PATIENCE, send_request(port, leg))
        .await
        .expect("the request is sent within 10 s")
}

async fn send_request(port: u16, leg: Leg) -> TcpStream {
    let body = message(leg, 120);
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("head");
    stream.write_all(&body).await.expect("body");
    stream
}

async fn on_thread<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(job).await.expect("join")
}

/// Reads from `client` until `needle` has arrived.
async fn read_until(client: &mut TcpStream, needle: &str) -> Vec<u8> {
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    while !String::from_utf8_lossy(&got).contains(needle) {
        let count = timeout(PATIENCE, client.read(&mut chunk))
            .await
            .expect("the client reads in time")
            .expect("read");
        assert!(count > 0, "the answer ended before {needle:?}");
        got.extend_from_slice(&chunk[..count]);
    }
    got
}

/// Runs one case: the client sends, the upstream holds the request, the client leaves; within
/// `LEAVE_LIMIT` the in-flight row is gone, the upstream saw the close and one 499 row exists.
async fn case(leg: Leg, mode: Mode, read_first_chunk: bool) {
    let up = upstream(mode);
    let r = rig(up.url.clone(), leg, None).await;
    let mut client = start_request(r.port, leg).await;
    let Upstream {
        accepted, closed, ..
    } = up;
    on_thread(move || accepted.recv_timeout(PATIENCE))
        .await
        .expect("the upstream got the request within 10 s");
    if read_first_chunk {
        read_until(&mut client, "data: hi").await;
    }
    r.until(PATIENCE, "one request in flight", |r| r.in_flight() == 1)
        .await;
    drop(client);
    r.until(LEAVE_LIMIT, "no request in flight", |r| r.in_flight() == 0)
        .await;
    on_thread(move || closed.recv_timeout(LEAVE_LIMIT))
        .await
        .expect("the upstream saw the connection close within 1 s");
    r.expect_one_499(leg).await;
}

#[tokio::test]
async fn x136_a_client_gone_before_the_head_frees_the_anthropic_request() {
    case(Leg::Anthropic, Mode::SilentAfterRequest, false).await;
}

#[tokio::test]
async fn x136_a_client_gone_before_the_head_frees_the_lane_request() {
    case(Leg::Lane, Mode::SilentAfterRequest, false).await;
}

#[tokio::test]
async fn x136_a_client_gone_mid_stream_frees_the_anthropic_request() {
    case(Leg::Anthropic, Mode::HeadAndChunkThenSilence, true).await;
}

#[tokio::test]
async fn x136_a_client_gone_mid_stream_frees_the_lane_request() {
    case(Leg::Lane, Mode::HeadAndChunkThenSilence, true).await;
}

/// A decrypted tunnel to the router, trusting the router's CA.
async fn tunnel(rig: &Rig) -> tokio_rustls::client::TlsStream<TcpStream> {
    timeout(PATIENCE, open_tunnel(rig))
        .await
        .expect("the tunnel opens within 10 s")
}

async fn open_tunnel(rig: &Rig) -> tokio_rustls::client::TlsStream<TcpStream> {
    let target = format!("{ROUTER_HOST}:443");
    let mut tcp = TcpStream::connect(("127.0.0.1", rig.port))
        .await
        .expect("connect");
    tcp.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .expect("connect head");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        tcp.read_exact(&mut byte).await.expect("tunnel head");
        head.push(byte[0]);
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(rig.ca_der.clone()))
        .expect("root");
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = ServerName::try_from(ROUTER_HOST.to_string()).expect("name");
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .expect("handshake")
}

/// A client that leaves in the middle of a streamed upload frees the request: the router relays
/// the body as it arrives, so the upstream holds a half-sent request when the client goes.
async fn upload_case(leg: Leg) {
    let up = upstream(Mode::ReadUntilClose);
    let r = rig(up.url.clone(), leg, None).await;
    let body = message(leg, 600 * 1024);
    let mut tls = tunnel(&r).await;
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    timeout(PATIENCE, async {
        tls.write_all(head.as_bytes()).await.expect("head");
        tls.write_all(&body[..body.len() / 2]).await.expect("half");
        tls.flush().await.expect("flush");
    })
    .await
    .expect("the upload starts within 10 s");
    let Upstream {
        accepted, closed, ..
    } = up;
    on_thread(move || accepted.recv_timeout(PATIENCE))
        .await
        .expect("the upstream got the request head within 10 s");
    r.until(PATIENCE, "one request in flight", |r| r.in_flight() == 1)
        .await;
    drop(tls);
    r.until(LEAVE_LIMIT, "no request in flight", |r| r.in_flight() == 0)
        .await;
    on_thread(move || closed.recv_timeout(LEAVE_LIMIT))
        .await
        .expect("the upstream saw the connection end within 1 s");
    r.expect_one_499(leg).await;
}

#[tokio::test]
async fn x136_a_client_gone_during_an_upload_frees_the_anthropic_request() {
    upload_case(Leg::Anthropic).await;
}

#[tokio::test]
async fn x136_a_client_gone_during_an_upload_frees_the_lane_request() {
    upload_case(Leg::Lane).await;
}

/// The event `Step::SseChunkThenSilence` sends.
const FIRST_EVENT: &str = "data: hi";

#[tokio::test]
async fn x136_a_client_gone_mid_stream_frees_the_h2_request() {
    let fake = FakeUpstream::start_tls_h2(|_, number| {
        if number == 1 {
            Step::sse_chunk_then_silence()
        } else {
            Step::answer(200, "ok")
        }
    })
    .await;
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(fake.ca_der()))
        .expect("root");
    let r = rig(fake.url(), Leg::Anthropic, Some(roots)).await;
    let mut client = start_request(r.port, Leg::Anthropic).await;
    read_until(&mut client, FIRST_EVENT).await;
    r.until(PATIENCE, "one request in flight", |r| r.in_flight() == 1)
        .await;
    drop(client);
    r.until(LEAVE_LIMIT, "no request in flight", |r| r.in_flight() == 0)
        .await;
    let start = Instant::now();
    while !fake.requests().first().is_some_and(|one| one.aborted) {
        assert!(
            start.elapsed() < LEAVE_LIMIT,
            "the upstream saw no stream reset within 1 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    r.expect_one_499(Leg::Anthropic).await;
    assert_eq!(fake.requests().len(), 1, "a dropped request is not retried");

    // The connection stays usable for the next request.
    let mut next = start_request(r.port, Leg::Anthropic).await;
    let mut answer = Vec::new();
    timeout(PATIENCE, next.read_to_end(&mut answer))
        .await
        .expect("the next answer in time")
        .expect("read");
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert_eq!(fake.negotiated(), vec!["h2".to_string()]);
    assert_eq!(fake.connections(), 1, "the reset left the connection up");
}

#[tokio::test]
async fn x136_a_slow_client_is_not_cut() {
    const EVENTS: usize = 200;
    const EVENT_BYTES: usize = 32 * 1024;
    let fake = FakeUpstream::start(|_, _| {
        let events = (0..EVENTS)
            .map(|i| {
                let mut event = format!("data: {i:04} ");
                event.push_str(&"x".repeat(EVENT_BYTES - event.len() - 2));
                event.push_str("\n\n");
                event
            })
            .collect();
        Step::sse(events, Duration::ZERO)
    })
    .await;
    let r = rig(fake.url(), Leg::Anthropic, None).await;
    let mut client = start_request(r.port, Leg::Anthropic).await;
    // The client reads the head and stops: more than the channel and the sockets hold backs up
    // the pump.
    read_until(&mut client, "data: 0000").await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(r.in_flight(), 1, "the request is still alive");
    let mut rest = Vec::new();
    timeout(PATIENCE, client.read_to_end(&mut rest))
        .await
        .expect("the rest arrives in time")
        .expect("read");
    let text = String::from_utf8_lossy(&rest);
    assert_eq!(
        text.matches("data: ").count(),
        EVENTS - 1,
        "every event after the first arrives"
    );
    assert!(text.contains("data: 0199 "), "the last event arrives");
    assert!(text.ends_with("0\r\n\r\n"), "the answer ends cleanly");
    r.until(PATIENCE, "a history row", |r| !r.rows().is_empty())
        .await;
    let rows = r.rows();
    assert_eq!(rows.len(), 1, "one history row");
    assert_eq!(rows[0].status, 200);
    assert!(
        fake.requests().iter().all(|one| !one.aborted),
        "the upstream answer was not cut"
    );
}

/// A peer that connects and sends nothing must not keep the raw upstream's thread: the thread
/// ends within 5 s and drops its channels without sending `closed`.
#[tokio::test]
async fn x152_a_silent_peer_ends_the_raw_upstream_in_5_s() {
    let up = upstream(Mode::SilentAfterRequest);
    let Upstream { url, closed, .. } = up;
    let port: u16 = url
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .expect("the url ends with the port");
    let _peer = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    // The wait outlasts the upstream's own 5 s deadline, so its end is observable.
    let ended =
        on_thread(move || closed.recv_timeout(READ_DEADLINE + Duration::from_secs(2))).await;
    assert_eq!(
        ended,
        Err(mpsc::RecvTimeoutError::Disconnected),
        "the raw upstream ends within 5 s, without a close"
    );
}
