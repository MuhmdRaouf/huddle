//! X176: at most four history computations run at once where the dashboard answers history.
//!
//! The project totals read the machine's worktrees inside the computation, so the `sessions`
//! input is the hook that counts the computations running, and a gate in it holds them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http_body_util::BodyExt;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_dashboard::live_view::SessionsReading;
use huddle_history::{History, Row, ScanBudget};
use huddle_router::live::LiveState;
use hyper::StatusCode;
use serde_json::Value;
use tokio::sync::Barrier;

const DAY: u64 = 86_400_000;
const ROWS: u64 = 55_000;
const CALLS: usize = 10;
const WAIT: Duration = Duration::from_secs(10);

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let grown = unsafe { System.realloc(ptr, layout, new_size) };
        if !grown.is_null() {
            let now = if new_size >= layout.size() {
                CURRENT.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                    - layout.size()
            } else {
                CURRENT.fetch_sub(layout.size() - new_size, Ordering::Relaxed)
                    - (layout.size() - new_size)
            };
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        grown
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The tests share the counting allocator, so they run one at a time.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn seed(db: &Path, now: u64) {
    let rows: Vec<Row> = (0..ROWS)
        .map(|i| Row {
            at_ms: now - 90 * DAY + i * (90 * DAY / ROWS) + DAY / 2,
            model: format!("model-{}", i % 12),
            lane: "zai".into(),
            status: 200,
            dur_ms: 100,
            session: Some(format!("session-{}", i % 3_000)),
            project: Some(format!("project-{}", i % 40)),
            tokens_in: Some(1000 + i % 500),
            tokens_out: Some(200 + i % 300),
            ..Row::default()
        })
        .collect();
    History::open(db)
        .expect("open")
        .insert(&rows)
        .expect("insert");
}

/// Holds the computations that enter it until `release` is called, and again after `close`.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let until = Instant::now() + WAIT;
        while !*open {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            open = self
                .changed
                .wait_timeout(open, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    fn close(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

/// The computations running now, and the most there were at once.
#[derive(Default)]
struct Running {
    now: AtomicUsize,
    most: AtomicUsize,
    entered: AtomicUsize,
}

struct Rig {
    dashboard: Arc<Dashboard>,
    running: Arc<Running>,
    gate: Arc<Gate>,
    _home: huddle_testkit::temp_home::TempHome,
}

/// A dashboard over a 90-day database. A computation enters `sessions`, waits at the gate when
/// `hold` is set (else `linger`), and leaves.
fn rig(hold: bool, linger: Duration) -> Rig {
    let home = huddle_testkit::temp_home::TempHome::new();
    let db = home.root().join("huddle.db");
    seed(&db, now_ms());
    let running = Arc::new(Running::default());
    let gate = Arc::new(Gate::default());
    let reading = Arc::new(SessionsReading {
        sessions: Vec::new(),
        worktrees: Vec::new(),
    });
    let inputs = DashboardInputs {
        history: {
            let budget = ScanBudget::new();
            Arc::new(move || History::open_read(&db, &budget).ok())
        },
        sessions: {
            let (running, gate) = (Arc::clone(&running), Arc::clone(&gate));
            Arc::new(move || {
                let now = running.now.fetch_add(1, Ordering::SeqCst) + 1;
                running.most.fetch_max(now, Ordering::SeqCst);
                running.entered.fetch_add(1, Ordering::SeqCst);
                if hold {
                    gate.pass();
                } else {
                    std::thread::sleep(linger);
                }
                running.now.fetch_sub(1, Ordering::SeqCst);
                Arc::clone(&reading)
            })
        },
        ..DashboardInputs::default()
    };
    let dashboard = Dashboard::new(Arc::new(LiveState::new(0)), inputs, Arc::new(Vec::new));
    Rig {
        dashboard: Arc::new(dashboard),
        running,
        gate,
        _home: home,
    }
}

/// A 90-day project-totals question; each `n` is a different query string.
fn query(n: usize) -> String {
    format!("view=totals&by=project&range=90d&tz_offset_min={n}")
}

async fn ask(dashboard: &Dashboard, n: usize) -> (StatusCode, Value) {
    let response = dashboard.history_answer(&query(n)).await;
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .map(|body| body.to_bytes())
        .unwrap_or_default();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x176_ten_history_calls_released_together_stay_under_the_limit() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let rig = rig(false, Duration::from_millis(150));
    let start = Arc::new(Barrier::new(CALLS));
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let calls: Vec<_> = (0..CALLS)
        .map(|n| {
            let (dashboard, start) = (Arc::clone(&rig.dashboard), Arc::clone(&start));
            tokio::spawn(async move {
                start.wait().await;
                let asked = Instant::now();
                (ask(&dashboard, n).await, asked.elapsed())
            })
        })
        .collect();
    let mut waits = Vec::new();
    for call in calls {
        let ((status, answer), took) = tokio::time::timeout(WAIT, call)
            .await
            .expect("the call ends in time")
            .expect("the call runs");
        waits.push(took);
        assert_eq!(status, StatusCode::OK);
        assert!(
            answer["totals"].as_array().is_some_and(|t| t.len() == 40),
            "every call gets the 40 projects: {answer}"
        );
    }
    let held = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    waits.sort();
    println!("ten calls held {held} bytes in Rust at their peak");
    println!("ten calls took {waits:?}");
    assert_eq!(rig.running.entered.load(Ordering::SeqCst), CALLS);
    let most = rig.running.most.load(Ordering::SeqCst);
    assert!(most <= 4, "{most} computations ran at once");
}

/// Waits until `count` computations have entered, at most 10 s.
async fn until_entered(rig: &Rig, count: usize) {
    let until = Instant::now() + WAIT;
    while rig.running.entered.load(Ordering::SeqCst) < count {
        assert!(
            Instant::now() < until,
            "fewer than {count} computations began"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until no computation is counted as running, at most 10 s.
async fn until_idle(rig: &Rig) {
    let until = Instant::now() + WAIT;
    while rig.running.now.load(Ordering::SeqCst) != 0 {
        assert!(
            Instant::now() < until,
            "computations still counted as running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x176_a_fifth_call_waits_and_is_answered() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let rig = rig(true, Duration::ZERO);
    let held: Vec<_> = (0..4)
        .map(|n| {
            let dashboard = Arc::clone(&rig.dashboard);
            tokio::spawn(async move { ask(&dashboard, n).await })
        })
        .collect();
    until_entered(&rig, 4).await;
    let dashboard = Arc::clone(&rig.dashboard);
    let fifth = tokio::spawn(async move { ask(&dashboard, 4).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.running.entered.load(Ordering::SeqCst), 4);
    assert!(!fifth.is_finished(), "the fifth waits for a permit");
    rig.gate.release();
    for call in held {
        let (status, _) = tokio::time::timeout(WAIT, call)
            .await
            .expect("a held call ends")
            .expect("runs");
        assert_eq!(status, StatusCode::OK);
    }
    let (status, answer) = tokio::time::timeout(WAIT, fifth)
        .await
        .expect("the fifth ends in time")
        .expect("runs");
    assert_eq!(status, StatusCode::OK);
    assert!(answer["totals"].is_array());
    assert_eq!(rig.running.entered.load(Ordering::SeqCst), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x179_a_cancelled_call_frees_its_permit() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let rig = rig(true, Duration::ZERO);
    let held: Vec<_> = (0..4)
        .map(|n| {
            let dashboard = Arc::clone(&rig.dashboard);
            tokio::spawn(async move { ask(&dashboard, n).await })
        })
        .collect();
    until_entered(&rig, 4).await;
    let dashboard = Arc::clone(&rig.dashboard);
    let fifth = tokio::spawn(async move { ask(&dashboard, 4).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    fifth.abort();
    rig.gate.release();
    for call in held {
        tokio::time::timeout(WAIT, call)
            .await
            .expect("a held call ends")
            .expect("runs");
    }
    // The aborted call's closure still runs once a permit frees: let it enter and leave before
    // the gate holds again.
    until_entered(&rig, 5).await;
    until_idle(&rig).await;
    // Four more, held at the gate, need every permit at once; one leaked permit leaves three.
    rig.gate.close();
    let more: Vec<_> = (10..14)
        .map(|n| {
            let dashboard = Arc::clone(&rig.dashboard);
            tokio::spawn(async move { ask(&dashboard, n).await })
        })
        .collect();
    until_entered(&rig, 9).await;
    rig.gate.release();
    for call in more {
        let (status, _) = tokio::time::timeout(WAIT, call)
            .await
            .expect("a later call ends in time")
            .expect("runs");
        assert_eq!(status, StatusCode::OK);
    }
    until_idle(&rig).await;
    assert_eq!(rig.running.entered.load(Ordering::SeqCst), 9);
}

/// Ten heavy 90-day session-totals asks released together, no injected delay: prints how long
/// each waited. The first four compute at once; the rest wait for a permit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn x176_ten_real_heavy_calls_are_all_answered() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let rig = rig(false, Duration::ZERO);
    let start = Arc::new(Barrier::new(CALLS));
    let calls: Vec<_> = (0..CALLS)
        .map(|n| {
            let (dashboard, start) = (Arc::clone(&rig.dashboard), Arc::clone(&start));
            tokio::spawn(async move {
                start.wait().await;
                let asked = Instant::now();
                let response = dashboard
                    .history_answer(&format!(
                        "view=totals&by=session&range=90d&tz_offset_min={n}"
                    ))
                    .await;
                (response.status(), asked.elapsed())
            })
        })
        .collect();
    let mut waits = Vec::new();
    for call in calls {
        let (status, took) = tokio::time::timeout(WAIT, call)
            .await
            .expect("the call ends in time")
            .expect("the call runs");
        assert_eq!(status, StatusCode::OK);
        waits.push(took);
    }
    waits.sort();
    println!("heavy ten took {waits:?}");
}
