//! huddle-daemon: serve. The daemon's run loop: one lock, one port, one record, the handover
//! socket, the lanes following providers.toml, the memory ceiling, and a clean stop or handover
//! at the end.

use std::fmt;
use std::fs;
use std::io;
use std::net::TcpListener;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use huddle_catalog::models::{claims, plain_id};
use huddle_catalog::providers::{Provider, provider_ids};
use huddle_config::atomic::write_atomic;
use huddle_config::capture::CaptureSettings;
use huddle_config::clock::{iso_utc_ms, now_ms};
use huddle_config::dashboard_hosts;
use huddle_config::env::Env;
use huddle_config::fault::{self, FaultMode};
use huddle_config::mcp_token::{McpToken, token_path};
use huddle_config::paths::Paths;
use huddle_config::providers_file::read_enabled;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_dashboard::feed::{self, FeedSources, RouterRecord as FeedRecord};
use huddle_dashboard::history_cache::HistoryLimit;
use huddle_dashboard::history_view::Retention;
use huddle_dashboard::live_view::ConfigFaultView;
use huddle_dashboard::model_list::{ModelLists, catalog_list_urls};
use huddle_dashboard::model_pick_answer::{
    ModelPicker, PickDone, PickPath, PickResult, PickState as AnswerState,
};
use huddle_dashboard::quota::{QuotaFetcher, catalog_urls};
use huddle_history::{History, ScanBudget};
use huddle_mcp::{HistoryPermit, Machine};
use huddle_procs::fds;
use huddle_procs::live::start_token;
use huddle_router::capture::recorder::RecorderSink;
use huddle_router::connect::{DrainOutcome, TunnelTracker};
use huddle_router::dispatch::{McpMount, Router, RouterConfig, Tuning};
use huddle_router::health::{FdGauge, HealthFault};
use huddle_router::keycache::sources_for;
use huddle_router::server::{Handler, ROUTER_NAME, ServerLimits, serve_tracked};
use huddle_setup::model_pick::{PickState, apply_pick, checked_ids};
use tokio::sync::{mpsc, watch};

use crate::capture_boot;
use crate::config_state::{Change, ConfigState, FileFaults};
use crate::handover::{serve_handover, takeover as take_over_socket};
use crate::history_sink::HistoryBridge;
use crate::history_upkeep::{self, FillPlan};
use crate::mcp_http::{self, McpGuard, with_mcp};
use crate::nochain::clean_proxy_env;
use crate::periodic::{Job, Runner, Schedule};
use crate::reload::{CaptureState, ConfigRead, ConfigWatch, POLL, ProvidersWatch, ReloadAction};
use crate::router_settings;
use crate::rss::{CpuWatch, RssDecision, RssWatch, ceiling_of, interval_of, read_rss};
use crate::singleton::{self, SingletonError};
use crate::start::{RouterRecord, read_record, spawn_serve};
use crate::text_upkeep;
use huddle_config::files::{DIR_MODE, FILE_MODE, create_dir};

/// How long a clean stop keeps the requests it already accepted.
pub const STOP_BUDGET: Duration = Duration::from_secs(10);

/// How long a daemon that handed its socket over keeps the requests it already accepted.
pub const DRAIN_BUDGET: Duration = Duration::from_secs(600);

/// `$HUDDLE_ROUTER_DRAIN_LIMIT_MS` moves [`DRAIN_BUDGET`]; a value that is not a positive
/// number of milliseconds is ignored.
pub fn drain_limit(env: &Env) -> Duration {
    limit_from(env, "HUDDLE_ROUTER_DRAIN_LIMIT_MS", DRAIN_BUDGET)
}

/// `$HUDDLE_ROUTER_STOP_LIMIT_MS` moves [`STOP_BUDGET`]; a value that is not a positive
/// number of milliseconds is ignored.
fn stop_limit(env: &Env) -> Duration {
    limit_from(env, "HUDDLE_ROUTER_STOP_LIMIT_MS", STOP_BUDGET)
}

fn limit_from(env: &Env, name: &str, default: Duration) -> Duration {
    env.get(name)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map_or(default, Duration::from_millis)
}

/// How a drain of both trackers ended, with what was still open when the limit hit.
struct DrainReport {
    outcome: DrainOutcome,
    tunnels_open: usize,
    connections_open: usize,
}

impl DrainReport {
    /// The log line for a drain that hit its limit; `reached` says which limit.
    fn cut_line(&self, reached: &str) -> String {
        format!(
            "huddle-router: {reached}; open requests cut; {} tunnels and {} connections still open",
            self.tunnels_open, self.connections_open
        )
    }
}

/// Drains one tracker and answers how many entries it still held when `limit` ran out (zero
/// when it finished in time). The count is read before the drain closes what is left.
async fn drain_counted(tracker: &TunnelTracker, limit: Duration) -> (DrainOutcome, usize) {
    let deadline = tokio::time::sleep(limit);
    let drain = tracker.drain(limit);
    tokio::pin!(deadline, drain);
    tokio::select! {
        biased;
        _ = &mut deadline => {
            let open = tracker.count();
            ((&mut drain).await, open)
        }
        outcome = &mut drain => (outcome, 0),
    }
}

/// Drains every tunnel and every connection together: idle ones close at once, a request in
/// flight finishes, and whatever is left at `limit` is cut.
async fn drain_all(
    tunnels: &TunnelTracker,
    connections: &TunnelTracker,
    limit: Duration,
) -> DrainReport {
    let ((tunnels, tunnels_open), (connections, connections_open)) = tokio::join!(
        drain_counted(tunnels, limit),
        drain_counted(connections, limit)
    );
    let outcome = if tunnels == DrainOutcome::TimedOut || connections == DrainOutcome::TimedOut {
        DrainOutcome::TimedOut
    } else {
        DrainOutcome::Finished
    };
    DrainReport {
        outcome,
        tunnels_open,
        connections_open,
    }
}

/// How long a takeover start waits for the router lock the previous daemon still holds while it
/// drains: the drain's budget plus a minute of margin.
pub const TAKEOVER_LOCK_WAIT: Duration = Duration::from_secs(660);

/// How often the takeover's lock wait tries the lock and looks for its run's end.
const LOCK_POLL: Duration = Duration::from_millis(50);

/// The record under the run dir, `<run_dir>/router.toml`.
pub(crate) const RECORD_FILE: &str = "router.toml";

/// The lock under the run dir, `<run_dir>/router.lock`.
const LOCK_FILE: &str = "router.lock";

/// Where the router lock of this home lives.
pub fn lock_path(paths: &Paths) -> std::path::PathBuf {
    paths.run_dir.join(LOCK_FILE)
}

/// The request history database in the state folder.
const HISTORY_FILE: &str = "huddle.db";

/// How often old history rows are pruned; the first run is at start.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 3600);
/// How often the missing usage of finished requests is credited from the session logs.
const FILL_EVERY: Duration = Duration::from_secs(60);

/// The Anthropic the Claude models go to when no override is set.
const ANTHROPIC_DEFAULT: &str = "https://api.anthropic.com";

/// Where the daemon's lines go.
pub type Logger = Arc<dyn Fn(String) + Send + Sync>;

/// One run's wiring: the environment, the paths, the port to serve, the version the record
/// names, whether a takeover asks the running daemon for its socket first, and where the lines
/// go.
pub struct ServeOptions {
    pub env: Env,
    pub paths: Paths,
    pub port: u16,
    pub version: String,
    pub takeover: bool,
    /// Who started this run: `setup`, `session-start`, `prompt-submit`, `router start`. A
    /// takeover passes the reason it asks the running daemon to hand over.
    pub by: String,
    /// The install mark a start nobody asked for (a hook) needs: once the router lock is held,
    /// a missing mark ends the run before it writes anything. `None` serves unconditionally.
    pub install_mark: Option<PathBuf>,
    /// The signal that stopped the run, set by the caller's signal task before it sends the stop.
    pub signal: Arc<OnceLock<&'static str>>,
    pub log: Logger,
    /// Where the daemon's stdout and stderr lines go once the router's logger exists; `None`
    /// when nothing is captured.
    pub output: Option<crate::output::Sink>,
    /// The executable this process runs, resolved through symlinks by the caller; `None` when
    /// the system would not name it. A supervisor starts its workers from it, and a takeover
    /// and the MCP tools report it.
    pub executable: Option<PathBuf>,
}

