//! A scripted HTTP and TLS upstream that records what it receives.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;

/// What the fake does with one request, chosen by the plan closure.
#[derive(Clone, Debug)]
pub enum Step {
    Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        close: bool,
    },
    Sse {
        chunks: Vec<String>,
        gap: Duration,
        cut: bool,
    },
    SseHeadThenSilence,
    /// Writes an event-stream head and one event, then stays silent. On h2 a stream the peer
    /// resets marks its request `aborted`.
    SseChunkThenSilence,
    JsonThenCut {
        status: u16,
        partial: String,
        declared_len: usize,
    },
    UpgradeEcho,
    /// Reads the whole body, then holds the socket open without answering.
    ReadAllThenHold,
    /// Reads the whole body, then closes without writing a byte.
    ReadAllThenClose,
    /// Reads this many body bytes, then resets the connection (SO_LINGER 0).
    ReadThenReset(usize),
    /// Reads the whole body in 64 KiB reads and keeps none of it (the request records an empty
    /// body), then runs the inner step. Memory stays flat for a body with a `content-length`; a
    /// chunked body is kept.
    Drain(Box<Step>),
    /// Answers right after the request head, before any body byte is read, then keeps the
    /// socket open without ever reading it.
    AnswerThenIgnore {
        status: u16,
        body: Vec<u8>,
    },
    /// Writes part of a head (`HTTP/1.1 200 OK\r\ncontent-`) right after the request head,
    /// before any body byte is read, then ends its side of the socket and drops what the peer
    /// still sends until the peer closes.
    PartialHeadThenClose,
    /// HTTP/2 only: answers `200 ok`, then shuts the connection down gracefully with GOAWAY;
    /// streams already started finish, new ones are refused.
    GoAwayAfterAnswer,
    /// HTTP/2 only: sends a `200` event-stream head, then GOAWAY, and holds the body open until
    /// the client leaves: the connection stays up but takes no new stream.
    GoAwayDuringAnswer,
    /// HTTP/2 only: reads the whole body, then resets the stream with `REFUSED_STREAM`.
    RefuseStream,
    /// HTTP/2 only: reads the whole body, then resets the stream with `INTERNAL_ERROR`.
    ResetStream,
    /// HTTP/2 only: reads the whole body, sends GOAWAY whose last stream id covers this stream,
    /// then closes the connection before any answer head.
    GoAwayCoveringThenClose,
    /// HTTP/2 only: answers `200 ok`, then never reads the connection again, so pings go
    /// unanswered while the socket stays open.
    AnswerThenGoSilent,
}

impl Step {
    pub fn answer(status: u16, body: impl AsRef<[u8]>) -> Step {
        Step::Answer {
            status,
            headers: Vec::new(),
            body: body.as_ref().to_vec(),
            close: false,
        }
    }

    pub fn answer_with_headers(
        status: u16,
        headers: Vec<(String, String)>,
        body: impl AsRef<[u8]>,
    ) -> Step {
        Step::Answer {
            status,
            headers,
            body: body.as_ref().to_vec(),
            close: false,
        }
    }

    /// Answers with `connection: close` and closes the socket.
    pub fn answer_and_close(status: u16, body: impl AsRef<[u8]>) -> Step {
        Step::Answer {
            status,
            headers: vec![("connection".to_string(), "close".to_string())],
            body: body.as_ref().to_vec(),
            close: true,
        }
    }

