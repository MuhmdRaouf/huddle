//! huddle-router: connect.
//!
//! A CONNECT names a host:port in its authority. One is refused when it names this machine or is
//! not a host:port at all. `api.anthropic.com:443` is answered with
//! `HTTP/1.1 200 Connection established` and decrypted with the local CA leaf, and the requests
//! inside are served over HTTP/1.1 by the interceptor. Every other target is dialled first,
//! answered with the 200, and piped blind both ways — the bytes are never read here, so a
//! client's TLS inside the tunnel is with its target. While the CA cannot load, the Anthropic
//! target is a blind tunnel too, so the client keeps working. Every tunnel is counted while it
//! is open, so a drain can wait for them or close them. A drain closes a blind tunnel that has
//! carried no byte for [`DRAIN_QUIET`].

use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use hyper::Uri;
use hyper::ext::ReasonPhrase;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::Upgraded;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use huddle_config::env::Env;
use huddle_pki::ca::ROUTER_HOST;
use huddle_pki::leaf::LeafCache;

use crate::dial;
use crate::lane::Logger;
use crate::server::{Handler, RespBody, ServerLimits, anthropic_error, empty_body};
use crate::trace::{Phase as DialPhase, Target, Trace};
use crate::upstream::{FailureCode, IDLE_TIMEOUT, MAX_BUF_SIZE};
use crate::watched::{Watched, quiet_for};

/// A direct dial to a name that resolves nowhere gives up after this long.
const LOCAL_DIAL_DEADLINE: Duration = Duration::from_secs(10);

/// A blind tunnel that carries no byte for this long while the router drains is closed: the
/// router cannot tell an idle keep-alive tunnel from a quiet one, and a client retries on the
/// router that took over.
pub const DRAIN_QUIET: Duration = Duration::from_secs(3);

/// A blind tunnel or WebSocket relay that moves no byte in either direction for this long is
/// closed: it equals the silence the router allows an upstream answer. The idle check looks every
/// limit at whether a byte moved, so a close lands between one and two times this limit after the
/// last byte.
pub const TUNNEL_IDLE: Duration = IDLE_TIMEOUT;

pub type DialFuture = Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>>;
pub type DialFn = Arc<dyn Fn(String) -> DialFuture + Send + Sync>;

/// Starts the upstream pre-dial when a decrypted tunnel opens. It only spawns, so it returns at
/// once.
pub type Warm = Arc<dyn Fn() + Send + Sync>;

/// Serves the requests inside a decrypted conversation.
pub struct Decrypt {
    /// The local CA's cache: it hands out the leaf the handshake presents.
    pub leaf: Arc<LeafCache>,
    /// Serves each request inside the decrypted conversation: the model route or the Anthropic
    /// pass-through.
    pub intercept: Handler,
    /// The read limits the decrypted conversation serves under.
    pub limits: ServerLimits,
    /// Called when a decrypted tunnel opens, to dial the API host ahead of the first request.
    warm: Option<Warm>,
    /// The one TLS server config every tunnel handshakes with, built on the first tunnel: its
    /// session cache lets a client resume a session across tunnels.
    tls: OnceLock<Arc<rustls::ServerConfig>>,
}

impl Decrypt {
    pub fn new(leaf: Arc<LeafCache>, intercept: Handler, limits: ServerLimits) -> Decrypt {
        Decrypt {
            leaf,
            intercept,
            limits,
            warm: None,
            tls: OnceLock::new(),
        }
    }

    /// The same conversation that calls `warm` each time a tunnel opens.
    pub fn with_warm(mut self, warm: Warm) -> Decrypt {
        self.warm = Some(warm);
        self
    }

    /// The shared TLS server config, or the error that kept it from being built.
    fn tls_config(&self) -> Result<Arc<rustls::ServerConfig>, rustls::Error> {
        if let Some(config) = self.tls.get() {
            return Ok(Arc::clone(config));
        }
        let config = Arc::new(decrypted_config(self.leaf.clone())?);
        Ok(Arc::clone(self.tls.get_or_init(|| config)))
    }
}

