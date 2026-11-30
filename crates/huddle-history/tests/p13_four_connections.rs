//! P13: the dashboard's 90-day reads on four read connections at once answer what one
//! connection answers alone, and a write made beside those long reads is in the next answer.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use common::{DAY, db_path, row};
use huddle_history::{GroupBy, History, Range, Row, ScanBudget};
use huddle_testkit::temp_home::TempHome;

const NOW: u64 = 1_800_000_000_000;
const ROWS: u64 = 2_000;
const LANES: [&str; 6] = ["anthropic", "zai", "kimi", "deepseek", "minimax", "qwen"];

/// The d1 speed test's rows, `ROWS` of them over the 90 days.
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

fn seeded(home: &TempHome) -> std::path::PathBuf {
    let path = db_path(home);
    let rows: Vec<Row> = (0..ROWS).map(generated).collect();
    History::open(&path)
        .expect("open")
        .insert(&rows)
        .expect("insert");
    path
}

fn ninety_days() -> Range {
    Range {
        from_ms: NOW - 90 * DAY,
        to_ms: NOW + 1,
    }
}

/// The dashboard's heavy 90-day reads on their own read handle, each printed with `{:?}`.
fn heavy_call(path: &std::path::Path, budget: &ScanBudget) -> Vec<String> {
    let reader = History::open_read(path, budget).expect("open read");
    vec![
        format!(
            "{:?}",
            reader
                .totals(ninety_days(), GroupBy::Session)
                .expect("totals")
        ),
        format!(
            "{:?}",
            reader
                .totals(ninety_days(), GroupBy::Reason)
                .expect("totals")
        ),
        format!(
            "{:?}",
            reader
                .buckets(ninety_days(), DAY, None, None)
                .expect("buckets")
        ),
    ]
}

/// The rows a 90-day reason total counts.
fn counted(reader: &History) -> u64 {
    reader
        .totals(ninety_days(), GroupBy::Reason)
        .expect("totals")
        .iter()
        .map(|t| t.n)
        .sum()
}

/// Sets its flag when dropped.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn p13_four_heavy_calls_at_once_answer_what_one_call_answers() {
    let home = TempHome::new();
    let path = seeded(&home);
    let alone = heavy_call(&path, &ScanBudget::new());
    assert!(alone.iter().all(|answer| answer.len() > 2), "{alone:?}");
    let budget = ScanBudget::new();
    let answers: Vec<Vec<String>> = thread::scope(|scope| {
        let calls: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| heavy_call(&path, &budget)))
            .collect();
        calls
            .into_iter()
            .map(|call| call.join().expect("call"))
            .collect()
    });
    for (n, answer) in answers.iter().enumerate() {
        assert_eq!(answer, &alone, "call {n} at once");
    }
}

#[test]
fn p13_a_write_beside_long_reads_is_in_the_next_answer() {
    let home = TempHome::new();
    let path = seeded(&home);
    let mut writer = History::open(&path).expect("open");
    let watcher = History::open_read(&path, &ScanBudget::new()).expect("open read");
    assert_eq!(counted(&watcher), ROWS);
    let done = AtomicBool::new(false);
    let budget = ScanBudget::new();
    let mut seen = Vec::new();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let reader = History::open_read(&path, &budget).expect("open read");
                while !done.load(Ordering::Relaxed) {
                    counted(&reader);
                }
            });
        }
        // Stops the readers however this closure ends, so a failed insert never hangs the test.
        let _stop = Stop(&done);
        let mut written = ROWS;
        for batch in 0..10 {
            let rows: Vec<Row> = (0..100)
                .map(|i| generated(ROWS - 1 - (batch * 100 + i) % ROWS))
                .collect();
            writer.insert(&rows).expect("insert");
            written += 100;
            seen.push((written, counted(&watcher)));
        }
    });
    for (written, answered) in seen {
        assert_eq!(answered, written, "the next answer after {written} rows");
    }
}
