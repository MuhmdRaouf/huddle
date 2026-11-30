//! huddle-jobs: accept.

use crate::checks;
use crate::git::{self, GitError};
use crate::id::iso_ms;
use crate::model::{Decision, Job, JobState, wrong_state_text};
use crate::store::{JobStore, StoreError};
use crate::verify;
use huddle_config::clock::now_ms;
use huddle_config::env::Env;
use std::fmt;
use std::path::Path;

/// How an accept ended.
#[derive(Debug, PartialEq, Eq)]
pub struct AcceptOutcome {
    pub job: Job,
    /// The commit made in the job's folder, or None when nothing was committed.
    pub commit: Option<String>,
}

/// The one way an accept can fail.
#[derive(Debug, PartialEq, Eq)]
pub enum AcceptError {
    WrongState {
        id: String,
        state: JobState,
    },
    Store(StoreError),
    Git(GitError),
    /// The job's checks did not pass in its folder; the text names what failed.
    Checks(String),
    /// Files the job changed also hold changes the user had before it started.
    MixedChanges {
        id: String,
        paths: Vec<String>,
    },
    /// The folder had uncommitted changes at start and their snapshot is missing: the job kept
    /// none, or git no longer has it.
    NoStartSnapshot {
        id: String,
    },
}

impl fmt::Display for AcceptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AcceptError::WrongState { id, state } => {
                write!(
                    f,
                    "{}",
                    wrong_state_text(id, *state, &[JobState::AwaitingReview])
                )
            }
            AcceptError::Store(error) => write!(f, "{error}"),
            AcceptError::Git(error) => write!(f, "{error}"),
            AcceptError::Checks(text) => write!(f, "{text}"),
            AcceptError::MixedChanges { id, paths } => write!(
                f,
                "these files hold the job's changes and uncommitted changes you had before it \
                 started: {}. Nothing was staged or committed. Take the change with \
                 /huddle:result {id} --accept --no-commit and commit what you want yourself.",
                named_paths(paths)
            ),
            AcceptError::NoStartSnapshot { id } => write!(
                f,
                "the folder had uncommitted changes when job {id} started and huddle no longer \
                 has their snapshot, so it cannot tell them from the job's. Nothing was staged or \
                 committed. Take the change with \
                 /huddle:result {id} --accept --no-commit and commit what you want yourself."
            ),
        }
    }
}

impl std::error::Error for AcceptError {}

/// How many paths an error names one by one; the rest are counted.
const NAMED_PATHS: usize = 10;

