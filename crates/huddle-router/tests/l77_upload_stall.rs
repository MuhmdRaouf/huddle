//! A request body that stops moving for the idle limit ends the request, in either
//! direction: the client stops sending to the router, or the upstream stops accepting. The
//! client gets a 504 and the router log names the upload phase and the side that stalled. An
//! upload that keeps moving, however slowly, is never cut. A stall, or a client that leaves
//! mid-upload, leaves no upstream connection open, and every path that meets a stall logs it: an
//! Anthropic request, a provider lane and the plain forward handler.

use huddle_config::{env::Env, paths::Paths};
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
use huddle_router::dispatch::{Router, RouterConfig, Tuning};
use huddle_router::server::{ServerLimits, bind, serve};
use huddle_router::upstream::{
    FailureCode, RequestBody, UpstreamClient, UpstreamConfig, UpstreamRequest, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use hyper::body::Bytes;
use hyper::{Method, Uri};
use rustls::pki_types::{CertificateDer, ServerName};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio_rustls::TlsConnector;

/// The router's silence limit in these tests.
const LIMIT: Duration = Duration::from_millis(600);
/// How long a test waits for something the router must do on its own.
const PATIENCE: Duration = Duration::from_secs(10);
/// The head the router reads before it relays.
const HEAD: usize = 64 * 1024;

fn tls_client(ca_der: &[u8]) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca_der.to_vec()))
        .expect("root");
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsConnector::from(Arc::new(config))
}

async fn connect_tunnel(port: u16, target: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut byte).await.expect("read head");
        head.push(byte[0]);
    }
    s
}

type Lines = Arc<Mutex<Vec<String>>>;

struct Rig {
    port: u16,
    ca_der: Vec<u8>,
    lines: Lines,
    _home: TempHome,
    _stop: watch::Sender<bool>,
}

/// A router whose Anthropic origin is `anthropic_url`, its silence limit `LIMIT`.
async fn rig(anthropic_url: &str) -> Rig {
    rig_with(anthropic_url, &[], &[]).await
}

/// `rig` with more environment and the providers whose lanes are on.
async fn rig_with(anthropic_url: &str, extra_env: &[(&str, &str)], enabled: &[String]) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let mut vars = vec![("HOME", root.as_str())];
    vars.extend_from_slice(extra_env);
    let env = Env::with(&vars);
    let paths = Paths::from_env(&env).expect("paths");
    let ca = load_or_create(&paths.ca_dir, SystemTime::now()).expect("ca");
    let mut bound = None;
    for _ in 0..10 {
        let port = free_port();
        match bind(port).await {
            Ok(listener) => {
                bound = Some((port, listener));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(err) => panic!("bind 127.0.0.1:{port}: {err}"),
        }
    }
    let (port, listener) = bound.expect("a free port in 10 tries");
    let lines: Lines = Arc::default();
    let sink = lines.clone();
    let router = Router::with_tuning(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic_url.parse().expect("uri"),
            log: Arc::new(move |l| sink.lock().unwrap().push(l)),
            history: None,
            dashboard: huddle_router::dashboard::DashboardInputs::default(),
            mcp: None,
        },
        enabled,
        Tuning {
            idle: LIMIT,
            ..Tuning::default()
        },
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler();
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        port,
        ca_der: ca.cert_der().to_vec(),
        lines,
        _home: home,
        _stop: stop,
    }
}

/// The request head and the first `HEAD` bytes of a body of `len` bytes: the model name sits in
/// the first bytes, so the router relays the rest as it arrives.
fn request_head(len: usize) -> Vec<u8> {
    format!(
        "POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n"
    )
    .into_bytes()
}

fn body_start() -> Vec<u8> {
    body_start_for("claude-opus-5-5")
}

fn body_start_for(model: &str) -> Vec<u8> {
    let mut start = format!(r#"{{"model":"{model}","messages":[],"pad":""#).into_bytes();
    start.resize(HEAD + 1024, b'x');
    start
}

async fn tunnel(rig: &Rig) -> tokio_rustls::client::TlsStream<TcpStream> {
    let tcp = connect_tunnel(rig.port, &format!("{ROUTER_HOST}:443")).await;
    let name = ServerName::try_from(ROUTER_HOST.to_string()).expect("name");
    tls_client(&rig.ca_der)
        .connect(name, tcp)
        .await
        .expect("handshake")
}

/// What the fake upstream saw of one request.
#[derive(Debug)]
struct Seen {
    bytes: usize,
    ended_at: std::time::Instant,
}

/// Accepts one connection and reads until the request ends (EOF or a reset) or, when
/// `answer_when_whole` is set, until the announced body is in, then answers 200.
async fn upstream_reading(answer_when_whole: bool) -> (String, oneshot::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut seen = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        let mut need: Option<usize> = None;
        loop {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
            if need.is_none()
                && let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                need = Some(end + 4 + len);
            }
            if answer_when_whole && need.is_some_and(|need| seen.len() >= need) {
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
                break;
            }
        }
        let _ = tx.send(Seen {
            bytes: seen.len(),
            ended_at: std::time::Instant::now(),
        });
    });
    (url, rx)
}

