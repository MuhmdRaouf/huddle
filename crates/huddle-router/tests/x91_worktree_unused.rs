const CORE_JS: &str = include_str!("../src/dashboard/core.js");
const WORKTREES_JS: &str = include_str!("../src/dashboard/pages/worktrees.js");

#[test]
fn x91_changes_keep_a_worktree_in_use() {
    let rule = CORE_JS
        .lines()
        .find(|line| line.contains("w.stale="))
        .expect("core.js computes the worktree unused flag");
    assert!(
        rule.contains("w.changes>0"),
        "a worktree with uncommitted changes is never marked unused: {rule}"
    );
}

#[test]
fn x91_the_label_names_its_rule() {
    assert!(
        WORKTREES_JS.contains("Unused"),
        "the pill and the chip say Unused"
    );
    assert!(
        !WORKTREES_JS.contains("Stale"),
        "the label no longer reads Stale"
    );
    assert!(
        !WORKTREES_JS.contains("No session"),
        "the pill names the rule, not the missing session"
    );
    assert!(
        WORKTREES_JS.contains(" unused (no session, last commit 5 days ago or more)"),
        "the header counts N unused and names its rule"
    );
}
