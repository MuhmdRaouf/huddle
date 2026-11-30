//! huddle-dashboard: dashboard.
//!
//! The page, the state snapshot and the live feed, served from the router's entry handler.
//! The page reads the feed only while it is open: a connected client holds one task, and with
//! no client nothing is scheduled.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, HeaderName, HeaderValue, VARY,
};
use hyper::{Method, Request, Response, StatusCode};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until};

use crate::PAGE_GZIP;
use crate::history_cache::{CacheKey, HistoryCache, HistoryLimit, newest_signature};
use crate::history_view::{self, Query, Refusal, Retention};
use crate::join;
use crate::live_view::{
    self, ConfigFaultView, JobRow, ProcessUsage, SessionsReading, Snapshot, SnapshotInputs,
    Supervision, Wiring, WiringState,
};
use crate::model_pick_answer::ModelPicker;
use crate::quota::QuotaFetcher;
use crate::text_answer::{self, TextReads};
use huddle_catalog::providers::providers;
use huddle_config::clock::now_ms;
use huddle_history::{GroupBy, History};
use huddle_router::anthropic::StreamingBody;
use huddle_router::connect::Phase;
use huddle_router::live::{LaneMeta, LiveState};
use huddle_router::rows::RecentRow;
use huddle_router::server::{
    HISTORY_PATH, Handler, LIVE_PATH, MODELS_PATH, PAGE_PATH, RespBody, STATE_PATH, TEXT_PATH,
    anthropic_error, full_body, json_answer,
};
use huddle_sessions::{Session, Worktree};

/// What a client that cannot read gzip is told.
const NEEDS_GZIP: &str =
    "The huddle dashboard is served gzip-compressed. Open it in a browser that accepts gzip.\n";

/// True when an `Accept-Encoding` value allows gzip: `gzip` or `*`, with a quality above zero.
fn accepts_gzip(accept_encoding: Option<&str>) -> bool {
    accept_encoding.is_some_and(|value| {
        value.split(',').any(|item| {
            let mut parts = item.split(';');
            let coding = parts.next().unwrap_or("").trim();
            let quality = parts
                .filter_map(|p| p.trim().strip_prefix("q="))
                .find_map(|q| q.trim().parse::<f32>().ok())
                .unwrap_or(1.0);
            (coding.eq_ignore_ascii_case("gzip") || coding == "*") && quality > 0.0
        })
    })
}

/// The kept history when nothing says otherwise.
const DEFAULT_KEEP_DAYS: u64 = 90;

/// The shortest gap between two snapshots on one feed: at most four a second.
const MIN_GAP: Duration = Duration::from_millis(250);
/// Open dashboard feeds at once; a newer feed closes the oldest past this many.
pub const MAX_LIVE_STREAMS: usize = 8;
/// Milliseconds past a second's end before the follow-up snapshot, so the second counts as whole.
const SETTLE_SLACK_MS: u64 = 20;
/// How often an open feed with no request in flight sends a comment so the connection stays up.
pub const PING_EVERY: Duration = Duration::from_secs(15);
/// How often an open feed refreshes while a request is in flight, so its last-byte time moves.
const BUSY_EVERY: Duration = Duration::from_secs(5);

/// How long after a request finishes the router reads the sessions once more, so the request's
/// agent and tokens land without a page open: the sessions cache's own freshness.
const CREDIT_AFTER: Duration = Duration::from_secs(5);

/// The longest a finished request waits for its credit pass while requests keep finishing.
const CREDIT_MAX_WAIT: Duration = Duration::from_secs(15);

/// How long a credit pass waits for the cache's background read before it asks again.
const CREDIT_FOLLOW_UP: Duration = Duration::from_secs(1);

/// How many follow-up asks one credit pass makes after its first ask.
const CREDIT_FOLLOW_UPS: usize = 2;

/// Answers whether the keystore holds a key for a provider id; `None` when unknown.
pub type KeyPresent = Arc<dyn Fn(&str) -> Option<bool> + Send + Sync>;

/// Opens the history database for reading, or answers none when there is no database. Called on
/// a blocking thread, once per history request.
pub type HistoryOpen = Arc<dyn Fn() -> Option<History> + Send + Sync>;

/// The sessions the credit pass reads: a cached reading, the same handle until the next lands.
pub type CreditSessions = Arc<dyn Fn() -> Arc<Vec<Session>> + Send + Sync>;

/// What the snapshot needs from outside the router. Each closure answers from a cache and
/// never blocks: a slow read refreshes the cache off the request path.
#[derive(Clone)]
pub struct DashboardInputs {
    /// The running version.
    pub version: String,
    /// Whether Claude Code is pointed at this router.
    pub wiring: Arc<dyn Fn() -> Wiring + Send + Sync>,
    /// Whether the keystore holds a key for a provider id.
    pub key_present: KeyPresent,
    /// The delegated jobs that are live or waiting for review.
    pub jobs: Arc<dyn Fn() -> Vec<JobRow> + Send + Sync>,
    /// The hosts besides the loopback that may reach the dashboard's read-only paths.
    pub hosts: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Connections open to the router now.
    pub connections: Arc<dyn Fn() -> usize + Send + Sync>,
    /// The wiring card's state.
    pub wiring_state: Arc<dyn Fn() -> WiringState + Send + Sync>,
    /// The router process's CPU and memory. Asked only while a page is open.
    pub process: Arc<dyn Fn() -> ProcessUsage + Send + Sync>,
    /// The supervising parent and its worker: one small file read.
    pub supervision: Arc<dyn Fn() -> Option<Supervision> + Send + Sync>,
    /// Claude Code's sessions and the projects' worktrees: the cached reading itself, the same
    /// handle until the next reading lands. Asked only while a page is open.
    pub sessions: Arc<dyn Fn() -> Arc<SessionsReading> + Send + Sync>,
    /// Claude Code's sessions without the worktrees, for the credit pass: the cached reading
    /// itself, the same handle until the next reading lands. Asked only while no page is open.
    pub credit_sessions: CreditSessions,
    /// The plugin page: `{state, rows, checks}`. Asked only while a page is open.
    pub plugins: Arc<dyn Fn() -> serde_json::Value + Send + Sync>,
    /// The harness page: `{state, rows}`. Asked only while a page is open. The flag is true when
    /// the page asks for a recent reading (the input decides how recent).
    pub harnesses: Arc<dyn Fn(bool) -> serde_json::Value + Send + Sync>,
    /// The history database for `/huddle-router/history`. Called only when such a request comes.
    pub history: HistoryOpen,
    /// The captured text's database file. Read only when `/huddle-router/text` is asked for; a
    /// missing file answers 404 and is never created.
    pub text_db: PathBuf,
    /// How much history the router keeps (`[history] keep_days`), or why it prunes none.
    pub retention: Arc<dyn Fn() -> Retention + Send + Sync>,
    /// The settings files that do not parse now, with how the router took each.
    pub config_faults: Arc<dyn Fn() -> Vec<ConfigFaultView> + Send + Sync>,
    /// How often an idle feed sends its keep-alive comment: `PING_EVERY` unless a test sets it.
    pub ping_every: Duration,
}

/// What the `/state` query string asks for: `recent=0` (no recent rows), `recent_after=<rev>`
/// (only the rows created or changed after `rev`; `boot=<started_ms>` names the router that
/// gave the client its `rev`), `quota=refresh` and `harnesses=fresh`, as
/// `&`-separated pairs in any order. Other pairs are ignored.
#[derive(Debug, Default, PartialEq, Eq)]
struct StateQuery {
    slim: bool,
    quota_refresh: bool,
    fresh_harnesses: bool,
    recent_after: Option<u64>,
    /// The start time of the router whose `rev` the client holds.
    boot: Option<u64>,
    /// A `recent_after` or `boot` value that is not a plain number.
    bad_after: bool,
}

