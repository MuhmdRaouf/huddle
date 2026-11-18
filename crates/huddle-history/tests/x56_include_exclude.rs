mod common;

use common::*;
use huddle_history::{Filter, StatusClass, Values};
use huddle_testkit::temp_home::TempHome;

fn names(rows: &[huddle_history::Row]) -> Vec<String> {
    let mut names: Vec<String> = rows.iter().map(|r| r.model.clone()).collect();
    names.sort();
    names
}

fn search(home: &TempHome, filter: Filter) -> Vec<String> {
    names(&open(home).search(filter, page(50, 0)).expect("search").rows)
}

#[test]
fn x56_include_keeps_only_the_listed_values() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[row(10, "a"), row(20, "b"), row(30, "c")])
        .expect("insert");
    let mut filter = Filter::new(all());
    filter.model = Values {
        include: vec!["a".into(), "c".into()],
        exclude: vec![],
    };
    assert_eq!(search(&home, filter), ["a", "c"]);
}

#[test]
fn x56_exclude_keeps_rows_with_no_value() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut with_agent = row(10, "has-a");
    with_agent.agent = Some("a".into());
    let mut other = row(20, "has-b");
    other.agent = Some("b".into());
    history
        .insert(&[with_agent, other, row(30, "none")])
        .expect("insert");
    let mut filter = Filter::new(all());
    filter.agent = Values {
        include: vec![],
        exclude: vec!["a".into()],
    };
    assert_eq!(search(&home, filter), ["has-b", "none"]);
}

#[test]
fn x56_status_classes_combine() {
    let home = TempHome::new();
    let mut history = open(&home);
    let mut error = row(10, "error");
    error.status = 500;
    let mut left = row(20, "left");
    left.status = 499;
    history
        .insert(&[error, left, row(30, "ok")])
        .expect("insert");

    let mut filter = Filter::new(all());
    filter.status = Values {
        include: vec![StatusClass::Ok, StatusClass::Error],
        exclude: vec![],
    };
    assert_eq!(search(&home, filter), ["error", "ok"]);

    let mut filter = Filter::new(all());
    filter.status = Values {
        include: vec![],
        exclude: vec![StatusClass::Error, StatusClass::ClientLeft],
    };
    assert_eq!(search(&home, filter), ["ok"]);

    let mut filter = Filter::new(all());
    filter.status = Values::is(StatusClass::Error);
    assert_eq!(search(&home, filter), ["error"]);
}

#[test]
fn x56_a_value_with_sql_characters_is_data() {
    let home = TempHome::new();
    let mut history = open(&home);
    let evil = "x' OR '1'='1";
    history
        .insert(&[row(10, evil), row(20, "plain")])
        .expect("insert");
    let mut filter = Filter::new(all());
    filter.model = Values::is(evil.to_string());
    assert_eq!(search(&home, filter), [evil]);
    let mut filter = Filter::new(all());
    filter.model = Values {
        include: vec![],
        exclude: vec![evil.to_string()],
    };
    assert_eq!(search(&home, filter), ["plain"]);
    assert_eq!(everything(&open(&home)).len(), 2);
}
