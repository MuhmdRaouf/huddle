//! What the dashboard shows about the machine around the router: whether Claude Code points at
//! it, which providers hold a key, the delegated jobs, Claude Code's sessions and the projects'
//! worktrees, the plugin and harness checks and the router's own load. The reads touch the
//! disk, git, `ps` and the key store, so each runs on a blocking thread behind a `Cache`, and
//! only when a snapshot asks for it. With no page open nothing is asked, so nothing runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::dashboard::DashboardInputs;
use crate::history_view::Retention;
use crate::live_view::{JobRow, ProcessUsage, SessionsReading, Supervision, Wiring, WiringState};
use huddle_catalog::providers::providers;
use huddle_config::clock::now_ms;
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_jobs::overview::{finished, overview};
use huddle_keystore::port::{Keystore, platform_default};
use huddle_sessions::{Limits, Session, SessionScanner, Worktree, worktrees};
use tokio::runtime::Handle;

use self::checks::harnesses::{self};
use self::checks::plugins::{self, PluginsReport};
use self::key_presence::KeyPresence;
use self::read_cache::{Cache, Read};

pub mod checks;
mod key_presence;
mod read_cache;

/// How long the wiring and job reading is kept.
const WINDOW: Duration = Duration::from_secs(10);
/// How long the session and worktree reading is kept.
const SESSIONS_WINDOW: Duration = Duration::from_secs(5);
/// How long the router's own CPU and memory reading is kept.
const PROCESS_WINDOW: Duration = Duration::from_secs(5);
/// How long the plugin checks are kept.
const PLUGINS_WINDOW: Duration = Duration::from_secs(30);
/// How long the harness checks are kept: each one runs the harness's version probe.
const HARNESSES_WINDOW: Duration = Duration::from_secs(600);
/// The longest a harness check may be while the Harnesses page is open and asks for a fresh one.
const HARNESSES_FRESH: Duration = Duration::from_secs(60);

/// The part of the router's record the feed reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterRecord {
    pub pid: u32,
    pub worker: u32,
    pub restarts: u32,
    pub last_restart: String,
}

/// Reads the router's record under a state folder.
pub type RecordReader = Arc<dyn Fn(&Paths) -> Option<RouterRecord> + Send + Sync>;

/// What the feed reads from the process that runs it.
pub struct FeedSources {
    /// The router process's CPU and memory, read off the async task.
    pub process: Arc<dyn Fn() -> ProcessUsage + Send + Sync>,
    /// How many days of finished jobs the page lists.
    pub keep_days: u64,
    /// The router's record, `None` when there is none.
    pub router_record: RecordReader,
}

/// The state a finished wiring read shows.
fn wiring_state_of(wiring: Wiring) -> WiringState {
    if wiring.proxy && wiring.ca {
        WiringState::Ok
    } else {
        WiringState::Bad
    }
}

/// One read of the wiring, the keys and the jobs.
#[derive(Default)]
struct Reading {
    wiring_state: WiringState,
    wiring: Wiring,
    keys: HashMap<&'static str, bool>,
    jobs: Vec<JobRow>,
}

