//! The Jobs page and the sidebar badge say where a job runs and what the badge counts.

use huddle_router::dashboard::PAGE;

const JOBS_JS: &str = include_str!("../src/dashboard/pages/jobs.js");

#[test]
fn x117_the_jobs_head_does_not_claim_a_worktree() {
    assert!(
        !JOBS_JS.contains("own worktree"),
        "the Jobs head claims each job runs in its own worktree; huddle makes no worktree, a job runs in the caller's folder or the one --dir names"
    );
}

#[test]
fn x117_the_badge_title_says_unfinished() {
    let line = PAGE
        .lines()
        .find(|l| l.contains("case 'jobs':"))
        .expect("the jobs badge line");
    assert!(
        line.contains("running or waiting for review"),
        "the jobs badge title names what its count holds: delegated jobs running or waiting for review"
    );
}
