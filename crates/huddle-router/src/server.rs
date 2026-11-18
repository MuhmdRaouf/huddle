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
    ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderValue, ORIGIN,
};
use hyper::{Method, Request, Response, StatusCode};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::anthropic::client_stalled_answer;
use crate::connect::{TunnelTracker, drive_through_drain};
use crate::crashlog::Logger;
use crate::dashboard::{Dashboard, HISTORY_PATH, LIVE_PATH, PAGE_PATH, STATE_PATH};
use crate::health::{FdGauge, HEALTH_PATH, health_answer};
use crate::upstream::IDLE_TIMEOUT;

pub const ROUTER_NAME: &str = "huddle-router";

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

/// Reads the whole body, or answers why it could not be: a bad path 400, over the limit 413, a
/// client that sends nothing for `idle` 504, a body that errors cuts the connection.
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
    // The buffer holds only what has arrived: an announced length reserves at most
    // `FIRST_RESERVE` up front, so a client that announces 64 MiB and sends nothing pins no more.
    // While the bytes stay within the announced length the buffer doubles up to it and stops
    // there; a body with no length, or one that passes it, grows by `Vec`'s own doubling.
    let announced = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&len| (1..=limit).contains(&len));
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
            // Past the limit nothing is kept; the rest is drained before answering, so a client
            // still uploading can read the 413.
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
        let mut response = anthropic_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "huddle-router router: request body over 64 MiB",
        );
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
        return Err(response);
    }
    Ok((parts, Bytes::from(buf)))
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
    /// The page, the state and the live feed; `None` leaves those paths to `forward`.
    pub dashboard: Option<Arc<Dashboard>>,
    /// The hosts besides the loopback that may reach the dashboard's read-only paths, read
    /// fresh per request so a config change applies without a restart.
    pub dashboard_hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

/// What a request's Host header says about who is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    /// The loopback on this port: full access.
    Local,
    /// A configured dashboard host: the dashboard's read-only paths only.
    Dashboard,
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
        HostKind::Dashboard
    } else {
        HostKind::Refused
    }
}

/// True when `origin` is absent (a same-origin read sends none) or names this router: an http
/// loopback authority on this port, or a configured dashboard host over http or https.
fn origin_allowed(origin: Option<&str>, port: u16, dashboard_hosts: &[String]) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let origin = origin.to_ascii_lowercase();
    let own = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    if own.contains(&origin) {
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

fn wrong_origin() -> Response<RespBody> {
    anthropic_error(
        StatusCode::FORBIDDEN,
        "permission_error",
        "huddle-router router: wrong Origin",
    )
}

fn wrong_host() -> Response<RespBody> {
    anthropic_error(
        StatusCode::MISDIRECTED_REQUEST,
        "invalid_request_error",
        "huddle-router router: wrong Host",
    )
}

/// True for the only requests a dashboard host may make: a GET of the page, the state or the
/// live feed.
fn is_dashboard_read(req: &Request<Incoming>) -> bool {
    req.method() == Method::GET
        && matches!(
            req.uri().path(),
            PAGE_PATH | STATE_PATH | LIVE_PATH | HISTORY_PATH
        )
}

/// The entry flow: CONNECT first, then the Host guard (a dashboard host stops here unless it
/// asks for a dashboard read), then the health path (never forwarded), then the dashboard's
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
            if let Some(port) = ctx.port {
                let host = req.headers().get(HOST).and_then(|v| v.to_str().ok());
                match classify_host(host, port, &(ctx.dashboard_hosts)()) {
                    HostKind::Local => {}
                    HostKind::Dashboard if is_dashboard_read(&req) => {}
                    HostKind::Dashboard | HostKind::Refused => return wrong_host(),
                }
                // The live feed is the one dashboard path a page opens cross-origin, so its
                // Origin is checked too.
                if req.uri().path() == LIVE_PATH {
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
            }
            // The health path is answered here, whatever the method: nothing is forwarded from it.
            if req.uri().path() == HEALTH_PATH {
                if req.method() == Method::GET {
                    return health_answer(&(ctx.providers)(), &ctx.fds);
                }
                return anthropic_error(
                    StatusCode::NOT_FOUND,
                    "not_found_error",
                    "huddle-router: no such path",
                );
            }
            if let Some(dashboard) = &ctx.dashboard
                && let Some(answer) = dashboard_answer(dashboard, &req).await
            {
                return answer;
            }
            (ctx.forward)(req).await
        })
    })
}

