//! L72: the 90-day views on a database written and pruned day by day for 180 days answer the
//! same as the rows it keeps written in one go.

mod common;

use common::{DAY, db_path, row};
use huddle_history::{Filter, GroupBy, History, Page, Range, Row, ScanBudget, StatusClass, Values};
use huddle_testkit::temp_home::TempHome;
use rusqlite::Connection;

const START: u64 = 1_800_000_000_000;
const DAYS: u64 = 180;
const KEEP_DAYS: u64 = 90;
const PER_DAY: u64 = 20;
const LANES: [&str; 6] = ["anthropic", "zai", "kimi", "deepseek", "minimax", "qwen"];

/// Row `i` of the whole 180 days: `PER_DAY` rows a day, spread over the day.
fn generated(i: u64) -> Row {
    let at = START + (i / PER_DAY) * DAY + (i % PER_DAY) * (DAY / PER_DAY);
    let mut r = row(at, &format!("model-{}", i % 12));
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

/// Every day inserts its rows, then the product's own prune runs at the end of that day.
fn pruned_daily(home: &TempHome) {
    let mut history = History::open(&db_path(home)).expect("open");
    for day in 0..DAYS {
        let rows: Vec<Row> = (day * PER_DAY..(day + 1) * PER_DAY)
            .map(generated)
            .collect();
        history.insert(&rows).expect("insert");
        history
            .prune(KEEP_DAYS, START + (day + 1) * DAY, &mut || true)
            .expect("prune");
    }
}

/// The rows the pruned database keeps, written in order in big chunks.
fn fresh(home: &TempHome) {
    let mut history = History::open(&db_path(home)).expect("open");
    let (first, end) = ((DAYS - KEEP_DAYS) * PER_DAY, DAYS * PER_DAY);
    let mut next = first;
    while next < end {
        let stop = (next + 50_000).min(end);
        let rows: Vec<Row> = (next..stop).map(generated).collect();
        history.insert(&rows).expect("insert");
        next = stop;
    }
}

fn live_rows(home: &TempHome) -> i64 {
    Connection::open(db_path(home))
        .expect("open raw")
        .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
        .expect("count")
}

fn range() -> Range {
    Range {
        from_ms: START + DAYS * DAY - KEEP_DAYS * DAY,
        to_ms: START + DAYS * DAY + 1,
    }
}

/// A search's rows and total. The next-page cursor names a row id, and ids differ between the
/// two databases, so it is left out.
fn searched(h: &History, filter: Filter, page: Page) -> String {
    let found = h.search(filter, page).expect("search");
    format!("{:?} {}", found.rows, found.total)
}

type View<'a> = (String, Box<dyn Fn(&History) -> String + 'a>);

/// The 90-day views `d1_speed` measures.
fn views() -> Vec<View<'static>> {
    let mut views: Vec<View> = vec![
        (
            "buckets".into(),
            Box::new(|h| {
                format!(
                    "{:?}",
                    h.buckets(range(), DAY, None, None).expect("buckets")
                )
            }),
        ),
        (
            "buckets one session".into(),
            Box::new(|h| {
                let b = h.buckets(range(), DAY, Some("session-3"), None);
                format!("{:?}", b.expect("buckets"))
            }),
        ),
    ];
    for by in [
        GroupBy::Session,
        GroupBy::Project,
        GroupBy::Model,
        GroupBy::Lane,
        GroupBy::Reason,
        GroupBy::Day,
    ] {
        views.push((
            format!("totals {by:?}"),
            Box::new(move |h| format!("{:?}", h.totals(range(), by).expect("totals"))),
        ));
    }
    let page = Page {
        limit: 100,
        offset: 0,
    };
    views.push((
        "search first page".into(),
        Box::new(move |h| searched(h, Filter::new(range()), page)),
    ));
    views.push((
        "search filtered".into(),
        Box::new(move |h| {
            let mut filter = Filter::new(range());
            filter.lane = Values::is("zai".to_string());
            filter.status = Values::is(StatusClass::Error);
            searched(h, filter, page)
        }),
    ));
    views
}

#[test]
fn l72_ninety_day_views_answer_the_same_on_a_pruned_database() {
    let (fresh_home, pruned_home) = (TempHome::new(), TempHome::new());
    fresh(&fresh_home);
    pruned_daily(&pruned_home);
    let live = live_rows(&fresh_home);
    assert_eq!(
        live,
        (KEEP_DAYS * PER_DAY) as i64,
        "the fresh database holds 90 days"
    );
    assert_eq!(live_rows(&pruned_home), live, "the same live rows");

    let fresh_reader =
        History::open_read(&db_path(&fresh_home), &ScanBudget::new()).expect("open read");
    let pruned_reader =
        History::open_read(&db_path(&pruned_home), &ScanBudget::new()).expect("open read");
    for (name, view) in views() {
        assert_eq!(
            view(&fresh_reader),
            view(&pruned_reader),
            "{name}: the same answer"
        );
    }
}
