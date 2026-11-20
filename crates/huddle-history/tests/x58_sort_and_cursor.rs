mod common;

use std::time::Instant;

use common::*;
use huddle_history::{Cursor, Filter, Row, Sort, SortKey};
use huddle_testkit::temp_home::TempHome;

fn sorted(key: SortKey, desc: bool) -> Filter {
    let mut filter = Filter::new(all());
    filter.sort = Sort { key, desc };
    filter
}

fn durs(home: &TempHome, filter: Filter) -> Vec<(u64, u64)> {
    open(home)
        .search(filter, page(50, 0))
        .expect("search")
        .rows
        .iter()
        .map(|r| (r.dur_ms, r.at_ms))
        .collect()
}

#[test]
fn x58_sort_by_dur_both_ways_with_id_tiebreak() {
    let home = TempHome::new();
    let rows: Vec<Row> = [(300, 10), (100, 20), (300, 30), (200, 40), (100, 50)]
        .iter()
        .map(|(dur, at)| {
            let mut r = row(*at, "m");
            r.dur_ms = *dur;
            r
        })
        .collect();
    open(&home).insert(&rows).expect("insert");
    // Ids follow insertion order, so equal durations break on the later row first when descending.
    assert_eq!(
        durs(&home, sorted(SortKey::Dur, true)),
        [(300, 30), (300, 10), (200, 40), (100, 50), (100, 20)]
    );
    assert_eq!(
        durs(&home, sorted(SortKey::Dur, false)),
        [(100, 20), (100, 50), (200, 40), (300, 10), (300, 30)]
    );
}

#[test]
fn x58_nulls_sort_last_in_both_directions() {
    let home = TempHome::new();
    let rows: Vec<Row> = [Some(50), None, Some(10), None, Some(30)]
        .iter()
        .enumerate()
        .map(|(i, ttft)| {
            let mut r = row(10 + i as u64, "m");
            r.ttft_ms = *ttft;
            r
        })
        .collect();
    open(&home).insert(&rows).expect("insert");
    for desc in [true, false] {
        let found = open(&home)
            .search(sorted(SortKey::Ttft, desc), page(50, 0))
            .expect("search");
        let ttfts: Vec<Option<u64>> = found.rows.iter().map(|r| r.ttft_ms).collect();
        let known: Vec<u64> = ttfts.iter().flatten().copied().collect();
        let mut expect = vec![10, 30, 50];
        if desc {
            expect.reverse();
        }
        assert_eq!(known, expect, "desc={desc}");
        assert_eq!(ttfts[3..], [None, None], "desc={desc}: nulls last");
    }
}

#[test]
fn x58_cursor_pages_walk_every_row_once() {
    let home = TempHome::new();
    // 250 rows; every five share one at_ms, so a page edge falls inside a tie.
    let rows: Vec<Row> = (0..250u64).map(|i| row(1_000 + i / 5, "m")).collect();
    open(&home).insert(&rows).expect("insert");
    let history = open(&home);
    let mut seen = Vec::new();
    let mut before = None;
    let mut pages = 0;
    loop {
        let mut filter = Filter::new(all());
        filter.before = before;
        let found = history.search(filter, page(100, 0)).expect("search");
        assert_eq!(found.total, 250);
        pages += 1;
        seen.extend(found.rows.iter().map(|r| r.at_ms));
        match found.next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen.len(), 250);
    let mut expect: Vec<u64> = (0..250u64).map(|i| 1_000 + i / 5).collect();
    expect.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, expect);
}

#[test]
fn x58_the_last_page_has_no_next() {
    let home = TempHome::new();
    let rows: Vec<Row> = (0..10u64).map(|i| row(100 + i, "m")).collect();
    open(&home).insert(&rows).expect("insert");
    let history = open(&home);
    let exact = history
        .search(Filter::new(all()), page(10, 0))
        .expect("search");
    assert_eq!(exact.rows.len(), 10);
    assert_eq!(exact.next, None);
    let short = history
        .search(Filter::new(all()), page(4, 0))
        .expect("search");
    assert_eq!(short.rows.len(), 4);
    assert!(short.next.is_some());
    // A sort other than -at pages by offset only.
    let by_dur = history
        .search(sorted(SortKey::Dur, true), page(4, 0))
        .expect("search");
    assert_eq!(by_dur.next, None);
}

#[test]
fn x58_total_ignores_the_cursor() {
    let home = TempHome::new();
    let rows: Vec<Row> = (0..30u64).map(|i| row(100 + i, "m")).collect();
    open(&home).insert(&rows).expect("insert");
    let mut filter = Filter::new(all());
    filter.before = Some(Cursor { at_ms: 110, id: 11 });
    let found = open(&home).search(filter, page(50, 0)).expect("search");
    assert_eq!(found.total, 30);
    assert_eq!(found.rows.len(), 10);
}

#[test]
#[ignore = "timing run: cargo test -p huddle-history --test x58_sort_and_cursor -- --ignored --nocapture"]
fn x58_page_one_and_page_500_cost_the_same() {
    let home = TempHome::new();
    let mut history = open(&home);
    let rows: Vec<Row> = (0..100_000u64).map(|i| row(1_000 + i, "m")).collect();
    for chunk in rows.chunks(10_000) {
        history.insert(chunk).expect("insert");
    }
    let mut before = None;
    let mut timings = Vec::new();
    for n in 1..=500 {
        let mut filter = Filter::new(all());
        filter.before = before;
        let started = Instant::now();
        let found = history.search(filter, page(100, 0)).expect("search");
        if [1, 2, 100, 250, 499, 500].contains(&n) {
            timings.push((n, started.elapsed()));
        }
        before = found.next;
    }
    eprintln!("x58 timings: {timings:?}");
}