/// One CONNECT handler's collaborators.
pub struct ConnectCtx {
    /// Proxy environment the blind tunnel's dial honours.
    pub env: Env,
    /// Test seam: when set, it dials every blind tunnel instead of the proxy or direct path.
    pub dial: Option<DialFn>,
    /// Counts every CONNECT, for the update drain.
    pub tunnels: Arc<TunnelTracker>,
    /// Decrypts `api.anthropic.com:443` with the local CA when set; `None` tunnels every
    /// CONNECT blind.
    pub decrypt: Option<Arc<Decrypt>>,
    /// Where the line of a CONNECT answered 502 goes.
    pub log: Logger,
    /// A blind tunnel that moves no byte for this long is closed.
    pub idle: Duration,
}

/// Serves a CONNECT. Called only for CONNECT. A refusal or a failed dial answers before any 200,
/// so the client reads why its tunnel never started instead of a 200 its TLS then fails on.
pub fn connect_handler(ctx: Arc<ConnectCtx>) -> Handler {
    Arc::new(move |req: Request<hyper::body::Incoming>| {
        let ctx = ctx.clone();
        Box::pin(async move { connect(req, ctx).await })
    })
}

async fn connect(
    mut req: Request<hyper::body::Incoming>,
    ctx: Arc<ConnectCtx>,
) -> Response<RespBody> {
    let Some(authority) = req.uri().authority() else {
        return refused("a CONNECT names host:port");
    };
    // Authority::host keeps the brackets of an IPv6 literal; the checks below compare the bare
    // address.
    let host = authority
        .host()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| authority.host());
    let Some(port) = authority.port_u16().filter(|&port| port != 0) else {
        return refused("a CONNECT names host:port");
    };
    if names_this_machine(host) {
        return refused("a CONNECT may not name this machine");
    }
    let response = established();
    let class = target_class(host);
    let decrypt = decrypted(class, port, ctx.decrypt.as_ref());
    if let Some(decrypt) = decrypt {
        // A decrypted conversation has no target to dial: the router is the target.
        let upgraded = hyper::upgrade::on(&mut req);
        // Counted before the upgrade: a drain that starts once the server stops accepting finds
        // it.
        let guard = ctx.tunnels.track();
        let phase_rx = ctx.tunnels.phase_signal();
        if let Some(warm) = &decrypt.warm {
            warm();
        }
        tokio::spawn(async move {
            let _guard = guard;
            let Ok(upgraded) = upgraded.await else {
                return;
            };
            serve_decrypted(upgraded, decrypt, phase_rx).await;
        });
    } else {
        let mut target = match dial(host, port, &ctx).await {
            Ok(target) => target,
            Err(DialFailure::Local) => return refused("a CONNECT may not name this machine"),
            Err(DialFailure::Other(code, peer)) => {
                (ctx.log)(dial_failed_line(code, peer));
                return dial_failed();
            }
        };
        let upgraded = hyper::upgrade::on(&mut req);
        // Counted before the upgrade: a drain that starts once the server stops accepting finds
        // it.
        let guard = ctx.tunnels.track();
        let mut phase_rx = ctx.tunnels.phase_signal();
        let idle = ctx.idle;
        let log = ctx.log.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let Ok(upgraded) = upgraded.await else {
                return;
            };
            let quiet_rx = phase_rx.clone();
            let activity = Arc::new(AtomicU64::new(0));
            let mut client = Watched::new(TokioIo::new(upgraded), Arc::clone(&activity));
            let mut target = Watched::new(&mut target, Arc::clone(&activity));
            let mut idle_closed = false;
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut client, &mut target) => {}
                _ = phase_rx.wait_for(|phase| *phase == Phase::Closing) => {}
                _ = quiet_while_draining(quiet_rx, &activity) => {}
                _ = quiet_for(&activity, idle) => idle_closed = true,
            }
            if idle_closed {
                log(idle_close_line(IdleKind::Tunnel, idle, class));
            }
        });
    }
    response
}