    pub fn raw(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Step {
        Step::Answer {
            status,
            headers,
            body,
            close: false,
        }
    }

    /// `text/event-stream`, one chunk per string, `gap` between chunks, normal end.
    pub fn sse(chunks: Vec<String>, gap: Duration) -> Step {
        Step::Sse {
            chunks,
            gap,
            cut: false,
        }
    }

    /// Like `sse`, then closes mid-stream (no terminating chunk).
    pub fn sse_then_cut(chunks: Vec<String>, gap: Duration) -> Step {
        Step::Sse {
            chunks,
            gap,
            cut: true,
        }
    }

    pub fn sse_head_then_silence() -> Step {
        Step::SseHeadThenSilence
    }

    pub fn sse_chunk_then_silence() -> Step {
        Step::SseChunkThenSilence
    }

    /// Declares `declared_len` body bytes, writes `partial`, closes.
    pub fn json_then_cut(status: u16, partial: &str, declared_len: usize) -> Step {
        Step::JsonThenCut {
            status,
            partial: partial.to_string(),
            declared_len,
        }
    }

    /// Answers `101 Switching Protocols`, then echoes every byte.
    pub fn upgrade_echo() -> Step {
        Step::UpgradeEcho
    }

    /// Drains the body without keeping it, then runs `then`.
    pub fn drain_then(then: Step) -> Step {
        Step::Drain(Box::new(then))
    }

    /// Answers `status` before reading the body and then never reads the socket again.
    pub fn answer_then_ignore(status: u16, body: impl AsRef<[u8]>) -> Step {
        Step::AnswerThenIgnore {
            status,
            body: body.as_ref().to_vec(),
        }
    }
}

/// One request as the fake received it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub raw: Vec<u8>,
    /// The whole announced body arrived.
    pub complete: bool,
    /// The peer closed while the fake was still writing its answer.
    pub aborted: bool,
    /// Why the body read failed on an h2 stream, its error chain joined: a reset the client
    /// sent reads "stream error received", a fault the fake caught itself "stream error
    /// detected". `None` on HTTP/1.1 and for a whole body.
    pub body_error: Option<String>,
    pub received_at: Instant,
    pub first_body_byte_at: Option<Instant>,
    /// 1-based connection number, in accept order.
    pub connection: usize,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type Plan = dyn Fn(usize, usize) -> Step + Send + Sync;

struct Inner {
    addr: SocketAddr,
    plan: Box<Plan>,
    requests: Mutex<Vec<Recorded>>,
    connections: AtomicUsize,
    /// The ALPN protocol each connection settled on, with its connection number.
    negotiated: Mutex<Vec<(usize, String)>>,
    received_bytes: AtomicUsize,
    stop: AtomicBool,
    ca_der: Vec<u8>,
    scheme: &'static str,
    host: &'static str,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

/// The server. It listens on a port the kernel picks and stops when the last clone drops.
#[derive(Clone)]
pub struct FakeUpstream {
    inner: Arc<Inner>,
}

impl FakeUpstream {
    /// A plain HTTP server. `plan(conn, request)` is called once per request, both 1-based.
    pub async fn start<F>(plan: F) -> FakeUpstream
    where
        F: Fn(usize, usize) -> Step + Send + Sync + 'static,
    {
        start_server(Box::new(plan), None)
    }

    /// A TLS server with a self-signed certificate for `localhost` and `127.0.0.1`.
    pub async fn start_tls<F>(plan: F) -> FakeUpstream
    where
        F: Fn(usize, usize) -> Step + Send + Sync + 'static,
    {
        let (config, der) = match tls_config() {
            Ok(pair) => pair,
            Err(err) => panic!("fake tls upstream: {err}"),
        };
        start_server(Box::new(plan), Some((config, der)))
    }

    /// A TLS server like `start_tls` that offers `h2` and `http/1.1` by ALPN and serves the
    /// protocol each connection settles on. It runs `Step::Answer`, `Sse`, `SseHeadThenSilence`,
    /// `ReadAllThenHold`, `SseChunkThenSilence`, `GoAwayAfterAnswer`, `GoAwayDuringAnswer`,
    /// `GoAwayCoveringThenClose`, `RefuseStream`, `ResetStream` and `AnswerThenGoSilent`; any other
    /// step answers 501.
    pub async fn start_tls_h2<F>(plan: F) -> FakeUpstream
    where
        F: Fn(usize, usize) -> Step + Send + Sync + 'static,
    {
        let (config, der) = match tls_config() {
            Ok(pair) => pair,
            Err(err) => panic!("fake tls upstream: {err}"),
        };
        let mut config = (*config).clone();
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        start_h2_server(Box::new(plan), Arc::new(config), der, H2Mode::Serve)
    }

    /// A TLS server that settles on `h2` by ALPN and then never reads or writes a byte: no
    /// HTTP/2 settings, no answer. The socket stays open until the server stops.
    pub async fn start_tls_h2_silent() -> FakeUpstream {
        start_h2_only(H2Mode::Silent)
    }

    /// A TLS server that settles on `h2` by ALPN, sends its SETTINGS, reads each request to its
    /// end and records it, then sends a DATA frame on stream 0, a protocol error that makes the
    /// client's own h2 end the connection before any answer head.
    pub async fn start_tls_h2_broken_frame() -> FakeUpstream {
        start_h2_only(H2Mode::BrokenFrame)
    }

