//! huddle-router: dispatch.
//!
//! The router itself: it reads the model off the body, picks the lane or Anthropic, and wires
//! the entry handler, the CONNECT handler, the Anthropic path and the lanes together.

use crate::answer_facts::{self, AnswerFacts};
use crate::answer_stats::AnswerStats;
use crate::anthropic::{
    AnswerOutcome, AnswerTap, AnthropicPath, OutcomeHook, PassCtx, StreamedRoute, UpstreamFailure,
    WholeRoute, anthropic_line, failure_line, is_event_stream, is_model_request,
    pass_through_handler,
};
use crate::body::model_of;
use crate::capture::ids::CaptureIds;
use crate::capture::tap::{AnswerCaptureTap, AnswerHead, RequestTap};
use crate::capture::{CaptureMsg, CaptureSink};
use crate::connect::{ConnectCtx, Decrypt, TunnelTracker, Warm, connect_handler};
use crate::crashlog::is_event;
use crate::health::{FdGauge, HealthFault};
use crate::keycache::sources_for;
use crate::lane::{Lane, LaneError, Logger, identity_only, respond};
use crate::live::{ByteClock, Finish, HistorySink, LiveState, RequestStart};
pub use crate::probe::ProbeTiming;
use crate::probe::{self, ProbeHandle, ProbeTarget};
use crate::refusal::held_lanes_answer;
use crate::route_table::RouteTable;
use crate::router_events::{PathFailing, PathRecovery};
use crate::server::{
    BODY_LIMIT, EntryCtx, HISTORY_PATH, Handler, LIVE_PATH, RespBody, STATE_PATH, ServerLimits,
    TEXT_PATH, cut_response, entry_handler, forget_handler, receive_within,
};
use crate::sse::Usage;
use crate::telemetry::Telemetry;
use crate::trace::Trace;
use crate::upstream::{
    FailureCode, IDLE_TIMEOUT, RequestBody, RootsSource, UpstreamAnswer, UpstreamClient, WarmEnd,
    log_failures,
};
use huddle_catalog::providers::{provider_by_id, provider_ids};
use huddle_catalog::routing::Route;
use huddle_config::clock::now_ms;
use huddle_config::{env::Env, paths::Paths};
use huddle_pki::leaf::LeafCache;
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use hyper::http::request::Parts;
use hyper::{Method, Response, Uri};
use rustls::RootCertStore;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::Instant;

/// The path of a model request the dashboard lists.
const MESSAGES_PATH: &str = "/v1/messages";

/// The header Claude Code names its session in.
const SESSION_HEADER: &str = "x-claude-code-session-id";

/// How close together three failures mean a failing Anthropic path.
const FAIL_WINDOW_MS: u64 = 60_000;

/// How long one raise keeps the next one quiet.
const RAISE_QUIET_MS: u64 = 5 * 60_000;

/// The Anthropic path's failure streak: three upstream failures within a minute mean the path
/// is failing, and the first success after a raise means it recovered. A few integers the
/// caller keeps under its own lock, so counting stays off the request path.
#[derive(Default)]
pub struct FailStreak {
    count: u32,
    first_at: u64,
    raised: bool,
    raised_at: u64,
    /// Failures since the last success, and when the first of them came.
    run_failures: u32,
    run_since: u64,
}

/// What a recovery reports: how long the path was down and how many requests failed.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovery {
    pub down_ms: u64,
    pub failed: u32,
}

impl FailStreak {
    /// Counts one failure at `now`. True when this failure is the third within a minute of its
    /// run and the last raise is five minutes old or more.
    pub fn fail(&mut self, now: u64) -> bool {
        if self.run_failures == 0 {
            self.run_since = now;
        }
        self.run_failures += 1;
        if now.saturating_sub(self.first_at) > FAIL_WINDOW_MS {
            self.count = 1;
            self.first_at = now;
        } else {
            self.count += 1;
        }
        if self.count != 3 {
            return false;
        }
        if self.raised && now.saturating_sub(self.raised_at) < RAISE_QUIET_MS {
            return false;
        }
        self.raised = true;
        self.raised_at = now;
        true
    }

    /// When the failing run began and how many requests it has cost, while the path is raised.
    pub fn failing(&self) -> Option<(u64, u32)> {
        self.raised.then_some((self.run_since, self.run_failures))
    }

    /// Counts one success and resets the run. Some only for the first success after a raise.
    pub fn ok(&mut self, now: u64) -> Option<Recovery> {
        self.count = 0;
        let recovery = Recovery {
            down_ms: now.saturating_sub(self.run_since),
            failed: self.run_failures,
        };
        self.run_failures = 0;
        if !self.raised {
            return None;
        }
        self.raised = false;
        Some(recovery)
    }
}

/// `6m 56s`, `1h 02m 03s`, `12s`.
fn human_duration(ms: u64) -> String {
    let secs = ms / 1000;
    let (hours, minutes, seconds) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// The router's timings a test may shorten, the probe's rounds and the upstream silence budget,
/// and whether the API host is offered HTTP/2 (`[router] http2`).
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    pub probe: ProbeTiming,
    pub idle: std::time::Duration,
    pub http2: bool,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning {
            probe: ProbeTiming::default(),
            idle: IDLE_TIMEOUT,
            http2: true,
        }
    }
}

