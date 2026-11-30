//! `huddle hook <event>`. Runs at Claude Code's session start. Exits 0 on any failure and never
//! blocks a session.

use std::io::Write as _;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use huddle_config::atomic::write_atomic;
use huddle_config::clock::now_ms;
use huddle_config::dashboard_hosts;
use huddle_config::env::Env;
use huddle_config::fault::{self, FaultMode};
use huddle_config::paths::Paths;
use huddle_daemon::start::IF_INSTALLED;
use huddle_setup::settings::ledger_path;

/// The events wired in hooks.json. Every other word stays a silent no-op: an old session's
/// hooks.json keeps naming words this binary dropped.
const SESSION_START: &str = "session-start";
const PROMPT_SUBMIT: &str = "prompt-submit";
const PROMPT_PROBE_TIMEOUT: Duration = Duration::from_millis(50);
/// After the prompt hook starts the router, it starts no other for this long: a router that
/// cannot start is retried once a minute, not on every prompt.
const PROMPT_START_RETRY_MS: u64 = 60_000;

pub fn run(args: &[String], env: &Env) -> i32 {
    let word = args.first().map(String::as_str);
    if (word == Some(SESSION_START) || word == Some(PROMPT_SUBMIT))
        && let (Ok(paths), Ok(exe)) = (Paths::from_env(env), std::env::current_exe())
    {
        if word == Some(SESSION_START) {
            session_start(env, &paths, &exe);
        } else {
            prompt_submit(env, &paths, &exe);
        }
    }
    0
}

/// The ready report of a setup a key page finished after its command had left, printed once;
/// then the router probe: this runs on every prompt.
fn prompt_submit(env: &Env, paths: &Paths, exe: &Path) {
    let _ = write!(
        std::io::stdout(),
        "{}",
        super::provider::ready_note::take_all(paths)
    );
    if !ledger_path(paths).exists() {
        return; // setup has not run: change nothing
    }
    let Ok(port) = huddle_config::paths::router_port(env) else {
        return;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    if let Err(error) = TcpStream::connect_timeout(&addr, PROMPT_PROBE_TIMEOUT) {
        let reason = probe_reason(paths, &error);
        // A held router lock means the router is alive and busy: a second one is refused.
        if huddle_daemon::singleton::holder(&huddle_daemon::serve::lock_path(paths)).is_some() {
            log_busy(paths, &reason);
            return;
        }
        if started_recently(paths, now_ms()) {
            return;
        }
        log_restart(paths, &reason);
        let _ = write_atomic(
            &prompt_start_stamp(paths),
            now_ms().to_string().as_bytes(),
            0o644,
        );
        start_router_detached(exe, PROMPT_SUBMIT);
    }
}

/// `<state>/prompt-start`: when the prompt hook last started the router, in ms since the epoch.
fn prompt_start_stamp(paths: &Paths) -> PathBuf {
    paths.state_dir.join("prompt-start")
}

/// True while the prompt hook's last start is younger than PROMPT_START_RETRY_MS. A missing or
/// unreadable stamp, or one in the future, is no recent start.
fn started_recently(paths: &Paths, now_ms: u64) -> bool {
    std::fs::read_to_string(prompt_start_stamp(paths))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .is_some_and(|at| at <= now_ms && now_ms - at < PROMPT_START_RETRY_MS)
}

/// What the hook's probe saw, in the words router.log uses.
fn probe_reason(paths: &Paths, error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => format!(
            "health timeout after {} ms",
            PROMPT_PROBE_TIMEOUT.as_millis()
        ),
        std::io::ErrorKind::ConnectionRefused
            if huddle_daemon::start::read_record(paths).is_none() =>
        {
            "no router record".to_owned()
        }
        std::io::ErrorKind::ConnectionRefused => "connection refused".to_owned(),
        kind => format!("{kind}"),
    }
}

/// One router log line saying why the hook starts the router.
fn log_restart(paths: &Paths, reason: &str) {
    let log = huddle_router::crashlog::router_logs(&paths.state_dir);
    log(format!(
        "huddle-router: prompt-submit probe: {reason}; starting the router"
    ));
}

/// One router log line saying the hook found the router busy and left it alone.
fn log_busy(paths: &Paths, reason: &str) {
    let log = huddle_router::crashlog::router_logs(&paths.state_dir);
    log(format!(
        "huddle-router: hook: router busy ({reason}), not restarted"
    ));
}

