//! X7: one guard caps what one request may allocate and spawn.
//!
//! The counting allocator tallies allocations only on the router runtime's worker threads:
//! the fake upstream and the blocking test client run on plain threads that are never
//! flagged, so their costs stay out of the count. The per-request and per-frame numbers
//! come from two runs of the same requests that differ only in how many answer frames the
//! fake sends, so every fixed cost cancels in the difference. The lane run sends the same
//! requests with the model `glm-5.3`, so they travel through the zai lane to a second
//! fake upstream counted the same way.
//!
//! The alive-task count sees the tasks alive at the sample: for a held streamed answer
//! those are the long-lived tasks the request keeps (the connection task and the answer
//! pump, plus the serve loop and background writers at the baseline). Short-lived tasks
//! that end before the sample are not seen, so the task budget covers long-lived tasks
//! only.

use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    capture::{CaptureMsg, CaptureSink, TOTAL_BYTES, budget::Budget},
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    io::{self, Read, Write},
    net::TcpStream,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{
    runtime::{Builder, Handle},
    sync::watch,
};

// Allocations counted on flagged threads since the last reset.
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
// Of those, the allocations and reallocations of `BIG_SIZE` bytes or more: read buffers.
static BIG: AtomicUsize = AtomicUsize::new(0);
// Of those, the allocations of exactly `SHARED_SIZE` bytes: the `Shared` box `bytes` makes
// when a `BytesMut` is split or frozen.
static SHARED: AtomicUsize = AtomicUsize::new(0);
const BIG_SIZE: usize = 4096;
const SHARED_SIZE: usize = 40;
thread_local! {
    static COUNTED: Cell<bool> = const { Cell::new(false) };
}

struct Counting;

fn bump(size: usize) {
    if COUNTED.try_with(Cell::get).unwrap_or(false) {
        ALLOCS.fetch_add(1, Relaxed);
        if size >= BIG_SIZE {
            BIG.fetch_add(1, Relaxed);
        } else if size == SHARED_SIZE {
            SHARED.fetch_add(1, Relaxed);
        }
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// The tests share one allocator, so they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

// One warm-up request fills caches and the idle upstream connection before any count.
const WARMUPS: usize = 1;
// Requests per measurement phase.
const REQUESTS: usize = 50;
// Phases per measurement; a reading is the lowest of them, and the median is printed beside it.
const PHASES: usize = 5;
// Answer frames per request: the second phase sends twice as many.
const FRAMES: usize = 20;
const DOUBLE_FRAMES: usize = 40;
// Requests held open at once for the alive-task count.
const HELD: usize = 10;
// The gap between the two reads that tell the counter has stopped moving.
const SETTLE_GAP: Duration = Duration::from_millis(20);

// Caps the allocations of one whole request over the counted runtime (warm-up excluded):
// measured 127 to 129 (40 readings on `feat/next`: lowest 127, median 129, highest 129);
// 10% over would be 140, and the guard holds at 130 so the budget never loosens. The
// guard's requests are Claude models on a router with no lane, so the route decision costs
// nothing here; `x51_route_table` guards the decision itself.
const BUDGET_ALLOCATIONS_PER_REQUEST: usize = 130;
// Caps the allocations of one whole lane request over the counted runtime (warm-up
// excluded): the request model `glm-5.3` travels through the zai lane to its own fake:
// measured 129 (three runs: 127, 128, 129), plus 10%, rounded up.
const BUDGET_ALLOCATIONS_PER_LANE_REQUEST: usize = 142;
// Caps the allocations of one extra answer frame: measured 0 (three runs: 0, 0, 0), plus
// 10%, rounded up. Frames are parsed in place off reused buffers today, so any
// allocation per frame trips this guard.
const BUDGET_ALLOCATIONS_PER_FRAME: usize = 0;
// Caps the long-lived tasks one held streamed request keeps alive: measured 3 (three
// runs: 3, 3, 3), plus 10%, rounded up. Short tasks that end before the sample are not
// counted.
const BUDGET_TASKS_PER_REQUEST: usize = 4;

#[derive(Default)]
struct Collect {
    rows: Mutex<Vec<huddle_history::Row>>,
    ready: Condvar,
}

impl HistorySink for Collect {
    fn finished(&self, row: huddle_history::Row) {
        let rows = &mut self.rows.lock().unwrap_or_else(PoisonError::into_inner);
        rows.push(row);
        self.ready.notify_all();
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

struct Rig {
    rows: Arc<Collect>,
    port: u16,
    stop: watch::Sender<bool>,
}

// Counts what the tap sends and releases it at once, the way a recorder that keeps up does.
struct CountSink {
    budget: Budget,
    sends: AtomicUsize,
    /// The `Request` messages among the sends.
    requests: AtomicUsize,
    /// The `Answer` and `End` messages among the sends.
    answers: AtomicUsize,
}

impl CountSink {
    fn new() -> Arc<CountSink> {
        Arc::new(CountSink {
            budget: Budget::new(TOTAL_BYTES),
            sends: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
            answers: AtomicUsize::new(0),
        })
    }
}

impl CaptureSink for CountSink {
    fn budget(&self) -> &Budget {
        &self.budget
    }

    fn send(&self, msg: CaptureMsg) {
        self.sends.fetch_add(1, Relaxed);
        match msg {
            CaptureMsg::Request { data, .. } => {
                self.requests.fetch_add(1, Relaxed);
                self.budget.release(data.len() as u64);
            }
            CaptureMsg::Answer { data, .. } => {
                self.answers.fetch_add(1, Relaxed);
                self.budget.release(data.len() as u64);
            }
            CaptureMsg::End { .. } => {
                self.answers.fetch_add(1, Relaxed);
            }
            CaptureMsg::Dropped { .. } => {}
        }
    }
}

// `lane` is the url of the zai lane's own fake upstream; `Some` turns the lane on and
// sets its key, so a lane request forwards instead of answering on the Anthropic path.
// Capture is on when `sink` is given.
async fn rig_capturing(
    anthropic: FakeUpstream,
    lane: Option<String>,
    sink: Option<Arc<CountSink>>,
) -> Rig {
    let url = anthropic.url();
    std::mem::forget(anthropic);
    rig_at(url, lane, sink).await
}

// The rig with its Anthropic upstream at `anthropic_url`.
async fn rig_at(anthropic_url: String, lane: Option<String>, sink: Option<Arc<CountSink>>) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let mut vars = vec![("HOME", root.as_str())];
    if let Some(url) = &lane {
        vars.push(("ZAI_ROUTER_URL", url.as_str()));
        vars.push(("ZAI_API_KEY", "test-key-test-key"));
    }
    let env = Env::with(&vars);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic_url.parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let lanes: Vec<String> = lane.map(|_| vec!["zai".to_string()]).unwrap_or_default();
    let router = Router::new(config, &lanes);
    if let Some(sink) = sink {
        router.capture_flag().store(true, Relaxed);
        router.set_capture_boot(1);
        router.set_capture_sink(sink);
    }
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig { rows, port, stop }
}

// The router runtime: only its worker threads are flagged, so only their allocations count.
fn runtime() -> tokio::runtime::Runtime {
    Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(|| COUNTED.with(|flag| flag.set(true)))
        .build()
        .expect("router runtime")
}

// The router on its own plain thread with a current-thread runtime: one scheduler, no
// work stealing and no blocking-pool threads, so the allocations of a request land on one
// flagged thread. A `spawn_blocking` call runs on a blocking-pool thread that is never
// flagged, so its allocations are not counted.
struct RouterThread {
    rig: Rig,
    // Whether the router thread was flagged as counted when it ran the setup.
    counted: bool,
    handle: thread::JoinHandle<()>,
}

const THREAD_WAIT: Duration = Duration::from_secs(10);

fn run_router_thread<F, Fut>(setup: F) -> RouterThread
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Rig>,
{
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        COUNTED.with(|flag| flag.set(true));
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("router runtime");
        rt.block_on(async {
            let rig = setup().await;
            let mut stopped = rig.stop.subscribe();
            let _ = sender.send((rig, COUNTED.with(Cell::get)));
            let _ = stopped.wait_for(|stop| *stop).await;
        });
    });
    let (rig, counted) = receiver
        .recv_timeout(THREAD_WAIT)
        .expect("the router thread starts");
    RouterThread {
        rig,
        counted,
        handle,
    }
}

// Sends stop and joins the router thread within `THREAD_WAIT`.
fn stop_router_thread(router: RouterThread) {
    let _ = router.rig.stop.send(true);
    let deadline = Instant::now() + THREAD_WAIT;
    while !router.handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        router.handle.is_finished(),
        "the router thread did not stop"
    );
    router.handle.join().expect("router thread");
}