/// How one run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum ServeOutcome {
    /// The stop signal came and the daemon drained and cleaned up.
    Stopped,
    /// A taker took the socket; the daemon drained and left the record for it.
    HandedOver,
    /// Another daemon already serves this home; nothing was bound.
    AlreadyServed { pid: u32 },
}

/// Why a run ended before it served.
#[derive(Debug)]
pub enum ServeError {
    /// The port could not be taken.
    Bind { port: u16, message: String },
    /// `$HUDDLE_ROUTER_ANTHROPIC_URL` does not hold up; found before anything is taken.
    BadAnthropicUrl(String),
    /// A worker started without the socket its parent passes.
    Worker(String),
    /// The first read of the config files did not finish (the runtime is shutting down).
    FirstRead(String),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeError::Bind { port, message } => {
                write!(
                    f,
                    "huddle-router: cannot listen on 127.0.0.1:{port} ({message})"
                )
            }
            ServeError::BadAnthropicUrl(text) | ServeError::Worker(text) => write!(f, "{text}"),
            ServeError::FirstRead(text) => write!(f, "huddle-router: first config read: {text}"),
        }
    }
}

impl std::error::Error for ServeError {}

/// Who runs [`engine`]: a daemon that serves and owns the lock, the record and the handover
/// socket, or the worker of a supervising parent that owns them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Standalone,
    Worker,
}

/// What a start holds once it may serve: the listening socket, the router lock, how it came by
/// them.
pub struct Acquired {
    pub listener: TcpListener,
    pub lock_guard: Option<singleton::LockGuard>,
    pub lock_release: Option<tokio::sync::oneshot::Receiver<singleton::LockGuard>>,
    /// `handover` after a takeover, else the reason the caller gave.
    pub started_by: String,
    /// The line a takeover logged, for the dashboard's recent events.
    pub took_over: Option<String>,
}

/// Why a start holds nothing.
#[derive(Debug)]
pub enum Refused {
    /// Another daemon already serves this home.
    Served {
        pid: u32,
    },
    Failed(ServeError),
}

/// Runs until `stop` becomes true, a taker takes the socket, or the listener fails.
pub async fn run(
    options: ServeOptions,
    stop: watch::Receiver<bool>,
) -> Result<ServeOutcome, ServeError> {
    // The Anthropic origin is parsed before anything is taken: a bad override ends the run with
    // the lock, the port and the run dir untouched.
    let anthropic_url = match anthropic_url(&options.env) {
        Ok(url) => url,
        Err(text) => return Err(ServeError::BadAnthropicUrl(text)),
    };
    make_run_dir(&options.paths.run_dir, &options.log);
    let held = match acquire(&options).await {
        Ok(held) => held,
        Err(Refused::Served { pid }) => return Ok(ServeOutcome::AlreadyServed { pid }),
        Err(Refused::Failed(error)) => return Err(error),
    };
    engine(options, held, Mode::Standalone, anthropic_url, stop, None).await
}

/// Serves on the listening socket a supervising parent passed in, until `stop` becomes true or
/// `drain` fires (the parent handed the socket over: the worker stops accepting and keeps its
/// open tunnels for [`DRAIN_BUDGET`]). The parent owns the lock, the record and the handover
/// socket, and knows the taker; the worker does not.
pub async fn run_worker(
    options: ServeOptions,
    listener: TcpListener,
    stop: watch::Receiver<bool>,
    drain: mpsc::UnboundedReceiver<()>,
) -> Result<ServeOutcome, ServeError> {
    let anthropic_url = match anthropic_url(&options.env) {
        Ok(url) => url,
        Err(text) => return Err(ServeError::BadAnthropicUrl(text)),
    };
    let held = Acquired {
        listener,
        lock_guard: None,
        lock_release: None,
        started_by: options.by.clone(),
        took_over: None,
    };
    engine(
        options,
        held,
        Mode::Worker,
        anthropic_url,
        stop,
        Some(drain),
    )
    .await
}

/// Takes the router lock and the socket: a takeover asks the running daemon for its socket and
/// serves it at once, catching up with the lock in the background while the previous daemon
/// drains; any other start takes the lock, then binds the port. Needs the run dir to exist.
pub async fn acquire(options: &ServeOptions) -> Result<Acquired, Refused> {
    let ServeOptions {
        paths,
        port,
        takeover,
        by,
        log,
        ..
    } = options;
    let run_dir = paths.run_dir.clone();
    let mut listener = None;
    let mut lock_release = None;
    let mut started_by = by.clone();
    let mut took_over = None;
    if *takeover {
        let old_pid = read_record(paths).map(|record| record.pid);
        match tokio::task::spawn_blocking({
            let run_dir = run_dir.clone();
            let by = by.clone();
            move || take_over_socket(&run_dir, std::process::id(), &by)
        })
        .await
        {
            Ok(Ok(taken)) => {
                started_by = "handover".to_owned();
                if let Some(old) = old_pid {
                    let line = format!("huddle-router: took over from pid={old}");
                    log(line.clone());
                    took_over = Some(line);
                }
                listener = Some(taken);
                lock_release = Some(hold_lock_behind_the_run(run_dir.clone(), log.clone()));
            }
            Ok(Err(error)) => log(format!("huddle-router: takeover: {error}")),
            Err(error) => log(format!("huddle-router: takeover: {error}")),
        }
    }

    // One router per home: a standing holder is named at once; a dead one never blocks, the
    // kernel already dropped its lock. Any other failure leaves the daemon serving unheld.
    let lock_guard = if listener.is_none() {
        match singleton::take_for_start(&run_dir.join(LOCK_FILE), ROUTER_NAME) {
            Ok(guard) => Some(guard),
            Err(SingletonError::Held(held)) => return Err(Refused::Served { pid: held.pid }),
            Err(error) => {
                log(singleton_line(&error));
                None
            }
        }
    } else {
        None
    };

    let listener = match listener {
        Some(listener) => listener,
        None => bind_with_backlog(*port).map_err(|error| {
            Refused::Failed(ServeError::Bind {
                port: *port,
                message: error.to_string(),
            })
        })?,
    };
    Ok(Acquired {
        listener,
        lock_guard,
        lock_release,
        started_by,
        took_over,
    })
}

/// Waits for the socket to be handed over: `Some(pid)` from the handover socket, `None` when
/// the supervisor, which knows the taker, tells a worker to drain. Pending when neither can
/// fire.
async fn next_taker(
    handed: &mut mpsc::UnboundedReceiver<u32>,
    supervisor: &mut Option<mpsc::UnboundedReceiver<()>>,
) -> Option<Option<u32>> {
    let from_supervisor = async {
        match supervisor {
            Some(drain) => drain.recv().await,
            None => None,
        }
    };
    tokio::select! {
        Some(pid) = handed.recv() => Some(Some(pid)),
        Some(()) = from_supervisor => Some(None),
        else => std::future::pending().await,
    }
}

