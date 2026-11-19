//! X103: with capture on, every request body byte reaches the capture sink once, as the client
//! sent it, under a per-request and a global byte budget; with capture off nothing is sent. The
//! tap never delays, changes or fails a request.

use huddle_config::{env::Env, paths::Paths};
use huddle_history::{StoredPart, StoredText, TextStore};
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
use huddle_router::{
    capture::{CaptureMsg, CaptureSink, PER_REQUEST_BYTES, TOTAL_BYTES, budget::Budget},
    dispatch::{Router, RouterConfig},
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::temp_home::TempHome;
use hyper::Uri;
use hyper::body::Bytes;
use rustls::pki_types::{CertificateDer, ServerName};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};
use tokio_rustls::TlsConnector;

const STEP: Duration = Duration::from_secs(10);
const MIB: usize = 1024 * 1024;
const FRAME: usize = 16 * 1024;

/// Collects every message; `release` hands the budget back the way a recorder does.
struct Collect {
    budget: Budget,
    msgs: Mutex<Vec<CaptureMsg>>,
    calls: AtomicUsize,
}

impl Collect {
    fn new(limit: u64) -> Arc<Collect> {
        Arc::new(Collect {
            budget: Budget::new(limit),
            msgs: Mutex::default(),
            calls: AtomicUsize::new(0),
        })
    }

    fn bytes_of(&self, capture: u64) -> Vec<u8> {
        let mut out = Vec::new();
        for msg in self.msgs.lock().unwrap().iter() {
            if let CaptureMsg::Request { capture: c, data } = msg
                && *c == capture
            {
                out.extend_from_slice(data);
            }
        }
        out
    }

    fn captures(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .msgs
            .lock()
            .unwrap()
            .iter()
            .map(|msg| match msg {
                CaptureMsg::Request { capture, .. }
                | CaptureMsg::Answer { capture, .. }
                | CaptureMsg::End { capture, .. }
                | CaptureMsg::Dropped { capture } => *capture,
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn dropped(&self) -> Vec<u64> {
        self.msgs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|msg| match msg {
                CaptureMsg::Dropped { capture } => Some(*capture),
                _ => None,
            })
            .collect()
    }
}

impl CaptureSink for Collect {
    fn budget(&self) -> &Budget {
        &self.budget
    }

    fn send(&self, msg: CaptureMsg) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.msgs.lock().unwrap().push(msg);
    }
}

/// A sink the way the recorder's is: a bounded queue, `try_send`, a consumer that is slow. A
/// message that does not fit is dropped and its bytes go back to the budget.
struct Slow {
    budget: Budget,
    tx: SyncSender<CaptureMsg>,
    calls: AtomicUsize,
}

impl CaptureSink for Slow {
    fn budget(&self) -> &Budget {
        &self.budget
    }

    fn send(&self, msg: CaptureMsg) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Err(err) = self.tx.try_send(msg) {
            let (std::sync::mpsc::TrySendError::Full(CaptureMsg::Request { data, .. })
            | std::sync::mpsc::TrySendError::Disconnected(CaptureMsg::Request { data, .. })) = err
            else {
                return;
            };
            self.budget.release(data.len() as u64);
        }
    }
}

/// A loopback upstream: reads each request's body to its announced length, then answers 200 on
/// the same socket. With `reset_second`, the second request on connection 1 is read for 1000
/// body bytes and the socket is dropped, so the router replays it on a new connection.
struct Upstream {
    url: String,
    /// (connection, announced length, whole body arrived) per request.
    seen: Arc<Mutex<Vec<(usize, usize, bool)>>>,
}

async fn upstream(reset_second: bool) -> Upstream {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let seen: Arc<Mutex<Vec<(usize, usize, bool)>>> = Arc::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut conn = 0;
        while let Ok((stream, _)) = listener.accept().await {
            conn += 1;
            tokio::spawn(serve_upstream(stream, conn, reset_second, Arc::clone(&log)));
        }
    });
    Upstream { url, seen }
}

