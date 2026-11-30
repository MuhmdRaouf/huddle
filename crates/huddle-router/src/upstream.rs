//! huddle-router: upstream.
//!
//! The keep-alive client for upstream calls: HTTP/2 to the API host when it offers `h2` by ALPN,
//! with every request a stream of one shared connection, and HTTP/1.1 everywhere else, one
//! request per pooled socket. One request is one attempt on a pooled or fresh connection,
//! retried once on a fresh connection when a reused socket died before the whole body was
//! handed over, or when the upstream never processed the HTTP/2 stream; the body goes out in
//! small frames so the last-byte moment is known; transport failures carry errno-style codes.
//! The proxy environment applies: a target whose proxy variable names a proxy rides a CONNECT
//! tunnel, and a value naming huddle-router itself is no proxy.

use std::collections::{HashMap, VecDeque};
use std::error::Error as StdError;
use std::fmt;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::dial::{self, BoxFuture};
use crate::trace::{Conn, Phase, Side, Target, Trace};
use huddle_config::env::Env;
use huddle_config::paths::DEFAULT_ROUTER_PORT;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::{http1, http2};
use hyper::header::{
    CONNECTION, CONTENT_LENGTH, HOST, HeaderMap, HeaderName, HeaderValue, UPGRADE,
};
use hyper::{Error as HyperError, Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::sync::{OnceCell, mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// How long an upstream that sends nothing is given up on: silence, never a total duration.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(600);

const MAX_CONNS_PER_HOST: usize = 256;
const MAX_IDLE_PER_HOST: usize = 16;
/// The idle cap of the API host, where a burst of sessions reuses sockets instead of dialling.
const API_IDLE_PER_HOST: usize = 64;
const MAX_IDLE_TOTAL: usize = 256;
/// An idle connection older than this is discarded when another returns and on checkout.
const IDLE_CONN_TTL: Duration = Duration::from_secs(90);
/// The streams one HTTP/2 connection carries at once before the next request dials another:
/// RFC 9113 asks servers to allow at least 100, and a stream past the peer's limit would queue
/// silently instead of starting.
pub const MAX_STREAMS_PER_CONN: usize = 100;
/// The largest body slice handed to the wire in one frame.
const FRAME: usize = 64 * 1024;
/// The HTTP/2 receive window of one stream: an answer whose client stops reading pins at most
/// this much of the shared connection, while 512 KiB still carries a stream at about 40 MB/s
/// over a 100 ms round trip. A fixed window, never an adaptive one.
const H2_STREAM_WINDOW: u32 = 512 * 1024;
/// The HTTP/2 receive window of the whole connection: one stream window for every stream the
/// connection carries, so even when every other stream's client stops reading, the last stream
/// still has its whole window. 50 MiB is the most one connection buffers.
const H2_CONN_WINDOW: u32 = MAX_STREAMS_PER_CONN as u32 * H2_STREAM_WINDOW;
const _: () = assert!(H2_CONN_WINDOW as usize >= MAX_STREAMS_PER_CONN * H2_STREAM_WINDOW as usize);
/// An HTTP/2 connection that reads nothing for this long is pinged, idle or not.
const H2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// A ping unanswered for this long closes the connection, so the pool never hands it out.
const H2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// The HTTP/2 handshake, from the client preface to the upstream's first frame (its SETTINGS),
/// gives up after this long: an upstream that finishes TLS and then says nothing fails the dial.
const H2_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(5);

/// The errno-style code a failure reports, with `ECERT` for certificate failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCode {
    ETimedOut,
    ECanceled,
    ECert,
    EConnReset,
    EPipe,
    EConnRefused,
    EUpstream,
    EAborted,
    /// The request's own path could change where the upstream request goes.
    EPath,
}

impl FailureCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            FailureCode::ETimedOut => "ETIMEDOUT",
            FailureCode::ECanceled => "ECANCELED",
            FailureCode::ECert => "ECERT",
            FailureCode::EConnReset => "ECONNRESET",
            FailureCode::EPipe => "EPIPE",
            FailureCode::EConnRefused => "ECONNREFUSED",
            FailureCode::EUpstream => "EUPSTREAM",
            FailureCode::EAborted => "EABORTED",
            FailureCode::EPath => "EPATH",
        }
    }
}

/// How one upstream request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub code: FailureCode,
    pub client_closed: bool,
    /// Where the last attempt ended.
    pub trace: Trace,
    /// The last attempt rode a reused socket that closed after the whole body was handed over,
    /// with no answer byte: the upstream may hold the request, so it is final, not retried.
    pub stale_full_send: bool,
}

/// One failed attempt's verdict: the code a final report carries, whether the attempt ran on a
/// pooled socket, whether the body's last byte was handed to the transport, whether the socket
/// went away mid-request, whether a byte of an answer came back on it, whether the upstream
/// said it never processed the HTTP/2 stream, and whether the body can still be read from byte 0
/// once the attempt has ended.
struct AttemptFailure {
    code: FailureCode,
    trace: Trace,
    reused: bool,
    handed_over: bool,
    closed_early: bool,
    answer_bytes: bool,
    unprocessed: bool,
    replayable: bool,
}

impl From<AttemptFailure> for Failure {
    fn from(f: AttemptFailure) -> Failure {
        Failure {
            code: f.code,
            client_closed: false,
            trace: f.trace,
            stale_full_send: stale_full_send(&f),
        }
    }
}

/// A failed attempt earns one retry on a fresh connection in two cases. A reused HTTP/1.1 socket
/// that closed while the body was not fully handed over and before any answer byte: after the
/// full send the upstream may hold the whole request, and after an answer byte it has started on
/// it, so it is never asked twice. An HTTP/2 stream the upstream never processed (RFC 9113
/// section 8.7): refused, above a GOAWAY's last stream id, or never handed to the connection. A
/// body that dropped a chunk past its replay prefix cannot be sent again from byte 0, so its
/// failure is final and the client gets the cut.
fn retryable(f: &AttemptFailure) -> bool {
    f.replayable
        && (f.unprocessed || (f.reused && !f.handed_over && f.closed_early && !f.answer_bytes))
}

/// A reused socket that closed after the whole body was handed over, before any answer byte:
/// the upstream closed an idle socket while the request was on its way. It is final, and its log
/// line says so.
fn stale_full_send(f: &AttemptFailure) -> bool {
    f.reused && f.handed_over && f.closed_early && !f.answer_bytes
}

