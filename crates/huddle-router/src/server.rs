//! huddle-router: server.

use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::task::{Context, Poll};

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{
    ALLOW, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderName, HeaderValue, ORIGIN,
};
use hyper::{Method, Request, Response, StatusCode};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};

use crate::anthropic::client_stalled_answer;
use crate::connect::{TunnelTracker, drive_through_drain};
use crate::crashlog::Logger;
use crate::discard::{DISCARD_SLACK, DISCARD_TIME, discard};
use crate::health::{FdGauge, HEALTH_PATH, HealthFault, health_answer};
use crate::live::HistorySink;
use crate::models_guard::{PickerRefusal, picker_refusal};
use crate::upstream::{IDLE_TIMEOUT, MAX_BUF_SIZE};

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const X_CONTENT_TYPE_OPTIONS: HeaderName = HeaderName::from_static("x-content-type-options");

/// The path of the page.
pub const PAGE_PATH: &str = "/";
/// The path of the state snapshot.
pub const STATE_PATH: &str = "/huddle-router/state";
/// The path of the live feed.
pub const LIVE_PATH: &str = "/huddle-router/live";
/// The path of the history queries.
pub const HISTORY_PATH: &str = "/huddle-router/history";

/// One captured request's stored text, a dashboard read.
pub const TEXT_PATH: &str = "/huddle-router/text";

/// The path `huddle capture forget` posts to before it deletes the stored text.
pub const FORGET_PATH: &str = "/huddle-router/forget";

/// The models of a provider: a GET reads its list, a POST writes the pick. Only the dashboard
/// page, on the loopback or through a configured dashboard host, may reach it; see
/// `models_guard::picker_refusal`.
pub const MODELS_PATH: &str = "/huddle-router/models";

pub const ROUTER_NAME: &str = "huddle-router";

/// The longest a forget waits for the capture sink to answer.
const FORGET_WAIT: Duration = Duration::from_secs(10);

/// Sleep after a failed accept before accepting again; a transient failure must not end the server.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(20);

/// The least time between two accept-failure log lines.
pub const ACCEPT_LOG_EVERY: Duration = Duration::from_secs(60);

/// Logs accept failures at most once per `ACCEPT_LOG_EVERY`: at the open-file limit every
/// accept fails, many times a second.
pub struct AcceptLog {
    log: Logger,
    last: Option<Instant>,
}

impl AcceptLog {
    pub fn new(log: Logger) -> Self {
        Self { log, last: None }
    }

    /// Writes one line naming the error kind and the OS error number, unless one was written
    /// within the last `ACCEPT_LOG_EVERY` before `now`. No address or host is named.
    pub fn failed(&mut self, now: Instant, error: &io::Error) {
        let quiet = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < ACCEPT_LOG_EVERY);
        if quiet {
            return;
        }
        self.last = Some(now);
        let number = error
            .raw_os_error()
            .map(|n| format!(" (os error {n})"))
            .unwrap_or_default();
        (self.log)(format!(
            "huddle-router: accept failed: {:?}{number}",
            error.kind()
        ));
    }
}

/// A body error cuts the connection (the only honest ending once a head went out).
#[derive(Debug)]
pub struct BodyCut;

impl std::fmt::Display for BodyCut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("connection cut")
    }
}

impl std::error::Error for BodyCut {}

pub type RespBody = BoxBody<Bytes, BodyCut>;

pub type HandlerFuture = Pin<Box<dyn Future<Output = Response<RespBody>> + Send>>;

pub type Handler = Arc<dyn Fn(Request<Incoming>) -> HandlerFuture + Send + Sync>;

#[derive(Debug, Clone, Copy)]
pub struct ServerLimits {
    pub header_read: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            header_read: Duration::from_secs(125),
        }
    }
}

pub fn full_body(bytes: impl Into<Bytes>) -> RespBody {
    BoxBody::new(Full::new(bytes.into()).map_err(|_| BodyCut))
}

pub fn empty_body() -> RespBody {
    full_body(Bytes::new())
}

/// `{"type":"error","error":{"type":"<typ>","message":"<message>"}}`, compact, Content-Type application/json.
pub fn anthropic_error(status: StatusCode, typ: &str, message: &str) -> Response<RespBody> {
    // The wrapper's own type is always "error"; the detail carries the failure's type.
    let body = AnthropicError {
        typ: "error",
        error: AnthropicErrorDetail { typ, message },
    };
    // Serializing this fixed shape cannot fail; an empty body keeps the answer well-formed.
    let json = serde_json::to_string(&body).unwrap_or_default();
    json_answer(status, json)
}

