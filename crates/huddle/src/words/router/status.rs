//! The `huddle router status` word: what answers on the port, and the record it wrote.

use std::io::Write;

use huddle_config::dashboard_hosts::{self, HostsProblem};
use huddle_config::env::Env;
use huddle_config::fault::{self, Moment};
use huddle_config::mcp_token::{McpToken, token_path};
use huddle_config::paths::Paths;
use huddle_daemon::start::{
    HEALTH_WAIT, HealthAnswer, RouterRecord, health, log_path, read_record,
};
use huddle_dashboard::feed::read_wiring;
use huddle_dashboard::live_view::Wiring;
use huddle_procs::live::is_alive;
use serde::Serialize;

pub fn run(args: &[String], env: &Env) -> i32 {
    let Some(port) = super::router_port(env) else {
        return 2;
    };
    let json = args.iter().any(|argument| argument == "--json");
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    // The record speaks for the daemon only while its pid lives and its port is the probed
    // one; a stale record leaves pid, port, version and started unknown.
    let record = read_record(&paths)
        .filter(|record| record.pid > 0 && is_alive(record.pid) && record.port == port);
    let answer = health(port, HEALTH_WAIT);
    if !json {
        for line in fault_sentences(&paths, answer.as_ref()) {
            let _ = writeln!(std::io::stdout(), "{line}");
        }
    }
    let Some(answer) = answer else {
        // A live parent with a worker record holds the socket while its worker restarts.
        return match record.filter(|record| record.worker > 0) {
            Some(record) => restarting(json, &record),
            None => not_running(json, &paths),
        };
    };
    if json {
        answer_json(&answer, record.as_ref())
    } else {
        answer_plain(port, &answer, record.as_ref(), &paths)
    }
}

/// One sentence per settings file that does not parse: how the running router took it, from its
/// health answer, or what the next start does when nothing answers.
pub(crate) fn fault_sentences(paths: &Paths, answer: Option<&HealthAnswer>) -> Vec<String> {
    fault::check_all(&dashboard_hosts::config_path(paths), &paths.config_dir)
        .iter()
        .map(|fault| {
            let moment = match answer {
                None => Moment::NextStart,
                Some(answer) => answer
                    .mode_of(fault.file)
                    .map_or(Moment::Unknown, Moment::Running),
            };
            fault.sentence_at(moment)
        })
        .collect()
}

/// Nothing answers on the port: exit 6, on stdout for `--json` and the next steps on stderr
/// otherwise.
fn not_running(json: bool, paths: &Paths) -> i32 {
    if json {
        let _ = writeln!(std::io::stdout(), "{{\"running\":false}}");
    } else {
        let _ = writeln!(std::io::stderr(), "huddle-router: not running");
        let _ = writeln!(std::io::stderr(), "start: huddle router start");
        let _ = writeln!(
            std::io::stderr(),
            "log: {} (huddle router log)",
            log_path(paths).display()
        );
    }
    6
}

/// The parent is alive and holds the port but no worker answers yet: exit 6, as for a router
/// that is not running, with the parent and the restart count named.
fn restarting(json: bool, record: &RouterRecord) -> i32 {
    if json {
        let _ = writeln!(
            std::io::stdout(),
            "{{\"running\":false,\"restarting\":true,\"pid\":{},\"restarts\":{}}}",
            record.pid,
            record.restarts
        );
    } else {
        let _ = writeln!(
            std::io::stdout(),
            "huddle-router: restarting (parent pid {}, {})",
            record.pid,
            restarts_phrase(record)
        );
    }
    6
}

fn answer_plain(
    port: u16,
    answer: &HealthAnswer,
    record: Option<&RouterRecord>,
    paths: &Paths,
) -> i32 {
    let pids = match record {
        Some(record) if record.worker > 0 => format!(
            "parent pid {} · worker pid {} · {}",
            record.pid,
            record.worker,
            restarts_phrase(record)
        ),
        Some(record) => format!("pid {}", record.pid),
        None => "pid unknown".to_string(),
    };
    let version = record
        .map(|record| record.version.as_str())
        .filter(|version| !version.is_empty())
        .unwrap_or("unknown");
    let _ = writeln!(
        std::io::stdout(),
        "huddle-router: http://127.0.0.1:{port}\n{pids} · version {version} · providers {}",
        answer.providers.join(", ")
    );
    let _ = writeln!(std::io::stdout(), "{}", hosts_line(paths));
    let _ = writeln!(std::io::stdout(), "{}", mcp_line(paths));
    let _ = writeln!(std::io::stdout(), "{}", wiring_line(paths, port));
    0
}