async fn serve_upstream(
    mut stream: TcpStream,
    conn: usize,
    reset_second: bool,
    seen: Arc<Mutex<Vec<(usize, usize, bool)>>>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut requests = 0;
    loop {
        let end = loop {
            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            let mut chunk = [0u8; 16 * 1024];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(count) => buf.extend_from_slice(&chunk[..count]),
            }
        };
        requests += 1;
        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let reset = reset_second && conn == 1 && requests == 2;
        let want = if reset { 1000.min(length) } else { length };
        let mut have = buf.len() - end;
        while have < want {
            let mut chunk = [0u8; 64 * 1024];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(count) => have += count,
            }
        }
        seen.lock().unwrap().push((conn, length, have >= length));
        if reset {
            return;
        }
        buf.clear();
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
        if stream.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

struct Rig {
    router: Arc<Router>,
    port: u16,
    ca_der: Vec<u8>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(capture: bool, sink: Option<Arc<dyn CaptureSink>>, anthropic: &Upstream) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let ca = load_or_create(&paths.ca_dir, SystemTime::now()).expect("ca");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic.url.parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: None,
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &[],
    );
    router.capture_flag().store(capture, Ordering::Relaxed);
    router.set_capture_boot(1);
    if let Some(sink) = sink {
        router.set_capture_sink(sink);
    }
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        router,
        port,
        ca_der: ca.cert_der().to_vec(),
        _stop: stop,
        _home: home,
    }
}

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

/// A model request body of `len` bytes: valid JSON naming a Claude model, padded with a pattern
/// that depends on the offset so a lost, doubled or reordered byte changes it.
fn body_of(len: usize) -> Vec<u8> {
    let head = br#"{"model":"claude-haiku-5-5","messages":[],"pad":""#;
    let tail = b"\"}";
    let mut body = head.to_vec();
    let mut at = 0u32;
    while body.len() < len - tail.len() {
        body.push(b'a' + (at.wrapping_mul(31).wrapping_add(at >> 5) % 26) as u8);
        at += 1;
    }
    body.extend_from_slice(tail);
    body
}

enum Framing {
    Announced,
    Chunked,
}

/// Sends one model request through a decrypted tunnel, the body in `FRAME`-sized writes. Returns
/// the status line.
async fn send(rig: &Rig, body: &[u8], framing: Framing) -> String {
    tokio::time::timeout(STEP, async {
        let mut tcp = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let target = format!("{ROUTER_HOST}:443");
        tcp.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .expect("write");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tcp.read_exact(&mut byte).await.expect("read head");
            head.push(byte[0]);
        }
        let name = ServerName::try_from(ROUTER_HOST.to_string()).expect("name");
        let mut tls = tls_client(&rig.ca_der)
            .connect(name, tcp)
            .await
            .expect("handshake");
        let framing_line = match framing {
            Framing::Announced => format!("Content-Length: {}", body.len()),
            Framing::Chunked => "Transfer-Encoding: chunked".to_string(),
        };
        let request = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\n{framing_line}\r\n\r\n"
        );
        tls.write_all(request.as_bytes()).await.expect("write");
        for piece in body.chunks(FRAME) {
            match framing {
                Framing::Announced => tls.write_all(piece).await.expect("write"),
                Framing::Chunked => {
                    tls.write_all(format!("{:x}\r\n", piece.len()).as_bytes())
                        .await
                        .expect("write");
                    tls.write_all(piece).await.expect("write");
                    tls.write_all(b"\r\n").await.expect("write");
                }
            }
        }
        if matches!(framing, Framing::Chunked) {
            tls.write_all(b"0\r\n\r\n").await.expect("write");
        }
        // rustls keeps the last record in its buffer until the stream is flushed.
        tls.flush().await.expect("flush");
        let out = read_response(&mut tls).await;
        String::from_utf8_lossy(&out)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string()
    })
    .await
    .expect("the request finished in time")
}

/// Waits until the sink has had no message for 300 ms. The upstream can answer before the router
/// has tapped the last frame of the body it pushed, so the sink is read once it is quiet.
async fn settle(sink: &Collect) {
    let mut seen = usize::MAX;
    for _ in 0..33 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let now = sink.calls.load(Ordering::SeqCst);
        if now == seen {
            return;
        }
        seen = now;
    }
}