#[derive(serde::Serialize)]
struct AnthropicError<'a> {
    #[serde(rename = "type")]
    typ: &'a str,
    error: AnthropicErrorDetail<'a>,
}

#[derive(serde::Serialize)]
struct AnthropicErrorDetail<'a> {
    #[serde(rename = "type")]
    typ: &'a str,
    message: &'a str,
}

/// `Content-Type: application/json`, the given compact JSON body.
pub fn json_answer(status: StatusCode, json: String) -> Response<RespBody> {
    let mut response = Response::new(full_body(json));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The request body limit of a proxied request: 64 MiB. `/mcp` has its own, `MCP_BODY_LIMIT`.
pub const BODY_LIMIT: u64 = 67_108_864;

/// What `receive_within` reserves before the first byte arrives: 64 KiB at most.
const FIRST_RESERVE: u64 = 64 * 1024;

/// A request path the router may forward: exactly one leading slash. `//host/x` would make the
/// upstream URL resolve to another host, so it is refused, and so is anything absolute.
pub fn safe_path(path_and_query: &str) -> bool {
    path_and_query.starts_with('/') && !path_and_query.starts_with("//")
}

/// `receive` with the default idle limit.
// The err side is the whole answer; the 128-byte move only happens on a failure path.
#[allow(clippy::result_large_err)]
pub async fn receive(
    req: Request<Incoming>,
    limit: u64,
) -> Result<(hyper::http::request::Parts, Bytes), Response<RespBody>> {
    receive_within(req, limit, IDLE_TIMEOUT).await
}

/// Reads the whole body, or answers why it could not be: a bad path 400, over the limit 413 (at
/// once, with the rest of the body discarded within bounds, when the Content-Length says so), a client that sends nothing for `idle` 504, a
/// body that errors cuts the connection.
// The err side is the whole answer; the 128-byte move only happens on a failure path.
#[allow(clippy::result_large_err)]
pub async fn receive_within(
    req: Request<Incoming>,
    limit: u64,
    idle: Duration,
) -> Result<(hyper::http::request::Parts, Bytes), Response<RespBody>> {
    if !safe_path(req.uri().path_and_query().map_or("", |pq| pq.as_str())) {
        return Err(anthropic_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "huddle-router router: bad request path",
        ));
    }
    let (parts, mut body) = req.into_parts();
    let length = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    // A length past the limit already proves the body cannot be taken: answer at once and close.
    // The rest of the body is discarded beside the answer, within its bounds, so a client still
    // uploading reads the 413 instead of a reset.
    if length.is_some_and(|len| len > limit) {
        tokio::spawn(discard(
            body,
            limit.saturating_add(DISCARD_SLACK),
            DISCARD_TIME,
        ));
        return Err(too_large_answer());
    }
    // The buffer holds only what has arrived: an announced length reserves at most
    // `FIRST_RESERVE` up front, so a client that announces 64 MiB and sends nothing pins no more.
    // While the bytes stay within the announced length the buffer doubles up to it and stops
    // there; a body with no length, or one that passes it, grows by `Vec`'s own doubling.
    let announced = length.filter(|&len| len >= 1);
    let mut buf = Vec::with_capacity(announced.map_or(0, |len| len.min(FIRST_RESERVE)) as usize);
    let mut size: u64 = 0;
    let mut too_large = false;
    loop {
        let frame = match tokio::time::timeout(idle, body.frame()).await {
            Err(_) => return Err(client_stalled_answer()),
            Ok(None) => break,
            Ok(Some(frame)) => frame,
        };
        let frame = match frame {
            // A drain error is ignored; the over-limit answer goes out anyway.
            Err(_) if too_large => break,
            // The client's body failed: cut the connection, nothing is delivered.
            Err(_) => return Err(cut_response()),
            Ok(frame) => frame,
        };
        let Some(datum) = frame.into_data().ok() else {
            continue;
        };
        size = size.saturating_add(datum.len() as u64);
        if size > limit {
            // A body without a length that passes the limit: nothing more is kept, and the rest
            // is drained before answering, so a client still uploading can read the 413.
            too_large = true;
            continue;
        }
        let need = buf.len() + datum.len();
        if let Some(len) = announced.filter(|&len| need as u64 <= len)
            && need > buf.capacity()
        {
            let target = (2 * buf.capacity()).max(need).min(len as usize);
            buf.reserve_exact(target - buf.len());
        }
        buf.extend_from_slice(&datum);
    }
    if too_large {
        return Err(too_large_answer());
    }
    Ok((parts, Bytes::from(buf)))
}

