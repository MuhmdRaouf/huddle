//! The recorder: the capture sink that turns each request's bytes into one stored text. It runs
//! on a thread of its own, started by the first message, so with capture off no thread starts
//! and `text.db` is never opened. The request path only ever calls `try_send`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use hyper::body::Bytes;
use ring::digest::{SHA256, digest};
use serde_json::Value;
use tokio::sync::oneshot;

use super::blocks::reassemble;
use super::budget::Budget;
use super::parse::split_value;
use super::redact::redact;
use super::shape::shape_of;
use super::zip::pack;
use super::{CaptureMsg, CaptureSink, TOTAL_BYTES};
use crate::lane::Logger;
use crate::live::HistorySink;
use huddle_history::{Credit, Hash, History, Row, Shape, StoredPart, StoredText, TextStore};

/// `StoredText::flags`: the capture is incomplete (its budget ran out, a message was lost, or it
/// was cut short).
pub const FLAG_DROPPED: u8 = 1;
/// `StoredText::flags`: the answer was an event stream.
pub const FLAG_SSE: u8 = 2;
/// `StoredText::flags`: the answer's `content-encoding` was not `identity`, so its part is encoded.
pub const FLAG_ENCODED: u8 = 4;
/// `StoredText::flags`: the request body was not a JSON object; it is one raw part in `messages`.
pub const FLAG_RAW: u8 = 8;
/// `StoredText::flags`: the streamed answer is stored as its text joined per content block, not
/// as raw frames. Bit 16 is the reader's mark for a part that does not unpack.
pub const FLAG_REASSEMBLED: u8 = 32;

/// The capture ids whose messages a full queue lost, at most this many at once; past it the
/// oldest id is forgotten. The order list holds at most twice this many ids, stale ones included.
const MAX_LOST: usize = 65_536;
/// The most ids one `Lost::insert` takes off the front of the order list, so a burst of stale ids
/// is cleared over many calls and never inside one request's call.
const CLEAR_STEP: usize = 64;
/// The closed capture ids the recorder remembers, so a late message never opens a second record.
const MAX_CLOSED: usize = 8_192;

/// What bounds the recorder.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes in flight between the tap and the recorder.
    pub budget: u64,
    /// Messages the queue holds.
    pub queue: usize,
    /// How long a record with no `End` waits after its latest request or answer bytes, so only a
    /// stalled answer is swept and a long one that keeps streaming is not.
    pub end_wait: Duration,
    /// How long a record that has its `End` waits for its history row.
    pub row_wait: Duration,
    /// How often a shape whose row is not in the history file yet is written again.
    pub shape_retry: Duration,
    /// How long a shape keeps being retried before it is dropped.
    pub shape_give_up: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            budget: TOTAL_BYTES,
            queue: 4096,
            end_wait: Duration::from_secs(10 * 60),
            row_wait: Duration::from_secs(30),
            shape_retry: Duration::from_secs(2),
            shape_give_up: Duration::from_secs(60),
        }
    }
}

/// What the thread receives: a capture message, the time of the request's history row, or a
/// forget.
enum Msg {
    Capture(CaptureMsg),
    Row {
        capture: u64,
        at_ms: u64,
    },
    /// No text is stored for a capture id below `before`; `ack` answers once that holds.
    Forget {
        before: u64,
        ack: oneshot::Sender<()>,
    },
}

impl Msg {
    /// The one capture the message belongs to; a forget belongs to none.
    fn capture(&self) -> Option<u64> {
        match self {
            Msg::Capture(
                CaptureMsg::Request { capture, .. }
                | CaptureMsg::Answer { capture, .. }
                | CaptureMsg::End { capture, .. }
                | CaptureMsg::Dropped { capture },
            )
            | Msg::Row { capture, .. } => Some(*capture),
            Msg::Forget { .. } => None,
        }
    }

    /// The budget bytes the message carries.
    fn bytes(&self) -> u64 {
        match self {
            Msg::Capture(CaptureMsg::Request { data, .. } | CaptureMsg::Answer { data, .. }) => {
                data.len() as u64
            }
            _ => 0,
        }
    }
}

/// The keys the router holds right now; the recorder redacts each of them from a stored text.
pub type HeldKeys = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// What the sink and its thread share.
struct Shared {
    budget: Budget,
    keys: HeldKeys,
    /// Captures that lost a message to a full or closed queue.
    lost: Mutex<Lost>,
    log: Logger,
}

impl Shared {
    fn mark_lost(&self, capture: u64) {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(capture);
    }

    fn take_lost(&self, capture: u64) -> bool {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(capture)
    }
}