// The `Connection` header line a request carries; `None` sends no such header.
type ConnectionLine = Option<&'static str>;

const CLOSE: ConnectionLine = Some("close");

fn request_head(port: u16, body: &str, connection: ConnectionLine) -> String {
    let connection = connection
        .map(|value| format!("Connection: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n{connection}\r\n{body}",
        body.len()
    )
}

// The answer is chunked: a request that does not close the socket is complete at the
// terminating chunk.
fn post(port: u16, body: &str, connection: ConnectionLine) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    stream
        .write_all(request_head(port, body, connection).as_bytes())
        .expect("write");
    let mut out = Vec::new();
    if connection == CLOSE {
        stream.read_to_end(&mut out).expect("read");
        return out;
    }
    let mut chunk = [0u8; 16 * 1024];
    while !out.ends_with(b"0\r\n\r\n") {
        match stream.read(&mut chunk).expect("read") {
            0 => break,
            count => out.extend_from_slice(&chunk[..count]),
        }
    }
    out
}

fn post_ok(port: u16, body: &str, connection: ConnectionLine) {
    let out = post(port, body, connection);
    assert!(
        out.starts_with(b"HTTP/1.1 200"),
        "answer: {}",
        String::from_utf8_lossy(&out[..out.len().min(120)])
    );
}

fn wait_rows(rows: &Collect, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut guard = rows.rows.lock().unwrap_or_else(PoisonError::into_inner);
    while guard.len() < want && Instant::now() < deadline {
        let (next, _) = rows
            .ready
            .wait_timeout(guard, Duration::from_millis(200))
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }
    assert!(
        guard.len() >= want,
        "only {} of {} rows recorded",
        guard.len(),
        want
    );
}

// One answer frame: padded so an answer of `FRAMES` frames cannot fit in one socket read
// and the doubled phase moves measurably more bytes.
fn frame(index: usize) -> String {
    let text = "x".repeat(8 * 1024);
    format!(
        "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{text}{index}\"}}}}\n\n"
    )
}

