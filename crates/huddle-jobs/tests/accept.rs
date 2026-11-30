mod support;

use huddle_jobs::accept::{AcceptError, accept};
use huddle_jobs::git::{self, GitError};
use huddle_jobs::model::*;
use huddle_jobs::store::JobStore;
use huddle_testkit::script::write_executable;
use support::{Rig, git as run, rig, sample_job, write};

/// A write job awaiting review: stored, its folder the rig's repository.
fn ready_job(r: &Rig, id: &str) -> (JobStore, Job) {
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let mut job = sample_job(r, id, Access::Write, JobState::AwaitingReview);
    job.attempts.push(Attempt {
        n: 1,
        kind: AttemptKind::Initial,
        prompt: "p".into(),
        feedback: None,
        session_id: Some("s".into()),
        started_at: "t".into(),
        ended_at: Some("t".into()),
        outcome: Some(AttemptOutcome::Completed),
        report: Some(Report {
            summary: "Renamed foo".into(),
            files: vec![],
            open_items: vec![],
        }),
        report_text: None,
    });
    let job = store.create(&job).unwrap();
    (store, job)
}

#[test]
fn accept_commits_on_the_current_branch_of_the_folder() {
    let r = rig();
    let (store, _) = ready_job(&r, "j1");
    write(&r.repo, "a.txt", "changed\n");
    let outcome = accept(&store, "j1", &r.env).unwrap();
    let head = git::head_sha(&r.repo).unwrap();
    assert_eq!(outcome.commit.as_deref(), Some(head.as_str()));
    assert_eq!(
        run(&r.repo, &["log", "-1", "--format=%B"]),
        "Do the thing\n\nRenamed foo"
    );
    assert_eq!(run(&r.repo, &["branch", "--show-current"]), "main");
    assert_eq!(outcome.job.state, JobState::Accepted);
    let decision = outcome.job.decision.as_ref().unwrap();
    assert_eq!(decision.kind, JobState::Accepted);
    assert_eq!(decision.commit.as_deref(), Some(head.as_str()));
    assert_eq!(
        run(&r.repo, &["worktree", "list"]).lines().count(),
        1,
        "no worktree is made or kept"
    );
}

#[test]
fn the_commit_message_carries_no_attribution_trailer() {
    let r = rig();
    let (store, _) = ready_job(&r, "j2");
    write(&r.repo, "a.txt", "changed\n");
    accept(&store, "j2", &r.env).unwrap();
    let body = run(&r.repo, &["log", "-1", "--format=%B"]);
    assert!(!body.contains("Worked-by"), "{body}");
    assert!(!body.contains("Co-authored"), "{body}");
}

#[test]
fn t3_accept_commits_in_a_linked_worktree_the_session_made() {
    let r = rig();
    let wt = r.home.root().join("session-wt");
    run(
        &r.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "session",
            wt.to_str().unwrap(),
        ],
    );
    let wt = wt.canonicalize().unwrap();
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let mut job = sample_job(&r, "j3", Access::Write, JobState::AwaitingReview);
    job.dir = wt.to_string_lossy().into_owned();
    job.base_branch = Some("session".into());
    store.create(&job).unwrap();
    write(&wt, "from-job.txt", "job\n");
    let outcome = accept(&store, "j3", &r.env).unwrap();
    assert_eq!(outcome.commit, Some(git::head_sha(&wt).unwrap()));
    assert_eq!(run(&wt, &["log", "-1", "--format=%s"]), "Do the thing");
    assert!(!r.repo.join("from-job.txt").exists());
    assert_eq!(run(&r.repo, &["branch", "--show-current"]), "main");
}

#[test]
fn after_a_clean_start_a_file_the_job_did_not_name_is_committed_with_the_rest() {
    let r = rig();
    let (store, _) = ready_job(&r, "j5");
    write(&r.repo, "other.txt", "from job\n");
    write(&r.repo, "a.txt", "dirty before the job\n");
    accept(&store, "j5", &r.env).unwrap();
    assert_eq!(run(&r.repo, &["status", "--porcelain"]), "");
}

