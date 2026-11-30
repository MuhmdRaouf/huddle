use huddle_testkit::ports::free_port;
use huddle_testkit::settle::wait_gone;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

fn huddle(home: &TempHome, port: u16, key: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_huddle"));
    cmd.args(args)
        .env_clear()
        .envs(home.env())
        .env("CLAUDE_CONFIG_DIR", home.root().join(".claude"))
        .env("HUDDLE_ROUTER_PORT", port.to_string());
    if let Some(k) = key {
        cmd.env("ZAI_API_KEY", k);
    }
    cmd.output().expect("run huddle")
}

struct StopOnDrop<'a>(&'a TempHome, u16);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        // A handover can replace the daemon mid-stop, so the signal lands on
        // a dying owner while the takeover child keeps serving. The probe is
        // the port itself, not the record: the record can be absent while a
        // takeover child still serves. A refused connect ends the round.
        let address = format!("127.0.0.1:{}", self.1);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = huddle(self.0, self.1, None, &["router", "stop"]);
            let serving = std::net::TcpStream::connect_timeout(
                &address.parse().expect("loopback address"),
                Duration::from_millis(250),
            )
            .is_ok();
            if !serving || Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Waits until the router answers status: the hook starts it detached and returns at once, so a
/// stop that runs before its record lands misses it. Then waits for the detached `router
/// start` to end: it lives at most its own 3 s budget, and any process of this run still alive
/// at the end fails the suite guard.
fn wait_running(home: &TempHome, port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut up = false;
    while Instant::now() < deadline {
        if huddle(home, port, None, &["router", "status"])
            .status
            .code()
            == Some(0)
        {
            up = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    // A router that starts late under load still writes its record; the home's drop stops it.
    home.settle_router(Duration::from_secs(10));
    assert!(
        wait_gone(home.root(), "router start --by", Duration::from_secs(10)),
        "the detached router start ended"
    );
    up
}

fn set_up_state(home: &TempHome) {
    let huddle_dir = home.root().join(".local/state/huddle");
    fs::create_dir_all(&huddle_dir).expect("mkdir huddle");
    fs::write(huddle_dir.join("settings-ledger.toml"), "{}\n").expect("ledger");
    let router = home.root().join(".config/huddle");
    fs::create_dir_all(&router).expect("mkdir router");
    fs::write(router.join("providers.toml"), "providers = [\"zai\"]\n").expect("providers");
    fs::create_dir_all(home.root().join(".claude")).expect("mkdir claude");
}

fn settings(home: &TempHome) -> serde_json::Value {
    let text = fs::read_to_string(home.root().join(".claude/settings.json")).expect("settings");
    serde_json::from_str(&text).expect("json")
}

#[test]
fn a_set_up_provider_gets_its_model_entries_back_and_a_key_is_silent() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);

    let out = huddle(
        &home,
        port,
        Some("abcdefghijklmnop"),
        &["hook", "session-start"],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    wait_running(&home, port);
    let doc = settings(&home);
    let options = doc["modelPicker"]["options"].as_array().expect("options");
    assert!(options.iter().any(|o| o["model"] == "glm-5.4"), "{doc}");
}

#[test]
fn a_missing_key_prints_one_json_object_naming_setup() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);

    let out = huddle(&home, port, None, &["hook", "session-start"]);

    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("json");
    let msg = doc["systemMessage"].as_str().expect("systemMessage");
    assert!(msg.contains("no Z.ai GLM key found"), "{msg}");
    assert!(msg.contains("/huddle:zai:setup"), "{msg}");
    wait_running(&home, port);
}

#[test]
fn h2_missing_key_line_names_the_variable() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);

    let out = huddle(&home, port, None, &["hook", "session-start"]);

    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("json");
    let msg = doc["systemMessage"].as_str().expect("systemMessage");
    assert!(
        msg.ends_with(
            "Run /huddle:zai:setup to enter it or export ZAI_API_KEY before starting Claude Code."
        ),
        "{msg}"
    );
    wait_running(&home, port);
}

#[test]
fn a_session_start_keeps_a_provider_set_up_inside_huddle() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);
    let plugins = home.root().join(".claude/plugins");
    fs::create_dir_all(&plugins).expect("mkdir");
    fs::write(
        plugins.join("installed_plugins.json"),
        "{\"plugins\":{\"huddle@muhmdraouf\":[{}]}}",
    )
    .expect("write");

    let out = huddle(
        &home,
        port,
        Some("abcdefghijklmnop"),
        &["hook", "session-start"],
    );

    assert_eq!(out.status.code(), Some(0));
    let enabled =
        fs::read_to_string(home.root().join(".config/huddle/providers.toml")).expect("providers");
    assert!(enabled.contains("zai"), "zai stays on: {enabled}");
    wait_running(&home, port);
}

/// Another huddle command holds the settings lock: session start tries it once, skips the
/// provider's rows silently and returns at once, never waiting out the lock.
#[test]
fn s73_session_start_skips_a_held_settings_lock() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);
    let lock =
        fs::File::create(home.root().join(".local/state/huddle/settings.lock")).expect("lock file");
    lock.lock().expect("hold the lock");

    let started = Instant::now();
    let out = huddle(
        &home,
        port,
        Some("abcdefghijklmnop"),
        &["hook", "session-start"],
    );
    let took = started.elapsed();
    lock.unlock().expect("release");

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(took < Duration::from_secs(2), "session start took {took:?}");
    assert!(
        !home.root().join(".claude/settings.json").exists(),
        "settings.json was written while the lock was held"
    );
    wait_running(&home, port);
}

/// The session start that skipped a held settings lock left the rows out; the next session start,
/// once the lock is released, writes them.
#[test]
fn c03_a_session_start_after_the_lock_is_released_writes_the_rows() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    set_up_state(&home);
    let lock =
        fs::File::create(home.root().join(".local/state/huddle/settings.lock")).expect("lock file");
    lock.lock().expect("hold the lock");

    let held = huddle(
        &home,
        port,
        Some("abcdefghijklmnop"),
        &["hook", "session-start"],
    );
    lock.unlock().expect("release");
    assert_eq!(held.status.code(), Some(0));
    assert!(
        !home.root().join(".claude/settings.json").exists(),
        "settings.json was written while the lock was held"
    );
    wait_running(&home, port);

    let out = huddle(
        &home,
        port,
        Some("abcdefghijklmnop"),
        &["hook", "session-start"],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    wait_running(&home, port);
    let doc = settings(&home);
    let options = doc["modelPicker"]["options"].as_array().expect("options");
    assert!(options.iter().any(|o| o["model"] == "glm-5.4"), "{doc}");
}