/// `HTTP/1.1 200 Connection established`, the answer every opened tunnel starts with.
fn established() -> Response<RespBody> {
    let mut response = Response::new(empty_body());
    *response.status_mut() = StatusCode::OK;
    response
        .extensions_mut()
        .insert(ReasonPhrase::from_static(b"Connection established"));
    response
}

/// The decrypted conversation for the API host on its real port, when the CA holds a leaf.
/// Every other target stays a blind tunnel, and so does the API host while the CA cannot load —
/// the cache already logged that failure once.
fn decrypted(class: Target, port: u16, decrypt: Option<&Arc<Decrypt>>) -> Option<Arc<Decrypt>> {
    let decrypt = decrypt?;
    if port != 443 || class != Target::Api {
        return None;
    }
    decrypt.leaf.get(SystemTime::now()).ok()?;
    Some(decrypt.clone())
}

/// TLS-accepts the upgraded tunnel with the local CA's leaf and serves the requests inside over
/// HTTP/1.1. A handshake that fails ends the conversation. On a drain the answer in flight
/// finishes and an idle conversation closes at once; on a close the conversation is dropped.
async fn serve_decrypted(
    upgraded: Upgraded,
    decrypt: Arc<Decrypt>,
    phase_rx: watch::Receiver<Phase>,
) {
    let config = match decrypt.tls_config() {
        Ok(config) => config,
        Err(_) => return,
    };
    let tls = match TlsAcceptor::from(config)
        .accept(TokioIo::new(upgraded))
        .await
    {
        Ok(tls) => tls,
        // The client walked away mid-handshake or sent no TLS: end the conversation.
        Err(_) => return,
    };
    let intercept = decrypt.intercept.clone();
    let mut conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(decrypt.limits.header_read)
        .keep_alive(true)
        .max_buf_size(MAX_BUF_SIZE)
        .serve_connection(
            TokioIo::new(tls),
            service_fn(move |req| {
                let intercept = intercept.clone();
                async move { Ok::<_, Infallible>(intercept(req).await) }
            }),
        )
        .with_upgrades();
    drive_through_drain(&mut conn, phase_rx, |conn| conn.graceful_shutdown()).await;
}

/// Resolves once a drain has seen no byte cross a blind tunnel for [`DRAIN_QUIET`]. Never
/// resolves while the router serves.
async fn quiet_while_draining(mut phase_rx: watch::Receiver<Phase>, activity: &AtomicU64) {
    if phase_rx
        .wait_for(|phase| *phase != Phase::Serving)
        .await
        .is_err()
    {
        return std::future::pending().await;
    }
    quiet_for(activity, DRAIN_QUIET).await
}

/// Drives one HTTP/1.1 connection to its end. On a drain the answer in flight finishes and an
/// idle connection closes at once; on a close the connection is dropped now.
pub(crate) async fn drive_through_drain<C: Future + Unpin>(
    conn: &mut C,
    mut phase_rx: watch::Receiver<Phase>,
    graceful: impl FnOnce(Pin<&mut C>),
) {
    // The phase comes out owned: the watch borrow must not reach into the awaits below, its
    // guard is not Send.
    let stop = tokio::select! {
        _ = &mut *conn => return,
        phase = phase_rx.wait_for(|phase| *phase != Phase::Serving) => phase.ok().map(|phase| *phase),
    };
    if stop == Some(Phase::Draining) {
        graceful(Pin::new(&mut *conn));
        tokio::select! {
            _ = &mut *conn => {}
            _ = phase_rx.wait_for(|phase| *phase == Phase::Closing) => {}
        }
    }
}

/// The TLS server config of a decrypted conversation: TLS 1.2 and 1.3, no client certificates,
/// the local CA's leaf, HTTP/1.1 over ALPN, and rustls's default in-memory session cache.
fn decrypted_config(leaf: Arc<LeafCache>) -> Result<rustls::ServerConfig, rustls::Error> {
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_cert_resolver(Arc::new(LeafResolver { leaf }));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Presents the local CA's current leaf for every handshake: the cache re-signs the leaf only
/// once little of its life is left.
struct LeafResolver {
    leaf: Arc<LeafCache>,
}

impl std::fmt::Debug for LeafResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeafResolver").finish_non_exhaustive()
    }
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.leaf
            .get(SystemTime::now())
            .ok()
            .map(|leaf| leaf.certified.clone())
    }
}