/// The dashboard's inputs. Until the first read lands, the wiring is off and checking, no lane
/// has a key answer and no job, session or check shows. Called inside the runtime.
pub fn start(
    version: String,
    env: Env,
    paths: Paths,
    port: u16,
    sources: FeedSources,
) -> DashboardInputs {
    let FeedSources {
        process: read_process,
        keep_days,
        router_record,
    } = sources;
    let runtime = Handle::current();
    // The key reading and the plugin checks share one answer per 60 s.
    let presence = Arc::new(KeyPresence::new(
        {
            let (env, paths) = (env.clone(), paths.clone());
            move || read_keys(&env, &*platform_default(&paths))
        },
        Instant::now,
        key_presence::WINDOW,
    ));
    let reading: Read<Reading> = {
        let (paths, presence) = (paths.clone(), Arc::clone(&presence));
        Arc::new(move || read_all(&paths, port, &presence, keep_days))
    };
    let cache = Cache::new(reading, WINDOW, runtime.clone());
    // The page cache and the credit cache share one scanner: `scan` rebuilds its cursors on
    // every call, so either cache's read leaves them right for the other.
    let scanner = Arc::new(Mutex::new(SessionScanner::default()));
    let sessions = Cache::new(
        Arc::new({
            let (paths, scanner) = (paths.clone(), Arc::clone(&scanner));
            move || read_machine(&paths, &scanner, worktrees)
        }),
        SESSIONS_WINDOW,
        runtime.clone(),
    );
    // The credit pass reads only the sessions: no worktree, so no `git`.
    let credit_sessions = Cache::new(
        Arc::new({
            let paths = paths.clone();
            move || {
                let mut scanner = scanner.lock().unwrap_or_else(PoisonError::into_inner);
                read_sessions(&paths, &mut scanner)
            }
        }),
        SESSIONS_WINDOW,
        runtime.clone(),
    );
    let process = Cache::new(read_process, PROCESS_WINDOW, runtime.clone());
    let plugin_checks = Cache::new(
        Arc::new({
            let (paths, version) = (paths.clone(), version.clone());
            move || read_plugins(&paths, &version, port, &presence)
        }),
        PLUGINS_WINDOW,
        runtime.clone(),
    );
    let record_paths = paths.clone();
    let harness_checks = Cache::new(
        Arc::new(harnesses::reader(&env, &paths)),
        HARNESSES_WINDOW,
        runtime,
    );
    DashboardInputs {
        version,
        wiring: Arc::new({
            let cache = Arc::clone(&cache);
            move || cache.latest().wiring
        }),
        wiring_state: Arc::new({
            let cache = Arc::clone(&cache);
            move || cache.latest().wiring_state
        }),
        key_present: Arc::new({
            let cache = Arc::clone(&cache);
            move |id| cache.latest().keys.get(id).copied()
        }),
        jobs: Arc::new(move || cache.latest().jobs.clone()),
        hosts: Arc::new(Vec::new),
        // The router counts its own connections.
        connections: Arc::new(|| 0),
        process: Arc::new(move || *process.latest()),
        supervision: Arc::new(move || read_supervision(&*router_record, &record_paths)),
        sessions: Arc::new(move || sessions.latest()),
        credit_sessions: Arc::new(move || credit_sessions.latest()),
        plugins: Arc::new(move || json_of(&*plugin_checks.latest())),
        harnesses: Arc::new(move |fresh| {
            json_of(&*if fresh {
                harness_checks.latest_within(HARNESSES_FRESH)
            } else {
                harness_checks.latest()
            })
        }),
        // The daemon points this at the database file once it knows the state folder.
        history: Arc::new(|| None),
        // The daemon points this at the text database once it knows the state folder.
        text_db: std::path::PathBuf::new(),
        // The daemon points this at the config file once it knows the config folder.
        retention: Arc::new(move || Retention::Days(keep_days)),
        // The daemon points this at its settings-file faults.
        config_faults: Arc::new(Vec::new),
        ping_every: crate::dashboard::PING_EVERY,
    }
}

/// The parent and worker the record names, `None` for a router with no worker.
fn read_supervision(
    read_record: &(dyn Fn(&Paths) -> Option<RouterRecord> + Send + Sync),
    paths: &Paths,
) -> Option<Supervision> {
    let record = read_record(paths).filter(|record| record.worker > 0)?;
    Some(Supervision {
        parent_pid: record.pid,
        worker_pid: record.worker,
        restarts: record.restarts,
        last_restart: record.last_restart,
    })
}

/// The reports are plain data; a failed encoding leaves the page on `null`, which it reads as
/// "checking".
fn json_of<T: serde::Serialize>(report: &T) -> serde_json::Value {
    serde_json::to_value(report).unwrap_or_default()
}

fn read_all(paths: &Paths, port: u16, presence: &KeyPresence, keep_days: u64) -> Reading {
    let wiring = read_wiring(paths, port);
    Reading {
        wiring_state: wiring_state_of(wiring),
        wiring,
        keys: presence.get(),
        jobs: jobs_overview(paths, now_ms(), keep_days)
            .into_iter()
            .map(|row| JobRow {
                id: row.id,
                harness: row.harness,
                repo: row.repo,
                title: row.title,
                state: row.state.to_string(),
                started_ms: row.started_ms,
                ended_ms: row.ended_ms,
                files: row.files,
                add: row.add,
                del: row.del,
                why: row.why,
            })
            .collect(),
    }
}

/// The live jobs, then the finished ones the history window still covers.
fn jobs_overview(paths: &Paths, now: u64, keep_days: u64) -> Vec<huddle_jobs::overview::JobRow> {
    let window = keep_days * 86_400_000;
    let mut rows = overview(paths, now);
    rows.extend(finished(paths, now.saturating_sub(window)));
    rows
}

