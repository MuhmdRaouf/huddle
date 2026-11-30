//! P13: the measurements behind reading a long range on four connections. Timing runs only:
//! `cargo test --release -p huddle-history --test p13_four_connections -- --ignored --nocapture`.

mod common;

use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{DAY, db_path, row};
use huddle_history::{GroupBy, History, Range, Row, ScanBudget};
use huddle_testkit::temp_home::TempHome;

const NOW: u64 = 1_800_000_000_000;
const ROWS: u64 = 1_000_000;
const LANES: [&str; 6] = ["anthropic", "zai", "kimi", "deepseek", "minimax", "qwen"];

/// The d1 speed test's rows.
fn generated(i: u64) -> Row {
    let mut r = row(
        NOW - 90 * DAY + i * (90 * DAY / ROWS),
        &format!("model-{}", i % 12),
    );
    r.lane = LANES[(i % 6) as usize].to_string();
    r.session = Some(format!("session-{}", i % 30));
    r.project = Some(format!("project-{}", i % 40));
    r.agent = Some(format!("agent-{}", i % 7));
    r.status = if i.is_multiple_of(50) { 429 } else { 200 };
    r.ttft_ms = Some(100 + (i * 7919) % 4000);
    r.dur_ms = 500 + (i * 31) % 9000;
    r.tokens_in = Some(1000 + i % 500);
    r.cache_read = Some(i % 400);
    r.cache_write = Some(i % 50);
    r.tokens_out = Some(200 + i % 300);
    r
}

/// The L26 memory test's rows: 55,000 over 90 days, 3,000 sessions.
fn l26_row(i: u64) -> Row {
    let mut r = row(
        NOW - 90 * DAY + i * (90 * DAY / 55_000),
        &format!("model-{}", i % 12),
    );
    r.session = Some(format!("session-{}", i % 3_000));
    r.project = Some(format!("project-{}", i % 40));
    r.tokens_in = Some(1000 + i % 500);
    r.tokens_out = Some(200 + i % 300);
    r
}

fn seed(path: &std::path::Path, rows: u64, make: fn(u64) -> Row) {
    let mut history = History::open(path).expect("open");
    let mut next = 0;
    while next < rows {
        let end = (next + 50_000).min(rows);
        let chunk: Vec<Row> = (next..end).map(make).collect();
        history.insert(&chunk).expect("insert");
        next = end;
    }
}

/// Ten heavy 90-day calls at once, the resident size sampled every 5 ms.
fn ten_at_once(label: &str, path: &std::path::Path) {
    let budget = ScanBudget::new();
    heavy_call(path, &budget);
    let before = rss_kib();
    let peak = AtomicU64::new(before);
    let done = AtomicBool::new(false);
    let started = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                peak.fetch_max(rss_kib(), Ordering::Relaxed);
                thread::sleep(Duration::from_millis(5));
            }
        });
        let calls: Vec<_> = (0..10)
            .map(|_| scope.spawn(|| heavy_call(path, &budget)))
            .collect();
        for call in calls {
            call.join().expect("call");
        }
        done.store(true, Ordering::Relaxed);
    });
    let took = started.elapsed();
    let after = rss_kib();
    println!(
        "{label}: ten calls at once: rss before {} MB, peak {} MB, after {} MB, wall {took:?}",
        before / 1024,
        peak.into_inner() / 1024,
        after / 1024
    );
}

#[test]
#[ignore = "timing run: cargo test --release -p huddle-history --test p13_four_connections -- --ignored --nocapture"]
fn p13_measure_memory_on_the_l26_fixture() {
    let home = TempHome::new();
    let path = db_path(&home);
    seed(&path, 55_000, l26_row);
    ten_at_once("l26 fixture", &path);
}

fn ninety_days() -> Range {
    Range {
        from_ms: NOW - 90 * DAY,
        to_ms: NOW + 1,
    }
}

/// This process's resident size in KiB, as `ps` reads it.
fn rss_kib() -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

/// One dashboard-sized 90-day call: session totals and day buckets on its own read handle.
fn heavy_call(path: &std::path::Path, budget: &ScanBudget) {
    let reader = History::open_read(path, budget).expect("open read");
    reader
        .totals(ninety_days(), GroupBy::Session)
        .expect("totals");
    reader
        .buckets(ninety_days(), DAY, None, None)
        .expect("buckets");
}

#[test]
#[ignore = "timing run: cargo test --release -p huddle-history --test p13_four_connections -- --ignored --nocapture"]
fn p13_measure_the_d1_fixture() {
    let home = TempHome::new();
    let path = db_path(&home);
    seed(&path, ROWS, generated);
    ten_at_once("d1 fixture", &path);

    // The dashboard's four reads at once, five rounds.
    let budget = ScanBudget::new();
    for round in 1..=5 {
        let started = Instant::now();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let reader = History::open_read(&path, &budget).expect("open read");
                    reader
                        .totals(ninety_days(), GroupBy::Reason)
                        .expect("totals");
                });
            }
        });
        println!(
            "four totals 90d Reason at once, round {round}: {:?}",
            started.elapsed()
        );
    }

    // What a fresh read connection costs: open it and run a first statement.
    let minute = Range {
        from_ms: NOW - 60_000,
        to_ms: NOW,
    };
    let started = Instant::now();
    for _ in 0..200 {
        let reader = History::open_read(&path, &ScanBudget::new()).expect("open read");
        reader.totals(minute, GroupBy::Lane).expect("totals");
    }
    let fresh = started.elapsed() / 200;
    let reader = History::open_read(&path, &ScanBudget::new()).expect("open read");
    let started = Instant::now();
    for _ in 0..200 {
        reader.totals(minute, GroupBy::Lane).expect("totals");
    }
    let kept = started.elapsed() / 200;
    println!("a short call on a fresh connection: {fresh:?}; on a kept one: {kept:?}");
}

/// The writer's insert times while four 90-day reads loop beside it.
#[test]
#[ignore = "timing run: cargo test --release -p huddle-history --test p13_four_connections -- --ignored --nocapture"]
fn p13_measure_the_writer_beside_long_reads() {
    let home = TempHome::new();
    let path = db_path(&home);
    seed(&path, ROWS, generated);
    let mut writer = History::open(&path).expect("open");
    let done = AtomicBool::new(false);
    let mut took = Vec::new();
    let budget = ScanBudget::new();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let reader = History::open_read(&path, &budget).expect("open read");
                while !done.load(Ordering::Relaxed) {
                    reader
                        .totals(ninety_days(), GroupBy::Reason)
                        .expect("totals");
                }
            });
        }
        thread::sleep(Duration::from_millis(200));
        for batch in 0..40 {
            let rows: Vec<Row> = (0..1_000)
                .map(|i| generated(ROWS - 1 - (batch * 1_000 + i) % ROWS))
                .collect();
            let started = Instant::now();
            writer.insert(&rows).expect("insert");
            took.push(started.elapsed());
            thread::sleep(Duration::from_millis(20));
        }
        done.store(true, Ordering::Relaxed);
    });
    took.sort();
    println!(
        "1,000-row inserts beside four 90-day reads: min {:?}, median {:?}, max {:?}",
        took[0],
        took[took.len() / 2],
        took[took.len() - 1]
    );
}