/// The OS trust store as roots; a certificate that does not parse is skipped and logged. No
/// usable root is an error, never an empty store.
pub fn read_os_roots(log: &dyn Fn(String)) -> Result<RootCertStore, String> {
    let loaded = rustls_native_certs::load_native_certs();
    for error in &loaded.errors {
        log(format!(
            "huddle-router: reading the OS trust store failed: {error}"
        ));
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(loaded.certs);
    if roots.is_empty() {
        return Err(match loaded.errors.first() {
            Some(error) => format!("reading the OS trust store failed: {error}"),
            None => "the OS trust store holds no usable certificate".to_owned(),
        });
    }
    Ok(roots)
}

/// The OS trust store as the roots of a client that only needs them once; empty when it cannot
/// be read.
pub fn os_roots(log: &dyn Fn(String)) -> RootCertStore {
    read_os_roots(log).unwrap_or_else(|_| RootCertStore::empty())
}

/// The router's fixed wiring: the environment, the paths, the port, the Anthropic origin,
/// where the metadata lines go, the history sink when finished requests are recorded, the hosts
/// besides the loopback that may reach the admin paths, and the `/mcp` mount when there is one.
pub struct RouterConfig {
    pub env: Env,
    pub paths: Paths,
    pub port: u16,
    pub anthropic_url: hyper::Uri,
    pub log: Logger,
    pub history: Option<Arc<dyn HistorySink>>,
    /// The hosts besides the loopback that may reach the admin paths, read fresh per request.
    pub dashboard_hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Mounts `/mcp` on the forward handler; `None` serves no MCP endpoint.
    pub mcp: Option<McpMount>,
}

/// A wrapper that takes the forward handler and returns it with `/mcp` mounted.
pub type McpMount = Arc<dyn Fn(Handler) -> Handler + Send + Sync>;

/// The router: one set of provider lanes, the Anthropic path for every model no lane claims,
/// and the entry wiring that serves both.
pub struct Router {
    lanes: Arc<RwLock<Arc<Vec<Arc<Lane>>>>>,
    routes: Arc<RwLock<Arc<RouteTable>>>,
    client: Arc<UpstreamClient>,
    anthropic: Arc<AnthropicPath>,
    whole_route: WholeRoute,
    env: Env,
    paths: Paths,
    port: u16,
    log: Logger,
    live: Arc<LiveState>,
    dashboard_hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    mcp: Option<McpMount>,
    tunnels: Arc<TunnelTracker>,
    connections: Arc<TunnelTracker>,
    fds: Arc<FdGauge>,
    /// The sink finished requests go to; the health answer reports the rows it lost.
    history: Option<Arc<dyn HistorySink>>,
    /// Whether capture is on; the daemon flips it when `[capture]` changes.
    capture: Arc<AtomicBool>,
    /// Set once by the daemon at start; without it no request gets an id.
    capture_ids: OnceLock<CaptureIds>,
    /// Set once by the daemon at start; without it no request body is tapped.
    capture_sink: OnceLock<Arc<dyn CaptureSink>>,
    /// The settings file whose fault holds every lane, while one does; read only when a
    /// provider model finds no lane.
    held: RwLock<Option<&'static str>>,
    /// The settings files the daemon holds as broken, as the health answer reports them.
    config_faults: Arc<RwLock<Vec<HealthFault>>>,
}

impl Router {
    /// Lanes for the given enabled providers; the rest of the wiring is fixed.
    pub fn new(config: RouterConfig, enabled: &[String]) -> Arc<Router> {
        Router::with_tuning(config, enabled, Tuning::default())
    }

    /// Like `new`, with the probe and silence timings set by the caller.
    pub fn with_tuning(config: RouterConfig, enabled: &[String], tuning: Tuning) -> Arc<Router> {
        Router::build(config, enabled, tuning, |log| {
            let log = Arc::clone(log);
            Arc::new(move || read_os_roots(&*log))
        })
    }

    /// Like `with_tuning`, with the source of the upstream trust roots set by the caller. The
    /// roots are read when the first upstream TLS connection needs them, never at build.
    pub fn with_roots(
        config: RouterConfig,
        enabled: &[String],
        tuning: Tuning,
        roots: RootsSource,
    ) -> Arc<Router> {
        Router::build(config, enabled, tuning, move |_| roots)
    }

    /// The wiring. `roots_of` makes the roots source from the router's own log, so a failed read
    /// reaches the log and the dashboard events.
    fn build(
        config: RouterConfig,
        enabled: &[String],
        tuning: Tuning,
        roots_of: impl FnOnce(&Logger) -> RootsSource,
    ) -> Arc<Router> {
        let live = Arc::new(match config.history.clone() {
            Some(sink) => LiveState::with_sink(now_ms(), sink),
            None => LiveState::new(now_ms()),
        });
        let log = events_noted(config.log, &live);
        let roots = log_failures(roots_of(&log), Arc::clone(&log));
        let client = Arc::new(
            UpstreamClient::lazy(config.env.clone(), tuning.idle, roots)
                .with_api_host(&config.anthropic_url)
                .with_http2(tuning.http2),
        );
        let tunnels = TunnelTracker::new();
        let connections = TunnelTracker::new();

        // One line per raise and one per recovery: the third failure in a minute names the
        // code, the phase and its fix hint, the first success after a raise names the recovery.
        let on_outcome = failure_hook(&log, &config.anthropic_url, tuning.probe, Arc::clone(&live));

        // Inside a decrypted conversation every non-model request rides to the Anthropic
        // origin unchanged.
        let pass_through = pass_through_handler(Arc::new(PassCtx {
            client: Arc::clone(&client),
            target: config.anthropic_url.clone(),
            body_limit: BODY_LIMIT,
            note: pass_note(Arc::clone(&log)),
            on_outcome: Some(Arc::clone(&on_outcome)),
        }));

        let built = build_lanes(&config.env, &config.paths, &client, &log, enabled);
        let routes = Arc::new(RwLock::new(Arc::new(RouteTable::from_lanes(&built))));
        let lanes = Arc::new(RwLock::new(Arc::new(built)));

        // The route decision reads the lane set fresh on every request, so a reload swaps what
        // the next request sees; the routes themselves never decide again.
        Arc::new_cyclic(|router: &Weak<Router>| {
            let route_of: Arc<dyn Fn(&str) -> Route + Send + Sync> = {
                let routes = Arc::clone(&routes);
                Arc::new(move |model: &str| current_routes(&routes).decide(model))
            };
            let streamed_route: StreamedRoute = {
                let router = Weak::clone(router);
                Arc::new(move |parts, body, provider, model| {
                    let router = Weak::clone(&router);
                    Box::pin(async move {
                        let Some(router) = router.upgrade() else {
                            return cut_response();
                        };
                        match lane_by_id(&router.lanes, provider) {
                            Some(lane) => {
                                let events = RequestEvents::from_parts(&parts);
                                events.track(lane.provider().id, &model);
                                lane.forward_streamed(parts, body, &model).await
                            }
                            None => {
                                router.no_lane(&RequestEvents::from_parts(&parts), provider, &model)
                            }
                        }
                    })
                })
            };
            let whole_route: WholeRoute = {
                let router = Weak::clone(router);
                Arc::new(move |parts, body, decided| {
                    let router = Weak::clone(&router);
                    Box::pin(async move {
                        let Some(router) = router.upgrade() else {
                            return cut_response();
                        };
                        let model = model_of(&body);
                        let method = parts.method.as_str().to_owned();
                        let path = parts.uri.path().to_owned();
                        // A request routed on its head arrives decided; one that skipped the
                        // head decides here, once.
                        let route = decided
                            .unwrap_or_else(|| current_routes(&router.routes).decide(&model));
                        let events = RequestEvents::from_parts(&parts);
                        match route {
                            Route::Lane(provider) => match lane_by_id(&router.lanes, provider.id) {
                                Some(lane) => {
                                    events.track(provider.id, &model);
                                    lane.forward(parts, body, &model).await
                                }
                                None => router.no_lane(&events, provider.id, &model),
                            },
                            Route::Anthropic => {
                                events.track("anthropic", &model);
                                let answer = router.anthropic.forward_whole(parts, body).await;
                                (router.log)(anthropic_line(&method, &path, &model, &answer));
                                answer
                            }
                        }
                    })
                })
            };
            let anthropic = Arc::new(AnthropicPath {
                client: Arc::clone(&client),
                target: config.anthropic_url.clone(),
                body_limit: BODY_LIMIT,
                route_of,
                streamed_route,
                whole_route: Arc::clone(&whole_route),
                pass_through,
                on_outcome: Some(on_outcome),
                log: Some(Arc::clone(&log)),
            });
            Router {
                lanes,
                routes,
                client,
                anthropic,
                whole_route,
                env: config.env,
                paths: config.paths,
                port: config.port,
                log,
                live,
                dashboard_hosts: config.dashboard_hosts,
                mcp: config.mcp,
                tunnels,
                connections,
                fds: Arc::default(),
                history: config.history,
                capture: Arc::default(),
                capture_ids: OnceLock::new(),
                capture_sink: OnceLock::new(),
                held: RwLock::new(None),
                config_faults: Arc::default(),
            }
        })
    }

    /// The router's log: every event line it takes also reaches the dashboard's recent events.
    pub fn logger(&self) -> Logger {
        Arc::clone(&self.log)
    }

    /// Files an event line the caller already logged, such as the start line written before the
    /// router existed, in the dashboard's recent events.
    pub fn note_event(&self, line: &str) {
        self.live.note_event(now_ms(), line);
    }

    /// The pre-dial a decrypted tunnel starts: one connection to the Anthropic host, pooled for
    /// the first request.
    fn api_warm(&self) -> Warm {
        warm_api(
            Arc::clone(&self.client),
            self.anthropic.target.clone(),
            Arc::clone(&self.log),
        )
    }

    /// The router's entry handler: CONNECT first, then the Host guard, then the health answer,
    /// then the admin handler's paths when there is one, then the forwarded request. The handler
    /// holds the router, so serving keeps it alive.
    pub fn handler(self: &Arc<Self>, admin: Option<Handler>) -> Handler {
        let connect = connect_handler(Arc::new(ConnectCtx {
            env: self.env.clone(),
            dial: None,
            log: Arc::clone(&self.log),
            idle: self.client.idle(),
            tunnels: Arc::clone(&self.tunnels),
            decrypt: Some(Arc::new(
                Decrypt::new(
                    Arc::new(LeafCache::new(
                        self.paths.ca_dir.clone(),
                        pass_note(Arc::clone(&self.log)),
                    )),
                    self.intercept_with_context(),
                    ServerLimits::default(),
                )
                .with_warm(self.api_warm()),
            )),
        }));
        let router = Arc::clone(self);
        let forward: Handler = Arc::new(move |req| {
            let router = Arc::clone(&router);
            Box::pin(async move {
                let started = Instant::now();
                let (method, path) = (req.method().to_string(), req.uri().path().to_owned());
                match receive_within(req, BODY_LIMIT, router.client.idle()).await {
                    Ok((mut parts, body)) => {
                        let context = router.context(
                            started,
                            &parts.method,
                            parts.uri.path(),
                            &parts.headers,
                        );
                        if let Some(mut tap) = context.request_tap() {
                            tap.chunk(&body);
                        }
                        parts.extensions.insert(context);
                        // Nothing routed this request on a head; the whole route decides once.
                        (router.whole_route)(parts, body, None).await
                    }
                    Err(answer) => {
                        // A body that stopped moving is logged like the same stall on a lane.
                        if answer.extensions().get::<UpstreamFailure>().is_some() {
                            (router.log)(failure_line(&method, &path, "", "-", &answer));
                        }
                        answer
                    }
                }
            })
        });
        let forward = match &self.mcp {
            Some(mount) => mount(forward),
            None => forward,
        };
        let forward = {
            let router = Arc::clone(self);
            forget_handler(forward, Arc::new(move || router.forget_captured()))
        };
        let providers: Arc<dyn Fn() -> Vec<String> + Send + Sync> = {
            let router = Arc::clone(self);
            Arc::new(move || router.providers())
        };
        let entry = entry_handler(Arc::new(EntryCtx {
            port: Some(self.port),
            connect,
            forward,
            providers,
            fds: Arc::clone(&self.fds),
            history: self.history.clone(),
            admin,
            dashboard_hosts: Arc::clone(&self.dashboard_hosts),
            config_faults: {
                let faults = Arc::clone(&self.config_faults);
                Arc::new(move || {
                    faults
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                })
            },
        }));
        logged_admin(entry, Arc::clone(&self.log))
    }

    /// The decrypted conversation's handler. A model request carries its context from the
    /// moment it arrives, before its body is read, as a plain-HTTP one does.
    fn intercept_with_context(self: &Arc<Self>) -> Handler {
        let intercept = Arc::clone(&self.anthropic).intercept_handler();
        let router = Arc::clone(self);
        Arc::new(move |mut req| {
            if is_model_request(&req) {
                let context = router.context(
                    Instant::now(),
                    req.method(),
                    req.uri().path(),
                    req.headers(),
                );
                req.extensions_mut().insert(context);
            }
            intercept(req)
        })
    }

    /// The context of a request that just arrived. A `POST /v1/messages` also enters the live
    /// state once its lane is known; `count_tokens` and every other request stay off the page.
    fn context(
        &self,
        received: Instant,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Arc<RequestContext> {
        let live = (method == Method::POST && path == MESSAGES_PATH).then(|| LiveEntry {
            state: Arc::clone(&self.live),
            session: session_of(headers),
            id: OnceLock::new(),
        });
        let capture = if self.capture.load(Ordering::Relaxed) {
            self.next_capture_id()
        } else {
            None
        };
        let capture_sink = capture.and_then(|_| self.capture_sink.get().cloned());
        let request_encoded = capture_sink.is_some() && !identity_only(headers);
        Arc::new(RequestContext {
            received: Some(received),
            live,
            capture,
            capture_sink,
            request_encoded,
            ..RequestContext::default()
        })
    }

    /// Gives this process its boot number, the high half of every capture id. The daemon sets it
    /// once before it serves; a second call changes nothing.
    pub fn set_capture_boot(&self, boot: u32) {
        let _ = self.capture_ids.set(CaptureIds::new(boot));
    }

    /// The next capture id; `None` without a boot number or when the sequence is spent, so a
    /// request is never failed and an id is never guessed.
    fn next_capture_id(&self) -> Option<u64> {
        let ids = self.capture_ids.get()?;
        let id = ids.next();
        if id.is_none() && ids.refused_first_time() {
            (self.log)(
                "huddle-router: capture ids off: the sequence of this start is spent".into(),
            );
        }
        id
    }

    /// Stores no text for any request that has a capture id by now; see `CaptureSink::forget`.
    fn forget_captured(&self) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let sink = self.capture_sink.get()?;
        // This id is the line: every request that has one holds a lower id and every later
        // request a higher one. With no id left to hand out, every id is below the line.
        sink.forget(self.next_capture_id().unwrap_or(u64::MAX))
    }

    /// The CONNECT tunnel counter, for the update drain.
    pub fn tunnels(&self) -> Arc<TunnelTracker> {
        Arc::clone(&self.tunnels)
    }

    /// The counter of every client connection the server holds, for the update drain.
    pub fn connections(&self) -> Arc<TunnelTracker> {
        Arc::clone(&self.connections)
    }

    /// The live state the router records every request into.
    pub fn live(&self) -> Arc<LiveState> {
        Arc::clone(&self.live)
    }

    /// The upstream client the router's lanes and the Anthropic path dial through.
    pub fn client(&self) -> Arc<UpstreamClient> {
        Arc::clone(&self.client)
    }

    /// Gives this process the sink request bodies are tapped into while capture is on. The
    /// first call wins.
    pub fn set_capture_sink(&self, sink: Arc<dyn CaptureSink>) {
        let _ = self.capture_sink.set(sink);
    }

    /// The capture flag the request path reads once per request; `true` gives each model
    /// request a capture id.
    pub fn capture_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.capture)
    }

    /// The open-file sample the health answer reports; the daemon refreshes it.
    pub fn fd_gauge(&self) -> Arc<FdGauge> {
        Arc::clone(&self.fds)
    }

    /// The enabled providers' ids, in lane order.
    pub fn providers(&self) -> Vec<String> {
        self.lanes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|lane| lane.provider().id.to_string())
            .collect()
    }

    /// The keys the enabled lanes keep. Nothing here starts a key lookup.
    pub fn held_keys(&self) -> Vec<String> {
        self.lanes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|lane| lane.held_key())
            .collect()
    }

    /// Sets the settings files the health answer names as broken, with how the router took each.
    pub fn set_config_faults(&self, faults: Vec<HealthFault>) {
        *self
            .config_faults
            .write()
            .unwrap_or_else(PoisonError::into_inner) = faults;
    }

    /// Drops every lane because `file` does not parse: a model any provider claims is answered
    /// with a refusal naming the file, and every other model goes to Anthropic as before. The
    /// next `reload` ends the hold.
    pub fn hold_lanes(&self, file: &'static str) {
        *self.held.write().unwrap_or_else(PoisonError::into_inner) = Some(file);
        let table = Arc::new(RouteTable::new(provider_ids().to_vec(), Vec::new()));
        *self.lanes.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(Vec::new());
        *self.routes.write().unwrap_or_else(PoisonError::into_inner) = table;
    }

    /// The answer for a provider model whose lane is gone: the held-lanes refusal while a file
    /// holds the lanes, else a cut, since the lane left between the decision and this call and
    /// the client retries.
    fn no_lane(
        &self,
        events: &RequestEvents,
        provider: &'static str,
        model: &str,
    ) -> Response<RespBody> {
        let held = *self.held.read().unwrap_or_else(PoisonError::into_inner);
        let (Some(file), Some(entry)) = (held, provider_by_id(provider)) else {
            return cut_response();
        };
        let answer = held_lanes_answer(entry.display, file);
        events.track(provider, model);
        events.emit(answer.status, Some(format!("{file} does not parse")));
        respond(answer)
    }

    /// Swaps the lanes for the given enabled providers and ends a hold. An empty list drops every
    /// lane, so each model goes to Anthropic. A lane that stays enabled keeps its state, so its
    /// key cache survives; only lanes for newly enabled providers are built. A request already
    /// routed keeps its lane.
    pub fn reload(self: &Arc<Self>, names: &[String]) {
        let fresh = build_lanes(&self.env, &self.paths, &self.client, &self.log, names);
        let old = self
            .lanes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut lanes = Vec::new();
        for id in provider_ids() {
            if !names.iter().any(|name| name == id) {
                continue;
            }
            if let Some(kept) = old.iter().find(|lane| lane.provider().id == id) {
                lanes.push(Arc::clone(kept));
                continue;
            }
            if let Some(lane) = fresh.iter().find(|lane| lane.provider().id == id) {
                lanes.push(Arc::clone(lane));
            }
        }
        let table = Arc::new(RouteTable::from_lanes(&lanes));
        *self.lanes.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(lanes);
        *self.routes.write().unwrap_or_else(PoisonError::into_inner) = table;
        *self.held.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Per-request facts every part of the path fills in; lives in the request's extensions.
#[derive(Default)]
pub struct RequestContext {
    /// Set when the entry handler first saw the request.
    pub received: Option<Instant>,
    /// `router_us`: microseconds from `received` to the first attempt leaving.
    pub sent_us: OnceLock<u64>,
    pub usage: Mutex<Option<Usage>>,
    pub error: Mutex<Option<String>>,
    /// The Anthropic answer's `request-id` and plan numbers.
    pub answer_facts: Mutex<AnswerFacts>,
    /// The first upstream attempt's connection kind, dial time and router time.
    pub telemetry: OnceLock<Telemetry>,
    /// What the answer adds to the history row.
    pub answer_stats: Mutex<AnswerStats>,
    /// The id the request got on arrival while capture was on.
    pub capture: Option<u64>,
    /// The request body carries a `content-encoding` other than `identity`: it is never stored.
    request_encoded: bool,
    /// Where this request's body goes; set only with a capture id and a sink.
    capture_sink: Option<Arc<dyn CaptureSink>>,
    /// Set for a request the dashboard lists.
    live: Option<LiveEntry>,
}

/// A request's place in the live state: filled in once the route is known.
struct LiveEntry {
    state: Arc<LiveState>,
    session: Option<String>,
    id: OnceLock<u64>,
}

impl RequestContext {
    /// The tap for this request's body, when capture is on for it and a sink exists.
    pub(crate) fn request_tap(&self) -> Option<RequestTap> {
        let (capture, sink) = (self.capture?, self.capture_sink.clone()?);
        if self.request_encoded {
            // The bytes cannot be read, so `redact` could not blank them: none are sent.
            sink.send(CaptureMsg::Dropped { capture });
            return None;
        }
        Some(RequestTap::new(capture, sink))
    }

    /// Enters the request in the live state under its lane; a second call does nothing.
    fn track(&self, lane: &str, model: &str) {
        let Some(live) = &self.live else {
            return;
        };
        live.id.get_or_init(|| {
            live.state.start(RequestStart {
                session: live.session.clone(),
                model: model.to_owned(),
                lane: lane.to_owned(),
                now_ms: now_ms(),
            })
        });
    }

    /// Leaves the live state with the request's status, error and usage as they stand.
    fn finish_live(&self, status: u16) {
        let Some(live) = &self.live else {
            return;
        };
        let Some(id) = live.id.get() else {
            return;
        };
        let facts = lock(&self.answer_facts).clone();
        let telemetry = self.telemetry.get().copied();
        live.state.finish(
            *id,
            Finish {
                status,
                error: lock(&self.error).clone(),
                usage: lock(&self.usage).clone(),
                upstream_id: facts.upstream_id,
                plan: facts.plan,
                conn: telemetry.map(|t| t.conn),
                dial_ms: telemetry.and_then(|t| t.dial_ms),
                router_us: telemetry.and_then(|t| t.router_us),
                stats: lock(&self.answer_stats).clone(),
                capture: self.capture,
                now_ms: now_ms(),
            },
        );
    }

    /// Call just before the first attempt; a later call for a retry does nothing.
    pub fn mark_sent(&self) {
        let Some(received) = self.received else {
            return;
        };
        let _ = self.sent_us.set(received.elapsed().as_micros() as u64);
    }

    fn set_error(&self, error: Option<String>) {
        *lock(&self.error) = error;
    }

    fn set_usage(&self, usage: Option<Usage>) {
        *lock(&self.usage) = usage;
    }
}

/// The request's context, read off the request's extensions. `emit` is a no-op without it, so
/// lanes built outside the dispatch cost nothing.
#[derive(Clone)]
pub struct RequestEvents {
    context: Option<Arc<RequestContext>>,
}

impl RequestEvents {
    /// Reads the context a request carries.
    pub fn from_parts(parts: &Parts) -> RequestEvents {
        RequestEvents {
            context: parts.extensions.get::<Arc<RequestContext>>().cloned(),
        }
    }

    /// True when the request is followed: its end reaches the live state and the history.
    pub fn active(&self) -> bool {
        self.context.is_some()
    }

    /// Enters the request in the live state under this lane and model.
    pub fn track(&self, lane: &str, model: &str) {
        if let Some(context) = &self.context {
            context.track(lane, model);
        }
    }

    /// The answer's tap with the live feed in front of it: the feed sees every frame, then
    /// `inner` does. Without a live entry the tap is `inner` unchanged.
    pub fn live_tap(&self, inner: Option<Box<dyn AnswerTap>>) -> Option<Box<dyn AnswerTap>> {
        let live = self
            .context
            .as_ref()
            .and_then(|context| context.live.as_ref());
        let Some((live, id)) = live.and_then(|live| Some((live, *live.id.get()?))) else {
            return inner;
        };
        Some(Box::new(LiveTap {
            state: Arc::clone(&live.state),
            id,
            clock: None,
            seen: false,
            inner,
        }))
    }

    /// The answer's tap with the capture in front of it: when capture is on for this request
    /// and a sink exists, the capture sees every frame, then `inner` does. Otherwise the tap is
    /// `inner` unchanged.
    pub fn capture_tap(
        &self,
        status: u16,
        headers: &HeaderMap,
        inner: Option<Box<dyn AnswerTap>>,
    ) -> Option<Box<dyn AnswerTap>> {
        let Some(head) = self.answer_capture(status, headers) else {
            return inner;
        };
        Some(Box::new(head.into_tap(inner)))
    }

    /// Like `capture_tap`, for an answer that leaves without the router blanking its key (an
    /// error past the inspect limit, a compressed error): the capture is marked dropped and no
    /// answer byte reaches the sink.
    pub fn capture_tap_withheld(
        &self,
        status: u16,
        headers: &HeaderMap,
        inner: Option<Box<dyn AnswerTap>>,
    ) -> Option<Box<dyn AnswerTap>> {
        let Some(head) = self.answer_capture(status, headers) else {
            return inner;
        };
        Some(Box::new(AnswerCaptureTap::withholding(
            head.capture,
            head.sink,
            head.head,
            inner,
        )))
    }

    /// Sends an answer the router read whole and serves again (a judged lane error): its bytes,
    /// as they leave, then its end.
    pub fn capture_whole(&self, status: u16, headers: &HeaderMap, body: &Bytes) {
        if let Some(head) = self.answer_capture(status, headers) {
            head.into_tap(None).chunk(body);
        }
    }

    fn answer_capture(&self, status: u16, headers: &HeaderMap) -> Option<AnswerCapture> {
        let context = self.context.as_ref()?;
        Some(AnswerCapture {
            capture: context.capture?,
            sink: context.capture_sink.clone()?,
            head: AnswerHead {
                status,
                sse: is_event_stream(headers),
                encoded: !identity_only(headers),
            },
        })
    }

    /// Keeps the `request-id` and plan numbers an Anthropic answer's head carries.
    pub fn note_answer(&self, headers: &HeaderMap) {
        if let Some(context) = &self.context {
            *lock(&context.answer_facts) = answer_facts::read(headers);
        }
    }

    /// Keeps what the answer's head tells: whether it streams, how many attempts it took.
    pub fn note_head(&self, answer: &UpstreamAnswer) {
        if let Some(context) = &self.context {
            let mut stats = lock(&context.answer_stats);
            stats.stream = Some(is_event_stream(&answer.headers));
            stats.attempts = Some(answer.attempts);
        }
    }

    /// Keeps the length of the request body about to go upstream.
    pub fn note_request(&self, body: &RequestBody) {
        if let Some(context) = &self.context {
            let len = match body {
                RequestBody::Whole(bytes) => bytes.len() as u64,
                RequestBody::Streamed(stream) => stream.len(),
            };
            lock(&context.answer_stats).req_bytes = Some(len);
        }
    }

    /// Keeps the bytes of the answer handed to the client, read once when the answer ends.
    pub fn note_answer_bytes(&self, bytes: u64) {
        if let Some(context) = &self.context {
            lock(&context.answer_stats).resp_bytes = Some(bytes);
        }
    }

    /// Marks the first attempt leaving.
    pub fn mark_sent(&self) {
        if let Some(context) = &self.context {
            context.mark_sent();
        }
    }

    /// Keeps the connection kind and dial time of the attempt that answered, with the router
    /// time, and gives them back for the response head and the log line. A second call keeps
    /// the first reading.
    pub fn note_attempt(&self, trace: &Trace) -> Telemetry {
        let Some(context) = &self.context else {
            return Telemetry::of(trace, None);
        };
        *context
            .telemetry
            .get_or_init(|| Telemetry::of(trace, context.sent_us.get().copied()))
    }

    /// The attempt's numbers once `note_attempt` has run.
    pub fn telemetry(&self) -> Option<Telemetry> {
        self.context.as_ref()?.telemetry.get().copied()
    }

    /// Ends the request: it leaves the live state and the history sink gets its row.
    /// Nothing happens without the context.
    pub fn emit(&self, status: u16, error: Option<String>) {
        let Some(context) = &self.context else {
            return;
        };
        context.set_error(error);
        context.finish_live(status);
    }

    pub fn set_usage(&self, usage: Option<Usage>) {
        if let Some(context) = &self.context {
            context.set_usage(usage);
        }
    }
}

/// What an answer's capture tap is built from.
struct AnswerCapture {
    capture: u64,
    sink: Arc<dyn CaptureSink>,
    head: AnswerHead,
}

impl AnswerCapture {
    fn into_tap(self, inner: Option<Box<dyn AnswerTap>>) -> AnswerCaptureTap {
        AnswerCaptureTap::new(self.capture, self.sink, self.head, inner)
    }
}

/// Reads every frame of an answer for the live feed, then hands it to the usage tap behind it.
struct LiveTap {
    state: Arc<LiveState>,
    id: u64,
    /// Set by the first frame; every later frame moves it without the live lock.
    clock: Option<ByteClock>,
    /// Set by the first frame. It matters only when that frame found the request already gone
    /// from the live state (`first_byte` gave no clock): it stops every later frame from
    /// asking again.
    seen: bool,
    inner: Option<Box<dyn AnswerTap>>,
}

impl AnswerTap for LiveTap {
    fn chunk(&mut self, chunk: &Bytes) {
        if let Some(clock) = &self.clock {
            clock.byte(now_ms());
        } else if !self.seen {
            self.seen = true;
            self.clock = self.state.first_byte(self.id, now_ms());
        }
        if let Some(inner) = &mut self.inner {
            inner.chunk(chunk);
        }
    }

    fn end(&mut self) {
        if let Some(inner) = &mut self.inner {
            inner.end();
        }
    }

    fn prefix(&mut self, chunk: &Bytes) {
        if let Some(inner) = &mut self.inner {
            inner.prefix(chunk);
        }
    }
}

/// The session id header's value, when the request carries a usable one.
fn session_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The lanes for the given enabled providers, in catalog order. A lane that cannot be built is
/// skipped with one log line; a name the catalog does not know is logged.
fn build_lanes(
    env: &Env,
    paths: &Paths,
    client: &Arc<UpstreamClient>,
    log: &Logger,
    names: &[String],
) -> Vec<Arc<Lane>> {
    let mut lanes = Vec::new();
    for id in provider_ids() {
        if !names.iter().any(|name| name == id) {
            continue;
        }
        let Some(provider) = provider_by_id(id) else {
            continue;
        };
        match Lane::build(
            provider,
            env,
            sources_for(provider, env, paths),
            Arc::clone(client),
            Arc::clone(log),
        ) {
            Ok(lane) => lanes.push(lane),
            Err(LaneError { name, message }) => {
                log(format!("huddle-router: skipping {name}: {name}: {message}"));
            }
        }
    }
    for name in names {
        if provider_by_id(name).is_none() {
            log(format!("huddle-router: no provider named {name}"));
        }
    }
    lanes
}

/// The route table a routing decision reads, read fresh so a reload swaps what the next
/// request sees.
fn current_routes(routes: &RwLock<Arc<RouteTable>>) -> Arc<RouteTable> {
    Arc::clone(&routes.read().unwrap_or_else(PoisonError::into_inner))
}

/// Logs every request to `/huddle-router/*` as `<method> <path> -> <status>`, except the
/// dashboard's own reads of the state, the live feed, the history and the text. Headers, bodies and
/// queries never reach the line.
fn logged_admin(inner: Handler, log: Logger) -> Handler {
    Arc::new(move |req| {
        let inner = Arc::clone(&inner);
        let log = Arc::clone(&log);
        let path = req.uri().path().to_owned();
        let method = req.method().as_str().to_owned();
        let logged = path.starts_with("/huddle-router/")
            && !matches!(
                path.as_str(),
                STATE_PATH | LIVE_PATH | HISTORY_PATH | TEXT_PATH
            );
        Box::pin(async move {
            let answer = inner(req).await;
            if logged {
                log(format!("{method} {path} -> {}", answer.status().as_u16()));
            }
            answer
        })
    })
}

/// The lane serving this provider id, read fresh.
fn lane_by_id(lanes: &RwLock<Arc<Vec<Arc<Lane>>>>, id: &'static str) -> Option<Arc<Lane>> {
    lanes
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|lane| lane.provider().id == id)
        .cloned()
}