// Returns once two reads of the counter `SETTLE_GAP` apart match: the teardown of the last
// request has finished, however long it takes.
fn settle() {
    let deadline = Instant::now() + THREAD_WAIT;
    let mut last = ALLOCS.load(Relaxed);
    while Instant::now() < deadline {
        thread::sleep(SETTLE_GAP);
        let now = ALLOCS.load(Relaxed);
        if now == last {
            return;
        }
        last = now;
    }
    panic!("the allocation counter never settled");
}

// An answer cut short reads fewer bytes and so fewer allocations, and the lowest phase
// would keep it: every answer of a phase must hold all `frames` frames, the last one
// whole. The search runs on `str`, whose substring search is several times faster than a
// byte-window scan in a debug build; `data: ` cannot overlap itself, so the count is the
// same, and the answer is ASCII, so the lossy decode changes no byte.
fn post_whole(port: u16, body: &str, connection: ConnectionLine, frames: usize) {
    let out = post(port, body, connection);
    let text = String::from_utf8_lossy(&out);
    let found = text.matches("data: ").count();
    let last = format!("x{}\"", frames - 1);
    assert!(
        out.starts_with(b"HTTP/1.1 200") && found == frames && text.contains(last.as_str()),
        "answer holds {found} of {frames} frames, last marker {last}: {}",
        String::from_utf8_lossy(&out[..out.len().min(120)])
    );
}

// Runs `REQUESTS` requests whose answers hold `frames` frames each, after `recorded` rows,
// and returns the allocations of the router thread meanwhile.
fn count_phase(
    port: u16,
    rows: &Collect,
    connection: ConnectionLine,
    body: &str,
    recorded: usize,
    frames: usize,
) -> usize {
    ALLOCS.store(0, Relaxed);
    for _ in 0..REQUESTS {
        post_whole(port, body, connection, frames);
    }
    wait_rows(rows, recorded + REQUESTS);
    settle();
    ALLOCS.load(Relaxed)
}

// The lowest and the median of one arm's phase counts. The median is the upper middle one
// of an even list, so it is never below the lowest.
fn lowest_and_median(counts: &[usize]) -> (usize, usize) {
    let mut sorted = counts.to_vec();
    sorted.sort_unstable();
    (sorted[0], sorted[sorted.len() / 2])
}

// The order the arms run in during one phase of one rig: ascending when `rig + phase` is
// even, reversed when it is odd, so each arm reads first as often as the other across the
// rigs and phases of a pair.
fn arm_order(rig: usize, phase: usize, arms: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..arms).collect();
    if (rig + phase) % 2 == 1 {
        order.reverse();
    }
    order
}

// Each arm's counts of `PHASES` phases that start after `recorded` rows. A phase's cost is
// its true cost plus what the answer's socket reads add or save: the answer arrives in a
// varying number of reads, and the cost moves with them in both directions. A steady phase
// reads the same count again and again; a slow phase can read about one allocation per
// request fewer, most likely because its answers arrive in fewer, larger reads. A real
// regression of one allocation per request raises every phase, the lowest too, so the
// guard keeps its strength. The budgets assert on the lowest phase, the router's best
// case, and the median phase is the steady cost printed beside it. The floor itself can
// move by about one allocation per request for a stretch of time; the arm that reads first
// alternates by rig and phase, so such a stretch lands on every arm alike and never on one
// arm only.
fn phase_counts(
    rig: usize,
    port: u16,
    rows: &Collect,
    arms: &[ConnectionLine],
    body: &str,
    recorded: usize,
    frames: usize,
) -> Vec<Vec<usize>> {
    let mut counts = vec![Vec::with_capacity(PHASES); arms.len()];
    for phase in 0..PHASES {
        for (position, arm) in arm_order(rig, phase, arms.len()).into_iter().enumerate() {
            let before = recorded + (phase * arms.len() + position) * REQUESTS;
            counts[arm].push(count_phase(port, rows, arms[arm], body, before, frames));
        }
    }
    counts
}

// What one arm read: allocations per request at the lowest and at the median phase, and
// per answer frame at the lowest.
struct Reading {
    per_request: usize,
    median_per_request: usize,
    per_frame: usize,
}

// One line with both readings against the budget, for example
// `allocations per request: lowest 126, median 127, budget 130`.
fn reading_line(what: &str, reading: &Reading, budget: usize) -> String {
    format!(
        "allocations per {what}: lowest {}, median {}, budget {budget}",
        reading.per_request, reading.median_per_request
    )
}

