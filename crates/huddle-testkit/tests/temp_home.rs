use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::thread;

use huddle_testkit::ports::{self, free_port};
use huddle_testkit::temp_home::{TempHome, child_env, inside_git_tree};

fn value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| key == name)
        .map(|(_, v)| v.as_str())
}

#[test]
fn every_state_variable_points_inside_the_home() {
    let home = TempHome::new();
    let root = home.root().display().to_string();
    let env = home.env();
    for name in [
        "HOME",
        "CLAUDE_CONFIG_DIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
    ] {
        let dir = value(&env, name).unwrap_or_else(|| panic!("{name} missing"));
        assert!(dir.starts_with(&root), "{name}={dir} is outside {root}");
        assert!(Path::new(dir).is_dir(), "{name}={dir} is not a directory");
    }
}

#[test]
fn t1_a_fresh_home_has_the_xdg_folders_and_no_agents_folder() {
    let home = TempHome::new();
    let env = home.env();
    assert_eq!(value(&env, "HUDDLE_HOME"), None);
    assert!(!home.root().join(".agents").exists());
    for dir in [".config", ".local/share", ".local/state"] {
        assert!(home.root().join(dir).is_dir(), "{dir}");
    }
}

#[test]
fn a_child_runs_under_the_private_home_only() {
    let home = TempHome::new();
    let out = home
        .command("sh")
        .args([
            "-c",
            "printf '%s\\n' \"$HOME\" \"$ANTHROPIC_API_KEY$HTTPS_PROXY\"",
        ])
        .env("ANTHROPIC_API_KEY", "")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some(home.root().to_str().unwrap()));
    assert_eq!(lines.next(), Some(""));
}

#[test]
fn owner_variables_never_reach_a_child() {
    let inherited: Vec<(String, String)> = [
        ("PATH", "/usr/bin"),
        ("LANG", "C"),
        ("ZAI_API_KEY", "secret"),
        ("KIMI_API_KEY", "secret"),
        ("ANTHROPIC_API_KEY", "secret"),
        ("HTTPS_PROXY", "http://127.0.0.1:4835"),
        ("https_proxy", "http://127.0.0.1:4835"),
        ("CLAUDE_CODE_ENTRYPOINT", "cli"),
        ("HUDDLE_DATA_HOME", "/real"),
        ("HUDDLE_STATE_HOME", "/real"),
        ("XDG_CONFIG_HOME", "/real"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let vars = child_env(&inherited, Path::new("/fake/root"), 20000);
    let names: Vec<&str> = vars.iter().map(|(k, _)| k.as_str()).collect();
    for banned in [
        "ZAI_API_KEY",
        "KIMI_API_KEY",
        "ANTHROPIC_API_KEY",
        "HTTPS_PROXY",
        "https_proxy",
        "CLAUDE_CODE_ENTRYPOINT",
        "HUDDLE_DATA_HOME",
        "HUDDLE_STATE_HOME",
    ] {
        assert!(!names.contains(&banned), "{banned} leaked: {names:?}");
    }
    assert!(names.contains(&"PATH"));
    assert_eq!(
        vars.iter()
            .find(|(k, _)| k == "XDG_CONFIG_HOME")
            .map(|(_, v)| v.as_str()),
        Some("/fake/root/.config")
    );
    assert_eq!(
        vars.iter()
            .find(|(k, _)| k == "HUDDLE_ROUTER_PORT")
            .map(|(_, v)| v.as_str()),
        Some("20000")
    );
}

#[test]
fn dropping_the_home_removes_it() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    assert!(root.is_dir());
    drop(home);
    assert!(!root.exists());
}

#[test]
fn the_home_name_is_short_enough_for_unix_sockets() {
    let home = TempHome::new();
    assert!(home.root().file_name().unwrap().len() <= 8);
    assert_eq!(home.root().parent(), Some(std::env::temp_dir().as_path()));
}

#[test]
fn a_temp_root_inside_a_git_tree_is_found() {
    let home = TempHome::new();
    fs::create_dir(home.root().join(".git")).unwrap();
    let nested = home.root().join("nested");
    fs::create_dir(&nested).unwrap();
    assert_eq!(
        inside_git_tree(&nested),
        Some(home.canonical_root().unwrap())
    );
    assert_eq!(inside_git_tree(Path::new("/")), None);
}

#[test]
fn parallel_callers_never_get_the_same_port() {
    let handles: Vec<_> = (0..32).map(|_| thread::spawn(free_port)).collect();
    let mut seen: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let total = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), total);
    assert!(seen.iter().all(|p| (20000..30000).contains(p)));
}

