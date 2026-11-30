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
            && job(&jobs, "publish")
                .lines()
                .any(|line| line.trim().starts_with("needs:") && line.contains("attest")),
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
    assert!(
        !top_permissions_can_attest(&workflow),
        "the top-level permissions let every job attest:\n{}",
        top_permissions(&workflow)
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

/// The top-level `permissions:` block: its line and every line under it, up to the next line
/// that starts at column 0.
fn top_permissions(workflow: &str) -> String {
    let mut block = Vec::new();
    for line in workflow.lines() {
        if block.is_empty() {
            if line.starts_with("permissions:") {
                block.push(line);
            }
        } else if line.starts_with(|c: char| !c.is_whitespace()) {
            break;
        } else {
            block.push(line);
        }
    }
    block.join("\n")
}

/// Whether the top-level `permissions:` block grants `id-token` or `attestations` to every job.
fn top_permissions_can_attest(workflow: &str) -> bool {
    let block = top_permissions(workflow);
    block.contains("id-token") || block.contains("attestations")
}

#[test]
fn c04_a_header_comment_naming_attestations_is_not_a_grant() {
    let read_only = "name: Release\n\n# Publishes the binaries and their attestations.\n\non:\n  push:\n    tags: [\"v*\"]\n\npermissions:\n  contents: read\n\njobs:\n  attest:\n    permissions:\n      attestations: write\n";
    assert!(!top_permissions_can_attest(read_only), "{read_only}");
    let granted = "name: Release\n\non:\n  push:\n    tags: [\"v*\"]\n\npermissions:\n  contents: read\n  attestations: write\n\njobs:\n  build:\n    runs-on: ubuntu-26.04\n";
    assert!(top_permissions_can_attest(granted), "{granted}");
}

/// The only top-level keys; `env:` and `defaults:` would reach every job.
const TOP_KEYS: [&str; 5] = ["name", "on", "concurrency", "permissions", "jobs"];

/// The only grants above read: attest's two and publish's one.
const WRITES: [(&str, &str); 3] = [
    ("attest", "id-token: write"),
    ("attest", "attestations: write"),
    ("publish", "contents: write"),
];

/// The only actions the two writing jobs may use.
const WRITING_JOB_ACTIONS: [&str; 2] = [
    "actions/download-artifact@",
    "actions/attest-build-provenance@",
];

/// The attest job, comment and blank lines left out. A change to it is a change to this text.
const ATTEST: &str = r##"    name: "Release: attest the binaries"
    needs: build
    runs-on: ubuntu-26.04
    permissions:
      contents: read
      id-token: write # the build-provenance attestation
      attestations: write
    timeout-minutes: 10
    outputs:
      digests: ${{ steps.digests.outputs.sums }}
    steps:
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          pattern: release-*
          merge-multiple: true
          path: dist
      - name: Record the digests of the binaries it attests
        id: digests
        working-directory: dist
        run: |
          {
            echo 'sums<<SUMS_END'
            sha256sum huddle-* | LC_ALL=C sort -k2,2
            echo 'SUMS_END'
          } >> "$GITHUB_OUTPUT"
      - name: Attest the assets' build provenance
        uses: actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2
        with:
          subject-path: dist/huddle-*"##;

/// The publish job, comment and blank lines left out. A change to it is a change to this text.
const PUBLISH: &str = r##"    name: "Release: huddle"
    needs: [attest, notes]
    runs-on: ubuntu-26.04
    permissions:
      contents: write # the release
    timeout-minutes: 10
    steps:
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          pattern: release-*
          merge-multiple: true
          path: dist
      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          name: notes
          path: dist
      - name: Write SHA256SUMS and check it against the attested digests and the notes
        working-directory: dist
        env:
          ATTESTED: ${{ needs.attest.outputs.digests }}
        run: |
          sha256sum huddle-* | LC_ALL=C sort -k2,2 > SHA256SUMS
          if ! printf '%s\n' "$ATTESTED" | cmp -s - SHA256SUMS; then
            echo "the binaries differ from the ones the attest job attested" >&2
            exit 1
          fi
          while read -r line; do
            if ! grep -qxF "$line" NOTES.md; then
              echo "NOTES.md does not carry the checksum line: $line" >&2
              exit 1
            fi
          done < SHA256SUMS
      - name: Publish the release
        env:
          GH_TOKEN: ${{ github.token }}
          TAG: ${{ github.ref_name }}
        run: |
          version=${TAG#v}
          gh release create "$TAG" dist/huddle-* dist/SHA256SUMS --repo "$GITHUB_REPOSITORY" --title "huddle $version" --notes-file dist/NOTES.md"##;

/// A job's lines without comment and blank lines.
fn code_lines(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The scope lines of the `permissions:` block that starts after `head` in `lines`, comment
/// lines left out and a trailing comment cut.
fn grants<'a>(lines: &[&'a str], head: usize, indent: usize) -> Vec<&'a str> {
    lines[head + 1..]
        .iter()
        .take_while(|line| {
            line.trim().is_empty()
                || line.trim_start().starts_with('#')
                || line.len() - line.trim_start().len() > indent
        })
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .map(|line| line.split(" #").next().unwrap_or_default().trim())
        .collect()
}

