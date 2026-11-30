//! huddle-router: live state. The dashboard's counters, request ring and in-flight set, held in memory.
//! The core takes every timestamp as a parameter and does no I/O.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use huddle_history::{Credit, Row};
use huddle_sessions::{RequestTag, Session};
use tokio::sync::watch;

use crate::answer_facts::PlanUsage;
use crate::answer_stats::AnswerStats;
use crate::finished::{CLIENT_LEFT, history_row, is_error, non_negative, prompt_tokens, reason};
use crate::recent_counts::{self, RecentCounts};
use crate::router_events::{EventRow, PathFailing, PathRecovery, PathView, RouterEvents};
use crate::rows::{InFlightRow, LaneLast, LaneRow, LastError, RecentRow, lane_row};
use crate::sse::Usage;
use crate::stats::{self, Buckets, MAX_MODELS, ModelRow, ModelSeries, Sample};
use crate::trace::Conn;

/// Finished requests the ring keeps, newest first.
const RING_CAPACITY: usize = 200;
/// Time-to-first-byte samples kept per lane for the percentiles.
const TTFT_SAMPLES: usize = 500;
/// Seconds the requests-per-second series covers.
const SECONDS: usize = 60;
/// The window `errors_5m` counts over.
const ERROR_WINDOW_MS: u64 = 5 * 60 * 1000;

/// Where finished requests and the credits applied to them go. Both calls run on the request
/// path and must not block: an implementation queues the work and returns.
pub trait HistorySink: Send + Sync {
    fn finished(&self, row: Row);
    fn credited(&self, credits: Vec<Credit>);
    /// How many finished rows this sink lost: a full queue, a failed write or a database it
    /// could not open. The health answer reports it.
    fn dropped(&self) -> u64 {
        0
    }
}

/// What the caller knows when a model request arrives.
#[derive(Debug, Clone)]
pub struct RequestStart {
    /// The `x-claude-code-session-id` header value, when the request has one.
    pub session: Option<String>,
    pub model: String,
    pub lane: String,
    pub now_ms: u64,
}

/// How a request ended.
#[derive(Debug, Clone, Default)]
pub struct Finish {
    pub status: u16,
    /// One line on why the request failed, when it did; decides `timeout` and `refused`.
    pub error: Option<String>,
    pub usage: Option<Usage>,
    /// The upstream's `request-id`, on the Anthropic lane.
    pub upstream_id: Option<String>,
    /// Plan usage the answer's headers carried.
    pub plan: Option<PlanUsage>,
    /// The first attempt's connection kind, dial time and router time; see `Telemetry`.
    pub conn: Option<Conn>,
    pub dial_ms: Option<u64>,
    pub router_us: Option<u64>,
    /// What the answer added to the history row.
    pub stats: AnswerStats,
    /// The id the request got on arrival while capture was on.
    pub capture: Option<u64>,
    pub now_ms: u64,
}

/// One lane as the caller describes it; the counters come from the live state.
#[derive(Debug, Clone)]
pub struct LaneMeta {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// The model pattern the lane claims, such as `kimi-*`.
    pub models: String,
    /// The command that sets the lane up, shown for a lane that is off.
    pub setup: Option<String>,
    /// Whether the keystore holds a key; `None` for Anthropic.
    pub key: Option<bool>,
}

/// Everything a snapshot reads from the live state, copied by `LiveState::copy`.
pub struct LiveCopy {
    pub started_ms: u64,
    pub per_second: Vec<u32>,
    pub in_flight: Vec<InFlightRow>,
    pub recent: Vec<RecentRow>,
    pub lanes: Vec<LaneRow>,
    pub plan: Option<PlanUsage>,
    pub buckets: Buckets,
    pub models: Vec<ModelRow>,
    pub recent_counts: RecentCounts,
    pub recent_rev: u64,
    pub errors_5m: u32,
    pub last_error: Option<LastError>,
    pub read_seq: u64,
    pub events: Vec<EventRow>,
    pub path: PathView,
}

/// The time of a request's latest answer byte. The request's tap holds one handle and the
/// live state's in-flight row holds the other, so a frame moves the time without the live lock.
#[derive(Clone, Debug)]
pub struct ByteClock(Arc<AtomicU64>);

impl ByteClock {
    fn new(now_ms: u64) -> Self {
        Self(Arc::new(AtomicU64::new(now_ms)))
    }

    /// Any answer frame after the first: only the last byte time moves, and no change is
    /// announced.
    pub fn byte(&self, now_ms: u64) {
        self.0.store(now_ms, Ordering::Relaxed);
    }

    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

struct Active {
    started_ms: u64,
    first_byte_ms: Option<u64>,
    last_byte: ByteClock,
    session: Option<String>,
    model: String,
    lane: String,
}

#[derive(Default, Clone)]
pub(crate) struct LaneStats {
    pub(crate) requests: u64,
    pub(crate) errors: u64,
    pub(crate) tokens_in: u64,
    pub(crate) tokens_out: u64,
    pub(crate) ttfts: VecDeque<u64>,
    pub(crate) last: Option<LaneLast>,
}

/// Requests waiting for a log's usage that the live state remembers; the oldest are forgotten
/// first, and the history fill still settles them.
const MAX_UNREAD: usize = 4096;

/// How many sessions readings a finished request can sit without its tag and still keep the
/// credit pass asking: one pass asks at most three times (`CREDIT_FOLLOW_UPS` follow-ups
/// included), so a row one whole pass could not credit — a request the session logs never
/// name — stops waking every later quiet spell.
const PENDING_READS: u8 = 3;

struct Inner {
    next_id: u64,
    /// The newest `rev` handed to a recent row.
    rev: u64,
    active: HashMap<u64, Active>,
    recent: VecDeque<RecentRow>,
    lanes: HashMap<String, LaneStats>,
    models: HashMap<String, ModelSeries>,
    /// Finished requests that still wait for a session log's usage, by upstream id; the value is
    /// the lane that served them. A credit adds its tokens to that lane once, whether or not the
    /// request's sample is still in the window.
    unread: HashMap<String, String>,
    /// `unread` keys, oldest first; at most `MAX_UNREAD` ids are kept.
    unread_order: VecDeque<String>,
    plan: Option<PlanUsage>,
    /// `(second, count)` slots indexed by `second % 60`; a slot counts only while its second matches.
    buckets: [(u64, u32); SECONDS],
    error_times: VecDeque<u64>,
    last_error: Option<LastError>,
}

/// How long a `/state` poll keeps the live state watched: past the page's default one second
/// refresh, so a polling page always finds the machine state read.
const POLL_HOLD_MS: u64 = 5_000;

/// Counters, the last 200 requests and the in-flight set. One mutex, held only inside a call.
pub struct LiveState {
    started_ms: u64,
    inner: Mutex<Inner>,
    changes: watch::Sender<u64>,
    /// Moves on every `finish` only, so a credit pass wakes for nothing else.
    finishes: watch::Sender<u64>,
    /// How many live-state reads snapshots took.
    reads: AtomicU64,
    viewers: AtomicUsize,
    /// The time, in milliseconds, until which a `/state` poll keeps the live state watched.
    polled_until_ms: AtomicU64,
    sink: Option<Arc<dyn HistorySink>>,
    events: RouterEvents,
    /// How many times `credit` ran.
    credit_runs: AtomicUsize,
}

impl LiveState {
    /// How many times `credit` ran; the dashboard's tests count readings with it.
    pub fn credit_runs(&self) -> usize {
        self.credit_runs.load(Ordering::Relaxed)
    }

