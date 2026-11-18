mod common;

use std::time::Instant;

use common::*;
use huddle_history::{Facet, Filter, Row, StatusClass, Values};
use huddle_testkit::temp_home::TempHome;

fn tagged(at: u64, model: &str, lane: &str, status: u16) -> Row {
    let mut r = row(at, model);
    r.lane = lane.to_string();
    r.status = status;
    r
}

fn values(home: &TempHome, filter: &Filter, facet: Facet) -> Vec<(String, u64)> {
    let found = open(home).facets(filter, &[facet]).expect("facets");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].facet, facet);
    found[0].values.clone()
}

fn is_cut(home: &TempHome, facet: Facet) -> bool {
    open(home)
        .facets(&Filter::new(all()), &[facet])
        .expect("facets")[0]
        .cut
}

fn pair(name: &str, n: u64) -> (String, u64) {
    (name.to_string(), n)
}

#[test]
fn x59_counts_group_by_value_most_first() {
    let home = TempHome::new();
    let rows = [("a", 1), ("b", 3), ("c", 2), ("d", 2)];
    let mut at = 10;
    let mut all_rows = Vec::new();
    for (model, n) in rows {
        for _ in 0..n {
            at += 1;
            all_rows.push(row(at, model));
        }
    }
    open(&home).insert(&all_rows).expect("insert");
    assert_eq!(
        values(&home, &Filter::new(all()), Facet::Model),
        [pair("b", 3), pair("c", 2), pair("d", 2), pair("a", 1)]
    );
}

#[test]
fn x59_a_facet_ignores_its_own_filter() {
    let home = TempHome::new();
    open(&home)
        .insert(&[
            tagged(11, "a", "zai", 200),
            tagged(12, "a", "zai", 200),
            tagged(13, "a", "kimi", 200),
            tagged(14, "b", "deepseek", 200),
        ])
        .expect("insert");
    let mut filter = Filter::new(all());
    filter.model = Values::is("a".to_string());
    assert_eq!(
        values(&home, &filter, Facet::Model),
        [pair("a", 3), pair("b", 1)]
    );
    assert_eq!(
        values(&home, &filter, Facet::Lane),
        [pair("zai", 2), pair("kimi", 1)]
    );
    filter.model = Values {
        include: Vec::new(),
        exclude: vec!["a".to_string()],
    };
    assert_eq!(
        values(&home, &filter, Facet::Model),
        [pair("a", 3), pair("b", 1)]
    );
}

#[test]
fn x59_status_facet_counts_classes() {
    let home = TempHome::new();
    open(&home)
        .insert(&[
            tagged(11, "a", "zai", 200),
            tagged(12, "a", "zai", 201),
            tagged(13, "a", "zai", 500),
            tagged(14, "a", "zai", 429),
            tagged(15, "a", "zai", 0),
            tagged(16, "a", "zai", 499),
        ])
        .expect("insert");
    let mut filter = Filter::new(all());
    assert_eq!(
        values(&home, &filter, Facet::Status),
        [pair("error", 3), pair("ok", 2), pair("left", 1)]
    );
    filter.status = Values::is(StatusClass::Ok);
    assert_eq!(
        values(&home, &filter, Facet::Status),
        [pair("error", 3), pair("ok", 2), pair("left", 1)]
    );
}

#[test]
fn x59_a_null_agent_is_the_empty_value() {
    let home = TempHome::new();
    let mut named = row(11, "a");
    named.agent = Some("claude".to_string());
    open(&home)
        .insert(&[named, row(12, "a"), row(13, "a")])
        .expect("insert");
    assert_eq!(
        values(&home, &Filter::new(all()), Facet::Agent),
        [pair("", 2), pair("claude", 1)]
    );
}

#[test]
fn x59_only_the_top_20_values_return() {
    let home = TempHome::new();
    let mut rows = Vec::new();
    for i in 0..25u64 {
        for _ in 0..=i {
            rows.push(row(11 + rows.len() as u64, &format!("m{i:02}")));
        }
    }
    open(&home).insert(&rows).expect("insert");
    let found = values(&home, &Filter::new(all()), Facet::Model);
    assert_eq!(found.len(), 20);
    assert_eq!(found[0], pair("m24", 25));
    assert_eq!(found[19], pair("m05", 6));
    assert!(is_cut(&home, Facet::Model));
    assert!(!is_cut(&home, Facet::Lane));
}

#[test]
fn x59_exactly_20_values_are_not_cut() {
    let home = TempHome::new();
    let rows: Vec<Row> = (0..20u64)
        .map(|i| row(11 + i, &format!("m{i:02}")))
        .collect();
    open(&home).insert(&rows).expect("insert");
    assert_eq!(values(&home, &Filter::new(all()), Facet::Model).len(), 20);
    assert!(!is_cut(&home, Facet::Model));
}

#[test]
#[ignore = "timing run: cargo test -p huddle-history --test x59_facets -- --ignored --nocapture"]
fn x59_all_six_facets_over_100000_rows_are_timed() {
    let home = TempHome::new();
    let mut history = open(&home);
    let rows: Vec<Row> = (0..100_000u64)
        .map(|i| {
            let mut r = tagged(
                1_000 + i,
                &format!("m{}", i % 40),
                "zai",
                200 + (i % 3) as u16,
            );
            r.project = Some(format!("p{}", i % 7));
            r.agent = Some(format!("a{}", i % 5));
            r
        })
        .collect();
    for chunk in rows.chunks(10_000) {
        history.insert(chunk).expect("insert");
    }
    let names = [
        Facet::Model,
        Facet::Lane,
        Facet::Project,
        Facet::Status,
        Facet::Reason,
        Facet::Agent,
    ];
    let started = Instant::now();
    let found = history.facets(&Filter::new(all()), &names).expect("facets");
    eprintln!("x59 six facets over 100,000 rows: {:?}", started.elapsed());
    assert_eq!(found.len(), 6);
}