/// The lost captures, oldest forgotten first once `MAX_LOST` are held. `remove` leaves its id in
/// `order`, so it does constant work under the lock; `insert` drops up to `CLEAR_STEP` ids from
/// the front, stale ones first, so the caps hold again within a few calls of a burst.
#[derive(Default)]
struct Lost {
    set: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Lost {
    fn insert(&mut self, capture: u64) {
        if !self.set.insert(capture) {
            return;
        }
        self.order.push_back(capture);
        for _ in 0..CLEAR_STEP {
            if self.set.len() <= MAX_LOST && self.order.len() <= 2 * MAX_LOST {
                break;
            }
            let Some(old) = self.order.pop_front() else {
                break;
            };
            self.set.remove(&old);
        }
    }

    fn remove(&mut self, capture: u64) -> bool {
        self.set.remove(&capture)
    }
}

/// Hands `msg` to the thread without waiting. A message the queue cannot take gives its bytes
/// back to the budget and marks its capture lost.
fn offer(shared: &Shared, tx: Option<&SyncSender<Msg>>, msg: Msg) {
    let (capture, bytes) = (msg.capture(), msg.bytes());
    if !tx.is_some_and(|tx| tx.try_send(msg).is_ok()) {
        shared.budget.release(bytes);
        if let Some(capture) = capture {
            shared.mark_lost(capture);
        }
    }
}

/// The capture sink that stores each request's text in `text.db`.
pub struct RecorderSink {
    shared: Arc<Shared>,
    path: PathBuf,
    /// The history file the shape numbers are written to; none means they are not written.
    history: Option<PathBuf>,
    limits: Limits,
    /// The queue to the running thread; set once a start succeeds.
    tx: OnceLock<SyncSender<Msg>>,
    /// Held while a start is tried, so two callers never start two threads. A start that
    /// fails leaves `tx` unset and the next message tries again; the bool says the failure
    /// was logged.
    starting: Mutex<bool>,
    /// Starts the recorder thread; tests swap in one that fails.
    spawn: Spawn,
}

/// Starts the recorder thread with the given body.
type Spawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

fn spawn_recorder(body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    thread::Builder::new()
        .name("huddle-capture-recorder".into())
        .spawn(body)
        .map(drop)
}

impl RecorderSink {
    pub fn new(path: PathBuf, log: Logger, keys: HeldKeys) -> RecorderSink {
        RecorderSink::with_keys(path, log, Limits::default(), keys)
    }

    /// A sink that holds no key to redact: for tests of the queue and its limits.
    pub fn with_limits(path: PathBuf, log: Logger, limits: Limits) -> RecorderSink {
        RecorderSink::with_keys(path, log, limits, Arc::new(Vec::new))
    }

    fn with_keys(path: PathBuf, log: Logger, limits: Limits, keys: HeldKeys) -> RecorderSink {
        RecorderSink {
            shared: Arc::new(Shared {
                budget: Budget::new(limits.budget),
                keys,
                lost: Mutex::default(),
                log,
            }),
            path,
            history: None,
            limits,
            tx: OnceLock::new(),
            starting: Mutex::new(false),
            spawn: spawn_recorder,
        }
    }

    /// Writes the shape numbers of each stored request into its row of the history file at `db`.
    pub fn write_shapes_to(mut self, db: PathBuf) -> RecorderSink {
        self.history = Some(db);
        self
    }

    /// The queue to the thread, which the first call starts. A thread that cannot start (the
    /// process is at its thread limit) is logged once, and the next call tries again.
    fn queue(&self) -> Option<&SyncSender<Msg>> {
        if let Some(tx) = self.tx.get() {
            return Some(tx);
        }
        let mut warned = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = self.tx.get() {
            return Some(tx);
        }
        let (tx, rx) = sync_channel(self.limits.queue);
        let (shared, path, history, limits) = (
            Arc::clone(&self.shared),
            self.path.clone(),
            self.history.clone(),
            self.limits,
        );
        let started = (self.spawn)(Box::new(move || {
            Recorder::new(shared, path, limits)
                .with_history(history)
                .run(&rx)
        }));
        match started {
            Ok(()) => Some(self.tx.get_or_init(|| tx)),
            Err(error) => {
                if !*warned {
                    *warned = true;
                    (self.shared.log)(format!(
                        "huddle-router: capture: the recorder thread could not start ({error}); texts are not stored until a later request starts it"
                    ));
                }
                None
            }
        }
    }

    /// A history sink that tells the recorder each captured row's own time, then passes the row
    /// on to `inner`. The text is stored under that time, so the dashboard finds it for its row.
    pub fn tee(self: &Arc<Self>, inner: Option<Arc<dyn HistorySink>>) -> Arc<dyn HistorySink> {
        Arc::new(RowTee {
            sink: Arc::clone(self),
            inner,
        })
    }
}

impl CaptureSink for RecorderSink {
    fn budget(&self) -> &Budget {
        &self.shared.budget
    }

    fn send(&self, msg: CaptureMsg) {
        offer(&self.shared, self.queue(), Msg::Capture(msg));
    }