/// What the `/state` query string asks for: `recent=0` (no recent rows), `quota=refresh` and
/// `harnesses=fresh`, as `&`-separated pairs in any order. Other pairs are ignored.
#[derive(Debug, Default, PartialEq, Eq)]
struct StateQuery {
    slim: bool,
    quota_refresh: bool,
    fresh_harnesses: bool,
}

impl StateQuery {
    fn parse(query: Option<&str>) -> StateQuery {
        let mut parsed = StateQuery::default();
        for pair in query.unwrap_or("").split('&') {
            match pair {
                "recent=0" => parsed.slim = true,
                "quota=refresh" => parsed.quota_refresh = true,
                "harnesses=fresh" => parsed.fresh_harnesses = true,
                _ => {}
            }
        }
        parsed
    }
}

/// The dashboard's answer for this request, or none when it is not a dashboard path. A bare
/// `GET /` is the page; a wrong method on the state and live paths is a 404, as on health.
async fn dashboard_answer(
    dashboard: &Arc<Dashboard>,
    req: &Request<Incoming>,
) -> Option<Response<RespBody>> {
    let get = req.method() == Method::GET;
    match req.uri().path() {
        PAGE_PATH if get => {
            let accept = req
                .headers()
                .get(ACCEPT_ENCODING)
                .and_then(|v| v.to_str().ok());
            Some(dashboard.page_answer(accept))
        }
        STATE_PATH if get => {
            let query = StateQuery::parse(req.uri().query());
            Some(if query.quota_refresh {
                dashboard.state_answer_with_quota().await
            } else if query.slim {
                dashboard.state_slim_answer_hinted(query.fresh_harnesses)
            } else {
                dashboard.state_answer_hinted(query.fresh_harnesses)
            })
        }
        LIVE_PATH if get => Some(dashboard.live_answer(req.uri().query() == Some("recent=0"))),
        HISTORY_PATH if get => Some(
            dashboard
                .history_answer(req.uri().query().unwrap_or(""))
                .await,
        ),
        STATE_PATH | LIVE_PATH | HISTORY_PATH => Some(anthropic_error(
            StatusCode::NOT_FOUND,
            "not_found_error",
            "huddle-router: no such path",
        )),
        _ => None,
    }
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

    #[test]
    fn x2_state_query_parses_the_hint() {
        let parsed = |q| StateQuery::parse(Some(q));
        assert_eq!(
            parsed("recent=0&harnesses=fresh"),
            StateQuery {
                slim: true,
                fresh_harnesses: true,
                ..StateQuery::default()
            }
        );
        assert_eq!(
            parsed("harnesses=fresh"),
            StateQuery {
                fresh_harnesses: true,
                ..StateQuery::default()
            }
        );
        assert_eq!(
            parsed("recent=0"),
            StateQuery {
                slim: true,
                ..StateQuery::default()
            }
        );
        assert_eq!(
            parsed("quota=refresh"),
            StateQuery {
                quota_refresh: true,
                ..StateQuery::default()
            }
        );
        assert_eq!(StateQuery::parse(None), StateQuery::default());
    }

    fn hosts() -> Vec<String> {
        vec!["hub.raouf.me".to_string()]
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
            assert_eq!(
                classify_host(Some(host), 4835, &hosts()),
                HostKind::Dashboard
            );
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