/// The serving loop shared by a standalone daemon and a worker.
async fn engine(
    options: ServeOptions,
    held: Acquired,
    mode: Mode,
    anthropic_url: hyper::Uri,
    stop: watch::Receiver<bool>,
    mut supervisor_drain: Option<mpsc::UnboundedReceiver<()>>,
) -> Result<ServeOutcome, ServeError> {
    let ServeOptions {
        env,
        paths,
        mut port,
        version,
        signal,
        log,
        output,
        executable,
        ..
    } = options;
    let Acquired {
        listener,
        lock_guard,
        lock_release,
        started_by,
        took_over,
    } = held;
    let config_dir = paths.config_dir.clone();
    let run_dir = paths.run_dir.clone();

    // The taken socket's port comes with the socket; a takeover ignores the asked port.
    if let Ok(addr) = listener.local_addr() {
        port = addr.port();
    }
    if let Err(error) = listener.set_nonblocking(true) {
        return Err(ServeError::Bind {
            port,
            message: error.to_string(),
        });
    }
    let start_line = format!(
        "huddle-router: start v{version} pid={} port={port} by={started_by}",
        std::process::id()
    );
    log(start_line.clone());

    // The daemon must not chain through a router, its own or a neighbour's; the check probes
    // loopback proxies, so it runs off the async task.
    let cleaned = match tokio::task::spawn_blocking({
        let env = env.clone();
        let log = Arc::clone(&log);
        move || clean_proxy_env(&env, port, &*log)
    })
    .await
    {
        Ok(env) => env,
        Err(error) => {
            log(format!("huddle-router: proxy check: {error}"));
            env.clone()
        }
    };

    // The first reads stat and read files, like every later poll, so they run on a blocking
    // thread too; the watches then live where a blocking thread can take them, and the loop
    // below only applies their answer.
    let first = tokio::task::spawn_blocking({
        let (config_dir, paths, log) = (config_dir.clone(), paths.clone(), Arc::clone(&log));
        move || first_reads(&config_dir, &paths, &log)
    })
    .await
    .map_err(|error| ServeError::FirstRead(error.to_string()))?;
    let FirstReads {
        watches,
        enabled: initial_enabled,
        config,
        providers_fault,
    } = first;
    // A config.toml that does not parse at start puts the router in reduced mode: Claude models
    // only, no capture, no dashboard host, nothing deleted, until the file parses. A
    // providers.toml that does not parse at start serves Claude models only until it parses.
    let faults = Arc::new(FileFaults {
        config: ConfigState::at_start(config.fault.clone()),
        providers: ConfigState::at_start(providers_fault),
    });
    for broken in [faults.config.broken(), faults.providers.broken()]
        .into_iter()
        .flatten()
    {
        log(broken.log_line());
    }
    let initial_enabled = if faults.held_by().is_some() {
        Vec::new()
    } else {
        initial_enabled
    };
    let dashboard_hosts_now = Arc::new(RwLock::new(config.hosts));
    let capture_now = Arc::new(CaptureState::default());
    apply_capture(&capture_now, config.capture, &log);
    let reload_watches = Arc::new(Mutex::new(watches));

    let mut dashboard = feed::start(
        version.clone(),
        cleaned.clone(),
        paths.clone(),
        port,
        feed_sources(),
    );
    dashboard.hosts = {
        let hosts = Arc::clone(&dashboard_hosts_now);
        // The guard is never held across an await; a poisoned lock still holds a whole list.
        Arc::new(move || hosts.read().unwrap_or_else(|e| e.into_inner()).clone())
    };
    let history_db = paths.state_dir.join(HISTORY_FILE);
    let history_limit = history_wiring();
    dashboard.history = {
        let (db, scan) = (history_db.clone(), history_limit.scan.clone());
        Arc::new(move || history_upkeep::open_for_read(&db, &scan))
    };
    dashboard.text_db = huddle_history::text_path(&paths.state_dir);
    dashboard.retention = {
        let config = dashboard_hosts::config_path(&paths);
        Arc::new(move || dashboard_retention(&config))
    };
    dashboard.config_faults = {
        let faults = Arc::clone(&faults);
        Arc::new(move || {
            [faults.config.broken(), faults.providers.broken()]
                .into_iter()
                .flatten()
                .map(|broken| ConfigFaultView::of(&broken.fault, broken.mode))
                .collect()
        })
    };
    // The database is created and migrated once, here, so the writer threads that open it next
    // never race to create it.
    let opened = tokio::task::spawn_blocking({
        let db = history_db.clone();
        move || History::open(&db).map(drop)
    })
    .await;
    match opened {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log(format!("huddle-router: history: {error}")),
        Err(error) => log(format!("huddle-router: history: {error}")),
    }
    let history = Arc::new(HistoryBridge::start(&history_db, &log));
    let http2 = tokio::task::spawn_blocking({
        let config = dashboard_hosts::config_path(&paths);
        move || router_settings::http2_enabled(&config)
    })
    .await
    .unwrap_or(true);
    // This start's own boot number is stored before the first request is read, so a daemon that
    // takes over from another never shares a capture id with it.
    let boot = tokio::task::spawn_blocking({
        let (paths, db, log) = (paths.clone(), history_db.clone(), Arc::clone(&log));
        move || capture_boot::start(&paths, &db, &*log)
    })
    .await
    .unwrap_or_else(|error| {
        log(format!("huddle-router: capture ids off: {error}"));
        None
    });
    // The recorder asks the router for its held keys; the router is built after the recorder, so
    // the link is a weak one filled in below.
    let key_source: Arc<OnceLock<Weak<Router>>> = Arc::new(OnceLock::new());
    let held_keys = {
        let key_source = Arc::clone(&key_source);
        Arc::new(move || {
            key_source
                .get()
                .and_then(Weak::upgrade)
                .map_or_else(Vec::new, |router| router.held_keys())
        })
    };
    let recorder = Arc::new(
        RecorderSink::new(
            huddle_history::text_path(&paths.state_dir),
            Arc::clone(&log),
            held_keys,
        )
        .write_shapes_to(history_db.clone()),
    );
    let router = Router::with_tuning(
        RouterConfig {
            env: cleaned.clone(),
            paths: paths.clone(),
            port,
            anthropic_url,
            log: Arc::clone(&log),
            history: Some(recorder.tee(Some(history.clone()))),
            dashboard_hosts: Arc::clone(&dashboard.hosts),
            mcp: Some(mcp_mount(
                &version,
                &paths,
                &cleaned,
                port,
                executable.clone(),
                &history_limit,
                &log,
            )),
        },
        &initial_enabled,
        Tuning {
            http2,
            ..Tuning::default()
        },
    );
    if let Some(boot) = boot {
        router.set_capture_boot(boot);
    }
    if let Some(file) = faults.held_by() {
        router.hold_lanes(file);
    }
    router.set_config_faults(health_faults(&faults));
    let _ = key_source.set(Arc::downgrade(&router));
    router.set_capture_sink(recorder);
    capture_now.bind(router.capture_flag());
    // The lines logged before the router existed join the dashboard's recent events, and the
    // lines after them reach it through the router's own log.
    for line in took_over.iter().chain([&start_line]) {
        router.note_event(line);
    }
    let log = router.logger();
    if let Some(output) = &output {
        let _ = output.set(Arc::clone(&log));
    }

    // The handover socket gives the listening socket to the next binary without closing the
    // port; a socket that cannot open is logged and skipped, the router still serves.
    let (handed_tx, mut handed_rx) = mpsc::unbounded_channel::<u32>();
    let mut handover = (mode == Mode::Standalone)
        .then(|| serve_handover(&run_dir, port, &listener, handed_tx, Arc::clone(&log)));
    // The taker is awaited on its own task, so a prune running in the schedule arm sees a
    // handover between two steps instead of after its last one.
    let (leaving_tx, leaving) = watch::channel(false);
    let mut taker = tokio::spawn(async move {
        let taker = next_taker(&mut handed_rx, &mut supervisor_drain).await;
        let _ = leaving_tx.send(true);
        taker
    });

    // The record lands before the first request is answered; status and start read it. A
    // router without its record still serves.
    let record_path = run_dir.join(RECORD_FILE);
    if mode == Mode::Standalone {
        write_record(
            &record_path,
            port,
            &version,
            executable.as_deref(),
            &iso_utc_ms(now_ms()),
            &Workers::default(),
            &log,
        );
    }

    let (serve_stop, serve_stop_rx) = watch::channel(false);
    let tokio_listener = match tokio::net::TcpListener::from_std(listener) {
        Ok(listener) => listener,
        Err(error) => {
            return Err(ServeError::Bind {
                port,
                message: error.to_string(),
            });
        }
    };
    // The first sample lands before the first accept, so the first health answer has numbers.
    let fds = router.fd_gauge();
    sample_fds(&fds).await;
    let connections = router.connections();
    let admin = admin_handler(
        &router,
        dashboard,
        &cleaned,
        &paths,
        &history_limit.dashboard,
    );
    let mut serve_task = tokio::spawn(serve_tracked(
        tokio_listener,
        router.handler(Some(admin)),
        ServerLimits::default(),
        serve_stop_rx,
        Arc::clone(&connections),
        Arc::clone(&log),
    ));
    let tunnels = router.tunnels();
    // Serving has started: the scan for unused text parts runs beside it and never delays it.
    // A config.toml that does not parse says nothing about what to keep, so nothing is scanned.
    if faults.config.deletes_allowed() {
        tokio::spawn(scan_text_at_start(
            paths.clone(),
            capture_now.settings(),
            Arc::clone(&log),
        ));
    }

    // The reload, the RSS check, the open-file sample and the prune share one schedule: the
    // loop awaits each due job before it waits again, so one blocking read runs at a time.
    let rss_interval = interval_of(&cleaned);
    let mut schedule = Schedule::new(
        Instant::now(),
        POLL,
        rss_interval,
        Duration::ZERO,
        PRUNE_EVERY,
    );

    let mut stop = stop;
    let mut fill_timer = tokio::time::interval(FILL_EVERY);
    let mut text_timer = text_prune_timer();
    let mut last_wide: Option<u64> = None;
    let fill_gate = history_upkeep::FillGate::default();
    let mut rss_watch = RssWatch::new(ceiling_of(&cleaned), rss_interval);
    let outcome;
    loop {
        tokio::select! {
            _ = stop_fired(&mut stop) => {
                let _ = serve_stop.send(true);
                let limit = stop_limit(&cleaned);
                let drained = drain_all(&tunnels, &connections, limit).await;
                if drained.outcome == DrainOutcome::TimedOut {
                    log(drained.cut_line(&format!(
                        "stop limit reached after {:.1} s",
                        limit.as_secs_f64()
                    )));
                }
                // A clean stop takes the record with it; status reads no ghost.
                remove_record(mode, &record_path);
                outcome = Ok(ServeOutcome::Stopped);
                break;
            }
            // This arm always breaks: a finished `taker` handle is never polled again.
            Ok(Some(taker)) = &mut taker => {
                log(match taker {
                    Some(pid) => format!("huddle-router: handed over to pid {pid}; draining"),
                    None => "huddle-router: draining (handed over by the supervisor)".to_string(),
                });
                let _ = serve_stop.send(true);
                // The taker owns the port now: the socket file and this process's copy of the
                // listener go first, so nothing queues behind a router that no longer accepts.
                if let Some(handover) = handover.take() {
                    handover.stop();
                }
                // A signal ends the drain at once: the daemon is going anyway.
                log(format!(
                    "huddle-router: drain starts; {} tunnels and {} connections open",
                    tunnels.count(),
                    connections.count()
                ));
                let drain_started = Instant::now();
                tokio::select! {
                    drained = drain_all(&tunnels, &connections, drain_limit(&cleaned)) => {
                        if drained.outcome == DrainOutcome::TimedOut {
                            log(drained.cut_line("drain limit reached"));
                        } else {
                            log(format!(
                                "huddle-router: drained in {} ms",
                                drain_started.elapsed().as_millis()
                            ));
                        }
                    }
                    _ = stop_fired(&mut stop) => {}
                }
                // The record stays for the taker to overwrite.
                outcome = Ok(ServeOutcome::HandedOver);
                break;
            }
            served = &mut serve_task => {
                remove_record(mode, &record_path);
                match served {
                    Ok(Ok(())) => outcome = Ok(ServeOutcome::Stopped),
                    Ok(Err(error)) => {
                        log(format!("huddle-router: {error}"));
                        outcome = Ok(ServeOutcome::Stopped);
                    }
                    Err(error) => {
                        log(format!("huddle-router: serve: {error}"));
                        outcome = Ok(ServeOutcome::Stopped);
                    }
                }
                break;
            }
            _ = schedule.wait() => {
                let mut jobs = Jobs {
                    reload_watches: &reload_watches,
                    dashboard_hosts_now: &dashboard_hosts_now,
                    capture_now: &capture_now,
                    faults: &faults,
                    router: &router,
                    fds: &fds,
                    rss_watch: &mut rss_watch,
                    env: &cleaned,
                    paths: &paths,
                    port,
                    executable: executable.as_deref(),
                    log: &log,
                    stop: &stop,
                    leaving: &leaving,
                };
                schedule.run_due(&mut jobs).await;
            }
            _ = fill_timer.tick() => {
                let now = now_ms();
                let plan = history_upkeep::plan_fill(last_wide, now);
                let wide = plan.wide;
                if fill_history(&fill_gate, &paths, plan, &log) && wide {
                    last_wide = Some(now);
                }
            }
            _ = text_timer.tick() => prune_text(&paths, &capture_now, &faults.config, &log).await,
        }
    }
    taker.abort();
    if let Some(handover) = &handover {
        handover.stop();
    }
    // The writer flushes its queue when the last handle drops.
    drop(router);
    drop(history);
    drop(lock_guard);
    drop(lock_release);
    let reason = match &outcome {
        Ok(ServeOutcome::HandedOver) => "handover",
        _ => signal.get().copied().unwrap_or("stop"),
    };
    log(format!(
        "huddle-router: exit pid={} reason={reason}",
        std::process::id()
    ));
    outcome
}