// Runs the warm-ups and the two sets of phases over `model`, the arms taking turns;
// returns the reading of each arm.
fn allocation_counts(
    rig: usize,
    port: u16,
    rows: &Collect,
    arms: &[ConnectionLine],
    model: &str,
) -> Vec<Reading> {
    let body = format!(r#"{{"model":"{model}","messages":[]}}"#);
    for &connection in arms {
        for _ in 0..WARMUPS {
            post_ok(port, &body, connection);
        }
    }
    let warmed = WARMUPS * arms.len();
    wait_rows(rows, warmed);
    settle();

    let with_m = phase_counts(rig, port, rows, arms, &body, warmed, FRAMES);
    let doubled_from = warmed + PHASES * REQUESTS * arms.len();
    let with_double = phase_counts(rig, port, rows, arms, &body, doubled_from, DOUBLE_FRAMES);

    let extra_frames = REQUESTS * (DOUBLE_FRAMES - FRAMES);
    with_m
        .into_iter()
        .zip(with_double)
        .map(|(with_m, with_double)| {
            let (lowest_m, median_m) = lowest_and_median(&with_m);
            let (lowest_double, _) = lowest_and_median(&with_double);
            let per_frame = lowest_double.saturating_sub(lowest_m) / extra_frames;
            let per_request =
                |count: usize| count.saturating_sub(per_frame * REQUESTS * FRAMES) / REQUESTS;
            Reading {
                per_request: per_request(lowest_m),
                median_per_request: per_request(median_m),
                per_frame,
            }
        })
        .collect()
}

// The plan the counting fakes serve to a rig of `arms` arms: `FRAMES` frames for the
// warm-ups and the first phases, `DOUBLE_FRAMES` after.
fn frame_plan(
    singles: Vec<String>,
    doubles: Vec<String>,
    arms: usize,
) -> impl Fn(usize, usize) -> Step + Send + Sync + 'static {
    move |_, n: usize| {
        let chunks = if n <= (WARMUPS + PHASES * REQUESTS) * arms {
            singles.clone()
        } else {
            doubles.clone()
        };
        Step::sse(chunks, Duration::ZERO)
    }
}

// Runs the warm-up and the two phases over `model`; a lane request travels through the
// zai lane to a second fake upstream.
fn run_allocation_rig(connection: ConnectionLine, model: &str, lane: bool) -> Reading {
    run_allocation_rig_with(connection, model, lane, None)
}

fn run_allocation_rig_with(
    connection: ConnectionLine,
    model: &str,
    lane: bool,
    sink: Option<Arc<CountSink>>,
) -> Reading {
    run_arms(0, &[connection], model, lane, sink).remove(0)
}

// One router rig, numbered `rig` among the rigs of a reading, that measures every arm, the
// arms taking turns phase by phase.
fn run_arms(
    rig: usize,
    arms: &[ConnectionLine],
    model: &str,
    lane: bool,
    sink: Option<Arc<CountSink>>,
) -> Vec<Reading> {
    let singles = (0..FRAMES).map(frame).collect::<Vec<_>>();
    let doubles = (0..DOUBLE_FRAMES).map(frame).collect::<Vec<_>>();
    let count = arms.len();
    let router = run_router_thread(move || async move {
        let plan = frame_plan(singles.clone(), doubles.clone(), count);
        let anthropic = FakeUpstream::start(plan).await;
        let lane = if lane {
            let zai = FakeUpstream::start(frame_plan(singles, doubles, count)).await;
            let url = zai.url();
            std::mem::forget(zai);
            Some(url)
        } else {
            None
        };
        rig_capturing(anthropic, lane, sink).await
    });
    let counts = allocation_counts(rig, router.rig.port, &router.rig.rows, arms, model);
    stop_router_thread(router);
    counts
}

// The x7 request and frame tests assert on the same rig, so one reading serves both: the
// first of them to run measures it, under the serial lock, and the other reads it.
static PLAIN: OnceLock<Reading> = OnceLock::new();
static LANE: OnceLock<Reading> = OnceLock::new();

fn plain_reading() -> &'static Reading {
    PLAIN.get_or_init(|| run_allocation_rig(CLOSE, "claude-opus-5-5", false))
}

fn lane_reading() -> &'static Reading {
    LANE.get_or_init(|| run_allocation_rig(CLOSE, "glm-5.3", true))
}

#[test]
fn x7_allocations_per_request_stay_in_budget() {
    let _serial = serial();
    let reading = plain_reading();
    let line = reading_line("request", reading, BUDGET_ALLOCATIONS_PER_REQUEST);
    println!("{line}");
    println!(
        "allocations per answer frame: {} (budget {BUDGET_ALLOCATIONS_PER_FRAME})",
        reading.per_frame
    );
    assert!(
        reading.per_request <= BUDGET_ALLOCATIONS_PER_REQUEST,
        "{line}: over budget"
    );
}

#[test]
fn x7_allocations_per_lane_request_stay_in_budget() {
    let _serial = serial();
    let reading = lane_reading();
    let line = reading_line("lane request", reading, BUDGET_ALLOCATIONS_PER_LANE_REQUEST);
    println!("{line}");
    println!(
        "allocations per lane answer frame: {} (budget {BUDGET_ALLOCATIONS_PER_FRAME})",
        reading.per_frame
    );
    assert!(
        reading.per_request <= BUDGET_ALLOCATIONS_PER_LANE_REQUEST,
        "{line}: over budget"
    );
}

#[test]
// The budget is 0: frames allocate nothing today, so any per-frame allocation is over.
#[allow(clippy::absurd_extreme_comparisons)]
fn x7_allocations_per_lane_answer_frame_stay_in_budget() {
    let _serial = serial();
    let reading = lane_reading();
    println!(
        "{}",
        reading_line("lane request", reading, BUDGET_ALLOCATIONS_PER_LANE_REQUEST)
    );
    println!(
        "allocations per lane answer frame: {} (budget {BUDGET_ALLOCATIONS_PER_FRAME})",
        reading.per_frame
    );
    assert!(
        reading.per_frame <= BUDGET_ALLOCATIONS_PER_FRAME,
        "allocations per lane answer frame: {} over budget {BUDGET_ALLOCATIONS_PER_FRAME}",
        reading.per_frame
    );
}

