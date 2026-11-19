// X120: a table wider than its card shows that it scrolls.
// A `.tbl` whose content overflows carries the fade on the cut edge, and the fade
// lifts once the table is scrolled to its end.

const STYLE_CSS: &str = include_str!("../src/dashboard/style.css");
const CORE_JS: &str = include_str!("../src/dashboard/core.js");

#[test]
fn x120_the_style_has_the_fade() {
    assert!(
        STYLE_CSS.contains(".tbl.more"),
        "the fade sits on .tbl.more so a cut edge says more exists"
    );
    assert!(
        STYLE_CSS.contains(".tbl.more.end"),
        "the fade lifts when the table is scrolled to its end"
    );
}

#[test]
fn x120_core_marks_scroll() {
    assert!(
        CORE_JS.contains("function markScroll"),
        "one marker decides more and end for a .tbl"
    );
    let refresh = CORE_JS
        .lines()
        .find(|l| l.contains("function refresh()"))
        .expect("the refresh function");
    assert!(
        refresh.contains("markScroll("),
        "refresh marks the tables it walks: {refresh}"
    );
}
