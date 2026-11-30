#[path = "../../huddle-jobs/tests/support/mod.rs"]
mod support;

mod e2e_support;
use e2e_support::wait_drivers_done;

use huddle_jobs::model::*;
use huddle_jobs::store::JobStore;
use huddle_testkit::fake_harness::{FakeHarness, Mode};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};
use support::{Rig, rig};

const REPORT: &str = r#"{"summary":"Renamed foo","files":[],"open_items":[]}"#;

fn fake(r: &Rig, text: &str, exit: i32) -> String {
    FakeHarness::install(
        &r.home,
        "opencode",
        Mode::Jsonl {
            session: "ses_1".into(),
            text: text.into(),
        },
        exit,
        "boom\n",
    )
    .unwrap()
    .path()
    .to_string_lossy()
    .into_owned()
}

fn huddle(r: &Rig, bin: &str, args: &[&str]) -> Output {
    r.home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .current_dir(&r.repo)
        .env("HUDDLE_OPENCODE_BIN", bin)
        .output()
        .expect("run huddle")
}

fn job_id(stdout: &str) -> String {
    let first = stdout.lines().next().unwrap_or_default();
    first
        .strip_prefix("huddle job ")
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| panic!("no id in {first}"))
        .to_string()
}

#[test]
fn run_waits_and_prints_the_report_for_review() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let out = huddle(&r, &bin, &["run", "opencode", "Rename", "foo"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = job_id(&text);
    assert!(
        text.starts_with(&format!(
            "huddle job {id} started: Rename foo (opencode, write)"
        )),
        "{text}"
    );
    assert!(text.contains("Report\n  Renamed foo"), "{text}");
    let store = JobStore::for_repo(&r.paths, &r.repo);
    assert_eq!(store.get(&id).unwrap().state, JobState::AwaitingReview);
    wait_drivers_done(r.home.root());
}

#[test]
fn background_returns_at_once_and_the_job_still_lands() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let out = huddle(&r, &bin, &["run", "opencode", "--background", "Do it"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let id = job_id(&text);
    assert!(
        text.contains(&format!(
            "Running detached: /huddle:status shows it, /huddle:result {id} once it awaits review."
        )),
        "{text}"
    );
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let deadline = Instant::now() + Duration::from_secs(20);
    while store.get(&id).unwrap().state.is_active() {
        assert!(Instant::now() < deadline, "the driver never finished");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(store.get(&id).unwrap().state, JobState::AwaitingReview);
    wait_drivers_done(r.home.root());
}

#[test]
fn a_readonly_run_completes() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let out = huddle(&r, &bin, &["run", "opencode", "--readonly", "Audit", "it"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let job = store.get(&job_id(&text)).unwrap();
    assert_eq!(job.state, JobState::Completed);
    assert_eq!(job.access, Access::Readonly);
    wait_drivers_done(r.home.root());
}

#[test]
fn a_failed_harness_exits_3() {
    let r = rig();
    let bin = fake(&r, "no report", 5);
    let out = huddle(&r, &bin, &["run", "opencode", "task"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("failed"), "{text}");
    wait_drivers_done(r.home.root());
}

#[test]
fn an_unknown_harness_exits_2() {
    let r = rig();
    let out = huddle(&r, "/no/such", &["run", "nonesuch", "task"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "huddle: no harness named \"nonesuch\": /huddle:setup lists them"
    );
}

#[test]
fn a_harness_that_is_not_ready_exits_6_and_says_what_to_do() {
    let r = rig();
    let out = huddle(&r, "/no/such/opencode", &["run", "opencode", "task"]);
    assert_eq!(out.status.code(), Some(6));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("opencode is not ready") && err.contains("/huddle:setup opencode"),
        "{err}"
    );
}

#[test]
fn run_outside_a_repository_exits_1() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let outside = r.home.root().join("elsewhere");
    std::fs::create_dir(&outside).unwrap();
    let out = r
        .home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .args(["run", "opencode", "task"])
        .current_dir(&outside)
        .env("HUDDLE_OPENCODE_BIN", &bin)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("not a git repository") && err.contains("run git init"),
        "{err}"
    );
}

#[test]
fn x14_run_in_a_folder_with_no_commits_says_commit_once() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let fresh = r.home.root().join("no-commits");
    std::fs::create_dir(&fresh).unwrap();
    support::git(&fresh, &["init", "-q"]);
    let out = r
        .home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .args(["run", "opencode", "task"])
        .current_dir(&fresh)
        .env("HUDDLE_OPENCODE_BIN", &bin)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("huddle: no commits yet: commit once, then run"),
        "{err}"
    );
}

#[test]
fn usage_errors_exit_2() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    for args in [
        vec!["run"],
        vec!["run", "opencode"],
        vec!["run", "opencode", "--readonly", "--write", "x"],
        vec!["run", "opencode", "--bogus", "x"],
    ] {
        assert_eq!(huddle(&r, &bin, &args).status.code(), Some(2), "{args:?}");
    }
    let unknown = huddle(&r, &bin, &["run", "opencode", "--bogus", "x"]);
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("Unknown option '--bogus'"));
    let missing = huddle(&r, &bin, &["run", "opencode", "--effort"]);
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("Option '--effort <value>' argument missing")
    );
}

#[test]
fn a_closed_stdout_does_not_kill_the_run() {
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let mut child = r
        .home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .args(["run", "opencode", "--background", "task"])
        .current_dir(&r.repo)
        .env("HUDDLE_OPENCODE_BIN", &bin)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    assert!(child.wait().unwrap().success());
    wait_drivers_done(r.home.root());
}

