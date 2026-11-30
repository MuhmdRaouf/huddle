//! The run word: submit a task to a harness, start its detached driver, and wait for the job
//! or return at once. `--drive` is the driver's own entry.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use huddle_config::clock::now_ms;
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_harness::search_path::{read_login_path, with_search_path};
use huddle_jobs::checks::{self, Checks};
use huddle_jobs::checks_render;
use huddle_jobs::driver::{self, DriveError};
use huddle_jobs::launch::{LaunchError, LaunchRequest, access_word, launch};
use huddle_jobs::liveness;
use huddle_jobs::model::{Access, JobState};
use huddle_jobs::preflight::PreflightError;
use huddle_jobs::render;
use huddle_jobs::review;
use huddle_jobs::store::{JobStore, StoreError};

const USAGE: &str = "usage: huddle run <harness> [--background] [--readonly|--exec|--write] [--dir <path>] [--effort <e>] [--setup <cmd>]... [--gate <cmd>]... [--scope <glob>]... [--forbid <glob>]... <task>";

/// The wait polls at this delay first, doubling up to MAX_POLL_MS.
const FIRST_POLL_MS: u64 = 1_000;
const MAX_POLL_MS: u64 = 5_000;
/// The wait gives up after this many reads of the job record in a row fail; a record that is
/// gone ends it at once.
const MAX_READ_FAILURES: u32 = 3;

pub fn run(args: &[String], env: &Env) -> i32 {
    if args.first().map(String::as_str) == Some("--drive") {
        return drive_job(args, env);
    }
    let parsed = match parse_args(
        args,
        &["background", "readonly", "exec", "write", "help"],
        &["dir", "effort", "forbid", "gate", "scope", "setup"],
    ) {
        Ok(parsed) => parsed,
        Err(message) => {
            let _ = writeln!(std::io::stderr(), "huddle: {message}");
            let _ = writeln!(std::io::stderr(), "{USAGE}");
            return 2;
        }
    };
    if parsed.has("help") {
        let _ = writeln!(std::io::stdout(), "{USAGE}");
        return 0;
    }
    if parsed.positionals.len() < 2 {
        let _ = writeln!(
            std::io::stderr(),
            "huddle: run needs a harness id and a task\n{USAGE}"
        );
        return 2;
    }
    let id = parsed.positionals[0].clone();
    let task = parsed.positionals[1..].join(" ");
    if task.trim().is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "huddle: run needs a harness id and a task\n{USAGE}"
        );
        return 2;
    }
    let access = match (
        parsed.has("readonly"),
        parsed.has("exec"),
        parsed.has("write"),
    ) {
        (false, false, false) | (false, false, true) => Access::Write,
        (true, false, false) => Access::Readonly,
        (false, true, false) => Access::Exec,
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "huddle: --readonly, --exec and --write exclude each other\n{USAGE}"
            );
            return 2;
        }
    };
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    let dir = match parsed.value("dir") {
        Some(dir) => PathBuf::from(dir),
        None => match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "huddle: {error}");
                return 1;
            }
        },
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return 1;
        }
    };
    let request = LaunchRequest {
        harness: id,
        task,
        access,
        effort: parsed.value("effort").map(str::to_string),
        dir,
        checks: Checks {
            setup: parsed.all("setup"),
            gates: parsed.all("gate"),
            scope: parsed.all("scope"),
            forbid: parsed.all("forbid"),
        },
    };
    let harness_env = with_search_path(env, read_login_path(env).as_deref());
    let launched = match launch(&paths, &harness_env, &exe, request, |job| {
        let _ = writeln!(
            std::io::stdout(),
            "huddle job {} started: {} ({}, {})",
            job.id,
            job.title,
            job.harness,
            access_word(job.access)
        );
    }) {
        Ok(launched) => launched,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return launch_exit_code(&error);
        }
    };
    let (store, job) = (launched.store, launched.job);
    if parsed.has("background") {
        let _ = writeln!(
            std::io::stdout(),
            "Running detached: /huddle:status shows it, /huddle:result {} once it awaits review.",
            job.id
        );
        return 0;
    }
    wait_and_report(&store, &job.id)
}

/// Drives one job whose directory the caller names: the detached driver's own path. A missing
/// job directory, one that is not `jobs/<repo>/<id>` under this home's jobs folder, or a job in
/// another state is a usage exit; the driver prints nothing here.
fn drive_job(args: &[String], env: &Env) -> i32 {
    let Some(dir) = args.get(1) else {
        return 2;
    };
    let path = PathBuf::from(dir);
    let Some((store, job_id)) = JobStore::for_job_dir(&path) else {
        return 2;
    };
    if !path.is_dir() || !under_jobs_root(&path, env) {
        return 2;
    }
    match driver::drive(&store, &job_id, env) {
        Ok(_) => 0,
        Err(DriveError::WrongState { .. }) => 2,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            1
        }
    }
}