/// `inner` with every event line also filed in the live state, stamped with the router's clock.
fn events_noted(inner: Logger, live: &Arc<LiveState>) -> Logger {
    let live = Arc::clone(live);
    Arc::new(move |line: String| {
        if is_event(&line) {
            live.note_event(now_ms(), &line);
        }
        inner(line);
    })
}

/// The pre-dial a decrypted tunnel starts: one connection to `target`, pooled for the first
/// request. A handshake that hits its deadline writes one line with the phase and the target
/// and the peer's family, never a host, address or query.
pub fn warm_api(client: Arc<UpstreamClient>, target: Uri, log: Logger) -> Warm {
    Arc::new(move || {
        if client.idle_sockets(&target) > 0 {
            return;
        }
        let (client, target, log) = (Arc::clone(&client), target.clone(), Arc::clone(&log));
        tokio::spawn(async move {
            if let WarmEnd::GaveUp(trace) = client.warm(&target).await {
                log(format!(
                    "huddle-router: api pre-dial gave up (ETIMEDOUT) {}",
                    trace.line_hiding_peer()
                ));
            }
        });
    })
}

/// The lane logger as a borrowed-line note: one borrowed line in, one owned line out.
fn pass_note(log: Logger) -> Arc<dyn Fn(&str) + Send + Sync> {
    Arc::new(move |line: &str| log(line.to_string()))
}