/// The 413 for a body over the limit; the connection closes after it.
fn too_large_answer() -> Response<RespBody> {
    let mut response = anthropic_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "request_too_large",
        "huddle-router router: request body over 64 MiB",
    );
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

/// A response whose body errors immediately: hyper closes the connection, no complete answer
/// goes out.
pub fn cut_response() -> Response<RespBody> {
    let mut response = Response::new(BoxBody::new(CutBody));
    // A status that never reads as success; the connection carries no complete answer.
    *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    response
}

/// A body that errors at its first poll.
struct CutBody;

impl hyper::body::Body for CutBody {
    type Data = Bytes;
    type Error = BodyCut;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(Some(Err(BodyCut)))
    }
}

/// The entry flow's collaborators: what CONNECT gets, what every other request gets, and where
/// the provider names for the health answer come from.
pub struct EntryCtx {
    /// `Some(port)` in production; `None` skips the Host guard in tests that bind port 0 only.
    pub port: Option<u16>,
    /// Serves CONNECT requests.
    pub connect: Handler,
    /// Serves every request that is neither CONNECT nor the health path: it reads
    /// the body with `receive` and routes it.
    pub forward: Handler,
    /// The provider names the health answer lists, read fresh per request so the
    /// list stays current.
    pub providers: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The open-file sample the health answer reports.
    pub fds: Arc<FdGauge>,
    /// The history sink whose lost rows the health answer reports; `None` reports null.
    pub history: Option<Arc<dyn HistorySink>>,
    /// Answers a GET of the page, the state, the live feed and the history; `None` leaves those
    /// paths to `forward`.
    pub admin: Option<Handler>,
    /// The hosts besides the loopback that may reach the dashboard's read-only paths, read
    /// fresh per request so a config change applies without a restart.
    pub dashboard_hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The settings files the daemon holds as broken, for the health answer.
    pub config_faults: Arc<dyn Fn() -> Vec<HealthFault> + Send + Sync>,
}

/// What a request's Host header says about who is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    /// The loopback on this port: full access.
    Local,
    /// A configured dashboard host: the admin read-only paths only.
    Admin,
    /// Anything else, a missing header included.
    Refused,
}

/// Classifies the Host header: a DNS-rebinding guard. The loopback names must carry this port;
/// a dashboard host matches bare or with this port. Compares ignore case and accept the IPv6
/// loopback.
pub fn classify_host(host: Option<&str>, port: u16, dashboard_hosts: &[String]) -> HostKind {
    let Some(host) = host else {
        return HostKind::Refused;
    };
    let host = host.to_ascii_lowercase();
    if [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .contains(&host)
    {
        return HostKind::Local;
    }
    let bare = host
        .strip_suffix(&format!(":{port}"))
        .unwrap_or(host.as_str());
    if dashboard_hosts.iter().any(|listed| listed == bare) {
        HostKind::Admin
    } else {
        HostKind::Refused
    }
}

/// The origins of this machine's dashboard page: an http loopback authority on this port.
fn loopback_origins(port: u16) -> [String; 3] {
    [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ]
}

/// True when `origin` is absent (a same-origin read sends none) or names this router: an http
/// loopback authority on this port, or a configured dashboard host over http or https.
fn origin_allowed(origin: Option<&str>, port: u16, dashboard_hosts: &[String]) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let origin = origin.to_ascii_lowercase();
    if loopback_origins(port).contains(&origin) {
        return true;
    }
    let Some(authority) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    let bare = authority
        .strip_suffix(&format!(":{port}"))
        .unwrap_or(authority);
    dashboard_hosts.iter().any(|listed| listed == bare)
}

/// An answer the entry sends itself: it never reaches the dashboard's wrapper, so it carries
/// `nosniff` here.
fn refusal(status: StatusCode, typ: &str, message: &str) -> Response<RespBody> {
    nosniff(anthropic_error(status, typ, message))
}

