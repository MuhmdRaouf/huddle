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

use super::budget::Budget;
use super::parse::split;
use super::zip::pack;
use super::{CaptureMsg, CaptureSink, TOTAL_BYTES};
use crate::lane::Logger;
use crate::live::HistorySink;
use huddle_history::{Credit, Hash, Row, StoredPart, StoredText, TextStore};

/// `StoredText::flags`: the capture is incomplete (its budget ran out, a message was lost, or it
/// was cut short).
pub const FLAG_DROPPED: u8 = 1;
/// `StoredText::flags`: the answer was an event stream.
pub const FLAG_SSE: u8 = 2;
/// `StoredText::flags`: the answer's `content-encoding` was not `identity`, so its part is encoded.
pub const FLAG_ENCODED: u8 = 4;
/// `StoredText::flags`: the request body was not a JSON object; it is one raw part in `messages`.
pub const FLAG_RAW: u8 = 8;

/// The capture ids whose messages a full queue lost, at most this many at once; past it the
/// oldest id is forgotten.
const MAX_LOST: usize = 65_536;
/// The closed capture ids the recorder remembers, so a late message never opens a second record.
const MAX_CLOSED: usize = 8_192;

/// What bounds the recorder.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Bytes in flight between the tap and the recorder.
    pub budget: u64,
    /// Messages the queue holds.
    pub queue: usize,
    /// How long a record waits for its `End`.
    pub end_wait: Duration,
    /// How long a record that has its `End` waits for its history row.
    pub row_wait: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            budget: TOTAL_BYTES,
            queue: 4096,
            end_wait: Duration::from_secs(10 * 60),
            row_wait: Duration::from_secs(30),
        }
    }
}

/// What the thread receives: a capture message, or the time of the request's history row.
enum Msg {
    Capture(CaptureMsg),
    Row { capture: u64, at_ms: u64 },
}

