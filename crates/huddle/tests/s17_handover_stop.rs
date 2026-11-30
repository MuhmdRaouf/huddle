//! S17: after a handover, `huddle router stop` also ends the old supervisor and its draining
//! worker, so nothing of huddle keeps running once stop reports Stopped.

use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

/// The old worker's drain: long enough that it is still draining when stop runs.
const DRAIN_MS: &str = "9000";

fn command(home: &TempHome, upstream: u16) -> Command {
    let mut command = home.command(env!("CARGO_BIN_EXE_huddle"));
    command
        .env(
            "HUDDLE_ROUTER_ANTHROPIC_URL",
            format!("http://127.0.0.1:{upstream}"),
        )
        .env("HUDDLE_ROUTER_DRAIN_LIMIT_MS", DRAIN_MS);
    command
}

/// An upstream that reads each request and never answers it.
fn silent_upstream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            held.push(stream);
        }
    });
    port
}

fn record(home: &TempHome) -> Option<(i32, i32)> {
    let text = fs::read_to_string(home.root().join("r/huddle/router.toml")).ok()?;
    let doc: toml::Table = text.parse().ok()?;
    let number = |key: &str| doc.get(key).and_then(toml::Value::as_integer).unwrap_or(0) as i32;
    Some((number("pid"), number("worker")))
}

fn record_when(home: &TempHome, want: impl Fn((i32, i32)) -> bool) -> (i32, i32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pids) = record(home)
            && want(pids)
        {
            return pids;
        }
        assert!(Instant::now() < deadline, "the record never changed");
        thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A message request the silent upstream holds, so the worker that took it has one in flight.
fn request_in_flight(port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let body = r#"{"model":"claude-test","max_tokens":1,"messages":[]}"#;
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("write");
    stream
}

struct Taker(Child);

impl Drop for Taker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn s17_stop_after_a_handover_ends_the_old_supervisor_and_its_draining_worker() {
    let home = TempHome::new();
    let upstream = silent_upstream();
    let start = command(&home, upstream)
        .args(["router", "start"])
        .output()
        .expect("start");
    assert!(start.status.success(), "{start:?}");
    let (old_parent, old_worker) = record_when(&home, |(_, worker)| worker > 0);
    let _in_flight = request_in_flight(home.router_port());
    thread::sleep(Duration::from_millis(300));

    let taker = Taker(
        command(&home, upstream)
            .args(["router", "serve", "--takeover"])
            .spawn()
            .expect("taker"),
    );
    let taker_pid = taker.0.id() as i32;
    record_when(&home, |(parent, worker)| parent == taker_pid && worker > 0);
    assert!(alive(old_parent), "the old supervisor is draining");

    let stop = command(&home, upstream)
        .args(["router", "stop"])
        .output()
        .expect("stop");
    assert!(stop.status.success(), "{stop:?}");

    // Stop has reported Stopped: what it ended is gone or going, well inside the drain.
    let deadline = Instant::now() + Duration::from_secs(3);
    while (alive(old_parent) || alive(old_worker)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(old_parent), "the old supervisor outlived stop");
    assert!(!alive(old_worker), "the old worker outlived stop");
    drop(taker);
}