#[test]
fn accept_refuses_when_the_user_switched_branches() {
    let r = rig();
    let (store, _) = ready_job(&r, "j7");
    write(&r.repo, "a.txt", "from job\n");
    run(&r.repo, &["checkout", "-q", "-b", "other"]);
    let err = accept(&store, "j7", &r.env).unwrap_err();
    assert_eq!(
        err,
        AcceptError::Git(GitError::WrongBranch {
            expected: "main".into(),
            actual: "other".into()
        })
    );
    assert_eq!(store.get("j7").unwrap().state, JobState::AwaitingReview);
}

#[test]
fn accept_of_a_job_that_changed_nothing_records_no_commit() {
    let r = rig();
    let (store, _job) = ready_job(&r, "j8");
    let head = git::head_sha(&r.repo).unwrap();
    let outcome = accept(&store, "j8", &r.env).unwrap();
    assert_eq!(outcome.commit, None);
    assert_eq!(git::head_sha(&r.repo).unwrap(), head);
    assert_eq!(outcome.job.state, JobState::Accepted);
    assert_eq!(outcome.job.decision.unwrap().commit, None);
}

#[test]
fn accept_only_works_on_a_job_awaiting_review() {
    let r = rig();
    let store = JobStore::for_repo(&r.paths, &r.repo);
    let job = sample_job(&r, "j9", Access::Write, JobState::Running);
    store.create(&job).unwrap();
    let err = accept(&store, "j9", &r.env).unwrap_err();
    assert_eq!(
        err,
        AcceptError::WrongState {
            id: "j9".into(),
            state: JobState::Running
        }
    );
    assert_eq!(
        err.to_string(),
        "job j9 is running; this only works on a job that awaits review"
    );
}

