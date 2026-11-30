//! A tag publishes a release only from a commit that is on main and green in CI, whose tag
//! names the VERSION file, and whose binaries fit `release/size-limit` (ticket S54).

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

/// The text of each job under `jobs:`, by its id (the two-space-indented keys).
fn jobs(workflow: &str) -> Vec<(String, String)> {
    let body = workflow.split("\njobs:\n").nth(1).expect("a jobs: block");
    let mut found: Vec<(String, String)> = Vec::new();
    for line in body.lines() {
        let is_job = line.starts_with("  ")
            && !line.starts_with("   ")
            && line.trim_end().ends_with(':')
            && !line.trim_start().starts_with('#');
        if is_job {
            let id = line.trim().trim_end_matches(':').to_string();
            found.push((id, String::new()));
        } else if let Some((_, text)) = found.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    found
}

fn job<'a>(jobs: &'a [(String, String)], id: &str) -> &'a str {
    jobs.iter()
        .find(|(name, _)| name == id)
        .map(|(_, text)| text.as_str())
        .unwrap_or_else(|| panic!("release.yml has no job {id}"))
}

#[test]
fn s54_release_refuses_a_tag_off_main_not_green_or_too_big() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let jobs = jobs(&workflow);
    let guard = job(&jobs, "guard");
    assert!(
        guard.contains("git merge-base --is-ancestor \"$GITHUB_SHA\" origin/main"),
        "the guard does not check the commit is on main:\n{guard}"
    );
    assert!(
        guard.contains("actions/workflows/ci.yml/runs?head_sha=$GITHUB_SHA&status=success"),
        "the guard does not check CI passed on this commit:\n{guard}"
    );
    assert!(
        guard.contains("\"$TAG\" != \"v$version\""),
        "the guard does not check the tag names VERSION:\n{guard}"
    );
    assert!(
        guard.contains("actions: read") && !guard.contains(": write"),
        "the guard asks for more than it reads:\n{guard}"
    );
    assert!(
        job(&jobs, "build").contains("needs: guard"),
        "a build starts before the guard passes"
    );
    let publish = job(&jobs, "publish");
    let size = publish
        .find("huddle-release -- size dist/huddle-*")
        .expect("publish never checks the size limit");
    let attest = publish
        .find("attest-build-provenance")
        .expect("attest step");
    let create = publish.find("gh release create").expect("release step");
    assert!(
        size < attest && size < create,
        "the size check runs after the release is attested or published"
    );
}
