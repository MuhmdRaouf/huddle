//! huddle-jobs: store.

use crate::files;
use crate::id::repo_slug;
use crate::model::Job;
use huddle_config::files::{DIR_MODE, PRIVATE_DIR_MODE, create_dir};
use huddle_config::paths::Paths;
use huddle_procs::lock::{LockError, wait_lock};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The job record file.
const RECORD: &str = "job.toml";
/// The write lock beside the record.
const RECORD_LOCK: &str = "job.toml.lock";
/// Record writes hold the lock only for read-compare-rename; waiting longer means something is
/// wrong.
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Finished jobs kept per repository; the rest are pruned.
pub const KEEP_TERMINAL_JOBS: usize = 50;

/// The one way each store call can fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    NotFound {
        id: String,
    },
    Ambiguous {
        prefix: String,
        matches: Vec<String>,
    },
    VersionConflict {
        id: String,
        expected: u64,
        actual: u64,
    },
    Io {
        message: String,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NotFound { id } => {
                write!(f, "no job matches \"{id}\" (/huddle:status lists them)")
            }
            StoreError::Ambiguous { prefix, matches } => write!(
                f,
                "job id \"{prefix}\" matches {}: use a longer job id",
                matches.join(", ")
            ),
            StoreError::VersionConflict { id, .. } => {
                write!(f, "job {id} changed meanwhile; run the command again")
            }
            StoreError::Io { message } => write!(f, "state store: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

pub struct JobStore {
    root: PathBuf,
}

impl JobStore {
    /// root = <paths.jobs_root>/<repo_slug(repo_root)>.
    pub fn for_repo(paths: &Paths, repo_root: &Path) -> JobStore {
        JobStore {
            root: paths.jobs_root.join(repo_slug(repo_root)),
        }
    }

    /// The store at an existing repo jobs directory.
    pub fn at_root(root: PathBuf) -> JobStore {
        JobStore { root }
    }

    /// The store a job dir lives in, and that job's id (for the detached driver).
    pub fn for_job_dir(job_dir: &Path) -> Option<(JobStore, String)> {
        let root = job_dir.parent()?.to_path_buf();
        let id = job_dir.file_name()?.to_string_lossy().into_owned();
        Some((JobStore { root }, id))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// <root>/<id>
    pub fn job_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// job.version must be 0; stores version 1. A repeat of an id is Io.
    pub fn create(&self, job: &Job) -> Result<Job, StoreError> {
        if !is_safe_id(&job.id) {
            return Err(StoreError::NotFound { id: job.id.clone() });
        }
        if job.version != 0 {
            return Err(StoreError::Io {
                message: format!("job {} is not new: version {}", job.id, job.version),
            });
        }
        self.private_parents()?;
        let dir = self.job_dir(&job.id);
        mkdir_private(&dir)?;
        if dir.join(RECORD).exists() {
            return Err(StoreError::Io {
                message: format!("job {} already exists", job.id),
            });
        }
        let mut stored = job.clone();
        stored.version = 1;
        self.write_record(&stored)?;
        Ok(stored)
    }

    /// The stored job; a missing record is NotFound, unreadable or malformed is Io.
    pub fn get(&self, id: &str) -> Result<Job, StoreError> {
        if !is_safe_id(id) {
            return Err(StoreError::NotFound { id: id.to_string() });
        }
        self.read_record(id)
    }

    /// Exact id, else the one job whose id starts with the text, else NotFound; two or more
    /// matches is Ambiguous, names sorted.
    pub fn find(&self, id_or_prefix: &str) -> Result<Job, StoreError> {
        if !is_safe_id(id_or_prefix) {
            return Err(StoreError::NotFound {
                id: id_or_prefix.to_string(),
            });
        }
        match self.get(id_or_prefix) {
            Ok(job) => return Ok(job),
            Err(StoreError::NotFound { .. }) => {}
            Err(other) => return Err(other),
        }
        let matches: Vec<String> = self
            .job_ids()?
            .into_iter()
            .filter(|id| id.starts_with(id_or_prefix))
            .collect();
        match matches.len() {
            0 => Err(StoreError::NotFound {
                id: id_or_prefix.to_string(),
            }),
            1 => self.get(&matches[0]),
            _ => Err(StoreError::Ambiguous {
                prefix: id_or_prefix.to_string(),
                matches,
            }),
        }
    }

    /// Writes only when the stored version equals job.version; returns the job with version + 1.
    pub fn update(&self, job: &Job) -> Result<Job, StoreError> {
        if !is_safe_id(&job.id) {
            return Err(StoreError::NotFound { id: job.id.clone() });
        }
        let dir = self.job_dir(&job.id);
        let _lock = wait_lock(&dir.join(RECORD_LOCK), LOCK_TIMEOUT).map_err(lock_error)?;
        let current = self.read_record(&job.id)?;
        if current.version != job.version {
            return Err(StoreError::VersionConflict {
                id: job.id.clone(),
                expected: job.version,
                actual: current.version,
            });
        }
        let mut stored = job.clone();
        stored.version = job.version + 1;
        self.write_record(&stored)?;
        Ok(stored)
    }

    /// Newest first: created_at descending, then id descending. Unreadable or corrupt entries
    /// are skipped.
    pub fn list(&self) -> Result<Vec<Job>, StoreError> {
        let mut jobs = Vec::new();
        for id in self.job_ids()? {
            if let Ok(job) = self.read_record(&id) {
                jobs.push(job);
            }
        }
        jobs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(jobs)
    }

    /// Removes the job dirs of the oldest terminal jobs beyond `keep`. Returns removed ids.
    pub fn prune(&self, keep: usize) -> Result<Vec<String>, StoreError> {
        let mut terminal: Vec<Job> = self
            .list()?
            .into_iter()
            .filter(|job| job.state.is_terminal())
            .collect();
        terminal.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut removed = Vec::new();
        for job in terminal.iter().take(terminal.len().saturating_sub(keep)) {
            let dir = self.job_dir(&job.id);
            fs::remove_dir_all(&dir).map_err(|err| StoreError::Io {
                message: format!("{}: {}", dir.display(), err),
            })?;
            removed.push(job.id.clone());
        }
        Ok(removed)
    }

    /// One job's record; a missing file is NotFound, any other read or parse failure is Io with
    /// its message.
    fn read_record(&self, id: &str) -> Result<Job, StoreError> {
        let path = self.job_dir(id).join(RECORD);
        match files::read(&path) {
            Ok(Some(job)) => Ok(job),
            Ok(None) => Err(StoreError::NotFound { id: id.to_string() }),
            Err(err) => Err(StoreError::Io {
                message: format!("{}: {}", path.display(), err),
            }),
        }
    }

    /// job.toml: 0600, atomic. `jobs/`, `jobs/<repo>/` and the job's folder are made 0700
    /// first, so folders an older version left open are tightened on the next write.
    fn write_record(&self, job: &Job) -> Result<(), StoreError> {
        self.private_parents()?;
        let dir = self.job_dir(&job.id);
        mkdir_private(&dir)?;
        files::write(&dir.join(RECORD), job).map_err(|err| StoreError::Io {
            message: err.to_string(),
        })
    }

    /// `jobs/` and `jobs/<repo>/` at 0700, so another local user cannot list repo names or job
    /// ids (an existing one is tightened as best effort). The folder that holds `jobs/` (the
    /// state folder) is created 0755 when missing and otherwise left as it is.
    fn private_parents(&self) -> Result<(), StoreError> {
        self.private_parents_with(&set_mode)
    }

    /// `private_parents` with the permission setter given, so a test can refuse it.
    fn private_parents_with(&self, set_mode: &SetMode) -> Result<(), StoreError> {
        if let Some(jobs) = self.root.parent() {
            if let Some(state) = jobs.parent() {
                create_dir(state, DIR_MODE).map_err(|err| StoreError::Io {
                    message: format!("{}: {}", state.display(), err),
                })?;
            }
            private_parent(jobs, set_mode)?;
        }
        private_parent(&self.root, set_mode)
    }

    /// Every directory name under the root fit to be a job id, sorted. A missing root has no
    /// jobs.
    fn job_ids(&self) -> Result<Vec<String>, StoreError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(StoreError::Io {
                    message: format!("{}: {}", self.root.display(), err),
                });
            }
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|err| StoreError::Io {
                message: err.to_string(),
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_safe_id(&name) {
                ids.push(name);
            }
        }
        ids.sort();
        Ok(ids)
    }
}

/// Ids become directory names: first char alphanumeric, then only name-safe characters
/// (`^[A-Za-z0-9][A-Za-z0-9._-]*$`).
fn is_safe_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Creates the directory with mode 0700, or sets an existing one to 0700.
fn mkdir_private(path: &Path) -> Result<(), StoreError> {
    let io = |err: std::io::Error| StoreError::Io {
        message: format!("{}: {}", path.display(), err),
    };
    create_dir(path, PRIVATE_DIR_MODE).map_err(io)?;
    fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE)).map_err(io)
}

