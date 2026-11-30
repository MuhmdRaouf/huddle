//! X193: a search page holds memory in proportion to its limit, never to its offset.
//!
//! Same counters as `l26_flat_memory.rs`; the tests share them, so they run one at a time.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use common::{all, db_path, page, row};
use huddle_history::{Filter, History, Row, ScanBudget};
use huddle_testkit::temp_home::TempHome;

const NOW: u64 = 1_800_000_000_000;
const ROWS: u64 = 20_000;
const LIMIT: u64 = 500;
const RUNS: usize = 10;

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

/// Rows spread over a few timestamps, so the id tie-break decides the order.
fn generated(i: u64) -> Row {
    let mut r = row(NOW - (i / 7) * 1000, &format!("model-{}", i % 12));
    r.session = Some(format!("session-{}", i % 3_000));
    r.project = Some(format!("project-{}", i % 40));
    r
}

fn seeded(rows: u64) -> (TempHome, std::path::PathBuf) {
    let home = TempHome::new();
    let path = db_path(&home);
    let mut history = History::open(&path).expect("open");
    let all_rows: Vec<Row> = (0..rows).map(generated).collect();
    history.insert(&all_rows).expect("insert");
    (home, path)
}

/// The bytes one search at `offset` holds at its peak: Rust heap and SQLite together.
fn peak_at(path: &std::path::Path, offset: u64) -> usize {
    let rust_base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(rust_base, Ordering::Relaxed);
    let sqlite_base = sqlite_used();
    sqlite_peak(true);
    let reader = History::open_read(path, &ScanBudget::new()).expect("open read");
    let found = reader
        .search(Filter::new(all()), page(LIMIT, offset))
        .expect("search");
    assert!(!found.rows.is_empty());
    drop(found);
    drop(reader);
    let rust = PEAK.load(Ordering::Relaxed).saturating_sub(rust_base);
    let sqlite = sqlite_peak(false).saturating_sub(sqlite_base);
    rust + sqlite
}

fn median(mut v: Vec<usize>) -> usize {
    v.sort_unstable();
    v[v.len() / 2]
}

#[test]
fn x193_a_deep_page_holds_no_more_than_the_first() {
    let _alone = one_at_a_time();
    let (_home, path) = seeded(ROWS);
    peak_at(&path, 0);
    let mut report = Vec::new();
    let mut peaks = Vec::new();
    for offset in [0, 5_000, 19_500] {
        let runs: Vec<usize> = (0..RUNS).map(|_| peak_at(&path, offset)).collect();
        report.push(format!("offset {offset}: {runs:?}"));
        peaks.push(median(runs));
    }
    println!(
        "X193 peak bytes, limit {LIMIT}, {ROWS} rows:\n{}",
        report.join("\n")
    );
    let ratio = peaks[2] as f64 / peaks[0] as f64;
    println!("X193 ratio deep/first: {ratio:.2}");
    assert!(
        peaks[2] * 2 <= peaks[0] * 3,
        "deep page held {} bytes, first page {} bytes (ratio {ratio:.2})",
        peaks[2],
        peaks[0]
    );
}

#[test]
fn x193_paging_by_offset_returns_every_row_once_in_order() {
    let _alone = one_at_a_time();
    let (_home, path) = seeded(2_300);
    let reader = History::open_read(&path, &ScanBudget::new()).expect("open read");
    let unpaged: Vec<Row> = {
        let mut v = Vec::new();
        let mut before = None;
        loop {
            let mut f = Filter::new(all());
            f.before = before;
            let got = reader.search(f, page(500, 0)).expect("search");
            v.extend(got.rows);
            match got.next {
                Some(c) => before = Some(c),
                None => break,
            }
        }
        v
    };
    assert_eq!(unpaged.len(), 2_300);
    let mut joined = Vec::new();
    let mut nexts = Vec::new();
    for n in 0..5 {
        let got = reader
            .search(Filter::new(all()), page(500, n * 500))
            .expect("search");
        assert_eq!(got.total, 2_300);
        nexts.push(got.next.is_some());
        joined.extend(got.rows);
    }
    assert_eq!(nexts, vec![true, true, true, true, false]);
    assert_eq!(joined, unpaged);
    let started = Instant::now();
    reader
        .search(Filter::new(all()), page(500, 2_000))
        .expect("search");
    println!("X193 deep page took {:?}", started.elapsed());
}