    fn forget(&self, before: u64) -> Option<oneshot::Receiver<()>> {
        // The line is set before any later message, so a request that took its id before the
        // forget and has not sent yet stores no text either.
        let tx = self.queue()?.clone();
        let (ack, done) = oneshot::channel();
        // A full queue makes `send` wait, so it waits on a thread of its own, never on the
        // caller's. A thread that cannot start drops `ack`, and the receiver says so.
        let _ = thread::Builder::new()
            .name("huddle-capture-forget".into())
            .spawn(move || tx.send(Msg::Forget { before, ack }));
        Some(done)
    }
}

struct RowTee {
    sink: Arc<RecorderSink>,
    inner: Option<Arc<dyn HistorySink>>,
}

impl HistorySink for RowTee {
    fn finished(&self, row: Row) {
        if let Some(capture) = row.capture {
            let at_ms = row.at_ms;
            offer(
                &self.sink.shared,
                self.sink.queue(),
                Msg::Row { capture, at_ms },
            );
        }
        if let Some(inner) = &self.inner {
            inner.finished(row);
        }
    }

    fn credited(&self, credits: Vec<Credit>) {
        if let Some(inner) = &self.inner {
            inner.credited(credits);
        }
    }

    fn dropped(&self) -> u64 {
        self.inner.as_ref().map_or(0, |inner| inner.dropped())
    }
}

/// One request's messages as they arrive.
struct Record {
    request: Vec<Bytes>,
    answer: Vec<Bytes>,
    /// The budget bytes the record holds.
    held: u64,
    dropped: bool,
    encoded: bool,
    sse: bool,
    ended_at: Option<Instant>,
    at_ms: Option<u64>,
    /// When the record's latest request or answer bytes came.
    last_seen: Instant,
}

impl Record {
    fn new(now: Instant) -> Record {
        Record {
            request: Vec::new(),
            answer: Vec::new(),
            held: 0,
            dropped: false,
            encoded: false,
            sse: false,
            ended_at: None,
            at_ms: None,
            last_seen: now,
        }
    }
}

/// Ids of closed records, oldest forgotten first.
#[derive(Default)]
struct Closed {
    set: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Closed {
    fn contains(&self, capture: u64) -> bool {
        self.set.contains(&capture)
    }

    fn insert(&mut self, capture: u64) {
        if self.set.insert(capture) {
            self.order.push_back(capture);
        }
        while self.order.len() > MAX_CLOSED {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
    }
}

/// A shape whose history row was not there when it was first written.
struct PendingShape {
    capture: u64,
    shape: Shape,
    since: Instant,
    next_try: Instant,
}

struct Recorder {
    shared: Arc<Shared>,
    path: PathBuf,
    history_path: Option<PathBuf>,
    history: Option<History>,
    shapes: Vec<PendingShape>,
    limits: Limits,
    store: Option<TextStore>,
    pending: HashMap<u64, Record>,
    /// A capture id below this was handed out before the last forget: its text is not stored.
    forgotten_before: u64,
    closed: Closed,
    warned: Warned,
}

/// The one-time log lines.
#[derive(Default)]
struct Warned {
    open: bool,
    write: bool,
    reused: bool,
    shape: bool,
}

impl Recorder {
    fn new(shared: Arc<Shared>, path: PathBuf, limits: Limits) -> Recorder {
        Recorder {
            shared,
            path,
            history_path: None,
            history: None,
            shapes: Vec::new(),
            limits,
            store: None,
            pending: HashMap::new(),
            forgotten_before: 0,
            closed: Closed::default(),
            warned: Warned::default(),
        }
    }

    fn with_history(mut self, db: Option<PathBuf>) -> Recorder {
        self.history_path = db;
        self
    }

    /// Handles messages until the queue closes. An idle recorder with nothing pending sleeps in
    /// `recv`; pending records and shapes wake it for the sweep and the retries.
    fn run(mut self, rx: &Receiver<Msg>) {
        loop {
            let next = if self.pending.is_empty() && self.shapes.is_empty() {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(self.wake_after())
            };
            match next {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            self.sweep(now);
            self.retry_shapes(now);
        }
    }

    /// How long a busy recorder waits for a message before it sweeps and retries.
    fn wake_after(&self) -> Duration {
        let mut wait = self.limits.end_wait.min(self.limits.row_wait) / 2;
        if !self.shapes.is_empty() {
            wait = wait.min(self.limits.shape_retry);
        }
        wait.max(Duration::from_millis(10))
    }

    fn handle(&mut self, msg: Msg) {
        let msg = match msg {
            Msg::Forget { before, ack } => {
                self.forgotten_before = self.forgotten_before.max(before);
                // A caller that stopped waiting needs no answer.
                let _ = ack.send(());
                return;
            }
            msg => msg,
        };
        let Some(capture) = msg.capture() else {
            return;
        };
        if self.closed.contains(capture) {
            self.shared.budget.release(msg.bytes());
            if !self.warned.reused {
                self.warned.reused = true;
                (self.shared.log)(
                    "huddle-router: capture: an id came back after its text was closed; the later bytes are not stored".into(),
                );
            }
            return;
        }
        let record = self
            .pending
            .entry(capture)
            .or_insert_with(|| Record::new(Instant::now()));
        match msg {
            Msg::Capture(CaptureMsg::Request { data, .. }) => {
                record.last_seen = Instant::now();
                record.held += data.len() as u64;
                record.request.push(data);
            }
            Msg::Capture(CaptureMsg::Answer { data, encoded, .. }) => {
                record.last_seen = Instant::now();
                record.held += data.len() as u64;
                record.encoded |= encoded;
                record.answer.push(data);
            }
            Msg::Capture(CaptureMsg::Dropped { .. }) => record.dropped = true,
            Msg::Capture(CaptureMsg::End { sse, .. }) => {
                record.sse = sse;
                record.ended_at = Some(Instant::now());
            }
            Msg::Row { at_ms, .. } => record.at_ms = Some(at_ms),
            Msg::Forget { .. } => {}
        }
        if record.ended_at.is_some() && record.at_ms.is_some() {
            self.close(capture, false);
        }
    }

    /// Closes the records that waited too long: a record whose answer stalled is stored as
    /// incomplete when its row is known and is dropped otherwise; a record whose row never came
    /// belongs to no listed request and is dropped.
    fn sweep(&mut self, now: Instant) {
        let stale: Vec<(u64, bool)> = self
            .pending
            .iter()
            .filter_map(|(capture, record)| match record.ended_at {
                Some(ended) if now.duration_since(ended) >= self.limits.row_wait => {
                    Some((*capture, false))
                }
                None if now.duration_since(record.last_seen) >= self.limits.end_wait => {
                    Some((*capture, record.at_ms.is_some()))
                }
                _ => None,
            })
            .collect();
        for (capture, store) in stale {
            self.close(capture, store);
            self.shared.take_lost(capture);
        }
    }

    /// Ends one record: stores it when `store` is set, or when it has both its end and its row,
    /// and always gives its bytes back. A record from before a forget keeps its shape numbers
    /// and stores no text.
    fn close(&mut self, capture: u64, store: bool) {
        let Some(record) = self.pending.remove(&capture) else {
            return;
        };
        self.closed.insert(capture);
        let whole = record.ended_at.is_some() && record.at_ms.is_some();
        if let (Some(at_ms), true) = (record.at_ms, whole || store) {
            let lost = self.shared.take_lost(capture);
            let incomplete = lost || record.dropped || record.encoded || !whole;
            // The request is joined and parsed once: the shape and the stored elements both come
            // from this value. A cut answer would undercount its tool calls, so an incomplete
            // record counts none.
            let request = record.request.concat();
            let answer = record.answer.concat();
            let parsed = serde_json::from_slice::<Value>(&request).ok();
            let shape = parsed
                .as_ref()
                .map(|value| shape_of(value, if incomplete { &[] } else { &answer }));
            if capture >= self.forgotten_before {
                let keys = (self.shared.keys)();
                let body = Body {
                    request,
                    answer,
                    parsed,
                };
                self.put(&build(capture, at_ms, &record, incomplete, body, &keys));
            }
            if let Some(shape) = shape {
                self.keep_shape(capture, shape);
            }
        }
        self.shared.budget.release(record.held);
    }

    /// Writes the request's shape to its history row; a row not yet in the file gets the shape on
    /// a later retry. A shape with no number is not written.
    fn keep_shape(&mut self, capture: u64, shape: Shape) {
        if self.history_path.is_none() || shape == Shape::default() {
            return;
        }
        let now = Instant::now();
        if !self.write_shape(capture, &shape) {
            self.shapes.push(PendingShape {
                capture,
                shape,
                since: now,
                next_try: now + self.limits.shape_retry,
            });
        }
    }

    /// Writes one shape; true when a row took it.
    fn write_shape(&mut self, capture: u64, shape: &Shape) -> bool {
        if self.history.is_none() {
            self.history = self
                .history_path
                .as_deref()
                .and_then(|path| History::open_existing(path).ok());
        }
        let Some(history) = &mut self.history else {
            self.warn_shape_once();
            return false;
        };
        match history.set_shape(capture, shape) {
            Ok(changed) => changed > 0,
            Err(_) => {
                self.history = None;
                self.warn_shape_once();
                false
            }
        }
    }

    /// Logs the one fixed line for a shape that could not be written, whether the history file
    /// would not open or the write failed.
    fn warn_shape_once(&mut self) {
        if !self.warned.shape {
            self.warned.shape = true;
            (self.shared.log)(
                "huddle-router: capture: a request's shape numbers could not be written; they stay empty".into(),
            );
        }
    }

    /// Writes again the shapes that are due, and drops the ones that waited past the give-up time.
    fn retry_shapes(&mut self, now: Instant) {
        let give_up = self.limits.shape_give_up;
        let due: Vec<PendingShape> = std::mem::take(&mut self.shapes);
        for mut pending in due {
            if now < pending.next_try {
                self.shapes.push(pending);
            } else if self.write_shape(pending.capture, &pending.shape) {
                continue;
            } else if now.duration_since(pending.since) < give_up {
                pending.next_try = now + self.limits.shape_retry;
                self.shapes.push(pending);
            }
        }
    }

    fn put(&mut self, text: &StoredText) {
        // A forgotten store is gone from the disk: the next text goes to a fresh file, never to
        // the unlinked one the open connection still holds.
        if !self.path.exists() {
            self.store = None;
        }
        if self.store.is_none() {
            match TextStore::open(&self.path) {
                Ok(store) => self.store = Some(store),
                Err(_) if self.warned.open => return,
                Err(_) => {
                    self.warned.open = true;
                    (self.shared.log)("huddle-router: capture: text.db cannot be opened".into());
                    return;
                }
            }
        }
        let Some(store) = &mut self.store else {
            return;
        };
        if store.put(text).is_err() && !self.warned.write {
            self.warned.write = true;
            (self.shared.log)(
                "huddle-router: capture: a text was refused or could not be written".into(),
            );
        }
    }
}

fn hash_of(bytes: &[u8]) -> Hash {
    let mut hash = Hash::default();
    for (to, from) in hash.iter_mut().zip(digest(&SHA256, bytes).as_ref()) {
        *to = *from;
    }
    hash
}

/// A record's joined bytes, and the request parsed once when it is JSON.
struct Body {
    request: Vec<u8>,
    answer: Vec<u8>,
    parsed: Option<Value>,
}

/// The record as the store keeps it: each element redacted, then hashed with SHA-256 on its
/// redacted plain bytes, each distinct body packed and stored once.
fn build(
    capture: u64,
    at_ms: u64,
    record: &Record,
    incomplete: bool,
    body: Body,
    keys: &[String],
) -> StoredText {
    let mut text = StoredText {
        capture,
        at_ms,
        flags: (if incomplete { FLAG_DROPPED } else { 0 })
            | (if record.sse { FLAG_SSE } else { 0 })
            | (if record.encoded { FLAG_ENCODED } else { 0 }),
        ..StoredText::default()
    };
    let add = |parts: &mut Vec<(Hash, StoredPart)>, list: &mut Vec<Hash>, body: Vec<u8>| {
        let plain = redact(&body, keys);
        let hash = hash_of(&plain);
        if !parts.iter().any(|(known, _)| *known == hash) {
            let (body, z) = pack(&plain);
            parts.push((
                hash,
                StoredPart {
                    body,
                    z,
                    raw_len: plain.len() as u64,
                },
            ));
        }
        list.push(hash);
    };
    let Body {
        request,
        answer,
        parsed,
    } = body;
    if !request.is_empty() {
        match parsed.and_then(split_value) {
            Some(elements) => {
                for body in elements.system {
                    add(&mut text.parts, &mut text.system, body);
                }
                for body in elements.tools {
                    add(&mut text.parts, &mut text.tools, body);
                }
                for body in elements.messages {
                    add(&mut text.parts, &mut text.messages, body);
                }
            }
            None => {
                text.flags |= FLAG_RAW;
                add(&mut text.parts, &mut text.messages, request);
            }
        }
    }
    // A streamed answer is joined per block before it is blanked, so a secret sent in pieces is
    // whole when `redact` reads it. The raw frames are never stored.
    // An encoded answer cannot be read, so `redact` cannot blank a secret inside it: none of its
    // bytes are stored, and the record is marked lost.
    let answer = if record.encoded {
        Vec::new()
    } else if record.sse && !answer.is_empty() {
        match reassemble(&answer) {
            Some(joined) => {
                text.flags |= FLAG_REASSEMBLED | if joined.skipped { FLAG_DROPPED } else { 0 };
                joined.text
            }
            None => {
                text.flags |= FLAG_DROPPED;
                Vec::new()
            }
        }
    } else {
        answer
    };
    if !answer.is_empty() {
        add(&mut text.parts, &mut text.answer, answer);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    use huddle_testkit::temp_home::TempHome;
    use std::path::Path;

    static S62_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Refuses the first start, as a process at its thread limit would, then starts normally.
    fn s62_refuse_once(body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        if !S62_REFUSED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        }
        spawn_recorder(body)
    }

    #[test]
    fn s62_a_recorder_thread_that_fails_to_start_is_logged_and_started_again() {
        let home = TempHome::new();
        let path = home.root().join("text/text.db");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&lines);
        let log: Logger = Arc::new(move |line| seen.lock().unwrap().push(line));
        let mut sink = RecorderSink::with_limits(path.clone(), log, Limits::default());
        sink.spawn = s62_refuse_once;
        let sink = Arc::new(sink);
        // The first message meets the refused start: it is lost, and the log says why.
        assert!(sink.shared.budget.take(2));
        sink.send(CaptureMsg::Request {
            capture: 1,
            data: Bytes::from_static(b"{}"),
        });
        assert_eq!(sink.shared.budget.used(), 0, "the lost bytes came back");
        // A later request starts the thread and its text is stored.
        assert!(sink.shared.budget.take(2));
        sink.send(CaptureMsg::Request {
            capture: 2,
            data: Bytes::from_static(b"{}"),
        });
        sink.send(CaptureMsg::End {
            capture: 2,
            bytes: 0,
            sse: false,
            status: 200,
        });
        sink.tee(None).finished(Row {
            at_ms: 1_000,
            capture: Some(2),
            ..Row::default()
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let stored = TextStore::open_read(&path)
                .ok()
                .and_then(|store| store.get(2).ok().flatten());
            if stored.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "capture never recovered from the refused start; log: {:?}",
                lines.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
        let logged = lines.lock().unwrap().clone();
        let refused: Vec<_> = logged
            .iter()
            .filter(|line| line.contains("recorder thread"))
            .collect();
        assert_eq!(
            refused.len(),
            1,
            "one line for the refused start: {logged:?}"
        );
    }

    fn shared(limit: u64) -> (Arc<Shared>, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let log: Logger = Arc::new(move |line| sink.lock().unwrap().push(line));
        let shared = Arc::new(Shared {
            budget: Budget::new(limit),
            keys: Arc::new(Vec::new),
            lost: Mutex::default(),
            log,
        });
        (shared, lines)
    }

    fn request(shared: &Shared, capture: u64, body: &'static [u8]) -> Msg {
        assert!(shared.budget.take(body.len() as u64));
        Msg::Capture(CaptureMsg::Request {
            capture,
            data: Bytes::from_static(body),
        })
    }

    fn end(capture: u64) -> Msg {
        Msg::Capture(CaptureMsg::End {
            capture,
            bytes: 0,
            sse: false,
            status: 200,
        })
    }

    fn recorder(home: &TempHome, shared: &Arc<Shared>) -> (Recorder, PathBuf) {
        let path = home.root().join("text/text.db");
        (
            Recorder::new(Arc::clone(shared), path.clone(), Limits::default()),
            path,
        )
    }

    #[test]
    fn x106_a_full_queue_drops_the_message_marks_the_capture_and_returns_its_bytes() {
        let (shared, _) = shared(1000);
        let (tx, _rx) = sync_channel(1);
        offer(&shared, Some(&tx), request(&shared, 1, b"first"));
        offer(&shared, Some(&tx), request(&shared, 2, b"second"));
        assert_eq!(shared.budget.used(), 5, "only the queued bytes stay taken");
        assert!(!shared.take_lost(1));
        assert!(shared.take_lost(2), "the lost message marks its capture");
    }

    #[test]
    fn x106_a_loss_is_still_marked_after_the_set_filled() {
        let (shared, _) = shared(1000);
        for capture in 0..MAX_LOST as u64 + 10 {
            shared.mark_lost(capture);
        }
        shared.mark_lost(1_000_000);
        assert!(shared.take_lost(1_000_000), "the newest loss is marked");
        assert!(
            !shared.take_lost(0),
            "the oldest id was forgotten to make room"
        );
        assert!(shared.take_lost(MAX_LOST as u64 + 9));
    }

    #[test]
    fn x150_removing_a_lost_capture_never_scans_the_order() {
        let (shared, _) = shared(1000);
        let total = MAX_LOST as u64 + 10;
        for capture in 0..total {
            shared.mark_lost(capture);
        }
        for capture in 10..110 {
            assert!(shared.take_lost(capture));
        }
        let lost = shared.lost.lock().unwrap();
        assert_eq!(lost.set.len(), MAX_LOST - 100);
        assert_eq!(
            lost.order.len(),
            MAX_LOST,
            "a removal leaves the order alone"
        );
        assert!(lost.order.len() <= 2 * MAX_LOST);
    }

    #[test]
    fn x150_a_churn_of_losses_and_takes_keeps_the_order_bounded() {
        let (shared, _) = shared(1000);
        for capture in 0..3 * MAX_LOST as u64 {
            shared.mark_lost(capture);
            assert!(shared.take_lost(capture));
        }
        let lost = shared.lost.lock().unwrap();
        assert!(lost.set.is_empty());
        assert!(lost.order.len() <= 2 * MAX_LOST, "{}", lost.order.len());
    }

    /// `order` at its cap with its older half stale, as the clear bench builds it.
    fn stale_front(shared: &Shared) {
        let cap = MAX_LOST as u64;
        for capture in 0..cap {
            shared.mark_lost(capture);
        }
        for capture in 0..cap {
            assert!(shared.take_lost(capture));
        }
        for capture in cap..2 * cap {
            shared.mark_lost(capture);
        }
    }

    #[test]
    fn x150_one_mark_clears_a_bounded_number_of_ids() {
        let (shared, _) = shared(1000);
        stale_front(&shared);
        let before = shared.lost.lock().unwrap().order.len();
        shared.mark_lost(2 * MAX_LOST as u64);
        let after = shared.lost.lock().unwrap().order.len();
        assert!(before + 1 - after <= CLEAR_STEP, "{before} to {after}");
        for capture in 0..1100 {
            shared.mark_lost(3 * MAX_LOST as u64 + capture);
        }
        let lost = shared.lost.lock().unwrap();
        assert!(lost.order.len() <= 2 * MAX_LOST, "{}", lost.order.len());
        assert!(lost.set.len() <= MAX_LOST, "{}", lost.set.len());
    }

    /// The one `mark_lost` call that clears the most stale ids: `order` at its cap, its older half
    /// stale. Run with `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing bench"]
    fn x150_bench_the_worst_clear_of_stale_ids() {
        let mut times = Vec::new();
        for _ in 0..20 {
            let (shared, _) = shared(1000);
            stale_front(&shared);
            let started = Instant::now();
            shared.mark_lost(2 * MAX_LOST as u64);
            times.push(started.elapsed());
        }
        times.sort();
        eprintln!(
            "x150 worst clear: median {:?}, worst {:?}",
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }

    #[test]
    fn x106_a_closed_queue_returns_the_bytes() {
        let (shared, _) = shared(1000);
        let (tx, rx) = sync_channel(4);
        drop(rx);
        offer(&shared, Some(&tx), request(&shared, 1, b"gone"));
        offer(&shared, None, request(&shared, 2, b"never started"));
        assert_eq!(shared.budget.used(), 0);
        assert!(shared.take_lost(1) && shared.take_lost(2));
    }

    #[test]
    fn x106_a_lost_message_marks_the_stored_record_incomplete() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        shared.mark_lost(7);
        recorder.handle(request(&shared, 7, br#"{"messages":[]}"#));
        recorder.handle(end(7));
        recorder.handle(Msg::Row {
            capture: 7,
            at_ms: 42,
        });
        let text = TextStore::open_read(&path)
            .unwrap()
            .get(7)
            .unwrap()
            .unwrap();
        assert_eq!(text.flags & FLAG_DROPPED, FLAG_DROPPED);
        assert_eq!(text.at_ms, 42);
        assert_eq!(shared.budget.used(), 0, "a stored text returns its bytes");
    }

    #[test]
    fn x106_a_repeated_capture_id_is_logged_once_and_returns_its_bytes() {
        let home = TempHome::new();
        let (shared, lines) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        for _ in 0..3 {
            recorder.handle(request(&shared, 9, br#"{"messages":[]}"#));
            recorder.handle(end(9));
            recorder.handle(Msg::Row {
                capture: 9,
                at_ms: 1,
            });
        }
        assert_eq!(
            lines.lock().unwrap().len(),
            1,
            "{:?}",
            lines.lock().unwrap()
        );
        assert!(
            lines.lock().unwrap()[0]
                .chars()
                .all(|c| !c.is_ascii_digit()),
            "the line carries no id"
        );
        assert_eq!(shared.budget.used(), 0);
        assert!(
            TextStore::open_read(&path)
                .unwrap()
                .get(9)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn x106_a_record_whose_row_never_comes_is_dropped_and_returns_its_bytes() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        recorder.handle(request(&shared, 3, br#"{"messages":[]}"#));
        recorder.handle(end(3));
        let later = Instant::now() + recorder.limits.row_wait;
        recorder.sweep(later);
        assert_eq!(shared.budget.used(), 0);
        assert!(
            !path.exists(),
            "nothing was stored, so the file was never opened"
        );
    }

    fn answered(
        recorder: &mut Recorder,
        shared: &Shared,
        capture: u64,
        body: &'static [u8],
        encoded: bool,
    ) {
        assert!(shared.budget.take(body.len() as u64));
        recorder.handle(request(shared, capture, br#"{"messages":[]}"#));
        recorder.handle(Msg::Capture(CaptureMsg::Answer {
            capture,
            data: Bytes::from_static(body),
            encoded,
        }));
        recorder.handle(end(capture));
        recorder.handle(Msg::Row { capture, at_ms: 1 });
    }

    #[test]
    fn x165_an_encoded_answer_stores_no_body_and_is_marked_lost() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        let marker: &'static [u8] = b"\x1f\x8b sk-test-MARKER-not-a-real-key";
        answered(&mut recorder, &shared, 11, marker, true);
        let text = TextStore::open_read(&path)
            .unwrap()
            .get(11)
            .unwrap()
            .unwrap();
        assert!(text.answer.is_empty(), "no answer element is stored");
        assert_eq!(text.flags & FLAG_DROPPED, FLAG_DROPPED);
        assert_eq!(text.flags & FLAG_ENCODED, FLAG_ENCODED);
        let file = std::fs::read(&path).unwrap();
        assert!(!file.windows(marker.len()).any(|w| w == marker));
        assert_eq!(shared.budget.used(), 0);
    }

    #[test]
    fn x165_an_identity_answer_is_stored_as_before() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        answered(&mut recorder, &shared, 12, b"plain answer text", false);
        let text = TextStore::open_read(&path)
            .unwrap()
            .get(12)
            .unwrap()
            .unwrap();
        assert_eq!(text.answer.len(), 1);
        assert_eq!(text.flags & (FLAG_DROPPED | FLAG_ENCODED), 0);
    }

    /// Hands the recorder a forget of every capture below `before`; true once it has answered.
    fn forget(recorder: &mut Recorder, before: u64) -> bool {
        let (ack, mut done) = oneshot::channel();
        recorder.handle(Msg::Forget { before, ack });
        done.try_recv().is_ok()
    }

    fn is_stored(path: &Path, capture: u64) -> bool {
        TextStore::open_read(path)
            .ok()
            .and_then(|store| store.get(capture).unwrap())
            .is_some()
    }

    #[test]
    fn x212_a_forget_drops_the_text_of_a_pending_record_and_keeps_its_shape() {
        let home = TempHome::new();
        let (shared, lines) = shared(1000);
        let (recorder, path) = recorder(&home, &shared);
        let db = home.root().join("history/huddle.db");
        let mut history = History::open(&db).expect("history");
        history
            .insert(&[Row {
                capture: Some(2),
                model: "claude-opus-5-5".into(),
                lane: "anthropic".into(),
                status: 200,
                ..Row::default()
            }])
            .expect("insert");
        let mut recorder = recorder.with_history(Some(db));
        recorder.handle(request(
            &shared,
            2,
            br#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ));
        assert!(forget(&mut recorder, 3), "the forget is answered");
        recorder.handle(end(2));
        recorder.handle(Msg::Row {
            capture: 2,
            at_ms: 7,
        });
        assert!(!path.exists(), "no text is written, so no store is made");
        assert_eq!(history.shape(2).unwrap().unwrap().msgs, Some(1));
        assert_eq!(shared.budget.used(), 0, "a dropped text returns its bytes");
        assert!(lines.lock().unwrap().is_empty(), "the drop is not logged");
    }

    #[test]
    fn x212_a_forget_covers_a_request_whose_first_bytes_arrive_after_it() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        assert!(forget(&mut recorder, 3));
        answered(&mut recorder, &shared, 2, b"late answer", false);
        assert!(!is_stored(&path, 2));
        assert_eq!(shared.budget.used(), 0);
    }

    #[test]
    fn x212_a_request_that_starts_after_a_forget_is_stored() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (mut recorder, path) = recorder(&home, &shared);
        assert!(forget(&mut recorder, 3));
        assert!(forget(&mut recorder, 2), "an older line moves nothing back");
        answered(&mut recorder, &shared, 2, b"from before", false);
        answered(&mut recorder, &shared, 4, b"from after", false);
        assert!(!is_stored(&path, 2));
        assert!(is_stored(&path, 4));
    }

    #[test]
    fn x212_a_forget_reaches_the_recorder_through_a_full_queue() {
        let home = TempHome::new();
        let (entered_tx, entered) = sync_channel(1);
        let (release, held) = sync_channel::<()>(1);
        let held = Mutex::new(held);
        // The thread stops inside its first store until the test lets it go.
        let keys: HeldKeys = Arc::new(move || {
            let _ = entered_tx.try_send(());
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(10));
            Vec::new()
        });
        let limits = Limits {
            queue: 3,
            ..Limits::default()
        };
        let sink = Arc::new(RecorderSink::with_keys(
            home.root().join("text/text.db"),
            Arc::new(|_| {}),
            limits,
            keys,
        ));
        assert!(sink.shared.budget.take(2));
        sink.send(CaptureMsg::Request {
            capture: 1,
            data: Bytes::from_static(b"{}"),
        });
        sink.send(CaptureMsg::End {
            capture: 1,
            bytes: 0,
            sse: false,
            status: 200,
        });
        sink.tee(None).finished(Row {
            capture: Some(1),
            ..Row::default()
        });
        entered
            .recv_timeout(Duration::from_secs(10))
            .expect("the thread is busy");
        for _ in 0..limits.queue {
            sink.send(CaptureMsg::Dropped { capture: 9 });
        }
        let mut done = sink.forget(2).expect("a started recorder answers");
        assert!(done.try_recv().is_err(), "the queue is full");
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.try_recv().is_err() {
            assert!(Instant::now() < deadline, "the forget never arrived");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn x109_one_parse_feeds_text_and_shape() {
        let home = TempHome::new();
        let (shared, _) = shared(1000);
        let (recorder, path) = recorder(&home, &shared);
        let db = home.root().join("history/huddle.db");
        let mut history = History::open(&db).expect("history");
        history
            .insert(&[Row {
                capture: Some(5),
                model: "claude-opus-5-5".into(),
                lane: "anthropic".into(),
                status: 200,
                ..Row::default()
            }])
            .expect("insert");
        let mut recorder = recorder.with_history(Some(db.clone()));
        recorder.handle(request(
            &shared,
            5,
            br#"{"max_tokens":9,"tools":[{"name":"a"}],"messages":[{"role":"user","content":"hi"}]}"#,
        ));
        recorder.handle(end(5));
        recorder.handle(Msg::Row {
            capture: 5,
            at_ms: 7,
        });
        let text = TextStore::open_read(&path)
            .unwrap()
            .get(5)
            .unwrap()
            .unwrap();
        assert_eq!((text.tools.len(), text.messages.len()), (1, 1));
        let shape = history.shape(5).unwrap().unwrap();
        assert_eq!(
            (shape.msgs, shape.tools, shape.max_tokens),
            (Some(1), Some(1), Some(9))
        );
    }
}
