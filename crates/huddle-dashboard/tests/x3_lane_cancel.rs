//! A lane request whose client leaves before the answer head leaves no in-flight row and
//! writes one 499 history row.

mod admin_support;

use huddle_config::{env::Env, paths::Paths};
use huddle_dashboard::dashboard::DashboardInputs;
use huddle_router::{
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use serde_json::Value;
use std::{
    ffi::CString,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

#[derive(Default)]
struct Collect {
    rows: Mutex<Vec<huddle_history::Row>>,
}

impl HistorySink for Collect {
    fn finished(&self, row: huddle_history::Row) {
        self.rows.lock().unwrap().push(row);
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

struct Rig {
    home: TempHome,
    rows: Arc<Collect>,
    port: u16,
    stop: watch::Sender<bool>,
}

/// A router with the zai lane on `zai`; `key` sets the lane's key in the environment.
async fn rig(zai: FakeUpstream, key: bool) -> Rig {
    let url = zai.url();
    std::mem::forget(zai);
    rig_at(url, key).await
}

/// A router with the zai lane on the server at `zai_url`.
async fn rig_at(zai_url: String, key: bool) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let mut vars = vec![
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
    ];
    if key {
        vars.push(("ZAI_API_KEY", "test-key-test-key"));
    }
    let env = Env::with(&vars);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let router = Router::new(
        RouterConfig {
            env: env.clone(),
            paths: paths.clone(),
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: Some(rows.clone()),
            mcp: None,
            dashboard_hosts: Arc::new(Vec::new),
        },
        &["zai".to_string()],
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(Some(admin_support::admin_for(
        &router,
        DashboardInputs::default(),
        &env,
        &paths,
    )));
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget(anthropic);
    Rig {
        home,
        rows,
        port,
        stop,
    }
}

async fn start_request(port: u16) -> TcpStream {
    let body = r#"{"model":"glm-5.3","messages":[]}"#;
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    stream
}

async fn state(port: u16) -> Value {
    tokio::time::timeout(Duration::from_secs(3), state_once(port))
        .await
        .expect("state answers within 3 s")
}

async fn state_once(port: u16) -> Value {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    stream
        .write_all(
            format!(
                "GET /huddle-router/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("write");
    let mut out = String::new();
    stream.read_to_string(&mut out).await.expect("read");
    let (_, body) = out.split_once("\r\n\r\n").expect("head");
    serde_json::from_str(body).expect("json")
}

async fn until(port: u16, what: &str, done: impl Fn(&Value) -> bool) {
    for _ in 0..100 {
        if done(&state(port).await) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn in_flight(snapshot: &Value) -> usize {
    snapshot["in_flight"].as_array().map_or(0, Vec::len)
}

/// Waits for one request in flight, closes the client, then expects an empty in-flight set
/// and exactly one 499 row.
async fn leave_and_expect_one_499(rig: &Rig, client: TcpStream) {
    tokio::time::timeout(Duration::from_secs(15), leave(rig, client))
        .await
        .expect("the request did not end within 15 s");
}

async fn leave(rig: &Rig, client: TcpStream) {
    until(rig.port, "one request in flight", |s| in_flight(s) == 1).await;
    drop(client);
    until(rig.port, "no request in flight", |s| in_flight(s) == 0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let rows = rig.rows.rows.lock().unwrap().clone();
    assert_eq!(rows.len(), 1, "one history row");
    assert_eq!(rows[0].status, 499);
    assert_eq!(rows[0].lane, "zai");
}

/// Opens the pipe for writing when dropped, so the blocked key read ends even when the test
/// fails and the runtime waits for its blocking threads.
struct FreeFifo(std::path::PathBuf);

impl Drop for FreeFifo {
    fn drop(&mut self) {
        // O_NONBLOCK frees a waiting reader and fails at once when there is none.
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.0);
    }
}

#[tokio::test]
async fn x3_a_client_that_leaves_during_the_first_byte_wait_leaves_no_entry() {
    let zai = FakeUpstream::start(|_, _| Step::ReadAllThenHold).await;
    let r = rig(zai, true).await;
    let client = start_request(r.port).await;
    leave_and_expect_one_499(&r, client).await;
    let _ = r.stop.send(true);
}

#[tokio::test]
async fn x3_a_client_that_leaves_during_the_key_wait_leaves_no_entry() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let r = rig(zai, false).await;
    // A key file that is a pipe nobody writes: the lane's key read blocks until the test opens it.
    let keys = r.home.root().join(".config/huddle/keys");
    std::fs::create_dir_all(&keys).expect("keys dir");
    let fifo = keys.join("zai");
    let path = CString::new(fifo.to_str().expect("utf8")).expect("cstring");
    // SAFETY: `path` is a valid NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0, "mkfifo");
    let _free_the_key_read = FreeFifo(fifo.clone());
    let client = start_request(r.port).await;
    // The lane's key read holds the pipe once an open for write succeeds: from then on the key
    // wait is running, and this end held open keeps it running while the client leaves, inside
    // the key budget instead of whenever the in-flight poll gets there.
    let held_write = key_read_started(&fifo).await;
    leave_and_expect_one_499(&r, client).await;
    drop(held_write);
    let _ = r.stop.send(true);
}

/// Opens the pipe for writing the moment the lane's key read has it open for reading, and
/// answers the write end: held open, it keeps the key read waiting instead of ending it with
/// an end of file.
async fn key_read_started(fifo: &std::path::Path) -> std::fs::File {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo)
        {
            Ok(end) => return end,
            Err(_) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("the key read never opened the pipe: {error}"),
        }
    }
}

/// A server that answers `400` with a declared 4096-byte body, writes a partial body, tells
/// `written` once the head is out and then holds the socket open.
fn slow_error_server() -> (String, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let (written, signal) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(count) => seen.extend_from_slice(&chunk[..count]),
            }
        }
        let head = "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n{\"error\":";
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
        let _ = written.send(());
        // Holds the socket until the router closes it.
        while matches!(stream.read(&mut chunk), Ok(count) if count > 0) {}
    });
    (url, signal)
}

#[tokio::test]
async fn x3_a_client_that_leaves_during_error_judging_leaves_no_entry() {
    let (url, written) = slow_error_server();
    let r = rig_at(url, true).await;
    let client = start_request(r.port).await;
    let head_written =
        tokio::task::spawn_blocking(move || written.recv_timeout(Duration::from_secs(10)));
    head_written
        .await
        .expect("join")
        .expect("the upstream wrote the error head within 10 s");
    leave_and_expect_one_499(&r, client).await;
    let _ = r.stop.send(true);
}

#[tokio::test]
async fn x3_a_refused_lane_request_keeps_its_own_status() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let r = rig(zai, false).await;
    let mut client = start_request(r.port).await;
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut answer))
        .await
        .expect("the refusal answers within 10 s")
        .expect("read");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let rows = r.rows.rows.lock().unwrap().clone();
    assert_eq!(rows.len(), 1, "one history row");
    assert_ne!(rows[0].status, 499);
    assert!(rows[0].status >= 400);
    let _ = r.stop.send(true);
}