/// The number in a `recent_after=<digits>` pair; `None` for anything but ASCII digits.
fn rev_value(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl StateQuery {
    fn parse(query: Option<&str>) -> StateQuery {
        let mut parsed = StateQuery::default();
        for pair in query.unwrap_or("").split('&') {
            match pair {
                "recent=0" => parsed.slim = true,
                "quota=refresh" => parsed.quota_refresh = true,
                "harnesses=fresh" => parsed.fresh_harnesses = true,
                other => {
                    if let Some(value) = other.strip_prefix("recent_after=") {
                        match rev_value(value) {
                            Some(rev) => parsed.recent_after = Some(rev),
                            None => parsed.bad_after = true,
                        }
                    } else if let Some(value) = other.strip_prefix("boot=") {
                        match rev_value(value) {
                            Some(boot) => parsed.boot = Some(boot),
                            None => parsed.bad_after = true,
                        }
                    }
                }
            }
        }
        parsed
    }
}

fn no_such_path() -> Response<RespBody> {
    anthropic_error(
        StatusCode::NOT_FOUND,
        "not_found_error",
        "huddle-router: no such path",
    )
}

/// A page that has no reading yet.
fn checking() -> serde_json::Value {
    serde_json::json!({ "state": "checking", "rows": [], "checks": [] })
}

impl Default for DashboardInputs {
    /// Nothing known: no wiring, no key answers, no jobs, no extra hosts.
    fn default() -> Self {
        DashboardInputs {
            version: String::new(),
            wiring: Arc::new(Wiring::default),
            key_present: Arc::new(|_| None),
            jobs: Arc::new(Vec::new),
            hosts: Arc::new(Vec::new),
            connections: Arc::new(|| 0),
            wiring_state: Arc::new(WiringState::default),
            process: Arc::new(ProcessUsage::default),
            supervision: Arc::new(|| None),
            sessions: Arc::new({
                let none = Arc::new(SessionsReading::default());
                move || Arc::clone(&none)
            }),
            credit_sessions: Arc::new({
                let none = Arc::new(Vec::new());
                move || Arc::clone(&none)
            }),
            plugins: Arc::new(checking),
            harnesses: Arc::new(|_| checking()),
            history: Arc::new(|| None),
            text_db: PathBuf::new(),
            retention: Arc::new(|| Retention::Days(DEFAULT_KEEP_DAYS)),
            config_faults: Arc::new(Vec::new),
            ping_every: PING_EVERY,
        }
    }
}

/// The dashboard's routes over one live state.
pub struct Dashboard {
    live: Arc<LiveState>,
    inputs: DashboardInputs,
    /// The text reads running now: two at most.
    text_reads: TextReads,
    /// The provider ids with a lane now.
    enabled: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Asks each set-up provider for its quota while a page is open.
    quota: Option<Arc<QuotaFetcher>>,
    /// Lists a provider's models and saves the pick; without it the models path is a 404.
    model_picker: Option<ModelPicker>,
    /// The server's drain: the live feed ends once it starts, and the page reconnects to the
    /// router that took over.
    drain: Option<watch::Receiver<Phase>>,
    /// The open feeds, oldest first, each with the sender that closes it.
    feeds: Mutex<VecDeque<oneshot::Sender<()>>>,
    /// The finished history answers every tab shares.
    history_cache: Arc<HistoryCache>,
    /// The last sessions reading and its joined copy for snapshots.
    reading: Mutex<Reading>,
    /// The credit sessions reading last credited, told by its address like `Reading::source`.
    credited: Mutex<Weak<Vec<Session>>>,
    /// The `machine` event written for the latest joined reading.
    machine_frame: Mutex<Option<FrameSlot>>,
    /// The one snapshot builder every open feed reads from, while a feed is open.
    hub: Mutex<Option<Arc<Hub>>>,
    /// How long after a finished request the router reads the sessions for its credit.
    credit_after: Duration,
    /// The longest a finished request waits for the pass while others keep finishing.
    credit_max_wait: Duration,
    /// How long a credit pass waits before asking again when its ask credited nothing.
    credit_follow_up: Duration,
    /// How many snapshots were built.
    #[cfg(test)]
    builds: std::sync::atomic::AtomicUsize,
}

/// The sessions reading last credited, and the copy snapshots carry: joined once, without the
/// request ids. Only the cache keeps a reading alive: `source` tells a new one by its address,
/// which its `Weak` keeps from being reused.
#[derive(Default)]
struct Reading {
    source: Weak<SessionsReading>,
    view: Arc<SessionsReading>,
}

/// One built snapshot as a feed sends it.
#[derive(Clone)]
struct Event {
    /// The `snapshot` event, without the sessions and worktrees.
    text: Bytes,
    /// The sessions reading this event was built against, as a `machine` event.
    machine: MachineFrame,
    /// No request was in flight when it was built.
    idle: bool,
    /// The live-state read's number: a larger one read later.
    seq: u64,
}

/// The sessions and worktrees as a `machine` event, serialized once per reading. A later
/// reading has a larger `version`, so a feed sends the frame only when its version is new.
#[derive(Clone)]
struct MachineFrame {
    version: u64,
    bytes: Bytes,
}

/// The joined reading a frame was written from, and the frame.
struct FrameSlot {
    source: Arc<SessionsReading>,
    frame: MachineFrame,
}

/// The latest event of each form, slim and full. The builder serializes only the forms a feed
/// reads.
struct Hub {
    full: watch::Sender<Event>,
    slim: watch::Sender<Event>,
}

impl Hub {
    fn form(&self, slim: bool) -> &watch::Sender<Event> {
        if slim { &self.slim } else { &self.full }
    }

    fn unread(&self) -> bool {
        self.full.receiver_count() == 0 && self.slim.receiver_count() == 0
    }
}

impl Dashboard {
    pub fn new(
        live: Arc<LiveState>,
        inputs: DashboardInputs,
        enabled: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    ) -> Dashboard {
        Dashboard {
            live,
            inputs,
            text_reads: TextReads::default(),
            enabled,
            quota: None,
            model_picker: None,
            drain: None,
            feeds: Mutex::new(VecDeque::new()),
            history_cache: Arc::default(),
            reading: Mutex::default(),
            credited: Mutex::new(Weak::new()),
            machine_frame: Mutex::new(None),
            hub: Mutex::new(None),
            credit_after: CREDIT_AFTER,
            credit_max_wait: CREDIT_MAX_WAIT,
            credit_follow_up: CREDIT_FOLLOW_UP,
            #[cfg(test)]
            builds: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Sets the wait between a pass's asks; the default is `CREDIT_FOLLOW_UP`.
    pub fn with_credit_follow_up(mut self, wait: Duration) -> Dashboard {
        self.credit_follow_up = wait;
        self
    }

    /// Sets the longest wait before the credit pass; the default is `CREDIT_MAX_WAIT`.
    pub fn with_credit_max_wait(mut self, wait: Duration) -> Dashboard {
        self.credit_max_wait = wait;
        self
    }

    /// Sets the wait before the credit pass; the default is `CREDIT_AFTER`.
    pub fn with_credit_after(mut self, wait: Duration) -> Dashboard {
        self.credit_after = wait;
        self
    }

    /// Takes one sessions reading after the router has been quiet, so a finished request's
    /// agent and tokens land without a page open. Each finish restarts a wait of `credit_after`;
    /// when it ends, or `credit_max_wait` after the first unserved finish, whichever comes
    /// first, the pass reads once, and only when a finished request still lacks its agent or
    /// tokens and no feed is open (an open feed credits already). With nothing pending, nothing
    /// is read. The sessions cache answers a stale ask with its old reading and reads in the
    /// background, so a pass that credited nothing asks again after `credit_follow_up`, at most
    /// twice more. Ends with the drain.
    pub fn credit_after_finishes(self: &Arc<Self>) {
        if let Ok(runtime) = Handle::try_current() {
            runtime.spawn(Arc::clone(self).credit_passes(self.live.subscribe_finishes()));
        }
    }

    async fn credit_passes(self: Arc<Self>, mut finishes: watch::Receiver<u64>) {
        loop {
            tokio::select! {
                changed = finishes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = drained(self.drain.clone()) => return,
            }
            // Each finish restarts the quiet wait; the first finish also starts a longest wait.
            let longest = sleep(self.credit_max_wait);
            tokio::pin!(longest);
            loop {
                tokio::select! {
                    changed = finishes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    () = sleep(self.credit_after) => break,
                    () = &mut longest => break,
                    () = drained(self.drain.clone()) => return,
                }
            }
            self.credit_pass().await;
        }
    }

    /// One pass: asks for the sessions once, and while that ask credited nothing and a request
    /// still awaits its credit, waits `credit_follow_up` and asks again, at most
    /// `CREDIT_FOLLOW_UPS` more times. The cache answers a stale ask with the old reading and
    /// reads in the background, so the follow-up finds the new reading or the same one. The
    /// wait ends with the drain, so a shutdown never lingers inside a follow-up.
    async fn credit_pass(&self) {
        for ask in 0..=CREDIT_FOLLOW_UPS {
            if !self.live.awaiting_credit() || self.lock_hub().is_some() {
                return;
            }
            if ask > 0 {
                tokio::select! {
                    () = sleep(self.credit_follow_up) => {}
                    () = drained(self.drain.clone()) => return,
                }
            }
            self.credit_from();
        }
    }

    /// Credits the live state from the latest credit sessions reading, once per reading. The
    /// reading has no worktrees, so a pass starts no `git`.
    fn credit_from(&self) {
        let latest = (self.inputs.credit_sessions)();
        let mut credited = self.credited.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::ptr::eq(credited.as_ptr(), Arc::as_ptr(&latest)) {
            self.live.credit(&latest);
            *credited = Arc::downgrade(&latest);
        }
    }

    /// Asks each set-up provider for its quota while a page is open.
    pub fn with_quota(mut self, quota: Arc<QuotaFetcher>) -> Dashboard {
        self.quota = Some(quota);
        self
    }

    /// Answers the models path: a GET lists a provider's models, a POST saves the pick.
    pub fn with_model_picker(mut self, picker: ModelPicker) -> Dashboard {
        self.model_picker = Some(picker);
        self
    }

    /// Takes the permits of history reads from `limit`, which other readers of the history in
    /// this process share.
    pub fn with_history_limit(mut self, limit: Arc<HistoryLimit>) -> Dashboard {
        self.history_cache = Arc::new(HistoryCache::sharing(limit));
        self
    }

    /// Ends every live feed when `drain` leaves Serving.
    pub fn ending_with(mut self, drain: watch::Receiver<Phase>) -> Dashboard {
        self.drain = Some(drain);
        self
    }

    /// The handler the router entry serves the page, the state, the live feed, the history and the text
    /// with: it answers a GET of each of those paths, and a GET or POST of the models path.
    pub fn handler(self: Arc<Self>) -> Handler {
        Arc::new(move |req: Request<Incoming>| {
            let dashboard = Arc::clone(&self);
            Box::pin(async move { dashboard.answer(req).await })
        })
    }

    /// The answer for one of the paths, or a 404, with `nosniff` on its head.
    async fn answer(self: &Arc<Self>, req: Request<Incoming>) -> Response<RespBody> {
        let mut response = if req.uri().path() == MODELS_PATH {
            self.models_route(req).await
        } else {
            self.route(&req).await
        };
        response.headers_mut().insert(
            HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        );
        response
    }

    /// Picks the answer for a GET of one of the five paths; any other request is a 404.
    async fn route(self: &Arc<Self>, req: &Request<Incoming>) -> Response<RespBody> {
        if req.method() != Method::GET {
            return no_such_path();
        }
        match req.uri().path() {
            PAGE_PATH => {
                let accept = req
                    .headers()
                    .get(ACCEPT_ENCODING)
                    .and_then(|v| v.to_str().ok());
                self.page_answer(accept)
            }
            STATE_PATH => self.state_for_query(req.uri().query()).await,
            LIVE_PATH => self.live_for_query(req.uri().query()),
            HISTORY_PATH => self.history_answer(req.uri().query().unwrap_or("")).await,
            TEXT_PATH => {
                text_answer::answer(
                    self.inputs.text_db.clone(),
                    req.uri().query().unwrap_or(""),
                    &self.text_reads,
                )
                .await
            }
            _ => no_such_path(),
        }
    }

    /// The models path, reached only through the router entry's guard: a GET lists, a POST
    /// saves. Any other method, or no picker, is a 404.
    async fn models_route(&self, req: Request<Incoming>) -> Response<RespBody> {
        let Some(picker) = &self.model_picker else {
            return no_such_path();
        };
        let enabled = (self.enabled)();
        match *req.method() {
            Method::GET => picker.list(req.uri().query(), &enabled).await,
            Method::POST => picker.save(req.into_body(), &enabled).await,
            _ => no_such_path(),
        }
    }

    /// The page gzipped, never cached: it changes with the binary. A client whose
    /// `Accept-Encoding` does not allow gzip gets a short plain-text notice instead.
    pub fn page_answer(&self, accept_encoding: Option<&str>) -> Response<RespBody> {
        let gzip = accepts_gzip(accept_encoding);
        let mut response = if gzip {
            Response::new(full_body(Bytes::from_static(PAGE_GZIP)))
        } else {
            let mut notice = Response::new(full_body(NEEDS_GZIP));
            *notice.status_mut() = StatusCode::NOT_ACCEPTABLE;
            notice
        };
        let headers = response.headers_mut();
        let content_type = if gzip {
            "text/html; charset=utf-8"
        } else {
            "text/plain; charset=utf-8"
        };
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        if gzip {
            headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The answer for a `/state` query string.
    pub async fn state_for_query(&self, query: Option<&str>) -> Response<RespBody> {
        let query = StateQuery::parse(query);
        if query.bad_after {
            return plain(
                StatusCode::BAD_REQUEST,
                "recent_after and boot are plain numbers",
            );
        }
        if query.quota_refresh {
            self.state_answer_with_quota().await
        } else if query.slim {
            self.state_slim_answer_hinted(query.fresh_harnesses)
        } else if let Some(after) = query.recent_after {
            self.state_after_answer(after, query.boot, query.fresh_harnesses)
        } else {
            self.state_answer_hinted(query.fresh_harnesses)
        }
    }

    /// The snapshot whose `recent` holds only the rows created or changed after `after`, and
    /// the whole ring with `recent_reset` when `after` is above the ring's newest revision or
    /// `boot` is not this router's start time.
    fn state_after_answer(
        &self,
        after: u64,
        boot: Option<u64>,
        fresh_harnesses: bool,
    ) -> Response<RespBody> {
        self.live.polled(now_ms());
        let mut snapshot = self.snapshot_hinted(fresh_harnesses);
        let other_boot = boot.is_some_and(|boot| boot != snapshot.started_ms);
        snapshot.recent_reset = snapshot
            .recent
            .keep_after(after, snapshot.recent_rev, other_boot);
        let mut response = json_answer(
            StatusCode::OK,
            serde_json::to_string(&snapshot).unwrap_or_default(),
        );
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The snapshot as one JSON answer.
    pub fn state_answer(&self) -> Response<RespBody> {
        self.state_answer_hinted(false)
    }

    /// `state_answer`; `fresh_harnesses` asks for a recent harness check.
    pub fn state_answer_hinted(&self, fresh_harnesses: bool) -> Response<RespBody> {
        self.live.polled(now_ms());
        let mut response = json_answer(StatusCode::OK, self.snapshot_json(fresh_harnesses));
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The snapshot without its recent rows, for a page that does not show them. Every other field,
    /// the counts derived from the rows included, is the full answer's.
    pub fn state_slim_answer(&self) -> Response<RespBody> {
        self.state_slim_answer_hinted(false)
    }

    /// `state_slim_answer` with the harness hint of `state_answer_hinted`.
    pub fn state_slim_answer_hinted(&self, fresh_harnesses: bool) -> Response<RespBody> {
        self.live.polled(now_ms());
        let mut snapshot = self.snapshot_hinted(fresh_harnesses);
        snapshot.recent.withhold();
        let mut response = json_answer(
            StatusCode::OK,
            serde_json::to_string(&snapshot).unwrap_or_default(),
        );
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The snapshot after one quota refresh that counts as a viewer for that ask. The five
    /// minute limit per provider still holds, so a caller asking often reads the cached answer.
    pub async fn state_answer_with_quota(&self) -> Response<RespBody> {
        if let Some(quota) = &self.quota {
            quota.refresh(now_ms(), 1, &(self.enabled)()).await;
        }
        let mut response = json_answer(
            StatusCode::OK,
            serde_json::to_string(&self.snapshot_with(true)).unwrap_or_default(),
        );
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The history answer for a query string. The database work runs on a blocking thread.
    pub async fn history_answer(&self, query: &str) -> Response<RespBody> {
        let now = now_ms();
        let parsed = match history_view::parse(query, now, (self.inputs.retention)()) {
            Ok(parsed) => parsed,
            Err(Refusal::Bad(reason)) => return plain(StatusCode::BAD_REQUEST, &reason),
            Err(Refusal::UnknownView) => return plain(StatusCode::NOT_FOUND, "no such view"),
        };
        let open = Arc::clone(&self.inputs.history);
        let machine = Arc::clone(&self.inputs.sessions);
        let cache = Arc::clone(&self.history_cache);
        let query = query.to_string();
        let worked = tokio::task::spawn_blocking(move || match open() {
            None => Ok(history_view::empty_answer(&parsed).to_string()),
            Some(history) => {
                let key = CacheKey {
                    query,
                    newest: newest_signature(&history, now),
                    minute: now / 60_000,
                };
                cache.get_or_compute(key, || {
                    let aliases = if matches!(parsed, Query::Totals(_, GroupBy::Project, _)) {
                        folder_aliases(&machine().worktrees)
                    } else {
                        BTreeMap::new()
                    };
                    history_view::answer(&history, &parsed, &aliases).map(|value| value.to_string())
                })
            }
        })
        .await;
        let mut response = match worked {
            Ok(Ok(body)) => json_answer(StatusCode::OK, body),
            Ok(Err(_)) | Err(_) => plain(StatusCode::INTERNAL_SERVER_ERROR, "history unavailable"),
        };
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// The snapshot as a server-sent event stream: one at once, then at most four a second while
    /// the live state changes. `slim` leaves the recent rows out, as `/state?recent=0` does. Past
    /// `MAX_LIVE_STREAMS` open feeds the oldest gets an `evicted` event and closes. The task ends when the client leaves.
    pub fn live_answer(self: &Arc<Self>, slim: bool) -> Response<RespBody> {
        self.live_feed(slim, None, None)
    }

    /// The feed for a `/live` query string: `recent=0` is the slim feed, `recent_after=<rev>` the
    /// slim feed plus a `rows` event with the rows newer than `rev` after the snapshot and after
    /// each later change; a bad number is a 400.
    pub fn live_for_query(self: &Arc<Self>, query: Option<&str>) -> Response<RespBody> {
        let parsed = StateQuery::parse(query);
        if parsed.bad_after {
            return plain(
                StatusCode::BAD_REQUEST,
                "recent_after and boot are plain numbers",
            );
        }
        match parsed.recent_after {
            Some(after) => self.live_feed(true, Some(after), parsed.boot),
            None => self.live_feed(query == Some("recent=0"), None, None),
        }
    }

    fn live_feed(
        self: &Arc<Self>,
        slim: bool,
        after: Option<u64>,
        boot: Option<u64>,
    ) -> Response<RespBody> {
        let (tx, rx) = mpsc::channel(2);
        let evicted = self.register_feed();
        tokio::spawn(Arc::clone(self).feed(tx, slim, (after, boot), evicted));
        let mut response = Response::new(StreamingBody { rx }.boxed());
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// Adds a feed to the open set and closes the oldest ones past the cap. The receiver
    /// resolves when this feed is closed that way.
    fn register_feed(&self) -> oneshot::Receiver<()> {
        let (close, evicted) = oneshot::channel();
        let mut feeds = self.feeds.lock().unwrap_or_else(PoisonError::into_inner);
        // A finished feed has dropped its receiver; only open feeds count against the cap.
        feeds.retain(|feed| !feed.is_closed());
        feeds.push_back(close);
        while feeds.len() > MAX_LIVE_STREAMS {
            if let Some(oldest) = feeds.pop_front() {
                let _ = oldest.send(());
            }
        }
        evicted
    }

    /// One feed: its own snapshot at once, then each event the hub publishes, and a keep-alive
    /// comment while nothing is in flight.
    async fn feed(
        self: Arc<Self>,
        tx: mpsc::Sender<Result<Frame<Bytes>, huddle_router::server::BodyCut>>,
        slim: bool,
        (after, boot): (Option<u64>, Option<u64>),
        mut evicted: oneshot::Receiver<()>,
    ) {
        let _viewer = self.live.viewer();
        let mut events = self.join_hub(slim);
        let (mut snapshot, machine) = self.stream_snapshot();
        let first = snapshot.read_seq;
        if slim {
            snapshot.recent.withhold();
        }
        let mut idle = snapshot.in_flight.is_empty();
        let mut sent = machine.version;
        if !send(&tx, machine.bytes, &mut evicted).await
            || !send(&tx, event_line(&snapshot), &mut evicted).await
        {
            return;
        }
        let mut rows_rev = after;
        if !self
            .send_rows(&tx, &mut rows_rev, boot, true, &mut evicted)
            .await
        {
            return;
        }
        let mut last_sent = Instant::now();
        loop {
            let ping = idle.then(|| last_sent + self.inputs.ping_every);
            let event = tokio::select! {
                changed = events.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    // A hub build that began before this feed's own snapshot is older than it.
                    let event = events.borrow_and_update().clone();
                    if event.seq <= first {
                        continue;
                    }
                    Some(event)
                }
                () = sleep_until_some(ping) => None,
                _ = tx.closed() => return,
                _ = &mut evicted => {
                    tell_evicted(&tx);
                    return;
                }
                () = drained(self.drain.clone()) => return,
            };
            let text = match event {
                Some(event) => {
                    idle = event.idle;
                    // The sessions go out ahead of the first snapshot built against them.
                    if event.machine.version > sent {
                        sent = event.machine.version;
                        if !send(&tx, event.machine.bytes, &mut evicted).await {
                            return;
                        }
                    }
                    event.text
                }
                None => Bytes::from_static(b": ping\n\n"),
            };
            let is_event = text.starts_with(b"event:");
            if !send(&tx, text, &mut evicted).await {
                return;
            }
            if is_event
                && !self
                    .send_rows(&tx, &mut rows_rev, None, false, &mut evicted)
                    .await
            {
                return;
            }
            last_sent = Instant::now();
        }
    }

    /// Sends this feed its own small `rows` event: the rows newer than the last revision it
    /// sent. A feed that did not ask for rows sends nothing; `always` sends the first event even
    /// when it holds no rows, so the page learns the revision. False when the feed is gone.
    async fn send_rows(
        &self,
        tx: &mpsc::Sender<Result<Frame<Bytes>, huddle_router::server::BodyCut>>,
        sent: &mut Option<u64>,
        boot: Option<u64>,
        always: bool,
        evicted: &mut oneshot::Receiver<()>,
    ) -> bool {
        let Some(after) = *sent else {
            return true;
        };
        let (rev, rows, reset) = self.live.recent_since(after, boot);
        if rows.is_empty() && !always && !reset {
            return true;
        }
        *sent = Some(rev);
        let event = RowsEvent { rev, rows, reset };
        send(tx, frame_of("rows", &event), evicted).await
    }

    /// Subscribes a feed to the hub's form, starting the hub and its builder when none runs.
    fn join_hub(self: &Arc<Self>, slim: bool) -> watch::Receiver<Event> {
        let mut slot = self.lock_hub();
        if let Some(hub) = slot.as_ref() {
            return hub.form(slim).subscribe();
        }
        let empty = || {
            watch::channel(Event {
                text: Bytes::new(),
                machine: MachineFrame {
                    version: 0,
                    bytes: Bytes::new(),
                },
                idle: true,
                seq: 0,
            })
            .0
        };
        let hub = Arc::new(Hub {
            full: empty(),
            slim: empty(),
        });
        let events = hub.form(slim).subscribe();
        // Subscribed before the feed builds its own first snapshot, so no change after that
        // snapshot is lost.
        let changes = self.live.subscribe();
        *slot = Some(Arc::clone(&hub));
        tokio::spawn(Arc::clone(self).build(hub, changes));
        events
    }

    fn lock_hub(&self) -> MutexGuard<'_, Option<Arc<Hub>>> {
        self.hub.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The hub's builder: at most four snapshots a second while the live state changes, one
    /// every `BUSY_EVERY` while a request is in flight, each built once for every feed. It ends
    /// when the last feed leaves or the drain starts.
    async fn build(self: Arc<Self>, hub: Arc<Hub>, mut changes: watch::Receiver<u64>) {
        let mut last_built = Instant::now();
        let mut idle = self.live.idle();
        // After a push for a change, one more follows once the second it landed in has ended: the
        // per-second series counts whole seconds only.
        let mut settle: Option<Instant> = None;
        loop {
            let wake = settle.or_else(|| (!idle).then(|| last_built + BUSY_EVERY));
            let moved = tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    true
                }
                () = sleep_until_some(wake) => false,
                () = async { hub.full.closed().await; hub.slim.closed().await } => {
                    if self.leave_hub(&hub, false) {
                        return;
                    }
                    continue;
                }
                () = drained(self.drain.clone()) => break,
            };
            if moved {
                // Changes that land during the gap fold into the one snapshot that follows it.
                sleep_until(last_built + MIN_GAP).await;
                changes.borrow_and_update();
            }
            let (mut snapshot, machine) = self.stream_snapshot();
            let seq = snapshot.read_seq;
            idle = snapshot.in_flight.is_empty();
            if hub.full.receiver_count() > 0 {
                hub.full.send_replace(Event {
                    text: event_line(&snapshot),
                    machine: machine.clone(),
                    idle,
                    seq,
                });
            }
            if hub.slim.receiver_count() > 0 {
                snapshot.recent.withhold();
                hub.slim.send_replace(Event {
                    text: event_line(&snapshot),
                    machine,
                    idle,
                    seq,
                });
            }
            last_built = Instant::now();
            settle = moved.then(|| {
                let to_next_second = 1000 - now_ms() % 1000 + SETTLE_SLACK_MS;
                last_built + MIN_GAP.max(Duration::from_millis(to_next_second))
            });
        }
        self.leave_hub(&hub, true);
    }

    /// Takes the hub down, when `always` or when no feed reads it; false when a feed joined
    /// meanwhile. Feeds join under the same lock, so none joins a hub that is going.
    fn leave_hub(&self, hub: &Arc<Hub>, always: bool) -> bool {
        let mut slot = self.lock_hub();
        if !always && !hub.unread() {
            return false;
        }
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, hub))
        {
            *slot = None;
        }
        true
    }

    /// The latest sessions reading, joined. A new reading is credited to the live state once,
    /// and joined once; every snapshot until the next reading shares the joined copy.
    fn machine(&self) -> Arc<SessionsReading> {
        let latest = (self.inputs.sessions)();
        let mut reading = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::ptr::eq(reading.source.as_ptr(), Arc::as_ptr(&latest)) {
            self.live.credit(&latest.sessions);
            let mut view = SessionsReading::clone(&latest);
            join::reading(&mut view);
            reading.view = Arc::new(view);
            reading.source = Arc::downgrade(&latest);
        }
        Arc::clone(&reading.view)
    }

    /// The `machine` event for a joined reading, written once per reading.
    fn machine_frame(&self, machine: &Arc<SessionsReading>) -> MachineFrame {
        let mut slot = self
            .machine_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = slot.as_ref()
            && Arc::ptr_eq(&held.source, machine)
        {
            return held.frame.clone();
        }
        let frame = MachineFrame {
            version: slot.as_ref().map_or(1, |held| held.frame.version + 1),
            bytes: frame_of("machine", &**machine),
        };
        *slot = Some(FrameSlot {
            source: Arc::clone(machine),
            frame: frame.clone(),
        });
        frame
    }

    /// A snapshot for a live feed, without the sessions and worktrees, and the `machine` event
    /// that carries them. A session with a request in flight is marked working by the page from
    /// the snapshot's in-flight rows, so the reading changes only when the sessions do.
    fn stream_snapshot(&self) -> (Snapshot, MachineFrame) {
        let mut snapshot = self.build_snapshot(now_ms(), false, false, false);
        let machine = snapshot.machine.withhold();
        (snapshot, self.machine_frame(&machine))
    }

    fn snapshot_hinted(&self, fresh_harnesses: bool) -> Snapshot {
        self.build_snapshot(now_ms(), false, true, fresh_harnesses)
    }

    fn snapshot_with(&self, with_quota: bool) -> Snapshot {
        self.snapshot_at(now_ms(), with_quota)
    }

    /// The snapshot at `now`. `with_quota` adds the cached quota answers to a snapshot nobody
    /// watches. The log, git and process reads belong to a watched live state: an open feed, or a
    /// `/state` poll within the hold time.
    fn snapshot_at(&self, now: u64, with_quota: bool) -> Snapshot {
        self.build_snapshot(now, with_quota, true, false)
    }

    /// `mark_working` marks each session with a request in flight as working in the snapshot's
    /// own copy of the sessions.
    fn build_snapshot(
        &self,
        now: u64,
        with_quota: bool,
        mark_working: bool,
        fresh_harnesses: bool,
    ) -> Snapshot {
        let enabled = (self.enabled)();
        let mut lanes = vec![LaneMeta {
            id: "anthropic".to_owned(),
            name: "Anthropic".to_owned(),
            enabled: true,
            models: "claude-*".to_owned(),
            setup: None,
            key: None,
        }];
        lanes.extend(providers().iter().map(|provider| {
            let on = enabled.iter().any(|id| id == provider.id);
            LaneMeta {
                id: provider.id.to_owned(),
                name: provider.display.to_owned(),
                enabled: on,
                models: provider
                    .model_prefixes
                    .iter()
                    .map(|prefix| format!("{prefix}*"))
                    .collect::<Vec<_>>()
                    .join(", "),
                setup: (!on).then(|| format!("{}setup", provider.slash)),
                key: (self.inputs.key_present)(provider.id),
            }
        }));
        let watched = self.live.watched_at(now);
        let mut inputs = SnapshotInputs {
            version: self.inputs.version.clone(),
            pid: std::process::id(),
            wiring: (self.inputs.wiring)(),
            wiring_state: (self.inputs.wiring_state)(),
            lanes,
            jobs: (self.inputs.jobs)(),
            connections: (self.inputs.connections)(),
            supervision: (self.inputs.supervision)(),
            hosts: (self.inputs.hosts)(),
            config_faults: (self.inputs.config_faults)(),
            plugins: checking(),
            harnesses: checking(),
            ..SnapshotInputs::default()
        };
        if let Some(quota) = &self.quota {
            let viewers = self.live.viewers();
            if viewers > 0 {
                // The asks run off the snapshot's path; the answers land in a later snapshot.
                let (fetcher, ids) = (Arc::clone(quota), enabled);
                inputs.quota = quota.view();
                tokio::spawn(async move { fetcher.refresh(now_ms(), viewers, &ids).await });
            } else if with_quota {
                inputs.quota = quota.view();
            }
        }
        if watched {
            inputs.process = (self.inputs.process)();
            inputs.machine = self.machine();
            inputs.plugins = (self.inputs.plugins)();
            inputs.harnesses = (self.inputs.harnesses)(fresh_harnesses);
        }
        #[cfg(test)]
        self.builds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut snapshot = live_view::snapshot(&self.live, now, &inputs);
        if mark_working {
            join::apply(&mut snapshot);
        } else {
            join::credit_plugins(&mut snapshot);
        }
        snapshot
    }

    fn snapshot_json(&self, fresh_harnesses: bool) -> String {
        // The snapshot is plain data; an empty body keeps the answer well-formed.
        serde_json::to_string(&self.snapshot_hinted(fresh_harnesses)).unwrap_or_default()
    }
}

/// Each linked worktree's folder name mapped to its repository's name, so history rows written
/// under a folder name total under the repository.
fn folder_aliases(worktrees: &[Worktree]) -> BTreeMap<String, String> {
    worktrees
        .iter()
        .filter_map(|tree| {
            let folder = std::path::Path::new(&tree.path).file_name()?.to_str()?;
            (folder != tree.project).then(|| (folder.to_string(), tree.project.clone()))
        })
        .collect()
}

/// A one-line plain-text answer.
pub(crate) fn plain(status: StatusCode, reason: &str) -> Response<RespBody> {
    let mut response = Response::new(full_body(format!("{reason}\n")));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// One snapshot as a server-sent `snapshot` event.
/// The `rows` event: the recent rows newer than what a feed has sent, and the newest revision.
#[derive(serde::Serialize)]
struct RowsEvent {
    rev: u64,
    rows: Vec<RecentRow>,
    reset: bool,
}

fn event_line(snapshot: &Snapshot) -> Bytes {
    frame_of("snapshot", snapshot)
}

/// One server-sent event named `name`, its data the JSON of `value`, written into one buffer.
fn frame_of<T: serde::Serialize + ?Sized>(name: &str, value: &T) -> Bytes {
    let mut frame = Vec::with_capacity(16 * 1024);
    frame.extend_from_slice(b"event: ");
    frame.extend_from_slice(name.as_bytes());
    frame.extend_from_slice(b"\ndata: ");
    // The values are plain data; an empty body keeps the frame well-formed.
    if serde_json::to_writer(&mut frame, value).is_err() {
        frame.truncate(name.len() + 14);
    }
    frame.extend_from_slice(b"\n\n");
    Bytes::from(frame)
}

/// Resolves at `at`; never when there is none.
async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Sends one frame; false when the client is gone.
async fn send(
    tx: &mpsc::Sender<Result<Frame<Bytes>, huddle_router::server::BodyCut>>,
    text: Bytes,
    evicted: &mut oneshot::Receiver<()>,
) -> bool {
    tokio::select! {
        sent = tx.send(Ok(Frame::data(text))) => sent.is_ok(),
        _ = evicted => {
            tell_evicted(tx);
            false
        }
    }
}

/// The last frame of a feed closed for the cap. A page that gets it polls instead of
/// reconnecting, which would evict the next feed in turn. Best effort: a reader that has
/// stopped reading has a full queue and just sees the stream end.
fn tell_evicted(tx: &mpsc::Sender<Result<Frame<Bytes>, huddle_router::server::BodyCut>>) {
    let _ = tx.try_send(Ok(Frame::data(Bytes::from_static(
        b"event: evicted\ndata: {}\n\n",
    ))));
}

/// Resolves once `drain` has left Serving; never when there is no drain to watch.
async fn drained(drain: Option<watch::Receiver<Phase>>) {
    let Some(mut drain) = drain else {
        return std::future::pending().await;
    };
    if drain
        .wait_for(|phase| *phase != Phase::Serving)
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod gzip_tests {
    use super::accepts_gzip;

    #[test]
    fn accept_encoding_allows_gzip_only_with_a_positive_quality() {
        assert!(accepts_gzip(Some("gzip")));
        assert!(accepts_gzip(Some("br, GZIP;q=0.5")));
        assert!(accepts_gzip(Some("*")));
        assert!(!accepts_gzip(Some("identity")));
        assert!(!accepts_gzip(Some("gzip;q=0")));
        assert!(!accepts_gzip(None));
    }
}

#[cfg(test)]
mod l24_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use http_body_util::BodyExt;
    use huddle_sessions::{RequestTag, Session, SessionState, Usage};
    use hyper::body::Bytes;

    use super::{Dashboard, DashboardInputs, SessionsReading};
    use crate::join;
    use huddle_config::clock::now_ms;
    use huddle_router::live::{Finish, LiveState, RequestStart};
    use huddle_router::rows::InFlightRow;
    use huddle_router::server::RespBody;

    fn session(id: &str, request: &str) -> Session {
        Session {
            id: id.into(),
            title: String::new(),
            project: None,
            repo: None,
            worktree: None,
            cwd: Some("/p/huddle".into()),
            branch: None,
            model: None,
            state: SessionState::YourTurn,
            started_ms: None,
            last_ms: None,
            state_since_ms: None,
            open_tasks: 0,
            question_tool: None,
            context_tokens: None,
            context_limit: 200_000,
            cache_ttl_ms: 300_000,
            last_request_ms: None,
            agents: Vec::new(),
            request_ids: vec![RequestTag {
                request_id: request.into(),
                agent_id: "agent-x".into(),
                usage: Usage {
                    input: 10,
                    cache_read: 200,
                    cache_write: 30,
                    output: 70,
                },
                stop: None,
            }],
        }
    }

    /// A dashboard whose sessions closure answers one reading every time.
    fn rig() -> (Arc<Dashboard>, Arc<LiveState>) {
        let live = Arc::new(LiveState::new(now_ms()));
        let machine = Arc::new(SessionsReading {
            sessions: vec![session("s1", "req_A")],
            worktrees: Vec::new(),
        });
        let inputs = DashboardInputs {
            sessions: Arc::new(move || Arc::clone(&machine)),
            ..DashboardInputs::default()
        };
        let dashboard = Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new));
        (Arc::new(dashboard), live)
    }

    /// The next `snapshot` event's bytes, skipping keep-alive comments.
    async fn next_event(body: &mut RespBody) -> Bytes {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
                .await
                .expect("an event within 10 s")
                .expect("the feed is open")
                .expect("a frame");
            if let Ok(data) = frame.into_data()
                && data.starts_with(b"event: snapshot")
            {
                return data;
            }
        }
    }

    /// Starts and finishes one request, which moves the live state twice.
    fn request(live: &LiveState, upstream: &str) {
        let id = live.start(RequestStart {
            session: Some("s1".into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            now_ms: now_ms(),
        });
        live.finish(
            id,
            Finish {
                status: 200,
                upstream_id: Some(upstream.into()),
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn l24_credit_runs_once_per_sessions_reading() {
        let (dashboard, live) = rig();
        let mut feeds: Vec<RespBody> = (0..5)
            .map(|i| dashboard.live_answer(i % 2 == 0).into_body())
            .collect();
        for feed in &mut feeds {
            next_event(feed).await;
        }
        for n in 0..10 {
            request(&live, &format!("req_{n}"));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        for feed in &mut feeds {
            next_event(feed).await;
        }
        assert_eq!(live.credit_runs(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn l24_feeds_share_one_snapshot_per_change() {
        let (dashboard, live) = rig();
        let mut feeds: Vec<RespBody> = (0..5)
            .map(|_| dashboard.live_answer(false).into_body())
            .collect();
        for feed in &mut feeds {
            next_event(feed).await;
        }
        // Past the gap after any earlier build, so the change is built once at once.
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        let before = dashboard.builds.load(Ordering::Relaxed);
        live.note_event(now_ms(), "l24 one change");
        let mut events = Vec::new();
        for feed in &mut feeds {
            events.push(next_event(feed).await);
        }
        let built = dashboard.builds.load(Ordering::Relaxed) - before;
        assert_eq!(built, 1, "one build for five feeds");
        assert!(events.iter().all(|event| *event == events[0]));
    }

    #[test]
    fn l24_a_snapshot_holds_the_machine_without_a_deep_clone() {
        let live = Arc::new(LiveState::new(now_ms()));
        let machine = Arc::new(SessionsReading {
            sessions: vec![session("s1", "req_A")],
            worktrees: Vec::new(),
        });
        let inputs = crate::live_view::SnapshotInputs {
            machine: Arc::clone(&machine),
            ..crate::live_view::SnapshotInputs::default()
        };
        let mut first = crate::live_view::snapshot(&live, now_ms(), &inputs);
        let second = crate::live_view::snapshot(&live, now_ms(), &inputs);
        assert_eq!(Arc::strong_count(&machine), 4);
        assert!(Arc::ptr_eq(&first.machine.reading, &second.machine.reading));
        // A session with a request in flight does not copy the reading either.
        first.in_flight = vec![InFlightRow {
            id: 1,
            started_ms: 0,
            last_byte_ms: 0,
            session: Some("s1".into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            agent: None,
        }];
        join::apply(&mut first);
        assert!(Arc::ptr_eq(&first.machine.reading, &machine));
        assert_eq!(Arc::strong_count(&machine), 4);
        // The page still reads `sessions` and `worktrees` at the top level.
        let json = serde_json::to_value(&first).expect("json");
        assert_eq!(json["sessions"][0]["id"], "s1");
        assert_eq!(json["sessions"][0]["state"], "working");
        assert_eq!(json["worktrees"], serde_json::json!([]));
        assert!(json.get("machine").is_none());
    }
}

#[cfg(test)]
mod l28_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use http_body_util::BodyExt;
    use huddle_sessions::{RequestTag, Session, SessionState, Usage};
    use hyper::body::Bytes;

    use super::{Dashboard, DashboardInputs, Event, SessionsReading};
    use huddle_config::clock::now_ms;
    use huddle_router::connect::Phase;
    use huddle_router::live::{Finish, LiveState, RequestStart};
    use huddle_router::server::RespBody;

    fn session(request: &str) -> Session {
        Session {
            id: "s1".into(),
            title: String::new(),
            project: None,
            repo: None,
            worktree: None,
            cwd: Some("/p/huddle".into()),
            branch: None,
            model: None,
            state: SessionState::YourTurn,
            started_ms: None,
            last_ms: None,
            state_since_ms: None,
            open_tasks: 0,
            question_tool: None,
            context_tokens: None,
            context_limit: 200_000,
            cache_ttl_ms: 300_000,
            last_request_ms: None,
            agents: Vec::new(),
            request_ids: vec![RequestTag {
                request_id: request.into(),
                agent_id: "agent-x".into(),
                usage: Usage {
                    input: 10,
                    cache_read: 200,
                    cache_write: 30,
                    output: 70,
                },
                stop: None,
            }],
        }
    }

    /// A request that finished with the upstream id `req_A`, whose session tag lands later.
    fn finish_request(live: &LiveState) {
        let id = live.start(RequestStart {
            session: Some("s1".into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            now_ms: now_ms(),
        });
        live.finish(
            id,
            Finish {
                status: 200,
                upstream_id: Some("req_A".into()),
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
    }

    type Sessions = super::CreditSessions;

    /// A sessions input that models the daemon's cache: the first ask returns the old reading
    /// and starts a read; the tagged reading comes back from the next ask on.
    fn cache_like(asks: Arc<AtomicUsize>) -> Sessions {
        let old = Arc::new(Vec::new());
        let tagged = Arc::new(vec![session("req_A")]);
        Arc::new(move || {
            if asks.fetch_add(1, Ordering::Relaxed) == 0 {
                Arc::clone(&old)
            } else {
                Arc::clone(&tagged)
            }
        })
    }

    /// A dashboard on `sessions` with a 40 ms quiet wait and a 20 ms follow-up wait.
    fn fast(live: &Arc<LiveState>, sessions: Sessions) -> Arc<Dashboard> {
        let inputs = DashboardInputs {
            credit_sessions: sessions,
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(40))
                .with_credit_follow_up(Duration::from_millis(20)),
        );
        dashboard.credit_after_finishes();
        dashboard
    }

    #[tokio::test]
    async fn l28_the_last_request_is_credited_while_the_router_stays_idle() {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let _dashboard = fast(&live, cache_like(Arc::clone(&asks)));
        finish_request(&live);
        // No feed, no poll, no other request: only the router's own follow-up can credit it.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let snapshot = crate::live_view::snapshot(
            &live,
            now_ms(),
            &crate::live_view::SnapshotInputs::default(),
        );
        let row = snapshot.recent.first().expect("the finished request");
        assert_eq!(row.agent.as_deref(), Some("s1:agent-x"));
        assert_eq!(row.tokens_out, Some(70));
        assert_eq!(asks.load(Ordering::Relaxed), 2, "the ask and one follow-up");
    }

    #[tokio::test]
    async fn l28_a_pass_stops_after_two_follow_up_asks() {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let never = Arc::new(Vec::new());
        let sessions: Sessions = Arc::new({
            let asks = Arc::clone(&asks);
            move || {
                asks.fetch_add(1, Ordering::Relaxed);
                Arc::clone(&never)
            }
        });
        let _dashboard = fast(&live, sessions);
        finish_request(&live);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            asks.load(Ordering::Relaxed),
            3,
            "one ask and two follow-ups"
        );
    }

    #[tokio::test]
    async fn l28_no_reading_while_a_page_is_open() {
        let (dashboard, live, asks) = counting();
        let _feed = dashboard.join_hub(false);
        finish_request(&live);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 0);
    }

    /// A dashboard with a counting sessions closure and a 200 ms quiet wait, its credit task on.
    fn counting() -> (Arc<Dashboard>, Arc<LiveState>, Arc<AtomicUsize>) {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let after = Arc::new(vec![session("req_A")]);
        let inputs = DashboardInputs {
            credit_sessions: Arc::new({
                let asks = Arc::clone(&asks);
                move || {
                    asks.fetch_add(1, Ordering::Relaxed);
                    Arc::clone(&after)
                }
            }),
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(200))
                .with_credit_follow_up(Duration::from_millis(20)),
        );
        dashboard.credit_after_finishes();
        (dashboard, live, asks)
    }

    /// The clock is paused, so it moves only when every task waits: a slow runner that stalls
    /// the process cannot open a 200 ms gap between two finishes.
    #[tokio::test(start_paused = true)]
    async fn l28_no_reading_is_taken_while_requests_keep_flowing() {
        let (_dashboard, live, asks) = counting();
        // A finish every 10 ms for 800 ms: never quiet for 200 ms.
        for _ in 0..80 {
            finish_request(&live);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(asks.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn l28_one_reading_follows_a_quiet_spell() {
        let (_dashboard, live, asks) = counting();
        for _ in 0..5 {
            finish_request(&live);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 1);
    }

    /// A dashboard on the cache-like sessions input with a 200 ms quiet wait and a 500 ms
    /// longest wait; the asks it takes are counted.
    fn steady() -> (Arc<Dashboard>, Arc<LiveState>, Arc<AtomicUsize>) {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let inputs = DashboardInputs {
            credit_sessions: cache_like(Arc::clone(&asks)),
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(200))
                .with_credit_max_wait(Duration::from_millis(500))
                .with_credit_follow_up(Duration::from_millis(20)),
        );
        dashboard.credit_after_finishes();
        (dashboard, live, asks)
    }

    /// Finishes a request every 50 ms for `total`.
    async fn finish_steadily(live: Arc<LiveState>, total: Duration) {
        let end = tokio::time::Instant::now() + total;
        while tokio::time::Instant::now() < end {
            finish_request(&live);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn x48_a_finish_is_credited_while_requests_keep_arriving() {
        let (_dashboard, live, asks) = steady();
        let load = tokio::spawn(finish_steadily(
            Arc::clone(&live),
            Duration::from_millis(1500),
        ));
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(asks.load(Ordering::Relaxed) >= 1, "no pass before 800 ms");
        let snapshot = crate::live_view::snapshot(
            &live,
            now_ms(),
            &crate::live_view::SnapshotInputs::default(),
        );
        let oldest = snapshot.recent.last().expect("the first finished request");
        assert_eq!(oldest.agent.as_deref(), Some("s1:agent-x"));
        load.abort();
    }

    #[tokio::test]
    async fn x48_a_quiet_router_still_waits_credit_after() {
        let (_dashboard, live, asks) = steady();
        finish_request(&live);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 0, "too early for a pass");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            asks.load(Ordering::Relaxed) >= 1,
            "the pass ran at credit_after"
        );
    }

    #[tokio::test]
    async fn x48_a_steady_load_asks_at_most_once_per_max_wait() {
        let live = Arc::new(LiveState::new(now_ms()));
        let times = Arc::new(Mutex::new(Vec::<std::time::Instant>::new()));
        let tagged = Arc::new(vec![session("req_A")]);
        let inputs = DashboardInputs {
            credit_sessions: Arc::new({
                let times = Arc::clone(&times);
                move || {
                    if let Ok(mut times) = times.lock() {
                        times.push(std::time::Instant::now());
                    }
                    Arc::clone(&tagged)
                }
            }),
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(200))
                .with_credit_max_wait(Duration::from_millis(500))
                .with_credit_follow_up(Duration::from_millis(20)),
        );
        dashboard.credit_after_finishes();
        let load = tokio::spawn(finish_steadily(
            Arc::clone(&live),
            Duration::from_millis(2000),
        ));
        tokio::time::sleep(Duration::from_millis(2000)).await;
        load.abort();
        // A pass is a run of asks less than 100 ms apart.
        let times = times.lock().expect("the ask times").clone();
        let passes = times
            .iter()
            .enumerate()
            .filter(|(i, t)| *i == 0 || t.duration_since(times[i - 1]) > Duration::from_millis(100))
            .count();
        assert!((1..=5).contains(&passes), "{passes} passes in 2 s");
    }

    #[tokio::test]
    async fn l28_no_reading_when_nothing_is_pending() {
        let (_dashboard, live, asks) = counting();
        // Finished without an upstream id: nothing a session tag could credit.
        let id = live.start(RequestStart {
            session: Some("s1".into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            now_ms: now_ms(),
        });
        live.finish(
            id,
            Finish {
                status: 200,
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn l46_no_reading_when_the_only_pending_row_is_already_credited() {
        let (_dashboard, live, asks) = counting();
        finish_request(&live);
        // The reading that credits it lands before the pass wakes: nothing is left to ask for.
        let tagged = session("req_A");
        live.credit(std::slice::from_ref(&tagged));
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn l28_events_that_are_not_finishes_wake_no_pass() {
        let (_dashboard, live, asks) = counting();
        finish_request(&live);
        tokio::time::sleep(Duration::from_millis(700)).await;
        let after_first = asks.load(Ordering::Relaxed);
        // Probe rounds file events while the path is down: no finish, no reading.
        for _ in 0..5 {
            live.note_event(now_ms(), "huddle-router: probe x");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(asks.load(Ordering::Relaxed), after_first);
    }

    #[tokio::test]
    async fn l28_nothing_is_read_while_nothing_finishes() {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let inputs = DashboardInputs {
            credit_sessions: Arc::new({
                let asks = Arc::clone(&asks);
                move || {
                    asks.fetch_add(1, Ordering::Relaxed);
                    Arc::new(Vec::new())
                }
            }),
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(live, inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(40)),
        );
        dashboard.credit_after_finishes();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(asks.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn l46_the_drain_ends_the_pass_during_its_follow_up_wait() {
        let live = Arc::new(LiveState::new(now_ms()));
        let asks = Arc::new(AtomicUsize::new(0));
        let never = Arc::new(Vec::new());
        let inputs = DashboardInputs {
            credit_sessions: Arc::new({
                let asks = Arc::clone(&asks);
                move || {
                    asks.fetch_add(1, Ordering::Relaxed);
                    Arc::clone(&never)
                }
            }),
            ..DashboardInputs::default()
        };
        let (phase, watched) = tokio::sync::watch::channel(Phase::Serving);
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(40))
                .with_credit_follow_up(Duration::from_millis(500))
                .ending_with(watched),
        );
        dashboard.credit_after_finishes();
        finish_request(&live);
        let start = std::time::Instant::now();
        while asks.load(Ordering::Relaxed) == 0 && start.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(asks.load(Ordering::Relaxed), 1, "the pass asked once");
        // The drain arrives while the pass sits in its follow-up wait: the second ask
        // never happens.
        phase.send_modify(|phase| *phase = Phase::Draining);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            asks.load(Ordering::Relaxed),
            1,
            "the drain ended the pass inside the follow-up wait"
        );
    }

    #[test]
    fn l28_the_watch_ends_after_the_hold_time() {
        let asks = Arc::new(AtomicUsize::new(0));
        let inputs = DashboardInputs {
            sessions: Arc::new({
                let asks = Arc::clone(&asks);
                move || {
                    asks.fetch_add(1, Ordering::Relaxed);
                    Arc::new(SessionsReading::default())
                }
            }),
            ..DashboardInputs::default()
        };
        let live = Arc::new(LiveState::new(0));
        let dashboard = Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new));
        let polled = 1_000_000;
        live.polled(polled);
        dashboard.snapshot_at(polled + 4_999, false);
        assert_eq!(asks.load(Ordering::Relaxed), 1, "within the hold time");
        dashboard.snapshot_at(polled + 5_000, false);
        assert_eq!(
            asks.load(Ordering::Relaxed),
            1,
            "at the end of the hold time"
        );
        // A later poll holds it again.
        live.polled(polled + 6_000);
        dashboard.snapshot_at(polled + 7_000, false);
        assert_eq!(asks.load(Ordering::Relaxed), 2);
    }

    /// The next `snapshot` event's bytes, skipping keep-alive comments.
    async fn next_event(body: &mut RespBody) -> Bytes {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
                .await
                .expect("an event within 10 s")
                .expect("the feed is open")
                .expect("a frame");
            if let Ok(data) = frame.into_data()
                && data.starts_with(b"event: snapshot")
            {
                return data;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn l28_a_joining_feed_skips_an_older_hub_frame() {
        let dashboard = Arc::new(Dashboard::new(
            Arc::new(LiveState::new(now_ms())),
            DashboardInputs::default(),
            Arc::new(Vec::new),
        ));
        let mut feed = dashboard.live_answer(false).into_body();
        next_event(&mut feed).await;
        let hub = Arc::clone(
            Mutex::lock(&dashboard.hub)
                .expect("hub lock")
                .as_ref()
                .expect("the hub of the open feed"),
        );
        // A build that started before the feed's own snapshot publishes late.
        hub.full.send_replace(Event {
            text: Bytes::from_static(b"event: snapshot\ndata: {\"stale\":true}\n\n"),
            machine: super::MachineFrame {
                version: 0,
                bytes: Bytes::new(),
            },
            idle: true,
            seq: 1,
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        hub.full.send_replace(Event {
            text: Bytes::from_static(b"event: snapshot\ndata: {\"fresh\":true}\n\n"),
            machine: super::MachineFrame {
                version: 0,
                bytes: Bytes::new(),
            },
            idle: true,
            seq: u64::MAX,
        });
        let next = next_event(&mut feed).await;
        assert!(next.windows(5).any(|w| w == b"fresh"), "{next:?}");
    }

    /// The dashboard holds its reading's source only as a `Weak`: after one read, dropping
    /// the machine leaves the dashboard's source pointing at nothing.
    #[test]
    fn l55_the_dashboard_does_not_keep_a_reading_alive() {
        let live = Arc::new(LiveState::new(now_ms()));
        let machine = Arc::new(SessionsReading {
            sessions: vec![session("req_A")],
            worktrees: Vec::new(),
        });
        let source = Arc::downgrade(&machine);
        let inputs = DashboardInputs {
            sessions: Arc::new(move || source.upgrade().expect("the test holds the machine")),
            ..DashboardInputs::default()
        };
        let dashboard = Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new));
        dashboard.machine();
        assert_eq!(
            dashboard
                .reading
                .lock()
                .expect("reading lock")
                .source
                .strong_count(),
            1,
            "the read stored the machine as its source",
        );
        drop(machine);
        assert_eq!(
            dashboard
                .reading
                .lock()
                .expect("reading lock")
                .source
                .strong_count(),
            0,
            "only the cache keeps a reading alive; the dashboard holds a Weak",
        );
    }
}

#[cfg(test)]
mod x243_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use huddle_sessions::{RequestTag, Session, SessionState, Usage};

    use super::{Dashboard, DashboardInputs, SessionsReading};
    use huddle_config::clock::now_ms;
    use huddle_router::live::{Finish, LiveState, RequestStart};
    use huddle_router::rows::RecentRow;

    fn session() -> Session {
        Session {
            id: "s1".into(),
            title: String::new(),
            project: None,
            repo: None,
            worktree: None,
            cwd: Some("/p/huddle".into()),
            branch: None,
            model: None,
            state: SessionState::YourTurn,
            started_ms: None,
            last_ms: None,
            state_since_ms: None,
            open_tasks: 0,
            question_tool: None,
            context_tokens: None,
            context_limit: 200_000,
            cache_ttl_ms: 300_000,
            last_request_ms: None,
            agents: Vec::new(),
            request_ids: vec![RequestTag {
                request_id: "req_A".into(),
                agent_id: "agent-x".into(),
                usage: Usage {
                    input: 10,
                    cache_read: 200,
                    cache_write: 30,
                    output: 70,
                },
                stop: Some("end_turn".into()),
            }],
        }
    }

    /// A request that finished with the upstream id `req_A`, whose session tag lands later.
    fn finish_request(live: &LiveState) {
        let id = live.start(RequestStart {
            session: Some("s1".into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            now_ms: now_ms(),
        });
        live.finish(
            id,
            Finish {
                status: 200,
                upstream_id: Some("req_A".into()),
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
    }

    /// What a credit sets on a row: the agent, the usage and the stop reason.
    type Credited = (
        Option<String>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<String>,
    );

    fn credited(live: &LiveState) -> Credited {
        let (_, rows, _) = live.recent_since(0, None);
        let row: &RecentRow = rows.first().expect("the finished request");
        (
            row.agent.clone(),
            row.tokens_in,
            row.tokens_out,
            row.cache_read,
            row.cache_write,
            row.stop.clone(),
        )
    }

    #[tokio::test]
    async fn x243_the_credit_pass_never_asks_for_the_page_reading() {
        let live = Arc::new(LiveState::new(now_ms()));
        let page_reads = Arc::new(AtomicUsize::new(0));
        let tagged = Arc::new(vec![session()]);
        let inputs = DashboardInputs {
            // Stands in for the reader that also lists the worktrees.
            sessions: Arc::new({
                let page_reads = Arc::clone(&page_reads);
                move || {
                    page_reads.fetch_add(1, Ordering::Relaxed);
                    Arc::new(SessionsReading::default())
                }
            }),
            credit_sessions: Arc::new(move || Arc::clone(&tagged)),
            ..DashboardInputs::default()
        };
        let dashboard = Arc::new(
            Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new))
                .with_credit_after(Duration::from_millis(10)),
        );
        dashboard.credit_after_finishes();
        finish_request(&live);
        let start = std::time::Instant::now();
        while credited(&live).0.is_none() && start.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(page_reads.load(Ordering::Relaxed), 0, "no page reading");
        let by_pass = credited(&live);
        assert_eq!(by_pass.0.as_deref(), Some("s1:agent-x"));

        // The same session credited the page's way, through `machine()`.
        let page_live = Arc::new(LiveState::new(now_ms()));
        let machine = Arc::new(SessionsReading {
            sessions: vec![session()],
            worktrees: Vec::new(),
        });
        let page_inputs = DashboardInputs {
            sessions: Arc::new(move || Arc::clone(&machine)),
            ..DashboardInputs::default()
        };
        let page = Dashboard::new(Arc::clone(&page_live), page_inputs, Arc::new(Vec::new));
        finish_request(&page_live);
        page.machine();
        assert_eq!(by_pass, credited(&page_live));
    }
}

#[cfg(test)]
mod l30_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use http_body_util::BodyExt;
    use huddle_sessions::{Session, SessionState};

    use super::{Dashboard, DashboardInputs, SessionsReading};
    use huddle_config::clock::now_ms;
    use huddle_router::live::{Finish, LiveState, RequestStart};
    use huddle_router::server::RespBody;

    fn session(id: &str) -> Session {
        Session {
            id: id.into(),
            title: format!("A session titled {id} with some words in it"),
            project: Some("huddle".into()),
            repo: Some("huddle".into()),
            worktree: None,
            cwd: Some("/Users/someone/Playground/huddle".into()),
            branch: Some("feat/some-branch".into()),
            model: Some("claude-opus-5-5".into()),
            state: SessionState::YourTurn,
            started_ms: None,
            last_ms: None,
            state_since_ms: None,
            open_tasks: 0,
            question_tool: None,
            context_tokens: None,
            context_limit: 200_000,
            cache_ttl_ms: 300_000,
            last_request_ms: None,
            agents: Vec::new(),
            request_ids: Vec::new(),
        }
    }

    fn rig(sessions: usize) -> (Arc<Dashboard>, Arc<LiveState>) {
        let live = Arc::new(LiveState::new(now_ms()));
        let machine = Arc::new(SessionsReading {
            sessions: (0..sessions).map(|n| session(&format!("s{n}"))).collect(),
            worktrees: Vec::new(),
        });
        let inputs = DashboardInputs {
            sessions: Arc::new(move || Arc::clone(&machine)),
            ..DashboardInputs::default()
        };
        let dashboard = Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new));
        (Arc::new(dashboard), live)
    }

    /// Every frame the feed sends until it has been quiet for `quiet`.
    async fn frames(body: &mut RespBody, quiet: Duration) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(Some(Ok(frame))) = tokio::time::timeout(quiet, body.frame()).await {
            if let Ok(data) = frame.into_data() {
                out.push(String::from_utf8_lossy(&data).into_owned());
            }
        }
        out
    }

    /// The JSON of a frame's `data:` line.
    fn data_of(frame: &str) -> serde_json::Value {
        let data = frame.lines().find_map(|l| l.strip_prefix("data: "));
        serde_json::from_str(data.unwrap_or("null")).unwrap_or_default()
    }

    fn request(live: &LiveState, session: &str) {
        let id = live.start(RequestStart {
            session: Some(session.into()),
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            now_ms: now_ms(),
        });
        live.finish(
            id,
            Finish {
                status: 200,
                now_ms: now_ms(),
                ..Finish::default()
            },
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn l30_a_machine_event_goes_out_only_when_sessions_change() {
        let (dashboard, live) = rig(3);
        let mut feed = dashboard.live_answer(true).into_body();
        let mut seen = frames(&mut feed, Duration::from_millis(300)).await;
        for _ in 0..10 {
            request(&live, "s1");
            tokio::time::sleep(Duration::from_millis(300)).await;
            seen.extend(frames(&mut feed, Duration::from_millis(50)).await);
        }
        let snapshots = seen
            .iter()
            .filter(|f| f.starts_with("event: snapshot"))
            .count();
        let machines = seen
            .iter()
            .filter(|f| f.starts_with("event: machine"))
            .count();
        assert!(snapshots >= 10, "{snapshots} snapshot events");
        assert_eq!(machines, 1, "one sessions reading, one machine event");
        for frame in seen.iter().filter(|f| f.starts_with("event: snapshot")) {
            let json = data_of(frame);
            assert!(
                json.get("sessions").is_none(),
                "a snapshot carries no sessions"
            );
            assert!(
                json.get("worktrees").is_none(),
                "a snapshot carries no worktrees"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn l30_a_slim_event_is_written_once() {
        let (dashboard, _live) = rig(300);
        let mut feed = dashboard.live_answer(true).into_body();
        let seen = frames(&mut feed, Duration::from_millis(300)).await;
        let snapshot = seen
            .iter()
            .find(|f| f.starts_with("event: snapshot"))
            .expect("a snapshot event");
        assert!(data_of(snapshot).get("sessions").is_none());
        assert!(snapshot.len() < 12_000, "{} bytes", snapshot.len());
        let machine = seen
            .iter()
            .find(|f| f.starts_with("event: machine"))
            .expect("a machine event");
        assert!(machine.contains("\"sessions\""));
        assert!(machine.starts_with("event: machine\ndata: {"));
        assert!(machine.ends_with("\n\n"));
    }
}

#[cfg(test)]
mod state_query_tests {
    use super::StateQuery;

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
}