/// The fix hint a failing Anthropic path names: by the code where it says more than the phase.
fn fail_hint(code: FailureCode, trace: &Trace) -> &'static str {
    match code {
        FailureCode::ECert => {
            "a certificate check failed; huddle-router never routes through another router, so restart sessions started before an update"
        }
        FailureCode::EConnRefused => "the upstream refused the connection; check HTTPS_PROXY",
        _ => trace.phase.hint(),
    }
}

/// What the failure hook keeps between outcomes: the streak and the probe that runs while the
/// path fails.
struct PathWatch {
    streak: FailStreak,
    probe: Option<ProbeHandle>,
}

/// The hook every Anthropic outcome passes through. A raise starts the probe and logs the
/// failing line; a recovery stops the probe and logs how long and how many.
fn failure_hook(
    log: &Logger,
    target: &hyper::Uri,
    timing: ProbeTiming,
    live: Arc<LiveState>,
) -> OutcomeHook {
    let probe_target = probe_target_of(target);
    let watch = Mutex::new(PathWatch {
        streak: FailStreak::default(),
        probe: None,
    });
    let log = Arc::clone(log);
    Arc::new(move |outcome| {
        let now = now_ms();
        let line = {
            let mut watch = lock(&watch);
            match outcome {
                AnswerOutcome::Failed { code, trace } => {
                    live.upstream_failed(trace.phase.as_str());
                    let line = raise(&mut watch, now, code, trace);
                    start_probe_on_raise(&mut watch, &line, &probe_target, timing, &log);
                    show_failing(&watch, &live, code, &trace);
                    line
                }
                AnswerOutcome::Cut { code, .. } => {
                    let trace = Trace::body();
                    live.upstream_failed(trace.phase.as_str());
                    let line = raise(&mut watch, now, code, trace);
                    start_probe_on_raise(&mut watch, &line, &probe_target, timing, &log);
                    show_failing(&watch, &live, code, &trace);
                    line
                }
                AnswerOutcome::Finished { status, trace, .. } if status < 500 => {
                    watch.streak.ok(now).map(|recovery| {
                        watch.probe = None;
                        live.path_recovered(PathRecovery {
                            at_ms: now,
                            after_ms: recovery.down_ms,
                            failed: recovery.failed,
                        });
                        format!(
                            "huddle-router: Anthropic path recovered after {}; {} requests failed; now via {}",
                            human_duration(recovery.down_ms),
                            recovery.failed,
                            trace.route()
                        )
                    })
                }
                _ => None,
            }
        };
        if let Some(line) = line {
            log(line);
        }
    })
}

