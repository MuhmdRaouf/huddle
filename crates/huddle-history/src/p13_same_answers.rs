//! P13: a long range read on four connections gives the answers one connection gives, byte for
//! byte, for every view the d1 speed test times.

use std::path::PathBuf;

use huddle_testkit::temp_home::TempHome;

use crate::history::History;
use crate::query::{Cursor, Filter, GroupBy, Page, Sort, SortKey, StatusClass, Values};
use crate::row::{Range, Row};
use crate::scan::ScanBudget;

const DAY: u64 = 86_400_000;
const NOW: u64 = 1_800_000_000_000;
const LANES: [&str; 6] = ["anthropic", "zai", "kimi", "deepseek", "minimax", "qwen"];

/// The d1 speed test's row `i` of `rows` spread over the 90 days before `NOW`.
fn d1_row(i: u64, rows: u64) -> Row {
    Row {
        at_ms: NOW - 90 * DAY + i * (90 * DAY / rows),
        model: format!("model-{}", i % 12),
        lane: LANES[(i % 6) as usize].to_string(),
        session: Some(format!("session-{}", i % 30)),
        project: Some(format!("project-{}", i % 40)),
        agent: Some(format!("agent-{}", i % 7)),
        status: if i.is_multiple_of(50) { 429 } else { 200 },
        ttft_ms: Some(100 + (i * 7919) % 4000),
        dur_ms: 500 + (i * 31) % 9000,
        tokens_in: Some(1000 + i % 500),
        cache_read: Some(i % 400),
        cache_write: Some(i % 50),
        tokens_out: Some(200 + i % 300),
        ..Row::default()
    }
}

/// A row at `at_ms` whose columns vary with `i`, with errors, reasons, a missing first-token
/// time and unknown tokens among them.
fn varied(at_ms: u64, i: u64) -> Row {
    let mut r = d1_row(i, 1);
    r.at_ms = at_ms;
    r.status = [200, 429, 500, 0, 499][(i % 5) as usize];
    r.reason = i.is_multiple_of(3).then(|| format!("reason-{}", i % 4));
    r.ttft_ms = (!i.is_multiple_of(4)).then_some(50 + (i * 37) % 900);
    if i.is_multiple_of(9) {
        r.tokens_in = None;
        r.cache_read = None;
        r.cache_write = None;
        r.tokens_out = None;
    }
    r.cache_write_1h = i.is_multiple_of(2).then_some(i % 20);
    r
}

fn database(rows: &[Row]) -> (TempHome, PathBuf) {
    let home = TempHome::new();
    let path = home.root().join("scratch/history/huddle.db");
    let mut history = History::open(&path).expect("open");
    for chunk in rows.chunks(50_000) {
        history.insert(chunk).expect("insert");
    }
    (home, path)
}

/// Every view d1 times over `range`, each printed with `{:?}`: totals by every key (and days
/// of a zone east and west of UTC), buckets (whole and by session, and on a zone's grid), the
/// search's count and page (unfiltered, filtered, deep pages, both time orders), and the p50
/// and p95 of the whole range.
fn views(history: &History, range: Range, width_ms: u64) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for by in [
        GroupBy::Session,
        GroupBy::Project,
        GroupBy::Model,
        GroupBy::Lane,
        GroupBy::Reason,
        GroupBy::Agent,
        GroupBy::Day,
    ] {
        out.push((
            format!("totals {by:?}"),
            format!("{:?}", history.totals(range, by)),
        ));
    }
    for tz in [330, -480] {
        out.push((
            format!("totals Day tz {tz}"),
            format!("{:?}", history.totals_in(range, GroupBy::Day, tz)),
        ));
        out.push((
            format!("buckets tz {tz}"),
            format!("{:?}", history.buckets_in(range, width_ms, None, None, tz)),
        ));
    }
    out.push((
        "buckets".into(),
        format!("{:?}", history.buckets(range, width_ms, None, None)),
    ));
    out.push((
        "buckets by session".into(),
        format!(
            "{:?}",
            history.buckets(range, width_ms, Some("session-3"), None)
        ),
    ));
    out.push((
        "ttft percentiles".into(),
        format!("{:?}", history.ttft_percentiles(range)),
    ));
    let mut filtered = Filter::new(range);
    filtered.lane = Values::is("zai".to_string());
    filtered.status = Values::is(StatusClass::Error);
    let mut some = Filter::new(range);
    some.lane = Values::is("kimi".to_string());
    let mut ascending = Filter::new(range);
    ascending.sort = Sort {
        key: SortKey::At,
        desc: false,
    };
    let mut by_duration = Filter::new(range);
    by_duration.sort = Sort {
        key: SortKey::Dur,
        desc: true,
    };
    let mut after_cursor = Filter::new(range);
    after_cursor.before = Some(Cursor {
        at_ms: range.from_ms + (range.to_ms - range.from_ms) / 2,
        id: u64::MAX / 2,
    });
    for (name, filter) in [
        ("search", Filter::new(range)),
        ("search after a cursor", after_cursor),
        ("search filtered", filtered),
        ("search one lane", some),
        ("search ascending", ascending),
        ("search by duration", by_duration),
    ] {
        // A slice holds about a quarter of the rows: some of these pages start in one slice
        // and end in the next.
        for offset in [
            0, 37, 1_000, 2_200, 4_450, 25_000, 29_950, 59_990, 1_000_000,
        ] {
            let page = Page { limit: 100, offset };
            out.push((
                format!("{name} offset {offset}"),
                format!("{:?}", history.search(filter.clone(), page)),
            ));
        }
    }
    out
}

