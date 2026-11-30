mod common;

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

/// A deep page reached straight from its cursor holds the rows the walk page by page reaches
/// there, and the statement that reads it seeks the time index instead of scanning or sorting
/// every row. The statement is the one `page_part` in `src/query.rs` prepares for a search with
/// a cursor in the default order.
#[test]
fn x58_a_deep_page_by_its_cursor_matches_the_walk_and_seeks_the_index() {
    const ROWS: u64 = 2_000;
    const PAGE: u64 = 50;
    const DEEP: u64 = 30;
    let home = TempHome::new();
    let mut history = open(&home);
    // Every four rows share one at_ms, so page edges fall inside ties; ids follow insertion.
    let rows: Vec<Row> = (0..ROWS).map(|i| row(1_000 + i / 4, "m")).collect();
    history.insert(&rows).expect("insert");

    let mut walked = Vec::new();
    let mut before = None;
    for _ in 0..DEEP {
        let mut filter = Filter::new(all());
        filter.before = before;
        let found = history.search(filter, page(PAGE, 0)).expect("search");
        walked = found.rows;
        before = found.next;
    }
    // The row just above page DEEP in the newest-first order is row `i` of the insert, id i + 1.
    let i = ROWS - (DEEP - 1) * PAGE;
    let mut filter = Filter::new(all());
    filter.before = Some(Cursor {
        at_ms: 1_000 + i / 4,
        id: i + 1,
    });
    let direct = history.search(filter, page(PAGE, 0)).expect("search");
    assert_eq!(direct.rows.len(), PAGE as usize);
    assert_eq!(direct.rows, walked, "page {DEEP} by its cursor");

    let raw = rusqlite::Connection::open(db_path(&home)).expect("open raw");
    let mut plan = raw
        .prepare(
            "EXPLAIN QUERY PLAN SELECT at_ms, session, project, agent, model, lane, status, reason,
                    ttft_ms, dur_ms, tokens_in, cache_read, cache_write, tokens_out, stop,
                    upstream_id, stream, router_us, req_bytes, resp_bytes, attempts, conn,
                    dial_ms, capture, cache_write_1h, id
             FROM requests WHERE at_ms >= ?1 AND at_ms < ?2 AND (at_ms, id) < (?3, ?4)
             ORDER BY at_ms DESC, id DESC LIMIT ?5 OFFSET ?6",
        )
        .expect("plan");
    let range = all();
    let steps: Vec<String> = plan
        .query_map(
            rusqlite::params![
                range.from_ms as i64,
                range.to_ms as i64,
                (1_000 + i / 4) as i64,
                (i + 1) as i64,
                (PAGE + 1) as i64,
                0i64
            ],
            |r| r.get(3),
        )
        .expect("plan")
        .collect::<Result<_, _>>()
        .expect("plan");
    assert!(
        steps.iter().any(|step| step.contains("requests_at_ms")),
        "page {DEEP} does not read the time index: {steps:?}"
    );
    assert!(
        steps
            .iter()
            .all(|step| step != "SCAN requests" && !step.contains("TEMP B-TREE")),
        "page {DEEP} scans or sorts every row: {steps:?}"
    );
}
