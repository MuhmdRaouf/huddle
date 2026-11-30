//! L26: 90-day history calls keep the memory they hold flat.
//!
//! The tests count the bytes the calls hold, not the resident size: glibc gives each thread its
//! own malloc arena, so the resident size of fresh threads grows by the arenas, not by what the
//! code keeps. They share the counters, so they run one at a time.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard, PoisonError};
use std::thread;

use common::{DAY, db_path, row};
use huddle_history::{GroupBy, History, Range, Row, ScanBudget};
use huddle_testkit::temp_home::TempHome;

const NOW: u64 = 1_800_000_000_000;
const ROWS: u64 = 55_000;
const CALLS: usize = 10;
/// The most history reads the dashboard runs at once: `MAX_COMPUTING` in
/// `huddle-dashboard`'s `history_cache.rs`.
const CONCURRENT: usize = 4;
const LIMIT: usize = 30 << 20;
const ONE_CALL_LIMIT: usize = 6 << 20;

/// The tests read shared counters, so each holds this while it measures.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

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

/// The bytes SQLite holds now. SQLite allocates through its own malloc, outside the counting
/// allocator.
fn sqlite_used() -> usize {
    usize::try_from(unsafe { rusqlite::ffi::sqlite3_memory_used() }).unwrap_or(0)
}

/// The most bytes SQLite has held since the last reset; `reset` starts a new window.
fn sqlite_peak(reset: bool) -> usize {
    usize::try_from(unsafe { rusqlite::ffi::sqlite3_memory_highwater(i32::from(reset)) })
        .unwrap_or(0)
}

fn generated(i: u64) -> Row {
    let mut r = row(
        NOW - 90 * DAY + i * (90 * DAY / ROWS),
        &format!("model-{}", i % 12),
    );
    r.session = Some(format!("session-{}", i % 3_000));
    r.project = Some(format!("project-{}", i % 40));
    r.tokens_in = Some(1000 + i % 500);
    r.tokens_out = Some(200 + i % 300);
    r
}

/// A database of 90 days of rows, and the range that covers them.
fn seeded() -> (TempHome, std::path::PathBuf, Range) {
    let home = TempHome::new();
    let path = db_path(&home);
    {
        let mut history = History::open(&path).expect("open");
        let rows: Vec<Row> = (0..ROWS).map(generated).collect();
        history.insert(&rows).expect("insert");
    }
    let range = Range {
        from_ms: NOW - 90 * DAY,
        to_ms: NOW + 1,
    };
    let warm = History::open_read(&path, &ScanBudget::new()).expect("open read");
    warm.totals(range, GroupBy::Session).expect("totals");
    drop(warm);
    (home, path, range)
}

/// The bytes one 90-day dashboard call holds at its peak: its Rust heap and SQLite's.
fn one_call(path: &std::path::Path, range: Range) -> usize {
    let rust_base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(rust_base, Ordering::Relaxed);
    let sqlite_base = sqlite_used();
    sqlite_peak(true);
    let reader = History::open_read(path, &ScanBudget::new()).expect("open read");
    reader.totals(range, GroupBy::Session).expect("totals");
    reader.buckets(range, DAY, None, None).expect("buckets");
    drop(reader);
    let rust = PEAK.load(Ordering::Relaxed).saturating_sub(rust_base);
    let sqlite = sqlite_peak(false).saturating_sub(sqlite_base);
    rust + sqlite
}

#[test]
fn l26_ten_90_day_calls_in_a_row_stay_flat() {
    let _alone = one_at_a_time();
    let (_home, path, range) = seeded();
    let rust_base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(rust_base, Ordering::Relaxed);
    let sqlite_base = sqlite_used();
    sqlite_peak(true);
    for _ in 0..CALLS {
        let reader = History::open_read(&path, &ScanBudget::new()).expect("open read");
        reader.totals(range, GroupBy::Session).expect("totals");
        reader.buckets(range, DAY, None, None).expect("buckets");
    }
    let rust = PEAK.load(Ordering::Relaxed).saturating_sub(rust_base);
    let sqlite = sqlite_peak(false).saturating_sub(sqlite_base);
    let grew = rust + sqlite;
    println!(
        "ten calls in a row held {rust} bytes in Rust and {sqlite} bytes in SQLite at their peak"
    );
    assert!(
        grew < LIMIT,
        "ten calls in a row grew held memory by {grew} bytes ({rust} Rust, {sqlite} SQLite)"
    );
}