/// Sets a path's permission bits.
type SetMode = dyn Fn(&Path, u32) -> std::io::Result<()>;

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Creates a missing parent of the job folders with mode 0700; a folder that cannot be created
/// fails. An existing one is set to 0700 as best effort: a folder this user may write in but
/// does not own keeps its mode, and the job goes on.
fn private_parent(path: &Path, set_mode: &SetMode) -> Result<(), StoreError> {
    if path.is_dir() {
        let _ = set_mode(path, PRIVATE_DIR_MODE);
        return Ok(());
    }
    create_dir(path, PRIVATE_DIR_MODE).map_err(|err| StoreError::Io {
        message: format!("{}: {}", path.display(), err),
    })
}

/// A lock held past the deadline is Io, like any other filesystem failure.
fn lock_error(err: LockError) -> StoreError {
    let message = match err {
        LockError::Held(_) => format!("{RECORD_LOCK} still held after 10s"),
        LockError::Io { path, source } => format!("{}: {}", path.display(), source),
    };
    StoreError::Io { message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_testkit::temp_home::TempHome;

    fn refused(_: &Path, _: u32) -> std::io::Result<()> {
        Err(std::io::Error::from(ErrorKind::PermissionDenied))
    }

    #[test]
    fn s87_a_parent_that_cannot_be_tightened_does_not_fail_the_job() {
        let home = TempHome::new();
        let root = home.root().join("state/jobs/repo-x");
        fs::create_dir_all(&root).unwrap();
        let store = JobStore::at_root(root.clone());
        assert_eq!(store.private_parents_with(&refused), Ok(()));
    }

    #[test]
    fn s87_a_missing_parent_is_still_created_private() {
        let home = TempHome::new();
        let root = home.root().join("state/jobs/repo-x");
        let store = JobStore::at_root(root.clone());
        assert_eq!(store.private_parents_with(&refused), Ok(()));
        let mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn s87_a_missing_parent_that_cannot_be_created_fails() {
        let home = TempHome::new();
        let state = home.root().join("state");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("jobs"), "a file, not a folder").unwrap();
        let store = JobStore::at_root(state.join("jobs/repo-x"));
        assert!(matches!(
            store.private_parents_with(&set_mode),
            Err(StoreError::Io { .. })
        ));
    }
}