/// The dashboard's view of a path that is raised: updated with each further failure.
fn show_failing(watch: &PathWatch, live: &LiveState, code: FailureCode, trace: &Trace) {
    if let Some((since_ms, failed)) = watch.streak.failing() {
        live.path_failing(PathFailing {
            since_ms,
            code: code.as_str().to_owned(),
            phase: trace.phase.as_str().to_owned(),
            peer: trace.peer.map(|peer| peer.to_string()),
            failed,
            hint: fail_hint(code, trace).to_owned(),
        });
    }
}

/// A raise starts the one probe task that runs until the path recovers.
fn start_probe_on_raise(
    watch: &mut PathWatch,
    raised: &Option<String>,
    target: &Option<ProbeTarget>,
    timing: ProbeTiming,
    log: &Logger,
) {
    if raised.is_some() {
        watch.probe = target
            .clone()
            .and_then(|target| probe::start(target, timing, Arc::clone(log)));
    }
}

/// Counts one failure; the failing line when it raises.
fn raise(watch: &mut PathWatch, now: u64, code: FailureCode, trace: Trace) -> Option<String> {
    watch.streak.fail(now).then(|| {
        format!(
            "huddle-router: Anthropic path failing ({} {}): {}",
            code.as_str(),
            trace.place(),
            fail_hint(code, &trace)
        )
    })
}