    pub fn new(started_ms: u64) -> LiveState {
        LiveState::build(started_ms, None)
    }

    /// A live state that hands every finished request and every applied credit to `sink`.
    pub fn with_sink(started_ms: u64, sink: Arc<dyn HistorySink>) -> LiveState {
        LiveState::build(started_ms, Some(sink))
    }

    fn build(started_ms: u64, sink: Option<Arc<dyn HistorySink>>) -> LiveState {
        LiveState {
            started_ms,
            inner: Mutex::new(Inner {
                next_id: 1,
                rev: 0,
                active: HashMap::new(),
                recent: VecDeque::new(),
                lanes: HashMap::new(),
                models: HashMap::new(),
                unread: HashMap::new(),
                unread_order: VecDeque::new(),
                plan: None,
                buckets: [(0, 0); SECONDS],
                error_times: VecDeque::new(),
                last_error: None,
            }),
            changes: watch::channel(0).0,
            finishes: watch::channel(0).0,
            reads: AtomicU64::new(0),
            viewers: AtomicUsize::new(0),
            polled_until_ms: AtomicU64::new(0),
            sink,
            events: RouterEvents::default(),
            credit_runs: AtomicUsize::new(0),
        }
    }

    /// Files one router event line for the dashboard.
    pub fn note_event(&self, now_ms: u64, line: &str) {
        self.events.note(now_ms, line);
        self.bump();
    }

    /// One upstream attempt failed in `phase`.
    pub fn upstream_failed(&self, phase: &str) {
        self.events.failed_at(phase);
        self.bump();
    }

    /// The Anthropic path fails, or fails further.
    pub fn path_failing(&self, failing: PathFailing) {
        self.events.fail(failing);
        self.bump();
    }

    /// The Anthropic path answers again.
    pub fn path_recovered(&self, recovery: PathRecovery) {
        self.events.recover(recovery);
        self.bump();
    }

    /// Counts one open dashboard feed until the guard drops.
    /// Dashboard live feeds open now.
    pub fn viewers(&self) -> usize {
        self.viewers.load(Ordering::Relaxed)
    }

    /// Marks the live state watched for `POLL_HOLD_MS` after a `/state` poll at `now_ms`.
    pub fn polled(&self, now_ms: u64) {
        self.polled_until_ms
            .fetch_max(now_ms.saturating_add(POLL_HOLD_MS), Ordering::Relaxed);
    }

    /// True while a feed is open or a `/state` poll came less than `POLL_HOLD_MS` before `now_ms`.
    pub fn watched_at(&self, now_ms: u64) -> bool {
        self.viewers() > 0 || now_ms < self.polled_until_ms.load(Ordering::Relaxed)
    }

    /// True when no request is in flight.
    pub fn idle(&self) -> bool {
        lock(&self.inner).active.is_empty()
    }

    pub fn viewer(self: &Arc<Self>) -> Viewer {
        self.viewers.fetch_add(1, Ordering::Relaxed);
        Viewer {
            live: Arc::clone(self),
        }
    }

    /// A counter that moves on every `finish`, and on nothing else.
    pub fn subscribe_finishes(&self) -> watch::Receiver<u64> {
        self.finishes.subscribe()
    }

    /// True when a finished request that carries an upstream id still lacks its agent or its
    /// tokens and has not outlived the credit pass's patience: a sessions reading could still
    /// credit it. A row that `PENDING_READS` readings left untagged — a request the session
    /// logs never name — stops keeping the pass awake.
    pub fn awaiting_credit(&self) -> bool {
        lock(&self.inner).recent.iter().any(|row| {
            row.pending_reads < PENDING_READS
                && row.upstream_id.is_some()
                && (row.agent.is_none() || row.tokens_out.is_none())
        })
    }

    /// A counter that moves on every `start` and `finish`, never on `byte`.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Registers a request and returns its id.
    pub fn start(&self, request: RequestStart) -> u64 {
        let id = {
            let mut inner = lock(&self.inner);
            let id = inner.next_id;
            inner.next_id += 1;
            let second = request.now_ms / 1000;
            let slot = &mut inner.buckets[(second % SECONDS as u64) as usize];
            if slot.0 == second {
                slot.1 += 1;
            } else {
                *slot = (second, 1);
            }
            inner.active.insert(
                id,
                Active {
                    started_ms: request.now_ms,
                    first_byte_ms: None,
                    last_byte: ByteClock::new(request.now_ms),
                    session: request.session,
                    model: request.model,
                    lane: request.lane,
                },
            );
            id
        };
        self.bump();
        id
    }

    /// The first response byte: sets the request's time to first byte and its last byte time,
    /// and returns the clock the request's later frames move. `None` when the request is gone.
    pub fn first_byte(&self, id: u64, now_ms: u64) -> Option<ByteClock> {
        let mut inner = lock(&self.inner);
        let active = inner.active.get_mut(&id)?;
        active.last_byte.byte(now_ms);
        let clock = active.last_byte.clone();
        if active.first_byte_ms.is_some() {
            return Some(clock);
        }
        active.first_byte_ms = Some(now_ms);
        let ttft = now_ms.saturating_sub(active.started_ms);
        let lane = active.lane.clone();
        let ttfts = &mut inner.lanes.entry(lane).or_default().ttfts;
        ttfts.push_back(ttft);
        if ttfts.len() > TTFT_SAMPLES {
            ttfts.pop_front();
        }
        Some(clock)
    }

    /// Ends a request: it leaves the in-flight set and enters the ring and the lane counters.
    pub fn finish(&self, id: u64, finish: Finish) {
        let finished = {
            let mut inner = lock(&self.inner);
            let active = inner.active.remove(&id);
            active.map(|active| record(&mut inner, id, active, finish))
        };
        if let Some(row) = finished {
            if let Some(sink) = &self.sink {
                sink.finished(history_row(&row));
            }
            self.bump();
            self.finishes.send_modify(|count| *count += 1);
        }
    }

    /// Credits each finished request a session log names by its `request-id`: the agent, and
    /// the usage and stop reason the router could not read, which then count in the charts,
    /// the model rows and the lane totals. The router's own reading wins; a request is counted
    /// once.
    pub fn credit(&self, sessions: &[Session]) {
        self.credit_runs.fetch_add(1, Ordering::Relaxed);
        let credits = self.apply_credits(sessions);
        self.age_pending();
        if let Some(sink) = self.sink.as_ref().filter(|_| !credits.is_empty()) {
            sink.credited(credits);
        }
    }

    /// The recent rows created or changed after `after`, newest first, with the ring's newest
    /// `rev`. An `after` above that `rev`, or a `boot` (the start time of the router that gave the
    /// client its `after`) that is not this router's, is no position in this ring: the whole ring
    /// comes back and the last value is true. Only the newer rows are copied, under one hold of
    /// the mutex.
    pub fn recent_since(&self, after: u64, boot: Option<u64>) -> (u64, Vec<RecentRow>, bool) {
        let inner = lock(&self.inner);
        if after > inner.rev || boot.is_some_and(|boot| boot != self.started_ms) {
            return (inner.rev, inner.recent.iter().cloned().collect(), true);
        }
        let rows = inner
            .recent
            .iter()
            .filter(|row| row.rev > after)
            .cloned()
            .collect();
        (inner.rev, rows, false)
    }

