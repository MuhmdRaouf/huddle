//! L78: a stop that ends its drain with requests still running logs one line with what it cut
//! and how long it waited; a stop with nothing running logs no such line.

use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::serve::{ServeOptions, ServeOutcome, run};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

type Lines = Arc<Mutex<Vec<String>>>;

fn options(home: &TempHome, port: u16, upstream: u16, stop_ms: &str) -> (ServeOptions, Lines) {
    let root = home.root().to_str().expect("utf8").to_string();
    let url = format!("http://127.0.0.1:{upstream}");
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("HUDDLE_ROUTER_ANTHROPIC_URL", url.as_str()),
        ("HUDDLE_ROUTER_STOP_LIMIT_MS", stop_ms),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let lines: Lines = Arc::default();
    let sink = Arc::clone(&lines);
    let opts = ServeOptions {
        env,
        paths,
        port,
        version: "test".into(),
        takeover: false,
        by: "test".into(),
        install_mark: None,
        signal: Arc::default(),
        log: Arc::new(move |l| sink.lock().expect("lines").push(l)),
        output: None,
        executable: std::env::current_exe().ok(),
    };
    (opts, lines)
}

/// An upstream that reads a request and never answers it.
async fn silent_upstream() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer).await;
                std::future::pending::<()>().await;
            });
        }
    });
    port
}

async fn serving(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)).await {
            let request = format!(
                "GET /huddle-router/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(request.as_bytes()).await.is_ok() {
                let mut text = String::new();
                let _ = stream.read_to_string(&mut text).await;
                if text.contains("huddle-router") {
                    return;
                }
            }
        }
        assert!(Instant::now() < deadline, "the daemon never answered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn hold_a_request(port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let body = r#"{"model":"claude-test","max_tokens":1,"messages":[]}"#;
    let request = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    stream
}

fn cut_lines(lines: &Lines) -> Vec<String> {
    lines
        .lock()
        .expect("lines")
        .iter()
        .filter(|line| line.contains("open requests cut"))
        .cloned()
        .collect()
}

fn in_home(body: impl AsyncFnOnce(&TempHome)) {
    let home = TempHome::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(body(&home));
    drop(runtime);
    drop(home);
}

#[test]
fn l78_a_stop_that_cuts_a_request_logs_the_cut() {
    in_home(async |home: &TempHome| {
        let port = free_port();
        let upstream = silent_upstream().await;
        let (opts, lines) = options(home, port, upstream, "300");
        let (stop, stop_rx) = watch::channel(false);
        let router = tokio::spawn(run(opts, stop_rx));
        serving(port).await;
        let _held = hold_a_request(port).await;
        // The request reaches the silent upstream and stays open there.
        tokio::time::sleep(Duration::from_millis(300)).await;
        stop.send(true).expect("stop");
        let ended = tokio::time::timeout(Duration::from_secs(5), router).await;
        let outcome = ended.expect("the stop ends").expect("join").expect("run");
        assert!(matches!(outcome, ServeOutcome::Stopped));
        assert_eq!(
            cut_lines(&lines),
            vec![
                "huddle-router: stop limit reached after 0.3 s; open requests cut; 0 tunnels and 1 connections still open"
            ]
        );
    });
}

#[test]
fn l78_a_clean_stop_logs_no_cut() {
    in_home(async |home: &TempHome| {
        let port = free_port();
        let upstream = silent_upstream().await;
        let (opts, lines) = options(home, port, upstream, "300");
        let (stop, stop_rx) = watch::channel(false);
        let router = tokio::spawn(run(opts, stop_rx));
        serving(port).await;
        stop.send(true).expect("stop");
        let ended = tokio::time::timeout(Duration::from_secs(5), router).await;
        ended.expect("the stop ends").expect("join").expect("run");
        assert!(cut_lines(&lines).is_empty(), "{:?}", cut_lines(&lines));
    });
}
