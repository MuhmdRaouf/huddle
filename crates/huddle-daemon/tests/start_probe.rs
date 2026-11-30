use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::start::{
    DEFAULT_BUDGET, HealthAnswer, NO_DAEMON_ENV, StartError, StartOptions, UPDATE_WAIT, health,
    router_key_check, start,
};
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

fn home_env(home: &TempHome) -> Env {
    Env::with(&[("HOME", home.root().to_str().expect("utf8"))])
}

fn paths(home: &TempHome) -> Paths {
    Paths::from_env(&home_env(home)).expect("paths")
}

fn enable_zai(paths: &Paths) {
    fs::create_dir_all(&paths.config_dir).expect("mkdir");
    fs::write(
        paths.config_dir.join("providers.toml"),
        "providers = [\"zai\"]\n",
    )
    .expect("write");
}

/// One in-process daemon: a listener that answers every connection with the given health
/// answer, so the probe reads it as huddle-router without any process of its own.
fn fake_daemon(body: &'static str, status: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    port
}

fn write_script(home: &TempHome, body: &str) -> std::path::PathBuf {
    let script = home.root().join("fake-huddle");
    write_executable(&script, &format!("#!/bin/sh\n{body}\n")).expect("write");
    script
}

const GOOD: &str =
    "{\"ok\":true,\"name\":\"huddle-router\",\"providers\":[\"zai\"],\"components\":[]}";

#[test]
fn health_reads_only_the_daemons_own_answer() {
    assert_eq!(
        health(fake_daemon(GOOD, "200 OK"), Duration::from_millis(300)),
        Some(HealthAnswer {
            name: "huddle-router".into(),
            providers: vec!["zai".into()],
            config_faults: Vec::new(),
        })
    );
    assert_eq!(
        health(
            fake_daemon("{\"name\":\"another\",\"providers\":[]}", "200 OK"),
            Duration::from_millis(300)
        ),
        None
    );
    assert_eq!(
        health(fake_daemon(GOOD, "500 Oops"), Duration::from_millis(300)),
        None
    );
    assert_eq!(
        health(
            fake_daemon("not json", "200 OK"),
            Duration::from_millis(300)
        ),
        None
    );
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    assert_eq!(health(free, Duration::from_millis(300)), None);
}

#[test]
fn a_daemon_that_answers_is_named_and_not_started_over() {
    let home = TempHome::new();
    let paths = paths(&home);
    let marker = home.root().join("spawned");
    let script = write_script(&home, &format!("touch '{}'", marker.display()));
    let env = home_env(&home);
    let port = fake_daemon(GOOD, "200 OK");
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: DEFAULT_BUDGET,
        update_wait: UPDATE_WAIT,
    })
    .expect("start");
    assert_eq!(
        line,
        format!("huddle-router: http://127.0.0.1:{port} (zai)")
    );
    assert!(
        !marker.exists(),
        "a running daemon must not be started over"
    );
}

#[test]
fn a_start_with_no_provider_still_starts_the_daemon() {
    let home = TempHome::new();
    let paths = paths(&home);
    let args = home.root().join("args");
    let script = write_script(&home, &format!("echo \"$@\" > '{}'", args.display()));
    let env = home_env(&home);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = args.clone();
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !seen.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let body =
                "{\"ok\":true,\"name\":\"huddle-router\",\"providers\":[],\"components\":[]}";
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: Duration::from_secs(8),
        update_wait: UPDATE_WAIT,
    })
    .expect("start");
    assert_eq!(line, format!("huddle-router: http://127.0.0.1:{port}"));
    assert_eq!(
        fs::read_to_string(&args).expect("args").trim(),
        "router serve --by router start"
    );
}