/// True for an address on this machine or its link: loopback, unspecified or link-local. An
/// IPv4-mapped IPv6 address is judged as the IPv4 address it carries.
fn is_local_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.octets()[..2] == [169, 254],
        IpAddr::V6(v6) => {
            let octets = v6.octets();
            v6.is_loopback()
                || v6.is_unspecified()
                || (octets[0] == 0xfe && octets[1] & 0xc0 == 0x80)
        }
    }
}

/// True for a host that names this machine: a local address, or the `localhost` names.
fn names_this_machine(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_local_ip(ip);
    }
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost")
}

/// Why a target could not be opened: it names this machine, or it is unreachable with a code and
/// the address of the attempt that failed.
enum DialFailure {
    Local,
    Other(FailureCode, Option<SocketAddr>),
}

impl DialFailure {
    /// A failure that names no address.
    fn io(error: &io::Error) -> DialFailure {
        DialFailure::Other(crate::upstream::classify_io(error), None)
    }
}

/// Opens the blind tunnel's target: the dial seam when one is set, else the user's own proxy when
/// the environment applies one to the target, else a direct dial. A name can resolve to this
/// machine as well as a literal can name it, so the local check runs again on every resolved
/// address.
async fn dial(host: &str, port: u16, ctx: &ConnectCtx) -> Result<TcpStream, DialFailure> {
    dial_within(host, port, ctx, dial::CONNECT_ANSWER_DEADLINE).await
}

/// [`dial`] with `proxy_answer` as the wait for a proxy's CONNECT answer.
async fn dial_within(
    host: &str,
    port: u16,
    ctx: &ConnectCtx,
    proxy_answer: Duration,
) -> Result<TcpStream, DialFailure> {
    if let Some(dial) = &ctx.dial {
        return dial(format!("{host}:{port}"))
            .await
            .map_err(|e| DialFailure::io(&e));
    }
    let proxy =
        https_uri(host, port).and_then(|target| crate::upstream::proxy_for(&target, &ctx.env));
    if let Some(proxy) = proxy {
        return crate::upstream::dial_tunnel(&proxy, host, port, proxy_answer)
            .await
            .map_err(|e| DialFailure::io(&e));
    }
    match tokio::time::timeout(LOCAL_DIAL_DEADLINE, lookup_and_connect(host, port)).await {
        Ok(opened) => opened,
        Err(_) => Err(DialFailure::Other(FailureCode::ETimedOut, None)),
    }
}

/// Resolves `host:port` and races its non-local addresses.
async fn lookup_and_connect(host: &str, port: u16) -> Result<TcpStream, DialFailure> {
    open_first(dial::resolve(host, port).await, |address| async move {
        TcpStream::connect(address).await
    })
    .await
}

/// Drops the local addresses of a resolution and races the rest: IPv6 first, a new attempt every
/// [`dial::STAGGER`], each inside [`dial::ATTEMPT_DEADLINE`]. Every address local answers Local;
/// no success at all answers Other with the last attempt's code and address.
async fn open_first<C, F>(
    resolved: io::Result<Vec<SocketAddr>>,
    connect: C,
) -> Result<TcpStream, DialFailure>
where
    C: Fn(SocketAddr) -> F,
    F: Future<Output = io::Result<TcpStream>> + Send + 'static,
{
    let addresses = resolved.map_err(|e| DialFailure::io(&e))?;
    let non_local: Vec<SocketAddr> = addresses
        .into_iter()
        .filter(|address| !is_local_ip(address.ip()))
        .collect();
    if non_local.is_empty() {
        return Err(DialFailure::Local);
    }
    match dial::race(
        dial::interleave(non_local),
        dial::STAGGER,
        dial::ATTEMPT_DEADLINE,
        connect,
    )
    .await
    {
        Ok((stream, _)) => Ok(stream),
        Err(failure) => Err(DialFailure::Other(
            crate::upstream::classify_io(&failure.error),
            failure.last,
        )),
    }
}

