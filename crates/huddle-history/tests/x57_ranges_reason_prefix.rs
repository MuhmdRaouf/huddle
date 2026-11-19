mod common;

use common::*;
use huddle_history::{Bounds, Filter, Values};
use huddle_testkit::temp_home::TempHome;

fn names(home: &TempHome, filter: Filter) -> Vec<String> {
    let mut names: Vec<String> = open(home)
        .search(filter, page(50, 0))
        .expect("search")
        .rows
        .iter()
        .map(|r| r.model.clone())
        .collect();
    names.sort();
    names
}

fn between(lo: u64, hi: u64) -> Bounds {
    Bounds {
        lo: Some(lo),
        hi: Some(hi),
    }
}

#[test]
fn x57_dur_range_is_inclusive_on_both_ends() {
    let home = TempHome::new();
    let mut history = open(&home);
    let rows: Vec<_> = [(99, "a"), (100, "b"), (150, "c"), (200, "d"), (201, "e")]
        .iter()
        .enumerate()
        .map(|(i, (dur, name))| {
            let mut r = row(10 + i as u64, name);
            r.dur_ms = *dur;
            r
        })
        .collect();
    history.insert(&rows).expect("insert");
    let mut filter = Filter::new(all());
    filter.dur = between(100, 200);
    assert_eq!(names(&home, filter), ["b", "c", "d"]);
    let mut open_ended = Filter::new(all());
    open_ended.dur = Bounds {
        lo: Some(200),
        hi: None,
    };
    assert_eq!(names(&home, open_ended), ["d", "e"]);
}

#[test]
fn x57_a_null_ttft_never_matches_a_ttft_range() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut fast = row(10, "fast");
    fast.ttft_ms = Some(50);
    history.insert(&[fast, row(20, "unknown")]).expect("insert");
    let mut filter = Filter::new(all());
    filter.ttft = Bounds {
        lo: None,
        hi: Some(1000),
    };
    assert_eq!(names(&home, filter), ["fast"]);
}

#[test]
fn x57_tok_in_filters_fresh_input_not_the_total() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut cached = row(10, "cached");
    cached.tokens_in = Some(1000);
    cached.cache_read = Some(900);
    let mut plain = row(20, "plain");
    plain.tokens_in = Some(500);
    history
        .insert(&[cached, plain, row(30, "unknown")])
        .expect("insert");
    let mut filter = Filter::new(all());
    filter.tok_in = between(100, 100);
    assert_eq!(names(&home, filter), ["cached"]);
    let mut big = Filter::new(all());
    big.tok_in = Bounds {
        lo: Some(400),
        hi: None,
    };
    assert_eq!(names(&home, big), ["plain"]);
}

#[test]
fn x57_reason_includes_and_excludes() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut a = row(10, "timeout");
    a.reason = Some("upstream_timeout".into());
    let mut b = row(20, "refused");
    b.reason = Some("connect_refused".into());
    history.insert(&[a, b, row(30, "none")]).expect("insert");
    let mut include = Filter::new(all());
    include.reason = Values::is("connect_refused".to_owned());
    assert_eq!(names(&home, include), ["refused"]);
    let mut exclude = Filter::new(all());
    exclude.reason = Values {
        include: vec![],
        exclude: vec!["connect_refused".into()],
    };
    assert_eq!(names(&home, exclude), ["none", "timeout"]);
}

#[test]
fn x57_q_is_a_prefix_and_percent_is_literal() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[
            row(10, "glm-5.3"),
            row(20, "%odd"),
            row(30, "claude-opus"),
            row(40, "\\back"),
        ])
        .expect("insert");
    let mut prefix = Filter::new(all());
    prefix.q = Some("glm".into());
    assert_eq!(names(&home, prefix), ["glm-5.3"]);
    let mut percent = Filter::new(all());
    percent.q = Some("%".into());
    assert_eq!(names(&home, percent), ["%odd"]);
    let mut underscore = Filter::new(all());
    underscore.q = Some("_".into());
    assert_eq!(names(&home, underscore), Vec::<String>::new());
    let mut backslash = Filter::new(all());
    backslash.q = Some("\\".into());
    assert_eq!(names(&home, backslash), ["\\back"]);
    let mut hostile = Filter::new(all());
    hostile.q = Some("' OR 1=1 --".into());
    assert_eq!(names(&home, hostile), Vec::<String>::new());
    assert_eq!(everything(&open(&home)).len(), 4);
}

#[test]
fn x57_q_matches_a_project_after_a_slash() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut a = row(10, "in-huddle");
    a.project = Some("/Users/x/Playground/huddle".into());
    let mut b = row(20, "in-other");
    b.project = Some("/Users/x/Playground/other".into());
    let mut c = row(30, "mid-word");
    c.project = Some("/Users/x/Playground/xhuddle".into());
    history.insert(&[a, b, c]).expect("insert");
    let mut filter = Filter::new(all());
    filter.q = Some("hud".into());
    assert_eq!(names(&home, filter), ["in-huddle"]);
}