#[test]
fn l26_one_90_day_call_stays_under_six_mib() {
    let _alone = one_at_a_time();
    let (_home, path, range) = seeded();
    let held = one_call(&path, range);
    println!("one call held {held} bytes at its peak");
    assert!(held < ONE_CALL_LIMIT, "one call held {held} bytes");
}

/// Four of the heavy 90-day calls (session totals and day buckets) released together hold less
/// than 30 MiB, Rust heap and SQLite together. Four is `MAX_COMPUTING`, the most history reads
/// the dashboard computes at once (`huddle-dashboard`'s `history_cache.rs`), so this is the
/// bound a dashboard under load holds; the dashboard's own test proves it never runs more.
#[test]
fn x176_four_heavy_90_day_calls_at_once_stay_under_30_mib() {
    let _alone = one_at_a_time();
    let (_home, path, range) = seeded();
    let rust_base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(rust_base, Ordering::Relaxed);
    let sqlite_base = sqlite_used();
    sqlite_peak(true);
    let start = Barrier::new(CONCURRENT);
    let budget = ScanBudget::new();
    thread::scope(|scope| {
        let calls: Vec<_> = (0..CONCURRENT)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    let reader = History::open_read(&path, &budget).expect("open read");
                    reader.totals(range, GroupBy::Session).expect("totals");
                    reader.buckets(range, DAY, None, None).expect("buckets");
                })
            })
            .collect();
        for call in calls {
            call.join().expect("call");
        }
    });
    let rust = PEAK.load(Ordering::Relaxed).saturating_sub(rust_base);
    let sqlite = sqlite_peak(false).saturating_sub(sqlite_base);
    let grew = rust + sqlite;
    println!(
        "four calls at once held {rust} bytes in Rust and {sqlite} bytes in SQLite at their peak"
    );
    assert!(
        grew < LIMIT,
        "four calls at once grew held memory by {grew} bytes ({rust} Rust, {sqlite} SQLite)"
    );
}

/// A 90-day call answers the totals and day buckets a straight sum of the rows gives.
#[test]
fn l26_a_90_day_call_answers_the_straight_sums_of_its_rows() {
    const SMALL: u64 = 2_000;
    let _alone = one_at_a_time();
    let home = TempHome::new();
    let path = db_path(&home);
    let rows: Vec<Row> = (0..SMALL)
        .map(|i| {
            let mut r = row(
                NOW - 90 * DAY + i * (90 * DAY / SMALL),
                &format!("model-{}", i % 12),
            );
            r.session = Some(format!("session-{}", i % 300));
            r.tokens_in = Some(1000 + i % 500);
            r.tokens_out = Some(200 + i % 300);
            r
        })
        .collect();
    History::open(&path)
        .expect("open")
        .insert(&rows)
        .expect("insert");
    let range = Range {
        from_ms: NOW - 90 * DAY,
        to_ms: NOW + 1,
    };

    let mut sessions: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    let mut days: BTreeMap<(u64, String), (u64, u64, u64)> = BTreeMap::new();
    for r in &rows {
        let (tok_in, tok_out) = (r.tokens_in.unwrap_or(0), r.tokens_out.unwrap_or(0));
        for sums in [
            sessions
                .entry(r.session.clone().unwrap_or_default())
                .or_default(),
            days.entry((r.at_ms - r.at_ms % DAY, r.model.clone()))
                .or_default(),
        ] {
            sums.0 += 1;
            sums.1 += tok_in;
            sums.2 += tok_out;
        }
    }

    let reader = History::open_read(&path, &ScanBudget::new()).expect("open read");
    let totals: BTreeMap<String, (u64, u64, u64)> = reader
        .totals(range, GroupBy::Session)
        .expect("totals")
        .into_iter()
        .map(|t| (t.key, (t.n, t.tok_in, t.tok_out)))
        .collect();
    assert_eq!(totals, sessions, "session totals");
    let buckets: BTreeMap<(u64, String), (u64, u64, u64)> = reader
        .buckets(range, DAY, None, None)
        .expect("buckets")
        .into_iter()
        .map(|b| ((b.start_ms, b.model), (b.n, b.tok_in, b.tok_out)))
        .collect();
    assert_eq!(buckets, days, "day buckets");
}