/// Yes or no per provider: the key itself is never held.
fn read_keys(env: &Env, store: &dyn Keystore) -> HashMap<&'static str, bool> {
    providers()
        .iter()
        .map(|provider| {
            let env_key = provider
                .key_env
                .iter()
                .any(|name| env.get(name).is_some_and(|v| !v.trim().is_empty()));
            (provider.id, env_key || store_has_key(store, provider.id))
        })
        .collect()
}

/// The sessions, read through `scanner` so a log is read only where it changed.
fn read_sessions(paths: &Paths, scanner: &mut SessionScanner) -> Vec<Session> {
    scanner.scan(&paths.claude_dir, now_ms(), Limits::default())
}

/// The sessions, as `read_sessions` reads them, and the worktrees of their folders, which `list`
/// reads.
fn read_machine(
    paths: &Paths,
    scanner: &Mutex<SessionScanner>,
    list: impl FnOnce(&[PathBuf]) -> Vec<Worktree>,
) -> SessionsReading {
    // The credit pass shares the scanner; `git` runs after it is free, so a slow git never holds
    // the credit pass.
    let sessions = read_sessions(
        paths,
        &mut scanner.lock().unwrap_or_else(PoisonError::into_inner),
    );
    let cwds: Vec<PathBuf> = sessions
        .iter()
        .filter_map(|session| session.cwd.as_deref().map(PathBuf::from))
        .collect();
    SessionsReading {
        worktrees: list(&cwds),
        sessions,
    }
}

/// The wiring is read afresh and the keys come from the shared answer: the plugin checks must
/// not depend on which cache lands first.
fn read_plugins(paths: &Paths, version: &str, port: u16, presence: &KeyPresence) -> PluginsReport {
    plugins::read(
        paths,
        version,
        port,
        read_wiring(paths, port),
        &presence.get(),
    )
}

/// Yes or no, asked without reading the key where the store can.
fn store_has_key(store: &dyn Keystore, provider: &str) -> bool {
    matches!(store.has(provider), Ok(true))
}

/// Whether Claude Code's settings point at this router, read straight from `settings.json`.
pub fn read_wiring(paths: &Paths, port: u16) -> Wiring {
    let text = std::fs::read_to_string(paths.claude_dir.join("settings.json")).ok();
    wiring_of(text.as_deref(), port, |ca| Path::new(ca).is_file())
}

/// `proxy`: `env.HTTPS_PROXY` names this router's loopback port. `ca`: `env.NODE_EXTRA_CA_CERTS`
/// names a file that exists.
fn wiring_of(settings: Option<&str>, port: u16, ca_exists: impl Fn(&str) -> bool) -> Wiring {
    let Some(env) = settings
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|doc| doc.get("env").cloned())
    else {
        return Wiring::default();
    };
    let text_of = |name: &str| env.get(name).and_then(|v| v.as_str()).map(str::to_string);
    Wiring {
        proxy: text_of("HTTPS_PROXY").is_some_and(|url| names_router(&url, port)),
        ca: text_of("NODE_EXTRA_CA_CERTS").is_some_and(|path| ca_exists(&path)),
    }
}