// The cost of a rig moves in both directions with timing, so the lowest of several runs of
// the same rig is its best case, the same stretch of time for every arm, and the two-sided
// comparison gives the same verdict every run under load.
fn lowest_of(runs: usize, mut measure: impl FnMut() -> usize) -> usize {
    (0..runs)
        .map(|_| measure())
        .min()
        .expect("at least one run")
}

// The per-request readings of a request with the `header` line and of one without, each
// the lowest of `ARM_RUNS` rigs in which the two arms take turns.
fn paired_per_request(header: ConnectionLine) -> (usize, usize) {
    let runs = (0..ARM_RUNS)
        .map(|rig| {
            let counts = run_arms(rig, &[header, None], "claude-opus-5-5", false, None);
            let (with_header, none) = (counts[0].per_request, counts[1].per_request);
            println!("allocations per request with {header:?}: {with_header}, without: {none}");
            (with_header, none)
        })
        .collect::<Vec<_>>();
    let mut with_header = runs.iter().map(|run| run.0);
    let mut none = runs.iter().map(|run| run.1);
    (
        lowest_of(ARM_RUNS, || with_header.next().expect("run")),
        lowest_of(ARM_RUNS, || none.next().expect("run")),
    )
}

// The runs whose lowest reading stands for an arm; each run reads the lowest of `PHASES`
// phases, so an arm's reading is the minimum over `ARM_RUNS * PHASES` phases.
const ARM_RUNS: usize = 5;

// The smallest regression the x122 tests guard: a `Vec` plus a header name costs two or
// more allocations per request.
const CONNECTION_REGRESSION: usize = 2;

// Two minimums agree when they differ by less than the regression a test guards. What
// that promises: noise of one never fails a test; a regression of `regression` is
// caught when both minimums read their floor; a regression of `regression + 1` is
// caught while the noise on either side stays within one.
fn agrees(old_min: usize, new_min: usize, regression: usize) -> bool {
    new_min.abs_diff(old_min) < regression
}

fn assert_same_cost(with_header: usize, none: usize) {
    assert!(
        agrees(with_header, none, CONNECTION_REGRESSION),
        "with the header {with_header}, without {none}"
    );
}

#[test]
fn x122_a_keep_alive_request_allocates_as_much_as_one_without_the_header() {
    let _serial = serial();
    let (keep_alive, none) = paired_per_request(Some("keep-alive"));
    assert_same_cost(keep_alive, none);
}

#[test]
fn x122_a_connection_token_list_allocates_as_much_as_none() {
    let _serial = serial();
    let (listed, none) = paired_per_request(Some("keep-alive, x-hop"));
    assert_same_cost(listed, none);
}

#[test]
fn x169_a_one_step_noise_agrees_and_a_regression_plus_one_never_does() {
    assert!(agrees(127, 127, 2));
    assert!(agrees(127, 128, 2));
    assert!(agrees(128, 127, 2));
    assert!(!agrees(127, 129, 2));
    assert!(!agrees(127, 130, 2));
    assert!(!agrees(130, 127, 2));
    assert!(!agrees(127, 131, 2));
    assert!(!agrees(131, 127, 2));
}

#[test]
fn x202_the_arm_order_alternates_by_phase() {
    for arms in [2, 3] {
        for phase in 0..4 {
            let mut order = arm_order(0, phase, arms);
            order.sort_unstable();
            assert_eq!(order, (0..arms).collect::<Vec<_>>());
        }
        assert_ne!(arm_order(0, 0, arms)[0], arm_order(0, 1, arms)[0]);
        assert_eq!(arm_order(0, 0, arms), arm_order(0, 2, arms));
        assert_eq!(arm_order(0, 1, arms), arm_order(0, 3, arms));
    }
}

#[test]
fn x209_first_turns_are_shared_across_rigs() {
    let mut first = [0usize; 2];
    for rig in 0..ARM_RUNS {
        for phase in 0..PHASES {
            first[arm_order(rig, phase, 2)[0]] += 1;
        }
    }
    assert!(
        first[0].abs_diff(first[1]) <= 1,
        "first turns per arm: {first:?}"
    );
}

#[test]
fn x143_the_rig_counts_only_the_router_thread() {
    let _serial = serial();
    let router = run_router_thread(|| async {
        let upstream = FakeUpstream::start(|_, _| Step::sse(vec![frame(0)], Duration::ZERO)).await;
        rig_capturing(upstream, None, None).await
    });
    assert!(router.counted, "the router thread is not counted");
    assert!(!COUNTED.with(Cell::get), "the calling thread is counted");
    post_ok(
        router.rig.port,
        r#"{"model":"claude-opus-5-5","messages":[]}"#,
        CLOSE,
    );
    stop_router_thread(router);
}

#[test]
fn x137_the_lowest_of_three_ignores_a_noisy_run() {
    let mut noisy = [131, 129, 129].into_iter();
    let mut spiky = [129, 131, 140].into_iter();
    assert_eq!(lowest_of(3, || noisy.next().expect("run")), 129);
    assert_eq!(lowest_of(3, || spiky.next().expect("run")), 129);
}

#[test]
#[should_panic(expected = "with the header")]
fn x137_the_guard_still_catches_two_added_allocations() {
    assert_same_cost(lowest_of(3, || 131), lowest_of(3, || 129));
}

