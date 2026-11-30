//! The delegation tools: run a task on a harness, list jobs, review or decide one, cancel one.
//! Each tool calls the same job and harness functions as the CLI word of the same name and
//! answers with the same text. All of them block, so the server runs them off the async tasks.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use huddle_config::clock::now_ms;
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_jobs::accept::{self, AcceptError};
use huddle_jobs::cancel::{self, CancelError};
use huddle_jobs::checks::{self, Checks};
use huddle_jobs::checks_render;
use huddle_jobs::driver;
use huddle_jobs::git;
use huddle_jobs::launch::{LaunchRequest, Launched, launch};
use huddle_jobs::liveness;
use huddle_jobs::model::{Access, Job};
use huddle_jobs::overview;
use huddle_jobs::render;
use huddle_jobs::return_job;
use huddle_jobs::review::review_view;
use huddle_jobs::store::JobStore;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

/// The wait polls at this delay first, doubling up to MAX_POLL_MS.
const FIRST_POLL_MS: u64 = 1_000;
const MAX_POLL_MS: u64 = 5_000;

/// What a delegation tool needs besides its input: the environment `main` read, the huddle
/// binary the detached driver runs as, and the caller's folder when the transport knows it.
/// Stdio passes its own current folder; HTTP passes none, so every repo-scoped tool there needs
/// an explicit `dir`.
pub struct Context {
    pub env: Env,
    pub exe: PathBuf,
    pub folder: Option<PathBuf>,
    /// Set when the caller is gone (an MCP cancel, a closed connection): a wait stops on it.
    pub cancelled: Arc<AtomicBool>,
}

/// How a wait polls a job: the first delay, the longest, and how many reads of its record may
/// fail in a row before the wait gives up.
#[derive(Clone, Copy)]
struct Poll {
    first: Duration,
    max: Duration,
    failed_gets: u32,
}

/// One read of a record every 1 s, doubling up to 5 s; twelve failed reads in a row (about a
/// minute) end the wait.
const POLL: Poll = Poll {
    first: Duration::from_millis(FIRST_POLL_MS),
    max: Duration::from_millis(MAX_POLL_MS),
    failed_gets: 12,
};