/// Reads one answer: to the end of its body when it has a length or is chunked, else to EOF. The
/// router may keep the socket open after the answer, so waiting for EOF would stall the test.
async fn read_response<S: AsyncReadExt + Unpin>(stream: &mut S) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let Ok(count) = stream.read(&mut chunk).await else {
            return out;
        };
        if count == 0 {
            return out;
        }
        out.extend_from_slice(&chunk[..count]);
        let Some(end) = out.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&out[..end]).to_ascii_lowercase();
        let body = out.len() - (end + 4);
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok());
        let done = match length {
            Some(length) => body >= length,
            None => out.ends_with(b"0\r\n\r\n"),
        };
        if done {
            return out;
        }
    }
}

#[tokio::test]
async fn x103_a_streamed_body_arrives_at_the_sink_whole_and_once() {
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let body = body_of(3 * MIB);
    let status = send(&rig, &body, Framing::Announced).await;
    assert!(status.contains("200"), "{status}");
    settle(&sink).await;
    let ids = sink.captures();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(sink.dropped().is_empty());
    assert!(sink.bytes_of(ids[0]) == body, "the sink's bytes differ");
}

#[tokio::test]
async fn x103_a_retry_does_not_send_the_body_again() {
    // Connection 1 answers a warm-up and stays pooled; the next request on it is reset before
    // its body is whole, so the router replays it on connection 2. Whether the router retries is
    // its own call (a reset it reads as a plain failure is a 502), so a fresh rig tries again
    // until a replay happens, and every try must have sent the body once, never twice. The retry
    // rule itself is `never_send_twice`'s; this test only proves the tap sees the body once.
    let body = body_of(6 * MIB);
    let mut replayed = false;
    for _ in 0..5 {
        let upstream = upstream(true).await;
        let sink = Collect::new(TOTAL_BYTES);
        let rig = rig(true, Some(sink.clone()), &upstream).await;
        send(&rig, &body_of(1000), Framing::Announced).await;
        // The warm-up's socket goes back to the pool once its answer has been read.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let status = send(&rig, &body, Framing::Announced).await;
        let seen = upstream.seen.lock().unwrap().clone();
        settle(&sink).await;
        let ids = sink.captures();
        assert_eq!(ids.len(), 2, "{ids:?}");
        let got = sink.bytes_of(ids[1]);
        assert!(
            got.len() <= body.len(),
            "the body was sent twice: {}",
            got.len()
        );
        if status.contains("200") && seen.iter().any(|&(conn, _, whole)| conn > 1 && whole) {
            assert!(got == body, "the replayed body reached the sink whole");
            replayed = true;
            break;
        }
    }
    assert!(replayed, "the router never replayed the request in 5 tries");
}

#[tokio::test]
async fn x103_an_unannounced_body_is_sent_once() {
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let body = body_of(MIB);
    let status = send(&rig, &body, Framing::Chunked).await;
    assert!(status.contains("200"), "{status}");
    settle(&sink).await;
    let ids = sink.captures();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(sink.bytes_of(ids[0]) == body);
    let whole_messages = sink
        .msgs
        .lock()
        .unwrap()
        .iter()
        .filter(|msg| matches!(msg, CaptureMsg::Request { .. }))
        .count();
    assert_eq!(whole_messages, 1, "a whole body is one message");
}

#[tokio::test]
async fn x103_a_body_over_8_mib_is_marked_dropped_and_the_request_still_succeeds() {
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let status = send(&rig, &body_of(9 * MIB), Framing::Announced).await;
    assert!(status.contains("200"), "{status}");
    settle(&sink).await;
    let ids = sink.captures();
    assert_eq!(ids.len(), 1);
    assert_eq!(sink.dropped(), ids, "one Dropped, once");
    assert!(sink.bytes_of(ids[0]).len() as u64 <= PER_REQUEST_BYTES);
}

#[tokio::test]
async fn x103_two_requests_over_64_mib_in_total_drop_the_second() {
    // The sink never releases, so what the first requests took stays taken.
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let body = body_of(7 * MIB);
    for _ in 0..10 {
        let status = send(&rig, &body, Framing::Announced).await;
        assert!(status.contains("200"), "{status}");
    }
    settle(&sink).await;
    let ids = sink.captures();
    assert_eq!(ids.len(), 10);
    assert_eq!(sink.dropped(), vec![ids[9]], "only the tenth passes 64 MiB");
    for id in &ids[..9] {
        let got = sink.bytes_of(*id);
        let first_diff = got.iter().zip(body.iter()).position(|(a, b)| a != b);
        assert!(
            got == body,
            "id {id}: got {} want {} first diff {first_diff:?}",
            got.len(),
            body.len()
        );
    }
}