impl Msg {
    fn capture(&self) -> u64 {
        match self {
            Msg::Capture(
                CaptureMsg::Request { capture, .. }
                | CaptureMsg::Answer { capture, .. }
                | CaptureMsg::End { capture, .. }
                | CaptureMsg::Dropped { capture },
            )
            | Msg::Row { capture, .. } => *capture,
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

/// What the sink and its thread share.
struct Shared {
    budget: Budget,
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

/// The lost captures, oldest forgotten first once `MAX_LOST` are held.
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
        while self.set.len() > MAX_LOST {
            match self.order.pop_front() {
                Some(old) => self.set.remove(&old),
                None => break,
            };
        }
    }

    fn remove(&mut self, capture: u64) -> bool {
        let held = self.set.remove(&capture);
        if held {
            self.order.retain(|id| *id != capture);
        }
        held
    }
}

/// Hands `msg` to the thread without waiting. A message the queue cannot take gives its bytes
/// back to the budget and marks its capture lost.
fn offer(shared: &Shared, tx: Option<&SyncSender<Msg>>, msg: Msg) {
    let (capture, bytes) = (msg.capture(), msg.bytes());
    if !tx.is_some_and(|tx| tx.try_send(msg).is_ok()) {
        shared.budget.release(bytes);
        shared.mark_lost(capture);
    }
}

/// The capture sink that stores each request's text in `text.db`.
pub struct RecorderSink {
    shared: Arc<Shared>,
    path: PathBuf,
    limits: Limits,
    tx: OnceLock<Option<SyncSender<Msg>>>,
}

impl RecorderSink {
    pub fn new(path: PathBuf, log: Logger) -> RecorderSink {
        RecorderSink::with_limits(path, log, Limits::default())
    }

    pub fn with_limits(path: PathBuf, log: Logger, limits: Limits) -> RecorderSink {
        RecorderSink {
            shared: Arc::new(Shared {
                budget: Budget::new(limits.budget),
                lost: Mutex::default(),
                log,
            }),
            path,
            limits,
            tx: OnceLock::new(),
        }
    }

    /// The queue to the thread, which the first call starts.
    fn queue(&self) -> Option<&SyncSender<Msg>> {
        self.tx
            .get_or_init(|| {
                let (tx, rx) = sync_channel(self.limits.queue);
                let (shared, path, limits) =
                    (Arc::clone(&self.shared), self.path.clone(), self.limits);
                thread::Builder::new()
                    .name("huddle-capture-recorder".into())
                    .spawn(move || Recorder::new(shared, path, limits).run(&rx))
                    .ok()
                    .map(|_| tx)
            })
            .as_ref()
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
    opened: Instant,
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
            opened: now,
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

struct Recorder {
    shared: Arc<Shared>,
    path: PathBuf,
    limits: Limits,
    store: Option<TextStore>,
    pending: HashMap<u64, Record>,
    closed: Closed,
    warned: Warned,
}

/// The one-time log lines.
#[derive(Default)]
struct Warned {
    open: bool,
    write: bool,
    reused: bool,
}

impl Recorder {
    fn new(shared: Arc<Shared>, path: PathBuf, limits: Limits) -> Recorder {
        Recorder {
            shared,
            path,
            limits,
            store: None,
            pending: HashMap::new(),
            closed: Closed::default(),
            warned: Warned::default(),
        }
    }

    /// Handles messages until the queue closes. An idle recorder with nothing pending sleeps in
    /// `recv`; pending records wake it for the sweep.
    fn run(mut self, rx: &Receiver<Msg>) {
        let sweep = self.limits.end_wait.min(self.limits.row_wait) / 2;
        loop {
            let next = if self.pending.is_empty() {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(sweep.max(Duration::from_millis(10)))
            };
            match next {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.sweep(Instant::now());
        }
    }

    fn handle(&mut self, msg: Msg) {
        let capture = msg.capture();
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
                record.held += data.len() as u64;
                record.request.push(data);
            }
            Msg::Capture(CaptureMsg::Answer { data, encoded, .. }) => {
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
        }
        if record.ended_at.is_some() && record.at_ms.is_some() {
            self.close(capture, false);
        }
    }

    /// Closes the records that waited too long: a record whose answer never ended is stored as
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
                None if now.duration_since(record.opened) >= self.limits.end_wait => {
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
    /// and always gives its bytes back.
    fn close(&mut self, capture: u64, store: bool) {
        let Some(record) = self.pending.remove(&capture) else {
            return;
        };
        self.closed.insert(capture);
        let whole = record.ended_at.is_some() && record.at_ms.is_some();
        if let (Some(at_ms), true) = (record.at_ms, whole || store) {
            let lost = self.shared.take_lost(capture);
            let incomplete = lost || record.dropped || !whole;
            let text = build(capture, at_ms, &record, incomplete);
            self.put(&text);
        }
        self.shared.budget.release(record.held);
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

/// The record as the store keeps it: each element hashed with SHA-256 on its plain bytes, each
/// distinct body packed and stored once.
fn build(capture: u64, at_ms: u64, record: &Record, incomplete: bool) -> StoredText {
    let mut text = StoredText {
        capture,
        at_ms,
        flags: (if incomplete { FLAG_DROPPED } else { 0 })
            | (if record.sse { FLAG_SSE } else { 0 })
            | (if record.encoded { FLAG_ENCODED } else { 0 }),
        ..StoredText::default()
    };
    let add = |parts: &mut Vec<(Hash, StoredPart)>, list: &mut Vec<Hash>, plain: Vec<u8>| {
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
    let request = record.request.concat();
    if !request.is_empty() {
        match split(&request) {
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
    let answer = record.answer.concat();
    if !answer.is_empty() {
        add(&mut text.parts, &mut text.answer, answer);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    use huddle_testkit::temp_home::TempHome;

    fn shared(limit: u64) -> (Arc<Shared>, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let log: Logger = Arc::new(move |line| sink.lock().unwrap().push(line));
        let shared = Arc::new(Shared {
            budget: Budget::new(limit),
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
}
