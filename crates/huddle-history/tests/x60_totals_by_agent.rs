mod common;

use common::*;
use huddle_history::{GroupBy, Row};
use huddle_testkit::temp_home::TempHome;

fn find<'a>(totals: &'a [huddle_history::Total], key: &str) -> &'a huddle_history::Total {
    totals
        .iter()
        .find(|t| t.key == key)
        .unwrap_or_else(|| panic!("no key {key:?} in {totals:?}"))
}

fn keys(totals: &[huddle_history::Total]) -> Vec<&str> {
    let mut keys: Vec<&str> = totals.iter().map(|t| t.key.as_str()).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn x60_a_subagent_row_keys_by_its_stored_agent() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[Row {
            session: Some("s1".into()),
            agent: Some("s1:a7".into()),
            ..row(1_000, "m")
        }])
        .expect("insert");
    let totals = history.totals(all(), GroupBy::Agent).expect("totals");
    assert_eq!(keys(&totals), ["s1:a7"]);
    assert_eq!(find(&totals, "s1:a7").n, 1);
}

#[test]
fn x60_a_row_with_no_agent_keys_to_its_session_main() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[
            Row {
                session: Some("s1".into()),
                ..row(1_000, "m")
            },
            Row {
                session: Some("s1".into()),
                agent: Some(String::new()),
                ..row(1_001, "m")
            },
        ])
        .expect("insert");
    let totals = history.totals(all(), GroupBy::Agent).expect("totals");
    assert_eq!(keys(&totals), ["s1:main"]);
    assert_eq!(find(&totals, "s1:main").n, 2);
}

#[test]
fn x60_a_row_with_no_session_and_no_agent_is_the_empty_key() {
    let home = TempHome::new();
    let mut history = open(&home);
    history.insert(&[row(1_000, "m")]).expect("insert");
    let totals = history.totals(all(), GroupBy::Agent).expect("totals");
    assert_eq!(keys(&totals), [""]);
    assert_eq!(find(&totals, "").n, 1);
}

#[test]
fn x60_agent_totals_sum_to_the_session_total() {
    let home = TempHome::new();
    let mut history = open(&home);
    let rows: Vec<Row> = (0..12u64)
        .map(|i| Row {
            session: Some("s1".into()),
            agent: match i % 3 {
                0 => None,
                1 => Some("s1:a1".into()),
                _ => Some("s1:a2".into()),
            },
            tokens_in: Some(10 + i),
            tokens_out: Some(i),
            ..row(1_000 + i, "m")
        })
        .collect();
    history.insert(&rows).expect("insert");
    let agents = history.totals(all(), GroupBy::Agent).expect("agents");
    assert_eq!(keys(&agents), ["s1:a1", "s1:a2", "s1:main"]);
    let session = history.totals(all(), GroupBy::Session).expect("session");
    let session = find(&session, "s1");
    assert_eq!(agents.iter().map(|t| t.n).sum::<u64>(), session.n);
    assert_eq!(agents.iter().map(|t| t.tok_in).sum::<u64>(), session.tok_in);
    assert_eq!(
        agents.iter().map(|t| t.tok_out).sum::<u64>(),
        session.tok_out
    );
}

#[test]
fn x133_a_stored_main_agent_and_a_null_agent_share_one_key() {
    let home = TempHome::new();
    let mut history = open(&home);
    history
        .insert(&[
            Row {
                session: Some("s1".into()),
                agent: Some("s1:main".into()),
                tokens_in: Some(10),
                tokens_out: Some(1),
                ..row(1_000, "m")
            },
            Row {
                session: Some("s1".into()),
                agent: None,
                tokens_in: Some(20),
                tokens_out: Some(2),
                ..row(1_001, "m")
            },
        ])
        .expect("insert");
    let totals = history.totals(all(), GroupBy::Agent).expect("totals");
    assert_eq!(keys(&totals), ["s1:main"]);
    let main = find(&totals, "s1:main");
    assert_eq!((main.n, main.tok_in, main.tok_out), (2, 30, 3));
}