/// A standalone daemon owns the record; a worker's parent does.
fn remove_record(mode: Mode, path: &Path) {
    if mode == Mode::Standalone {
        let _ = fs::remove_file(path);
    }
}

/// Resolves when `stop` becomes true; a dropped sender means nobody can stop this run, so it
/// never fires.
async fn stop_fired(stop: &mut watch::Receiver<bool>) {
    loop {
        if stop.wait_for(|value| *value).await.is_ok() {
            return;
        }
        std::future::pending::<()>().await;
    }
}

/// How many dials a listening socket holds while nobody accepts them: dials that arrive while a
/// taker sets up sit in the kernel queue instead of being refused.
const LISTEN_BACKLOG: libc::c_int = 1024;

/// Binds 127.0.0.1:`port` with a [`LISTEN_BACKLOG`] queue. `std::net::TcpListener::bind` would
/// take the OS default, which is far smaller on macOS.
fn bind_with_backlog(port: u16) -> io::Result<TcpListener> {
    // SAFETY: plain socket calls; the descriptor is owned here and closed on every error path
    // before `from_raw_fd` takes it.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // A process this daemon starts must not inherit the socket by accident; the supervisor
        // hands it to its worker on a descriptor of its own.
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            let error = io::Error::last_os_error();
            let _ = libc::close(fd);
            return Err(error);
        }
        // The reuse rule std's own bind applies, so a restart inside TIME_WAIT rebinds.
        let one: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            std::ptr::addr_of!(one).cast(),
            std::mem::size_of_val(&one) as libc::socklen_t,
        ) != 0
        {
            let error = io::Error::last_os_error();
            let _ = libc::close(fd);
            return Err(error);
        }
        #[cfg(target_os = "macos")]
        let addr = libc::sockaddr_in {
            sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: port.to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        #[cfg(not(target_os = "macos"))]
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: port.to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        if libc::bind(
            fd,
            std::ptr::addr_of!(addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
        {
            let error = io::Error::last_os_error();
            let _ = libc::close(fd);
            return Err(error);
        }
        if libc::listen(fd, LISTEN_BACKLOG) != 0 {
            let error = io::Error::last_os_error();
            let _ = libc::close(fd);
            return Err(error);
        }
        Ok(TcpListener::from_raw_fd(fd))
    }
}

/// The Anthropic the Claude models go to: `$HUDDLE_ROUTER_ANTHROPIC_URL`, else Anthropic
/// itself. The override must name a scheme and a host.
pub(crate) fn anthropic_url(env: &Env) -> Result<hyper::Uri, String> {
    let raw = env
        .get("HUDDLE_ROUTER_ANTHROPIC_URL")
        .filter(|value| !value.is_empty())
        .unwrap_or(ANTHROPIC_DEFAULT);
    let url: hyper::Uri = raw
        .parse()
        .map_err(|error| format!("huddle-router: $HUDDLE_ROUTER_ANTHROPIC_URL: {error}"))?;
    if url.scheme_str().is_none() || url.host().is_none() {
        return Err(format!(
            "huddle-router: $HUDDLE_ROUTER_ANTHROPIC_URL: {raw} names no scheme or host"
        ));
    }
    Ok(url)
}

/// Makes the run dir, 0700 when missing, and its parent with it; a failure is logged and the
/// daemon still serves without record, lock and handover socket.
pub(crate) fn make_run_dir(run_dir: &Path, log: &Logger) {
    if let Err(error) = create_dir(run_dir, DIR_MODE) {
        log(format!("huddle-router: {error}"));
    }
}

/// The ends the daemon's two history readers take from one limit: the dashboard's cache
/// shares `dashboard` and the MCP sources' history reads take their permits from `mcp`.
/// The two ends are built here as one value over one limit: `serve` calls this once, passes
/// `dashboard` to `admin_handler` and a clone of `mcp` to `mcp_mount`, which hands it to
/// `mcp_http::service`. Both readers' long calls take their scan threads from `scan`.
pub struct HistoryWiring {
    /// The limit the dashboard's history cache shares.
    pub dashboard: Arc<HistoryLimit>,
    /// The permit an MCP source's history reads take.
    pub mcp: HistoryPermit,
    /// The process's scan threads, cloned into the dashboard's opener and the MCP machine.
    pub scan: ScanBudget,
}

/// Builds the daemon's history wiring: one limit, the two reader ends that share it, and one
/// scan budget.
pub fn history_wiring() -> HistoryWiring {
    let limit = Arc::new(HistoryLimit::default());
    HistoryWiring {
        dashboard: Arc::clone(&limit),
        mcp: mcp_http::history_permit(&limit),
        scan: ScanBudget::new(),
    }
}

/// The handler for the page, the state, the live feed, the history and the model picker: the
/// dashboard over the router's live state, its upstream client and its provider list. Feeds end when the router
/// leaves Serving, and finished requests are credited off the request path.
fn admin_handler(
    router: &Arc<Router>,
    mut inputs: DashboardInputs,
    env: &Env,
    paths: &Paths,
    history_limit: &Arc<HistoryLimit>,
) -> Handler {
    let tunnels = router.tunnels();
    inputs.connections = Arc::new(move || tunnels.count());
    let keys_for: huddle_dashboard::quota::KeysFor = {
        let (env, paths) = (env.clone(), paths.clone());
        Arc::new(move |provider| sources_for(provider, &env, &paths))
    };
    let quota = QuotaFetcher::new(router.client(), Arc::clone(&keys_for), catalog_urls(env));
    let picker = ModelPicker {
        lists: ModelLists::new(router.client(), keys_for, catalog_list_urls(env)),
        paths: paths.clone(),
        pick: Arc::new(SetupPick::default()),
    };
    let providers = {
        let router = Arc::clone(router);
        Arc::new(move || router.providers())
    };
    let dashboard = Arc::new(
        Dashboard::new(router.live(), inputs, providers)
            .with_history_limit(Arc::clone(history_limit))
            .with_quota(quota)
            .with_model_picker(picker)
            .ending_with(router.connections().phase_signal()),
    );
    dashboard.credit_after_finishes();
    dashboard.handler()
}

/// The dashboard's pick path: the id rule and `apply_pick`, the ones the `models` command uses.
/// One pick runs at a time: settings.json and the agent files are written through temp names
/// that are unique per process, not per thread.
#[derive(Default)]
pub struct SetupPick {
    one_at_a_time: Mutex<()>,
}

impl PickPath for SetupPick {
    fn listable(&self, provider: &'static Provider, id: &str) -> bool {
        plain_id(id) && claims(provider, id)
    }

    fn pick(
        &self,
        paths: &Paths,
        provider: &'static Provider,
        current: Option<&[String]>,
        ids: &[String],
    ) -> PickResult {
        let _turn = self
            .one_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let next = match checked_ids(provider, ids) {
            Ok(next) => next,
            Err(refused) => return PickResult::Refused(refused.line(provider)),
        };
        let outcome = apply_pick(paths, provider, current, &next);
        PickResult::Done(PickDone {
            state: match outcome.state {
                PickState::Applied => AnswerState::Applied,
                PickState::NotSetUp => AnswerState::NotSetUp,
                PickState::SaveFailed => AnswerState::SaveFailed,
                PickState::ApplyFailed => AnswerState::ApplyFailed,
            },
            changed: outcome.changed,
            lines: outcome.lines,
        })
    }
}

/// The wrapper that mounts `/mcp` on the router's forward handler. The token is made here, and
/// the tools report `executable` (the running binary) as the one that serves them.
fn mcp_mount(
    version: &str,
    paths: &Paths,
    env: &Env,
    port: u16,
    executable: Option<PathBuf>,
    history: &HistoryWiring,
    log: &Logger,
) -> McpMount {
    let token_path = token_path(paths);
    if let Err(error) = McpToken::ensure(&token_path) {
        log(format!("mcp: token {error}; /mcp refuses every request"));
    }
    let service = mcp_http::service(
        version,
        Machine {
            binary: executable.unwrap_or_else(|| "huddle".into()),
            paths: paths.clone(),
            env: env.clone(),
            port,
            scan: history.scan.clone(),
        },
        Arc::clone(&history.mcp),
    );
    Arc::new(move |forward| {
        with_mcp(
            forward,
            service.clone(),
            McpGuard {
                port,
                token_path: token_path.clone(),
            },
        )
    })
}

/// What the dashboard's feed reads from this process: its CPU and memory, the days of finished
/// jobs to list and the router's record.
fn feed_sources() -> FeedSources {
    let watch = CpuWatch::new();
    FeedSources {
        process: Arc::new(move || watch.read(std::process::id()).unwrap_or_default()),
        keep_days: history_upkeep::DEFAULT_KEEP_DAYS,
        router_record: Arc::new(|paths| {
            read_record(paths).map(|record| FeedRecord {
                pid: record.pid,
                worker: record.worker,
                restarts: record.restarts,
                last_restart: record.last_restart,
            })
        }),
    }
}

/// Writes the record: the pid to signal, the port to talk to, the binary that serves, when it
/// came up and the worker pid (0 when the daemon serves itself). A failure is logged and the router serves on.
/// What the record says about the worker under a supervising parent.
#[derive(Debug, Default, Clone)]
pub(crate) struct Workers {
    /// The worker's pid; 0 for a daemon with no worker.
    pub pid: u32,
    /// How many times the parent restarted the worker.
    pub restarts: u32,
    /// How the last worker ended, such as `signal 9`; empty before the first restart.
    pub last_restart: String,
}

pub(crate) fn write_record(
    path: &Path,
    port: u16,
    version: &str,
    executable: Option<&Path>,
    started: &str,
    workers: &Workers,
    log: &Logger,
) {
    let pid = std::process::id();
    let record = RouterRecord {
        pid,
        port,
        version: version.to_string(),
        executable: executable
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
        started: started.to_string(),
        start: start_token(pid).unwrap_or_default(),
        worker: workers.pid,
        restarts: workers.restarts,
        last_restart: workers.last_restart.clone(),
    };
    match toml::to_string(&record) {
        Ok(text) => {
            if let Err(error) = write_atomic(path, text.as_bytes(), FILE_MODE) {
                log(format!("huddle-router: {error}"));
            }
        }
        Err(error) => log(format!("huddle-router: {error}")),
    }
}

/// Starts one fill of the history database's missing usage from the session logs, on its own
/// thread, unless the last one still runs. The caller never waits for it. A wide fill asks for
/// every missing id again and re-reads from their start only the logs that named one, so a row
/// the narrow fills gave up on gets a new hour, and logs one line of counts. A failure is one log line. Returns whether a fill started;
/// false when the last one still runs.
fn fill_history(
    gate: &history_upkeep::FillGate,
    paths: &Paths,
    plan: FillPlan,
    log: &Logger,
) -> bool {
    let db = paths.state_dir.join(HISTORY_FILE);
    let claude_dir = paths.claude_dir.clone();
    let now = now_ms();
    let log = Arc::clone(log);
    gate.start(move |state| {
        if plan.wide {
            state.widen();
            match history_upkeep::fill_report(state, &db, &claude_dir, now, plan.window_ms) {
                Ok(report) => log(report.log_line()),
                Err(error) => log(format!("huddle-router: history fill: {error}")),
            }
        } else if let Err(error) =
            history_upkeep::fill_with(state, &db, &claude_dir, now, plan.window_ms)
        {
            log(format!("huddle-router: history fill: {error}"));
        }
    })
}

/// The daemon's periodic jobs with what each needs.
struct Jobs<'a> {
    reload_watches: &'a Arc<Mutex<Watches>>,
    dashboard_hosts_now: &'a RwLock<Vec<String>>,
    capture_now: &'a CaptureState,
    faults: &'a FileFaults,
    router: &'a Arc<Router>,
    fds: &'a Arc<FdGauge>,
    rss_watch: &'a mut RssWatch,
    env: &'a Env,
    paths: &'a Paths,
    port: u16,
    executable: Option<&'a Path>,
    log: &'a Logger,
    /// The run loop's stop signal; a prune asks it between steps.
    stop: &'a watch::Receiver<bool>,
    /// Set once the socket is handed over; a prune asks it between steps too.
    leaving: &'a watch::Receiver<bool>,
}