/// True when `job_dir` is `<jobs root>/<repo>/<id>` for this home's jobs root, both resolved.
fn under_jobs_root(job_dir: &Path, env: &Env) -> bool {
    let Ok(paths) = Paths::from_env(env) else {
        return false;
    };
    let (Ok(dir), Ok(root)) = (job_dir.canonicalize(), paths.jobs_root.canonicalize()) else {
        return false;
    };
    dir.parent().and_then(Path::parent) == Some(root.as_path())
}

/// Sleeps and polls until the job settles, sweeping each round so a dead driver fails its
/// job, then prints the result packet. The exit carries the state: 0 for a review or a clean
/// completion, 3 otherwise; 1 when the job record is gone or cannot be read MAX_READ_FAILURES
/// times in a row.
fn wait_and_report(store: &JobStore, job_id: &str) -> i32 {
    let mut delay = Duration::from_millis(FIRST_POLL_MS);
    let mut failures = 0;
    loop {
        thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(MAX_POLL_MS));
        let _ = liveness::sweep(store, now_ms());
        let job = match store.get(job_id) {
            Ok(job) => job,
            Err(error) => {
                failures += 1;
                if failures >= MAX_READ_FAILURES || matches!(error, StoreError::NotFound { .. }) {
                    let _ = writeln!(std::io::stderr(), "huddle: {error}");
                    return 1;
                }
                continue;
            }
        };
        failures = 0;
        if job.state.is_active() {
            continue;
        }
        match review::review_view(&job, false) {
            Ok(view) => {
                let _ = writeln!(std::io::stdout(), "{}", render::result_packet(&job, &view));
                let verification = job
                    .last_attempt()
                    .map(|attempt| checks::read_verification(&store.job_dir(job_id), attempt.n));
                if let Some(Ok(Some(v))) = verification {
                    let _ = writeln!(std::io::stdout());
                    let _ = write!(
                        std::io::stdout(),
                        "{}",
                        checks_render::verification_section(&v)
                    );
                }
            }
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "huddle: {error}");
            }
        }
        return match job.state {
            JobState::AwaitingReview | JobState::Completed => 0,
            _ => 3,
        };
    }
}

/// One parsed command line, for the words of this crate.
pub(crate) struct Parsed {
    pub positionals: Vec<String>,
    flags: Vec<String>,
    values: Vec<(String, String)>,
}

impl Parsed {
    pub(crate) fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }

    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of `name`, in the order the command line gave them.
    pub(crate) fn all(&self, name: &str) -> Vec<String> {
        self.values
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .collect()
    }
}

/// Long options only. Every token before `--` that starts with `--` splits once on `=`: a
/// value option takes the inline value or the next token whatever it is, a bool option takes
/// none, and any other name is unknown. `--` ends options; a lone `-`, an empty string and
/// everything after `--` are positionals, in order; any other dash token is an unknown option
/// named by its first character.
pub(crate) fn parse_args(
    args: &[String],
    bool_flags: &[&str],
    value_flags: &[&str],
) -> Result<Parsed, String> {
    let mut parsed = Parsed {
        positionals: Vec::new(),
        flags: Vec::new(),
        values: Vec::new(),
    };
    let mut options = true;
    let mut index = 0;
    while index < args.len() {
        let token = args[index].as_str();
        if options && token == "--" {
            options = false;
        } else if options && token.starts_with("--") {
            let (raw_name, inline) = match token.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (token, None),
            };
            let name = raw_name.strip_prefix("--").unwrap_or(raw_name);
            if value_flags.contains(&name) {
                match inline {
                    Some(value) => parsed.values.push((name.to_string(), value)),
                    None => {
                        let Some(value) = args.get(index + 1) else {
                            return Err(format!("Option '--{name} <value>' argument missing"));
                        };
                        parsed.values.push((name.to_string(), value.clone()));
                        index += 1;
                    }
                }
            } else if bool_flags.contains(&name) {
                if inline.is_some() {
                    return Err(format!("Option '--{name}' does not take an argument"));
                }
                parsed.flags.push(name.to_string());
            } else {
                return Err(format!("Unknown option '--{name}'"));
            }
        } else if options && token.starts_with('-') && token.len() > 1 {
            let first = token[1..].chars().next().unwrap_or('-');
            return Err(format!("Unknown option '-{first}'"));
        } else {
            parsed.positionals.push(token.to_string());
        }
        index += 1;
    }
    Ok(parsed)
}

/// The exit code a launch failure maps to: a usage error or an unready harness has its own.
fn launch_exit_code(error: &LaunchError) -> i32 {
    match error {
        LaunchError::Preflight(PreflightError::Unknown(_) | PreflightError::Access { .. }) => 2,
        LaunchError::Preflight(PreflightError::NotReady { .. }) => 6,
        _ => 1,
    }
}