/// The proxy lookup's target URI: `https://{host}:{port}/`, IPv6 hosts re-bracketed. A host that
/// cannot form a URI is no proxy target.
fn https_uri(host: &str, port: u16) -> Option<Uri> {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("https://{host}:{port}/").parse().ok()
}

/// A CONNECT that must not be opened, answered with the Anthropic error shape.
fn refused(why: &str) -> Response<RespBody> {
    anthropic_error(
        StatusCode::FORBIDDEN,
        "permission_error",
        &format!("huddle-router router: CONNECT refused ({why})"),
    )
}

/// The log line of a CONNECT whose target could not be opened: the code and where it ended,
/// never the target or its address.
fn dial_failed_line(code: FailureCode, peer: Option<SocketAddr>) -> String {
    let trace = Trace {
        peer,
        ..Trace::default()
            .at(DialPhase::Connect)
            .toward(Target::Other)
    };
    format!(
        "CONNECT -> 502 error {} {}",
        code.as_str(),
        trace.line_hiding_peer()
    )
}

/// What a tunnel's target is, for the log: the API host or any other.
fn target_class(host: &str) -> Target {
    if host.eq_ignore_ascii_case(ROUTER_HOST) {
        Target::Api
    } else {
        Target::Other
    }
}

/// The connection an idle close ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleKind {
    Tunnel,
    Relay,
}

/// The log line of a tunnel or relay closed for silence: the kind, the limit and the target
/// class, never the target.
pub(crate) fn idle_close_line(kind: IdleKind, idle: Duration, target: Target) -> String {
    let kind = match kind {
        IdleKind::Tunnel => "tunnel",
        IdleKind::Relay => "relay",
    };
    format!(
        "idle close reason=idle kind={kind} idle_s={} target={}",
        idle.as_secs(),
        target.as_str()
    )
}

/// A CONNECT whose target could not be opened, answered with the Anthropic error shape.
fn dial_failed() -> Response<RespBody> {
    anthropic_error(
        StatusCode::BAD_GATEWAY,
        "api_error",
        "huddle-router router: CONNECT failed (the target cannot be reached)",
    )
}

/// How a drain ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    Finished,
    TimedOut,
}

/// What a tunnel task does while its tunnel is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Serving,
    Draining,
    Closing,
}

/// Counts every CONNECT while it is open, and carries the phase a tunnel task watches: Closing
/// closes every tunnel still open.
pub struct TunnelTracker {
    phase: watch::Sender<Phase>,
    count: watch::Sender<usize>,
}

impl TunnelTracker {
    pub fn new() -> Arc<TunnelTracker> {
        Arc::new(Self {
            phase: watch::Sender::new(Phase::Serving),
            count: watch::Sender::new(0),
        })
    }

    /// Counts one CONNECT from here until its guard drops.
    pub fn track(self: &Arc<Self>) -> TunnelGuard {
        self.count.send_modify(|count| *count += 1);
        TunnelGuard {
            tracker: self.clone(),
        }
    }

    /// Non-zero while a CONNECT is live.
    pub fn count(&self) -> usize {
        *self.count.borrow()
    }

    pub fn phase_signal(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }

    /// Sets Draining, waits for the count to reach zero or `deadline`. On deadline sets Closing,
    /// which closes every tunnel still open, and answers TimedOut.
    pub async fn drain(&self, deadline: Duration) -> DrainOutcome {
        self.phase.send_replace(Phase::Draining);
        let mut count = self.count.subscribe();
        let finished = tokio::time::timeout(deadline, async {
            loop {
                if *count.borrow_and_update() == 0 {
                    return;
                }
                // A dropped sender leaves the count fixed, so there is nothing more to wait for.
                if count.changed().await.is_err() {
                    return;
                }
            }
        })
        .await
        .is_ok();
        if finished {
            DrainOutcome::Finished
        } else {
            self.phase.send_replace(Phase::Closing);
            DrainOutcome::TimedOut
        }
    }
}