    /// The ALPN protocol each connection settled on, in connection order; an empty string for a
    /// connection that settled on none. Only `start_tls_h2` records them.
    pub fn negotiated(&self) -> Vec<String> {
        let mut seen = self
            .inner
            .negotiated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        seen.sort_by_key(|(conn, _)| *conn);
        seen.into_iter().map(|(_, protocol)| protocol).collect()
    }

    pub fn addr(&self) -> SocketAddr {
        self.inner.addr
    }

    pub fn port(&self) -> u16 {
        self.inner.addr.port()
    }

    /// `http://127.0.0.1:<port>` or `https://localhost:<port>`.
    pub fn url(&self) -> String {
        format!(
            "{}://{}:{}",
            self.inner.scheme,
            self.inner.host,
            self.port()
        )
    }

    /// The DER of the certificate a client must trust (empty for a plain server).
    pub fn ca_der(&self) -> Vec<u8> {
        self.inner.ca_der.clone()
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.inner
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn complete_requests(&self) -> usize {
        self.requests().iter().filter(|r| r.complete).count()
    }

    pub fn connections(&self) -> usize {
        self.inner.connections.load(Ordering::SeqCst)
    }

    /// Body bytes received so far, across every request.
    pub fn received_bytes(&self) -> usize {
        self.inner.received_bytes.load(Ordering::SeqCst)
    }
}

type TlsSetup = (Arc<ServerConfig>, Vec<u8>);

fn tls_config() -> io::Result<TlsSetup> {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .map_err(io::Error::other)?;
    let der = certified.cert.der().to_vec();
    let chain = vec![CertificateDer::from(der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(io::Error::other)?;
    Ok((Arc::new(config), der))
}

fn start_server(plan: Box<Plan>, tls: Option<TlsSetup>) -> FakeUpstream {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(err) => panic!("fake upstream bind: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => panic!("fake upstream addr: {err}"),
    };
    let (config, ca_der) = match tls {
        Some((config, der)) => (Some(config), der),
        None => (None, Vec::new()),
    };
    let (scheme, host) = if config.is_some() {
        ("https", "localhost")
    } else {
        ("http", "127.0.0.1")
    };
    let inner = Arc::new(Inner {
        addr,
        plan,
        requests: Mutex::new(Vec::new()),
        connections: AtomicUsize::new(0),
        negotiated: Mutex::new(Vec::new()),
        received_bytes: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        ca_der,
        scheme,
        host,
    });
    let accepting = Arc::downgrade(&inner);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Some(inner) = accepting.upgrade() else {
                return;
            };
            if inner.stop.load(Ordering::SeqCst) {
                return;
            }
            let Ok(stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let conn = inner.connections.fetch_add(1, Ordering::SeqCst) + 1;
            let tls = config.clone();
            thread::spawn(move || serve_connection(stream, inner, conn, tls));
        }
    });
    FakeUpstream { inner }
}

fn serve_connection(
    stream: TcpStream,
    inner: Arc<Inner>,
    conn: usize,
    tls: Option<Arc<ServerConfig>>,
) {
    let fd = stream.as_raw_fd();
    match tls {
        Some(config) => {
            if let Ok(server) = ServerConnection::new(config) {
                serve(StreamOwned::new(server, stream), &inner, conn, fd);
            }
        }
        None => serve(stream, &inner, conn, fd),
    }
}

fn serve<S: Read + Write>(mut stream: S, inner: &Inner, conn: usize, fd: RawFd) {
    let mut pending = Vec::new();
    let mut request_number = 0;
    loop {
        let Ok(Some((mut request, head_end))) = read_head(&mut stream, &mut pending) else {
            return;
        };
        request_number += 1;
        request.connection = conn;
        let step = (inner.plan)(conn, request_number);
        let limit = match step {
            Step::ReadThenReset(limit) => Some(limit),
            _ => None,
        };
        if matches!(
            step,
            Step::AnswerThenIgnore { .. } | Step::PartialHeadThenClose
        ) {
            request.complete = false;
            request.raw = std::mem::take(&mut pending);
        } else {
            let keep = !matches!(step, Step::Drain(_));
            read_body(
                &mut stream,
                &mut pending,
                &mut request,
                head_end,
                limit,
                keep,
                inner,
            );
        }
        let client_close = request
            .header("connection")
            .is_some_and(|value| value.eq_ignore_ascii_case("close"));
        let index = {
            let mut requests = inner
                .requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            requests.push(request);
            requests.len() - 1
        };
        let keep_open = match run_step(&mut stream, &step, fd, &inner.stop) {
            Ok(keep_open) => keep_open,
            Err(_) => {
                inner
                    .requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)[index]
                    .aborted = true;
                false
            }
        };
        if !keep_open || client_close {
            return;
        }
    }
}

fn read_head<S: Read>(
    stream: &mut S,
    pending: &mut Vec<u8>,
) -> io::Result<Option<(Recorded, usize)>> {
    let end = loop {
        if let Some(at) = find(pending, b"\r\n\r\n") {
            break at + 4;
        }
        let mut chunk = [0u8; 8192];
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(&chunk[..count]);
    };
    let text = String::from_utf8_lossy(&pending[..end]).to_string();
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    Ok(Some((
        Recorded {
            method,
            path,
            headers,
            body: Vec::new(),
            raw: Vec::new(),
            complete: true,
            aborted: false,
            body_error: None,
            received_at: Instant::now(),
            first_body_byte_at: None,
            connection: 0,
        },
        end,
    )))
}

fn read_body<S: Read>(
    stream: &mut S,
    pending: &mut Vec<u8>,
    request: &mut Recorded,
    head_end: usize,
    limit: Option<usize>,
    keep: bool,
    inner: &Inner,
) {
    let chunked = request
        .header("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"));
    let end = if chunked {
        decode_chunked(stream, pending, head_end, request, inner).unwrap_or_else(|| {
            request.complete = false;
            pending.len()
        })
    } else {
        let announced = request
            .header("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let wanted = limit.map_or(announced, |limit| limit.min(announced));
        if wanted > 0 && pending.len() > head_end {
            request.first_body_byte_at = Some(Instant::now());
        }
        inner.received_bytes.fetch_add(
            pending.len().saturating_sub(head_end).min(wanted),
            Ordering::SeqCst,
        );
        let mut seen = pending.len().saturating_sub(head_end).min(wanted);
        if !keep {
            pending.truncate(head_end);
        }
        while head_end + seen < head_end + wanted {
            let mut chunk = [0u8; 65536];
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    request.first_body_byte_at.get_or_insert_with(Instant::now);
                    if keep {
                        pending.extend_from_slice(&chunk[..count]);
                    }
                    seen += count;
                    inner.received_bytes.fetch_add(count, Ordering::SeqCst);
                }
            }
        }
        if keep {
            let end = (head_end + wanted).min(pending.len());
            request.body = pending[head_end..end].to_vec();
            request.complete = end == head_end + announced;
            end
        } else {
            request.complete = seen == announced;
            head_end
        }
    };
    request.raw = pending.drain(..end).collect();
}

