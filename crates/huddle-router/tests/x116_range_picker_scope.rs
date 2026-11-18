const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const ROUTER_JS: &str = include_str!("../src/dashboard/pages/router.js");
const HARNESSSES_JS: &str = include_str!("../src/dashboard/pages/harnesses.js");
const WORKTREES_JS: &str = include_str!("../src/dashboard/pages/worktrees.js");
const NEEDS_YOU_JS: &str = include_str!("../src/dashboard/pages/needs-you.js");

/// The page sources the RANGELESS list in core.js names, with each source.
/// A listed page this match does not know fails: add its source here.
fn rangeless_sources() -> Vec<(&'static str, &'static str)> {
    let start = CORE_JS
        .find("const RANGELESS=[")
        .expect("core.js declares the RANGELESS list");
    let body = &CORE_JS[start..];
    let close = body.find(']').expect("the RANGELESS list closes");
    body["const RANGELESS=[".len()..close]
        .split(',')
        .map(|id| {
            let id = id.trim().trim_matches('\'');
            let src = match id {
                "router" => ROUTER_JS,
                "harnesses" => HARNESSSES_JS,
                "worktrees" => WORKTREES_JS,
                "needs-you" => NEEDS_YOU_JS,
                other => {
                    panic!("RANGELESS names page {other}, whose source the test does not read")
                }
            };
            (id, src)
        })
        .collect()
}

#[test]
fn x116_pages_without_a_range_list_is_declared() {
    let pages = rangeless_sources();
    assert!(
        !pages.is_empty(),
        "RANGELESS names the pages that ignore the range"
    );
    for (id, src) in pages {
        let registered =
            src.contains(&format!("PAGES.{id}={{")) || src.contains(&format!("PAGES['{id}']={{"));
        assert!(
            registered,
            "RANGELESS names page {id}, which PAGES does not register"
        );
        for read in ["rangeQuery(", "rangeText(", "liveRange("] {
            assert!(
                !src.contains(read),
                "page {id} reads the range through {read}; it does not belong in RANGELESS"
            );
        }
    }
}

#[test]
fn x116_the_bar_is_empty_on_those_pages() {
    let start = CORE_JS
        .find("function renderRangeBar()")
        .expect("core.js defines renderRangeBar");
    let body = &CORE_JS[start..];
    let close = body.find("\nfunction ").unwrap_or(body.len());
    let render = &body[..close];
    assert!(
        render.contains("RANGELESS.includes(page)"),
        "renderRangeBar empties the bar on pages that ignore the range"
    );
}