/// The faults of the rule "only attest and publish can write, and they run nothing but the text
/// this test holds". Permissions are an allowlist: the top level and every job name their own
/// block, and each grant is `<scope>: read` except the three writes in WRITES.
fn write_faults(workflow: &str) -> Vec<String> {
    let mut faults = Vec::new();
    let lines: Vec<&str> = workflow.lines().collect();
    for line in &lines {
        let comment = line.trim_start().starts_with('#');
        if !line.is_empty() && !line.starts_with(' ') && !comment {
            let key = line.split(':').next().unwrap_or_default();
            if !TOP_KEYS.contains(&key) || !line.contains(':') {
                faults.push(format!(
                    "top-level line {line:?} is not one of {TOP_KEYS:?}"
                ));
            }
        }
    }
    let heads: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("permissions:"))
        .collect();
    let top_ok = heads.len() == 1
        && lines[heads[0]] == "permissions:"
        && grants(&lines, heads[0], 0) == ["contents: read"];
    if !top_ok {
        faults.push("the top level does not grant exactly contents: read".to_string());
    }
    let body = workflow.split("\njobs:\n").nth(1).unwrap_or_default();
    for line in body.lines() {
        let depth = line.len() - line.trim_start().len();
        let comment = line.trim_start().starts_with('#');
        let job_key = line.len() > 3
            && line.ends_with(':')
            && line[2..line.len() - 1]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if depth == 2 && !comment && !job_key {
            faults.push(format!("line {line:?} is not a plain job key"));
        }
    }
    for (id, text) in jobs(workflow) {
        let job_lines: Vec<&str> = text.lines().collect();
        let indent = |line: &str| line.len() - line.trim_start().len();
        let mut code = job_lines
            .iter()
            .copied()
            .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
        if code.next().is_some_and(|first| indent(first) != 4) || code.any(|line| indent(line) < 4)
        {
            faults.push(format!("job {id} does not keep its keys at four spaces"));
        }
        // Any spelling of the key counts: quoted, `? permissions`, or `permissions :`.
        let heads: Vec<usize> = (0..job_lines.len())
            .filter(|&i| {
                indent(job_lines[i]) == 4
                    && job_lines[i]
                        .trim_start_matches([' ', '"', '\'', '?'])
                        .starts_with("permissions")
            })
            .collect();
        if heads.len() != 1 || job_lines[heads[0]] != "    permissions:" {
            faults.push(format!("job {id} does not name its own permissions block"));
        } else {
            for grant in grants(&job_lines, heads[0], 4) {
                let read = grant.strip_suffix(": read").is_some_and(|scope| {
                    !scope.is_empty() && scope.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                });
                if !read && !WRITES.contains(&(id.as_str(), grant)) {
                    faults.push(format!("job {id} grants {grant:?}"));
                }
            }
        }
        if job_lines.iter().any(|line| line.starts_with("    uses:")) {
            faults.push(format!("job {id} runs a whole workflow"));
        }
        let golden = match id.as_str() {
            "attest" => Some(ATTEST),
            "publish" => Some(PUBLISH),
            _ => None,
        };
        if let Some(golden) = golden {
            for line in &job_lines {
                let step = line.trim_start().trim_start_matches("- ");
                let action = step.strip_prefix("uses:").map(str::trim);
                if let Some(action) = action.filter(|action| {
                    !WRITING_JOB_ACTIONS
                        .iter()
                        .any(|allowed| action.starts_with(allowed))
                }) {
                    faults.push(format!("job {id} uses {action}"));
                }
            }
            if code_lines(&text) != golden {
                faults.push(format!("job {id} differs from the text the test holds"));
            }
        }
    }
    for id in ["attest", "publish"] {
        if !jobs(workflow).iter().any(|(name, _)| name == id) {
            faults.push(format!("no job {id}"));
        }
    }
    faults
}