#[test]
// The budget is 0: frames allocate nothing today, so any per-frame allocation is over.
#[allow(clippy::absurd_extreme_comparisons)]
fn x7_allocations_per_answer_frame_stay_in_budget() {
    let _serial = serial();
    let reading = plain_reading();
    println!(
        "{}",
        reading_line("request", reading, BUDGET_ALLOCATIONS_PER_REQUEST)
    );
    println!(
        "allocations per answer frame: {} (budget {BUDGET_ALLOCATIONS_PER_FRAME})",
        reading.per_frame
    );
    assert!(
        reading.per_frame <= BUDGET_ALLOCATIONS_PER_FRAME,
        "allocations per answer frame: {} over budget {BUDGET_ALLOCATIONS_PER_FRAME}",
        reading.per_frame
    );
}

#[test]
fn x7_alive_tasks_per_request_stay_in_budget() {
    let _serial = serial();
    let per_request = held_tasks_per_request(None);
    println!("alive tasks per held request: {per_request} (budget {BUDGET_TASKS_PER_REQUEST})");
    assert!(
        per_request <= BUDGET_TASKS_PER_REQUEST,
        "alive tasks per request: {per_request} over budget {BUDGET_TASKS_PER_REQUEST}"
    );
}

// Holds `HELD` streamed answers open at once and returns the long-lived tasks each keeps.
fn held_tasks_per_request(sink: Option<Arc<CountSink>>) -> usize {
    let rt = runtime();
    let handle = Handle::clone(rt.handle());
    let rig = rt.block_on(async {
        let upstream = FakeUpstream::start(|_, _| Step::sse_head_then_silence()).await;
        rig_capturing(upstream, None, sink).await
    });

    let alive = || handle.metrics().num_alive_tasks();
    let before = alive();

    // Hold HELD streamed answers open at once: each client has the answer head and the
    // upstream never sends a frame.
    let body = r#"{"model":"claude-opus-5-5","messages":[]}"#;
    let mut held = Vec::new();
    for _ in 0..HELD {
        let mut stream = TcpStream::connect(("127.0.0.1", rig.port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("read timeout");
        stream
            .write_all(request_head(rig.port, body, CLOSE).as_bytes())
            .expect("write");
        held.push(stream);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut heads = [false; HELD];
    let mut done = [false; HELD];
    let mut received: [Vec<u8>; HELD] = std::array::from_fn(|_| Vec::new());
    while done.iter().any(|finished| !finished) && Instant::now() < deadline {
        for (i, stream) in held.iter_mut().enumerate() {
            if done[i] {
                continue;
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => done[i] = true,
                Ok(count) => {
                    received[i].extend_from_slice(&chunk[..count]);
                    if received[i].windows(4).any(|window| window == b"\r\n\r\n") {
                        heads[i] = true;
                        done[i] = true;
                    }
                }
                Err(_) => {}
            }
        }
    }
    assert!(
        heads.iter().all(|sent| *sent),
        "{} of {} held answers sent a head; first: {}",
        heads.iter().filter(|sent| **sent).count(),
        HELD,
        String::from_utf8_lossy(&received[0][..received[0].len().min(120)])
    );

    // Every held request's tasks are alive once the count stops growing.
    let mut last = alive();
    let mut stable = 0;
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(50));
        let now = alive();
        if now == last {
            stable += 1;
            if stable >= 3 {
                break;
            }
        } else {
            stable = 0;
            last = now;
        }
    }
    let during = last;
    let per_request = during.saturating_sub(before).div_ceil(HELD);
    drop(held);
    let _ = rig.stop.send(true);
    rt.shutdown_timeout(Duration::from_secs(3));
    per_request
}

// Caps the allocations capture adds to one request: the tap takes the budget, clones the body
// (a reference count) and sends one message. Measured as the difference between a capture-on
// run and the capture-off budget above.
const BUDGET_ALLOCATIONS_PER_CAPTURED_REQUEST: usize = 0;

// What the capture-on rigs read: the held run's long-lived tasks per request and its
// request sends, then the allocation rig's reading and its request and answer sends.
struct CapturedReading {
    held_tasks: usize,
    held_request_sends: usize,
    reading: Reading,
    request_sends: usize,
    answer_sends: usize,
}

// The x103 and x104 tests assert on the same two capture-on rigs, so one reading serves
// both: the first of them to run measures it, under the serial lock.
static CAPTURED: OnceLock<CapturedReading> = OnceLock::new();

fn captured_reading() -> &'static CapturedReading {
    CAPTURED.get_or_init(|| {
        let sink = CountSink::new();
        let held_tasks = held_tasks_per_request(Some(sink.clone()));
        let counting = CountSink::new();
        let reading =
            run_allocation_rig_with(CLOSE, "claude-opus-5-5", false, Some(counting.clone()));
        CapturedReading {
            held_tasks,
            held_request_sends: sink.requests.load(Relaxed),
            reading,
            request_sends: counting.requests.load(Relaxed),
            answer_sends: counting.answers.load(Relaxed),
        }
    })
}