fn nosniff(mut response: Response<RespBody>) -> Response<RespBody> {
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn not_found() -> Response<RespBody> {
    refusal(
        StatusCode::NOT_FOUND,
        "not_found_error",
        "huddle-router: no such path",
    )
}

fn wrong_origin() -> Response<RespBody> {
    refusal(
        StatusCode::FORBIDDEN,
        "permission_error",
        "huddle-router router: wrong Origin",
    )
}

fn cross_site_refused() -> Response<RespBody> {
    refusal(
        StatusCode::FORBIDDEN,
        "permission_error",
        "huddle-router router: cross-site read",
    )
}

fn only_get_and_post() -> Response<RespBody> {
    let mut response = refusal(
        StatusCode::METHOD_NOT_ALLOWED,
        "invalid_request_error",
        "huddle-router router: only GET and POST",
    );
    response
        .headers_mut()
        .insert(ALLOW, HeaderValue::from_static("GET, POST"));
    response
}

fn json_only() -> Response<RespBody> {
    refusal(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "invalid_request_error",
        "huddle-router router: JSON only",
    )
}

fn wrong_host() -> Response<RespBody> {
    refusal(
        StatusCode::MISDIRECTED_REQUEST,
        "invalid_request_error",
        "huddle-router router: wrong Host",
    )
}

/// True when the browser says another site started this request. Fetch metadata is a forbidden
/// header name, so a page cannot forge or drop it; curl and the CLI send none.
fn cross_site(req: &Request<Incoming>) -> bool {
    req.headers()
        .get(SEC_FETCH_SITE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
}

/// The refusal for a request to `MODELS_PATH` that does not come from the dashboard page, on the
/// loopback or through a configured dashboard host, or `None` when it does: the rule is
/// `models_guard::picker_refusal`.
fn models_refusal(
    req: &Request<Incoming>,
    port: u16,
    dashboard_hosts: &[String],
) -> Option<Response<RespBody>> {
    let refusal = picker_refusal(req.method(), req.headers(), port, dashboard_hosts)?;
    Some(match refusal {
        PickerRefusal::WrongHost => wrong_host(),
        PickerRefusal::OnlyGetAndPost => only_get_and_post(),
        PickerRefusal::WrongOrigin => wrong_origin(),
        PickerRefusal::CrossSite => cross_site_refused(),
        PickerRefusal::JsonOnly => json_only(),
    })
}

/// Serves a request to `MODELS_PATH`: the admin handler gets it only when `models_refusal`
/// passes it, and nothing to this path is forwarded. With no port the Host and Origin cannot be
/// checked, so the request is refused.
async fn models_answer(req: Request<Incoming>, ctx: &EntryCtx) -> Response<RespBody> {
    let Some(port) = ctx.port else {
        return wrong_origin();
    };
    if let Some(refused) = models_refusal(&req, port, &(ctx.dashboard_hosts)()) {
        return refused;
    }
    match &ctx.admin {
        Some(admin) => admin(req).await,
        None => not_found(),
    }
}

/// True for the only requests a dashboard host may make: a GET of the page, the state, the live
/// feed or the history.
fn is_admin_read(req: &Request<Incoming>) -> bool {
    req.method() == Method::GET
        && matches!(
            req.uri().path(),
            PAGE_PATH | STATE_PATH | LIVE_PATH | HISTORY_PATH | TEXT_PATH
        )
}

/// Asks for no text to be stored for the requests being served now. The receiver answers once
/// that holds; `None` means nothing holds any text.
pub type Forget = Arc<dyn Fn() -> Option<oneshot::Receiver<()>> + Send + Sync>;

/// `inner` with `FORGET_PATH` answered here, so nothing on that path is forwarded. The entry's
/// Host guard runs first and lets only a loopback POST through to `inner`. The path changes
/// state, so it is stricter than the dashboard's reads: see `forget_refusal`. The body is
/// never read.
pub fn forget_handler(inner: Handler, forget: Forget) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        // Every other request gets the inner handler's own future, with nothing added.
        if req.uri().path() != FORGET_PATH {
            return inner(req);
        }
        let refused = forget_refusal(&req);
        let forget = Arc::clone(&forget);
        Box::pin(async move {
            match refused {
                Some(answer) => answer,
                None => forget_answer(forget(), FORGET_WAIT).await,
            }
        })
    })
}