fn session_start(env: &Env, paths: &Paths, exe: &Path) {
    if !ledger_path(paths).exists() {
        return; // setup has not run: change nothing
    }
    // Best effort: the agent files are cosmetic, and a hook never fails a session.
    let _ = huddle_setup::agent_files::sync(paths);
    let mut started = false;
    if let Ok(port) = huddle_config::paths::router_port(env) {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if let Err(error) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
            // A held router lock means a parent is alive: a second one is refused.
            if huddle_daemon::singleton::holder(&huddle_daemon::serve::lock_path(paths)).is_some() {
                log_busy(paths, &probe_reason(paths, &error));
            } else {
                start_router_detached(exe, SESSION_START);
                started = true;
            }
        }
    }
    let mut lines = config_faults(paths, started);
    lines.extend(session_providers(env, paths));
    if !lines.is_empty() {
        let message = lines.join("\n");
        if let Ok(json) = serde_json::to_string(&serde_json::json!({ "systemMessage": message })) {
            let _ = writeln!(std::io::stdout(), "{json}");
        }
    }
}

/// One sentence per settings file that does not parse: a parse check only, no router call. A
/// router this hook just started runs on the broken file in reduced mode; a running one may keep
/// what it had, so its sentence names no mode.
fn config_faults(paths: &Paths, started: bool) -> Vec<String> {
    let mode = started.then_some(FaultMode::Reduced);
    fault::check_all(&dashboard_hosts::config_path(paths), &paths.config_dir)
        .iter()
        .map(|fault| fault.sentence(mode))
        .collect()
}

/// One pass over the enabled providers: re-applies a plugin update's wiring removal, keeps one
/// agent file per ticked model and names each provider whose key is missing. Every failure stays
/// silent: a hook never disturbs the session it observes.
fn session_providers(env: &Env, paths: &Paths) -> Vec<String> {
    let enabled = huddle_config::providers_file::read_enabled(
        &paths.config_dir,
        &huddle_catalog::providers::provider_ids(),
    )
    .unwrap_or_default();
    let mut lines = Vec::new();
    for id in enabled {
        let Some(provider) = huddle_catalog::providers::provider_by_id(&id) else {
            continue;
        };
        // A provider with no recorded pick gets the rows huddle already wrote as its pick. When
        // that cannot be read or written, its rows and agents stay as they are.
        if huddle_setup::kept_pick::record(paths, provider).is_ok() {
            // One try at the settings lock: a session never waits on another huddle command,
            // and the next session applies again.
            let _ = huddle_setup::model_entries::apply_waiting(
                paths,
                provider,
                std::time::Duration::ZERO,
            );
            let _ = huddle_setup::agent_files::sync_provider(paths, provider);
        }
        if !key_present(
            env,
            huddle_keystore::port::platform_default(paths).as_ref(),
            provider,
        ) {
            let enter = match provider.key_env.first() {
                Some(name) => format!(
                    "Run {slash}setup to enter it or export {name} before starting Claude Code.",
                    slash = provider.slash
                ),
                None => format!("Run {slash}setup to enter it.", slash = provider.slash),
            };
            lines.push(format!(
                "{id}: no {display} key found, so the {id} agents cannot reach {display}. {enter}",
                id = provider.id,
                display = provider.display,
            ));
        }
    }
    lines
}

/// The key comes from the environment first, then the keystore.
fn key_present(
    env: &Env,
    store: &dyn huddle_keystore::port::Keystore,
    provider: &huddle_catalog::providers::Provider,
) -> bool {
    if provider
        .key_env
        .iter()
        .any(|name| env.get(name).is_some_and(|v| !v.is_empty()))
    {
        return true;
    }
    // Asks whether a key is stored without reading it: the key never enters the hook.
    matches!(store.has(provider.id), Ok(true))
}

fn start_router_detached(exe: &Path, by: &str) {
    let mut cmd = Command::new(exe);
    // The start and the daemon it spawns check the install ledger again: an uninstall that
    // removed it after this hook looked leaves nothing behind.
    cmd.args(["router", "start", "--by", by, IF_INSTALLED])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let _ = cmd.spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_keystore::port::{Keystore, KeystoreError, SecretString};
    use std::sync::Mutex;

    /// A store holding one key that records which of its calls ran.
    #[derive(Default)]
    struct Recording {
        calls: Mutex<Vec<&'static str>>,
    }

    impl Keystore for Recording {
        fn get(&self, _provider: &str) -> Result<Option<SecretString>, KeystoreError> {
            self.calls.lock().unwrap().push("get");
            Ok(Some(SecretString::new("k".repeat(32))))
        }
        fn has(&self, _provider: &str) -> Result<bool, KeystoreError> {
            self.calls.lock().unwrap().push("has");
            Ok(true)
        }
        fn set(&self, _provider: &str, _key: &SecretString) -> Result<(), KeystoreError> {
            Ok(())
        }
        fn delete(&self, _provider: &str) -> Result<(), KeystoreError> {
            Ok(())
        }
    }

    #[test]
    fn s13_the_session_hook_asks_whether_a_key_exists_and_never_reads_it() {
        let store = Recording::default();
        let provider = huddle_catalog::providers::provider_by_id("zai").unwrap();
        assert!(key_present(&Env::with(&[]), &store, provider));
        assert_eq!(*store.calls.lock().unwrap(), vec!["has"]);
    }
}
