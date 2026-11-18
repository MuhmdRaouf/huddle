//! Choosing the binary a harness runs: every candidate is asked for its version, one that cannot
//! be started is skipped for the next, and the check and a job both choose through `locate`.

use crate::env::harness_env;
use crate::resolve::{
    ResolveError, Resolved, fixed_candidates, override_candidate, path_candidates, resolved_from,
};
use crate::table::Entry;
use huddle_config::env::Env;
use huddle_procs::stream::{VERSION_TIMEOUT, VersionProbe, probe_version};
use std::path::PathBuf;

/// The outcome of looking for a harness binary.
#[derive(Clone, Debug, PartialEq)]
pub enum Located {
    /// Every candidate is absent, or there is none; `name` is the harness's first binary name.
    NotInstalled { name: String },
    /// The binary to run and what its version probe said.
    Chosen {
        resolved: Resolved,
        probe: VersionProbe,
    },
    /// A candidate the user named, or the only one found, cannot be set up to run.
    Unusable(ResolveError),
}

/// Chooses the binary for `entry`. An override (`HUDDLE_<ID>_BIN`, then the entry's own
/// variable) is the user's word: it is probed and chosen whatever the probe says, and a bad path
/// is `Unusable`. Otherwise the PATH candidates, name by name in table order and each through
/// the PATH folders in order, then the fixed bundle paths: an absent candidate is skipped, the
/// first one that is not absent is chosen, and a candidate that starts and fails is chosen as it
/// is. `PATH` and `HOME` come from `env`.
pub fn locate(entry: &Entry, env: &Env) -> Located {
    let binary = &entry.binary;
    if let Some(overridden) = override_candidate(entry, env) {
        return match overridden.and_then(|path| resolved_from(binary, env, path)) {
            Ok(resolved) => chosen(entry, resolved, env),
            Err(error) => Located::Unusable(error),
        };
    }
    let mut unusable = None;
    let candidates: Vec<PathBuf> = path_candidates(binary, env)
        .into_iter()
        .chain(fixed_candidates(binary, env))
        .collect();
    for candidate in candidates {
        match resolved_from(binary, env, candidate) {
            Ok(resolved) => {
                let located = chosen(entry, resolved, env);
                if !is_absent(&located) {
                    return located;
                }
            }
            Err(error) => {
                unusable.get_or_insert(error);
            }
        }
    }
    match unusable {
        Some(error) => Located::Unusable(error),
        None => Located::NotInstalled {
            name: binary.names.first().unwrap_or(&entry.id).clone(),
        },
    }
}

fn is_absent(located: &Located) -> bool {
    matches!(located, Located::Chosen { probe, .. } if probe.is_absent())
}

/// Asks the binary for its version, with the harness env and in a directory that is not the
/// user's repository.
fn chosen(entry: &Entry, resolved: Resolved, env: &Env) -> Located {
    let probe = probe_version(
        &resolved.program,
        &resolved.prefix_args,
        &entry.check.version,
        &probe_cwd(env),
        Some(harness_env(env, &resolved.env)),
        VERSION_TIMEOUT,
    );
    Located::Chosen { resolved, probe }
}

/// The directory a version probe runs in: the env's HOME, or the OS temp directory when the env
/// names none. The probe starts the harness binary, and a harness must never be started inside
/// the user's repository before its worktree exists.
fn probe_cwd(env: &Env) -> PathBuf {
    match env.get("HOME") {
        Some(home) if !home.trim().is_empty() => PathBuf::from(home),
        _ => std::env::temp_dir(),
    }
}
