//! X212: `huddle capture forget` tells the running router first, so a request still running then
//! stores no text and keeps its shape numbers.

mod e2e_support;

use e2e_support::{Daemon, raw_exchange, request};
use huddle_history::{History, ScanBudget, Shape, StoredText, TextStore, text_path};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::ports::listen;
use huddle_testkit::temp_home::TempHome;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const STEP: Duration = Duration::from_secs(10);
const FORGET: &str = "/huddle-router/forget";
const BODY: &[u8] = br#"{"model":"glm-5.3","messages":[{"role":"user","content":"hi"}]}"#;

fn huddle(home: &TempHome, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("run")
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn state_dir(home: &TempHome) -> PathBuf {
    home.root().join(".local/state/huddle")
}

/// Polls `found` until it answers, for `STEP` at most.
fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + STEP;
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(Instant::now() < deadline, "no {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn router_log(home: &TempHome) -> String {
    std::fs::read_to_string(state_dir(home).join("router.log")).unwrap_or_default()
}

fn history(home: &TempHome) -> Option<History> {
    History::open_read(&state_dir(home).join("huddle.db"), &ScanBudget::new()).ok()
}

/// The capture id of the first row newer than `after`.
fn next_row(home: &TempHome, after: u64) -> u64 {
    wait_for("history row", || {
        let max = history(home)?.max_capture().ok()??;
        (max > after).then_some(max)
    })
}

fn shape_of(home: &TempHome, capture: u64) -> Shape {
    wait_for("shape numbers", || {
        let shape = history(home)?.shape(capture).ok()??;
        shape.msgs.is_some().then_some(shape)
    })
}

fn has_text(home: &TempHome, capture: u64) -> bool {
    TextStore::open_read(&text_path(&state_dir(home)))
        .ok()
        .and_then(|store| store.get(capture).ok().flatten())
        .is_some()
}

fn send_model_request(port: u16) {
    let reply = request(
        port,
        "POST",
        "/v1/messages",
        &[("content-type", "application/json")],
        BODY,
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
}

/// A capturing router whose upstream can hold one request's answer until the test lets it go.
struct Rig {
    daemon: Daemon,
    hold: Arc<AtomicBool>,
    arrived: Receiver<()>,
    release: Sender<()>,
    anthropic: FakeUpstream,
    _zai: FakeUpstream,
}

/// A request the upstream holds: the router has taken it and has no answer yet.
struct Held {
    client: thread::JoinHandle<()>,
}

impl Rig {
    /// A router with capture on that has stored one request's text. Answers that row's id too.
    fn capturing() -> (Rig, u64) {
        let hold = Arc::new(AtomicBool::new(false));
        let (arrived_tx, arrived) = channel();
        let (release, release_rx) = channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let holding = Arc::clone(&hold);
        let zai = tokio::runtime::Runtime::new()
            .expect("runtime")
            .block_on(FakeUpstream::start(move |_, _| {
                if holding.swap(false, Ordering::SeqCst) {
                    let _ = arrived_tx.send(());
                    let _ = release_rx.lock().expect("release").recv_timeout(STEP);
                }
                Step::answer_with_headers(
                    200,
                    vec![("content-type".to_string(), "application/json".to_string())],
                    "{\"from\":\"zai\"}",
                )
            }));
        // A path the router does not answer itself goes to this fake, never off the machine.
        let anthropic = e2e_support::upstream("{\"from\":\"anthropic\"}");
        let daemon = Daemon::start(
            &["zai"],
            &[
                ("HUDDLE_ROUTER_ANTHROPIC_URL", anthropic.url()),
                ("ZAI_BASE_URL", zai.url()),
                ("ZAI_API_KEY", "abcdefghijklmnop".to_string()),
            ],
        );
        let on = huddle(&daemon.home, daemon.port, &["capture", "on"]);
        assert_eq!(on.status.code(), Some(0), "{}", err(&on));
        let rig = Rig {
            daemon,
            hold,
            arrived,
            release,
            anthropic,
            _zai: zai,
        };
        // The router sees capture on within 2 s: send until one request's text is stored.
        let first = wait_for("stored text", || {
            send_model_request(rig.daemon.port);
            let wait = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < wait {
                let max = history(&rig.daemon.home).and_then(|h| h.max_capture().ok().flatten());
                if let Some(capture) = max.filter(|&c| has_text(&rig.daemon.home, c)) {
                    return Some(capture);
                }
                thread::sleep(Duration::from_millis(50));
            }
            None
        });
        (rig, first)
    }

    fn start_held_request(&self) -> Held {
        self.hold.store(true, Ordering::SeqCst);
        let port = self.daemon.port;
        let client = thread::spawn(move || send_model_request(port));
        self.arrived
            .recv_timeout(STEP)
            .expect("the upstream has the request");
        Held { client }
    }

    fn finish(&self, held: Held) {
        self.release.send(()).expect("release");
        held.client.join().expect("the held request is answered");
    }
}

#[test]
fn x212_a_request_running_during_forget_stores_no_text_and_keeps_its_shape() {
    let (rig, first) = Rig::capturing();
    let home = &rig.daemon.home;
    let held = rig.start_held_request();

    let forget = huddle(home, rig.daemon.port, &["capture", "forget"]);
    assert_eq!(forget.status.code(), Some(0), "{}", err(&forget));
    assert!(
        out(&forget).starts_with("capture text removed: "),
        "{}",
        out(&forget)
    );
    assert_eq!(err(&forget), "");

    rig.finish(held);
    let running = next_row(home, first);
    // The shape numbers are written when the router closes the record, so by now it has also
    // decided about the text.
    assert_eq!(shape_of(home, running).msgs, Some(1));
    assert!(
        !text_path(&state_dir(home)).exists(),
        "the running request made a new text.db"
    );

    send_model_request(rig.daemon.port);
    let after = next_row(home, running);
    wait_for("text of the later request", || {
        has_text(home, after).then_some(())
    });
    assert!(!has_text(home, running), "the running request is stored");
    assert!(!has_text(home, first), "the forgotten text came back");

    let line = format!("POST {FORGET} -> 200");
    wait_for("log line of the forget", || {
        router_log(home).contains(&line).then_some(())
    });
    // The drop itself is not logged: the recorder's lines all start `capture: `.
    let log = router_log(home);
    assert!(!log.contains("huddle-router: capture: "), "{log}");
}

/// One raw request to the forget path, answered as the whole response text in lower case.
fn raw_forget(port: u16, method: &str, target: &str, host: &str, extra: &str) -> String {
    raw_exchange(
        port,
        &format!(
            "{method} {target} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    )
    .to_ascii_lowercase()
}

#[test]
fn x212_a_refused_forget_drops_nothing_and_says_nosniff() {
    let (rig, first) = Rig::capturing();
    let (home, port) = (&rig.daemon.home, rig.daemon.port);
    let added = huddle(home, port, &["add-dashboard-host", "hub.example.test"]);
    assert_eq!(added.status.code(), Some(0), "{}", err(&added));
    // The router reads the host list within 2 s.
    wait_for("dashboard host", || {
        raw_forget(port, "GET", "/huddle-router/state", "hub.example.test", "")
            .starts_with("http/1.1 200")
            .then_some(())
    });
    let held = rig.start_held_request();

    let local = format!("127.0.0.1:{port}");
    let own_origin = format!("Origin: http://{local}\r\n");
    let refused: [(&str, &str, &str, &str); 9] = [
        ("GET", &local, "", "404"),
        ("DELETE", &local, "", "404"),
        ("POST", "hub.example.test", "", "421"),
        ("POST", "evil.example.test", "", "421"),
        ("POST", &local, &own_origin, "403"),
        (
            "POST",
            &local,
            "Origin: https://evil.example.test\r\n",
            "403",
        ),
        ("POST", &local, "Sec-Fetch-Site: cross-site\r\n", "403"),
        ("POST", &local, "Sec-Fetch-Site: same-origin\r\n", "403"),
        ("POST", &local, "Sec-Fetch-Site: same-site\r\n", "403"),
    ];
    for (method, host, extra, status) in refused {
        let target = format!("{FORGET}?q=private-marker");
        let answer = raw_forget(port, method, &target, host, extra);
        assert!(
            answer.starts_with(&format!("http/1.1 {status}")),
            "{method} {host} {extra:?}: {answer}"
        );
        assert!(
            answer.contains("x-content-type-options: nosniff"),
            "{method} {host} {extra:?}: {answer}"
        );
    }

    rig.finish(held);
    let running = next_row(home, first);
    wait_for("text of the running request", || {
        has_text(home, running).then_some(())
    });

    let accepted = raw_forget(port, "POST", FORGET, &local, "Sec-Fetch-Site: none\r\n");
    assert!(accepted.starts_with("http/1.1 200"), "{accepted}");
    assert!(
        accepted.contains("x-content-type-options: nosniff"),
        "{accepted}"
    );
    assert!(
        accepted.ends_with("\r\n\r\n{\"forgotten\":true}"),
        "{accepted}"
    );
    assert!(
        has_text(home, running),
        "the path alone deletes no stored text"
    );
    // The accepted forget is the last one logged, so every refused one is in the log by now.
    let line = format!("POST {FORGET} -> 200");
    wait_for("log line of the forget", || {
        router_log(home).contains(&line).then_some(())
    });
    let log = router_log(home);
    assert!(log.contains(&format!("POST {FORGET} -> 403")), "{log}");
    assert!(!log.contains("private-marker"), "{log}");
    assert!(
        rig.anthropic.requests().is_empty(),
        "the router forwarded the forget path"
    );
}

fn home_with_text() -> (TempHome, PathBuf) {
    let home = TempHome::new();
    let path = text_path(&state_dir(&home));
    TextStore::open(&path)
        .expect("open")
        .put(&StoredText {
            capture: 1,
            at_ms: 1,
            ..StoredText::default()
        })
        .expect("put");
    (home, path)
}

#[test]
fn x212_forget_with_no_router_deletes_the_text_and_says_nothing_more() {
    let (home, path) = home_with_text();
    let forget = huddle(&home, home.router_port(), &["capture", "forget"]);
    assert_eq!(forget.status.code(), Some(0), "{}", err(&forget));
    assert!(
        out(&forget).starts_with("capture text removed: "),
        "{}",
        out(&forget)
    );
    assert_eq!(out(&forget).lines().count(), 1, "{}", out(&forget));
    assert_eq!(err(&forget), "");
    assert!(!path.exists());
}

/// The one connection `huddle` opens to `listener`, within `STEP`.
fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).expect("nonblocking");
    let stream = wait_for("connection", || match listener.accept() {
        Ok((stream, _)) => Some(stream),
        Err(error) if error.kind() == ErrorKind::WouldBlock => None,
        Err(error) => panic!("accept: {error}"),
    });
    stream.set_nonblocking(false).expect("blocking");
    stream.set_read_timeout(Some(STEP)).expect("timeout");
    stream
}

fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).expect("read") == 1 {
        head.push(byte[0]);
    }
    String::from_utf8(head).expect("utf8")
}

#[test]
fn x212_forget_waits_for_the_router_before_it_deletes_whatever_it_answers() {
    for status in ["200 OK", "404 Not Found"] {
        let (home, path) = home_with_text();
        let listener = listen();
        let port = listener.local_addr().expect("addr").port();
        let seen = path.clone();
        let router = thread::spawn(move || {
            let mut stream = accept(&listener);
            let head = read_head(&mut stream);
            // Long enough for a word that does not wait to have deleted the file.
            thread::sleep(Duration::from_millis(500));
            let kept = seen.exists();
            let answer =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream.write_all(answer.as_bytes()).expect("answer");
            (head, kept)
        });
        let forget = huddle(&home, port, &["capture", "forget"]);
        let (head, kept) = router.join().expect("the fake router");
        assert!(kept, "{status}: deleted before the router answered");
        assert_eq!(
            head,
            format!(
                "POST {FORGET} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        );
        assert_eq!(forget.status.code(), Some(0), "{}", err(&forget));
        assert!(
            out(&forget).starts_with("capture text removed: "),
            "{}",
            out(&forget)
        );
        assert_eq!(err(&forget), "", "{status}");
        assert!(!path.exists(), "{status}");
    }
}