/// Accepts connections and never reads a byte.
async fn upstream_never_reading() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let held = tokio::spawn(async move {
        let mut socks = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            socks.push(sock);
        }
    });
    (url, held)
}

async fn read_answer(tls: &mut tokio_rustls::client::TlsStream<TcpStream>) -> String {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(PATIENCE, tls.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

async fn line_with(rig: &Rig, needle: &str) -> String {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let found = rig
            .lines
            .lock()
            .unwrap()
            .iter()
            .find(|l| l.contains(needle))
            .cloned();
        if let Some(line) = found {
            return line;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no log line holds {needle:?}: {:?}",
            rig.lines.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn l77_a_client_that_stops_sending_gets_a_504_after_the_idle_limit() {
    let (url, ended) = upstream_reading(false).await;
    let rig = rig(&url).await;
    let mut tls = tunnel(&rig).await;
    let total = 3 * HEAD;
    let started = std::time::Instant::now();
    tls.write_all(&request_head(total)).await.expect("head");
    tls.write_all(&body_start()).await.expect("half a body");
    let answer = read_answer(&mut tls).await;
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    assert!(started.elapsed() >= LIMIT, "cut before the limit");
    let seen = tokio::time::timeout(PATIENCE, ended)
        .await
        .expect("the upstream saw the request end")
        .expect("seen");
    assert!(seen.bytes > 0, "{seen:?}");
    assert!(seen.ended_at.duration_since(started) < PATIENCE);
    let line = line_with(&rig, "-> anthropic 504").await;
    assert!(line.contains("ETIMEDOUT"), "{line}");
    assert!(line.contains("phase=upload"), "{line}");
    assert!(line.contains("stalled=client"), "{line}");
}

#[tokio::test]
async fn l77_an_upstream_that_stops_reading_ends_the_request_after_the_idle_limit() {
    let (url, _held) = upstream_never_reading().await;
    let rig = rig(&url).await;
    let tls = tunnel(&rig).await;
    let total = 24 * 1024 * 1024;
    let (mut read, mut write) = tokio::io::split(tls);
    let started = std::time::Instant::now();
    let sender = tokio::spawn(async move {
        let _ = write.write_all(&request_head(total)).await;
        let mut sent = 0;
        let start = body_start();
        let _ = write.write_all(&start).await;
        sent += start.len();
        let block = vec![b'x'; 64 * 1024];
        while sent < total {
            let n = block.len().min(total - sent);
            if write.write_all(&block[..n]).await.is_err() {
                break;
            }
            sent += n;
        }
    });
    let mut out = Vec::new();
    let _ = tokio::time::timeout(PATIENCE, async {
        let mut buf = [0u8; 4096];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if out.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
    })
    .await;
    sender.abort();
    let answer = String::from_utf8_lossy(&out).into_owned();
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    assert!(started.elapsed() >= LIMIT, "cut before the limit");
    let line = line_with(&rig, "-> anthropic 504").await;
    assert!(line.contains("phase=upload"), "{line}");
    assert!(line.contains("stalled=upstream"), "{line}");
}

#[tokio::test]
async fn l77_a_slow_upload_that_keeps_moving_is_not_cut() {
    let (url, ended) = upstream_reading(true).await;
    let rig = rig(&url).await;
    let mut tls = tunnel(&rig).await;
    let chunk = vec![b'x'; 16 * 1024];
    let pieces = 9;
    let total = body_start().len() + pieces * chunk.len();
    tls.write_all(&request_head(total)).await.expect("head");
    tls.write_all(&body_start()).await.expect("start");
    let started = std::time::Instant::now();
    for _ in 0..pieces {
        tokio::time::sleep(LIMIT / 3).await;
        tls.write_all(&chunk).await.expect("a piece");
    }
    assert!(
        started.elapsed() >= LIMIT * 3 - LIMIT / 3,
        "not slow enough"
    );
    let answer = read_answer(&mut tls).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let seen = tokio::time::timeout(PATIENCE, ended)
        .await
        .expect("end")
        .expect("seen");
    assert!(seen.bytes >= total, "{seen:?}");
}

/// The caller's side of an upload that the upstream never reads: a head and `body_start_for`,
/// then blocks of `x` until the router answers or cuts, returning the answer's first line.
async fn upload_until_answered(
    tls: tokio_rustls::client::TlsStream<TcpStream>,
    model: &str,
) -> String {
    let total = 24 * 1024 * 1024;
    let start = body_start_for(model);
    let (mut read, mut write) = tokio::io::split(tls);
    let sender = tokio::spawn(async move {
        let _ = write.write_all(&request_head(total)).await;
        let _ = write.write_all(&start).await;
        let mut sent = start.len();
        let block = vec![b'x'; 64 * 1024];
        while sent < total {
            let n = block.len().min(total - sent);
            if write.write_all(&block[..n]).await.is_err() {
                break;
            }
            sent += n;
        }
    });
    let mut out = Vec::new();
    let _ = tokio::time::timeout(PATIENCE, async {
        let mut buf = [0u8; 4096];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if out.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
    })
    .await;
    sender.abort();
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn l81_a_stalled_upstream_connection_is_closed() {
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    // The fake reads the head, then waits to be released before it reads a body byte.
    let upstream = FakeUpstream::start_tls(move |_, _| {
        let _ = hold.lock().unwrap().recv();
        Step::ReadAllThenHold
    })
    .await;
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(upstream.ca_der()))
        .expect("root");
    let client = UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots,
        idle: LIMIT,
    });
    let url = format!("{}/v1/messages", upstream.url());
    let uri: Uri = url.parse().expect("uri");
    let body = Bytes::from(vec![b'x'; 24 * 1024 * 1024]);
    let alive = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let before = alive();
    let request = UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&hyper::HeaderMap::new(), &uri, body.len() as u64),
        url: uri.clone(),
        body: RequestBody::Whole(body),
    };
    let failure = match client.send(request).await {
        Ok(_) => panic!("the upstream never read the body"),
        Err(failure) => failure,
    };
    assert_eq!(failure.code, FailureCode::ETimedOut);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while alive() > before && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let after = alive();
    drop(release);
    assert_eq!(
        after, before,
        "the stalled connection's task is still running"
    );
    assert_eq!(
        client.idle_sockets(&uri),
        0,
        "the stalled socket was pooled"
    );
}