#[test]
fn s90_a_malformed_providers_file_still_spawns_the_router() {
    let home = TempHome::new();
    let paths = paths(&home);
    fs::create_dir_all(&paths.config_dir).expect("mkdir");
    fs::write(paths.config_dir.join("providers.toml"), "providers = [").expect("write");
    let marker = home.root().join("spawned");
    let script = write_script(&home, &format!("touch '{}'", marker.display()));
    let env = home_env(&home);
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    // The stand-in never answers health: the start ends at its budget, after the spawn.
    let error = start(&StartOptions {
        env: &env,
        paths: &paths,
        port: free,
        executable: script,
        budget: Duration::from_millis(500),
        update_wait: UPDATE_WAIT,
    })
    .expect_err("no health answer");
    assert!(
        matches!(
            error,
            StartError::NeverAnswered { .. } | StartError::Exited { .. }
        ),
        "{error}"
    );
    assert!(marker.exists(), "the router was spawned");
}

#[test]
fn a_start_spawns_the_binary_and_waits_for_its_health() {
    let home = TempHome::new();
    let paths = paths(&home);
    enable_zai(&paths);
    let args_file = home.root().join("args");
    let script = write_script(
        &home,
        &format!(
            "echo \"$@\" > '{}'; echo \"dir=$(pwd -P)\" >> '{}'; echo log-line",
            args_file.display(),
            args_file.display()
        ),
    );
    let env = home_env(&home);
    // The daemon answers only after the script has run.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let args_seen = args_file.clone();
    thread::spawn(move || {
        // The script writes the args file in two lines, and the test reads it whole: health
        // answers only once the dir line has landed.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline
            && fs::read_to_string(&args_seen)
                .map(|text| !text.contains("dir="))
                .unwrap_or(true)
        {
            thread::sleep(Duration::from_millis(10));
        }
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{GOOD}",
                GOOD.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: Duration::from_secs(8),
        update_wait: UPDATE_WAIT,
    })
    .expect("start");
    assert_eq!(
        line,
        format!("huddle-router: http://127.0.0.1:{port} (zai)")
    );
    let text = fs::read_to_string(&args_file).expect("args");
    assert!(text.starts_with("router serve"), "{text}");
    assert!(
        text.contains(&format!(
            "dir={}",
            paths.state_dir.canonicalize().expect("canon").display()
        )),
        "{text}"
    );
    let log = fs::read_to_string(paths.state_dir.join("router.log")).expect("log");
    assert!(log.contains("log-line"), "{log}");
}

#[test]
fn a_daemon_that_never_answers_names_its_log() {
    let home = TempHome::new();
    let paths = paths(&home);
    enable_zai(&paths);
    let script = write_script(&home, "sleep 2");
    let env = home_env(&home);
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let error = start(&StartOptions {
        env: &env,
        paths: &paths,
        port: free,
        executable: script,
        budget: Duration::from_millis(120),
        update_wait: UPDATE_WAIT,
    })
    .expect_err("never answered");
    assert_eq!(
        error.to_string(),
        format!(
            "huddle-router: the daemon never answered at http://127.0.0.1:{free} (its log: {})",
            paths.state_dir.join("router.log").display()
        )
    );
}

#[test]
fn the_no_daemon_env_refuses_a_spawn() {
    let home = TempHome::new();
    let paths = paths(&home);
    enable_zai(&paths);
    let marker = home.root().join("spawned");
    let script = write_script(&home, &format!("touch '{}'", marker.display()));
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str()), (NO_DAEMON_ENV, "1")]);
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let error = start(&StartOptions {
        env: &env,
        paths: &paths,
        port: free,
        executable: script,
        budget: Duration::from_millis(50),
        update_wait: UPDATE_WAIT,
    })
    .expect_err("refused");
    assert!(matches!(error, StartError::Refused(_)));
    assert!(error.to_string().contains("HUDDLE_NO_DAEMON is set"));
    assert!(!marker.exists());
}

#[test]
fn the_key_check_waits_for_the_providers_lane() {
    let port = fake_daemon(GOOD, "200 OK");
    assert_eq!(
        router_key_check("zai", "Z.ai GLM", port, Duration::from_secs(1)).expect("serves"),
        "huddle-router serves Z.ai GLM"
    );
    assert_eq!(
        router_key_check("kimi", "Moonshot Kimi", port, Duration::from_millis(60))
            .expect_err("not kimi")
            .to_string(),
        "huddle-router serves zai, not kimi"
    );
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    assert_eq!(
        router_key_check("zai", "Z.ai GLM", free, Duration::from_millis(60))
            .expect_err("down")
            .to_string(),
        format!("huddle-router is not running on port {free}")
    );
}