    /// Counts one more reading that left each still-untagged row without its agent or tokens,
    /// so a row the logs never name stops counting as awaiting credit once a whole credit pass
    /// (`PENDING_READS` asks) has tried.
    fn age_pending(&self) {
        let mut inner = lock(&self.inner);
        for row in inner.recent.iter_mut() {
            if row.upstream_id.is_some() && (row.agent.is_none() || row.tokens_out.is_none()) {
                row.pending_reads = row.pending_reads.saturating_add(1);
            }
        }
    }

    /// Applies the tags to the ring and the series and returns one credit per ring row that
    /// gained an agent or its usage.
    fn apply_credits(&self, sessions: &[Session]) -> Vec<Credit> {
        let tags: HashMap<&str, (&Session, &RequestTag)> = sessions
            .iter()
            .flat_map(|session| {
                session
                    .request_ids
                    .iter()
                    .map(move |tag| (tag.request_id.as_str(), (session, tag)))
            })
            .collect();
        if tags.is_empty() {
            return Vec::new();
        }
        let mut credits = Vec::new();
        let mut inner = lock(&self.inner);
        let Inner {
            recent,
            models,
            lanes,
            unread,
            rev,
            ..
        } = &mut *inner;
        for tag in tags.values().map(|(_, tag)| tag) {
            let Some(lane) = unread.remove(tag.request_id.as_str()) else {
                continue;
            };
            let usage = tag.usage;
            let lane = lanes.entry(lane).or_default();
            lane.tokens_in += usage.input + usage.cache_read + usage.cache_write;
            lane.tokens_out += usage.output;
        }
        for row in recent.iter_mut() {
            let Some((session, tag)) = row.upstream_id.as_deref().and_then(|id| tags.get(id))
            else {
                continue;
            };
            let usage = tag.usage;
            let before = (
                row.agent.is_some(),
                row.tokens_in,
                row.cache_read,
                row.cache_write,
                row.tokens_out,
                row.stop.is_some(),
            );
            if row.agent.is_none() || row.tokens_out.is_none() {
                credits.push(Credit {
                    upstream_id: tag.request_id.to_string(),
                    agent: Some(format!("{}:{}", session.id, tag.agent_id)),
                    project: session.project.clone(),
                    usage: (
                        usage.input + usage.cache_read + usage.cache_write,
                        usage.cache_read,
                        usage.cache_write,
                        usage.output,
                    ),
                    stop: tag.stop.as_deref().map(str::to_string),
                });
            }
            if row.agent.is_none() {
                row.agent = Some(format!("{}:{}", session.id, tag.agent_id));
            }
            row.tokens_in = row
                .tokens_in
                .or(Some(usage.input + usage.cache_read + usage.cache_write));
            row.cache_read = row.cache_read.or(Some(usage.cache_read));
            row.cache_write = row.cache_write.or(Some(usage.cache_write));
            row.tokens_out = row.tokens_out.or(Some(usage.output));
            if row.stop.is_none() {
                row.stop = tag.stop.as_deref().map(str::to_string);
            }
            let after = (
                row.agent.is_some(),
                row.tokens_in,
                row.cache_read,
                row.cache_write,
                row.tokens_out,
                row.stop.is_some(),
            );
            if after != before {
                *rev += 1;
                row.rev = *rev;
            }
        }
        for series in models.values_mut() {
            for sample in series.samples.iter_mut().filter(|s| !s.usage_known) {
                let Some((_, tag)) = sample.upstream_id.as_deref().and_then(|id| tags.get(id))
                else {
                    continue;
                };
                let usage = tag.usage;
                sample.tokens_in = usage.input + usage.cache_read + usage.cache_write;
                sample.cache_read = usage.cache_read;
                sample.cache_write = usage.cache_write;
                sample.tokens_out = usage.output;
                sample.usage_known = true;
            }
        }
        credits
    }

    /// Everything a snapshot reads from the live state: plain copies are made under one hold of
    /// the mutex, and the rows, buckets, counts and event lines are derived after it is
    /// released, so a request's start or finish never waits behind them.
    pub fn copy(&self, now_ms: u64, lane_metas: &[LaneMeta]) -> LiveCopy {
        let taken = self.take(now_ms);
        let (events, path) = self.events.view();
        taken.into_copy(self.started_ms, now_ms, lane_metas, events, path)
    }

    /// The copies `copy` derives from, made under one hold of the mutex.
    fn take(&self, now_ms: u64) -> Taken {
        let now_second = now_ms / 1000;
        let mut inner = lock(&self.inner);
        trim_errors(&mut inner.error_times, now_ms);
        let per_second = (0..SECONDS as u64)
            .map(|back| {
                let Some(second) = (now_second + back).checked_sub(SECONDS as u64) else {
                    return 0;
                };
                let slot = inner.buckets[(second % SECONDS as u64) as usize];
                if slot.0 == second { slot.1 } else { 0 }
            })
            .collect();
        let in_flight = inner
            .active
            .iter()
            .map(|(id, active)| InFlightRow {
                id: *id,
                started_ms: active.started_ms,
                last_byte_ms: active.last_byte.get(),
                session: active.session.clone(),
                model: active.model.clone(),
                lane: active.lane.clone(),
                agent: None,
            })
            .collect();
        for series in inner.models.values_mut() {
            series.prune(now_ms);
        }
        inner.models.retain(|_, series| !series.is_empty());
        // Numbered under the mutex: a larger number read the live state later.
        let read_seq = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
        Taken {
            read_seq,
            per_second,
            in_flight,
            recent: inner.recent.iter().cloned().collect(),
            lanes: inner.lanes.clone(),
            models: inner.models.clone(),
            plan: inner.plan,
            recent_rev: inner.rev,
            errors_5m: inner.error_times.len() as u32,
            last_error: inner.last_error.clone(),
        }
    }