/// Asserts every view over `range` reads the same on four connections as on one.
fn same_answers(path: &std::path::Path, range: Range, width_ms: u64) {
    let four = History::open_read(path, &ScanBudget::new())
        .expect("open read")
        .slicing_from(1);
    let one = History::open_read(path, &ScanBudget::new())
        .expect("open read")
        .one_connection();
    let sliced = views(&four, range, width_ms);
    let whole = views(&one, range, width_ms);
    for ((name, got), (_, want)) in sliced.iter().zip(&whole) {
        assert!(!want.starts_with("Err"), "{name}: {want}");
        assert_eq!(got, want, "{name} differs on four connections");
    }
}

fn ninety_days() -> Range {
    Range {
        from_ms: NOW - 90 * DAY,
        to_ms: NOW + 1,
    }
}

#[test]
fn p13_the_d1_shape_reads_the_same_on_four_connections() {
    let rows: Vec<Row> = (0..120_000).map(|i| d1_row(i, 120_000)).collect();
    let (_home, path) = database(&rows);
    same_answers(&path, ninety_days(), DAY);
    same_answers(
        &path,
        Range {
            from_ms: NOW - 30 * DAY,
            to_ms: NOW + 1,
        },
        DAY,
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a million rows: run in the release build")]
fn p13_the_d1_fixture_reads_the_same_on_four_connections() {
    let rows: Vec<Row> = (0..1_000_000).map(|i| d1_row(i, 1_000_000)).collect();
    let (_home, path) = database(&rows);
    let slices = History::open_read(&path, &ScanBudget::new())
        .expect("open read")
        .slices_of(ninety_days(), DAY, &crate::Zone::fixed(0))
        .expect("slices");
    assert_eq!(slices.len(), 4, "a million rows read on one connection");
    same_answers(&path, ninety_days(), DAY);
}

#[test]
fn p13_rows_on_each_slice_edge_read_the_same() {
    let range = ninety_days();
    let mut rows: Vec<Row> = (0..9_000)
        .map(|i| varied(range.from_ms + i * 864_000, i))
        .collect();
    let (_home, path) = database(&rows);
    let edges = History::open_read(&path, &ScanBudget::new())
        .expect("open read")
        .slicing_from(1)
        .slices_of(range, DAY, &crate::Zone::fixed(0))
        .expect("slices");
    assert_eq!(edges.len(), 4, "{edges:?}");
    for (n, slice) in edges.iter().enumerate().skip(1) {
        for (k, at) in [slice.from_ms - 1, slice.from_ms, slice.from_ms + 1]
            .into_iter()
            .enumerate()
        {
            for copy in 0..3 {
                rows.push(varied(at, (n * 10 + k * 3 + copy) as u64));
            }
        }
    }
    let (_home, path) = database(&rows);
    let after = History::open_read(&path, &ScanBudget::new())
        .expect("open read")
        .slicing_from(1)
        .slices_of(range, DAY, &crate::Zone::fixed(0))
        .expect("slices");
    assert_eq!(after, edges, "the edge rows moved the edges");
    same_answers(&path, range, DAY);
    same_answers(&path, range, 3_600_000);
}

#[test]
fn p13_an_empty_slice_reads_the_same() {
    let range = ninety_days();
    let rows: Vec<Row> = (0..4_000)
        .map(|i| {
            let at = if i % 2 == 0 {
                range.from_ms + i * 10_000
            } else {
                range.to_ms - 1 - i * 10_000
            };
            varied(at, i)
        })
        .collect();
    let (_home, path) = database(&rows);
    let four = History::open_read(&path, &ScanBudget::new())
        .expect("open read")
        .slicing_from(1);
    let slices = four
        .slices_of(range, DAY, &crate::Zone::fixed(0))
        .expect("slices");
    assert_eq!(slices.len(), 4, "{slices:?}");
    let middle = Filter::new(slices[1]);
    let found = four
        .one_connection()
        .search(
            middle,
            Page {
                limit: 1,
                offset: 0,
            },
        )
        .expect("search");
    assert_eq!(found.total, 0, "the second slice holds rows");
    same_answers(&path, range, DAY);
}

#[test]
fn p13_a_range_of_exactly_thirty_days_reads_the_same() {
    let range = Range {
        from_ms: NOW - 30 * DAY,
        to_ms: NOW,
    };
    let mut rows: Vec<Row> = (0..6_000)
        .map(|i| varied(range.from_ms + i * 432_000, i))
        .collect();
    rows.push(varied(range.from_ms, 1));
    rows.push(varied(range.to_ms - 1, 2));
    rows.push(varied(range.to_ms, 3));
    rows.push(varied(range.from_ms - 1, 4));
    let (_home, path) = database(&rows);
    let slices = History::open_read(&path, &ScanBudget::new())
        .expect("open read")
        .slicing_from(1)
        .slices_of(range, DAY, &crate::Zone::fixed(0))
        .expect("slices");
    assert_eq!(slices.len(), 4, "{slices:?}");
    same_answers(&path, range, DAY);
}