#[tokio::test]
async fn x103_off_means_no_sink_call_and_no_clone() {
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(false, Some(sink.clone()), &upstream).await;
    send(&rig, &body_of(MIB), Framing::Announced).await;
    send(&rig, &body_of(MIB), Framing::Chunked).await;
    assert_eq!(sink.calls.load(Ordering::SeqCst), 0);
    assert_eq!(sink.budget.used(), 0, "nothing was reserved");
    drop(rig.router);
}

#[tokio::test]
async fn x103_a_slow_sink_never_slows_the_request() {
    let (tx, rx) = sync_channel::<CaptureMsg>(2);
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let sink = Arc::new(Slow {
        budget: Budget::new(TOTAL_BYTES),
        tx,
        calls: AtomicUsize::new(0),
    });
    let upstream = upstream(false).await;
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let started = Instant::now();
    let status = send(&rig, &body_of(3 * MIB), Framing::Announced).await;
    assert!(status.contains("200"), "{status}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
    assert!(sink.calls.load(Ordering::SeqCst) > 10);
}

#[test]
fn x103_the_message_type_has_no_header_field() {
    // Matching every variant with its fields spelled out fails to compile when a variant gains
    // a field, so a header map cannot be added without changing this test.
    let msgs = [
        CaptureMsg::Request {
            capture: 1,
            data: Bytes::new(),
        },
        CaptureMsg::Answer {
            capture: 1,
            data: Bytes::new(),
            encoded: false,
        },
        CaptureMsg::End {
            capture: 1,
            bytes: 0,
            sse: false,
            status: 200,
        },
        CaptureMsg::Dropped { capture: 1 },
    ];
    for msg in msgs {
        match msg {
            CaptureMsg::Request { capture, data } => {
                let _: (u64, Bytes) = (capture, data);
            }
            CaptureMsg::Answer {
                capture,
                data,
                encoded,
            } => {
                let _: (u64, Bytes, bool) = (capture, data, encoded);
            }
            CaptureMsg::End {
                capture,
                bytes,
                sse,
                status,
            } => {
                let _: (u64, u64, bool, u16) = (capture, bytes, sse, status);
            }
            CaptureMsg::Dropped { capture } => {
                let _: u64 = capture;
            }
        }
    }
}

#[test]
fn x103_a_repeated_capture_id_never_joins_two_requests() {
    let home = TempHome::new();
    let mut store = TextStore::open(&home.root().join("text.db")).expect("open");
    let hash = [7u8; 32];
    let first = StoredText {
        capture: 5,
        at_ms: 1,
        messages: vec![hash],
        parts: vec![(hash, StoredPart::plain(b"first".to_vec()))],
        ..StoredText::default()
    };
    store.put(&first).expect("first write");
    let other = [8u8; 32];
    let second = StoredText {
        capture: 5,
        at_ms: 2,
        messages: vec![other],
        parts: vec![(other, StoredPart::plain(b"second".to_vec()))],
        ..StoredText::default()
    };
    assert!(store.put(&second).is_err(), "the second write is refused");
    let kept = store.get(5).expect("get").expect("stored");
    assert_eq!(kept.messages, vec![StoredPart::plain(b"first".to_vec())]);
}

#[tokio::test]
async fn x103_a_plain_http_body_is_sent_once() {
    let upstream = upstream(false).await;
    let sink = Collect::new(TOTAL_BYTES);
    let rig = rig(true, Some(sink.clone()), &upstream).await;
    let body = body_of(MIB);
    let out = tokio::time::timeout(STEP, async {
        let mut stream = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            rig.port,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        stream.write_all(&body).await.expect("write");
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.expect("read");
        out
    })
    .await
    .expect("the router answered in time");
    assert!(
        out.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&out[..40])
    );
    settle(&sink).await;
    let ids = sink.captures();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(sink.bytes_of(ids[0]) == body);
    let messages = sink
        .msgs
        .lock()
        .unwrap()
        .iter()
        .filter(|msg| matches!(msg, CaptureMsg::Request { .. }))
        .count();
    assert_eq!(messages, 1, "one pass over the whole body");
}
