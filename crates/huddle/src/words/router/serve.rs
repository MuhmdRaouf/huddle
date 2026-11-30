//! The `huddle router serve` word, in this foreground process: the supervising parent that holds
//! the port, or with `--worker` the worker it starts, which serves on the socket it inherits.

use std::io::Write;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_daemon::output::{Saved, Sink, capture};
use huddle_daemon::serve::{ServeError, ServeOptions, ServeOutcome};
use huddle_daemon::start::IF_INSTALLED;
use huddle_daemon::supervisor;
use huddle_procs::fds;
use huddle_router::crashlog;
use huddle_setup::settings::ledger_path;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};

/// What a crash line goes through before it is filed: the same masker as every output line.
const CRASH_MASK: fn(&str) -> String = huddle_daemon::output::redact;

/// The soft open-file limit the worker asks for, capped at the hard limit.
const OPEN_FILES_TARGET: u64 = 8192;

const VERSION_FILE: &str = include_str!("../../../../../VERSION");

pub fn run(args: &[String], env: &Env) -> i32 {
    let Some(port) = super::router_port(env) else {
        return 2;
    };
    // Only the exact word is read; anything else after serve is ignored.
    let takeover = args.iter().any(|argument| argument == "--takeover");
    let worker = args.iter().any(|argument| argument == "--worker");
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    // A start nobody asked for serves only while huddle is set up; without the install mark it
    // ends here, before anything is written.
    let install_mark = args
        .iter()
        .any(|argument| argument == IF_INSTALLED)
        .then(|| ledger_path(&paths));
    if install_mark.as_ref().is_some_and(|mark| !mark.exists()) {
        return 0;
    }
    let log = crashlog::router_logs(&paths.state_dir);
    crashlog::install_crash_hook(&log, CRASH_MASK);
    let signal: Arc<OnceLock<&'static str>> = Arc::default();
    // Stdout and stderr lines become `output` events; a failed redirect leaves the streams as
    // they are.
    // The parent serves nothing and leaves its streams alone; the worker captures its own.
    let output: Sink = Arc::default();
    let (output, saved) = match worker.then(|| capture(Arc::clone(&log), Arc::clone(&output))) {
        Some(Ok(saved)) => (saved.is_some().then_some(output), saved),
        Some(Err(error)) => {
            log(format!("huddle-router: output capture: {error}"));
            (None, None)
        }
        None => (None, None),
    };
    // The word's own last message goes to the caller's streams, not to the pipe.
    let restore = move || saved.iter().for_each(Saved::restore);
    // The worker holds a descriptor per connection and per tunnel leg, so it raises its soft
    // limit before it serves; a refusal is one line and the router serves with what it has.
    if worker {
        log(match fds::raise_soft_limit(OPEN_FILES_TARGET) {
            Ok(limit) => format!(
                "huddle-router: open files limit {} (hard {})",
                limit.soft, limit.hard
            ),
            Err(error) => format!("huddle-router: open files limit not raised: {error}"),
        });
    }
    let inherited = worker.then(|| supervisor::inherited_listener(env));
    let parent = supervisor::parent_of(env);
    let options = ServeOptions {
        env: env.clone(),
        paths,
        port,
        version: VERSION_FILE.trim().to_string(),
        takeover,
        by: super::reason_of(args),
        install_mark,
        signal: Arc::clone(&signal),
        log: Arc::clone(&log),
        output,
        executable: std::env::current_exe()
            .map(|path| path.canonicalize().unwrap_or(path))
            .ok(),
    };
    let runtime = match build_runtime(worker) {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            return 1;
        }
    };
    let code = runtime.block_on(async move {
        let (stop_sender, stop_receiver) = watch::channel(false);
        let (drain_sender, drain_receiver) = mpsc::unbounded_channel();
        let signals = tokio::spawn(stop_on_signal(stop_sender.clone(), drain_sender, signal));
        let outcome = match inherited {
            Some(Ok(listener)) => {
                if let Some(parent) = parent {
                    tokio::spawn(supervisor::stop_when_orphaned(parent, stop_sender));
                }
                huddle_daemon::serve::run_worker(options, listener, stop_receiver, drain_receiver)
                    .await
            }
            Some(Err(text)) => Err(ServeError::Worker(text)),
            None => supervisor::run(options, stop_receiver).await,
        };
        signals.abort();
        match outcome {
            Ok(ServeOutcome::Stopped | ServeOutcome::HandedOver) => 0,
            Ok(ServeOutcome::AlreadyServed { pid }) => {
                log(exit_line(&format!("already served by pid {pid}")));
                restore();
                let _ = writeln!(
                    std::io::stdout(),
                    "huddle-router: already served by pid {pid}"
                );
                0
            }
            Err(error) => {
                log(exit_line(&format!("fatal: {error}")));
                restore();
                let _ = writeln!(std::io::stderr(), "{error}");
                1
            }
        }
    });
    // The word ends here: dropping the runtime would wait for the takeover lock's blocking
    // wait, and the outcome is already on its stream.
    std::process::exit(code);
}

/// Runtime threads of the worker's multi-thread runtime.
const WORKER_THREADS: usize = 4;
/// How long an idle blocking thread lives: a thread that finished a read is gone before the
/// next sample of an idle worker.
const BLOCKING_KEEP_ALIVE: Duration = Duration::from_millis(100);

/// The worker serves requests on a small multi-thread runtime; the supervisor only waits on its
/// child, a 1 s check and the handover socket, so one thread runs it. Runtime threads carry the
/// process role in their names.
fn build_runtime(worker: bool) -> std::io::Result<tokio::runtime::Runtime> {
    let mut builder = if worker {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder
            .worker_threads(WORKER_THREADS)
            .thread_keep_alive(BLOCKING_KEEP_ALIVE);
        builder
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    builder
        .thread_name(if worker {
            "huddle-worker"
        } else {
            "huddle-supervisor"
        })
        .enable_all()
        .build()
}

/// Sets the stop flag on SIGINT or SIGTERM, and on SIGUSR1 tells a worker its socket was handed
/// over. A failed registration is logged and the daemon stays stoppable only from outside.
async fn stop_on_signal(
    stop: watch::Sender<bool>,
    handed: mpsc::UnboundedSender<()>,
    stopped_by: Arc<OnceLock<&'static str>>,
) {
    let (Ok(mut sigint), Ok(mut sigterm), Ok(mut sigusr1)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
        signal(SignalKind::user_defined1()),
    ) else {
        eprintln!("huddle-router: signal registration failed");
        return;
    };
    let name = tokio::select! {
        _ = sigint.recv() => "SIGINT",
        _ = sigterm.recv() => "SIGTERM",
        _ = sigusr1.recv() => {
            let _ = handed.send(());
            return std::future::pending().await;
        }
    };
    let _ = stopped_by.set(name);
    let _ = stop.send(true);
}

/// The exit line of a run that ended before it served.
fn exit_line(reason: &str) -> String {
    format!(
        "huddle-router: exit pid={} reason={reason}",
        std::process::id()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s81_the_crash_mask_serve_installs_masks_a_header_value_in_a_crash_line() {
        let line = crashlog::crash_line("authorization: FAKE-TOKEN-0000", "src/x.rs", 7);
        let masked = CRASH_MASK(&line);
        assert!(!masked.contains("FAKE-TOKEN-0000"), "{masked}");
        assert!(masked.starts_with("huddle-router: crash: "), "{masked}");
    }
}