fn names_router(url: &str, port: u16) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let host_port = rest.strip_suffix('/').unwrap_or(rest);
    host_port == format!("127.0.0.1:{port}") || host_port == format!("localhost:{port}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_keystore::port::{KeystoreError, SecretString};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn s20_the_worktrees_are_read_with_the_scanner_free() {
        let home = huddle_testkit::temp_home::TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        let scanner = Mutex::new(SessionScanner::default());
        let mut free = None;
        read_machine(&paths, &scanner, |_| {
            free = Some(scanner.try_lock().is_ok());
            Vec::new()
        });
        assert_eq!(
            free,
            Some(true),
            "git ran while the credit pass's scanner was held"
        );
    }

    /// Counts `has` calls; `get` is never expected.
    struct Counting(Arc<AtomicUsize>);

    impl Keystore for Counting {
        fn get(&self, _: &str) -> Result<Option<SecretString>, KeystoreError> {
            Ok(None)
        }
        fn has(&self, _: &str) -> Result<bool, KeystoreError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }
        fn set(&self, _: &str, _: &SecretString) -> Result<(), KeystoreError> {
            Ok(())
        }
        fn delete(&self, _: &str) -> Result<(), KeystoreError> {
            Ok(())
        }
    }

    #[test]
    fn l20_a_plugins_pass_reads_each_provider_once() {
        let asks = Arc::new(AtomicUsize::new(0));
        let presence = KeyPresence::new(
            {
                let store = Counting(Arc::clone(&asks));
                move || read_keys(&Env::with(&[]), &store)
            },
            Instant::now,
            key_presence::WINDOW,
        );
        // The wiring read and the plugin checks both ask inside one window.
        let (first, second) = (presence.get(), presence.get());
        assert_eq!(first, second);
        assert_eq!(first.len(), providers().len());
        assert_eq!(asks.load(Ordering::SeqCst), providers().len());
    }

    #[test]
    fn a_finished_read_is_ok_only_with_the_proxy_and_the_ca() {
        let only_proxy = Wiring {
            proxy: true,
            ca: false,
        };
        assert_eq!(wiring_state_of(only_proxy), WiringState::Bad);
        assert_eq!(wiring_state_of(Wiring::default()), WiringState::Bad);
        let both = Wiring {
            proxy: true,
            ca: true,
        };
        assert_eq!(wiring_state_of(both), WiringState::Ok);
    }

    #[tokio::test]
    async fn the_wiring_state_is_checking_until_the_first_read_lands() {
        let read: Read<Reading> = Arc::new(|| {
            std::thread::sleep(Duration::from_millis(100));
            let wiring = Wiring {
                proxy: true,
                ca: true,
            };
            Reading {
                wiring_state: wiring_state_of(wiring),
                wiring,
                ..Reading::default()
            }
        });
        let cache = Cache::new(read, Duration::from_secs(60), Handle::current());
        assert_eq!(cache.latest().wiring_state, WiringState::Checking);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(cache.latest().wiring_state, WiringState::Ok);
    }

    #[test]
    fn the_wiring_state_serializes_as_a_lowercase_word() {
        let json = serde_json::to_string(&WiringState::Checking).expect("json");
        assert_eq!(json, "\"checking\"");
    }

    const PROXY: &str =
        r#"{"env":{"HTTPS_PROXY":"http://127.0.0.1:4835","NODE_EXTRA_CA_CERTS":"/ca.pem"}}"#;

    #[test]
    fn a_proxy_on_this_port_and_an_existing_ca_is_wired() {
        let wiring = wiring_of(Some(PROXY), 4835, |_| true);
        assert_eq!(
            wiring,
            Wiring {
                proxy: true,
                ca: true
            }
        );
    }

    #[test]
    fn another_port_or_a_missing_ca_file_is_not_wired() {
        let wiring = wiring_of(Some(PROXY), 4836, |_| false);
        assert_eq!(wiring, Wiring::default());
    }

    #[test]
    fn no_settings_or_broken_json_is_not_wired() {
        assert_eq!(wiring_of(None, 4835, |_| true), Wiring::default());
        assert_eq!(wiring_of(Some("{"), 4835, |_| true), Wiring::default());
        assert_eq!(wiring_of(Some("{}"), 4835, |_| true), Wiring::default());
    }

    #[test]
    fn x243_read_sessions_lists_what_read_machine_lists() {
        let home = huddle_testkit::temp_home::TempHome::new();
        let root = home.root().display().to_string();
        let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
        // The log's folder is a plain folder, not a git repo.
        let project = home.root().join("work").join("plain");
        std::fs::create_dir_all(&project).expect("the project folder");
        let logs = paths.claude_dir.join("projects").join("-work-plain");
        std::fs::create_dir_all(&logs).expect("the projects folder");
        let at = huddle_config::clock::iso_utc_ms(now_ms());
        let cwd = project.display();
        let lines = [
            format!(
                r#"{{"type":"user","timestamp":"{at}","cwd":"{cwd}","message":{{"role":"user","content":"hi"}}}}"#
            ),
            format!(
                r#"{{"type":"assistant","timestamp":"{at}","cwd":"{cwd}","requestId":"req_A","message":{{"model":"m","stop_reason":"end_turn","usage":{{"input_tokens":3,"output_tokens":5}}}}}}"#
            ),
        ];
        std::fs::write(logs.join("s1.jsonl"), lines.join("\n") + "\n").expect("the log");
        let sessions = read_sessions(&paths, &mut SessionScanner::default());
        let machine = read_machine(&paths, &Mutex::new(SessionScanner::default()), worktrees);
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        assert_eq!(sessions, machine.sessions);
    }

    #[test]
    fn a_trailing_slash_and_localhost_name_the_router() {
        assert!(names_router("http://localhost:4835/", 4835));
        assert!(!names_router("http://example.com:4835", 4835));
    }
}