/// Only attest and publish can write, and they run only the text this test holds: the release
/// notes are built in a read-only job, and `publish` only downloads the assets and the notes and
/// creates the release (ticket S88).
#[test]
fn s88_no_job_that_can_write_runs_repo_code() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    assert_eq!(write_faults(&workflow), Vec::<String>::new());
    let jobs = jobs(&workflow);
    let publish = job(&jobs, "publish");
    assert!(publish.contains("contents: write"), "{publish}");
    assert!(publish.contains("--notes-file dist/NOTES.md"), "{publish}");
    assert!(
        job(&jobs, "notes").contains("huddle-release -- notes"),
        "the notes are not built in their own job"
    );
}

/// Each evasion, made on a copy of the workflow text (never the file): the rule must find a fault
/// in every one. The cases cover a write in another spelling, an inherited or missing grant, repo
/// code fetched or started in a writing job, and settings that reach every job.
#[test]
fn s88_the_write_rule_sees_every_evasion() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let notes_head = "    name: \"Release: the notes\"\n    # After attest: no cargo runs while attest downloads and attests the binaries.\n    needs: [build, attest]\n    runs-on: ubuntu-26.04\n    permissions:\n      contents: read\n";
    let notes_with = |permissions: &str| {
        notes_head.replace("    permissions:\n      contents: read\n", permissions)
    };
    let cases: Vec<(&str, String, String)> = vec![
        ("write-all on build", "    needs: guard\n".into(), "    needs: guard\n    permissions: write-all\n".into()),
        ("an inherited top-level write", "\npermissions:\n  contents: read\n".into(), "\npermissions:\n  contents: write\n".into()),
        ("a checkout in publish", "      - name: Publish the release\n".into(), "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n      - name: Publish the release\n".into()),
        ("a quoted write on notes", notes_head.into(), notes_with("    permissions:\n      contents: \"write\"\n")),
        ("the top-level permissions removed", "\npermissions:\n  contents: read\n".into(), "\n".into()),
        ("a built binary run inside publish's script", "          version=${TAG#v}\n".into(), "          version=${TAG#v}\n          ./dist/huddle-linux-amd64 --version\n".into()),
        ("gh repo clone in publish", "          version=${TAG#v}\n".into(), "          version=${TAG#v}\n          gh repo clone \"$GITHUB_REPOSITORY\" src\n".into()),
        ("a job-level local workflow on publish", "    name: \"Release: huddle\"\n".into(), "    name: \"Release: huddle\"\n    uses: ./.github/workflows/ci.yml\n".into()),
        ("a comment in place of notes' permissions", notes_head.into(), notes_with("    # permissions:\n")),
        ("write-all on notes in one line", notes_head.into(), notes_with("    permissions: write-all\n")),
        ("a flow-map grant on publish", "    permissions:\n      contents: write # the release\n".into(), "    permissions: {contents: write, id-token: write}\n".into()),
        ("a built binary as publish's shell", "      - name: Publish the release\n".into(), "      - name: Publish the release\n        shell: dist/huddle-linux-amd64 {0}\n".into()),
        ("NOTES.md sourced through BASH_ENV in publish", "          ATTESTED: ${{ needs.attest.outputs.digests }}\n".into(), "          ATTESTED: ${{ needs.attest.outputs.digests }}\n          BASH_ENV: NOTES.md\n".into()),
        ("a checkout in attest", "      digests: ${{ steps.digests.outputs.sums }}\n    steps:\n".into(), "      digests: ${{ steps.digests.outputs.sums }}\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n".into()),
        ("top-level defaults that reach every job", "\njobs:\n".into(), "\ndefaults:\n  run:\n    shell: dist/huddle-linux-amd64 {0}\n\njobs:\n".into()),
        ("a top-level env that reaches every job", "\njobs:\n".into(), "\nenv:\n  BASH_ENV: dist/NOTES.md\n\njobs:\n".into()),
        ("a job written as a one-line map", "\n  build:\n".into(), "\n  evil: {runs-on: ubuntu-26.04, permissions: write-all, steps: [{run: ./x}]}\n  build:\n".into()),
        ("an extra write grant on notes", notes_head.into(), notes_with("    permissions:\n      contents: read\n      id-token: write\n")),
        ("read-all on publish in one line", "    permissions:\n      contents: write # the release\n".into(), "    permissions: read-all\n".into()),
        ("a second permissions key on publish", "    timeout-minutes: 10\n    steps:\n      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2\n        with:\n          pattern: release-*\n          merge-multiple: true\n          path: dist\n      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2\n".into(), "    timeout-minutes: 10\n    permissions:\n      id-token: write\n    steps:\n      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2\n        with:\n          pattern: release-*\n          merge-multiple: true\n          path: dist\n      - uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2\n".into()),
        ("a quoted permissions key on notes beside the plain one", notes_head.into(), notes_with("    permissions:\n      contents: read\n    \"permissions\": write-all\n")),
    ];
    let mut missed = Vec::new();
    for (case, from, to) in &cases {
        assert!(
            workflow.contains(from.as_str()),
            "{case}: the anchor is not in the workflow"
        );
        let text = workflow.replacen(from.as_str(), to, 1);
        if write_faults(&text).is_empty() {
            missed.push(*case);
        }
    }
    let tails = [
        (
            "top-level defaults after the jobs",
            "\ndefaults:\n  run:\n    shell: dist/huddle-linux-amd64 {0}\n",
        ),
        (
            "a new job that writes",
            "\n  sneak:\n    runs-on: ubuntu-26.04\n    timeout-minutes: 10\n    permissions:\n      contents: write\n    steps:\n      - run: echo\n",
        ),
        (
            "a job with its keys at three spaces behind a fake permissions block",
            "\n  sneak:\n   concurrency: |\n    permissions:\n      contents: read\n   runs-on: ubuntu-26.04\n   timeout-minutes: 10\n   permissions: write-all\n   steps:\n    - run: cargo run -q --locked -p huddle-release -- size x\n",
        ),
    ];
    for (case, tail) in tails {
        if write_faults(&format!("{workflow}{tail}")).is_empty() {
            missed.push(case);
        }
    }
    assert!(missed.is_empty(), "the rule does not see: {missed:#?}");
}