/// Why a request may not forget: only a POST with no `Origin` and no fetch metadata but `none`
/// may. A browser puts one of them on every POST a page makes, and the CLI sends neither.
fn forget_refusal(req: &Request<Incoming>) -> Option<Response<RespBody>> {
    if req.method() != Method::POST {
        return Some(not_found());
    }
    if req.headers().contains_key(ORIGIN) {
        return Some(wrong_origin());
    }
    req.headers()
        .get_all(SEC_FETCH_SITE)
        .iter()
        .any(|site| !site.as_bytes().eq_ignore_ascii_case(b"none"))
        .then(cross_site_refused)
}

/// 200 once the sink has answered, or at once when nothing holds any text; 503 when no answer
/// came within `wait`.
async fn forget_answer(done: Option<oneshot::Receiver<()>>, wait: Duration) -> Response<RespBody> {
    if let Some(done) = done
        && !matches!(tokio::time::timeout(wait, done).await, Ok(Ok(())))
    {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "huddle-router router: the captured text was not forgotten",
        );
    }
    nosniff(json_answer(StatusCode::OK, r#"{"forgotten":true}"#.into()))
}

/// The entry flow: CONNECT first, then the models path (`models_answer`, its own guard), then
/// the Host guard (a dashboard host stops here unless it asks for a dashboard read), then the
/// health path (never forwarded), then the dashboard's
/// paths, then forward.
pub fn entry_handler(ctx: Arc<EntryCtx>) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        let ctx = ctx.clone();
        Box::pin(async move {
            // A CONNECT names the tunnel's target in the authority, so the Host guard cannot
            // apply to it; only a proxy client sends one.
            if req.method() == Method::CONNECT {
                return (ctx.connect)(req).await;
            }
            if req.uri().path() == MODELS_PATH {
                return models_answer(req, &ctx).await;
            }
            if let Some(port) = ctx.port {
                let host = req.headers().get(HOST).and_then(|v| v.to_str().ok());
                match classify_host(host, port, &(ctx.dashboard_hosts)()) {
                    HostKind::Local => {}
                    HostKind::Admin if is_admin_read(&req) => {}
                    HostKind::Admin | HostKind::Refused => return wrong_host(),
                }
                let path = req.uri().path();
                // The live feed and the text are the dashboard paths a page opens cross-origin,
                // so their Origin is checked too.
                if matches!(path, LIVE_PATH | TEXT_PATH) {
                    // `to_str` takes only printable ASCII, space and tab; an Origin with any other byte is
                    // refused like a wrong one.
                    let origin = match req.headers().get(ORIGIN).map(HeaderValue::to_str) {
                        None => None,
                        Some(Ok(origin)) => Some(origin),
                        Some(Err(_)) => return wrong_origin(),
                    };
                    if !origin_allowed(origin, port, &(ctx.dashboard_hosts)()) {
                        return wrong_origin();
                    }
                }
                // A browser read another site started is served only to a page whose Origin is
                // on the allow-list; a cross-site read with no Origin (a no-cors GET) is refused.
                if matches!(path, STATE_PATH | LIVE_PATH | HISTORY_PATH | TEXT_PATH)
                    && cross_site(&req)
                {
                    let listed = req
                        .headers()
                        .get(ORIGIN)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|o| origin_allowed(Some(o), port, &(ctx.dashboard_hosts)()));
                    if !listed {
                        return cross_site_refused();
                    }
                }
            }
            // The health path is answered here, whatever the method: nothing is forwarded from it.
            if req.uri().path() == HEALTH_PATH {
                if req.method() == Method::GET {
                    let dropped = ctx.history.as_ref().map(|sink| sink.dropped());
                    return health_answer(
                        &(ctx.providers)(),
                        &ctx.fds,
                        dropped,
                        &(ctx.config_faults)(),
                    );
                }
                return not_found();
            }
            if let Some(admin) = &ctx.admin {
                let path = req.uri().path();
                if req.method() == Method::GET
                    && matches!(
                        path,
                        PAGE_PATH | STATE_PATH | LIVE_PATH | HISTORY_PATH | TEXT_PATH
                    )
                {
                    return admin(req).await;
                }
                if matches!(path, STATE_PATH | LIVE_PATH | HISTORY_PATH | TEXT_PATH) {
                    return not_found();
                }
            }
            (ctx.forward)(req).await
        })
    })
}