/// The first NAMED_PATHS paths, comma-separated, then "and N more" for the rest.
fn named_paths(paths: &[String]) -> String {
    let named = paths[..paths.len().min(NAMED_PATHS)].join(", ");
    match paths.len().saturating_sub(NAMED_PATHS) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

impl From<StoreError> for AcceptError {
    fn from(error: StoreError) -> Self {
        AcceptError::Store(error)
    }
}

impl From<GitError> for AcceptError {
    fn from(error: GitError) -> Self {
        AcceptError::Git(error)
    }
}

/// Accepts a job awaiting review: its setup and gates run in its folder, the job's change is committed
/// on the branch checked out there, and the decision is recorded. A folder that had uncommitted
/// changes at start commits only the paths the job changed; the user's own work stays
/// uncommitted and unstaged, and a file holding both is refused before anything is staged. `id` is a full id or a unique
/// prefix. Nothing changed: no commit. The commands run with `env`, which carries the search path
/// the job's run used.
pub fn accept(store: &JobStore, id: &str, env: &Env) -> Result<AcceptOutcome, AcceptError> {
    let job = open_job(store, id)?;
    prove(store, &job, env)?;
    let commit = commit_pending(&job)?;
    decide(store, job, commit)
}

/// As accept, but the change stays in the folder, uncommitted. commit is None.
pub fn accept_no_commit(
    store: &JobStore,
    id: &str,
    env: &Env,
) -> Result<AcceptOutcome, AcceptError> {
    let job = open_job(store, id)?;
    prove(store, &job, env)?;
    decide(store, job, None)
}

/// The job awaiting review whose folder still has the branch it started on.
fn open_job(store: &JobStore, id: &str) -> Result<Job, AcceptError> {
    let job = store.find(id)?;
    if job.state != JobState::AwaitingReview {
        return Err(AcceptError::WrongState {
            id: job.id.clone(),
            state: job.state,
        });
    }
    refuse_moved_branch(&job)?;
    Ok(job)
}

fn decide(
    store: &JobStore,
    mut job: Job,
    commit: Option<String>,
) -> Result<AcceptOutcome, AcceptError> {
    let now = iso_ms(now_ms());
    job.state = JobState::Accepted;
    job.decision = Some(Decision {
        kind: JobState::Accepted,
        at: now.clone(),
        commit: commit.clone(),
    });
    job.updated_at = now;
    let job = store.update(&job)?;
    Ok(AcceptOutcome { job, commit })
}

/// Runs the job's setup and gates in its folder; a failure refuses the accept and leaves the
/// folder as it is. Scope and forbid findings are evidence the reviewer weighs, not a refusal.
fn prove(store: &JobStore, job: &Job, env: &Env) -> Result<(), AcceptError> {
    let checks = checks::read_checks(&store.job_dir(&job.id)).map_err(|error| {
        AcceptError::Checks(format!("the job's checks cannot be read: {error}"))
    })?;
    if checks.setup.is_empty() && checks.gates.is_empty() {
        return Ok(());
    }
    let env = huddle_harness::env::harness_env(env, &[]);
    match verify::run_commands(&checks, Path::new(&job.dir), &env, &|_| {})
        .into_iter()
        .find(|gate| gate.failed())
    {
        None => Ok(()),
        Some(gate) => Err(AcceptError::Checks(format!(
            "{} failed: nothing was accepted\n{}",
            gate.run,
            gate.tail.trim()
        ))),
    }
}

/// Refuses unless the folder still has the branch the job started on; a commit on another
/// branch would surprise the user.
fn refuse_moved_branch(job: &Job) -> Result<(), AcceptError> {
    let Some(expected) = job.base_branch.as_deref() else {
        return Ok(());
    };
    let actual = match git::current_branch(Path::new(&job.dir))? {
        Some(branch) => branch,
        None => "a detached HEAD".to_string(),
    };
    if actual != expected {
        return Err(AcceptError::Git(GitError::WrongBranch {
            expected: expected.to_string(),
            actual,
        }));
    }
    Ok(())
}

/// Commits the job's change and returns the commit; nothing to commit gives None. A clean start
/// commits whatever the folder holds; a dirty start commits only the paths that differ from the
/// start snapshot, and refuses when one of them also differs between the base and the start.
fn commit_pending(job: &Job) -> Result<Option<String>, AcceptError> {
    let dir = Path::new(&job.dir);
    if !job.dirty_at_start {
        let changes = git::changes(dir, "HEAD")?;
        if changes.added.is_empty()
            && changes.modified.is_empty()
            && changes.deleted.is_empty()
            && changes.untracked.is_empty()
        {
            return Ok(None);
        }
        return Ok(Some(git::commit_all(dir, &commit_message(job))?));
    }
    let Some(start) = job
        .start_tree
        .as_deref()
        .filter(|start| git::has_tree(dir, start))
    else {
        return Err(AcceptError::NoStartSnapshot { id: job.id.clone() });
    };
    let now = git::snapshot_tree(dir)?;
    let job_paths = git::changed_between(dir, start, &now)?;
    if job_paths.is_empty() {
        return Ok(None);
    }
    let user_paths = git::changed_between(dir, &job.base_sha, start)?;
    let mixed: Vec<String> = job_paths
        .iter()
        .filter(|path| user_paths.binary_search(path).is_ok())
        .cloned()
        .collect();
    if !mixed.is_empty() {
        return Err(AcceptError::MixedChanges {
            id: job.id.clone(),
            paths: mixed,
        });
    }
    Ok(Some(git::commit_paths(
        dir,
        &job_paths,
        &commit_message(job),
    )?))
}

/// The task title and, when the last attempt reported one, its summary. Nothing else signs the
/// work.
fn commit_message(job: &Job) -> String {
    let mut message = job.title.clone();
    if let Some(summary) = job
        .last_attempt()
        .and_then(|attempt| attempt.report.as_ref())
        .map(|report| report.summary.trim())
        .filter(|summary| !summary.is_empty())
    {
        message.push_str("\n\n");
        message.push_str(summary);
    }
    message.push('\n');
    message
}
