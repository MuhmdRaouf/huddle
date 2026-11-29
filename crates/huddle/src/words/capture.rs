//! The `huddle capture` word: show or switch whether the router stores request text.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use huddle_config::capture::{self, CaptureError};
use huddle_config::dashboard_hosts;
use huddle_config::env::Env;
use huddle_config::paths::{Paths, PathsError, router_port};
use huddle_history::TextStore;
use huddle_router::server::FORGET_PATH;

const USAGE: &str = "usage: huddle capture [on|off|forget]";

/// The longest `forget` waits to reach the router, and then for its answer.
const ROUTER_WAIT: Duration = Duration::from_secs(10);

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

/// Deletes every stored text and says how much room that freed. The running router is told
/// first, so it stores no text for the requests it is serving.
fn forget(env: &Env) -> i32 {
    if let Ok(port) = router_port(env) {
        // A router that is down, refuses or stays silent changes nothing: the store goes.
        let _ = tell_router(port, ROUTER_WAIT);
    }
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

/// Posts the forget to the router on `port` and waits for the first bytes of its answer; the
/// router answers once it has dropped the text. A plain socket, so no proxy environment applies.
fn tell_router(port: u16, wait: Duration) -> io::Result<()> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    let request = format!(
        "POST {FORGET_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    stream.read(&mut [0; 64]).map(drop)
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

#[cfg(test)]
mod tests {
    use super::*;

    use huddle_testkit::ports::listen;
    use std::time::Instant;

    #[test]
    fn x212_a_router_that_never_answers_is_given_up_on() {
        // The connection is taken by the kernel and nothing ever reads it.
        let silent = listen();
        let port = silent.local_addr().expect("addr").port();
        let started = Instant::now();
        assert!(tell_router(port, Duration::from_millis(200)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