#[test]
fn a_commit_hook_failure_leaves_the_job_awaiting_review() {
    let r = rig();
    let (store, _) = ready_job(&r, "j10");
    let hooks = r.home.root().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    write_executable(
        &hooks.join("pre-commit"),
        "#!/bin/sh\necho 'lint: 2 problems' >&2\nexit 1\n",
    )
    .unwrap();
    run(
        &r.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    write(&r.repo, "a.txt", "changed\n");
    let err = accept(&store, "j10", &r.env).unwrap_err();
    match err {
        AcceptError::Git(GitError::Failed { command, stderr }) => {
            assert!(command.starts_with("git commit"), "{command}");
            assert!(stderr.contains("lint: 2 problems"), "{stderr}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(store.get("j10").unwrap().state, JobState::AwaitingReview);
}

#[test]
fn accept_takes_a_unique_id_prefix() {
    let r = rig();
    let (store, _) = ready_job(&r, "261109-abcdef");
    write(&r.repo, "a.txt", "changed\n");
    let outcome = accept(&store, "261109-a", &r.env).unwrap();
    assert_eq!(outcome.job.id, "261109-abcdef");
}

/// A write job submitted on the folder as it is now, then moved to awaiting review as a
/// finished run would leave it.
fn submitted_ready(r: &Rig, id: &str) -> (JobStore, Job) {
    submitted_ready_in(r, id, &r.repo)
}

/// As `submitted_ready`, in `dir`.
fn submitted_ready_in(r: &Rig, id: &str, dir: &std::path::Path) -> (JobStore, Job) {
    let input = huddle_jobs::driver::SubmitInput {
        id: id.into(),
        harness: "opencode".into(),
        task: "Do the thing".into(),
        access: Access::Write,
        effort: None,
        dir: dir.to_path_buf(),
    };
    let (store, mut job) = huddle_jobs::driver::submit(&r.paths, &input).unwrap();
    job.state = JobState::AwaitingReview;
    let job = store.update(&job).unwrap();
    (store, job)
}

#[test]
fn s04_a_dirty_start_commits_only_the_jobs_files() {
    let r = rig();
    write(&r.repo, "a.txt", "the user's half-done edit\n");
    write(&r.repo, "scratch.sh", "echo mine\n");
    let (store, job) = submitted_ready(&r, "261130-s04a01");
    write(&r.repo, "job.txt", "from the job\n");
    let outcome = accept(&store, &job.id, &r.env).unwrap();
    assert!(outcome.commit.is_some());
    assert_eq!(
        run(&r.repo, &["show", "--name-only", "--format=", "HEAD"]),
        "job.txt"
    );
    assert_eq!(
        support::read(&r.repo, "a.txt"),
        "the user's half-done edit\n"
    );
    assert_eq!(
        run(&r.repo, &["status", "--porcelain"]),
        "M a.txt\n?? scratch.sh",
        "the user's work stays uncommitted and unstaged"
    );
}

#[test]
fn s04_a_file_with_the_users_and_the_jobs_edits_is_refused_and_nothing_staged() {
    let r = rig();
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, job) = submitted_ready(&r, "261130-s04a02");
    write(&r.repo, "a.txt", "the user's edit\nand the job's\n");
    write(&r.repo, "job.txt", "from the job\n");
    let head = git::head_sha(&r.repo).unwrap();
    let error = accept(&store, &job.id, &r.env).unwrap_err().to_string();
    assert!(error.contains("a.txt"), "{error}");
    assert!(!error.contains("job.txt"), "{error}");
    assert!(error.contains("--accept --no-commit"), "{error}");
    assert_eq!(git::head_sha(&r.repo).unwrap(), head);
    assert_eq!(run(&r.repo, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(store.get(&job.id).unwrap().state, JobState::AwaitingReview);
}

#[test]
fn s04_a_clean_start_commits_every_change_as_before() {
    let r = rig();
    let (store, job) = submitted_ready(&r, "261130-s04a03");
    write(&r.repo, "a.txt", "changed\n");
    write(&r.repo, "new.txt", "new\n");
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(run(&r.repo, &["status", "--porcelain"]), "");
}

#[test]
fn s04_a_dirty_start_in_a_subfolder_commits_only_the_jobs_files() {
    let r = rig();
    write(&r.repo, "docs/README.md", "docs\n");
    run(&r.repo, &["add", "-A"]);
    run(&r.repo, &["commit", "-q", "-m", "docs"]);
    write(&r.repo, "docs/README.md", "the user's docs edit\n");
    let (store, job) = submitted_ready_in(&r, "261130-s04a04", &r.repo.join("docs"));
    write(&r.repo, "README.md", "the job's edit\n");
    write(&r.repo, "docs/job.txt", "from the job\n");
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(
        run(&r.repo, &["show", "--name-only", "--format=", "HEAD"]),
        "README.md\ndocs/job.txt"
    );
    assert_eq!(run(&r.repo, &["status", "--porcelain"]), "M docs/README.md");
}

#[test]
fn s04_commit_hooks_do_not_see_literal_pathspecs() {
    let r = rig();
    let hooks = r.home.root().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let seen = r.home.root().join("hook-saw");
    write_executable(
        &hooks.join("pre-commit"),
        &format!(
            "#!/bin/sh\nprintf %s \"${{GIT_LITERAL_PATHSPECS:-unset}}\" > '{}'\n",
            seen.display()
        ),
    )
    .unwrap();
    run(
        &r.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, job) = submitted_ready(&r, "261130-s04a05");
    write(&r.repo, "job.txt", "from the job\n");
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "unset");
}

#[test]
fn s04_a_dirty_start_job_that_deletes_a_file_commits_the_deletion() {
    let r = rig();
    write(&r.repo, "gone.txt", "tracked\n");
    run(&r.repo, &["add", "-A"]);
    run(&r.repo, &["commit", "-q", "-m", "gone"]);
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, job) = submitted_ready(&r, "261130-s04a06");
    std::fs::remove_file(r.repo.join("gone.txt")).unwrap();
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(
        run(&r.repo, &["show", "--name-status", "--format=", "HEAD"]),
        "D\tgone.txt"
    );
    assert_eq!(run(&r.repo, &["status", "--porcelain"]), "M a.txt");
}

#[test]
fn s04_a_path_the_user_staged_stays_staged_and_out_of_the_commit() {
    let r = rig();
    write(&r.repo, "u.txt", "the user's staged file\n");
    run(&r.repo, &["add", "u.txt"]);
    let (store, job) = submitted_ready(&r, "261130-s04a07");
    write(&r.repo, "job.txt", "from the job\n");
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(
        run(&r.repo, &["show", "--name-only", "--format=", "HEAD"]),
        "job.txt"
    );
    assert_eq!(run(&r.repo, &["diff", "--cached", "--name-only"]), "u.txt");
}

#[test]
fn s04_a_start_snapshot_git_no_longer_has_points_to_no_commit() {
    let r = rig();
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, mut job) = submitted_ready(&r, "261130-s04a08");
    job.start_tree = Some("1111111111111111111111111111111111111111".into());
    let job = store.update(&job).unwrap();
    write(&r.repo, "job.txt", "from the job\n");
    let head = git::head_sha(&r.repo).unwrap();
    let error = accept(&store, &job.id, &r.env).unwrap_err().to_string();
    assert!(error.contains("--accept --no-commit"), "{error}");
    assert_eq!(git::head_sha(&r.repo).unwrap(), head);
}

#[test]
fn s04_a_dirty_start_job_that_git_rms_and_git_mvs_commits_both() {
    let r = rig();
    write(&r.repo, "gone.txt", "tracked\n");
    write(&r.repo, "old.txt", "moving\n");
    run(&r.repo, &["add", "-A"]);
    run(&r.repo, &["commit", "-q", "-m", "two files"]);
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, job) = submitted_ready(&r, "261130-s04a09");
    run(&r.repo, &["rm", "-q", "gone.txt"]);
    run(&r.repo, &["mv", "old.txt", "new.txt"]);
    accept(&store, &job.id, &r.env).unwrap();
    assert_eq!(
        run(
            &r.repo,
            &["show", "--name-status", "--no-renames", "--format=", "HEAD"]
        ),
        "D\tgone.txt\nA\tnew.txt\nD\told.txt"
    );
    assert_eq!(run(&r.repo, &["status", "--porcelain"]), "M a.txt");
}

#[test]
fn s04_a_refused_commit_over_many_paths_names_their_count_not_each_path() {
    let r = rig();
    let hooks = r.home.root().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    write_executable(&hooks.join("pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();
    run(
        &r.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    write(&r.repo, "a.txt", "the user's edit\n");
    let (store, job) = submitted_ready(&r, "261130-s04a10");
    for n in 0..200 {
        write(&r.repo, &format!("gen/file-{n:03}.txt"), "generated\n");
    }
    let error = accept(&store, &job.id, &r.env).unwrap_err();
    let AcceptError::Git(GitError::Failed { command, .. }) = &error else {
        panic!("{error:?}");
    };
    assert!(command.starts_with("git commit"), "{command}");
    assert!(command.contains("(200 paths)"), "{command}");
    assert!(command.len() < 200, "{} chars", command.len());
}

#[test]
fn s04_a_refusal_over_many_mixed_files_names_ten_and_counts_the_rest() {
    let error = AcceptError::MixedChanges {
        id: "261130-s04a11".into(),
        paths: (0..50).map(|n| format!("gen/file-{n:02}.txt")).collect(),
    }
    .to_string();
    assert!(error.contains("gen/file-09.txt"), "{error}");
    assert!(!error.contains("gen/file-10.txt"), "{error}");
    assert!(error.contains("and 40 more"), "{error}");
    assert!(error.contains("--accept --no-commit"), "{error}");
}