impl Runner for Jobs<'_> {
    async fn run(&mut self, job: Job) {
        match job {
            Job::Reload => {
                reload_tick(
                    self.reload_watches,
                    self.dashboard_hosts_now,
                    self.capture_now,
                    self.faults,
                    self.router,
                    self.paths,
                    self.log,
                )
                .await
            }
            Job::Rss => {
                rss_check(
                    self.rss_watch,
                    self.env,
                    self.paths,
                    self.port,
                    self.executable,
                    self.log,
                )
                .await
            }
            Job::Fds => sample_fds(self.fds).await,
            Job::Prune => {
                prune_history(
                    self.paths,
                    &self.faults.config,
                    self.log,
                    self.stop.clone(),
                    self.leaving.clone(),
                )
                .await
            }
        }
    }
}

/// The files the reload poll watches: providers.toml and config.toml.
type Watches = (ProvidersWatch, ConfigWatch);

/// What the daemon reads from its config files before it serves.
struct FirstReads {
    watches: Watches,
    enabled: Vec<String>,
    config: ConfigRead,
    /// Set when providers.toml does not parse.
    providers_fault: Option<huddle_config::fault::Fault>,
}

/// The watches and their first answers. The providers baseline is taken before the first read:
/// a provider enabled while the daemon starts changes the file after this snapshot, so the first
/// tick swaps instead of missing it. Blocking: it stats and reads files.
fn first_reads(config_dir: &Path, paths: &Paths, log: &Logger) -> FirstReads {
    let providers_watch = ProvidersWatch::new(config_dir.to_path_buf(), provider_ids().to_vec());
    let providers_fault = providers_watch.fault();
    let enabled = match providers_fault {
        Some(_) => Vec::new(),
        None => read_enabled(config_dir, &provider_ids()).unwrap_or_else(|error| {
            log(format!("huddle-router: {error}"));
            Vec::new()
        }),
    };
    let mut config_watch = ConfigWatch::new(dashboard_hosts::config_path(paths));
    let config = config_watch.tick(&**log);
    FirstReads {
        watches: (providers_watch, config_watch),
        enabled,
        config,
        providers_fault,
    }
}

