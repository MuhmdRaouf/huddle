//! The `huddle capture` word: show or switch whether the router stores request text.

use std::io::Write;
use std::path::Path;

use huddle_config::capture::{self, CaptureError};
use huddle_config::dashboard_hosts;
use huddle_config::env::Env;
use huddle_config::paths::{Paths, PathsError, router_port};
use huddle_history::TextStore;

const USAGE: &str = "usage: huddle capture [on|off|forget]";

pub fn run(args: &[String], env: &Env) -> i32 {
    if matches!(args, [word] if word == "forget") {
        return forget(env);
    }
    let wanted = match args {
        [] => None,
        [word] if word == "on" => Some(true),
        [word] if word == "off" => Some(false),
        _ => {
            let _ = writeln!(std::io::stderr(), "{USAGE}");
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
    let config = dashboard_hosts::config_path(&paths);
    match apply(&config, wanted, env) {
        Ok(text) => {
            let _ = write!(std::io::stdout(), "{text}");
            0
        }
        // A file the router cannot read leaves capture off there, so the status says off and
        // names the problem.
        Err(error @ Failure::Config(_)) if wanted.is_none() => {
            let _ = writeln!(std::io::stdout(), "huddle: capture is off");
            let _ = writeln!(std::io::stderr(), "{error}");
            0
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            1
        }
    }
}

/// Deletes every stored text and says how much room that freed.
fn forget(env: &Env) -> i32 {
    let result = Paths::from_env(env)
        .map_err(|error| error.to_string())
        .and_then(|paths| TextStore::forget(&paths.state_dir).map_err(|error| error.to_string()));
    match result {
        Ok(0) => {
            let _ = writeln!(std::io::stdout(), "no captured text");
            0
        }
        Ok(bytes) => {
            let _ = writeln!(
                std::io::stdout(),
                "capture text removed: {} freed",
                size(bytes)
            );
            0
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            1
        }
    }
}

/// A byte count as KB below 1 MB and as MB from there, one decimal.
fn size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    match bytes as f64 {
        kb if kb < MB => format!("{:.1} KB", kb / 1024.0),
        mb => format!("{:.1} MB", mb / MB),
    }
}

/// What the word prints for `wanted` (`None` is the status) against the file at `config`.
fn apply(config: &Path, wanted: Option<bool>, env: &Env) -> Result<String, Failure> {
    let Some(on) = wanted else {
        let settings = capture::read(config)?;
        return Ok(format!("huddle: capture is {}\n", state(settings.enabled)));
    };
    // The disclosure is built first: a port that cannot be read stops the word before the file
    // changes, so capture is never switched on without saying who can read the text.
    let disclosure = if on {
        readers(config, env)?
    } else {
        String::new()
    };
    let changed = capture::set_enabled(config, on)?;
    let mut text = if changed {
        format!("huddle: capture is {}\n", state(on))
    } else {
        format!("huddle: capture was already {}\n", state(on))
    };
    text.push_str(&disclosure);
    Ok(text)
}

fn state(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// Where stored text can be read and who can read it there: the loopback, then each dashboard
/// host. A hosts file that cannot be read leaves the loopback line only.
fn readers(config: &Path, env: &Env) -> Result<String, Failure> {
    let port = router_port(env)?;
    let path = "/huddle-router/text?capture=<id>";
    let mut text = format!("stored text can be read at http://127.0.0.1:{port}{path}\n");
    for host in dashboard_hosts::read(config).unwrap_or_default() {
        text.push_str(&format!(
            "stored text can be read at https://{host}{path}\n"
        ));
    }
    text.push_str("anyone who can open those hosts can read it\n");
    Ok(text)
}

/// What stops the word: a config file or router port problem, printed as it reads.
enum Failure {
    Config(CaptureError),
    Port(PathsError),
}

impl From<CaptureError> for Failure {
    fn from(error: CaptureError) -> Failure {
        Failure::Config(error)
    }
}

impl From<PathsError> for Failure {
    fn from(error: PathsError) -> Failure {
        Failure::Port(error)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Config(error) => error.fmt(f),
            Failure::Port(error) => error.fmt(f),
        }
    }
}
