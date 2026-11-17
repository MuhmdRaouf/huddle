//! L77: a request body that stops moving for the idle limit ends the request, in either
//! direction: the client stops sending to the router, or the upstream stops accepting. The
//! client gets a 504 and the router log names the upload phase and the side that stalled. An
//! upload that keeps moving, however slowly, is never cut.

use huddle_config::{env::Env, paths::Paths};
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
use huddle_router::dispatch::{Router, RouterConfig, Tuning};
use huddle_router::server::{ServerLimits, bind, serve};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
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
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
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
        },
        &[],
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
    let mut start = br#"{"model":"claude-opus-5-5","messages":[],"pad":""#.to_vec();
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