/// One counted CONNECT: its drop takes the tunnel from the count.
pub struct TunnelGuard {
    tracker: Arc<TunnelTracker>,
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        self.tracker.count.send_modify(|count| *count -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::net::TcpListener;

    fn addr(text: &str) -> SocketAddr {
        text.parse().expect("addr")
    }

    #[tokio::test]
    async fn x23_the_blind_dial_answers_through_the_second_non_local_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let live = listener.local_addr().expect("addr");
        let hole = addr("192.0.2.1:443");
        let started = Instant::now();
        let dialled: Arc<std::sync::Mutex<Vec<SocketAddr>>> = Arc::default();
        let seen = Arc::clone(&dialled);
        let opened = tokio::time::timeout(
            Duration::from_secs(3),
            open_first(
                Ok(vec![addr("127.0.0.1:443"), hole, addr("198.51.100.1:443")]),
                move |a| {
                    let seen = Arc::clone(&seen);
                    async move {
                        seen.lock().expect("seen").push(a);
                        if a == hole {
                            std::future::pending::<()>().await;
                        }
                        if is_local_ip(a.ip()) {
                            return Err(io::Error::other("a local address is never dialled"));
                        }
                        tokio::net::TcpSocket::new_v4()?.connect(live).await
                    }
                },
            ),
        )
        .await
        .expect("the dial ended within 3 s");
        assert!(opened.is_ok());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            !dialled
                .lock()
                .expect("seen")
                .contains(&addr("127.0.0.1:443"))
        );
    }

    #[tokio::test]
    async fn x23_a_resolution_of_local_addresses_only_is_local() {
        let opened = open_first(Ok(vec![addr("127.0.0.1:443")]), |_| async {
            Err(io::Error::other("never dialled"))
        })
        .await;
        assert!(matches!(opened, Err(DialFailure::Local)));
    }

    #[test]
    fn x23_a_failed_blind_dial_line_names_the_family() {
        assert_eq!(
            dial_failed_line(FailureCode::EConnRefused, Some(addr("192.0.2.1:443"))),
            "CONNECT -> 502 error ECONNREFUSED phase=connect peer=- conn=fresh target=other family=v4"
        );
        assert!(
            dial_failed_line(FailureCode::EConnRefused, Some(addr("[2001:db8::1]:443")))
                .ends_with("family=v6")
        );
        assert!(dial_failed_line(FailureCode::EConnRefused, None).ends_with("family=-"));
    }

    /// The production wiring: `dial` hands the proxy the shared constant. A real wait of that
    /// length is too slow for a test, so the call site is pinned by its text.
    #[test]
    fn x166_the_blind_dial_gives_the_proxy_the_shared_answer_deadline() {
        let source = include_str!("connect.rs");
        // Split so this test's own text is not the needle.
        let wiring = concat!(
            "dial_within(host, port, ",
            "ctx, dial::CONNECT_ANSWER_DEADLINE)"
        );
        assert!(source.contains(wiring));
    }

    #[tokio::test]
    async fn x166_a_blind_tunnel_through_a_silent_proxy_closes_in_time() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            let held = listener.accept().await;
            std::future::pending::<()>().await;
            drop(held);
        });
        let ctx = ConnectCtx {
            idle: TUNNEL_IDLE,
            log: Arc::new(|_| {}),
            env: Env::with(&[("HTTPS_PROXY", &format!("http://127.0.0.1:{port}"))]),
            dial: None,
            tunnels: TunnelTracker::new(),
            decrypt: None,
        };
        let started = Instant::now();
        let opened = tokio::time::timeout(
            Duration::from_secs(3),
            dial_within("api.z.ai", 443, &ctx, Duration::from_millis(300)),
        )
        .await
        .expect("a silent proxy ends the dial within 3 s");
        assert!(started.elapsed() >= Duration::from_millis(300));
        match opened {
            Err(DialFailure::Other(FailureCode::ETimedOut, None)) => {}
            other => panic!(
                "expected a timed-out failure naming no address: {:?}",
                other.err().map(|_| "another failure")
            ),
        }
    }
}