/// Headers that describe one connection, never the message: they are not copied across a hop.
const HOP_BY_HOP: [&str; 11] = [
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Response headers that describe one hop's connection or framing, not the answer.
const RESPONSE_HOP: [&str; 3] = ["connection", "keep-alive", "transfer-encoding"];

/// The upstream URL: the target's origin, its path with one trailing `/` trimmed, then the
/// request's own path and query. The request's part must be an origin-form path: it starts with
/// one `/`, holds no backslash and no control character, so it cannot reach into the authority.
/// The result's scheme, host and port are checked against the target's by value. A request part
/// that fails either check is `EPath`.
pub fn upstream_url(target: &Uri, request_path_and_query: &str) -> Result<Uri, FailureCode> {
    let Some(scheme) = target.scheme_str() else {
        return Err(FailureCode::EUpstream);
    };
    if scheme != "http" && scheme != "https" {
        return Err(FailureCode::EUpstream);
    }
    let Some(authority) = target.authority() else {
        return Err(FailureCode::EUpstream);
    };
    if !is_origin_form(request_path_and_query) {
        return Err(FailureCode::EPath);
    }
    let mut path = target.path().to_owned();
    if path.ends_with('/') {
        path.pop();
    }
    let assembled = format!("{scheme}://{authority}{path}{request_path_and_query}");
    let url = Uri::try_from(assembled).map_err(|_| FailureCode::EUpstream)?;
    let same_origin = url.scheme_str() == Some(scheme)
        && url.host() == target.host()
        && url.port_u16() == target.port_u16();
    if same_origin {
        Ok(url)
    } else {
        Err(FailureCode::EPath)
    }
}

/// A path-and-query that starts with a single `/` and holds no backslash or control character.
fn is_origin_form(path_and_query: &str) -> bool {
    path_and_query.starts_with('/')
        && !path_and_query.starts_with("//")
        && !path_and_query.chars().any(|c| c == '\\' || c.is_control())
}

/// The client's headers for the next hop: hop-by-hop ones and every header a `Connection` header
/// names dropped, `Host` and `Content-Length` set for the target. Every other header passes
/// unchanged; nothing is added.
pub fn forward_headers(incoming: &HeaderMap, target: &Uri, length: u64) -> HeaderMap {
    let has_connection = incoming.contains_key(CONNECTION);
    let mut out = HeaderMap::new();
    for (name, value) in incoming.iter() {
        if HOP_BY_HOP.contains(&name.as_str())
            || (has_connection && connection_names(incoming, name))
        {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    if let Some(authority) = target.authority()
        && let Ok(host) = HeaderValue::from_str(authority.as_str())
    {
        out.insert(HOST, host);
    }
    if let Ok(length) = HeaderValue::from_str(&length.to_string()) {
        out.insert(CONTENT_LENGTH, length);
    }
    out
}

/// Whether one of the message's `Connection` headers lists `name`: such a header describes the
/// first hop only. Compares in place and allocates nothing.
fn connection_names(incoming: &HeaderMap, name: &HeaderName) -> bool {
    incoming
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case(name.as_str()))
}

/// The upstream's response headers for the client: the connection-level ones belong to each hop,
/// and so does the framing. A header the answer's `Connection` names is left out too.
pub fn response_headers(incoming: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    let has_connection = incoming.contains_key(CONNECTION);
    for (name, value) in incoming.iter() {
        if RESPONSE_HOP.contains(&name.as_str())
            || (has_connection && connection_names(incoming, name))
        {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

/// What a streamed body hands its reader next.
pub(crate) enum NextChunk {
    Chunk(Bytes),
    End,
    Failed,
    /// The reader is behind a chunk the body already dropped: it cannot be read from byte 0.
    NotReplayable,
}

/// The bytes of a streamed body kept from byte 0 for a retry.
pub const REPLAY_PREFIX: u64 = 1024 * 1024;
/// How far past the replay prefix the client may run ahead of the upstream before `push` waits.
pub const SEND_WINDOW: u64 = 256 * 1024;
/// The read and write buffer limit both server connections set with `max_buf_size`: hyper 1.12.0's
/// own default (`DEFAULT_MAX_BUFFER_SIZE`, `proto/h1/io.rs`), written out so an upgrade cannot
/// change it.
pub const MAX_BUF_SIZE: usize = 8192 + 4096 * 100;
/// The most one read from a client connection hands `push` as one chunk: `2 * MAX_BUF_SIZE`.
/// `max_buf_size` caps only what hyper reserves before a read (`poll_read_from_io` reserves
/// `min(next, max - len)`, which doubles the buffer only below `max_buf_size`), and the read then
/// fills all the spare capacity of the buffer (`read_buf.chunk_mut()`, hyper 1.12.0
/// `proto/h1/io.rs`). `BytesMut::reserve_inner` (bytes 1.12.1 `bytes_mut.rs`) reclaims the whole
/// earlier allocation of a unique buffer or doubles it, so the spare capacity stays under one more
/// `MAX_BUF_SIZE`. The test
/// `x139_the_read_chunk_bound_matches_the_pinned_hyper_and_bytes` fails when either version in
/// `Cargo.lock` changes, so this proof is read again on an upgrade.
/// The worst case one in-flight upload holds is `REPLAY_PREFIX + SEND_WINDOW +
/// UPLOAD_READ_CHUNK_MAX` = 2,146,304 B.
/// The TLS and chunked paths read into the same buffer, so the bound holds for them too.
pub const UPLOAD_READ_CHUNK_MAX: usize = 2 * MAX_BUF_SIZE;

struct StreamState {
    /// The chunks still held, from chunk number `first` on.
    chunks: VecDeque<Bytes>,
    first: usize,
    /// How many chunks start inside the prefix; they are held until a chunk past it is handed
    /// out, and every chunk past it is dropped the moment it is handed out.
    in_prefix: usize,
    filled: u64,
    failed: bool,
    /// The furthest byte any reader has taken.
    taken: u64,
    /// Live holds, readers included.
    holds: usize,
    /// The client stopped sending for the idle limit: `failed` is set with it.
    stalled: bool,
    /// The route will start no reader again: the body is abandoned once the last hold ends.
    settled: bool,
    /// Nobody will read the body again: nothing is held, and each later chunk is dropped as it
    /// arrives.
    abandoned: bool,
}

impl StreamState {
    /// Chunk number `index`, if it has arrived. A chunk past the prefix leaves the state as it
    /// is handed out, and the prefix leaves with the first one: no reader can replay the body
    /// from byte 0 after that.
    fn hand_out(&mut self, index: usize) -> Option<Bytes> {
        let offset = index.checked_sub(self.first)?;
        if offset >= self.chunks.len() {
            return None;
        }
        if index < self.in_prefix {
            return self.chunks.get(offset).cloned();
        }
        let held = self.chunks.drain(..offset).count();
        self.first += held + 1;
        self.chunks.pop_front()
    }

    /// Drops every held chunk and keeps none from now on; the chunks are returned so they are
    /// freed after the lock is released.
    fn abandon(&mut self) -> VecDeque<Bytes> {
        self.abandoned = true;
        std::mem::take(&mut self.chunks)
    }

    /// The bytes past the prefix that no reader has taken yet.
    fn unsent(&self, prefix: u64) -> u64 {
        self.filled.saturating_sub(self.taken.max(prefix))
    }
}

/// A body filled while it is being relayed; an attempt reads it from byte 0 while it is still
/// replayable.
pub struct StreamedBody {
    total: u64,
    prefix: u64,
    window: u64,
    state: Mutex<StreamState>,
    /// Wakes readers when a chunk arrives or the body fails.
    notify: Notify,
    /// Wakes the filler when a reader takes a chunk or a hold ends.
    room: Notify,
}

impl StreamedBody {
    pub fn new(len: u64) -> Arc<StreamedBody> {
        StreamedBody::with_limits(len, REPLAY_PREFIX, SEND_WINDOW)
    }

    /// A body whose filler waits once more than `window` bytes past the first `prefix` bytes
    /// are ahead of every reader.
    pub fn with_limits(len: u64, prefix: u64, window: u64) -> Arc<StreamedBody> {
        Arc::new(StreamedBody {
            total: len,
            prefix,
            window,
            state: Mutex::new(StreamState {
                chunks: VecDeque::new(),
                first: 0,
                in_prefix: 0,
                filled: 0,
                failed: false,
                taken: 0,
                holds: 0,
                stalled: false,
                settled: false,
                abandoned: false,
            }),
            notify: Notify::new(),
            room: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, StreamState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the next chunk, then waits while the unsent bytes past the prefix exceed the
    /// window, so the client is read no faster than the upstream takes the body and TCP slows
    /// the client down. A body nobody holds never waits: no reader can come to make room. An
    /// abandoned body only counts the chunk and drops it.
    pub async fn push(&self, chunk: Bytes) {
        {
            let mut state = self.lock();
            if state.abandoned {
                state.filled += chunk.len() as u64;
                return;
            }
            if state.filled < self.prefix {
                state.in_prefix += 1;
            }
            state.filled += chunk.len() as u64;
            state.chunks.push_back(chunk);
        }
        self.notify.notify_waiters();
        loop {
            let mut room = std::pin::pin!(self.room.notified());
            {
                let state = self.lock();
                if state.failed
                    || state.abandoned
                    || state.holds == 0
                    || state.unsent(self.prefix) <= self.window
                {
                    return;
                }
                room.as_mut().enable();
            }
            room.await;
        }
    }

    /// Keeps `push` waiting for room while the body may still be read: the route takes one
    /// before any reader exists and drops it once it is done with the body.
    #[must_use = "the hold ends when it is dropped"]
    pub fn hold(self: &Arc<Self>) -> BodyHold {
        self.lock().holds += 1;
        BodyHold {
            stream: Arc::clone(self),
            settles: false,
        }
    }

    /// The route's hold on a relayed body. When it ends the route starts no reader again, so
    /// once the last reader also ends the body is abandoned. A body read whole never takes one:
    /// it still needs `take_whole`.
    #[must_use = "the hold ends when it is dropped"]
    pub fn route_hold(self: &Arc<Self>) -> BodyHold {
        self.lock().holds += 1;
        BodyHold {
            stream: Arc::clone(self),
            settles: true,
        }
    }

    /// One attempt's read of the body from byte 0; it holds the body while it lives.
    pub(crate) fn reader(self: &Arc<Self>) -> BodyReader {
        BodyReader {
            hold: self.hold(),
            index: 0,
            at: 0,
        }
    }

    fn release(&self, settles: bool) {
        let dropped = {
            let mut state = self.lock();
            state.holds = state.holds.saturating_sub(1);
            state.settled |= settles;
            if state.settled && state.holds == 0 && !state.abandoned {
                state.abandon()
            } else {
                VecDeque::new()
            }
        };
        drop(dropped);
        self.room.notify_waiters();
    }

    /// Nobody will read the body again: what it holds is freed, a waiting `push` returns, every
    /// later chunk is dropped as it arrives, and a reader gets `NotReplayable`.
    pub fn abandon(&self) {
        let dropped = self.lock().abandon();
        drop(dropped);
        self.notify.notify_waiters();
        self.room.notify_waiters();
    }

    /// The client stopped short; the body will never be whole.
    pub fn fail(&self) {
        self.lock().failed = true;
        self.notify.notify_waiters();
        self.room.notify_waiters();
    }

    /// The client sent nothing for the idle limit; the body will never be whole.
    pub fn stall_client(&self) {
        let mut state = self.lock();
        state.failed = true;
        state.stalled = true;
        drop(state);
        self.notify.notify_waiters();
        self.room.notify_waiters();
    }

    pub fn client_failed(&self) -> bool {
        self.lock().failed
    }

    /// True when the body failed because the client went quiet.
    pub fn client_stalled(&self) -> bool {
        self.lock().stalled
    }

    pub fn is_whole(&self) -> bool {
        self.filled() == self.total
    }

    /// True while every chunk is still held, so a new attempt can read the body from byte 0.
    pub fn replayable(&self) -> bool {
        let state = self.lock();
        state.first == 0 && !state.abandoned
    }

    pub fn filled(&self) -> u64 {
        self.lock().filled
    }

    pub fn len(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Moves the chunks out once the body is whole: one chunk is returned as it is, several are
    /// joined once, and the stream retains nothing afterwards. A body still filling, or one that
    /// dropped a chunk or was abandoned, stays as it is.
    pub fn take_whole(&self) -> Option<Bytes> {
        let mut state = self.lock();
        if state.filled != self.total || state.first != 0 || state.abandoned {
            return None;
        }
        let mut chunks = std::mem::take(&mut state.chunks);
        drop(state);
        if chunks.len() == 1 {
            return chunks.pop_back();
        }
        let mut whole = Vec::with_capacity(self.total as usize);
        for chunk in &chunks {
            whole.extend_from_slice(chunk);
        }
        Some(Bytes::from(whole))
    }

    /// The bytes the body holds right now. Read by the footprint tests only.
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> u64 {
        self.lock()
            .chunks
            .iter()
            .map(|chunk| chunk.len() as u64)
            .sum()
    }

    /// The chunk at `index`, waiting while the body is still filling; `at` is the reader's byte
    /// position. Taking a chunk past every other reader wakes the filler. The lock is never held
    /// across the wait.
    async fn next_chunk(&self, index: &mut usize, at: &mut u64) -> NextChunk {
        loop {
            let mut wait = std::pin::pin!(self.notify.notified());
            {
                let mut state = self.lock();
                if *index < state.first || state.abandoned {
                    return NextChunk::NotReplayable;
                }
                if let Some(chunk) = state.hand_out(*index) {
                    *index += 1;
                    *at += chunk.len() as u64;
                    let ahead = *at > state.taken;
                    if ahead {
                        state.taken = *at;
                    }
                    drop(state);
                    if ahead {
                        self.room.notify_waiters();
                    }
                    return NextChunk::Chunk(chunk);
                }
                if state.filled == self.total {
                    return NextChunk::End;
                }
                if state.failed {
                    return NextChunk::Failed;
                }
                wait.as_mut().enable();
            }
            wait.await;
        }
    }
}

/// Keeps a streamed body's filler waiting for room while it lives.
pub struct BodyHold {
    stream: Arc<StreamedBody>,
    /// Ending this hold says the route starts no reader again.
    settles: bool,
}

impl Drop for BodyHold {
    fn drop(&mut self) {
        self.stream.release(self.settles);
    }
}

/// Reads a streamed body in order from byte 0.
pub(crate) struct BodyReader {
    hold: BodyHold,
    index: usize,
    at: u64,
}

impl BodyReader {
    /// The next chunk in order, waiting while the body is still filling.
    pub(crate) async fn next_chunk(&mut self) -> NextChunk {
        self.hold
            .stream
            .next_chunk(&mut self.index, &mut self.at)
            .await
    }
}

/// The body a request carries.
#[derive(Clone)]
pub enum RequestBody {
    Whole(Bytes),
    Streamed(Arc<StreamedBody>),
}

/// One request upstream.
pub struct UpstreamRequest {
    pub url: Uri,
    pub method: Method,
    pub headers: HeaderMap,
    pub body: RequestBody,
}

/// The client's side of one answer. Return `conn` to the pool with `finish` once the body ended.
pub struct UpstreamAnswer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Incoming,
    pub conn: ConnGuard,
    /// The tunnel a `101 Switching Protocols` answer hands over; `None` for every other status.
    pub upgrade: Option<hyper::upgrade::OnUpgrade>,
    /// The peer and connection kind this answer rode.
    pub trace: Trace,
    /// How many attempts the request took: 1, or 2 after the retry on a fresh socket.
    pub attempts: u8,
}

/// Set once the request's last byte was handed to the transport; also tells whether the body is
/// moving while it goes out.
#[derive(Default)]
struct Handed {
    flag: std::sync::atomic::AtomicBool,
    notify: Notify,
    /// A permit is stored each time the transport takes a body chunk.
    moved: Notify,
    /// The transport asked for the next chunk and the client has none ready: the body waits on
    /// the client, not on the upstream.
    starved: std::sync::atomic::AtomicBool,
}

impl Handed {
    fn took_chunk(&self) {
        self.starved
            .store(false, std::sync::atomic::Ordering::Release);
        self.moved.notify_one();
    }

    fn wait_for_chunk(&self) {
        self.starved
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn is_starved(&self) -> bool {
        self.starved.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits until the transport takes a chunk after the last wait.
    async fn chunk_taken(&self) {
        self.moved.notified().await;
    }

    fn mark(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::Release);
        self.notify.notify_waiters();
    }

    fn is_marked(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Waits for `mark`, missing no wake that ran before the wait registered.
    async fn wait(&self) {
        if self.flag.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let mut notified = std::pin::pin!(self.notify.notified());
        notified.as_mut().enable();
        if self.flag.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// The error a body reports when its source stopped short.
#[derive(Debug)]
struct BodyDropped;

impl fmt::Display for BodyDropped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the body source stopped short")
    }
}

impl StdError for BodyDropped {}

/// The wire form of either request body: a pump feeds chunks in, and handing the last one out is
/// observable.
struct AttemptBody {
    rx: mpsc::Receiver<Result<Bytes, BodyDropped>>,
    sent: u64,
    total: u64,
    handed: Arc<Handed>,
}

impl Body for AttemptBody {
    type Data = Bytes;
    type Error = BodyDropped;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.sent += chunk.len() as u64;
                this.handed.took_chunk();
                if this.sent >= this.total {
                    this.handed.mark();
                }
                Poll::Ready(Some(Ok(Frame::data(chunk))))
            }
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            // A pump that ends short was stopped: an error makes HTTP/2 reset the stream, where
            // a clean end would send END_STREAM on a short body.
            Poll::Ready(None) if this.sent < this.total => Poll::Ready(Some(Err(BodyDropped))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                this.handed.wait_for_chunk();
                Poll::Pending
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        let mut hint = SizeHint::default();
        hint.set_exact(self.total);
        hint
    }
}

/// A dialled socket, plain or TLS.
trait UpstreamIo: AsyncRead + AsyncWrite + Send + Unpin {}

impl UpstreamIo for TcpStream {}

impl UpstreamIo for TlsStream<TcpStream> {}

/// A socket that adds the length of every read to `read`, so an attempt can tell whether a byte
/// of an answer came back before the socket failed. With `first_read`, the socket's first bytes
/// wake whoever waits on it: the HTTP/2 handshake waits there for the upstream's SETTINGS.
struct CountedIo<T> {
    io: T,
    read: Arc<AtomicU64>,
    first_read: Option<Arc<Notify>>,
}

impl<T: AsyncRead + Unpin> AsyncRead for CountedIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.io).poll_read(cx, buf);
        let got = buf.filled().len().saturating_sub(before);
        if got > 0 {
            let before = this.read.fetch_add(got as u64, Ordering::Relaxed);
            if before == 0
                && let Some(first) = &this.first_read
            {
                first.notify_one();
            }
        }
        polled
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for CountedIo<T> {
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

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

/// How a socket was dialled: the peer and the time each dial phase took.
#[derive(Debug, Clone, Copy, Default)]
struct Dial {
    peer: Option<SocketAddr>,
    dns_ms: Option<u64>,
    connect_ms: Option<u64>,
    tls_ms: Option<u64>,
}

impl Dial {
    /// The trace of an attempt on this socket that stands in `phase`; a pooled socket reports
    /// its peer and no dial times.
    fn trace(&self, reused: bool, phase: Phase) -> Trace {
        if reused {
            return Trace {
                phase,
                peer: self.peer,
                conn: Conn::Reused,
                dns_ms: None,
                connect_ms: None,
                tls_ms: None,
                stalled: None,
                target: None,
            };
        }
        Trace {
            phase,
            peer: self.peer,
            conn: Conn::Fresh,
            dns_ms: self.dns_ms,
            connect_ms: self.connect_ms,
            tls_ms: self.tls_ms,
            stalled: None,
            target: None,
        }
    }
}

/// The request side of a connection: one request at a time on HTTP/1.1, a stream per request on
/// a shared HTTP/2 connection.
enum Sender {
    Http1(http1::SendRequest<AttemptBody>),
    Http2(http2::SendRequest<AttemptBody>),
}

impl Sender {
    fn is_ready(&self) -> bool {
        match self {
            Sender::Http1(sender) => sender.is_ready(),
            Sender::Http2(sender) => sender.is_ready(),
        }
    }

    /// Waits until the connection task can carry a request; an error means it closed.
    async fn ready(&mut self) -> Result<(), HyperError> {
        match self {
            Sender::Http1(sender) => sender.ready().await,
            Sender::Http2(sender) => sender.ready().await,
        }
    }

    /// Whether other requests ride the same connection at the same time.
    fn is_shared(&self) -> bool {
        matches!(self, Sender::Http2(_))
    }

    /// Sends one request. On HTTP/2 a failure says whether the request never reached the
    /// connection: it closed or went away before it took the request.
    async fn send_request(
        &mut self,
        request: Request<AttemptBody>,
    ) -> Result<Response<Incoming>, SendFailure> {
        match self {
            Sender::Http1(sender) => {
                sender
                    .send_request(request)
                    .await
                    .map_err(|error| SendFailure {
                        error,
                        unsent: false,
                    })
            }
            Sender::Http2(sender) => {
                sender
                    .try_send_request(request)
                    .await
                    .map_err(|mut failed| SendFailure {
                        unsent: failed.take_message().is_some(),
                        error: failed.into_error(),
                    })
            }
        }
    }
}

/// A send that failed, and whether the request never left for the connection.
struct SendFailure {
    error: HyperError,
    unsent: bool,
}

/// A connected socket's sender, the task that drives it, its pool permit and how it was dialled.
struct Live {
    sender: Sender,
    /// Ends the connection's task; a failed HTTP/1.1 attempt aborts it so the socket closes at
    /// once. A shared HTTP/2 connection's task is never aborted by one stream.
    task: tokio::task::AbortHandle,
    /// One permit per connection: every stream of a shared connection holds the same one.
    permit: Arc<OwnedSemaphorePermit>,
    dial: Dial,
    /// Every byte the socket has read, across all the requests it carried.
    read: Arc<AtomicU64>,
    /// The open-stream count this request holds on a shared connection; `None` on HTTP/1.1.
    stream: Option<StreamSlot>,
}

/// The streams open on a shared connection and when its last stream ended.
struct Streams {
    open: AtomicUsize,
    last_end: Mutex<Instant>,
}

impl Streams {
    fn new() -> Arc<Streams> {
        Arc::new(Streams {
            open: AtomicUsize::new(0),
            last_end: Mutex::new(Instant::now()),
        })
    }

    /// No stream is open and none ended within `ttl`: a long answer keeps its connection fresh
    /// until it ends.
    fn idle_past(&self, ttl: Duration) -> bool {
        self.open.load(Ordering::Relaxed) == 0
            && self
                .last_end
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .elapsed()
                > ttl
    }
}

/// One open stream of a shared connection: it counts while it lives, and its end marks the
/// connection used.
struct StreamSlot(Arc<Streams>);

impl StreamSlot {
    fn open(streams: &Arc<Streams>) -> StreamSlot {
        streams.open.fetch_add(1, Ordering::Relaxed);
        StreamSlot(Arc::clone(streams))
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        *self
            .0
            .last_end
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
        self.0.open.fetch_sub(1, Ordering::Relaxed);
    }
}

struct IdleConn {
    live: Live,
    returned_at: Instant,
}

/// An HTTP/2 connection that stays in the pool while it is ready; each request rides a clone of
/// its sender as one stream.
struct SharedConn {
    sender: http2::SendRequest<AttemptBody>,
    task: tokio::task::AbortHandle,
    permit: Arc<OwnedSemaphorePermit>,
    dial: Dial,
    read: Arc<AtomicU64>,
    /// The streams open on it now; with none open past the idle time it leaves the pool.
    streams: Arc<Streams>,
}

impl SharedConn {
    fn has_room(&self) -> bool {
        self.streams.open.load(Ordering::Relaxed) < MAX_STREAMS_PER_CONN
    }

    fn stream(&mut self) -> Live {
        Live {
            sender: Sender::Http2(self.sender.clone()),
            task: self.task.clone(),
            permit: Arc::clone(&self.permit),
            dial: self.dial,
            read: Arc::clone(&self.read),
            stream: Some(StreamSlot::open(&self.streams)),
        }
    }
}

/// A dial that failed: the error and where the attempt stood.
struct DialError {
    error: io::Error,
    trace: Trace,
}

struct HostPool {
    idle: Vec<IdleConn>,
    /// The host's HTTP/2 connections; one, unless one stopped being ready or filled up and
    /// another was dialled.
    shared: Vec<SharedConn>,
    permits: Arc<Semaphore>,
    /// Set while a pre-dial for this host is running.
    warming: bool,
    /// Set while one request dials an HTTP/2-offering connection; the requests that arrive
    /// meanwhile wait for its end and ride its connection, so a burst dials once.
    dialing: Option<watch::Receiver<()>>,
    /// The host answered an HTTP/2 offer with HTTP/1.1: its dials run side by side, unled.
    http1_only: bool,
}

impl HostPool {
    fn new() -> HostPool {
        HostPool {
            idle: Vec::new(),
            shared: Vec::new(),
            permits: Arc::new(Semaphore::new(MAX_CONNS_PER_HOST)),
            warming: false,
            dialing: None,
            http1_only: false,
        }
    }
}

/// Clears a host's `warming` flag when a pre-dial ends, on every path.
struct WarmingGuard<'a> {
    pool: &'a Mutex<HashMap<String, HostPool>>,
    key: &'a str,
}

impl Drop for WarmingGuard<'_> {
    fn drop(&mut self) {
        if let Some(host) = lock_pools(self.pool).get_mut(self.key) {
            host.warming = false;
        }
    }
}

/// What the pool offers an attempt: a connection to ride, the end of another request's dial to
/// wait for, the lead of the host's next dial, or a dial of its own.
enum Claim {
    Ride(Live),
    Wait(watch::Receiver<()>),
    Lead(DialLead),
    Dial,
}

/// The lead of an HTTP/2-offering dial: dropping it, whatever the dial's outcome, wakes every
/// request waiting on it.
struct DialLead {
    pool: Arc<Mutex<HashMap<String, HostPool>>>,
    key: String,
    _done: watch::Sender<()>,
}

impl Drop for DialLead {
    fn drop(&mut self) {
        if let Some(host) = lock_pools(&self.pool).get_mut(&self.key) {
            host.dialing = None;
        }
    }
}

fn lock_pools(
    pools: &Mutex<HashMap<String, HostPool>>,
) -> MutexGuard<'_, HashMap<String, HostPool>> {
    pools.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns a connection to its host pool, dropping every host's idle connections past `ttl` and
/// the oldest ones beyond the limits.
fn push_idle(
    pools: &mut HashMap<String, HostPool>,
    key: String,
    conn: IdleConn,
    ttl: Duration,
    cap: usize,
) {
    for pool in pools.values_mut() {
        pool.idle.retain(|idle| idle.returned_at.elapsed() <= ttl);
        pool.shared.retain(|conn| !conn.streams.idle_past(ttl));
    }
    let host = pools.entry(key).or_insert_with(HostPool::new);
    host.idle.push(conn);
    while host.idle.len() > cap {
        host.idle.remove(0);
    }
    while idle_total(pools) > MAX_IDLE_TOTAL {
        let oldest = pools
            .iter()
            .filter(|(_, host)| !host.idle.is_empty())
            .min_by_key(|(_, host)| host.idle[0].returned_at)
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else {
            break;
        };
        if let Some(host) = pools.get_mut(&oldest) {
            host.idle.remove(0);
        }
    }
}

fn idle_total(pools: &HashMap<String, HostPool>) -> usize {
    pools.values().map(|host| host.idle.len()).sum()
}

/// The pool key of a target: `<scheme>|<authority>|<route>`, the route the proxy's `host:port`
/// or `direct`, so connections through different proxies never mix.
fn pool_key(url: &Uri, proxy: Option<&ProxyTarget>) -> Option<String> {
    let scheme = url.scheme_str()?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = url.authority()?;
    Some(match proxy {
        Some(proxy) => format!("{scheme}|{authority}|{}:{}", proxy.host, proxy.port),
        None => format!("{scheme}|{authority}|direct"),
    })
}

/// The `<scheme>|<authority>|` prefix every pool key of the target's host starts with.
fn origin_prefix(url: &Uri) -> Option<String> {
    let key = pool_key(url, None)?;
    let route = key.rfind('|')?;
    Some(key[..=route].to_owned())
}

/// The target's `(host, port, is_tls)`; `http` and `https` only, with the default ports.
fn target_parts(url: &Uri) -> Option<(&str, u16, bool)> {
    match url.scheme_str()? {
        "http" => Some((url.host()?, url.port_u16().unwrap_or(80), false)),
        "https" => Some((url.host()?, url.port_u16().unwrap_or(443), true)),
        _ => None,
    }
}

/// The request line's origin form: the path and query of the target URL.
fn origin_form(url: &Uri) -> Result<Uri, FailureCode> {
    let path_and_query = url.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    Uri::try_from(path_and_query.to_owned()).map_err(|_| FailureCode::EUpstream)
}

/// The proxy a request rides: the proxy's own address, plus the credentials the variable carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTarget {
    /// The proxy's host, brackets stripped.
    pub host: String,
    pub port: u16,
    /// The percent-decoded user and password.
    pub user: Option<(String, String)>,
}

/// Reads one variable by its two spellings, the lowercase one first; the value is trimmed and an
/// empty one counts as unset.
fn env_value<'a>(env: &'a Env, [lower, upper]: [&str; 2]) -> Option<&'a str> {
    [lower, upper].into_iter().find_map(|key| {
        env.get(key)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

/// True when the host is this machine: `localhost`, `::1`, or a literal address inside
/// `127.0.0.0/8`. A name that merely starts with `127.` is not.
pub fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare == "localhost" || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// True when `NO_PROXY` exempts `host:port`. Entries split on commas and whitespace; `*` exempts
/// everything; an entry with a port applies to that port only; bare entries match the host or a
/// domain suffix (`corp`, `.corp`, `*.corp`); an IPv6 literal entry matches that literal and a
/// CIDR entry matches a literal IP target inside it.
pub fn no_proxy(host: &str, port: u16, env: &Env) -> bool {
    let Some(list) = env_value(env, ["no_proxy", "NO_PROXY"]) else {
        return false;
    };
    for entry in list
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|entry| !entry.is_empty())
    {
        if entry == "*" {
            return true;
        }
        if ipv6_entry_matches(entry, host, port) || cidr_entry_matches(entry, host) {
            return true;
        }
        let (name, only) = match entry.split_once(':') {
            Some((name, rest)) => (
                name,
                // The port is the entry's second segment; anything after another colon is not
                // part of it.
                Some(rest.split_once(':').map_or(rest, |(second, _)| second)),
            ),
            None => (entry, None),
        };
        if only.is_some_and(|only| only.parse::<u16>() != Ok(port)) {
            continue;
        }
        let starless = name.strip_prefix("*.").unwrap_or(name);
        let exempt = starless.strip_prefix('.').unwrap_or(starless);
        if host.eq_ignore_ascii_case(exempt) || is_subdomain_of(host, exempt) {
            return true;
        }
    }
    false
}

/// True when `host` ends in `.` followed by `domain`, ignoring ASCII case.
fn is_subdomain_of(host: &str, domain: &str) -> bool {
    let Some(cut) = host.len().checked_sub(domain.len()) else {
        return false;
    };
    cut > 0
        && host.as_bytes()[cut - 1] == b'.'
        && host
            .get(cut..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(domain))
}

/// The host text and port scope of an entry that is an IPv6 literal: bare (`::1`) or bracketed
/// with an optional port (`[::1]`, `[::1]:443`).
fn ipv6_entry(entry: &str) -> Option<(&str, Option<&str>)> {
    if let Some(inner) = entry.strip_prefix('[') {
        let (host, rest) = inner.split_once(']')?;
        return Some((host, rest.strip_prefix(':')));
    }
    entry.parse::<Ipv6Addr>().ok().map(|_| (entry, None))
}

fn ipv6_entry_matches(entry: &str, host: &str, port: u16) -> bool {
    let Some((entry_host, only)) = ipv6_entry(entry) else {
        return false;
    };
    only.is_none_or(|only| only.parse::<u16>() == Ok(port)) && host.eq_ignore_ascii_case(entry_host)
}

/// A CIDR entry (`10.0.0.0/8`, `2001:db8::/32`) matches a target that is a literal IP inside the
/// range; a target that is not an IP literal never matches.
fn cidr_entry_matches(entry: &str, host: &str) -> bool {
    let Some((addr_text, len_text)) = entry.split_once('/') else {
        return false;
    };
    let Ok(target) = host.parse::<IpAddr>() else {
        return false;
    };
    let (Ok(entry), Ok(len)) = (addr_text.parse::<IpAddr>(), len_text.parse::<u8>()) else {
        return false;
    };
    cidr_contains(entry, len, target)
}

/// Byte comparison of the range's prefix: the whole bytes first, then the bits of the partial
/// byte under a mask.
fn cidr_contains(entry: IpAddr, len: u8, ip: IpAddr) -> bool {
    match (entry, ip) {
        (IpAddr::V4(entry), IpAddr::V4(ip)) => {
            cidr_contains_bytes(&entry.octets(), len, 32, &ip.octets())
        }
        (IpAddr::V6(entry), IpAddr::V6(ip)) => {
            cidr_contains_bytes(&entry.octets(), len, 128, &ip.octets())
        }
        _ => false,
    }
}

fn cidr_contains_bytes(entry: &[u8], len: u8, width: u8, ip: &[u8]) -> bool {
    if len > width {
        return false;
    }
    let whole = (len / 8) as usize;
    let rest = len % 8;
    entry[..whole] == ip[..whole]
        && (rest == 0 || entry[whole] & !(u8::MAX >> rest) == ip[whole] & !(u8::MAX >> rest))
}

/// The proxy a request to `target` rides: `HTTPS_PROXY` for an `https` target, `HTTP_PROXY`
/// otherwise, `ALL_PROXY` when the specific one is unset. `NO_PROXY` stops it, and a value naming
/// huddle-router is dropped — routing the router's own upstream through the router is a loop. A
/// value that does not parse is no proxy, never an error.
pub fn proxy_for(target: &Uri, env: &Env) -> Option<ProxyTarget> {
    let scheme = target.scheme_str()?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = target.host()?;
    let port = target
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    if no_proxy(host, port, env) {
        return None;
    }
    let specific = if scheme == "https" {
        ["https_proxy", "HTTPS_PROXY"]
    } else {
        ["http_proxy", "HTTP_PROXY"]
    };
    let raw = env_value(env, specific).or_else(|| env_value(env, ["all_proxy", "ALL_PROXY"]))?;
    parse_proxy(raw).filter(|proxy| !names_huddle_router(proxy))
}

/// True when the proxy is huddle-router's canonical address.
fn names_huddle_router(proxy: &ProxyTarget) -> bool {
    is_loopback_host(&proxy.host) && proxy.port == DEFAULT_ROUTER_PORT
}

/// Parses one proxy value: `http://` added when it has no scheme, port 80 when the authority has
/// none, credentials split off and percent-decoded.
fn parse_proxy(raw: &str) -> Option<ProxyTarget> {
    let with_scheme;
    let text = if raw.contains("://") {
        raw
    } else {
        with_scheme = format!("http://{raw}");
        &with_scheme
    };
    let url: Uri = text.parse().ok()?;
    let authority = url.authority()?;
    let host = authority.host();
    if host.is_empty() {
        return None;
    }
    let user = authority.as_str().split_once('@').map(|(userinfo, _)| {
        let (user, pass) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        (percent_decode(user), percent_decode(pass))
    });
    Some(ProxyTarget {
        host: host
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host)
            .to_owned(),
        port: url.port_u16().unwrap_or(80),
        user,
    })
}

/// `%XX` becomes its byte; a sequence that is not two hex digits stays literal.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = if bytes[at] == b'%' {
            text.get(at + 1..at + 3)
        } else {
            None
        };
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// The largest CONNECT answer head read before the tunnel is given up on.
const CONNECT_HEAD_MAX: usize = 64 * 1024;

/// Opens a CONNECT tunnel to `host:port` through `proxy`: TCP to the proxy dialled like a direct
/// dial (DNS and each attempt inside their deadlines, the addresses raced), the CONNECT request
/// with Basic credentials when they are set, and the answer read one byte at a time up to its
/// `\r\n\r\n` terminator, so no byte of the carried traffic is consumed. The answer must
/// complete within `answer_deadline`; any status other than `200` is an error.
pub async fn dial_tunnel(
    proxy: &ProxyTarget,
    host: &str,
    port: u16,
    answer_deadline: Duration,
) -> io::Result<TcpStream> {
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut head = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((user, pass)) = &proxy.user {
        head.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            basic(user, pass)
        ));
    }
    head.push_str("\r\n");
    let addrs = dial::resolve(&proxy.host, proxy.port).await?;
    let (mut sock, _) = dial::race(
        dial::interleave(addrs),
        dial::STAGGER,
        dial::ATTEMPT_DEADLINE,
        |addr| async move { TcpStream::connect(addr).await },
    )
    .await
    .map_err(|failure| failure.error)?;
    sock.set_nodelay(true)?;
    let opened = tokio::time::timeout(answer_deadline, async {
        sock.write_all(head.as_bytes()).await?;
        let mut read: Vec<u8> = Vec::new();
        let mut byte = [0u8; 1];
        while !read.ends_with(b"\r\n\r\n") {
            if read.len() >= CONNECT_HEAD_MAX {
                return Err(io::Error::other("the proxy's CONNECT answer has no end"));
            }
            sock.read_exact(&mut byte).await?;
            read.push(byte[0]);
        }
        let answer = String::from_utf8_lossy(&read).into_owned();
        let status = answer
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| io::Error::other("the proxy's CONNECT answer has no status"))?;
        if status != 200 {
            return Err(io::Error::other(format!("proxy CONNECT answered {status}")));
        }
        Ok(sock)
    })
    .await;
    opened.map_err(|_| io::Error::new(ErrorKind::TimedOut, "the proxy never answered CONNECT"))?
}

/// The `Proxy-Authorization` credentials for `user:pass`: base64, standard alphabet with padding.
fn basic(user: &str, pass: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let data = format!("{user}:{pass}").into_bytes();
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bytes = [
            chunk[0],
            chunk
                .first()
                .and_then(|_| chunk.get(1))
                .copied()
                .unwrap_or(0),
            chunk
                .first()
                .and_then(|_| chunk.get(2))
                .copied()
                .unwrap_or(0),
        ];
        let n = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// The upstream client's settings.
pub struct UpstreamConfig {
    pub env: Env,
    pub roots: RootCertStore,
    pub idle: Duration,
}

/// Reads the trust roots for upstream TLS. It blocks, so the client calls it on a blocking
/// thread; an error names why no usable root came back.
pub type RootsSource = Arc<dyn Fn() -> Result<RootCertStore, String> + Send + Sync>;

/// Why no trust roots were available: an upstream request that meets it fails as `ECERT`.
#[derive(Debug)]
struct TrustStoreError(String);

impl fmt::Display for TrustStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for TrustStoreError {}

/// `source` with every failed read written to `log` once, as one `huddle-router:` line.
pub fn log_failures(source: RootsSource, log: Arc<dyn Fn(String) + Send + Sync>) -> RootsSource {
    Arc::new(move || {
        let read = source();
        if let Err(why) = &read {
            log(format!("huddle-router: {why}"));
        }
        read
    })
}

/// The two TLS client configs over the same roots: one offers `h2` and `http/1.1` by ALPN, the
/// other `http/1.1` only.
struct Connectors {
    http2: TlsConnector,
    http1: TlsConnector,
}

/// The TLS client configs: ready at build, or read from a [`RootsSource`] by the first TLS dial.
struct TlsSlot {
    connector: OnceCell<Connectors>,
    source: Option<RootsSource>,
}

impl TlsSlot {
    fn ready(roots: RootCertStore) -> TlsSlot {
        TlsSlot {
            connector: OnceCell::new_with(tls_connector(roots)),
            source: None,
        }
    }

    fn lazy(source: RootsSource) -> TlsSlot {
        TlsSlot {
            connector: OnceCell::new(),
            source: Some(source),
        }
    }

    /// The connector. The first call reads the roots once, off the async threads, while the
    /// calls that arrive meanwhile wait for that read. A failed read is returned to every call
    /// waiting on it, fails that request as `ECERT`, and is not kept: the next call reads again.
    /// A `tls_connector` that yields nothing fails the request as an upstream error and is
    /// not a trust-store failure.
    async fn get(&self) -> io::Result<&Connectors> {
        let Some(source) = &self.source else {
            return self
                .connector
                .get()
                .ok_or_else(|| io::Error::other("the TLS client config is unavailable"));
        };
        self.connector
            .get_or_try_init(|| async {
                let source = Arc::clone(source);
                let roots = tokio::task::spawn_blocking(move || source())
                    .await
                    .map_err(io::Error::other)?
                    .map_err(|why| io::Error::other(TrustStoreError(why)))?;
                tls_connector(roots)
                    .ok_or_else(|| io::Error::other("the TLS client config is unavailable"))
            })
            .await
    }
}

/// Turns a host and a port into the addresses to dial.
pub type Resolver =
    Arc<dyn Fn(String, u16) -> BoxFuture<io::Result<Vec<SocketAddr>>> + Send + Sync>;

fn system_resolver() -> Resolver {
    Arc::new(|host, port| Box::pin(async move { dial::resolve(&host, port).await }))
}

/// How a pre-dial ended.
#[derive(Debug)]
pub enum WarmEnd {
    /// The connection is idle in the pool.
    Pooled,
    /// Nothing was dialed, or the dial failed in a way the first request reports itself.
    Skipped,
    /// The TLS handshake hit its deadline; the socket is closed and the trace says where.
    GaveUp(Trace),
}

/// The keep-alive upstream client: one pool per client, one socket per in-flight request.
pub struct UpstreamClient {
    env: Env,
    tls: TlsSlot,
    idle: Duration,
    idle_ttl: Duration,
    api_origin: Option<String>,
    /// Whether the API host is offered HTTP/2.
    http2: bool,
    pool: Arc<Mutex<HashMap<String, HostPool>>>,
    resolver: Resolver,
    tls_deadline: Duration,
    proxy_answer: Duration,
    h2: H2Timing,
}

/// The HTTP/2 keep-alive ping interval and timeout, and the handshake deadline.
#[derive(Debug, Clone, Copy)]
struct H2Timing {
    keep_alive_interval: Duration,
    keep_alive_timeout: Duration,
    handshake_deadline: Duration,
}

impl H2Timing {
    const DEFAULT: H2Timing = H2Timing {
        keep_alive_interval: H2_KEEP_ALIVE_INTERVAL,
        keep_alive_timeout: H2_KEEP_ALIVE_TIMEOUT,
        handshake_deadline: H2_HANDSHAKE_DEADLINE,
    };
}

impl UpstreamClient {
    pub fn new(cfg: UpstreamConfig) -> UpstreamClient {
        UpstreamClient {
            env: cfg.env,
            tls: TlsSlot::ready(cfg.roots),
            idle: cfg.idle,
            idle_ttl: IDLE_CONN_TTL,
            api_origin: None,
            http2: true,
            pool: Arc::new(Mutex::new(HashMap::new())),
            resolver: system_resolver(),
            tls_deadline: dial::TLS_DEADLINE,
            proxy_answer: dial::CONNECT_ANSWER_DEADLINE,
            h2: H2Timing::DEFAULT,
        }
    }

    /// A client whose trust roots come from `roots`, read when the first TLS connection needs
    /// them: an idle client never reads them.
    pub fn lazy(env: Env, idle: Duration, roots: RootsSource) -> UpstreamClient {
        UpstreamClient {
            env,
            tls: TlsSlot::lazy(roots),
            idle,
            idle_ttl: IDLE_CONN_TTL,
            api_origin: None,
            http2: true,
            pool: Arc::new(Mutex::new(HashMap::new())),
            resolver: system_resolver(),
            tls_deadline: dial::TLS_DEADLINE,
            proxy_answer: dial::CONNECT_ANSWER_DEADLINE,
            h2: H2Timing::DEFAULT,
        }
    }

    /// The same client with the host of `target` as its API host.
    pub fn with_api_host(mut self, target: &Uri) -> UpstreamClient {
        self.api_origin = origin_prefix(target);
        self
    }

    /// The same client offering HTTP/2 to the API host when `on`, HTTP/1.1 only when not.
    pub fn with_http2(mut self, on: bool) -> UpstreamClient {
        self.http2 = on;
        self
    }

    /// Whether the host `key` names is the API host.
    fn is_api(&self, key: &str) -> bool {
        self.api_origin
            .as_ref()
            .is_some_and(|origin| key.starts_with(origin.as_str()))
    }

    /// How many idle sockets the pool keeps for the host `key` names.
    fn idle_cap(&self, key: &str) -> usize {
        if self.is_api(key) {
            API_IDLE_PER_HOST
        } else {
            MAX_IDLE_PER_HOST
        }
    }

    /// The same client giving each TLS handshake `deadline`.
    pub fn with_tls_deadline(mut self, deadline: Duration) -> UpstreamClient {
        self.tls_deadline = deadline;
        self
    }

    /// The same client giving an upstream proxy `deadline` to answer CONNECT.
    pub fn with_proxy_answer_deadline(mut self, deadline: Duration) -> UpstreamClient {
        self.proxy_answer = deadline;
        self
    }

    /// The same client pinging each HTTP/2 connection after `interval` without a read, and
    /// closing it when no answer comes within `timeout`.
    pub fn with_h2_keep_alive(mut self, interval: Duration, timeout: Duration) -> UpstreamClient {
        self.h2.keep_alive_interval = interval;
        self.h2.keep_alive_timeout = timeout;
        self
    }

    /// The same client giving each HTTP/2 connection handshake `deadline`.
    pub fn with_h2_handshake_deadline(mut self, deadline: Duration) -> UpstreamClient {
        self.h2.handshake_deadline = deadline;
        self
    }

    /// The same client resolving host names through `resolver`.
    pub fn with_resolver(mut self, resolver: Resolver) -> UpstreamClient {
        self.resolver = resolver;
        self
    }

    /// Sends one request upstream: one attempt, then one retry when the body still replays from
    /// byte 0 and either a reused socket died before the whole body was handed over and before
    /// any answer byte (on a fresh, unpooled connection), or the upstream never processed the
    /// HTTP/2 stream (through the pool, without the connection that failed it).
    pub async fn send(&self, req: UpstreamRequest) -> Result<UpstreamAnswer, Failure> {
        let first = match self.attempt(&req, false).await {
            Ok(answer) => return Ok(answer),
            Err(first) => first,
        };
        // The client stopped short: the body will never be whole, so the failure is final.
        if let RequestBody::Streamed(body) = &req.body
            && body.client_failed()
        {
            return Err(Failure {
                code: FailureCode::ECanceled,
                client_closed: true,
                trace: first.trace,
                stale_full_send: false,
            });
        }
        if retryable(&first) {
            // An HTTP/2 stream the upstream never processed retries through the pool, so a burst
            // of them leads or waits on one new dial; a stale HTTP/1.1 socket retries on a fresh,
            // unpooled one.
            let fresh = !first.unprocessed;
            return self
                .attempt(&req, fresh)
                .await
                .map(|mut answer| {
                    answer.attempts = 2;
                    answer
                })
                .map_err(Failure::from);
        }
        Err(Failure::from(first))
    }

    /// One attempt on one connection: pooled when an idle socket is usable, else a fresh dial. A
    /// fresh retry dials a socket the pool never receives. Every failure carries its errno-style
    /// code plus the retry verdict.
    async fn attempt(
        &self,
        req: &UpstreamRequest,
        fresh: bool,
    ) -> Result<UpstreamAnswer, AttemptFailure> {
        let proxy = proxy_for(&req.url, &self.env);
        let Some(mut key) = pool_key(&req.url, proxy.as_ref()) else {
            return Err(dial_failure(FailureCode::EUpstream));
        };
        let mut offer_http2 = self.http2 && self.is_api(&key);
        // A WebSocket cannot ride HTTP/2: an upgrade dials HTTP/1.1, in a pool of its own.
        if offer_http2 && req.headers.contains_key(UPGRADE) {
            offer_http2 = false;
            key.push_str("|h1");
        }
        if fresh {
            let live = self
                .fresh(&key, &req.url, proxy.as_ref(), offer_http2)
                .await?;
            return self.drive(live, false, false, &key, req).await;
        }
        let mut claim = self.claim(&key, offer_http2);
        if let Claim::Wait(mut done) = claim {
            // Ends when the leading dial does, whatever its outcome.
            let _ = done.changed().await;
            claim = self.claim(&key, false);
        }
        match claim {
            Claim::Ride(live) => self.drive(live, true, true, &key, req).await,
            Claim::Lead(lead) => {
                let mut live = self.fresh(&key, &req.url, proxy.as_ref(), true).await?;
                // Shared before its task first runs, the connection would read as not ready to
                // the waiters and be discarded; a closed one is left to fail this request alone.
                if live.sender.ready().await.is_ok() {
                    self.share(&key, &mut live);
                }
                drop(lead);
                self.drive(live, false, true, &key, req).await
            }
            Claim::Wait(_) | Claim::Dial => {
                let live = self
                    .fresh(&key, &req.url, proxy.as_ref(), offer_http2)
                    .await?;
                self.drive(live, false, true, &key, req).await
            }
        }
    }

    /// A stream of a ready HTTP/2 connection with room, else the most recently returned idle socket that
    /// is within its idle time and ready; a connection the upstream closed reads as not ready
    /// and is discarded here, without a byte sent. With nothing to ride and `lead` set, the first
    /// request leads the host's dial and the rest wait for it.
    fn claim(&self, key: &str, lead: bool) -> Claim {
        let mut pools = lock_pools(&self.pool);
        let host = match pools.get_mut(key) {
            Some(host) => host,
            None if !lead => return Claim::Dial,
            None => pools.entry(key.to_owned()).or_insert_with(HostPool::new),
        };
        host.shared
            .retain(|conn| !conn.streams.idle_past(self.idle_ttl) && conn.sender.is_ready());
        if let Some(conn) = host.shared.iter_mut().find(|conn| conn.has_room()) {
            return Claim::Ride(conn.stream());
        }
        while let Some(conn) = host.idle.pop() {
            if conn.returned_at.elapsed() <= self.idle_ttl && conn.live.sender.is_ready() {
                return Claim::Ride(conn.live);
            }
        }
        if !lead || host.http1_only {
            return Claim::Dial;
        }
        if let Some(done) = &host.dialing {
            return Claim::Wait(done.clone());
        }
        let (done, waiting) = watch::channel(());
        host.dialing = Some(waiting);
        Claim::Lead(DialLead {
            pool: Arc::clone(&self.pool),
            key: key.to_owned(),
            _done: done,
        })
    }

    /// Puts a led dial's HTTP/2 connection in the pool for the requests that follow, its first
    /// stream counted; an HTTP/1.1 answer marks the host so its later dials run unled.
    fn share(&self, key: &str, live: &mut Live) {
        let mut pools = lock_pools(&self.pool);
        let host = pools.entry(key.to_owned()).or_insert_with(HostPool::new);
        match &live.sender {
            Sender::Http2(sender) => {
                let streams = Streams::new();
                live.stream = Some(StreamSlot::open(&streams));
                host.shared.push(SharedConn {
                    sender: sender.clone(),
                    task: live.task.clone(),
                    permit: Arc::clone(&live.permit),
                    dial: live.dial,
                    read: Arc::clone(&live.read),
                    streams,
                });
            }
            Sender::Http1(_) => host.http1_only = true,
        }
    }

    /// Takes the shared connection whose task is `task` out of the pool: it refused a stream or
    /// is going away, so the next request on the host dials instead of riding it.
    fn evict_shared(&self, key: &str, task: tokio::task::Id) {
        if let Some(host) = lock_pools(&self.pool).get_mut(key) {
            host.shared.retain(|conn| conn.task.id() != task);
        }
    }

    /// The client's silence budget: the answer side applies the same budget after the head,
    /// reset on every chunk.
    pub fn idle(&self) -> Duration {
        self.idle
    }

    /// The idle sockets a request to `url` would ride, dropping the ones that read as expired or
    /// not ready, so a count of one is a socket the next send reuses and a count of zero is a
    /// dial.
    pub fn idle_sockets(&self, url: &Uri) -> usize {
        let Some(key) = pool_key(url, proxy_for(url, &self.env).as_ref()) else {
            return 0;
        };
        let mut pools = lock_pools(&self.pool);
        let Some(host) = pools.get_mut(&key) else {
            return 0;
        };
        host.idle.retain(|conn| {
            conn.returned_at.elapsed() <= self.idle_ttl && conn.live.sender.is_ready()
        });
        host.shared
            .retain(|conn| !conn.streams.idle_past(self.idle_ttl) && conn.sender.is_ready());
        host.idle.len() + host.shared.len()
    }

    /// Dials one connection to `url`'s host and pools it once its connection task is ready to
    /// carry a request, unless the host already has an idle or shared connection, another
    /// pre-dial is running or a request leads a dial. An HTTP/2-offering pre-dial leads the
    /// host's dial, so the requests that arrive meanwhile ride its connection. A dial error is
    /// dropped, except a handshake that hit its deadline, which the caller hears of: the first
    /// real request dials again and reports any other failure with its trace.
    pub async fn warm(&self, url: &Uri) -> WarmEnd {
        let proxy = proxy_for(url, &self.env);
        let Some(key) = pool_key(url, proxy.as_ref()) else {
            return WarmEnd::Skipped;
        };
        let mut offer_http2 = self.http2 && self.is_api(&key);
        // The pool check and the claim share one lock section, so two pre-dials never both see
        // an empty pool with no dial running.
        let _lead = {
            let mut pools = lock_pools(&self.pool);
            let host = pools.entry(key.clone()).or_insert_with(HostPool::new);
            host.idle.retain(|conn| {
                conn.returned_at.elapsed() <= self.idle_ttl && conn.live.sender.is_ready()
            });
            host.shared
                .retain(|conn| !conn.streams.idle_past(self.idle_ttl) && conn.sender.is_ready());
            if host.warming
                || host.dialing.is_some()
                || !host.idle.is_empty()
                || !host.shared.is_empty()
            {
                return WarmEnd::Skipped;
            }
            host.warming = true;
            offer_http2 &= !host.http1_only;
            offer_http2.then(|| {
                let (done, waiting) = watch::channel(());
                host.dialing = Some(waiting);
                DialLead {
                    pool: Arc::clone(&self.pool),
                    key: key.clone(),
                    _done: done,
                }
            })
        };
        let _warming = WarmingGuard {
            pool: &self.pool,
            key: &key,
        };
        let mut live = match self.fresh(&key, url, proxy.as_ref(), offer_http2).await {
            Ok(live) => live,
            Err(failed)
                if failed.code == FailureCode::ETimedOut && failed.trace.phase == Phase::Tls =>
            {
                return WarmEnd::GaveUp(failed.trace);
            }
            Err(_) => return WarmEnd::Skipped,
        };
        // A fresh sender reads as not ready until its connection task first runs; pooled
        // before then, the next look at the pool would discard it and dial again.
        if live.sender.ready().await.is_err() {
            return WarmEnd::Skipped;
        }
        if offer_http2 {
            self.share(&key, &mut live);
        }
        if matches!(live.sender, Sender::Http2(_)) {
            return WarmEnd::Pooled;
        }
        let mut pools = lock_pools(&self.pool);
        push_idle(
            &mut pools,
            key.clone(),
            IdleConn {
                live,
                returned_at: Instant::now(),
            },
            self.idle_ttl,
            self.idle_cap(&key),
        );
        WarmEnd::Pooled
    }

    /// Dials a new connection, holding a pool permit for the socket's whole life. With
    /// `offer_http2`, TLS offers `h2` and the connection speaks HTTP/2 when the upstream takes it.
    async fn fresh(
        &self,
        key: &str,
        url: &Uri,
        proxy: Option<&ProxyTarget>,
        offer_http2: bool,
    ) -> Result<Live, AttemptFailure> {
        let permits = {
            let mut pools = lock_pools(&self.pool);
            pools
                .entry(key.to_owned())
                .or_insert_with(HostPool::new)
                .permits
                .clone()
        };
        let permit = permits
            .acquire_owned()
            .await
            .map_err(|_| dial_failure(FailureCode::EUpstream))?;
        let Some((host, port, is_tls)) = target_parts(url) else {
            return Err(dial_failure(FailureCode::EUpstream));
        };
        let (io, dial, http2) = self
            .connect(proxy, host, port, is_tls, offer_http2)
            .await
            .map_err(|failed| AttemptFailure {
                code: classify_io(&failed.error),
                trace: failed.trace,
                ..dial_failure(FailureCode::EUpstream)
            })?;
        let read = Arc::new(AtomicU64::new(0));
        let first_read = http2.then(|| Arc::new(Notify::new()));
        let io = CountedIo {
            io,
            read: Arc::clone(&read),
            first_read: first_read.clone(),
        };
        let handshake_failed = |err: HyperError| AttemptFailure {
            trace: dial.trace(false, Phase::Send),
            ..dial_failure(classify(&err))
        };
        let (sender, task) = if let Some(first_read) = first_read {
            self.h2_handshake(io, &first_read, &dial).await?
        } else {
            let (sender, conn) = http1::handshake(TokioIo::new(io))
                .await
                .map_err(handshake_failed)?;
            let task = tokio::spawn(async move {
                let _ = conn.with_upgrades().await;
            });
            (Sender::Http1(sender), task.abort_handle())
        };
        Ok(Live {
            sender,
            task,
            permit: Arc::new(permit),
            dial,
            read,
            stream: None,
        })
    }

    /// The HTTP/2 handshake on a dialled socket, with the receive windows and keep-alive pings
    /// set: the client preface goes out, the connection task starts, and the upstream's first
    /// frame must arrive before the deadline, or the dial fails with `ETIMEDOUT` and the task
    /// ends.
    async fn h2_handshake(
        &self,
        io: CountedIo<Box<dyn UpstreamIo>>,
        first_read: &Notify,
        dial: &Dial,
    ) -> Result<(Sender, tokio::task::AbortHandle), AttemptFailure> {
        let timed_out = || AttemptFailure {
            trace: dial.trace(false, Phase::Send).toward(Target::Api),
            ..dial_failure(FailureCode::ETimedOut)
        };
        let deadline = tokio::time::Instant::now() + self.h2.handshake_deadline;
        let mut builder = http2::Builder::new(TokioExecutor::new());
        builder
            .timer(TokioTimer::new())
            .initial_stream_window_size(H2_STREAM_WINDOW)
            .initial_connection_window_size(H2_CONN_WINDOW)
            .keep_alive_interval(self.h2.keep_alive_interval)
            .keep_alive_timeout(self.h2.keep_alive_timeout)
            .keep_alive_while_idle(true);
        let (sender, conn) = tokio::time::timeout_at(deadline, builder.handshake(TokioIo::new(io)))
            .await
            .map_err(|_| timed_out())?
            .map_err(|err| AttemptFailure {
                trace: dial.trace(false, Phase::Send),
                ..dial_failure(classify(&err))
            })?;
        let task = tokio::spawn(async move {
            let _ = conn.await;
        });
        // Aborts the connection task on every way out but a settled handshake.
        let task = AttemptTask::new(task.abort_handle(), true);
        tokio::time::timeout_at(deadline, first_read.notified())
            .await
            .map_err(|_| timed_out())?;
        Ok((Sender::Http2(sender), task.release()))
    }

    /// Resolves the host, races its addresses and, for https, completes the TLS
    /// handshake, timing each phase. The flag says whether TLS settled on `h2`, which only an
    /// `offer_http2` dial can.
    async fn connect(
        &self,
        proxy: Option<&ProxyTarget>,
        host: &str,
        port: u16,
        is_tls: bool,
        offer_http2: bool,
    ) -> Result<(Box<dyn UpstreamIo>, Dial, bool), DialError> {
        let mut dial = Dial::default();
        let mut trace = Trace::default().at(Phase::Connect).toward(Target::Api);
        let tcp = match proxy {
            Some(proxy) => {
                let started = Instant::now();
                let tcp = dial_tunnel(proxy, host, port, self.proxy_answer)
                    .await
                    .map_err(|error| DialError { error, trace })?;
                dial.connect_ms = Some(elapsed_ms(started));
                tcp
            }
            None => {
                let (tcp, reached) = self.dial_tcp(host, port).await?;
                dial = reached;
                tcp
            }
        };
        trace = dial.trace(false, Phase::Tls).toward(Target::Api);
        if !is_tls {
            return Ok((Box::new(tcp), dial, false));
        }
        let connectors = self
            .tls
            .get()
            .await
            .map_err(|error| DialError { error, trace })?;
        let tls = if offer_http2 {
            &connectors.http2
        } else {
            &connectors.http1
        };
        let name = ServerName::try_from(host.to_owned()).map_err(|_| DialError {
            error: io::Error::new(
                ErrorKind::InvalidInput,
                "the upstream host is not a TLS name",
            ),
            trace,
        })?;
        let started = Instant::now();
        let stream = tokio::time::timeout(self.tls_deadline, tls.connect(name, tcp))
            .await
            .map_err(|_| DialError {
                error: io::Error::new(ErrorKind::TimedOut, "the TLS handshake timed out"),
                trace,
            })?
            .map_err(|error| DialError { error, trace })?;
        dial.tls_ms = Some(elapsed_ms(started));
        let http2 = stream.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
        Ok((Box::new(stream), dial, http2))
    }

    /// DNS, then the resolved addresses raced; the peer of a failure is the last address tried.
    async fn dial_tcp(&self, host: &str, port: u16) -> Result<(TcpStream, Dial), DialError> {
        let mut dial = Dial::default();
        let started = Instant::now();
        let addrs = (self.resolver)(host.to_owned(), port)
            .await
            .map_err(|error| DialError {
                error,
                trace: Trace::default().at(Phase::Dns).toward(Target::Api),
            })?;
        dial.dns_ms = Some(elapsed_ms(started));
        let started = Instant::now();
        let raced = dial::race(
            dial::interleave(addrs),
            dial::STAGGER,
            dial::ATTEMPT_DEADLINE,
            |addr| async move {
                let tcp = TcpStream::connect(addr).await?;
                tcp.set_nodelay(true)?;
                Ok(tcp)
            },
        )
        .await;
        match raced {
            Ok((tcp, peer)) => {
                dial.peer = Some(peer);
                dial.connect_ms = Some(elapsed_ms(started));
                Ok((tcp, dial))
            }
            Err(failure) => {
                dial.peer = failure.last;
                let phase = match failure.last {
                    Some(_) => Phase::Connect,
                    None => Phase::Dns,
                };
                Err(DialError {
                    error: failure.error,
                    trace: dial.trace(false, phase).toward(Target::Api),
                })
            }
        }
    }

    /// Sends one request on one connection and hands back the answer with its connection guard.
    /// A failure reports whether the body's last byte was handed over and whether the socket went
    /// away, so `send` can weigh a retry.
    async fn drive(
        &self,
        live: Live,
        reused: bool,
        poolable: bool,
        key: &str,
        req: &UpstreamRequest,
    ) -> Result<UpstreamAnswer, AttemptFailure> {
        let Live {
            sender,
            task,
            permit,
            dial,
            read,
            stream,
        } = live;
        // Bytes read before this attempt belong to the requests the socket carried earlier; on a
        // shared connection the other streams' bytes count too.
        let read_before = read.load(Ordering::Relaxed);
        let shared = sender.is_shared();
        // Any way out of this attempt but a healthy answer (an error, or the caller dropping the
        // future) ends an HTTP/1.1 connection's task. A shared connection carries other streams,
        // so one stream's end never ends it.
        let conn_task = task.id();
        let task = AttemptTask::new(task, !shared);
        let total = match &req.body {
            RequestBody::Whole(bytes) => bytes.len() as u64,
            RequestBody::Streamed(stream) => stream.len(),
        };
        // HTTP/2 carries the scheme and authority as pseudo-headers, so it takes the absolute URL.
        let target = if shared {
            req.url.clone()
        } else {
            origin_form(&req.url).map_err(dial_failure)?
        };
        let handed = Arc::new(Handed::default());
        let (frames, rx) = mpsc::channel(1);
        let wire = AttemptBody {
            rx,
            sent: 0,
            total,
            handed: Arc::clone(&handed),
        };
        if total == 0 {
            handed.mark();
        }
        let mut builder = Request::builder().method(req.method.clone()).uri(target);
        let wire_request = match builder.headers_mut() {
            Some(slot) => {
                *slot = req.headers.clone();
                if shared {
                    // `:authority` names the host on HTTP/2.
                    slot.remove(HOST);
                }
                builder
                    .body(wire)
                    .map_err(|_| dial_failure(FailureCode::EUpstream))?
            }
            // A builder that already failed on the method or the uri has no header slot.
            None => return Err(dial_failure(FailureCode::EUpstream)),
        };
        // The reader exists before the task does: an early answer cannot abandon the body
        // before the pump holds it.
        let source = pump_source(&req.body);
        let pumping = tokio::spawn(pump(source, frames));
        // A cancelled attempt aborts the pump with it.
        let pump_task = AttemptTask::new(pumping.abort_handle(), true);
        let mut sender = sender;
        let exchange = async {
            // The body goes out while the head may already arrive: an early head ends the wait.
            // The idle budget runs from the last chunk the transport took, and stands still
            // while the body waits on the client, whose own budget the filler keeps. A budget
            // that runs out with a chunk ready means the upstream stopped accepting the body.
            let mut head = std::pin::pin!(sender.send_request(wire_request));
            let mut silence = std::pin::pin!(tokio::time::sleep(self.idle));
            let first = loop {
                tokio::select! {
                    answer = &mut head => break Some(answer),
                    _ = handed.wait() => break None,
                    _ = handed.chunk_taken() => {
                        silence.as_mut().reset(tokio::time::Instant::now() + self.idle);
                    }
                    _ = &mut silence => {
                        if !handed.is_starved() {
                            return Err(upload_stall(&dial, reused));
                        }
                        silence.as_mut().reset(tokio::time::Instant::now() + self.idle);
                    }
                }
            };
            match first {
                Some(answer) => {
                    answer.map_err(|failed| hyper_failure(&failed, &dial, reused, &handed, shared))
                }
                // The last byte is out: the head's arrival ends a fresh idle budget.
                None => match tokio::time::timeout(self.idle, head.as_mut()).await {
                    Ok(Ok(answer)) => Ok(answer),
                    Ok(Err(failed)) => Err(hyper_failure(&failed, &dial, reused, &handed, shared)),
                    Err(_) => Err(timeout_failure(&dial, reused, &handed)),
                },
            }
        };
        let mut answer = match exchange.await {
            Ok(answer) => answer,
            Err(mut failure) => {
                // A pump left reading would take the first chunk past the prefix when it
                // arrives and drop the prefix under a retry: it ends before the body is weighed.
                pumping.abort();
                let _ = pumping.await;
                // A connection that failed an attempt never serves another, and a peer that
                // stopped reading would keep its task and socket until TCP gave up: `task`
                // aborts when it drops here.
                failure.replayable = replayable(&req.body);
                failure.answer_bytes = read.load(Ordering::Relaxed) > read_before;
                if failure.unprocessed {
                    self.evict_shared(key, conn_task);
                }
                return Err(failure);
            }
        };
        // An answered request leaves the pump to end with its body.
        pump_task.release();
        // A `101` answer hands the connection over: the tunnel is taken before the answer is
        // split, so the relay that follows owns both ends of it.
        let upgrade = if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
            Some(hyper::upgrade::on(&mut answer))
        } else {
            None
        };
        let (parts, body) = answer.into_parts();
        Ok(UpstreamAnswer {
            status: parts.status,
            headers: parts.headers,
            body,
            upgrade,
            trace: dial.trace(reused, Phase::Headers),
            attempts: 1,
            conn: ConnGuard {
                dial,
                read,
                sender: Some(sender),
                task: task.release(),
                pool: Arc::clone(&self.pool),
                idle_ttl: self.idle_ttl,
                idle_cap: self.idle_cap(key),
                key: key.to_owned(),
                permit: Some(permit),
                reused,
                poolable,
                _stream: stream,
            },
        })
    }
}

/// The connection task of one attempt: it aborts the task when it drops, unless `release` hands
/// the task on to the answer's connection guard.
struct AttemptTask {
    task: tokio::task::AbortHandle,
    armed: bool,
}

impl AttemptTask {
    /// `armed` says whether dropping it aborts the task.
    fn new(task: tokio::task::AbortHandle, armed: bool) -> AttemptTask {
        AttemptTask { task, armed }
    }

    fn release(mut self) -> tokio::task::AbortHandle {
        self.armed = false;
        self.task.clone()
    }
}

impl Drop for AttemptTask {
    fn drop(&mut self) {
        if self.armed {
            self.task.abort();
        }
    }
}

/// The client's side of an answer: the pooled connection waits in here until `finish` returns it.
pub struct ConnGuard {
    dial: Dial,
    read: Arc<AtomicU64>,
    sender: Option<Sender>,
    task: tokio::task::AbortHandle,
    pool: Arc<Mutex<HashMap<String, HostPool>>>,
    idle_ttl: Duration,
    idle_cap: usize,
    key: String,
    permit: Option<Arc<OwnedSemaphorePermit>>,
    /// Whether the request ran on a socket checked out of the pool.
    pub reused: bool,
    /// Whether `finish` returns the socket to the pool; a fresh retry socket never pools.
    poolable: bool,
    /// The stream this answer holds open on a shared connection, until the guard goes.
    _stream: Option<StreamSlot>,
}

impl ConnGuard {
    /// Returns the connection to the pool; call only after the body reached its end. A socket
    /// the upstream closed, and a fresh retry socket, never pool: their sender and permit drop,
    /// and their socket closes. A socket hyper has not marked ready yet still pools; the pool's
    /// readers discard it when it reads as not ready. An HTTP/2 stream returns nothing: its
    /// connection never left the pool.
    pub fn finish(self) {
        let ConnGuard {
            dial,
            read,
            sender,
            task,
            permit,
            pool,
            idle_ttl,
            idle_cap,
            key,
            poolable,
            ..
        } = self;
        let (Some(sender), Some(permit)) = (sender, permit) else {
            return;
        };
        if !poolable || sender.is_shared() {
            return;
        }
        let mut pools = lock_pools(&pool);
        push_idle(
            &mut pools,
            key,
            IdleConn {
                live: Live {
                    sender,
                    task,
                    permit,
                    dial,
                    read,
                    stream: None,
                },
                returned_at: Instant::now(),
            },
            idle_ttl,
            idle_cap,
        );
    }
}

/// What the pump reads: the whole bytes, or the reader of a streamed body.
enum PumpSource {
    Whole(Bytes),
    Streamed(BodyReader),
}

/// Takes the pump's source on the caller's task, so a streamed body is held before the pump runs.
fn pump_source(body: &RequestBody) -> PumpSource {
    match body {
        RequestBody::Whole(bytes) => PumpSource::Whole(bytes.clone()),
        RequestBody::Streamed(stream) => PumpSource::Streamed(stream.reader()),
    }
}

/// Feeds the wire body from the request body: a whole body in fixed slices without copying, a
/// streamed body in the order it fills. Channel capacity 1 keeps the pace the socket sets.
async fn pump(source: PumpSource, frames: mpsc::Sender<Result<Bytes, BodyDropped>>) {
    match source {
        PumpSource::Whole(bytes) => {
            let mut offset = 0;
            while offset < bytes.len() {
                let end = (offset + FRAME).min(bytes.len());
                if frames.send(Ok(bytes.slice(offset..end))).await.is_err() {
                    return;
                }
                offset = end;
            }
        }
        PumpSource::Streamed(mut reader) => loop {
            match reader.next_chunk().await {
                NextChunk::Chunk(chunk) => {
                    if frames.send(Ok(chunk)).await.is_err() {
                        return;
                    }
                }
                NextChunk::End => return,
                NextChunk::Failed | NextChunk::NotReplayable => {
                    let _ = frames.send(Err(BodyDropped)).await;
                    return;
                }
            }
        },
    }
}

fn tls_connector(roots: RootCertStore) -> Option<Connectors> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?;
    let mut http1 = builder.with_root_certificates(roots).with_no_client_auth();
    let mut http2 = http1.clone();
    http1.alpn_protocols = vec![b"http/1.1".to_vec()];
    http2.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Some(Connectors {
        http2: TlsConnector::from(Arc::new(http2)),
        http1: TlsConnector::from(Arc::new(http1)),
    })
}