// Decodes a chunked body in `pending` from `start`; answers the offset just past it.
fn decode_chunked<S: Read>(
    stream: &mut S,
    pending: &mut Vec<u8>,
    start: usize,
    request: &mut Recorded,
    inner: &Inner,
) -> Option<usize> {
    let mut at = start;
    loop {
        let line_end = loop {
            if let Some(found) = find(&pending[at..], b"\r\n") {
                break at + found;
            }
            more(stream, pending)?;
        };
        let size_text = String::from_utf8_lossy(&pending[at..line_end]).to_string();
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        at = line_end + 2;
        if size == 0 {
            while find(&pending[at..], b"\r\n").is_none() {
                more(stream, pending)?;
            }
            return Some(at + 2);
        }
        request.first_body_byte_at.get_or_insert_with(Instant::now);
        while pending.len() < at + size + 2 {
            more(stream, pending)?;
        }
        request.body.extend_from_slice(&pending[at..at + size]);
        inner.received_bytes.fetch_add(size, Ordering::SeqCst);
        at += size + 2;
    }
}

fn more<S: Read>(stream: &mut S, pending: &mut Vec<u8>) -> Option<()> {
    let mut chunk = [0u8; 65536];
    match stream.read(&mut chunk) {
        Ok(0) | Err(_) => None,
        Ok(count) => {
            pending.extend_from_slice(&chunk[..count]);
            Some(())
        }
    }
}

