//! The one way a job starts: check the harness, make the id, create the record, write the
//! job's checks, then start the detached driver. `huddle run` and the MCP `run` tool both call it.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use huddle_config::env::Env;
use huddle_config::paths::Paths;

use crate::checks::{self, Checks};
use crate::driver::{self, DriveError, SubmitInput};
use crate::id::new_job_id;
use crate::model::{Access, Job};
use crate::preflight::{self, PreflightError};
use crate::store::JobStore;
use huddle_config::clock::now_ms;

/// What a caller asks to start.
pub struct LaunchRequest {
    pub harness: String,
    pub task: String,
    pub access: Access,
    pub effort: Option<String>,
    pub dir: PathBuf,
    /// Empty when the job has no checks.
    pub checks: Checks,
}

/// The job as it was queued, and the store that holds its record.
#[derive(Debug)]
pub struct Launched {
    pub store: JobStore,
    pub job: Job,
}

/// One variant per step; each prints the text its step produces.
#[derive(Debug)]
pub enum LaunchError {
    Preflight(PreflightError),
    Id(io::Error),
    Submit(DriveError),
    Checks(io::Error),
    /// The record exists but the driver never started.
    Spawn {
        job_id: String,
        error: String,
    },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Preflight(error) => error.fmt(f),
            LaunchError::Id(error) | LaunchError::Checks(error) => error.fmt(f),
            LaunchError::Submit(error) => error.fmt(f),
            LaunchError::Spawn { job_id, error } => write!(
                f,
                "job {job_id} is queued, but its driver could not start: {error}"
            ),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Starts a job. `on_submitted` runs once the record and checks are on disk and before the
/// driver starts, so a caller can print the started line first.
pub fn launch(
    paths: &Paths,
    env: &Env,
    exe: &Path,
    request: LaunchRequest,
    on_submitted: impl FnOnce(&Job),
) -> Result<Launched, LaunchError> {
    let binary = preflight::check_run(paths, env, &request.harness, access_word(request.access))
        .map_err(LaunchError::Preflight)?;
    let input = SubmitInput {
        id: new_job_id(now_ms()).map_err(LaunchError::Id)?,
        harness: request.harness,
        task: request.task,
        access: request.access,
        effort: request.effort,
        dir: request.dir,
    };
    let (store, job) = driver::submit(paths, &input).map_err(LaunchError::Submit)?;
    if !request.checks.is_empty() {
        checks::write_checks(&store.job_dir(&job.id), &request.checks)
            .map_err(LaunchError::Checks)?;
    }
    // Best effort: without the note the driver chooses the binary itself, one probe later.
    let _ = driver::write_chosen_binary(&store.job_dir(&job.id), &binary);
    on_submitted(&job);
    driver::spawn_driver(exe, &store.job_dir(&job.id), env).map_err(|error| {
        LaunchError::Spawn {
            job_id: job.id.clone(),
            error: format!("{error:?}"),
        }
    })?;
    Ok(Launched { store, job })
}

/// The access in words, as the started line and the messages read it.
pub fn access_word(access: Access) -> &'static str {
    match access {
        Access::Readonly => "readonly",
        Access::Exec => "exec",
        Access::Write => "write",
    }
}
