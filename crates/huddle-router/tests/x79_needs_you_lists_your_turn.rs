//! A session in `your_turn` waits for the user's next message: Needs you lists it in a
//! "Your turn" group, with its wait time and an Open session button.

const NEEDS_JS: &str = include_str!("../src/dashboard/pages/needs-you.js");

#[test]
fn x79_there_is_a_your_turn_group() {
    assert!(
        NEEDS_JS.contains("['yourturn','Your turn']"),
        "NEED_GROUPS has a Your turn group"
    );
}

#[test]
fn x79_a_your_turn_session_becomes_an_item() {
    assert!(
        NEEDS_JS.contains("s.state==='your_turn'"),
        "the items pick up your_turn sessions"
    );
    assert!(
        NEEDS_JS.contains("g:'yourturn'"),
        "the item lands in the Your turn group"
    );
}

#[test]
fn x79_rows_without_a_time_sort_last() {
    assert!(
        NEEDS_JS.contains("(a.since==null)-(b.since==null)"),
        "rows with no time sort after rows with one, inside one severity"
    );
}
