//! S35: the Overview's change badge says nothing when the last third of the range has no value
//! (a latency with no requests is unknown), instead of "↓ 100%" drawn as an improvement. A count
//! that fell to 0 still reads as a 100% drop.

mod page_js;

fn delta(cur: &str, prev: &str, good_up: &str) -> String {
    let script = format!(
        "{num}\n{delta}\nconsole.log(JSON.stringify(deltaH({cur},{prev},{good_up})));\n",
        num = page_js::line("const num="),
        delta = page_js::line("function deltaH("),
    );
    page_js::run(&script)
        .as_str()
        .expect("deltaH answers text")
        .to_owned()
}

#[test]
fn s35_no_latency_in_the_last_third_shows_no_change() {
    assert_eq!(
        delta("null", "250", "false"),
        "",
        "no latency is unknown, not 100% faster"
    );
}

#[test]
fn s35_a_count_that_fell_to_zero_still_reads_a_drop() {
    let text = delta("0", "40", "true");
    assert!(text.contains("↓ 100%"), "{text}");
}