    fn bump(&self) {
        self.changes.send_modify(|count| *count += 1);
    }
}

/// What one `copy` took from the live state under the mutex: plain copies only. A sample's
/// session and upstream id are shared strings, so copying the samples allocates nothing per
/// sample.
struct Taken {
    read_seq: u64,
    per_second: Vec<u32>,
    in_flight: Vec<InFlightRow>,
    recent: Vec<RecentRow>,
    lanes: HashMap<String, LaneStats>,
    models: HashMap<String, ModelSeries>,
    plan: Option<PlanUsage>,
    recent_rev: u64,
    errors_5m: u32,
    last_error: Option<LastError>,
}

impl Taken {
    /// Derives the lane rows, buckets, model rows and window counts, with no lock held.
    fn into_copy(
        self,
        started_ms: u64,
        now_ms: u64,
        lane_metas: &[LaneMeta],
        events: Vec<EventRow>,
        path: PathView,
    ) -> LiveCopy {
        let lanes = lane_metas
            .iter()
            .map(|meta| lane_row(meta, self.lanes.get(&meta.id)))
            .collect();
        LiveCopy {
            started_ms,
            read_seq: self.read_seq,
            per_second: self.per_second,
            in_flight: self.in_flight,
            recent: self.recent,
            lanes,
            plan: self.plan,
            buckets: stats::buckets(&self.models, now_ms),
            models: stats::model_rows(&self.models, now_ms),
            recent_counts: recent_counts::count(&self.models, now_ms),
            recent_rev: self.recent_rev,
            errors_5m: self.errors_5m,
            last_error: self.last_error,
            events,
            path,
        }
    }
}

/// Drops the error times that fell out of the `errors_5m` window at `now_ms`, so the list stays
/// bounded whether or not a dashboard reads it.
fn trim_errors(times: &mut VecDeque<u64>, now_ms: u64) {
    let cutoff = now_ms.saturating_sub(ERROR_WINDOW_MS);
    while times.front().is_some_and(|at| *at <= cutoff) {
        times.pop_front();
    }
}

/// Files the finished request in the ring, the series and the lane counters, and returns its
/// ring row.
fn record(inner: &mut Inner, id: u64, active: Active, finish: Finish) -> RecentRow {
    let failed = is_error(finish.status);
    let reason = reason(finish.status, finish.error.as_deref());
    let tokens_in = finish.usage.as_ref().map(prompt_tokens);
    let tokens_out = finish
        .usage
        .as_ref()
        .and_then(|usage| usage.output_tokens)
        .map(non_negative);
    let cache_read = finish
        .usage
        .as_ref()
        .and_then(|usage| usage.cache_read_input_tokens)
        .map(non_negative);
    let cache_write = finish
        .usage
        .as_ref()
        .and_then(|usage| usage.cache_creation_input_tokens)
        .map(non_negative);
    let cache_write_1h = finish
        .usage
        .as_ref()
        .and_then(|usage| usage.cache_write_1h)
        .map(non_negative);
    let stop = finish
        .usage
        .as_ref()
        .and_then(|usage| usage.stop_reason.clone());
    // An error answer costs no tokens: zero marks it as known, so it never waits for a log.
    let none_spent = failed && finish.usage.is_none();
    let known_none = |count: Option<u64>| if none_spent { Some(0) } else { count };
    let (tokens_in, tokens_out, cache_read, cache_write) = (
        known_none(tokens_in),
        known_none(tokens_out),
        known_none(cache_read),
        known_none(cache_write),
    );
    let ttft_ms = active
        .first_byte_ms
        .map(|at| at.saturating_sub(active.started_ms));
    let dur_ms = finish.now_ms.saturating_sub(active.started_ms);
    if finish.plan.is_some() {
        inner.plan = finish.plan;
    }
    let session = active.session;
    if inner.models.contains_key(&active.model) || inner.models.len() < MAX_MODELS {
        let series = inner.models.entry(active.model.clone()).or_default();
        series.push(
            &active.lane,
            Sample {
                at_ms: finish.now_ms,
                failed,
                cancelled: finish.status == CLIENT_LEFT,
                ttft_ms,
                dur_ms,
                tokens_in: tokens_in.unwrap_or(0),
                cache_read: cache_read.unwrap_or(0),
                cache_write: cache_write.unwrap_or(0),
                tokens_out: tokens_out.unwrap_or(0),
                session: session.as_deref().map(Arc::from),
                upstream_id: finish.upstream_id.as_deref().map(Arc::from),
                usage_known: finish.usage.is_some(),
            },
        );
        series.prune(finish.now_ms);
    }
    if finish.usage.is_none()
        && !none_spent
        && let Some(id) = &finish.upstream_id
    {
        remember_unread(inner, id, &active.lane);
    }
    let stats = inner.lanes.entry(active.lane.clone()).or_default();
    stats.last = Some(LaneLast {
        status: finish.status,
        at_ms: finish.now_ms,
    });
    stats.requests += 1;
    stats.tokens_in += tokens_in.unwrap_or(0);
    stats.tokens_out += tokens_out.unwrap_or(0);
    if failed {
        stats.errors += 1;
        trim_errors(&mut inner.error_times, finish.now_ms);
        inner.error_times.push_back(finish.now_ms);
        inner.last_error = Some(LastError {
            at_ms: finish.now_ms,
            lane: active.lane.clone(),
            model: active.model.clone(),
            status: finish.status,
            reason: reason.clone(),
        });
    }
    inner.rev += 1;
    let row = RecentRow {
        id,
        rev: inner.rev,
        at_ms: finish.now_ms,
        session,
        model: active.model,
        lane: active.lane,
        status: finish.status,
        reason,
        ttft_ms,
        tokens_in,
        tokens_out,
        agent: None,
        dur_ms,
        router_ms: finish.router_us.map(|us| us / 1000),
        conn: finish.conn,
        dial_ms: finish.dial_ms,
        router_us: finish.router_us,
        stats: finish.stats,
        capture: finish.capture,
        cache_read,
        cache_write,
        cache_write_1h,
        stop,
        upstream_id: finish.upstream_id,
        pending_reads: 0,
    };
    inner.recent.push_front(row.clone());
    inner.recent.truncate(RING_CAPACITY);
    row
}

/// Notes a finished request that waits for a log's usage, forgetting the oldest past the cap.
fn remember_unread(inner: &mut Inner, id: &str, lane: &str) {
    if inner
        .unread
        .insert(id.to_owned(), lane.to_owned())
        .is_some()
    {
        return;
    }
    inner.unread_order.push_back(id.to_owned());
    if inner.unread_order.len() > MAX_UNREAD
        && let Some(oldest) = inner.unread_order.pop_front()
    {
        inner.unread.remove(&oldest);
    }
}

/// One open dashboard feed; dropping it takes the feed from the viewer count.
pub struct Viewer {
    live: Arc<LiveState>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.live.viewers.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A lock's guard, past a poisoned lock: the data is counters, sane to keep using.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::recent_counts;
    use std::sync::Arc;

    pub(crate) const T0: u64 = 1_794_300_000_000;

    pub(crate) fn begin(live: &LiveState, lane: &str, model: &str, now_ms: u64) -> u64 {
        live.start(RequestStart {
            session: Some("cse_01JqXrugEVi7".into()),
            model: model.into(),
            lane: lane.into(),
            now_ms,
        })
    }

    pub(crate) fn end(status: u16, error: Option<&str>, now_ms: u64) -> Finish {
        Finish {
            status,
            error: error.map(str::to_string),
            now_ms,
            ..Finish::default()
        }
    }

    pub(crate) fn meta(id: &str) -> LaneMeta {
        LaneMeta {
            id: id.into(),
            name: id.into(),
            enabled: true,
            models: format!("{id}-*"),
            setup: None,
            key: None,
        }
    }

    pub(crate) fn inputs(lanes: &[&str]) -> Vec<LaneMeta> {
        lanes.iter().map(|id| meta(id)).collect()
    }

    /// The live state's copy as the dashboard shapes it: in-flight rows by id, lanes marked.
    fn snapshot(live: &LiveState, now_ms: u64, lanes: &[LaneMeta]) -> LiveCopy {
        let mut copy = live.copy(now_ms, lanes);
        copy.in_flight.sort_by_key(|row| row.id);
        recent_counts::mark_lanes(&mut copy.lanes, &copy.recent, now_ms);
        copy
    }

    fn usage(input: i64, output: i64) -> Usage {
        Usage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            ..Usage::default()
        }
    }

    #[test]
    fn s61_the_rows_buckets_and_counts_are_derived_after_the_mutex_is_released() {
        let live = LiveState::new(T0);
        for (n, (model, status)) in [("glm-5.3", 200), ("glm-5.3", 500), ("kimi-k2", 200)]
            .into_iter()
            .enumerate()
        {
            let at = T0 + 1_000 * n as u64;
            let id = begin(&live, "zai", model, at);
            live.first_byte(id, at + 300).expect("live");
            live.finish(
                id,
                Finish {
                    usage: Some(usage(100, 20)),
                    ..end(status, None, at + 900)
                },
            );
        }
        let now = T0 + 10_000;
        let metas = inputs(&["zai", "kimi"]);
        let expected = live.copy(now, &metas);
        let taken = live.take(now);
        // A request path holds the mutex while the copy derives its numbers.
        let held = lock(&live.inner);
        let copy = taken.into_copy(
            live.started_ms,
            now,
            &metas,
            Vec::new(),
            expected.path.clone(),
        );
        drop(held);
        assert_eq!(copy.models, expected.models);
        assert_eq!(copy.buckets, expected.buckets);
        assert_eq!(copy.recent_counts, expected.recent_counts);
        assert_eq!(copy.lanes, expected.lanes);
        assert_eq!(copy.errors_5m, 1);
    }