#[test]
fn x103_capture_on_adds_no_task_and_one_send_per_frame() {
    let _serial = serial();
    let captured = captured_reading();
    let per_request = captured.held_tasks;
    println!("alive tasks per captured request: {per_request} (budget {BUDGET_TASKS_PER_REQUEST})");
    assert!(per_request <= BUDGET_TASKS_PER_REQUEST);
    assert_eq!(
        captured.held_request_sends, HELD,
        "a one-frame body is one send"
    );

    let reading = &captured.reading;
    // The answer tap's box is part of a captured request too, so its budget counts here.
    let budget = BUDGET_ALLOCATIONS_PER_REQUEST
        + BUDGET_ALLOCATIONS_PER_CAPTURED_REQUEST
        + BUDGET_ALLOCATIONS_PER_CAPTURED_ANSWER;
    let line = reading_line("captured request", reading, budget);
    println!("{line}");
    assert!(reading.per_request <= budget, "{line}: over budget");
    assert_eq!(
        captured.request_sends,
        1 + 2 * PHASES * REQUESTS,
        "one request send per request"
    );
}

// Caps the allocations the answer tap adds to one captured request, on top of the request
// tap's: the tap itself is one box, and every frame is a reference-count clone sent to the
// sink. Measured +1 over capture off (the tap's box; three runs: 1, 1, 1), plus 10%, rounded
// up. Capture off adds none.
const BUDGET_ALLOCATIONS_PER_CAPTURED_ANSWER: usize = 2;

#[test]
// The frame budget is 0: a captured frame allocates nothing, so any allocation is over.
#[allow(clippy::absurd_extreme_comparisons)]
fn x104_capture_on_adds_no_task_per_answer() {
    let _serial = serial();
    let captured = captured_reading();
    let per_request = captured.held_tasks;
    println!("alive tasks per captured answer: {per_request} (budget {BUDGET_TASKS_PER_REQUEST})");
    assert!(per_request <= BUDGET_TASKS_PER_REQUEST);

    let reading = &captured.reading;
    let budget = BUDGET_ALLOCATIONS_PER_REQUEST
        + BUDGET_ALLOCATIONS_PER_CAPTURED_REQUEST
        + BUDGET_ALLOCATIONS_PER_CAPTURED_ANSWER;
    let line = reading_line("captured answer", reading, budget);
    println!("{line}");
    println!(
        "allocations per captured answer frame: {} (budget {BUDGET_ALLOCATIONS_PER_FRAME})",
        reading.per_frame
    );
    assert!(reading.per_request <= budget, "{line}: over budget");
    assert!(reading.per_frame <= BUDGET_ALLOCATIONS_PER_FRAME);
    assert!(
        captured.answer_sends >= 2 * REQUESTS,
        "every answer sends frames and one End"
    );
}

// X148: where an answer's read allocations come from. One answer of `FRAMES` frames is
// delivered three ways, each with and without `content-encoding: gzip` (the Anthropic path
// skips the usage tracker for a compressed answer), and the counter splits by size: the
// big bucket holds read buffers, the 40 B bucket the `Shared` boxes of split buffers.
//
// `FakeUpstream`'s `Step::sse` takes no headers, so a local fake serves these answers. It
// writes the way `Step::sse` and `Step::raw` do: one unbuffered write of the head, then per
// frame the size line, the frame and its line end, each its own write, with the gap after.

#[derive(Clone, Copy)]
enum Delivery {
    // Every frame its own chunk, written back to back.
    Burst,
    // Every frame its own chunk, `SPACED_GAP` after each.
    Spaced,
    // The whole answer as one write, with a `content-length`.
    OneWrite,
}

const SPACED_GAP: Duration = Duration::from_millis(1);

#[derive(Clone, Copy)]
struct AnswerPlan {
    name: &'static str,
    delivery: Delivery,
    gzip: bool,
}

const ANSWER_PLANS: [AnswerPlan; 6] = [
    AnswerPlan {
        name: "burst",
        delivery: Delivery::Burst,
        gzip: false,
    },
    AnswerPlan {
        name: "spaced",
        delivery: Delivery::Spaced,
        gzip: false,
    },
    AnswerPlan {
        name: "one-write",
        delivery: Delivery::OneWrite,
        gzip: false,
    },
    AnswerPlan {
        name: "burst gzip",
        delivery: Delivery::Burst,
        gzip: true,
    },
    AnswerPlan {
        name: "spaced gzip",
        delivery: Delivery::Spaced,
        gzip: true,
    },
    AnswerPlan {
        name: "one-write gzip",
        delivery: Delivery::OneWrite,
        gzip: true,
    },
];

// Reads one request head and its `content-length` body off `stream`; false at the end of
// the connection.
fn read_request(stream: &mut TcpStream, pending: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 16 * 1024];
    let head_end = loop {
        if let Some(at) = pending.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return false,
            Ok(count) => pending.extend_from_slice(&chunk[..count]),
        }
    };
    let head = String::from_utf8_lossy(&pending[..head_end]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while pending.len() < head_end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return false,
            Ok(count) => pending.extend_from_slice(&chunk[..count]),
        }
    }
    pending.drain(..head_end + length);
    true
}