/// The errno-style code for a send failure: whatever the error chain names, `EUPSTREAM` otherwise
/// (an incomplete message included).
fn classify(err: &HyperError) -> FailureCode {
    let mut source: Option<&dyn StdError> = Some(err);
    while let Some(current) = source {
        if let Some(code) = spot_code(current) {
            return code;
        }
        source = current.source();
    }
    FailureCode::EUpstream
}

fn spot_code(err: &(dyn StdError + 'static)) -> Option<FailureCode> {
    if let Some(io) = err.downcast_ref::<io::Error>()
        && let Some(code) = io_code(io)
    {
        return Some(code);
    }
    // A rustls error anywhere in the chain is a certificate failure: no errno applies.
    if err.downcast_ref::<rustls::Error>().is_some() {
        return Some(FailureCode::ECert);
    }
    None
}

pub(crate) fn io_code(err: &io::Error) -> Option<FailureCode> {
    match err.kind() {
        ErrorKind::ConnectionReset => return Some(FailureCode::EConnReset),
        ErrorKind::BrokenPipe => return Some(FailureCode::EPipe),
        ErrorKind::ConnectionRefused => return Some(FailureCode::EConnRefused),
        ErrorKind::TimedOut => return Some(FailureCode::ETimedOut),
        _ => {}
    }
    if err
        .get_ref()
        .is_some_and(|inner| inner.is::<TrustStoreError>())
    {
        return Some(FailureCode::ECert);
    }
    match err.raw_os_error() {
        Some(libc::ECONNRESET) => Some(FailureCode::EConnReset),
        Some(libc::EPIPE) => Some(FailureCode::EPipe),
        Some(libc::ECONNREFUSED) => Some(FailureCode::EConnRefused),
        // TLS handshake failures arrive as an io error wrapping the rustls error.
        _ => err
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            .map(|_| FailureCode::ECert),
    }
}

/// A dial failure is classified the same way, straight from its io error.
pub(crate) fn classify_io(err: &io::Error) -> FailureCode {
    io_code(err).unwrap_or(FailureCode::EUpstream)
}

/// An attempt that ended before a byte of the body left: never handed over, never closed early.
/// Failures start non-replayable; `drive` is the only place that sets the flag.
fn dial_failure(code: FailureCode) -> AttemptFailure {
    AttemptFailure {
        code,
        trace: Trace::default(),
        reused: false,
        handed_over: false,
        closed_early: false,
        answer_bytes: false,
        unprocessed: false,
        replayable: false,
    }
}

/// The attempt verdict for a transport error. On HTTP/1.1 the socket went away when hyper says
/// the message was incomplete or canceled, or the code is a reset or a broken pipe; a timeout, a
/// refused connection and a certificate failure are never a closed socket. On a shared HTTP/2
/// connection only a stream the upstream never processed can be sent again; every other error is
/// final. The failure starts non-replayable and `drive` sets `replayable` once the attempt's pump
/// has ended.
fn hyper_failure(
    failed: &SendFailure,
    dial: &Dial,
    reused: bool,
    handed: &Handed,
    shared: bool,
) -> AttemptFailure {
    let err = &failed.error;
    let code = classify(err);
    AttemptFailure {
        code,
        trace: dial.trace(reused, silent_phase(handed)),
        reused,
        handed_over: handed.is_marked(),
        closed_early: !shared
            && (err.is_incomplete_message()
                || err.is_canceled()
                || code == FailureCode::EConnReset
                || code == FailureCode::EPipe),
        answer_bytes: false,
        unprocessed: shared && (failed.unsent || h2_unprocessed(err)),
        replayable: false,
    }
}

/// Whether the upstream said it never processed an HTTP/2 stream: it reset the stream with
/// `REFUSED_STREAM`, or the stream is above the last stream id of a GOAWAY it sent, which h2
/// reports as a GOAWAY error from the remote. A GOAWAY the client itself raised is not one.
fn h2_unprocessed(err: &HyperError) -> bool {
    let mut source = err.source();
    while let Some(current) = source {
        if let Some(h2) = current.downcast_ref::<h2::Error>() {
            return h2.is_remote()
                && (h2.is_go_away()
                    || (h2.is_reset() && h2.reason() == Some(h2::Reason::REFUSED_STREAM)));
        }
        source = current.source();
    }
    false
}

/// Silence is never a closed socket: no retry rides on a timeout. The failure starts
/// non-replayable and `drive` sets `replayable` once the attempt's pump has ended.
fn timeout_failure(dial: &Dial, reused: bool, handed: &Handed) -> AttemptFailure {
    AttemptFailure {
        code: FailureCode::ETimedOut,
        trace: dial.trace(reused, silent_phase(handed)),
        reused,
        handed_over: handed.is_marked(),
        closed_early: false,
        answer_bytes: false,
        unprocessed: false,
        replayable: false,
    }
}

/// The body stopped moving toward the upstream while the client had chunks ready. Like every
/// timeout it is never a closed socket, so it is never retried.
fn upload_stall(dial: &Dial, reused: bool) -> AttemptFailure {
    AttemptFailure {
        code: FailureCode::ETimedOut,
        trace: dial.trace(reused, Phase::Upload).stalled(Side::Upstream),
        reused,
        handed_over: false,
        closed_early: false,
        answer_bytes: false,
        unprocessed: false,
        replayable: false,
    }
}

/// The phase an attempt that went wrong after the dial was in: still sending until the body's
/// last byte left, waiting for the head after.
fn silent_phase(handed: &Handed) -> Phase {
    if handed.is_marked() {
        Phase::Headers
    } else {
        Phase::Send
    }
}

/// Whether a new attempt can read the body from byte 0: a whole body always can.
fn replayable(body: &RequestBody) -> bool {
    match body {
        RequestBody::Whole(_) => true,
        RequestBody::Streamed(stream) => stream.replayable(),
    }
}

fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn x52_a_body_whose_pump_stops_short_ends_in_an_error() {
        use http_body_util::BodyExt;
        let (frames, rx) = mpsc::channel(1);
        let mut body = AttemptBody {
            rx,
            sent: 0,
            total: 6,
            handed: Arc::new(Handed::default()),
        };
        frames
            .send(Ok(Bytes::from_static(b"ab")))
            .await
            .expect("send");
        drop(frames);
        let first = body.frame().await.expect("a frame").expect("data");
        assert_eq!(first.into_data().ok(), Some(Bytes::from_static(b"ab")));
        assert!(
            matches!(body.frame().await, Some(Err(BodyDropped))),
            "a short body never ends cleanly"
        );
    }

    #[tokio::test]
    async fn x52_a_whole_body_ends_cleanly() {
        use http_body_util::BodyExt;
        let (frames, rx) = mpsc::channel(1);
        let mut body = AttemptBody {
            rx,
            sent: 0,
            total: 2,
            handed: Arc::new(Handed::default()),
        };
        frames
            .send(Ok(Bytes::from_static(b"ab")))
            .await
            .expect("send");
        drop(frames);
        assert!(matches!(body.frame().await, Some(Ok(_))));
        assert!(body.frame().await.is_none());
    }

    #[test]
    fn l63_upstream_url_keeps_the_base_origin_or_refuses() {
        let base: Uri = "http://127.0.0.1:9".parse().expect("base");
        for bad in [
            "*",
            "@127.0.0.1:7/v1",
            ".evil/v1",
            ":7/v1",
            "//127.0.0.1:7/v1",
            "/\\127.0.0.1:7",
            "/v1\n/x",
            "",
        ] {
            assert_eq!(upstream_url(&base, bad), Err(FailureCode::EPath), "{bad:?}");
        }
        for good in ["/v1/messages", "/v1/messages/../x?a=@h:1", "/%2f%2fh:1"] {
            let url = upstream_url(&base, good).expect(good);
            assert_eq!(url.authority().map(|a| a.as_str()), Some("127.0.0.1:9"));
            assert_eq!(url.path_and_query().map(|p| p.as_str()), Some(good));
        }
    }

    #[tokio::test]
    async fn l1_take_whole_moves_the_chunks_out() {
        let stream = StreamedBody::new(9);
        for part in ["abc", "def", "ghi"] {
            stream.push(Bytes::from(part)).await;
        }
        assert_eq!(stream.take_whole(), Some(Bytes::from("abcdefghi")));
        assert_eq!(stream.retained_bytes(), 0);
    }

    #[tokio::test]
    async fn l1_one_chunk_take_whole_is_not_copied() {
        let stream = StreamedBody::new(4);
        let chunk = Bytes::from("body");
        let pointer = chunk.as_ptr();
        stream.push(chunk).await;
        let whole = stream.take_whole();
        assert_eq!(whole.as_ref().map(|bytes| bytes.as_ptr()), Some(pointer));
    }

    #[tokio::test]
    async fn l1_take_whole_of_an_unfinished_body_keeps_it() {
        let stream = StreamedBody::new(6);
        stream.push(Bytes::from("abc")).await;
        assert_eq!(stream.take_whole(), None);
        assert_eq!(stream.retained_bytes(), 3);
    }

    const KIB64: usize = 64 * 1024;

    fn chunk() -> Bytes {
        Bytes::from(vec![b'x'; KIB64])
    }

    /// One poll with a waker that does nothing: the test re-polls by hand.
    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(std::task::Waker::noop()))
    }

    #[tokio::test]
    async fn l41_the_pump_source_holds_the_body_before_the_pump_runs() {
        let stream = StreamedBody::with_limits(8 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let routing = stream.route_hold();
        let source = pump_source(&RequestBody::Streamed(Arc::clone(&stream)));
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        drop(routing);
        assert!(
            stream.retained_bytes() > 0,
            "a live reader still reads the body"
        );
        drop(source);
        assert_eq!(stream.retained_bytes(), 0);
    }

    #[test]
    fn l41_a_whole_body_source_takes_no_hold() {
        let bytes = Bytes::from_static(b"{}");
        let pointer = bytes.as_ptr();
        match pump_source(&RequestBody::Whole(bytes)) {
            PumpSource::Whole(same) => assert_eq!(same.as_ptr(), pointer),
            PumpSource::Streamed(_) => panic!("a whole body has no reader"),
        }
    }

    #[test]
    fn l41_a_dial_failure_is_not_replayable_until_drive_says_so() {
        assert!(!dial_failure(FailureCode::EUpstream).replayable);
    }

    #[tokio::test]
    async fn l3_push_waits_while_the_window_is_full() {
        let stream = StreamedBody::with_limits(4 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let _routing = stream.hold();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        let mut third = std::pin::pin!(stream.push(chunk()));
        assert!(poll_once(third.as_mut()).is_pending(), "the window is full");
        let mut reader = stream.reader();
        assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
        assert!(
            poll_once(third.as_mut()).is_pending(),
            "a chunk inside the prefix makes no room"
        );
        assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
        assert!(
            poll_once(third.as_mut()).is_ready(),
            "one chunk past the prefix was taken"
        );
    }

    #[tokio::test]
    async fn l3_a_dropped_reader_releases_a_waiting_push() {
        let stream = StreamedBody::with_limits(3 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let routing = stream.hold();
        let reader = stream.reader();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        let mut third = std::pin::pin!(stream.push(chunk()));
        assert!(poll_once(third.as_mut()).is_pending(), "the window is full");
        drop(routing);
        assert!(
            poll_once(third.as_mut()).is_pending(),
            "a live reader can still make room"
        );
        drop(reader);
        assert!(
            poll_once(third.as_mut()).is_ready(),
            "nobody can read the body any more"
        );
    }

    const MIB: u64 = 1024 * 1024;

    /// Pushes `chunks` 64 KiB chunks while `reader` takes whatever lets a waiting push go on,
    /// checking what the body holds after every step; returns how many chunks were read. A
    /// waiting push has already added its chunk, so the body holds one chunk more until it returns.
    async fn push_and_read(stream: &StreamedBody, reader: &mut BodyReader, chunks: usize) -> usize {
        let limit = stream.prefix + stream.window;
        let mut read = 0;
        for _ in 0..chunks {
            let mut push = std::pin::pin!(stream.push(chunk()));
            while poll_once(push.as_mut()).is_pending() {
                assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
                read += 1;
                let held = stream.retained_bytes();
                assert!(
                    held <= limit + KIB64 as u64,
                    "held {held} while a push waits"
                );
            }
            assert!(
                stream.retained_bytes() <= limit,
                "held {}",
                stream.retained_bytes()
            );
        }
        read
    }

    #[tokio::test]
    async fn l4_chunk_past_prefix_is_dropped() {
        let stream = StreamedBody::with_limits(3 * MIB, MIB, SEND_WINDOW);
        let mut reader = stream.reader();
        let mut read = push_and_read(&stream, &mut reader, 48).await;
        while let NextChunk::Chunk(_) = reader.next_chunk().await {
            read += 1;
            assert!(stream.retained_bytes() <= MIB + SEND_WINDOW);
        }
        assert_eq!(read, 48);
        assert!(
            stream.retained_bytes() <= MIB,
            "every chunk past the prefix is gone"
        );
    }

    #[tokio::test]
    async fn l4_body_turns_not_replayable_after_the_prefix() {
        let stream = StreamedBody::with_limits(3 * MIB, MIB, SEND_WINDOW);
        let mut reader = stream.reader();
        for _ in 0..20 {
            stream.push(chunk()).await;
        }
        for _ in 0..16 {
            assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
            assert!(stream.replayable(), "the prefix alone is kept");
        }
        assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
        assert!(!stream.replayable(), "a chunk past the prefix left");
        let mut again = stream.reader();
        assert!(matches!(again.next_chunk().await, NextChunk::NotReplayable));
        assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
    }

    #[tokio::test]
    async fn l4_a_body_within_the_prefix_stays_replayable() {
        let stream = StreamedBody::with_limits(8 * KIB64 as u64, MIB, SEND_WINDOW);
        let _routing = stream.hold();
        for n in 0..8u8 {
            stream.push(Bytes::from(vec![n; KIB64])).await;
        }
        let mut reads = Vec::new();
        for _ in 0..2 {
            let mut reader = stream.reader();
            let mut body = Vec::new();
            while let NextChunk::Chunk(chunk) = reader.next_chunk().await {
                body.extend_from_slice(&chunk);
            }
            reads.push(body);
        }
        assert_eq!(reads[0].len(), 8 * KIB64);
        assert_eq!(reads[0], reads[1]);
        assert!(stream.replayable());
    }

    #[tokio::test]
    async fn l5_fail_releases_a_waiting_push() {
        let stream = StreamedBody::with_limits(3 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let _routing = stream.hold();
        let _reader = stream.reader();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        let mut third = std::pin::pin!(stream.push(chunk()));
        assert!(poll_once(third.as_mut()).is_pending(), "the window is full");
        stream.fail();
        assert!(
            poll_once(third.as_mut()).is_ready(),
            "a failed body never waits"
        );
    }

    #[tokio::test]
    async fn l5_retry_from_zero_releases_only_past_the_furthest_byte() {
        // The prefix ends inside chunk 1, so a reader that took chunks 0 and 1 is past it and the
        // body still replays from byte 0.
        let stream =
            StreamedBody::with_limits(4 * KIB64 as u64, 3 * KIB64 as u64 / 2, KIB64 as u64);
        let _routing = stream.hold();
        let mut first = stream.reader();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        assert!(matches!(first.next_chunk().await, NextChunk::Chunk(_)));
        assert!(matches!(first.next_chunk().await, NextChunk::Chunk(_)));
        stream.push(chunk()).await;
        let mut fourth = std::pin::pin!(stream.push(chunk()));
        assert!(
            poll_once(fourth.as_mut()).is_pending(),
            "the window is full"
        );
        drop(first);
        assert!(stream.replayable());
        let mut retry = stream.reader();
        for taken in 1..=2 {
            assert!(matches!(retry.next_chunk().await, NextChunk::Chunk(_)));
            assert!(
                poll_once(fourth.as_mut()).is_pending(),
                "chunk {taken} of the retry is not past the furthest byte"
            );
        }
        assert!(matches!(retry.next_chunk().await, NextChunk::Chunk(_)));
        assert!(
            poll_once(fourth.as_mut()).is_ready(),
            "the retry passed the furthest byte"
        );
    }

    #[tokio::test]
    async fn l36_an_abandoned_body_keeps_nothing() {
        let stream = StreamedBody::new(20 * MIB);
        for _ in 0..16 {
            stream.push(chunk()).await;
        }
        assert_eq!(stream.retained_bytes(), MIB);
        stream.abandon();
        assert_eq!(stream.retained_bytes(), 0, "the abandon frees what is held");
        for n in 0..19 * 16 {
            let mut push = std::pin::pin!(stream.push(chunk()));
            assert!(poll_once(push.as_mut()).is_ready(), "push {n} waits");
            assert_eq!(stream.retained_bytes(), 0, "push {n} kept its chunk");
        }
        assert!(stream.is_whole(), "the filler still sees the body end");
        assert_eq!(stream.take_whole(), None);
        assert!(!stream.replayable());
        let mut late = stream.reader();
        assert!(matches!(late.next_chunk().await, NextChunk::NotReplayable));
    }

    #[test]
    fn x139_the_read_chunk_bound_matches_the_pinned_hyper_and_bytes() {
        let lock = include_str!("../../../Cargo.lock");
        let version = |name: &str| {
            let after = lock
                .split(&format!("name = \"{name}\"\nversion = \""))
                .nth(1)
                .unwrap_or_default();
            after.split('"').next().unwrap_or_default().to_owned()
        };
        assert_eq!(
            (version("hyper").as_str(), version("bytes").as_str()),
            ("1.12.0", "1.12.1"),
            "read the proof on UPLOAD_READ_CHUNK_MAX against the new source, then update this pin"
        );
        assert_eq!(UPLOAD_READ_CHUNK_MAX, 835_584);
        assert_eq!(
            REPLAY_PREFIX + SEND_WINDOW + UPLOAD_READ_CHUNK_MAX as u64,
            2_146_304
        );
    }

    #[tokio::test]
    async fn x139_one_push_never_holds_more_than_prefix_window_and_one_chunk() {
        let stream = StreamedBody::new(20 * MIB);
        let _routing = stream.hold();
        let _never_reads = stream.reader();
        let max_chunk = Bytes::from(vec![b'x'; UPLOAD_READ_CHUNK_MAX]);
        let mut most = 0;
        loop {
            let mut push = std::pin::pin!(stream.push(max_chunk.clone()));
            let waits = poll_once(push.as_mut()).is_pending();
            most = most.max(stream.retained_bytes());
            if waits {
                break;
            }
        }
        assert!(
            most <= REPLAY_PREFIX + SEND_WINDOW + UPLOAD_READ_CHUNK_MAX as u64,
            "held {most}"
        );
    }

    #[tokio::test]
    async fn l36_abandon_releases_a_waiting_push() {
        let stream = StreamedBody::with_limits(4 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let _routing = stream.hold();
        let mut reader = stream.reader();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        let mut third = std::pin::pin!(stream.push(chunk()));
        assert!(poll_once(third.as_mut()).is_pending(), "the window is full");
        stream.abandon();
        assert!(
            poll_once(third.as_mut()).is_ready(),
            "an abandoned body never waits"
        );
        assert_eq!(stream.retained_bytes(), 0);
        assert!(matches!(
            reader.next_chunk().await,
            NextChunk::NotReplayable
        ));
    }

    #[tokio::test]
    async fn l36_the_route_settling_abandons_once_the_last_reader_ends() {
        let stream = StreamedBody::with_limits(8 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        let routing = stream.route_hold();
        let mut reader = stream.reader();
        stream.push(chunk()).await;
        stream.push(chunk()).await;
        drop(routing);
        assert!(
            stream.retained_bytes() > 0,
            "a live reader still reads the body"
        );
        assert!(matches!(reader.next_chunk().await, NextChunk::Chunk(_)));
        drop(reader);
        assert_eq!(stream.retained_bytes(), 0, "nobody reads the body again");
        stream.push(chunk()).await;
        assert_eq!(stream.retained_bytes(), 0);
    }

    #[tokio::test]
    async fn l36_a_body_without_a_route_hold_is_kept_whole() {
        let stream = StreamedBody::with_limits(4 * KIB64 as u64, KIB64 as u64, KIB64 as u64);
        drop(stream.reader());
        for _ in 0..4 {
            stream.push(chunk()).await;
        }
        assert_eq!(
            stream.take_whole().map(|whole| whole.len()),
            Some(4 * KIB64)
        );
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use huddle_config::env::Env;
    use huddle_testkit::fake_upstream::{FakeUpstream, Step};

    #[test]
    fn x166_both_constructors_default_the_proxy_answer_to_the_constant() {
        let config = || UpstreamConfig {
            env: Env::with(&[]),
            roots: RootCertStore::empty(),
            idle: IDLE_TIMEOUT,
        };
        assert_eq!(
            UpstreamClient::new(config()).proxy_answer,
            dial::CONNECT_ANSWER_DEADLINE
        );
        let lazy = UpstreamClient::lazy(
            Env::with(&[]),
            IDLE_TIMEOUT,
            Arc::new(|| Ok(RootCertStore::empty())),
        );
        assert_eq!(lazy.proxy_answer, dial::CONNECT_ANSWER_DEADLINE);
    }

    fn client(idle_ttl: Duration) -> UpstreamClient {
        let mut client = UpstreamClient::new(UpstreamConfig {
            env: Env::with(&[]),
            roots: RootCertStore::empty(),
            idle: IDLE_TIMEOUT,
        });
        client.idle_ttl = idle_ttl;
        client
    }

    async fn answer(client: &UpstreamClient, url: &str) -> UpstreamAnswer {
        let uri: Uri = url.parse().expect("uri");
        let request = UpstreamRequest {
            method: Method::POST,
            headers: forward_headers(&HeaderMap::new(), &uri, 2),
            url: uri,
            body: RequestBody::Whole(Bytes::from_static(b"{}")),
        };
        client.send(request).await.expect("send")
    }

    async fn drain(answer: UpstreamAnswer) -> ConnGuard {
        use http_body_util::BodyExt;
        let UpstreamAnswer { conn, body, .. } = answer;
        let _ = body.collect().await.expect("body");
        conn
    }

    fn pooled(client: &UpstreamClient) -> usize {
        idle_total(&lock_pools(&client.pool))
    }

    #[tokio::test]
    async fn s63_a_shared_h2_connection_outlives_an_answer_longer_than_the_idle_time() {
        let upstream = FakeUpstream::start_tls_h2(|_, _| {
            Step::sse(
                vec![
                    "data: a\n\n".to_string(),
                    "data: b\n\n".to_string(),
                    "data: c\n\n".to_string(),
                ],
                Duration::from_millis(150),
            )
        })
        .await;
        let target: Uri = upstream.url().parse().expect("uri");
        let mut roots = RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(upstream.ca_der()))
            .expect("root");
        let mut client = UpstreamClient::new(UpstreamConfig {
            env: Env::with(&[]),
            roots,
            idle: IDLE_TIMEOUT,
        })
        .with_api_host(&target);
        client.idle_ttl = Duration::from_millis(200);
        let url = format!("{}/v1/messages", upstream.url());
        drain(answer(&client, &url).await).await.finish();
        drain(answer(&client, &url).await).await.finish();
        assert_eq!(upstream.negotiated(), vec!["h2".to_string()]);
        assert_eq!(
            upstream.connections(),
            1,
            "the request after a long answer rides the connection that carried it"
        );
    }

    #[tokio::test]
    async fn l10_an_expired_idle_socket_is_dropped_when_another_returns() {
        let upstream = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
        let client = client(Duration::from_millis(50));
        let url = format!("{}/v1/messages", upstream.url());
        let first = drain(answer(&client, &url).await).await;
        let second = drain(answer(&client, &url).await).await;
        first.finish();
        assert_eq!(pooled(&client), 1);
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mark = std::time::Instant::now();
        second.finish();
        assert_eq!(pooled(&client), 1, "the expired socket left the pool");
        assert!(
            lock_pools(&client.pool)
                .values()
                .flat_map(|host| host.idle.iter())
                .all(|idle| idle.returned_at >= mark),
            "the socket that stays is the later one"
        );
    }

    #[tokio::test]
    async fn l41_a_return_sweeps_every_host() {
        let quiet = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
        let busy = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
        let client = client(Duration::from_millis(50));
        let quiet_conn =
            drain(answer(&client, &format!("{}/v1/messages", quiet.url())).await).await;
        let busy_conn = drain(answer(&client, &format!("{}/v1/messages", busy.url())).await).await;
        quiet_conn.finish();
        tokio::time::sleep(Duration::from_millis(120)).await;
        busy_conn.finish();
        assert_eq!(
            pooled(&client),
            1,
            "the quiet host's expired socket left the pool"
        );
    }

    #[tokio::test]
    async fn l10_a_host_keeps_at_most_16_idle_sockets() {
        let upstream = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
        let client = client(IDLE_CONN_TTL);
        let url = format!("{}/v1/messages", upstream.url());
        let mut held = Vec::new();
        for _ in 0..40 {
            held.push(drain(answer(&client, &url).await).await);
        }
        let mut mark = None;
        for (index, conn) in held.into_iter().enumerate() {
            if index == 24 {
                mark = Some(std::time::Instant::now());
            }
            conn.finish();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let mark = mark.expect("mark");
        let pools = lock_pools(&client.pool);
        assert_eq!(idle_total(&pools), 16);
        assert!(
            pools
                .values()
                .flat_map(|host| host.idle.iter())
                .all(|idle| idle.returned_at >= mark),
            "the freshest 16 stay"
        );
    }
}
