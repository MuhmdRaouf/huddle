use huddle_procs::stream::{DEFAULT_TOOL_OUTPUT, ToolSpec, VersionProbe, probe_version, run_tool};
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn sh(script: &str) -> ToolSpec {
    ToolSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        cwd: None,
        env: Some(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        stdin: None,
        timeout: None,
        max_output: DEFAULT_TOOL_OUTPUT,
    }
}

#[test]
fn it_collects_stdout_stderr_and_the_code() {
    let out = run_tool(sh("echo out; echo err 1>&2; exit 4")).expect("run");
    assert_eq!(out.code, Some(4));
    assert_eq!(out.stdout, b"out\n");
    assert_eq!(out.stderr, b"err\n");
}

#[test]
fn stdin_is_written_then_closed() {
    let mut spec = sh("cat");
    spec.stdin = Some(b"hello".to_vec());
    let out = run_tool(spec).expect("run");
    assert_eq!(out.stdout, b"hello");
}

#[test]
fn a_timeout_sends_sigterm() {
    // The child is the sleeper itself: a wrapper shell would fork the sleep and
    // survive the SIGTERM, leaving the sleep to hold the output pipes.
    let mut spec = sh("exec sleep 30");
    spec.timeout = Some(Duration::from_millis(100));
    let started = Instant::now();
    let out = run_tool(spec).expect("run");
    assert_eq!(out.signal.as_deref(), Some("SIGTERM"));
    // The scheduler bounds the abort, not the tool: the run ends on the
    // SIGTERM, long before the child's own thirty seconds would end it.
    assert!(started.elapsed() < Duration::from_secs(25));
}

#[test]
fn past_the_budget_the_tool_is_killed() {
    let mut spec = sh(r#"while :; do printf 'xxxxxxxx'; done"#);
    spec.max_output = 4096;
    let out = run_tool(spec).expect("run");
    assert_eq!(out.signal.as_deref(), Some("SIGKILL"));
}

#[test]
fn a_missing_tool_is_an_error_value() {
    let mut spec = sh("exit 0");
    spec.program = PathBuf::from("/nonexistent/tool");
    assert!(run_tool(spec).is_err());
}

fn probe(bin: &std::path::Path, home: &TempHome, timeout: Duration) -> VersionProbe {
    probe_version(
        bin,
        &[],
        &["--version".to_string()],
        home.root(),
        None,
        timeout,
    )
}

#[test]
fn x1_probe_tells_ran_failed_not_started_and_timed_out() {
    let home = TempHome::new();
    let long = Duration::from_secs(10);

    let good = home.root().join("good");
    write_executable(&good, "#!/bin/sh\necho omp/18.6.1\necho second\n").expect("write");
    assert_eq!(
        probe(&good, &home, long),
        VersionProbe::Ran {
            first_line: "omp/18.6.1".into()
        }
    );

    let silent = home.root().join("silent");
    write_executable(&silent, "#!/bin/sh\nexit 0\n").expect("write");
    assert_eq!(
        probe(&silent, &home, long),
        VersionProbe::Ran {
            first_line: String::new()
        }
    );

    let bad = home.root().join("bad");
    write_executable(
        &bad,
        "#!/bin/sh\necho 'no login' 1>&2\necho more 1>&2\nexit 3\n",
    )
    .expect("write");
    let failed = probe(&bad, &home, long);
    assert_eq!(
        failed,
        VersionProbe::Failed {
            code: Some(3),
            signal: None,
            stderr_line: "no login".into()
        }
    );
    assert!(!failed.is_absent());

    let wrapper = home.root().join("wrapper");
    write_executable(
        &wrapper,
        "#!/bin/sh\necho 'tool: command not found' 1>&2\nexit 127\n",
    )
    .expect("write");
    let absent = probe(&wrapper, &home, long);
    assert!(
        matches!(
            absent,
            VersionProbe::Failed {
                code: Some(127),
                ..
            }
        ),
        "{absent:?}"
    );
    assert!(absent.is_absent());

    let missing = home.root().join("nope");
    let not_started = probe(&missing, &home, long);
    assert!(
        matches!(
            not_started,
            VersionProbe::NotStarted {
                not_found: true,
                ..
            }
        ),
        "{not_started:?}"
    );
    assert!(not_started.is_absent());

    let sleeper = home.root().join("sleeper");
    write_executable(&sleeper, "#!/bin/sh\nexec sleep 30\n").expect("write");
    let timed_out = probe(&sleeper, &home, Duration::from_millis(300));
    assert_eq!(timed_out, VersionProbe::TimedOut);
    assert!(!timed_out.is_absent());
}

#[test]
fn x1_a_timed_out_probe_kills_its_group() {
    let home = TempHome::new();
    let bin = home.root().join("forker");
    write_executable(&bin, "#!/bin/sh\nsleep 5 &\nwait\n").expect("write");
    let started = Instant::now();
    let got = probe(&bin, &home, Duration::from_millis(300));
    assert_eq!(got, VersionProbe::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn s15_a_background_job_holding_stdout_does_not_hold_the_run() {
    // The shell exits at once; the sleep it leaves behind inherits stdout and stderr.
    let spec = sh("sleep 20 & printf %s $!");
    let (told, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = told.send(run_tool(spec));
    });
    let out = answer.recv_timeout(Duration::from_secs(10));
    let out = out
        .expect("run_tool returns once the shell exits")
        .expect("run");
    assert_eq!(out.code, Some(0));
    let job: i32 = String::from_utf8_lossy(&out.stdout)
        .parse()
        .expect("the job's pid");
    // SAFETY: the job is the sleep this test started.
    unsafe { libc::kill(job, libc::SIGKILL) };
}

#[test]
fn s18_a_tool_that_ignores_sigterm_is_killed_past_the_grace() {
    // An ignored SIGTERM survives the exec, so the sleeper itself ignores it.
    let mut spec = sh("trap '' TERM; exec sleep 30");
    spec.timeout = Some(Duration::from_millis(100));
    let (told, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = told.send(run_tool(spec));
    });
    let out = answer.recv_timeout(Duration::from_secs(10));
    let out = out.expect("run_tool returns past the grace").expect("run");
    assert!(out.timed_out);
    assert_eq!(out.signal.as_deref(), Some("SIGKILL"));
}

#[test]
fn s18_the_budget_kill_ends_the_whole_group() {
    let mut spec = sh(r#"sleep 20 & echo $!; while :; do printf 'xxxxxxxx'; done"#);
    spec.max_output = 4096;
    let out = run_tool(spec).expect("run");
    let text = String::from_utf8_lossy(&out.stdout);
    let job: i32 = text
        .lines()
        .next()
        .unwrap_or_default()
        .parse()
        .expect("the job's pid");
    // SAFETY: signal 0 only checks that the job this test started exists.
    let survived = (0..50).all(|_| {
        std::thread::sleep(Duration::from_millis(20));
        unsafe { libc::kill(job, 0) == 0 }
    });
    // SAFETY: the job is the sleep this test started.
    unsafe { libc::kill(job, libc::SIGKILL) };
    assert!(!survived, "the budget kill left the job running");
}

#[test]
fn s25_run_tool_starts_no_bare_thread() {
    // `thread::spawn` panics when the OS refuses a thread, and panic=abort ends the caller.
    let text = include_str!("../src/stream.rs");
    let start = text.find("pub fn run_tool(").expect("run_tool");
    let body = &text[start..];
    let body = &body[..body.find("\n}\n").expect("end of run_tool")];
    assert!(
        !body.contains("thread::spawn("),
        "run_tool starts a bare thread"
    );
}