/// Publish creates the release only when each binary's sha256 equals the digest the attest job
/// recorded, read from the job's outputs through env, never interpolated in a script, and when
/// the notes carry the same checksums.
#[test]
fn s88_publish_checks_the_binaries_against_the_attested_digests() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let jobs = jobs(&workflow);
    let attest = job(&jobs, "attest");
    assert!(
        attest.contains("digests: ${{ steps.digests.outputs.sums }}"),
        "the attest job records no digests:\n{attest}"
    );
    let publish = job(&jobs, "publish");
    assert!(
        publish.contains("ATTESTED: ${{ needs.attest.outputs.digests }}"),
        "publish does not read the attested digests through env:\n{publish}"
    );
    let check = publish
        .find("printf '%s\\n' \"$ATTESTED\" | cmp -s - SHA256SUMS")
        .expect("publish never compares its binaries with the attested digests");
    let create = publish.find("gh release create").expect("release step");
    assert!(check < create, "the digest check runs after the release");
    for line in publish.lines().filter(|line| line.contains("${{")) {
        let key = line.trim().split(':').next().unwrap_or_default();
        assert!(
            ["ATTESTED", "GH_TOKEN", "TAG"].contains(&key),
            "a value is interpolated outside env: {line}"
        );
    }
    assert!(
        publish.contains("grep -qxF \"$line\" NOTES.md"),
        "publish does not check the notes carry its checksums"
    );
}