/// Applies one poll of `[capture]`: stores it and logs a flip of the flag.
fn apply_capture(state: &CaptureState, settings: CaptureSettings, log: &Logger) {
    if state.apply(settings) != settings.enabled {
        log(format!(
            "huddle-router: capture {}",
            if settings.enabled { "on" } else { "off" }
        ));
    }
}

/// One reload of the provider, dashboard-host and capture settings, read off the async runtime,
/// then applied. While config.toml does not parse, the hosts and capture of the last good read
/// stay; while providers.toml does not parse, the lanes stay. A file the router started on broken
/// holds every lane until it parses; then the router reads providers.toml and builds its lanes.
async fn reload_tick(
    watches: &Arc<Mutex<Watches>>,
    dashboard_hosts_now: &RwLock<Vec<String>>,
    capture_now: &CaptureState,
    faults: &FileFaults,
    router: &Arc<Router>,
    paths: &Paths,
    log: &Logger,
) {
    let polled = tokio::task::spawn_blocking({
        let watches = Arc::clone(watches);
        let log = Arc::clone(log);
        move || {
            let mut watches = watches.lock().unwrap_or_else(|e| e.into_inner());
            let (providers, config) = &mut *watches;
            let config = config.tick(&*log);
            let action = providers.tick(&*log);
            (config, action, providers.fault())
        }
    })
    .await;
    let (config, action, providers_fault) = match polled {
        Ok(answer) => answer,
        Err(error) => {
            log(format!("huddle-router: reload poll: {error}"));
            return;
        }
    };
    let held_before = faults.held_by();
    let config_change = faults.config.apply(config.fault);
    let mut providers_change = faults.providers.apply(providers_fault);
    // A providers.toml that breaks while the lanes are held has no last good lanes to keep: it
    // holds them itself, so fixing config.toml never lets a provider model reach Anthropic.
    if held_before.is_some() {
        faults.providers.reduce();
        if let Change::Broke(broken) = &mut providers_change {
            broken.mode = FaultMode::Reduced;
        }
    }
    for change in [config_change, providers_change] {
        match change {
            Change::Same => {}
            Change::Broke(broken) => log(broken.log_line()),
            Change::Fixed { file, .. } => log(format!("huddle-router: {file} parses again")),
        }
    }
    router.set_config_faults(health_faults(faults));
    apply_capture(capture_now, config.capture, log);
    *dashboard_hosts_now
        .write()
        .unwrap_or_else(|e| e.into_inner()) = config.hosts;
    let action = match (held_before, faults.held_by()) {
        (_, Some(file)) => {
            if held_before != Some(file) {
                router.hold_lanes(file);
            }
            return;
        }
        (Some(_), None) => ReloadAction::Swap(enabled_now(paths.config_dir.clone(), log).await),
        (None, None) => action,
    };
    if let ReloadAction::Swap(names) = action {
        router.reload(&names);
        if names.is_empty() {
            log("huddle-router: now serving no provider".to_string());
        } else {
            log(format!("huddle-router: now serving {}", names.join(", ")));
        }
    }
}

/// The settings files held as broken, as the health answer names them.
fn health_faults(faults: &FileFaults) -> Vec<HealthFault> {
    [faults.config.broken(), faults.providers.broken()]
        .into_iter()
        .flatten()
        .map(|broken| HealthFault {
            file: broken.fault.file,
            mode: broken.mode.name(),
        })
        .collect()
}

/// The providers providers.toml enables now, read off the async runtime; none when it cannot be
/// read, which is logged.
async fn enabled_now(config_dir: PathBuf, log: &Logger) -> Vec<String> {
    let read =
        tokio::task::spawn_blocking(move || read_enabled(&config_dir, &provider_ids())).await;
    match read {
        Ok(Ok(names)) => names,
        Ok(Err(error)) => {
            log(format!("huddle-router: {error}"));
            Vec::new()
        }
        Err(error) => {
            log(format!("huddle-router: reload poll: {error}"));
            Vec::new()
        }
    }
}

/// One sample of the open-file limit and count, read off the async runtime and stored for the
/// health answer. A failed read leaves the last sample in place.
async fn sample_fds(gauge: &Arc<FdGauge>) {
    let sampled = tokio::task::spawn_blocking(|| {
        let limit = fds::limit()?;
        fds::open_count().map(|open| (limit.soft, open))
    })
    .await;
    if let Ok(Ok((limit, open))) = sampled {
        gauge.set(limit, open);
    }
}