/// Binds `127.0.0.1:port`.
pub async fn bind(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await
}

/// Serves `listener` until `stop` becomes true, then stops accepting and returns. Connections
/// already open keep running.
pub async fn serve(
    listener: TcpListener,
    handler: Handler,
    limits: ServerLimits,
    stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let log: Logger = Arc::new(|_| {});
    serve_tracked(listener, handler, limits, stop, TunnelTracker::new(), log).await
}

/// [`serve`], counting every connection in `tracker`: a drain closes the idle ones at once,
/// waits for the ones with a request in flight, and drops what is left at its deadline.
pub async fn serve_tracked(
    listener: TcpListener,
    handler: Handler,
    limits: ServerLimits,
    mut stop: watch::Receiver<bool>,
    tracker: Arc<TunnelTracker>,
    log: Logger,
) -> io::Result<()> {
    let mut accept_log = AcceptLog::new(log);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _addr) = match accepted {
                    Ok(conn) => conn,
                    // An accept error is transient (EMFILE and friends): back off, keep serving.
                    Err(error) => {
                        accept_log.failed(Instant::now(), &error);
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                let handler = handler.clone();
                let guard = tracker.track();
                let phase_rx = tracker.phase_signal();
                tokio::spawn(async move {
                    let _guard = guard;
                    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                        let handler = handler.clone();
                        async move { Ok::<_, Infallible>(handler(req).await) }
                    });
                    // One timer covers the header read and the keep-alive idle: an idle connection
                    // closes at the header limit, and a request in flight has no read or write timeout.
                    let mut conn = hyper::server::conn::http1::Builder::new()
                        .timer(hyper_util::rt::TokioTimer::new())
                        .header_read_timeout(limits.header_read)
                        .keep_alive(true)
                        .max_buf_size(MAX_BUF_SIZE)
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                        .with_upgrades();
                    drive_through_drain(&mut conn, phase_rx, |conn| conn.graceful_shutdown()).await;
                });
            }
            _ = wait_stop(&mut stop) => return Ok(()),
        }
    }
}

async fn wait_stop(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|v| *v).await.is_err() {
        // A dropped sender means nobody can stop this server, so it never fires.
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["hub.raouf.me".to_string()]
    }

    #[tokio::test]
    async fn x212_a_forget_answers_ok_only_once_the_recorder_has() {
        let wait = Duration::from_millis(20);
        let (ack, done) = oneshot::channel();
        ack.send(()).unwrap();
        for done in [None, Some(done)] {
            let answer = forget_answer(done, wait).await;
            assert_eq!(answer.status(), StatusCode::OK);
        }
        let (gone, done_gone) = oneshot::channel::<()>();
        drop(gone);
        let (_silent, done_silent) = oneshot::channel::<()>();
        for done in [done_gone, done_silent] {
            let answer = forget_answer(Some(done), wait).await;
            assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(answer.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
    }

    #[test]
    fn the_loopback_names_need_this_port_in_any_case() {
        for host in ["127.0.0.1:4835", "LOCALHOST:4835", "[::1]:4835"] {
            assert_eq!(classify_host(Some(host), 4835, &hosts()), HostKind::Local);
        }
        assert_eq!(
            classify_host(Some("127.0.0.1"), 4835, &hosts()),
            HostKind::Refused
        );
        assert_eq!(
            classify_host(Some("127.0.0.1:1"), 4835, &hosts()),
            HostKind::Refused
        );
    }

    #[test]
    fn a_listed_host_matches_bare_or_with_this_port_in_any_case() {
        for host in ["hub.raouf.me", "HUB.raouf.me", "hub.raouf.me:4835"] {
            assert_eq!(classify_host(Some(host), 4835, &hosts()), HostKind::Admin);
        }
    }

    #[test]
    fn an_unlisted_host_a_wrong_port_and_no_header_are_refused() {
        for host in [
            Some("hub.raouf.me:9999"),
            Some("other.example"),
            Some(""),
            None,
        ] {
            assert_eq!(classify_host(host, 4835, &hosts()), HostKind::Refused);
        }
        assert_eq!(
            classify_host(Some("hub.raouf.me"), 4835, &[]),
            HostKind::Refused
        );
    }
}
