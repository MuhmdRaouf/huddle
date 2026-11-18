//! X118: a `hide-sm` column stays out of a phone card, and every card label is plain text.

use huddle_router::dashboard::PAGE;

const STYLE: &str = include_str!("../src/dashboard/style.css");
const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const PAGES: [&str; 14] = [
    include_str!("../src/dashboard/pages/needs-you.js"),
    include_str!("../src/dashboard/pages/overview.js"),
    include_str!("../src/dashboard/pages/sessions.js"),
    include_str!("../src/dashboard/pages/agents.js"),
    include_str!("../src/dashboard/pages/requests.js"),
    include_str!("../src/dashboard/pages/errors.js"),
    include_str!("../src/dashboard/pages/models.js"),
    include_str!("../src/dashboard/pages/providers.js"),
    include_str!("../src/dashboard/pages/usage.js"),
    include_str!("../src/dashboard/pages/projects.js"),
    include_str!("../src/dashboard/pages/worktrees.js"),
    include_str!("../src/dashboard/pages/jobs.js"),
    include_str!("../src/dashboard/pages/harnesses.js"),
    include_str!("../src/dashboard/pages/router.js"),
];

/// The `{...}` text of every column whose `label` holds HTML. Such a column must also carry a
/// plain `lab`, or the phone card prints the literal tag text.
fn html_label_columns(src: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = src[from..].find("label:'<") {
        let Some(open) = src[..from + at].rfind('{').map(|p| p + 1) else {
            break;
        };
        let mut depth = 1usize;
        let mut end = src.len();
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        found.push(src[open..end].to_string());
        from += at + "label:'<".len();
    }
    found
}

#[test]
fn x118_a_fold_does_not_show_hide_sm_cells() {
    assert!(
        !STYLE.contains("table.fold td.hide-sm"),
        "a fold must not turn a hide-sm cell back on"
    );
    assert!(
        STYLE.contains("table.fold tr td.hide-sm{display:none}"),
        "the fold keeps the author's secondary columns out of the card, past table.fold td"
    );
}

#[test]
fn x118_card_labels_are_plain_text() {
    assert!(
        CORE_JS.contains("c.lab||c.label"),
        "the phone card label prefers the column's plain lab"
    );
    assert!(
        PAGE.contains("c.lab||c.label"),
        "the joined page carries it"
    );
    for (i, src) in PAGES.iter().enumerate() {
        for col in html_label_columns(src) {
            assert!(
                col.contains("lab:'"),
                "page {i}: a column whose label is HTML must carry a plain lab: {col}"
            );
        }
    }
}