#[test]
fn b1_a_slow_daemon_inside_ten_seconds_counts_as_started() {
    let home = TempHome::new();
    let paths = paths(&home);
    enable_zai(&paths);
    let script = write_script(&home, "sleep 8");
    let env = home_env(&home);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(4));
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{GOOD}",
                GOOD.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: DEFAULT_BUDGET,
        update_wait: UPDATE_WAIT,
    })
    .expect("a daemon answering after 4 s starts");
    assert_eq!(
        line,
        format!("huddle-router: http://127.0.0.1:{port} (zai)")
    );
}

#[test]
fn b1_a_daemon_that_exits_stops_the_wait_at_once() {
    let home = TempHome::new();
    let paths = paths(&home);
    enable_zai(&paths);
    let script = write_script(&home, "echo gone; exit 3");
    let env = home_env(&home);
    let free = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let began = Instant::now();
    let error = start(&StartOptions {
        env: &env,
        paths: &paths,
        port: free,
        executable: script,
        budget: DEFAULT_BUDGET,
        update_wait: UPDATE_WAIT,
    })
    .expect_err("the daemon exited");
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "waited {:?} for a dead daemon",
        began.elapsed()
    );
    assert_eq!(
        error.to_string(),
        format!(
            "huddle-router: the daemon exited before it answered (its log: {})",
            paths.state_dir.join("router.log").display()
        )
    );
}

#[test]
fn b2_a_start_that_loses_the_lock_waits_for_the_winner() {
    let home = TempHome::new();
    let paths = paths(&home);
    let script = write_script(&home, "sleep 0.4");
    let env = home_env(&home);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let lock = huddle_daemon::serve::lock_path(&paths);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        let _winner = huddle_daemon::singleton::lock(&lock, "winner").expect("winner lock");
        thread::sleep(Duration::from_millis(1500));
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{GOOD}",
                GOOD.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    let started = Instant::now();
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: Duration::from_secs(8),
        update_wait: UPDATE_WAIT,
    })
    .expect("the winner answers");
    assert_eq!(
        line,
        format!("huddle-router: http://127.0.0.1:{port} (zai)")
    );
    assert!(started.elapsed() >= Duration::from_millis(1500));
}

#[test]
fn c06_router_start_on_a_running_router_names_the_mode() {
    let home = TempHome::new();
    let paths = paths(&home);
    fs::create_dir_all(&paths.config_dir).expect("mkdir");
    fs::write(
        paths.config_dir.join("providers.toml"),
        "providers = [\"zai\"\nFAKE-TOKEN-0000 = = 1\n",
    )
    .expect("write");
    let marker = home.root().join("spawned");
    let script = write_script(&home, &format!("touch '{}'", marker.display()));
    let env = home_env(&home);
    // A router that runs and says it keeps the lanes of its last good read.
    let port = fake_daemon(
        "{\"ok\":true,\"name\":\"huddle-router\",\"providers\":[\"zai\"],\"components\":[],\"config_faults\":[{\"file\":\"providers.toml\",\"mode\":\"last_good\"}]}",
        "200 OK",
    );
    let line = start(&StartOptions {
        env: &env,
        paths: &paths,
        port,
        executable: script,
        budget: DEFAULT_BUDGET,
        update_wait: UPDATE_WAIT,
    })
    .expect("start");
    let lines: Vec<&str> = line.lines().collect();
    assert_eq!(
        lines[0],
        format!("huddle-router: http://127.0.0.1:{port} (zai)")
    );
    assert!(
        lines[1].starts_with("huddle-router: providers.toml does not parse (line 2, column ")
            && lines[1].ends_with(
                ": fix it. Until then the running router keeps its last good provider lanes."
            ),
        "{line}"
    );
    assert!(!line.contains("FAKE-TOKEN-0000"), "{line}");
    assert!(!marker.exists(), "a running router is not started over");
}