#[test]
fn t3_a_readonly_run_that_changes_a_file_fails_with_exit_3() {
    let r = rig();
    let env = support::fake_harness_env_writing(&r, REPORT, "touched.txt");
    let bin = env.get("HUDDLE_OPENCODE_BIN").expect("bin").to_string();
    let out = huddle(&r, &bin, &["run", "opencode", "--readonly", "Audit", "it"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let job = store.get(&job_id(&text)).unwrap();
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(
        job.failure.as_deref(),
        Some("a readonly job changed files in the folder")
    );
    assert!(
        r.repo.join("touched.txt").exists(),
        "the folder is left as it is"
    );
    wait_drivers_done(r.home.root());
}

/// Starts a waiting `huddle run` whose harness sleeps first, breaks its job record with
/// `break_record` once the driver has moved it to running, and answers the run's exit code and
/// stderr, or None when it was still waiting after 40 s (then it is killed). The driver's claim
/// rewrites the record it read, so a record broken while the job is still queued can be
/// written back and the job then finishes normally; once it runs, the driver writes the record
/// again only after the harness exits.
fn s10_run_with_a_broken_record(break_record: fn(&std::path::Path)) -> Option<(i32, String)> {
    let r = rig();
    let real = fake(&r, REPORT, 0);
    let slow = r.home.root().join("slow-harness");
    huddle_testkit::script::write_executable(
        &slow,
        &format!("#!/bin/sh\nsleep 6\nexec '{real}' \"$@\"\n"),
    )
    .unwrap();
    let mut child = r
        .home
        .command(env!("CARGO_BIN_EXE_huddle"))
        .args(["run", "opencode", "Rename", "foo"])
        .current_dir(&r.repo)
        .env("HUDDLE_OPENCODE_BIN", &slow)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let deadline = Instant::now() + Duration::from_secs(10);
    let job = loop {
        if let Some(job) = store
            .list()
            .unwrap()
            .into_iter()
            .find(|job| job.state == JobState::Running)
        {
            break job;
        }
        assert!(Instant::now() < deadline, "the job did not start running");
        std::thread::sleep(Duration::from_millis(50));
    };
    break_record(&store.job_dir(&job.id).join("job.toml"));
    let deadline = Instant::now() + Duration::from_secs(40);
    let result = loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
            break Some((status.code().unwrap_or(-1), err));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    wait_drivers_done(r.home.root());
    result
}

#[test]
fn s10_a_waiting_run_whose_job_record_is_gone_exits_1() {
    let (code, err) = s10_run_with_a_broken_record(|path| std::fs::remove_file(path).unwrap())
        .expect("the run kept waiting for a record that is gone");
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with("huddle: "), "{err}");
}

#[test]
fn s10_a_waiting_run_whose_job_record_cannot_be_read_exits_1() {
    let (code, err) =
        s10_run_with_a_broken_record(|path| std::fs::write(path, "not toml [[[").unwrap())
            .expect("the run kept waiting for a record it cannot read");
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with("huddle: "), "{err}");
}

#[test]
fn s11_a_run_asks_the_harness_for_its_version_once() {
    let r = rig();
    let fake = FakeHarness::install(
        &r.home,
        "opencode",
        Mode::Jsonl {
            session: "ses_1".into(),
            text: REPORT.into(),
        },
        0,
        "",
    )
    .unwrap();
    let out = huddle(
        &r,
        &fake.path().to_string_lossy(),
        &["run", "opencode", "Rename", "foo"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_drivers_done(r.home.root());
    let calls = fake.calls().unwrap();
    let probes = calls
        .iter()
        .filter(|call| call.argv.iter().any(|arg| arg == "--version"))
        .count();
    assert_eq!(probes, 1, "{} calls in all", calls.len());
}

#[test]
fn s12_a_jobs_folder_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let r = rig();
    let bin = fake(&r, REPORT, 0);
    let out = huddle(
        &r,
        &bin,
        &["run", "--gate", "true", "opencode", "Rename", "foo"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wait_drivers_done(r.home.root());
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let job = store.list().unwrap().into_iter().next().unwrap();
    let mut seen = Vec::new();
    let mut folders = vec![store.job_dir(&job.id)];
    while let Some(dir) = folders.pop() {
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        seen.push(format!("{:o} {}", mode, dir.display()));
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                seen.push(format!("{:o} {}", mode, path.display()));
            }
        }
    }
    for name in [
        "job.toml",
        "checks.toml",
        "verification-1.toml",
        "driver.log",
        "attempt-1",
    ] {
        assert!(
            seen.iter().any(|line| line.ends_with(name)),
            "{name} missing: {seen:#?}"
        );
    }
    let open: Vec<&String> = seen
        .iter()
        .filter(|line| !line.starts_with("700 ") && !line.starts_with("600 "))
        .collect();
    assert!(open.is_empty(), "{open:#?}");
}

#[test]
fn s87_drive_refuses_a_job_folder_outside_the_jobs_folder() {
    let r = rig();
    let elsewhere = JobStore::at_root(r.home.root().join("elsewhere/jobs/repo-x"));
    elsewhere
        .create(&support::sample_job(
            &r,
            "s87d",
            Access::Write,
            JobState::Queued,
        ))
        .unwrap();
    let bin = fake(&r, REPORT, 0);
    let dir = elsewhere.job_dir("s87d");
    let out = huddle(&r, &bin, &["run", "--drive", dir.to_str().unwrap()]);
    wait_drivers_done(r.home.root());
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        elsewhere.get("s87d").unwrap().state,
        JobState::Queued,
        "nothing ran"
    );
}