#[tokio::test]
async fn l81_a_provider_lane_upload_stall_ends_after_the_idle_limit() {
    let (url, _held) = upstream_never_reading().await;
    let rig = rig_with(
        &url,
        &[
            ("ZAI_ROUTER_URL", url.as_str()),
            ("ZAI_API_KEY", "test-key-test-key"),
        ],
        &["zai".to_string()],
    )
    .await;
    let tls = tunnel(&rig).await;
    let started = std::time::Instant::now();
    let answer = upload_until_answered(tls, "glm-5.3").await;
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    assert!(started.elapsed() >= LIMIT, "cut before the limit");
    let line = line_with(&rig, "-> zai 504").await;
    assert!(line.contains("ETIMEDOUT"), "{line}");
    assert!(line.contains("phase=upload"), "{line}");
    assert!(line.contains("stalled=upstream"), "{line}");
}

#[tokio::test]
async fn l81_a_plain_forward_upload_stall_is_logged() {
    let (url, _held) = upstream_never_reading().await;
    let rig = rig(&url).await;
    let mut tcp = TcpStream::connect(("127.0.0.1", rig.port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n",
        rig.port
    );
    let started = std::time::Instant::now();
    tcp.write_all(head.as_bytes()).await.expect("head");
    tcp.write_all(&[b'x'; 100]).await.expect("part of a body");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(PATIENCE, tcp.read_to_end(&mut out)).await;
    let answer = String::from_utf8_lossy(&out).into_owned();
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    assert!(started.elapsed() >= LIMIT, "cut before the limit");
    let line = line_with(&rig, "504").await;
    assert!(
        line.starts_with("POST /v1/messages model=- -> - 504 error ETIMEDOUT"),
        "{line}"
    );
    assert!(line.contains("phase=upload"), "{line}");
    assert!(line.contains("stalled=client"), "{line}");
}

#[tokio::test]
async fn l84_a_cancelled_upload_closes_its_stalled_upstream() {
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    // The fake reads the head, then waits to be released before it reads a body byte.
    let (head_seen, head_rx) = oneshot::channel::<()>();
    let head_seen = Mutex::new(Some(head_seen));
    let upstream = FakeUpstream::start_tls(move |_, _| {
        if let Some(seen) = head_seen.lock().unwrap().take() {
            let _ = seen.send(());
        }
        let _ = hold.lock().unwrap().recv();
        Step::ReadAllThenHold
    })
    .await;
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(upstream.ca_der()))
        .expect("root");
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots,
        idle: LIMIT,
    }));
    let uri: Uri = format!("{}/v1/messages", upstream.url())
        .parse()
        .expect("uri");
    let body = Bytes::from(vec![b'x'; 24 * 1024 * 1024]);
    let alive = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let before = alive();
    let request = UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&hyper::HeaderMap::new(), &uri, body.len() as u64),
        url: uri.clone(),
        body: RequestBody::Whole(body),
    };
    let sending = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.send(request).await.map(|_| ()) })
    };
    // The client goes away mid-upload, once the upstream has the request head, well before the
    // idle limit ends the attempt.
    tokio::time::timeout(PATIENCE, head_rx)
        .await
        .expect("the upstream saw the request head")
        .expect("head signal");
    assert!(alive() >= before + 2, "the connection task had not started");
    sending.abort();
    let _ = sending.await;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while alive() > before && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let after = alive();
    drop(release);
    assert_eq!(
        after, before,
        "the cancelled upload's connection task is still running"
    );
    assert_eq!(
        client.idle_sockets(&uri),
        0,
        "the cancelled socket was pooled"
    );
}