fn write_answer(stream: &mut TcpStream, plan: AnswerPlan, frames: &[String]) -> io::Result<()> {
    let gzip = if plan.gzip {
        "content-encoding: gzip\r\n"
    } else {
        ""
    };
    let head = |framing: String| {
        format!("HTTP/1.1 200 X\r\ncontent-type: text/event-stream\r\n{gzip}{framing}\r\n")
    };
    let gap = match plan.delivery {
        Delivery::OneWrite => {
            let body = frames.concat();
            stream.write_all(head(format!("content-length: {}\r\n", body.len())).as_bytes())?;
            stream.flush()?;
            stream.write_all(body.as_bytes())?;
            return stream.flush();
        }
        Delivery::Burst => Duration::ZERO,
        Delivery::Spaced => SPACED_GAP,
    };
    stream.write_all(head("transfer-encoding: chunked\r\n".to_string()).as_bytes())?;
    stream.flush()?;
    for frame in frames {
        stream.write_all(format!("{:x}\r\n", frame.len()).as_bytes())?;
        stream.write_all(frame.as_bytes())?;
        stream.write_all(b"\r\n")?;
        stream.flush()?;
        thread::sleep(gap);
    }
    stream.write_all(b"0\r\n\r\n")?;
    stream.flush()
}

// Serves `plan` on every request of every connection, on plain threads that are never
// counted; returns its url. The connection threads end with their connections; the accept
// thread lives until the process ends.
fn start_answer_fake(plan: AnswerPlan) -> String {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind fake");
    let port = listener.local_addr().expect("fake addr").port();
    let frames: Arc<Vec<String>> = Arc::new((0..FRAMES).map(frame).collect());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let frames = frames.clone();
            thread::spawn(move || {
                let mut pending = Vec::new();
                while read_request(&mut stream, &mut pending) {
                    if write_answer(&mut stream, plan, &frames).is_err() {
                        return;
                    }
                }
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

// What one request allocated on the router thread, as averages over `REQUESTS`.
struct ReadCounts {
    all: f64,
    big: f64,
    shared: f64,
}

// Runs the warm-up and `REQUESTS` requests whose answers follow `plan`; returns the
// allocations per request.
fn read_counts(plan: AnswerPlan) -> ReadCounts {
    let url = start_answer_fake(plan);
    let router = run_router_thread(move || rig_at(url, None, None));
    let port = router.rig.port;
    let rows = router.rig.rows.clone();
    let body = r#"{"model":"claude-opus-5-5","messages":[]}"#;
    post_whole(port, body, CLOSE, FRAMES);
    wait_rows(&rows, WARMUPS);
    settle();
    ALLOCS.store(0, Relaxed);
    BIG.store(0, Relaxed);
    SHARED.store(0, Relaxed);
    for _ in 0..REQUESTS {
        post_whole(port, body, CLOSE, FRAMES);
    }
    wait_rows(&rows, WARMUPS + REQUESTS);
    settle();
    let per_request = |count: &AtomicUsize| count.load(Relaxed) as f64 / REQUESTS as f64;
    let counts = ReadCounts {
        all: per_request(&ALLOCS),
        big: per_request(&BIG),
        shared: per_request(&SHARED),
    };
    stop_router_thread(router);
    println!(
        "x148 {}: all {:.1} big {:.1} shared {:.1}",
        plan.name, counts.all, counts.big, counts.shared
    );
    counts
}

// Both x148 tests assert on the same six rigs, so one set of counts serves both: the first
// of them to run measures it, under the serial lock.
static READ_COUNTS: OnceLock<Vec<(AnswerPlan, ReadCounts)>> = OnceLock::new();

fn all_read_counts() -> &'static [(AnswerPlan, ReadCounts)] {
    READ_COUNTS.get_or_init(|| {
        ANSWER_PLANS
            .iter()
            .map(|plan| (*plan, read_counts(*plan)))
            .collect()
    })
}

fn big_of(counts: &[(AnswerPlan, ReadCounts)], name: &str) -> f64 {
    counts
        .iter()
        .find(|(plan, _)| plan.name == name)
        .map(|(_, counts)| counts.big)
        .expect("plan measured")
}

// A read of a frame that cannot reuse hyper's buffer costs a fresh buffer and a `Shared`
// box, so an answer that arrives in one read per frame costs more than a burst that packs
// many frames into each read.
#[test]
fn x148_spaced_reads_cost_more_big_buffers_than_burst_reads() {
    let _serial = serial();
    let counts = all_read_counts();
    let burst = big_of(counts, "burst");
    let spaced = big_of(counts, "spaced");
    assert!(
        spaced > burst,
        "big allocations per request: burst {burst:.1}, spaced {spaced:.1}"
    );
}

#[test]
fn x148_the_big_bucket_counts_the_server_buffers() {
    let _serial = serial();
    for (plan, counts) in all_read_counts().iter() {
        assert!(
            counts.big >= 2.0,
            "big allocations per request of {}: {:.1}",
            plan.name,
            counts.big
        );
    }
}

#[test]
fn x199_the_median_phase_is_never_below_the_lowest() {
    assert_eq!(
        lowest_and_median(&[6450, 6399, 6450, 6420, 6450]),
        (6399, 6450)
    );
    assert_eq!(lowest_and_median(&[7, 7, 7]), (7, 7));
    assert_eq!(lowest_and_median(&[9]), (9, 9));
    assert_eq!(lowest_and_median(&[10, 30, 20, 40]), (10, 30));
    for counts in [vec![5, 1, 9, 3, 7], vec![2, 2, 8], vec![100, 99, 98, 97]] {
        let (lowest, median) = lowest_and_median(&counts);
        assert!(
            median >= lowest,
            "{counts:?}: lowest {lowest}, median {median}"
        );
    }
}