#[test]
fn a_listener_holds_its_port_from_the_moment_it_is_learned() {
    let listener = ports::listen();
    let port = listener.local_addr().unwrap().port();
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());
}

#[test]
fn a_stale_lease_is_taken_over_and_a_live_one_is_skipped() {
    let home = TempHome::new();
    let dir = home.root().join("leases");
    // A port leased from the shared lease directory: no other test binds it while this one runs.
    let port = ports::free_port();
    assert_eq!(ports::free_in(&dir, port, port).unwrap(), port);
    assert!(ports::free_in(&dir, port, port).is_err());
    let file = dir.join(port.to_string());
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(ports::free_in(&dir, port, port).unwrap(), port);
}

#[test]
fn x144_a_refused_bind_never_reads_as_a_lost_lease() {
    let home = TempHome::new();
    let dir = home.root().join("leases");
    let bound = ports::listen();
    let port = bound.local_addr().unwrap().port();
    let file = dir.join(port.to_string());
    let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    let mark_stale = |file: &Path| {
        fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(stale)
            .unwrap();
    };
    fs::create_dir_all(&dir).unwrap();
    fs::write(&file, format!("{}\n", std::process::id())).unwrap();
    mark_stale(&file);
    // The take-over succeeds on a port the test itself holds: the lease is the only measure.
    assert!(ports::take_in(&dir, port).unwrap());
    mark_stale(&file);
    // `free_in` keeps its bind probe: the held port still reads as no free port.
    assert!(ports::free_in(&dir, port, port).is_err());
}

#[test]
fn parallel_takers_of_one_stale_lease_never_both_win() {
    let home = TempHome::new();
    let dir = home.root().join("leases");
    let port = ports::free_port();
    let file = dir.join(port.to_string());
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    for round in 0..200 {
        let _ = fs::remove_file(&file);
        assert!(ports::take_in(&dir, port).unwrap());
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let takers: Vec<_> = (0..8)
            .map(|_| {
                let (dir, start) = (dir.clone(), start.clone());
                thread::spawn(move || {
                    start.wait();
                    matches!(ports::take_in(&dir, port), Ok(true))
                })
            })
            .collect();
        let winners = takers
            .into_iter()
            .map(|taker| taker.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1, "round {round}");
    }
}

// Binds `port` the way a test's own server would. The port was bound and closed by the lease a
// moment ago, and macOS can refuse the next bind for a short while, so this retries for 2 s.
fn hold(port: u16) -> std::net::TcpListener {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => return listener,
            Err(err) if std::time::Instant::now() < deadline => {
                assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse, "{err}");
                thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(err) => panic!("bind {port}: {err}"),
        }
    }
}

#[test]
fn t8_a_leased_port_still_busy_for_a_moment_is_waited_for() {
    let home = TempHome::new();
    let dir = home.root().join("leases");
    let port = ports::free_port();
    let busy = hold(port);
    let release = thread::spawn(move || {
        thread::sleep(std::time::Duration::from_millis(300));
        drop(busy);
    });
    assert_eq!(ports::free_in(&dir, port, port).unwrap(), port);
    release.join().unwrap();
}

#[test]
fn t8_a_port_busy_past_the_wait_is_given_up_and_its_lease_released() {
    let home = TempHome::new();
    let dir = home.root().join("leases");
    let port = ports::free_port();
    let busy = hold(port);
    assert!(ports::free_in(&dir, port, port).is_err());
    assert!(
        !dir.join(port.to_string()).exists(),
        "the lease is released"
    );
    drop(busy);
    assert_eq!(ports::free_in(&dir, port, port).unwrap(), port);
}

/// A `sh -c` stand-in in a process group of its own. Stopping the shell leaves the `sleep` it
/// forked running, so the group is killed when the stand-in drops, whatever the test asserted.
struct Fake(std::process::Child);

impl Fake {
    fn spawn(command: &str) -> Fake {
        let child = std::process::Command::new("sh")
            .args(["-c", command])
            .process_group(0)
            .spawn()
            .expect("spawn");
        Fake(child)
    }