// Answers whether the connection stays open for the next request; an Err means the peer closed
// while the fake was writing.
fn run_step<S: Read + Write>(
    stream: &mut S,
    step: &Step,
    fd: RawFd,
    stop: &AtomicBool,
) -> io::Result<bool> {
    match step {
        Step::Drain(then) => run_step(stream, then, fd, stop),
        Step::AnswerThenIgnore { status, body } => {
            write_head(stream, *status, &[], Some(body.len()))?;
            stream.write_all(body)?;
            stream.flush()?;
            ignore_socket(stop);
            Ok(false)
        }
        Step::Answer {
            status,
            headers,
            body,
            close,
        } => {
            write_head(stream, *status, headers, Some(body.len()))?;
            stream.write_all(body)?;
            stream.flush()?;
            Ok(!close)
        }
        Step::Sse { chunks, gap, cut } => {
            write_head(stream, 200, &sse_headers(), None)?;
            for chunk in chunks {
                write_chunk(stream, chunk.as_bytes())?;
                thread::sleep(*gap);
            }
            if *cut {
                return Ok(false);
            }
            stream.write_all(b"0\r\n\r\n")?;
            stream.flush()?;
            Ok(true)
        }
        Step::SseHeadThenSilence => {
            write_head(stream, 200, &sse_headers(), None)?;
            hold(stream);
            Ok(false)
        }
        Step::SseChunkThenSilence => {
            write_head(stream, 200, &sse_headers(), None)?;
            write_chunk(stream, SILENT_EVENT.as_bytes())?;
            hold(stream);
            Ok(false)
        }
        Step::JsonThenCut {
            status,
            partial,
            declared_len,
        } => {
            write_head(stream, *status, &[], Some(*declared_len))?;
            stream.write_all(partial.as_bytes())?;
            stream.flush()?;
            Ok(false)
        }
        Step::UpgradeEcho => {
            stream.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: echo\r\n\r\n",
            )?;
            stream.flush()?;
            let mut chunk = [0u8; 8192];
            loop {
                let count = stream.read(&mut chunk)?;
                if count == 0 {
                    return Ok(false);
                }
                stream.write_all(&chunk[..count])?;
                stream.flush()?;
            }
        }
        Step::ReadAllThenHold => {
            hold(stream);
            Ok(false)
        }
        Step::ReadAllThenClose => Ok(false),
        // HTTP/2-only steps: an HTTP/1.1 connection answers 501 and closes.
        Step::GoAwayAfterAnswer
        | Step::GoAwayDuringAnswer
        | Step::RefuseStream
        | Step::ResetStream
        | Step::GoAwayCoveringThenClose
        | Step::AnswerThenGoSilent => {
            write_head(stream, 501, &[], Some(0))?;
            stream.flush()?;
            Ok(false)
        }
        Step::PartialHeadThenClose => {
            stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-")?;
            stream.flush()?;
            // SAFETY: `fd` is the open socket of this connection.
            unsafe {
                libc::shutdown(fd, libc::SHUT_WR);
            }
            hold(stream);
            Ok(false)
        }
        Step::ReadThenReset(_) => {
            reset(fd);
            Ok(false)
        }
    }
}

fn sse_headers() -> Vec<(String, String)> {
    vec![("content-type".to_string(), "text/event-stream".to_string())]
}

// Keeps the socket open until the peer closes it or the read timeout passes.
fn hold<S: Read>(stream: &mut S) {
    let mut chunk = [0u8; 4096];
    while matches!(stream.read(&mut chunk), Ok(count) if count > 0) {}
}

// Holds the socket without reading it, for up to 30 s or until the server stops.
fn ignore_socket(stop: &AtomicBool) {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
}

fn reset(fd: RawFd) {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: `fd` is the open socket of this connection and `linger` is a valid option value.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&raw const linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        );
    }
}

fn write_head<S: Write>(
    stream: &mut S,
    status: u16,
    headers: &[(String, String)],
    length: Option<usize>,
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} X\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    match length {
        Some(length) => head.push_str(&format!("content-length: {length}\r\n\r\n")),
        None => head.push_str("transfer-encoding: chunked\r\n\r\n"),
    }
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn write_chunk<S: Write>(stream: &mut S, chunk: &[u8]) -> io::Result<()> {
    stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())?;
    stream.write_all(chunk)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// What an h2-only fake does on each connection.