/// How much history the dashboard says is kept: what the next prune will use, or why it prunes
/// none. A config.toml that does not parse is the config banner's to say.
fn dashboard_retention(config: &Path) -> Retention {
    match history_upkeep::retention_days(config) {
        Ok(days) => Retention::Days(days),
        Err(history_upkeep::PruneSkip::ConfigUnreadable) => Retention::ConfigFault,
        Err(skip) => Retention::NotPruning(skip.cause()),
    }
}

/// One prune of the history database, off the async runtime. It ends between two steps once
/// `stop` or `leaving` is set, so a stop or a handover never waits for a long prune; the next
/// prune carries on. A failure, or a prune skipped over a config that cannot say the keep time,
/// is one log line. While config.toml does not parse, nothing is pruned and nothing more is
/// logged: the fault has its own line.
async fn prune_history(
    paths: &Paths,
    config_state: &ConfigState,
    log: &Logger,
    stop: watch::Receiver<bool>,
    leaving: watch::Receiver<bool>,
) {
    if !config_state.deletes_allowed() {
        return;
    }
    let db = paths.state_dir.join(HISTORY_FILE);
    let config = dashboard_hosts::config_path(paths);
    let now = now_ms();
    let pruned = tokio::task::spawn_blocking(move || {
        history_upkeep::prune(&db, &config, now, || *stop.borrow() || *leaving.borrow())
    })
    .await;
    match pruned {
        Ok(Ok(history_upkeep::PruneOutcome::Pruned(_))) => {}
        Ok(Ok(history_upkeep::PruneOutcome::Skipped(skip))) => log(skip.log_line()),
        Ok(Err(error)) => log(format!("huddle-router: history prune: {error}")),
        Err(error) => log(format!("huddle-router: history prune: {error}")),
    }
}

/// The start's one scan of the captured text for parts no text uses, then one prune under
/// `settings`, in order in one task off the async runtime, so the two never race for the write
/// lock. Each failure is one log line; a missing store is skipped. Each step checks config.toml
/// again right before it deletes, so a file that broke since the last poll stops it.
async fn scan_text_at_start(paths: Paths, settings: CaptureSettings, log: Logger) {
    let path = huddle_history::text_path(&paths.state_dir);
    let config = dashboard_hosts::config_path(&paths);
    let now = now_ms();
    let task_log = Arc::clone(&log);
    let done = tokio::task::spawn_blocking(move || {
        if fault::check_config(&config).is_err() {
            return;
        }
        match text_upkeep::start_scan(&path) {
            Ok(Some(line)) => task_log(line),
            Ok(None) => {}
            Err(error) => task_log(format!("huddle-router: text start scan: {error}")),
        }
        if fault::check_config(&config).is_err() {
            return;
        }
        match text_upkeep::prune_once(&path, settings, now) {
            Ok(Some(line)) => task_log(line),
            Ok(None) => {}
            Err(error) => task_log(format!("huddle-router: text prune: {error}")),
        }
    })
    .await;
    if let Err(error) = done {
        log(format!("huddle-router: text start scan: {error}"));
    }
}

/// One prune of the captured text, off the async runtime, under the current `[capture]`
/// settings. A failure is one log line; a missing store is skipped, and so is every prune while
/// config.toml does not parse: the task checks the file again right before it deletes, so a
/// file that broke since the last poll stops it too.
async fn prune_text(
    paths: &Paths,
    capture_now: &CaptureState,
    config_state: &ConfigState,
    log: &Logger,
) {
    if !config_state.deletes_allowed() {
        return;
    }
    let path = huddle_history::text_path(&paths.state_dir);
    let config = dashboard_hosts::config_path(paths);
    let settings = capture_now.settings();
    let now = now_ms();
    let pruned = tokio::task::spawn_blocking(move || {
        if fault::check_config(&config).is_err() {
            return Ok(None);
        }
        text_upkeep::prune_once(&path, settings, now)
    })
    .await;
    match pruned {
        Ok(Ok(Some(line))) => log(line),
        Ok(Ok(None)) => {}
        Ok(Err(error)) => log(format!("huddle-router: text prune: {error}")),
        Err(error) => log(format!("huddle-router: text prune: {error}")),
    }
}

/// One memory check: the resident size read off the runtime, the decision, and on a handover
/// the spawn of this binary as `router serve --takeover`. A read error is logged and the check
/// moves on; a spawn error is logged, the try still counts.
async fn rss_check(
    watch: &mut RssWatch,
    env: &Env,
    paths: &Paths,
    port: u16,
    executable: Option<&Path>,
    log: &Logger,
) {
    let pid = std::process::id();
    let rss = match tokio::task::spawn_blocking(move || read_rss(pid)).await {
        Ok(Ok(rss)) => rss,
        Ok(Err(error)) => {
            log(format!("huddle-router: RSS: {error}"));
            return;
        }
        Err(error) => {
            log(format!("huddle-router: RSS: {error}"));
            return;
        }
    };
    if let RssDecision::HandOver { lines } = watch.decide(rss, Instant::now()) {
        for line in lines {
            log(line);
        }
        let Some(executable) = executable else {
            log("huddle-router: handover: the executable is unknown".to_string());
            return;
        };
        let spawn = {
            let env = env.clone();
            let paths = paths.clone();
            let executable = executable.to_path_buf();
            let log = Arc::clone(log);
            tokio::task::spawn_blocking(move || {
                if let Err(error) = spawn_serve(
                    &env,
                    &paths,
                    port,
                    &executable,
                    &["--takeover", "--by", "memory ceiling"],
                ) {
                    log(format!("huddle-router: handover: {error}"));
                }
            })
            .await
        };
        if let Err(error) = spawn {
            log(format!("huddle-router: handover: {error}"));
        }
    }
}

/// Takes the router lock once the previous daemon lets go and holds it until the returned
/// receiver drops: a takeover start serves the port before it can prove it is the one daemon, and
/// the lock catches up with it. The waiting thread ends once it has the lock: the guard waits in
/// the channel, and dropping the receiver drops it, also when it arrives after the drop. It also
/// ends within one poll of the receiver dropping, before it tries the lock again, so a run that
/// is over creates no file. A wait that fails is logged, the daemon serves unheld.
fn hold_lock_behind_the_run(
    run_dir: PathBuf,
    log: Logger,
) -> tokio::sync::oneshot::Receiver<singleton::LockGuard> {
    let (guard_tx, guard_rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let path = run_dir.join(LOCK_FILE);
        let deadline = Instant::now() + TAKEOVER_LOCK_WAIT;
        loop {
            if guard_tx.is_closed() {
                return;
            }
            match singleton::lock(&path, ROUTER_NAME) {
                Ok(guard) => return drop(guard_tx.send(guard)),
                Err(error @ SingletonError::Held(_)) if Instant::now() >= deadline => {
                    return log(singleton_line(&error));
                }
                Err(SingletonError::Held(_)) => std::thread::sleep(LOCK_POLL),
                Err(error) => return log(singleton_line(&error)),
            }
        }
    });
    guard_rx
}

/// One log line for a lock failure.
pub(crate) fn singleton_line(error: &SingletonError) -> String {
    match error {
        SingletonError::Held(held) => format!("huddle-router: {held}"),
        SingletonError::Io { path, source } => {
            format!("huddle-router: {}: {source}", path.display())
        }
    }
}