    #[test]
    fn s60_error_times_stay_in_the_window_with_no_reader() {
        let live = LiveState::new(T0);
        // One failure a minute for a day, and no dashboard ever copies the state.
        for minute in 0..1440u64 {
            let at = T0 + minute * 60_000;
            let id = begin(&live, "zai", "glm-5.3", at);
            live.finish(id, end(500, Some("upstream"), at + 10));
        }
        let held = live
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .error_times
            .len();
        assert!(held <= 6, "kept {held} error times for a 5-minute window");
    }

    #[test]
    fn a_request_runs_from_start_to_finish() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0 + 1000);
        let during = snapshot(&live, T0 + 2000, &inputs(&["zai"]));
        assert_eq!(during.in_flight.len(), 1);
        assert_eq!(during.in_flight[0].last_byte_ms, T0 + 1000);
        assert!(during.recent.is_empty());

        let clock = live.first_byte(id, T0 + 1300).expect("request is live");
        clock.byte(T0 + 1800);
        let streaming = snapshot(&live, T0 + 2000, &inputs(&["zai"]));
        assert_eq!(streaming.in_flight[0].last_byte_ms, T0 + 1800);

        live.finish(
            id,
            Finish {
                usage: Some(usage(100, 20)),
                ..end(200, None, T0 + 2500)
            },
        );
        let after = snapshot(&live, T0 + 3000, &inputs(&["zai"]));
        assert!(after.in_flight.is_empty());
        let row = &after.recent[0];
        assert_eq!(row.id, id);
        assert_eq!(row.at_ms, T0 + 2500);
        assert_eq!(row.status, 200);
        assert_eq!(row.ttft_ms, Some(300));
        assert_eq!(row.tokens_in, Some(100));
        assert_eq!(row.tokens_out, Some(20));
        assert_eq!(row.reason, None);
        let lane = &after.lanes[0];
        assert_eq!((lane.requests, lane.errors), (1, 0));
        assert_eq!((lane.tokens_in, lane.tokens_out), (100, 20));
    }

    #[test]
    fn cache_tokens_count_as_prompt_tokens() {
        let live = LiveState::new(T0);
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0);
        live.finish(
            id,
            Finish {
                usage: Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    cache_creation_input_tokens: Some(100),
                    cache_read_input_tokens: Some(1000),
                    ..Usage::default()
                }),
                ..end(200, None, T0 + 10)
            },
        );
        let snapshot = snapshot(&live, T0 + 20, &inputs(&["anthropic"]));
        assert_eq!(snapshot.recent[0].tokens_in, Some(1110));
        assert_eq!(snapshot.lanes[0].tokens_in, 1110);
    }

    #[test]
    fn h5_error_answer_row_gets_usage() {
        let live = LiveState::new(T0);
        for status in [429u16, 400, 503, 0] {
            let id = begin(&live, "zai", "glm-5.3-flash", T0);
            live.finish(id, end(status, None, T0 + 10));
        }
        let left = begin(&live, "zai", "glm-5.3-flash", T0);
        live.finish(left, end(499, None, T0 + 10));

        let recent = snapshot(&live, T0 + 20, &inputs(&["zai"])).recent;

        for row in recent.iter().filter(|r| r.status != 499) {
            assert_eq!(
                (
                    row.tokens_in,
                    row.cache_read,
                    row.cache_write,
                    row.tokens_out
                ),
                (Some(0), Some(0), Some(0), Some(0)),
                "an error answer carries no tokens: status {}",
                row.status
            );
        }
        let cut = recent.iter().find(|r| r.status == 499).expect("499 row");
        assert_eq!(
            cut.tokens_in, None,
            "a client that left may still be billed"
        );
    }

    #[test]
    fn a_request_without_usage_has_null_tokens() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.finish(id, end(200, None, T0 + 10));
        let row = &snapshot(&live, T0 + 20, &inputs(&["zai"])).recent[0];
        assert_eq!(
            (row.tokens_in, row.tokens_out, row.ttft_ms),
            (None, None, None)
        );
    }

    #[test]
    fn the_ring_is_newest_first_and_holds_200() {
        let live = LiveState::new(T0);
        for n in 0..205u64 {
            let id = begin(&live, "zai", "glm-5.3", T0 + n);
            live.finish(id, end(200, None, T0 + n));
        }
        let snapshot = snapshot(&live, T0 + 300, &inputs(&["zai"]));
        assert_eq!(snapshot.recent.len(), 200);
        assert_eq!(snapshot.recent[0].id, 205);
        assert_eq!(snapshot.recent[199].id, 6);
        assert_eq!(snapshot.lanes[0].requests, 205);
    }

    #[test]
    fn the_session_shows_in_full_or_null() {
        let live = LiveState::new(T0);
        let with = begin(&live, "zai", "glm-5.3", T0);
        let without = live.start(RequestStart {
            session: None,
            model: "glm-5.3".into(),
            lane: "zai".into(),
            now_ms: T0,
        });
        let open = snapshot(&live, T0, &inputs(&["zai"]));
        assert_eq!(
            open.in_flight[0].session.as_deref(),
            Some("cse_01JqXrugEVi7")
        );
        assert_eq!(open.in_flight[1].session, None);
        live.finish(with, end(200, None, T0 + 1));
        live.finish(without, end(200, None, T0 + 1));
        let done = snapshot(&live, T0 + 2, &inputs(&["zai"]));
        assert_eq!(done.recent[1].session.as_deref(), Some("cse_01JqXrugEVi7"));
        assert_eq!(done.recent[0].session, None);
    }

    #[test]
    fn per_second_covers_the_last_60_whole_seconds() {
        let live = LiveState::new(T0);
        let base = T0 - T0 % 1000;
        for offset in [0, 100, 5_000, 59_999] {
            begin(&live, "zai", "m", base + offset);
        }
        // At base+60s the whole seconds are base..base+59s, oldest first.
        let series = snapshot(&live, base + 60_000, &inputs(&[])).per_second;
        assert_eq!(series.len(), 60);
        assert_eq!(series[0], 2);
        assert_eq!(series[5], 1);
        assert_eq!(series[59], 1);
        assert_eq!(series.iter().sum::<u32>(), 4);
        // One second later the oldest bucket has rolled out.
        let rolled = snapshot(&live, base + 61_000, &inputs(&[])).per_second;
        assert_eq!(rolled[0], 0);
        assert_eq!(rolled[4], 1);
        assert_eq!(rolled.iter().sum::<u32>(), 2);
        // The current, unfinished second is left out.
        let partial = snapshot(&live, base + 500, &inputs(&[])).per_second;
        assert_eq!(partial.iter().sum::<u32>(), 0);
        // A slot reused by a later second does not carry the old count.
        begin(&live, "zai", "m", base + 60_000);
        let reused = snapshot(&live, base + 61_000, &inputs(&[])).per_second;
        assert_eq!(reused[59], 1);
        assert_eq!(reused.iter().sum::<u32>(), 3);
    }

    #[test]
    fn the_lane_reports_percentiles_over_its_ttfts() {
        let live = LiveState::new(T0);
        for n in 1..=100u64 {
            let id = begin(&live, "zai", "glm-5.3", T0);
            live.first_byte(id, T0 + n * 10);
            live.finish(id, end(200, None, T0 + 2000));
        }
        let snapshot = snapshot(&live, T0 + 3000, &inputs(&["zai", "kimi"]));
        assert_eq!(snapshot.lanes[0].ttft_p50_ms, Some(500));
        assert_eq!(snapshot.lanes[0].ttft_p95_ms, Some(950));
        assert_eq!(snapshot.lanes[1].ttft_p50_ms, None);
        assert_eq!(snapshot.lanes[1].ttft_p95_ms, None);
    }

    #[test]
    fn a_lane_keeps_only_its_last_500_ttfts() {
        let live = LiveState::new(T0);
        for n in 0..600u64 {
            let id = begin(&live, "zai", "glm-5.3", T0);
            // The first 100 are slow, the next 500 fast.
            live.first_byte(id, T0 + if n < 100 { 9000 } else { 10 });
            live.finish(id, end(200, None, T0 + 9500));
        }
        let lane = &snapshot(&live, T0 + 10_000, &inputs(&["zai"])).lanes[0];
        assert_eq!(lane.ttft_p95_ms, Some(10));
        assert_eq!(lane.requests, 600);
    }

    #[test]
    fn errors_count_over_five_minutes_and_the_last_one_stays() {
        let live = LiveState::new(T0);
        let old = begin(&live, "zai", "glm-5.3", T0);
        live.finish(old, end(429, None, T0 + 1000));
        let recent = begin(&live, "kimi", "kimi-k3", T0 + 200_000);
        live.finish(recent, end(500, None, T0 + 200_000));
        let ok = begin(&live, "kimi", "kimi-k3", T0 + 200_000);
        live.finish(ok, end(200, None, T0 + 200_000));

        let early = snapshot(&live, T0 + 250_000, &inputs(&["zai", "kimi"]));
        assert_eq!(early.errors_5m, 2);
        assert_eq!(early.lanes[0].errors, 1);
        assert_eq!(early.lanes[1].errors, 1);

        let late = snapshot(&live, T0 + 400_000, &inputs(&["zai", "kimi"]));
        assert_eq!(late.errors_5m, 1);
        let last = late.last_error.expect("an error happened");
        assert_eq!(
            (last.at_ms, last.lane.as_str(), last.status),
            (T0 + 200_000, "kimi", 500)
        );
        assert_eq!(last.reason.as_deref(), Some("upstream"));

        let none = snapshot(&live, T0 + 900_000, &inputs(&["zai"]));
        assert_eq!(none.errors_5m, 0);
        assert!(none.last_error.is_some());
    }

    #[test]
    fn reasons_come_from_status_and_error_text() {
        let cases = [
            (200, None, None),
            (429, None, Some("quota")),
            (529, None, Some("overloaded")),
            (499, None, Some("client left")),
            (500, None, Some("upstream")),
            (503, None, Some("upstream")),
            (400, None, Some("upstream")),
            (504, Some("upstream timeout after 30s"), Some("timeout")),
            (502, Some("Connection refused"), Some("refused")),
            (0, Some("request timed out"), Some("timeout")),
        ];
        for (status, error, want) in cases {
            assert_eq!(
                reason(status, error).as_deref(),
                want,
                "status {status} error {error:?}"
            );
        }
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.finish(id, end(429, None, T0 + 1));
        let row = &snapshot(&live, T0 + 2, &inputs(&["zai"])).recent[0];
        assert_eq!(row.reason.as_deref(), Some("quota"));
    }

    #[test]
    fn l13_a_later_frame_does_not_take_the_live_mutex() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        let clock = live.first_byte(id, T0 + 1).expect("request is live");
        let held = lock(&live.inner);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for n in 0..1000 {
                clock.byte(T0 + 2 + n);
            }
            let _ = done_tx.send(());
        });
        let finished = done_rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        assert!(finished.is_ok(), "byte blocked on the live mutex");
        assert!(worker.join().is_ok());
    }

    #[test]
    fn l13_the_snapshot_shows_the_latest_byte_time() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        let clock = live.first_byte(id, T0 + 10).expect("request is live");
        for n in 1..=5 {
            clock.byte(T0 + 10 + n * 100);
        }
        let row = &snapshot(&live, T0 + 900, &inputs(&["zai"])).in_flight[0];
        assert_eq!(row.last_byte_ms, T0 + 510);
        assert!(live.first_byte(id + 1, T0).is_none());
    }

    #[test]
    fn subscribers_hear_start_and_finish_but_not_bytes() {
        let live = LiveState::new(T0);
        let mut rx = live.subscribe();
        assert!(!rx.has_changed().expect("sender alive"));
        let id = begin(&live, "zai", "glm-5.3", T0);
        assert_eq!(*rx.borrow_and_update(), 1);
        let clock = live.first_byte(id, T0 + 5).expect("request is live");
        clock.byte(T0 + 6);
        assert!(!rx.has_changed().expect("sender alive"));
        live.finish(id, end(200, None, T0 + 10));
        assert_eq!(*rx.borrow_and_update(), 2);
        live.finish(id, end(200, None, T0 + 11));
        assert!(!rx.has_changed().expect("sender alive"));
    }

    #[test]
    fn a_client_that_leaves_is_not_a_lane_error() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.finish(id, end(499, None, T0 + 100));
        let snapshot = snapshot(&live, T0 + 200, &inputs(&["zai"]));
        assert_eq!(snapshot.lanes[0].requests, 1);
        assert_eq!(snapshot.lanes[0].errors, 0);
        assert_eq!(snapshot.errors_5m, 0);
        assert_eq!(snapshot.last_error, None);
        assert_eq!(snapshot.recent[0].status, 499);
        assert_eq!(snapshot.recent[0].reason.as_deref(), Some("client left"));
    }

    fn answered(live: &LiveState, lane: &str, model: &str, at: u64, ttft: u64, finish: Finish) {
        let id = begin(live, lane, model, at);
        live.first_byte(id, at + ttft);
        live.finish(id, finish);
    }

    #[test]
    fn a_recent_row_carries_timing_cache_stop_and_the_upstream_id() {
        let live = LiveState::new(T0);
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0);
        live.first_byte(id, T0 + 400);
        live.finish(
            id,
            Finish {
                usage: Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    cache_creation_input_tokens: Some(100),
                    cache_read_input_tokens: Some(1000),
                    stop_reason: Some("end_turn".into()),
                    ..Usage::default()
                }),
                upstream_id: Some("req_011CV".into()),
                router_us: Some(2_400),
                ..end(200, None, T0 + 1500)
            },
        );
        let row = &snapshot(&live, T0 + 2000, &inputs(&["anthropic"])).recent[0];
        assert_eq!(row.dur_ms, 1500);
        assert_eq!(row.router_ms, Some(2));
        assert_eq!((row.cache_read, row.cache_write), (Some(1000), Some(100)));
        assert_eq!(row.stop.as_deref(), Some("end_turn"));
        assert_eq!(row.upstream_id.as_deref(), Some("req_011CV"));
        assert_eq!(row.agent, None);
    }

    fn logged(id: &str, agent: &str, request: &str) -> huddle_sessions::Session {
        huddle_sessions::Session {
            id: id.into(),
            title: String::new(),
            project: None,
            repo: None,
            worktree: None,
            cwd: None,
            branch: None,
            model: None,
            state: huddle_sessions::SessionState::YourTurn,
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
            request_ids: vec![huddle_sessions::RequestTag {
                request_id: request.into(),
                agent_id: agent.into(),
                usage: huddle_sessions::Usage {
                    input: 10,
                    cache_read: 200,
                    cache_write: 30,
                    output: 70,
                },
                stop: Some("tool_use".into()),
            }],
        }
    }

    fn unread(live: &LiveState, upstream: &str, at: u64) {
        answered(
            live,
            "anthropic",
            "claude-opus-5-5",
            at,
            400,
            Finish {
                upstream_id: Some(upstream.into()),
                ..end(200, None, at + 1_400)
            },
        );
    }

    #[test]
    fn q2_the_logs_usage_fills_the_row_the_charts_and_the_lane() {
        let live = LiveState::new(T0);
        let base = T0 - T0 % 30_000;
        unread(&live, "req_A", base + 1_000);
        live.credit(&[logged("s1", "agent-x", "req_A")]);
        let snapshot = snapshot(&live, base + 10_000, &inputs(&["anthropic"]));
        let row = &snapshot.recent[0];
        assert_eq!(row.agent.as_deref(), Some("s1:agent-x"));
        assert_eq!(
            (
                row.tokens_in,
                row.cache_read,
                row.cache_write,
                row.tokens_out
            ),
            (Some(240), Some(200), Some(30), Some(70))
        );
        assert_eq!(row.stop.as_deref(), Some("tool_use"));
        let bucket = &snapshot.buckets.models["claude-opus-5-5"][29];
        assert_eq!((bucket.tok_in, bucket.tok_out), (240, 70));
        let model = &snapshot.models[0];
        assert_eq!((model.tokens_in, model.tokens_out), (240, 70));
        assert_eq!(model.out_tps_p50, Some(70));
        assert_eq!(
            (snapshot.lanes[0].tokens_in, snapshot.lanes[0].tokens_out),
            (240, 70)
        );
    }

    #[test]
    fn q2_a_request_is_credited_once() {
        let live = LiveState::new(T0);
        unread(&live, "req_A", T0);
        let logs = [logged("s1", "agent-x", "req_A")];
        live.credit(&logs);
        live.credit(&logs);
        let snapshot = snapshot(&live, T0 + 5_000, &inputs(&["anthropic"]));
        assert_eq!(snapshot.lanes[0].tokens_in, 240);
        assert_eq!(snapshot.models[0].tokens_in, 240);
    }

    #[test]
    fn l46_a_row_that_two_readings_cannot_credit_stops_awaiting_credit_at_the_third() {
        let live = LiveState::new(T0);
        // A request the session logs never name: every reading leaves it without a tag.
        unread(&live, "req_A", T0);
        assert!(live.awaiting_credit());
        live.credit(&[]);
        live.credit(&[]);
        assert!(
            live.awaiting_credit(),
            "two readings that name nothing keep the row pending"
        );
        live.credit(&[]);
        assert!(
            !live.awaiting_credit(),
            "a third reading with no tag ages the row out"
        );
    }

    #[test]
    fn l46_a_credited_row_keeps_counting_as_credited_whatever_the_ageing_saw() {
        let live = LiveState::new(T0);
        unread(&live, "req_A", T0);
        live.credit(&[]);
        live.credit(&[logged("s1", "agent-x", "req_A")]);
        assert!(!live.awaiting_credit(), "the tag credited the row");
        // More readings that name nothing leave the credited row alone.
        live.credit(&[]);
        live.credit(&[]);
        assert!(!live.awaiting_credit());
    }

    const WINDOW_PAST: u64 = 16 * 60_000;

    /// Finishes one more request on the model so the window prunes the earlier samples.
    fn age_past_the_window(live: &LiveState, at: u64) {
        let id = begin(live, "anthropic", "claude-opus-5-5", at);
        live.finish(id, end(200, None, at + 10));
    }

    #[test]
    fn j2_credit_after_the_window_reaches_the_lane_total() {
        let live = LiveState::new(T0);
        unread(&live, "req_A", T0);
        age_past_the_window(&live, T0 + WINDOW_PAST);
        live.credit(&[logged("s1", "agent-x", "req_A")]);
        let snapshot = snapshot(&live, T0 + WINDOW_PAST + 1_000, &inputs(&["anthropic"]));
        assert_eq!(
            (snapshot.lanes[0].tokens_in, snapshot.lanes[0].tokens_out),
            (240, 70)
        );
    }

    #[test]
    fn j2_credit_is_counted_once() {
        let live = LiveState::new(T0);
        unread(&live, "req_A", T0);
        unread(&live, "req_B", T0 + 100);
        age_past_the_window(&live, T0 + WINDOW_PAST);
        let late = [logged("s1", "agent-x", "req_A")];
        live.credit(&late);
        live.credit(&late);
        let in_window = [logged("s1", "agent-x", "req_C")];
        unread(&live, "req_C", T0 + WINDOW_PAST + 500);
        live.credit(&in_window);
        live.credit(&in_window);
        let snapshot = snapshot(&live, T0 + WINDOW_PAST + 1_000, &inputs(&["anthropic"]));
        assert_eq!(
            (snapshot.lanes[0].tokens_in, snapshot.lanes[0].tokens_out),
            (480, 140)
        );
    }

    #[test]
    fn j2_live_lane_total_equals_history() {
        let live = LiveState::new(T0);
        let mut expected = (0, 0);
        for n in 0..30 {
            let at = T0 + n * 90_000;
            unread(&live, &format!("req_{n}"), at);
            if n % 3 != 2 {
                live.credit(&[logged("s1", "agent-x", &format!("req_{n}"))]);
                expected = (expected.0 + 240, expected.1 + 70);
            }
        }
        for n in (2..30).step_by(3) {
            live.credit(&[logged("s1", "agent-x", &format!("req_{n}"))]);
            expected = (expected.0 + 240, expected.1 + 70);
        }
        let snapshot = snapshot(&live, T0 + 31 * 90_000, &inputs(&["anthropic"]));
        assert_eq!(
            (snapshot.lanes[0].tokens_in, snapshot.lanes[0].tokens_out),
            expected
        );
    }

    #[test]
    fn q2_the_routers_own_usage_wins_over_the_log() {
        let live = LiveState::new(T0);
        answered(
            &live,
            "anthropic",
            "claude-opus-5-5",
            T0,
            400,
            Finish {
                usage: Some(usage(999, 1)),
                upstream_id: Some("req_A".into()),
                ..end(200, None, T0 + 1_400)
            },
        );
        live.credit(&[logged("s1", "agent-x", "req_A")]);
        let snapshot = snapshot(&live, T0 + 5_000, &inputs(&["anthropic"]));
        let row = &snapshot.recent[0];
        assert_eq!((row.tokens_in, row.tokens_out), (Some(999), Some(1)));
        assert_eq!(row.agent.as_deref(), Some("s1:agent-x"));
        assert_eq!(snapshot.lanes[0].tokens_in, 999);
    }

    #[test]
    fn q2_no_match_and_no_upstream_id_leave_the_row_alone() {
        let live = LiveState::new(T0);
        unread(&live, "req_other", T0);
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0);
        live.finish(id, end(200, None, T0 + 10));
        live.credit(&[logged("s1", "agent-x", "req_A")]);
        let snapshot = snapshot(&live, T0 + 5_000, &inputs(&["anthropic"]));
        for row in snapshot.recent.iter() {
            assert_eq!((row.agent.as_deref(), row.tokens_in), (None, None));
        }
        assert_eq!(snapshot.lanes[0].tokens_in, 0);
    }

    #[test]
    fn a_request_with_no_usage_has_null_cache_and_stop() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.finish(id, end(200, None, T0 + 10));
        let row = &snapshot(&live, T0 + 20, &inputs(&["zai"])).recent[0];
        assert_eq!(
            (row.cache_read, row.cache_write, row.router_ms),
            (None, None, None)
        );
        assert_eq!(
            (row.stop.as_deref(), row.upstream_id.as_deref()),
            (None, None)
        );
    }

    #[test]
    fn buckets_and_models_follow_finished_requests() {
        let live = LiveState::new(T0);
        let base = T0 - T0 % 30_000;
        let ok = Finish {
            usage: Some(usage(100, 40)),
            ..end(200, None, base + 1_800)
        };
        answered(&live, "zai", "glm-5.3", base + 1_000, 300, ok);
        answered(
            &live,
            "zai",
            "glm-5.3",
            base + 2_000,
            500,
            end(500, None, base + 2_500),
        );
        answered(
            &live,
            "zai",
            "glm-5.3",
            base + 3_000,
            500,
            end(499, None, base + 3_500),
        );
        let snapshot = snapshot(&live, base + 10_000, &inputs(&["zai"]));
        let last = &snapshot.buckets.models["glm-5.3"][29];
        assert_eq!((last.n, last.err), (3, 1));
        assert_eq!((last.tok_in, last.tok_out), (100, 40));
        assert_eq!(snapshot.buckets.end_ms, base + 30_000);
        let model = &snapshot.models[0];
        assert_eq!((model.requests, model.errors), (3, 1));
        assert_eq!(model.lane, "zai");
        assert_eq!(model.last_ms, base + 3_500);
    }

    #[test]
    fn a_lane_reports_its_last_answer_and_ttft_p50() {
        let live = LiveState::new(T0);
        answered(&live, "zai", "glm-5.3", T0, 200, end(200, None, T0 + 500));
        answered(
            &live,
            "zai",
            "glm-5.3",
            T0 + 1000,
            400,
            end(429, None, T0 + 1500),
        );
        let snapshot = snapshot(&live, T0 + 2000, &inputs(&["zai", "kimi"]));
        let zai = &snapshot.lanes[0];
        assert_eq!(zai.ttft_p50, zai.ttft_p50_ms);
        assert_eq!(zai.ttft_p50, Some(200));
        assert_eq!(
            zai.last,
            Some(LaneLast {
                status: 429,
                at_ms: T0 + 1500
            })
        );
        assert_eq!(snapshot.lanes[1].last, None);
    }

    #[test]
    fn the_plan_is_the_latest_one_an_answer_carried() {
        let live = LiveState::new(T0);
        assert_eq!(snapshot(&live, T0, &inputs(&[])).plan, None);
        let plan = |pct| PlanUsage {
            five_hour_pct: Some(pct),
            five_hour_reset_ms: Some(T0 + 1000),
            week_pct: Some(10),
            week_reset_ms: Some(T0 + 9000),
        };
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0);
        live.finish(
            id,
            Finish {
                plan: Some(plan(50)),
                ..end(200, None, T0 + 1)
            },
        );
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0 + 2);
        live.finish(id, end(200, None, T0 + 3));
        assert_eq!(snapshot(&live, T0 + 4, &inputs(&[])).plan, Some(plan(50)));
        let id = begin(&live, "anthropic", "claude-opus-5-5", T0 + 5);
        live.finish(
            id,
            Finish {
                plan: Some(plan(62)),
                ..end(200, None, T0 + 6)
            },
        );
        assert_eq!(snapshot(&live, T0 + 7, &inputs(&[])).plan, Some(plan(62)));
    }

    #[test]
    fn the_viewer_count_follows_open_feeds() {
        let live = Arc::new(LiveState::new(T0));
        assert_eq!(live.viewers(), 0);
        let first = live.viewer();
        let second = live.viewer();
        assert_eq!(live.viewers(), 2);
        drop(first);
        drop(second);
        assert_eq!(live.viewers(), 0);
    }

    #[derive(Default)]
    struct Taken {
        rows: Mutex<Vec<huddle_history::Row>>,
        credits: Mutex<Vec<huddle_history::Credit>>,
    }

    impl HistorySink for Taken {
        fn finished(&self, row: huddle_history::Row) {
            lock(&self.rows).push(row);
        }

        fn credited(&self, credits: Vec<huddle_history::Credit>) {
            lock(&self.credits).extend(credits);
        }
    }

    fn live_with_sink() -> (LiveState, Arc<Taken>) {
        let taken = Arc::new(Taken::default());
        let sink: Arc<dyn HistorySink> = taken.clone();
        (LiveState::with_sink(T0, sink), taken)
    }

    #[test]
    fn t5_a_finished_request_reaches_the_sink_with_its_fields() {
        let (live, taken) = live_with_sink();
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.first_byte(id, T0 + 400);
        live.finish(
            id,
            Finish {
                usage: Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    cache_creation_input_tokens: Some(100),
                    cache_read_input_tokens: Some(1000),
                    stop_reason: Some("end_turn".into()),
                    ..Usage::default()
                }),
                upstream_id: Some("req_1".into()),
                ..end(200, None, T0 + 1500)
            },
        );
        let rows = lock(&taken.rows);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            (row.at_ms, row.dur_ms, row.ttft_ms),
            (T0 + 1500, 1500, Some(400))
        );
        assert_eq!(row.session.as_deref(), Some("cse_01JqXrugEVi7"));
        assert_eq!((row.model.as_str(), row.lane.as_str()), ("glm-5.3", "zai"));
        assert_eq!((row.status, row.reason.clone()), (200, None));
        assert_eq!(row.tokens_in, Some(1110));
        assert_eq!((row.cache_read, row.cache_write), (Some(1000), Some(100)));
        assert_eq!(row.tokens_out, Some(5));
        assert_eq!(row.stop.as_deref(), Some("end_turn"));
        assert_eq!(row.upstream_id.as_deref(), Some("req_1"));
        assert_eq!((row.agent.clone(), row.project.clone()), (None, None));
    }

    #[test]
    fn t5_a_failed_request_reaches_the_sink_with_its_reason() {
        let (live, taken) = live_with_sink();
        let id = begin(&live, "zai", "glm-5.3", T0);
        live.finish(id, end(500, Some("upstream exploded"), T0 + 10));
        let rows = lock(&taken.rows);
        assert_eq!(rows[0].status, 500);
        assert!(rows[0].reason.is_some());
        assert_eq!(rows[0].tokens_in, Some(0));
    }

    #[test]
    fn t5_credit_yields_each_credit_it_applied_once() {
        let (live, taken) = live_with_sink();
        unread(&live, "req_9", T0);
        let mut session = logged("s1", "main", "req_9");
        session.project = Some("huddle".into());
        live.credit(&[session.clone()]);
        live.credit(&[session]);
        let credits = lock(&taken.credits);
        assert_eq!(credits.len(), 1, "{credits:?}");
        assert_eq!(credits[0].upstream_id, "req_9");
        assert_eq!(credits[0].agent.as_deref(), Some("s1:main"));
        assert_eq!(credits[0].project.as_deref(), Some("huddle"));
        assert_eq!(credits[0].usage, (240, 200, 30, 70));
        assert_eq!(credits[0].stop.as_deref(), Some("tool_use"));
    }
}