#[derive(Clone, Copy)]
enum H2Mode {
    /// Serves each request as its step says.
    Serve,
    /// Never reads or writes a byte after TLS.
    Silent,
    /// Records the request, then breaks the protocol.
    BrokenFrame,
}

fn start_h2_only(mode: H2Mode) -> FakeUpstream {
    let (config, der) = match tls_config() {
        Ok(pair) => pair,
        Err(err) => panic!("fake tls upstream: {err}"),
    };
    let mut config = (*config).clone();
    config.alpn_protocols = vec![b"h2".to_vec()];
    start_h2_server(
        Box::new(|_, _| Step::answer(501, "")),
        Arc::new(config),
        der,
        mode,
    )
}

/// How long a held h2 stream or a silent answer waits before the fake lets it go.
const H2_HOLD: Duration = Duration::from_secs(30);

/// The one event `Step::SseChunkThenSilence` sends.
const SILENT_EVENT: &str = "data: hi\n\n";

fn start_h2_server(
    plan: Box<Plan>,
    config: Arc<ServerConfig>,
    ca_der: Vec<u8>,
    mode: H2Mode,
) -> FakeUpstream {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(err) => panic!("fake upstream bind: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => panic!("fake upstream addr: {err}"),
    };
    if let Err(err) = listener.set_nonblocking(true) {
        panic!("fake upstream nonblocking: {err}");
    }
    let inner = Arc::new(Inner {
        addr,
        plan,
        requests: Mutex::new(Vec::new()),
        connections: AtomicUsize::new(0),
        negotiated: Mutex::new(Vec::new()),
        received_bytes: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        ca_der,
        scheme: "https",
        host: "localhost",
    });
    let accepting = Arc::downgrade(&inner);
    let acceptor = TlsAcceptor::from(config);
    thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(accept_h2(listener, accepting, acceptor, mode));
    });
    FakeUpstream { inner }
}

/// Accepts until the server stops; each connection runs on its own task, which the runtime ends
/// when this loop returns.
async fn accept_h2(listener: TcpListener, inner: Weak<Inner>, acceptor: TlsAcceptor, mode: H2Mode) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    loop {
        let accepted = listener.accept().await;
        let Some(alive) = inner.upgrade() else {
            return;
        };
        let Ok((stream, _)) = accepted else {
            // Out of descriptors, say: wait a moment rather than spin.
            drop(alive);
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        };
        if alive.stop.load(Ordering::SeqCst) {
            return;
        }
        let conn = alive.connections.fetch_add(1, Ordering::SeqCst) + 1;
        drop(alive);
        tokio::spawn(serve_h2_connection(
            stream,
            Weak::clone(&inner),
            conn,
            acceptor.clone(),
            mode,
        ));
    }
}

async fn serve_h2_connection(
    stream: tokio::net::TcpStream,
    inner: Weak<Inner>,
    conn: usize,
    acceptor: TlsAcceptor,
    mode: H2Mode,
) {
    let _ = stream.set_nodelay(true);
    let Ok(tls) = acceptor.accept(stream).await else {
        return;
    };
    match mode {
        H2Mode::Serve => {}
        H2Mode::Silent => {
            // Holds the socket open with nothing read or written; the runtime ends this task.
            std::future::pending::<()>().await;
        }
        H2Mode::BrokenFrame => {
            let _ = break_h2(tls, &inner, conn).await;
            return;
        }
    }
    let alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
    let is_h2 = alpn.as_deref() == Some(b"h2".as_slice());
    let protocol = alpn
        .map(|alpn| String::from_utf8_lossy(&alpn).into_owned())
        .unwrap_or_default();
    if let Some(alive) = inner.upgrade() {
        alive
            .negotiated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((conn, protocol));
    }
    let count = Arc::new(AtomicUsize::new(0));
    let (control, mut actions) = mpsc::unbounded_channel();
    let service = service_fn(move |req| {
        let number = count.fetch_add(1, Ordering::SeqCst) + 1;
        answer_h2(req, Weak::clone(&inner), conn, number, control.clone())
    });
    let muted = Arc::new(AtomicBool::new(false));
    let io = TokioIo::new(Mutable {
        io: tls,
        muted: Arc::clone(&muted),
    });
    if is_h2 {
        let builder = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
        let mut serving = std::pin::pin!(builder.serve_connection(io, service));
        loop {
            tokio::select! {
                _ = serving.as_mut() => return,
                Some(action) = actions.recv() => match action {
                    ConnAction::GoAway => serving.as_mut().graceful_shutdown(),
                    ConnAction::GoAwayThenClose => {
                        // GOAWAY names the open stream as processed; after the final GOAWAY has
                        // gone out, the socket drops with the stream unanswered.
                        serving.as_mut().graceful_shutdown();
                        tokio::select! {
                            _ = serving.as_mut() => {}
                            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                        }
                        return;
                    }
                    ConnAction::Mute => muted.store(true, Ordering::SeqCst),
                },
            }
        }
    } else {
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(io, service)
            .await;
    }
}