/// Whether the token `/mcp` over HTTP needs is in place, or what is wrong with it.
fn mcp_line(paths: &Paths) -> String {
    match McpToken::read(&token_path(paths)) {
        Ok(_) => "mcp: token ok".to_string(),
        Err(error) => format!("mcp: token {error}; run /huddle:setup"),
    }
}

/// Whether Claude Code points at this router, or which part is missing and the way back.
fn wiring_line(paths: &Paths, port: u16) -> String {
    wiring_text(read_wiring(paths, port))
}

/// The wiring text for a read: both parts named when they hold, only the missing ones otherwise,
/// with `/huddle:setup` as the one command that mends them.
fn wiring_text(wiring: Wiring) -> String {
    if wiring.proxy && wiring.ca {
        return "wiring: proxy ok, ca ok".to_string();
    }
    let mut missing = Vec::new();
    if !wiring.proxy {
        missing.push("proxy missing");
    }
    if !wiring.ca {
        missing.push("ca missing");
    }
    format!("wiring: {}; run /huddle:setup", missing.join(", "))
}

/// `restarts 2 (last: signal 9)`, or `restarts 0` before the first one.
fn restarts_phrase(record: &RouterRecord) -> String {
    if record.last_restart.is_empty() {
        format!("restarts {}", record.restarts)
    } else {
        format!(
            "restarts {} (last: {})",
            record.restarts, record.last_restart
        )
    }
}

/// The dashboard hosts the next config read yields, or why it yields none. No text of the file:
/// a parse fault is named by the sentence above this line.
fn hosts_line(paths: &Paths) -> String {
    match dashboard_hosts::trusted_hosts(&dashboard_hosts::config_path(paths)) {
        Ok(hosts) if hosts.is_empty() => "dashboard hosts: none".to_string(),
        Ok(hosts) => format!("dashboard hosts: {}", hosts.join(", ")),
        Err(HostsProblem::DoesNotParse(_)) => {
            "dashboard hosts: config.toml does not parse".to_string()
        }
        Err(problem) => format!("dashboard hosts: {problem}"),
    }
}

/// The script answer: the keys in order, the record's parts only while the record is trusted.
#[derive(Serialize)]
struct StatusAnswer<'a> {
    running: bool,
    name: &'a str,
    providers: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restarts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_restart: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started: Option<&'a str>,
}

fn answer_json(answer: &HealthAnswer, record: Option<&RouterRecord>) -> i32 {
    let line = StatusAnswer {
        running: true,
        name: &answer.name,
        providers: &answer.providers,
        pid: record.map(|record| record.pid),
        worker: record
            .map(|record| record.worker)
            .filter(|worker| *worker > 0),
        restarts: record
            .filter(|record| record.worker > 0)
            .map(|record| record.restarts),
        last_restart: record
            .map(|record| record.last_restart.as_str())
            .filter(|reason| !reason.is_empty()),
        port: record.map(|record| record.port),
        version: record
            .map(|record| record.version.as_str())
            .filter(|version| !version.is_empty()),
        started: record
            .map(|record| record.started.as_str())
            .filter(|started| !started.is_empty()),
    };
    let text = match serde_json::to_string(&line) {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    let _ = writeln!(std::io::stdout(), "{text}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x13_wiring_text_names_the_missing_parts() {
        let ok = Wiring {
            proxy: true,
            ca: true,
        };
        assert_eq!(wiring_text(ok), "wiring: proxy ok, ca ok");
        let no_proxy = Wiring {
            proxy: false,
            ca: true,
        };
        assert_eq!(
            wiring_text(no_proxy),
            "wiring: proxy missing; run /huddle:setup"
        );
        let no_ca = Wiring {
            proxy: true,
            ca: false,
        };
        assert_eq!(wiring_text(no_ca), "wiring: ca missing; run /huddle:setup");
        let none = Wiring {
            proxy: false,
            ca: false,
        };
        assert_eq!(
            wiring_text(none),
            "wiring: proxy missing, ca missing; run /huddle:setup"
        );
    }
}