    fn id(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        // SAFETY: the child leads its own group; a negative pid signals the whole group.
        unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

/// A stand-in whose command line names `router serve`, recorded as the router of `root`.
fn recorded_router(root: &Path, command: &str) -> Fake {
    let fake = Fake::spawn(command);
    let run = root.join("r/huddle");
    fs::create_dir_all(&run).expect("mkdir");
    fs::write(run.join("router.toml"), format!("pid = {}\n", fake.id())).expect("record");
    fake
}

fn alive(fake: &mut Fake) -> bool {
    matches!(fake.0.try_wait(), Ok(None))
}

#[test]
fn b6_a_test_home_stops_the_router_it_caused() {
    let home = TempHome::new();
    let mut router = recorded_router(home.root(), "sleep 30; : router serve --by prompt-submit");
    let mut other = recorded_router(home.root(), "sleep 30");
    // The second record replaced the first; record the router again beside it.
    let run = home.root().join("r/huddle");
    fs::write(run.join("router.toml"), format!("pid = {}\n", router.id())).expect("record");
    assert!(alive(&mut router));
    drop(home);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive(&mut router) && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(&mut router), "the router is stopped with its home");
    assert!(
        alive(&mut other),
        "a pid that is not a router serve is left alone"
    );
}

#[test]
fn b6_a_router_that_starts_late_is_still_stopped() {
    let home = TempHome::new();
    let run = home.root().join("r/huddle");
    fs::create_dir_all(&run).expect("mkdir");
    fs::write(run.join("router.lock"), "").expect("lock file");
    let script = format!(
        "sleep 1; echo \"pid = $$\" > {}/router.toml; sleep 30; : router serve --by prompt-submit",
        run.display()
    );
    let mut late = Fake::spawn(&script);
    assert!(!run.join("router.toml").exists(), "no record yet");
    drop(home);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive(&mut late) && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !alive(&mut late),
        "the late router is stopped with its home"
    );
}

#[test]
fn b6_settle_router_returns_once_the_record_exists() {
    let home = TempHome::new();
    let run = home.root().join("r/huddle");
    fs::create_dir_all(&run).expect("mkdir");
    let record = run.join("router.toml");
    let writer = thread::spawn(move || {
        thread::sleep(std::time::Duration::from_millis(300));
        fs::write(record, "pid = 1\n").expect("record");
    });
    assert!(home.settle_router(std::time::Duration::from_secs(5)));
    writer.join().expect("join");
    let quiet = TempHome::new();
    assert!(!quiet.settle_router(std::time::Duration::from_millis(100)));
}

/// A test that forgets its fake upstream must never reach a real provider: every provider's base
/// URL points at a closed local port unless the test sets its own.
#[test]
fn a_test_home_points_every_provider_at_a_closed_local_port() {
    let home = TempHome::new();
    let env = home.env();
    for prefix in ["ZAI", "KIMI", "DEEPSEEK", "MINIMAX", "QWEN"] {
        assert_eq!(
            value(&env, &format!("{prefix}_BASE_URL")),
            Some("http://127.0.0.1:9"),
            "{prefix}"
        );
    }
}

/// A router a test starts sends every `claude-*` and unclaimed model to its Anthropic upstream: a
/// test that forgets its fake Anthropic fails at a closed local port, never at api.anthropic.com.
#[test]
fn s50_a_test_home_points_anthropic_at_a_closed_local_port() {
    let home = TempHome::new();
    assert_eq!(
        value(&home.env(), "HUDDLE_ROUTER_ANTHROPIC_URL"),
        Some("http://127.0.0.1:9")
    );
}

#[test]
fn t1_a_late_writer_cannot_recreate_a_dropped_home() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let script = root.join("late-writer.sh");
    fs::write(
        &script,
        format!(
            "while :; do mkdir -p {}/.local/state/late; done\n",
            root.display()
        ),
    )
    .expect("script");
    let mut writer = home
        .command("sh")
        .arg(&script)
        .spawn()
        .expect("the writer starts");
    thread::sleep(std::time::Duration::from_millis(100));
    drop(home);
    let left = root.exists();
    // SAFETY: the pid is the writer this test started.
    unsafe { libc::kill(writer.id() as libc::pid_t, libc::SIGKILL) };
    let _ = writer.wait();
    thread::sleep(std::time::Duration::from_millis(50));
    let _ = fs::remove_dir_all(&root);
    assert!(!left, "the dropped home is gone and stays gone");
}

#[test]
fn e4_the_lease_folder_follows_the_variable_and_falls_back_to_the_temp_directory() {
    use std::ffi::OsString;
    let temp = Path::new("/t");
    assert_eq!(
        ports::lease_dir(Some(OsString::from("/shared/leases")), temp),
        Path::new("/shared/leases")
    );
    assert_eq!(
        ports::lease_dir(None, temp),
        Path::new("/t").join(ports::LEASE_DIR)
    );
    assert_eq!(
        ports::lease_dir(Some(OsString::from("relative")), temp),
        Path::new("/t").join(ports::LEASE_DIR),
        "a relative value is ignored"
    );
}
