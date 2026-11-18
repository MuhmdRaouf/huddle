//! The folders a harness is searched in: the login shell's PATH, then the starter's, without the
//! wrapper folders that terminal tools put in front.

use huddle_config::env::Env;
use huddle_procs::stream::{ToolSpec, run_tool};
use std::path::PathBuf;
use std::time::Duration;

const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);
const LOGIN_SHELL_MAX_OUTPUT: u64 = 64 * 1024;

/// The PATH a login shell builds: `$SHELL` (else `/bin/sh`) run as `-l -c 'printf %s "$PATH"'`
/// with only `HOME` and `SHELL` in its environment. `None` when the shell cannot start, times
/// out, exits non-zero or prints nothing.
pub fn read_login_path(env: &Env) -> Option<String> {
    let shell = env.get("SHELL").filter(|shell| !shell.is_empty());
    let mut shell_env = Vec::new();
    for name in ["HOME", "SHELL"] {
        if let Some(value) = env.get(name) {
            shell_env.push((name.to_string(), value.to_string()));
        }
    }
    let output = run_tool(ToolSpec {
        program: PathBuf::from(shell.unwrap_or("/bin/sh")),
        args: vec!["-l".into(), "-c".into(), r#"printf %s "$PATH""#.into()],
        cwd: None,
        env: Some(shell_env),
        stdin: None,
        timeout: Some(LOGIN_SHELL_TIMEOUT),
        max_output: LOGIN_SHELL_MAX_OUTPUT,
    })
    .ok()?;
    if output.timed_out || output.code != Some(0) {
        return None;
    }
    let path = String::from_utf8(output.stdout).ok()?;
    let path = path.trim();
    (!path.is_empty()).then(|| path.to_string())
}

/// The login folders, then the starter's, in order, first occurrence winning, minus the wrapper
/// folders under `home`.
pub fn search_path(login: Option<&str>, starter: &str, home: &str) -> String {
    let mut folders: Vec<&str> = Vec::new();
    for folder in login
        .unwrap_or_default()
        .split(':')
        .chain(starter.split(':'))
    {
        if folder.is_empty() || is_wrapper_folder(folder, home) || folders.contains(&folder) {
            continue;
        }
        folders.push(folder);
    }
    folders.join(":")
}

/// `env` with its PATH replaced by the search path.
pub fn with_search_path(env: &Env, login: Option<&str>) -> Env {
    let path = search_path(
        login,
        env.get("PATH").unwrap_or_default(),
        env.get("HOME").unwrap_or_default(),
    );
    env.with_var("PATH", &path)
}

/// `~/.paradev/bin`, `~/.paradev-*/bin` and `~/.superset*/bin`: the folders of terminal tools
/// that put a wrapper script ahead of the real binary.
fn is_wrapper_folder(folder: &str, home: &str) -> bool {
    if home.is_empty() {
        return false;
    }
    let home = home.trim_end_matches('/');
    let Some(rest) = folder.strip_prefix(home).and_then(|r| r.strip_prefix('/')) else {
        return false;
    };
    let Some(name) = rest.trim_end_matches('/').strip_suffix("/bin") else {
        return false;
    };
    name == ".paradev" || name.starts_with(".paradev-") || name.starts_with(".superset")
}