/// The host and port the probe looks at: the Anthropic origin's own.
fn probe_target_of(target: &hyper::Uri) -> Option<ProbeTarget> {
    let host = target.host()?.to_owned();
    let port = target
        .port_u16()
        .unwrap_or(if target.scheme_str() == Some("http") {
            80
        } else {
            443
        });
    Some(ProbeTarget { host, port })
}

/// The longest model a log line holds, in characters.
const LOGGED_MODEL_MAX: usize = 128;

/// The model on a log line: `-` when the body named none, else the body's text with every
/// control character replaced by `?` and cut at 128 characters, so a value from the request
/// can never end the line or start another.
pub(crate) fn model_or_dash(model: &str) -> String {
    if model.is_empty() {
        return "-".to_owned();
    }
    model
        .chars()
        .take(LOGGED_MODEL_MAX)
        .map(|c| if is_unsafe_in_log(c) { '?' } else { c })
        .collect()
}

/// A control character, a line or paragraph separator, or a bidi override: text that can end a
/// log line or make it read differently from what it holds.
fn is_unsafe_in_log(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// A lock's guard, past a poisoned lock: the data is a few integers, sane to keep using.
fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Records the frames a tap hands on, and how often `end` reached it.
    struct TapRecorder {
        frames: Arc<Mutex<Vec<Bytes>>>,
        ended: Arc<AtomicUsize>,
    }

    impl AnswerTap for TapRecorder {
        fn chunk(&mut self, chunk: &Bytes) {
            self.frames.lock().expect("frames").push(chunk.clone());
        }

        fn end(&mut self) {
            self.ended.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn tap(
        live: &Arc<LiveState>,
        id: u64,
        frames: &Arc<Mutex<Vec<Bytes>>>,
        ended: &Arc<AtomicUsize>,
    ) -> LiveTap {
        LiveTap {
            state: Arc::clone(live),
            id,
            clock: None,
            seen: false,
            inner: Some(Box::new(TapRecorder {
                frames: Arc::clone(frames),
                ended: Arc::clone(ended),
            })),
        }
    }

    fn started() -> (Arc<LiveState>, u64) {
        let live = Arc::new(LiveState::new(now_ms()));
        let id = live.start(RequestStart {
            session: None,
            model: "m".into(),
            lane: "zai".into(),
            now_ms: now_ms(),
        });
        (live, id)
    }

    fn last_byte_ms(live: &LiveState) -> u64 {
        live.copy(now_ms(), &[]).in_flight[0].last_byte_ms
    }

    #[test]
    fn l40_the_live_tap_moves_the_byte_time_on_every_frame() {
        let (live, id) = started();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(AtomicUsize::new(0));
        let mut tap = tap(&live, id, &frames, &ended);
        // A tick so the first frame's byte time sits strictly after the start.
        std::thread::sleep(std::time::Duration::from_millis(5));
        for n in 0..4u32 {
            let frame = Bytes::from(format!("frame-{n}"));
            let last = last_byte_ms(&live);
            tap.chunk(&frame);
            std::thread::sleep(std::time::Duration::from_millis(5));
            assert!(
                last_byte_ms(&live) > last,
                "frame {n} moved last_byte_ms: {last}"
            );
        }
        assert_eq!(
            *frames.lock().expect("frames"),
            vec![
                Bytes::from_static(b"frame-0"),
                Bytes::from_static(b"frame-1"),
                Bytes::from_static(b"frame-2"),
                Bytes::from_static(b"frame-3"),
            ],
            "the frames reach the inner tap in order, byte for byte"
        );
        tap.end();
        assert_eq!(
            ended.load(Ordering::SeqCst),
            1,
            "end reaches the inner tap once"
        );
    }

    #[test]
    fn l40_the_live_tap_passes_frames_on_when_the_request_left_the_live_state() {
        let (live, id) = started();
        live.finish(
            id,
            Finish {
                status: 200,
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
        let frames = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(AtomicUsize::new(0));
        let mut tap = tap(&live, id, &frames, &ended);
        for n in 0..3u32 {
            tap.chunk(&Bytes::from(format!("late-{n}")));
        }
        assert_eq!(
            *frames.lock().expect("frames"),
            vec![
                Bytes::from_static(b"late-0"),
                Bytes::from_static(b"late-1"),
                Bytes::from_static(b"late-2"),
            ],
            "every frame still reaches the inner tap"
        );
        assert!(tap.clock.is_none(), "a gone request gets no clock");
    }
}