/// Why a tool did not do its work, in the CLI's words. The server turns it into a tool error.
pub type ToolError = String;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunInput {
    /// The harness id, such as "opencode".
    pub harness: String,
    /// The task for the harness.
    pub task: String,
    /// The folder the harness works in. Required over HTTP; over stdio it defaults to the folder
    /// the server runs in.
    pub dir: Option<String>,
    /// Return at once with the job id instead of waiting for the report.
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunOutput {
    pub job_id: String,
    pub title: String,
    pub harness: String,
    /// The job's state: queued, running, awaiting_review, completed, failed and so on.
    pub state: String,
    /// The result packet, once the job settled. Absent for a background run.
    pub report: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StatusInput {
    /// List the live jobs of every repository instead of one repository.
    #[serde(default)]
    pub all_repos: bool,
    /// A folder of the repository to list. Required over HTTP unless all_repos is set; over
    /// stdio it defaults to the folder the server runs in.
    pub dir: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct JobSummary {
    pub id: String,
    pub harness: String,
    pub title: String,
    pub state: String,
    /// One line on why the job is stuck or failed.
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StatusOutput {
    pub jobs: Vec<JobSummary>,
}

/// What `huddle_result` does with the job.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResultAction {
    /// Commit the job's change on the current branch of its folder.
    Accept,
    /// Accept the job and leave its change uncommitted.
    AcceptNoCommit,
    /// Send the job back to the harness with `feedback`.
    Return,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResultInput {
    /// The job id or a unique prefix of it.
    pub id: String,
    /// Include the job's diff in the report. Ignored when an action is given.
    #[serde(default)]
    pub diff: bool,
    /// Decide the job instead of reading its report.
    pub action: Option<ResultAction>,
    /// What the harness should fix. Required for the return action.
    pub feedback: Option<String>,
    /// A folder of the job's repository. Required over HTTP; over stdio it defaults to the
    /// folder the server runs in.
    pub dir: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ResultOutput {
    pub job_id: String,
    pub state: String,
    /// The result packet, or the line the CLI prints for the action.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CancelInput {
    /// The job id or a unique prefix of it.
    pub id: String,
    /// A folder of the job's repository. Required over HTTP; over stdio it defaults to the
    /// folder the server runs in.
    pub dir: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CancelOutput {
    pub job_id: String,
    pub state: String,
    pub message: String,
}

pub fn run(ctx: &Context, input: RunInput) -> Result<RunOutput, ToolError> {
    let RunInput {
        harness,
        task,
        dir,
        background,
    } = input;
    if task.trim().is_empty() {
        return Err("run needs a harness id and a task".to_string());
    }
    let folder = folder_of(ctx, dir.as_deref())?;
    let paths = paths_of(&ctx.env)?;
    let request = LaunchRequest {
        harness,
        task,
        access: Access::Write,
        effort: None,
        dir: folder,
        checks: Checks::default(),
    };
    let Launched { store, job } =
        launch(&paths, &ctx.env, &ctx.exe, request, |_| {}).map_err(|e| e.to_string())?;
    if background {
        return Ok(run_output(&job, None));
    }
    wait_for_report(&store, &job.id, POLL, &ctx.cancelled)
}

/// How often a sleeping wait looks at the cancel flag.
const CANCEL_CHECK: Duration = Duration::from_millis(100);

/// Sleeps and polls until the job settles, sweeping each round so a dead driver fails its job.
/// The wait ends early when the caller is gone (the job keeps running) or when the job's record
/// cannot be read `poll.failed_gets` times in a row.
fn wait_for_report(
    store: &JobStore,
    job_id: &str,
    poll: Poll,
    cancelled: &AtomicBool,
) -> Result<RunOutput, ToolError> {
    let mut delay = poll.first;
    let mut failed = 0u32;
    loop {
        if !sleep_unless(delay, cancelled) {
            return Err(format!(
                "the caller left; job {job_id} keeps running (huddle_status shows it)"
            ));
        }
        delay = (delay * 2).min(poll.max);
        let _ = liveness::sweep(store, now_ms());
        let job = match store.get(job_id) {
            Ok(job) => job,
            Err(error) => {
                failed += 1;
                if failed >= poll.failed_gets {
                    return Err(format!("job {job_id}: its record cannot be read: {error}"));
                }
                continue;
            }
        };
        failed = 0;
        if job.state.is_active() {
            continue;
        }
        let packet = packet_of(store, &job, false)?;
        return Ok(run_output(&job, Some(packet)));
    }
}

/// Sleeps `delay` in short steps; false as soon as `cancelled` is set.
fn sleep_unless(delay: Duration, cancelled: &AtomicBool) -> bool {
    let mut left = delay;
    while !left.is_zero() {
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        let step = left.min(CANCEL_CHECK);
        thread::sleep(step);
        left -= step;
    }
    !cancelled.load(Ordering::SeqCst)
}

fn run_output(job: &Job, report: Option<String>) -> RunOutput {
    RunOutput {
        job_id: job.id.clone(),
        title: job.title.clone(),
        harness: job.harness.clone(),
        state: job.state.as_str().to_string(),
        report,
    }
}

pub fn status(ctx: &Context, input: StatusInput) -> Result<StatusOutput, ToolError> {
    let paths = paths_of(&ctx.env)?;
    if input.all_repos {
        let rows = overview::overview(&paths, now_ms());
        let jobs = rows
            .into_iter()
            .map(|row| JobSummary {
                id: row.id,
                harness: row.harness,
                title: row.title,
                state: row.state.to_string(),
                reason: row.why,
            })
            .collect();
        return Ok(StatusOutput { jobs });
    }
    let store = repo_store(ctx, &paths, input.dir.as_deref())?;
    liveness::sweep(&store, now_ms()).map_err(|e| e.to_string())?;
    let jobs = store
        .list()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|job| JobSummary {
            reason: job.failure.clone(),
            id: job.id,
            harness: job.harness,
            title: job.title,
            state: job.state.as_str().to_string(),
        })
        .collect();
    Ok(StatusOutput { jobs })
}

pub fn result(ctx: &Context, input: ResultInput) -> Result<ResultOutput, ToolError> {
    let paths = paths_of(&ctx.env)?;
    let store = repo_store(ctx, &paths, input.dir.as_deref())?;
    liveness::sweep(&store, now_ms()).map_err(|e| e.to_string())?;
    let id = input.id.as_str();
    match input.action {
        Some(action @ (ResultAction::Accept | ResultAction::AcceptNoCommit)) => {
            let no_commit = matches!(action, ResultAction::AcceptNoCommit);
            let outcome = if no_commit {
                accept::accept_no_commit(&store, id, &ctx.env)
            } else {
                accept::accept(&store, id, &ctx.env)
            }
            .map_err(|error| accept_failed(id, &error))?;
            Ok(ResultOutput {
                job_id: outcome.job.id.clone(),
                state: outcome.job.state.as_str().to_string(),
                text: render::accepted_line(&outcome, no_commit),
            })
        }
        Some(ResultAction::Return) => {
            let feedback = input.feedback.as_deref().unwrap_or_default();
            let job = return_job::return_job(&store, id, feedback).map_err(|e| e.to_string())?;
            driver::spawn_driver(&ctx.exe, &store.job_dir(&job.id), &ctx.env).map_err(|error| {
                format!(
                    "job {} is queued, but its driver could not start: {error:?}",
                    job.id
                )
            })?;
            Ok(ResultOutput {
                job_id: job.id.clone(),
                state: job.state.as_str().to_string(),
                text: render::returned_line(&job),
            })
        }
        None => {
            let job = store.find(id).map_err(|e| e.to_string())?;
            let text = packet_of(&store, &job, input.diff)?;
            Ok(ResultOutput {
                job_id: job.id.clone(),
                state: job.state.as_str().to_string(),
                text,
            })
        }
    }
}

pub fn cancel(ctx: &Context, input: CancelInput) -> Result<CancelOutput, ToolError> {
    let paths = paths_of(&ctx.env)?;
    let store = repo_store(ctx, &paths, input.dir.as_deref())?;
    let outcome = cancel::cancel(&store, &input.id, &cancel::CANCEL_OPTIONS)
        .map_err(|error: CancelError| error.to_string())?;
    let message = if outcome.forced_driver {
        format!(
            "huddle job {} cancelled: its driver did not stop on its own and was terminated; the folder is untouched",
            outcome.job.id
        )
    } else {
        format!(
            "huddle job {} cancelled: the folder is untouched",
            outcome.job.id
        )
    };
    Ok(CancelOutput {
        job_id: outcome.job.id.clone(),
        state: outcome.job.state.as_str().to_string(),
        message,
    })
}

fn paths_of(env: &Env) -> Result<Paths, ToolError> {
    Paths::from_env(env).map_err(|e| e.to_string())
}

/// The folder a tool works in: the `dir` it was given, else the transport's folder. A transport
/// with no folder (HTTP) cannot guess one, so it refuses.
fn folder_of(ctx: &Context, dir: Option<&str>) -> Result<PathBuf, ToolError> {
    match (dir, &ctx.folder) {
        (Some(dir), _) => Ok(PathBuf::from(dir)),
        (None, Some(folder)) => Ok(folder.clone()),
        (None, None) => Err(
            "dir is required: this server has no working folder, so name the repository folder in `dir`"
                .to_string(),
        ),
    }
}

/// The job store of the repository of `dir` or of the transport's folder (its main checkout,
/// whatever worktree).
fn repo_store(ctx: &Context, paths: &Paths, dir: Option<&str>) -> Result<JobStore, ToolError> {
    let folder = folder_of(ctx, dir)?;
    let root = git::main_root(&folder).map_err(|e| e.to_string())?;
    Ok(JobStore::for_repo(paths, &root))
}

/// The result packet and the last attempt's checks, as the CLI prints them.
fn packet_of(store: &JobStore, job: &Job, with_diff: bool) -> Result<String, ToolError> {
    let view = review_view(job, with_diff).map_err(|e| e.to_string())?;
    let mut text = render::result_packet(job, &view);
    if let Some(attempt) = job.last_attempt() {
        let verification = checks::read_verification(&store.job_dir(&job.id), attempt.n)
            .map_err(|e| format!("the checks could not be read: {e}"))?;
        if let Some(v) = verification {
            text.push_str("\n\n");
            text.push_str(&checks_render::verification_section(&v));
        }
    }
    Ok(text)
}

/// An accept that did not happen leaves the job awaiting review; the text says what to do.
fn accept_failed(id: &str, error: &AcceptError) -> ToolError {
    match error {
        AcceptError::Checks(_) => format!(
            "{error}\nthe job still awaits review: fix it, or return it with feedback (huddle_result {id}, action \"return\")."
        ),
        AcceptError::MixedChanges { .. } | AcceptError::NoStartSnapshot { .. } => {
            format!("{error}\nFrom here: huddle_result {id}, action \"accept_no_commit\".")
        }
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod s27_tests {
    use super::*;
    use std::sync::mpsc;

    const FAST: Poll = Poll {
        first: Duration::from_millis(5),
        max: Duration::from_millis(10),
        failed_gets: 3,
    };

    fn wait_in_thread(cancelled: Arc<AtomicBool>) -> mpsc::Receiver<Result<RunOutput, ToolError>> {
        let home = crate::machine::fixtures::TempHome::new("s27-wait");
        let (told, answer) = mpsc::channel();
        thread::spawn(move || {
            let store = JobStore::at_root(home.join("jobs"));
            let _ = told.send(wait_for_report(&store, "no-such-job", FAST, &cancelled));
            drop(home);
        });
        answer
    }

    #[test]
    fn s27_a_job_whose_record_cannot_be_read_ends_the_wait() {
        let answer = wait_in_thread(Arc::default());
        let out = answer.recv_timeout(Duration::from_secs(10));
        let error = out.expect("the wait gives up").expect_err("an error");
        assert!(error.contains("no-such-job"), "{error}");
    }

    #[test]
    fn s27_a_caller_that_left_ends_the_wait() {
        let cancelled = Arc::new(AtomicBool::new(true));
        let poll = Poll {
            failed_gets: u32::MAX,
            ..FAST
        };
        let home = crate::machine::fixtures::TempHome::new("s27-wait");
        let (told, answer) = mpsc::channel();
        thread::spawn(move || {
            let store = JobStore::at_root(home.join("jobs"));
            let _ = told.send(wait_for_report(&store, "no-such-job", poll, &cancelled));
            drop(home);
        });
        let out = answer.recv_timeout(Duration::from_secs(10));
        assert!(out.expect("the wait stops").is_err());
    }
}
