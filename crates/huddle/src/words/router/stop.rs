//! The `huddle router stop` word: reads the port, hands the stop to
//! [`huddle_daemon::stop::stop_router`] and prints how it ended. Exit 0 when a router stopped,
//! 6 when none was running, 1 for every failure and 2 for a bad port.

use std::io::Write;

use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_daemon::stop::{StopOutcome, stop_router};

pub fn run(_args: &[String], env: &Env) -> i32 {
    let Some(port) = super::router_port(env) else {
        return 2;
    };
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    match stop_router(&paths, port) {
        StopOutcome::Stopped(who) => {
            let _ = writeln!(
                std::io::stdout(),
                "huddle-router: stopped ({})",
                who.join("; ")
            );
            0
        }
        StopOutcome::NotRunning => {
            let _ = writeln!(std::io::stdout(), "huddle-router: not running");
            6
        }
        StopOutcome::Unproven { lock } => {
            let _ = writeln!(
                std::io::stderr(),
                "huddle-router: a router holds {} or answers on port {port}, and huddle cannot prove which process is its router; nothing was signalled",
                lock.display()
            );
            1
        }
        StopOutcome::GaveUp { after, still } => {
            let _ = writeln!(
                std::io::stderr(),
                "huddle-router: still running after {}s ({still})",
                after.as_secs()
            );
            1
        }
        StopOutcome::Late { pid, within } => {
            let _ = writeln!(
                std::io::stderr(),
                "huddle-router: pid {pid} did not stop within {}s",
                within.as_secs()
            );
            1
        }
    }
}
