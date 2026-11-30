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
    let build = job(&jobs, "build");
    assert!(
        build.contains("huddle-release -- size \"dist/$ASSET\""),
        "a build does not check its binary against the size limit:\n{build}"
    );
    assert!(
        job(&jobs, "attest").contains("needs: build")
            && job(&jobs, "publish").contains("needs: attest"),
        "a binary is attested or published before every build has passed the size check"
    );
}

/// The attestation runs in its own job that downloads the built binaries and attests them: it
/// alone holds `id-token` and `attestations`, and runs no cargo (ticket S75).
#[test]
fn s75_the_attestation_runs_in_its_own_job_without_cargo() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let jobs = jobs(&workflow);
    let attest = job(&jobs, "attest");
    assert!(attest.contains("actions/download-artifact@"), "{attest}");
    assert!(attest.contains("attest-build-provenance@"), "{attest}");
    assert!(attest.contains("subject-path: dist/huddle-*"), "{attest}");
    assert!(attest.contains("id-token: write") && attest.contains("attestations: write"));
    assert!(
        !attest.contains("cargo"),
        "the attest job runs cargo:\n{attest}"
    );
    assert!(!attest.contains("contents: write"), "{attest}");
    let top = workflow
        .split("\njobs:\n")
        .next()
        .expect("the top of the workflow");
    assert!(
        !top.contains("id-token") && !top.contains("attestations"),
        "the top-level permissions let every job attest:\n{top}"
    );
    for (id, text) in &jobs {
        if id != "attest" {
            assert!(
                !text.contains("id-token:") && !text.contains("attestations:"),
                "job {id} can attest:\n{text}"
            );
        }
    }
}
