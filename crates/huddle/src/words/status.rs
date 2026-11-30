//! The status word: run the liveness sweep, then print the job table for this repository or one
//! job in full with the last lines of its attempt log.

use std::io::{Read, Seek, SeekFrom, Write};

use huddle_config::clock::now_ms;
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_harness::table::Wire;
use huddle_harness::user_entries::all_entries;
use huddle_jobs::git;
use huddle_jobs::liveness;
use huddle_jobs::model::Job;
use huddle_jobs::render;
use huddle_jobs::store::{JobStore, StoreError};
use serde::Serialize;

use super::run::parse_args;

const USAGE: &str = "usage: huddle status [<id>] [--json]";
/// Log lines a job detail shows; the detail header names the same count.
const LOG_LINES: usize = 4;
/// Chars of a log line the detail keeps.
const LOG_LINE_CHARS: usize = 160;
/// Bytes read from the end of a log for its last lines: a long run's log is tens of MB.
const LOG_TAIL_BYTES: u64 = 64 * 1024;

pub fn run(args: &[String], env: &Env) -> i32 {
    let parsed = match parse_args(args, &["json", "help"], &[]) {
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
    if parsed.positionals.len() > 1 {
        let _ = writeln!(
            std::io::stderr(),
            "huddle: status takes at most one job id\n{USAGE}"
        );
        return 2;
    }
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return 1;
        }
    };
    let root = match git::main_root(&cwd) {
        Ok(root) => root,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return 1;
        }
    };
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    if !parsed.has("json") {
        for line in config_fault_lines(env, &paths) {
            let _ = writeln!(std::io::stdout(), "{line}");
        }
    }
    let store = JobStore::for_repo(&paths, &root);
    let now = now_ms();
    if let Err(error) = liveness::sweep(&store, now) {
        let _ = writeln!(std::io::stderr(), "huddle: {error}");
        return 1;
    }
    let Some(id) = parsed.positionals.first().map(String::as_str) else {
        let jobs = match store.list() {
            Ok(jobs) => jobs,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "huddle: {error}");
                return 1;
            }
        };
        if parsed.has("json") {
            return print_json(&jobs);
        }
        let _ = writeln!(std::io::stdout(), "{}", render::status_table(&jobs, now));
        return 0;
    };
    let job = match store.find(id) {
        Ok(job) => job,
        Err(error @ (StoreError::NotFound { .. } | StoreError::Ambiguous { .. })) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return 4;
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            return 1;
        }
    };
    if parsed.has("json") {
        return print_json(&job);
    }
    let tail = log_tail(&store, &paths, &job);
    let _ = writeln!(
        std::io::stdout(),
        "{}",
        render::job_detail(&job, &tail, now)
    );
    0
}

/// One sentence per settings file that does not parse. Only then is the router asked how it took
/// the break, so a healthy setup costs no health call.
fn config_fault_lines(env: &Env, paths: &Paths) -> Vec<String> {
    let config = huddle_config::dashboard_hosts::config_path(paths);
    if huddle_config::fault::check_all(&config, &paths.config_dir).is_empty() {
        return Vec::new();
    }
    let answer = huddle_config::paths::router_port(env)
        .ok()
        .and_then(|port| huddle_daemon::start::health(port, huddle_daemon::start::HEALTH_WAIT));
    super::router::status::fault_sentences(paths, answer.as_ref())
}

/// Pretty JSON on stdout, or the error on stderr with exit 1.
fn print_json<T: Serialize>(value: &T) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            let _ = writeln!(std::io::stdout(), "{text}");
            0
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "huddle: {error}");
            1
        }
    }
}

/// The last non-empty lines of the latest attempt's log: the RPC frame file for an RPC harness,
/// stdout.log otherwise. No attempt or a missing file is no lines.
fn log_tail(store: &JobStore, paths: &Paths, job: &Job) -> Vec<String> {
    let Some(attempt) = job.attempts.last() else {
        return Vec::new();
    };
    let dir = store
        .job_dir(&job.id)
        .join(format!("attempt-{}", attempt.n));
    let file = if is_rpc_harness(paths, &job.harness) {
        "rpc-frames.jsonl"
    } else {
        "stdout.log"
    };
    match std::fs::File::open(dir.join(file)) {
        Ok(log) => last_lines(log),
        Err(_) => Vec::new(),
    }
}

/// The last LOG_LINES non-empty lines of a log, each cut to LOG_LINE_CHARS, read from its last
/// LOG_TAIL_BYTES only; a line cut by that start is dropped. A read error is no lines.
fn last_lines(mut log: impl Read + Seek) -> Vec<String> {
    let Ok(size) = log.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let start = size.saturating_sub(LOG_TAIL_BYTES);
    let mut bytes = Vec::new();
    if log.seek(SeekFrom::Start(start)).is_err() || log.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let whole = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    let lines: Vec<&str> = whole
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(LOG_LINES);
    lines[start..]
        .iter()
        .map(|line| render::one_line(line, LOG_LINE_CHARS))
        .collect()
}

/// The harness speaks the RPC protocol: its attempt log is the frame file, not stdout. An
/// unreadable harness list or an unknown harness id reads as a text harness.
fn is_rpc_harness(paths: &Paths, harness: &str) -> bool {
    let Ok(entries) = all_entries(&paths.config_dir.join("harnesses.toml")) else {
        return false;
    };
    match entries.iter().find(|entry| entry.id == harness) {
        Some(entry) => matches!(entry.wire, Wire::OmpRpc { .. } | Wire::PiRpc { .. }),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A reader that counts the bytes it hands out.
    struct Counting {
        inner: Cursor<Vec<u8>>,
        read: u64,
    }

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read += n as u64;
            Ok(n)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }

    #[test]
    fn s14_the_log_tail_reads_only_the_end_of_a_long_log() {
        let mut log = Vec::new();
        for n in 0..40_000 {
            log.extend_from_slice(
                format!("{{\"event\":{n},\"text\":\"some streamed output\"}}\n").as_bytes(),
            );
        }
        let size = log.len() as u64;
        assert!(size > 1_000_000);
        let mut counting = Counting {
            inner: Cursor::new(log),
            read: 0,
        };
        let lines = last_lines(&mut counting);
        assert_eq!(lines.len(), LOG_LINES);
        assert!(lines[3].contains("\"event\":39999"), "{lines:?}");
        assert!(
            counting.read <= 64 * 1024,
            "read {} of {size} bytes",
            counting.read
        );
    }

    #[test]
    fn s14_a_short_log_keeps_its_first_line() {
        let lines = last_lines(Cursor::new(b"one\ntwo\n".to_vec()));
        assert_eq!(lines, vec!["one".to_string(), "two".to_string()]);
    }
}