/// The h2 frame types and flags `break_h2` reads.
const FRAME_DATA: u8 = 0x0;
const FRAME_HEADERS: u8 = 0x1;
const FLAG_END_STREAM: u8 = 0x1;

/// Speaks just enough raw HTTP/2 to take one request: sends an empty SETTINGS frame, reads the
/// client preface and frames until a stream ends, records it, then writes a DATA frame on
/// stream 0, which RFC 9113 makes a connection error, and holds the socket open.
async fn break_h2<S>(mut tls: S, inner: &Weak<Inner>, conn: usize) -> io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // An empty SETTINGS frame: length 0, type 0x4, no flags, stream 0.
    tls.write_all(&[0, 0, 0, 0x4, 0, 0, 0, 0, 0]).await?;
    tls.flush().await?;
    let mut preface = [0u8; 24];
    tls.read_exact(&mut preface).await?;
    let received_at = Instant::now();
    loop {
        let mut head = [0u8; 9];
        tls.read_exact(&mut head).await?;
        let len = usize::from(head[0]) << 16 | usize::from(head[1]) << 8 | usize::from(head[2]);
        let mut payload = vec![0u8; len];
        tls.read_exact(&mut payload).await?;
        let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
        let ends = head[4] & FLAG_END_STREAM != 0;
        if stream != 0 && ends && (head[3] == FRAME_DATA || head[3] == FRAME_HEADERS) {
            break;
        }
    }
    if let Some(alive) = inner.upgrade() {
        alive
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Recorded {
                method: String::new(),
                path: String::new(),
                headers: Vec::new(),
                body: Vec::new(),
                raw: Vec::new(),
                complete: true,
                aborted: false,
                body_error: None,
                received_at,
                first_body_byte_at: None,
                connection: conn,
            });
    }
    // DATA on stream 0, one byte of payload.
    tls.write_all(&[0, 0, 1, FRAME_DATA, 0, 0, 0, 0, 0, b'x'])
        .await?;
    tls.flush().await?;
    std::future::pending::<()>().await;
    Ok(())
}

/// Records one request with its whole body, then answers it as its step says.
async fn answer_h2(
    req: Request<Incoming>,
    inner: Weak<Inner>,
    conn: usize,
    number: usize,
    control: mpsc::UnboundedSender<ConnAction>,
) -> Result<Response<FakeBody>, h2::Error> {
    let Some(alive) = inner.upgrade() else {
        return Ok(status_only(503));
    };
    let step = (alive.plan)(conn, number);
    let received_at = Instant::now();
    let (parts, body) = req.into_parts();
    let (body, complete, body_error) = match body.collect().await {
        Ok(collected) => (collected.to_bytes().to_vec(), true, None),
        Err(err) => (Vec::new(), false, Some(error_chain(&err))),
    };
    alive.received_bytes.fetch_add(body.len(), Ordering::SeqCst);
    let recorded = Recorded {
        method: parts.method.to_string(),
        path: parts
            .uri
            .path_and_query()
            .map(|path| path.as_str().to_string())
            .unwrap_or_default(),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect(),
        first_body_byte_at: (!body.is_empty()).then(Instant::now),
        body,
        raw: Vec::new(),
        complete,
        aborted: false,
        body_error,
        received_at,
        connection: conn,
    };
    alive
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(recorded);
    let index = {
        let requests = alive
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        requests.len() - 1
    };
    // A held answer must not keep the server alive past its last handle.
    drop(alive);
    match step {
        Step::RefuseStream => Err(h2::Error::from(h2::Reason::REFUSED_STREAM)),
        Step::ResetStream => Err(h2::Error::from(h2::Reason::INTERNAL_ERROR)),
        Step::GoAwayCoveringThenClose => {
            let _ = control.send(ConnAction::GoAwayThenClose);
            // The connection closes under this stream before it answers.
            tokio::time::sleep(H2_HOLD).await;
            Ok(status_only(503))
        }
        Step::GoAwayAfterAnswer => {
            let _ = control.send(ConnAction::GoAway);
            Ok(respond_h2(Step::answer(200, "ok"), inner, index).await)
        }
        Step::GoAwayDuringAnswer => {
            let _ = control.send(ConnAction::GoAway);
            Ok(respond_h2(Step::SseHeadThenSilence, inner, index).await)
        }
        Step::AnswerThenGoSilent => {
            let _ = control.send(ConnAction::Mute);
            Ok(respond_h2(Step::answer(200, "ok"), inner, index).await)
        }
        step => Ok(respond_h2(step, inner, index).await),
    }
}