/// The hourly text prune's timer. Its first tick comes one period after start: the start's
/// scan-then-prune covers the first hour, and the timer never races it for the write lock.
fn text_prune_timer() -> tokio::time::Interval {
    tokio::time::interval_at(
        tokio::time::Instant::now() + text_upkeep::EVERY,
        text_upkeep::EVERY,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_testkit::temp_home::TempHome;

    #[tokio::test]
    async fn c05_the_start_prunes_text_past_its_keep() {
        use huddle_history::{StoredPart, StoredText, TextStore, text_path};
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        let path = text_path(&paths.state_dir);
        let day_ms = 86_400_000;
        let old = StoredText {
            capture: 1,
            at_ms: now_ms() - 8 * day_ms,
            messages: vec![[1; 32]],
            parts: vec![([1; 32], StoredPart::plain(b"old".to_vec()))],
            ..StoredText::default()
        };
        TextStore::open(&path)
            .expect("open")
            .put(&old)
            .expect("old");
        let settings = CaptureSettings {
            enabled: false,
            keep_days: 7,
            max_mb: 2048,
        };
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = Arc::clone(&lines);
        let log: Logger = Arc::new(move |line| sink.lock().expect("lines").push(line));
        scan_text_at_start(paths, settings, log).await;
        let store = TextStore::open_read(&path).expect("open");
        assert!(store.get(1).expect("get").is_none(), "the old text stayed");
        let lines = lines.lock().expect("lines").clone();
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("huddle-router: text prune: ")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn s89_a_prune_pass_deletes_nothing_while_config_is_broken() {
        use huddle_config::fault::Fault;
        use huddle_history::{History, Row, StoredPart, StoredText, TextStore, text_path};
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        let day_ms = 86_400_000;
        let db = paths.state_dir.join(HISTORY_FILE);
        History::open(&db)
            .expect("history")
            .insert(&[Row {
                at_ms: now_ms() - 400 * day_ms,
                model: "claude-old".into(),
                ..Row::default()
            }])
            .expect("insert");
        let text = text_path(&paths.state_dir);
        TextStore::open(&text)
            .expect("open")
            .put(&StoredText {
                capture: 1,
                at_ms: now_ms() - 30 * day_ms,
                messages: vec![[1; 32]],
                parts: vec![([1; 32], StoredPart::plain(b"old".to_vec()))],
                ..StoredText::default()
            })
            .expect("put");
        // The file broke while the router ran: the settings of the last good read stay.
        let state = ConfigState::at_start(None);
        state.apply(Some(Fault {
            file: fault::CONFIG_FILE,
            position: None,
        }));
        let capture = CaptureState::default();
        capture.apply(CaptureSettings {
            enabled: true,
            keep_days: 1,
            max_mb: 1,
        });
        let log: Logger = Arc::new(|_| {});
        let (_stop, stop) = watch::channel(false);
        let (_leaving, leaving) = watch::channel(false);
        prune_history(&paths, &state, &log, stop, leaving).await;
        prune_text(&paths, &capture, &state, &log).await;
        let rows: i64 = rusqlite::Connection::open(&db)
            .expect("open")
            .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
            .expect("count");
        assert_eq!(rows, 1, "the old history row stayed");
        let store = TextStore::open_read(&text).expect("open");
        assert!(store.get(1).expect("get").is_some(), "the old text stayed");
    }

    #[tokio::test]
    async fn s90_a_text_prune_checks_config_toml_again_before_it_deletes() {
        use huddle_history::{StoredPart, StoredText, TextStore, text_path};
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        let text = text_path(&paths.state_dir);
        TextStore::open(&text)
            .expect("open")
            .put(&StoredText {
                capture: 1,
                at_ms: now_ms() - 30 * 86_400_000,
                messages: vec![[1; 32]],
                parts: vec![([1; 32], StoredPart::plain(b"old".to_vec()))],
                ..StoredText::default()
            })
            .expect("put");
        // The file broke after the last poll: the state still says it parses.
        let config = dashboard_hosts::config_path(&paths);
        std::fs::create_dir_all(config.parent().expect("parent")).expect("mkdir");
        std::fs::write(&config, "[capture]\nkeep_days = = 1\n").expect("write");
        let settings = CaptureSettings {
            enabled: true,
            keep_days: 1,
            max_mb: 1,
        };
        let capture = CaptureState::default();
        capture.apply(settings);
        let log: Logger = Arc::new(|_| {});
        scan_text_at_start(paths.clone(), settings, Arc::clone(&log)).await;
        prune_text(&paths, &capture, &ConfigState::default(), &log).await;
        let store = TextStore::open_read(&text).expect("open");
        assert!(store.get(1).expect("get").is_some(), "the old text stayed");
    }

    #[tokio::test]
    async fn c05_the_first_text_prune_waits_a_period() {
        let mut timer = text_prune_timer();
        let first = tokio::time::timeout(Duration::from_millis(200), timer.tick()).await;
        assert!(first.is_err(), "the first text prune ran at start");
    }

    /// Runs one prune against a home whose `config.toml` holds `config`, and answers the lines
    /// it logged.
    async fn prune_lines(config: &str) -> Vec<String> {
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        let config_path = dashboard_hosts::config_path(&paths);
        std::fs::create_dir_all(config_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&config_path, config).expect("write");
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = Arc::clone(&lines);
        let log: Logger = Arc::new(move |line| sink.lock().expect("lines").push(line));
        let (_stop, stop) = watch::channel(false);
        let (_leaving, leaving) = watch::channel(false);
        prune_history(&paths, &ConfigState::default(), &log, stop, leaving).await;
        lines.lock().map(|lines| lines.clone()).expect("lines")
    }

    #[test]
    fn s86_the_dashboard_says_what_the_next_prune_will_do() {
        let home = TempHome::new();
        let config = home.root().join("config.toml");
        assert_eq!(dashboard_retention(&config), Retention::Days(90));
        std::fs::write(&config, "[history]\nkeep_days = 7\n").expect("write");
        assert_eq!(dashboard_retention(&config), Retention::Days(7));
        std::fs::write(&config, "[history]\nkeep_days = 365\nsecret-marker = = 1\n")
            .expect("write");
        assert_eq!(dashboard_retention(&config), Retention::ConfigFault);
        std::fs::write(&config, "[history]\nkeep_days = \"secret-marker\"\n").expect("write");
        assert_eq!(
            dashboard_retention(&config),
            Retention::NotPruning(
                "[history] keep_days in config.toml is not a positive whole number"
            )
        );
        std::fs::write(&config, "history = 5\n").expect("write");
        assert_eq!(
            dashboard_retention(&config),
            Retention::NotPruning("[history] in config.toml is not a table")
        );
    }

    #[tokio::test]
    async fn s78_a_skipped_prune_logs_one_line_that_names_the_cause_not_the_text() {
        let unparsable = prune_lines("[history]\nkeep_days = 365\nsecret-marker = = 1\n").await;
        assert_eq!(
            unparsable,
            vec![
                history_upkeep::PruneSkip::ConfigUnreadable
                    .log_line()
                    .to_string()
            ]
        );
        let invalid = prune_lines("[history]\nkeep_days = \"secret-marker\"\n").await;
        assert_eq!(
            invalid,
            vec![
                history_upkeep::PruneSkip::KeepDaysInvalid
                    .log_line()
                    .to_string()
            ]
        );
        assert!(
            invalid[0].contains("keep_days") && !invalid[0].contains("secret-marker"),
            "{invalid:?}"
        );
        let not_a_table = prune_lines("history = \"secret-marker\"\n").await;
        assert_eq!(
            not_a_table,
            vec![
                history_upkeep::PruneSkip::HistoryInvalid
                    .log_line()
                    .to_string()
            ]
        );
        assert!(!not_a_table[0].contains("secret-marker"), "{not_a_table:?}");
    }

    #[tokio::test]
    async fn l11_the_takeover_lock_is_held_by_the_receiver_and_freed_when_it_drops() {
        let home = TempHome::new();
        let run_dir = home.root().join("r");
        let path = run_dir.join(LOCK_FILE);
        let previous = singleton::lock(&path, "previous").expect("previous daemon's lock");
        let held = hold_lock_behind_the_run(run_dir, Arc::new(|_| {}));
        // The wait joins the queue behind the previous daemon.
        drop(previous);
        let deadline = Instant::now() + Duration::from_secs(10);
        while singleton::lock(&path, "probe").is_ok() {
            assert!(Instant::now() < deadline, "the lock was never taken");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // A second router cannot take it while the receiver lives.
        assert!(singleton::lock(&path, "second").is_err());
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(10);
        while singleton::lock(&path, "after").is_err() {
            assert!(Instant::now() < deadline, "the lock was never freed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