/// What a stream's step asks of its whole HTTP/2 connection.
enum ConnAction {
    /// Start a graceful shutdown: GOAWAY, then close once the open streams end.
    GoAway,
    /// GOAWAY covering the open streams, then close the socket with them unanswered.
    GoAwayThenClose,
    /// Stop reading the connection; writes still go out.
    Mute,
}

/// A connection whose reads stop for good once `muted` is set: a read then stays pending and
/// never wakes, as if the peer went silent.
struct Mutable<T> {
    io: T,
    muted: Arc<AtomicBool>,
}

impl<T: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Mutable<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.muted.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        Pin::new(&mut this.io).poll_read(cx, buf)
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Mutable<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// An error and its sources, joined with ": ".
fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

async fn respond_h2(step: Step, inner: Weak<Inner>, index: usize) -> Response<FakeBody> {
    match step {
        Step::Answer {
            status,
            headers,
            body,
            ..
        } => {
            let (tx, rx) = mpsc::channel(1);
            let _ = tx.try_send(Ok(Bytes::from(body)));
            response(status, &headers, FakeBody { rx })
        }
        Step::Sse { chunks, gap, cut } => {
            let (tx, rx) = mpsc::channel(1);
            tokio::spawn(async move {
                for chunk in chunks {
                    if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(gap).await;
                }
                if cut {
                    let _ = tx.send(Err(io::Error::other("cut"))).await;
                }
            });
            response(200, &sse_headers(), FakeBody { rx })
        }
        Step::SseHeadThenSilence => {
            let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(1);
            tokio::spawn(async move {
                tokio::select! {
                    _ = tx.closed() => {}
                    _ = tokio::time::sleep(H2_HOLD) => {}
                }
            });
            response(200, &sse_headers(), FakeBody { rx })
        }
        Step::SseChunkThenSilence => {
            let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(1);
            let _ = tx.try_send(Ok(Bytes::from_static(SILENT_EVENT.as_bytes())));
            tokio::spawn(async move {
                tokio::select! {
                    _ = tx.closed() => {
                        // The body dropped before the fake ended it: the peer reset the stream.
                        if let Some(alive) = inner.upgrade()
                            && let Some(request) = alive
                                .requests
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .get_mut(index)
                        {
                            request.aborted = true;
                        }
                    }
                    _ = tokio::time::sleep(H2_HOLD) => {}
                }
            });
            response(200, &sse_headers(), FakeBody { rx })
        }
        Step::ReadAllThenHold => {
            tokio::time::sleep(H2_HOLD).await;
            status_only(503)
        }
        _ => status_only(501),
    }
}

fn response(status: u16, headers: &[(String, String)], body: FakeBody) -> Response<FakeBody> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    match builder.body(body) {
        Ok(response) => response,
        Err(_) => status_only(500),
    }
}

fn status_only(status: u16) -> Response<FakeBody> {
    let (_, rx) = mpsc::channel(1);
    let mut response = Response::new(FakeBody { rx });
    if let Ok(status) = hyper::StatusCode::from_u16(status) {
        *response.status_mut() = status;
    }
    response
}

/// An answer body fed from a channel: each item is one data frame, an error resets the stream,
/// and the channel's end ends the body.
struct FakeBody {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
}

impl Body for FakeBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.get_mut().rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}
