#![allow(dead_code)]

use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The e2e caps in seconds: the epic holds every test wait to ten.
const START_WAIT: Duration = Duration::from_secs(10);
const READ_WAIT: Duration = Duration::from_secs(10);

pub struct Daemon {
    pub home: TempHome,
    pub port: u16,
    pub config_dir: PathBuf,
    child: Child,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Everything the router has written to stdout and stderr so far.
    pub fn output_text(&self) -> String {
        let bytes = self.output.lock().expect("output lock");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The `Authorization` value `huddle mcp headers` gives for this router's `/mcp`, the one
    /// the plugin's `headersHelper` hands Claude Code.
    pub fn mcp_authorization(&self) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_huddle"))
            .args(["mcp", "headers"])
            .env_clear()
            .envs(self.home.env())
            .env("HUDDLE_ROUTER_PORT", self.port.to_string())
            .stdin(Stdio::null())
            .output()
            .expect("run huddle mcp headers");
        let headers: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("huddle mcp headers prints JSON");
        headers["Authorization"]
            .as_str()
            .expect("an Authorization header")
            .to_string()
    }

    /// `huddle router serve` for `providers`, plus any extra environment. Retries on a fresh
    /// port: between the port lease and the child's bind, a foreign process can take the port
    /// and the child then exits naming it.
    pub fn start(providers: &[&str], extra: &[(&str, String)]) -> Daemon {
        let mut last = String::from("no attempt made");
        for _ in 0..3 {
            match Self::try_start(providers, extra) {
                Ok(daemon) => return daemon,
                Err(error) => last = error,
            }
        }
        panic!("the router did not start after 3 attempts: {last}");
    }

    fn try_start(providers: &[&str], extra: &[(&str, String)]) -> Result<Daemon, String> {
        let home = TempHome::new();
        let port = free_port();
        let config_dir = home.root().join(".config/huddle");
        fs::create_dir_all(&config_dir).expect("mkdir router home");
        let list: Vec<String> = providers.iter().map(|p| format!("\"{p}\"")).collect();
        fs::write(
            config_dir.join("providers.toml"),
            format!("providers = [{}]\n", list.join(", ")),
        )
        .expect("write providers");

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_huddle"));
        cmd.args(["router", "serve"])
            .env_clear()
            .envs(home.env())
            .env("HUDDLE_ROUTER_PORT", port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn huddle router serve");
        let stderr_text = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(Mutex::new(Vec::new()));
        let stderr = child.stderr.take().expect("stderr");
        let stdout = child.stdout.take().expect("stdout");
        drain(stderr, vec![Arc::clone(&stderr_text), Arc::clone(&output)]);
        drain(stdout, vec![Arc::clone(&output)]);

        let deadline = Instant::now() + START_WAIT;
        while Instant::now() < deadline {
            if let Some(reply) = try_request(port, "GET", "/huddle-router/health", &[], b"")
                && reply.status == 200
            {
                return Ok(Daemon {
                    home,
                    port,
                    config_dir,
                    child,
                    output,
                });
            }
            if let Some(status) = child.try_wait().expect("try wait") {
                let bytes = stderr_text.lock().expect("stderr lock");
                let _ = child.wait();
                return Err(format!(
                    "the router exited with {status} before answering health on port {port}: {}",
                    String::from_utf8_lossy(&bytes)
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }
        let status = child.try_wait().expect("try wait");
        let bytes = stderr_text.lock().expect("stderr lock");
        let _ = child.kill();
        let _ = child.wait();
        Err(format!(
            "the router did not answer health on port {port} in {} s (exit status: {status:?}): {}",
            START_WAIT.as_secs(),
            String::from_utf8_lossy(&bytes)
        ))
    }
}

/// Reads `pipe` to its end on a thread, appending every chunk to each sink.
fn drain(mut pipe: impl Read + Send + 'static, sinks: Vec<Arc<Mutex<Vec<u8>>>>) {
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            for sink in &sinks {
                sink.lock()
                    .expect("output lock")
                    .extend_from_slice(&chunk[..n]);
            }
        }
    });
}

/// A fake upstream answering every request `200` with the JSON `answer`.
pub fn upstream(answer: &'static str) -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| {
            Step::answer_with_headers(
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                answer,
            )
        }))
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One HTTP/1.1 request to the router; None when no answer arrived.
///
/// The head and body go out in one write, so a small body arrives with its head. A server that
/// refuses on the head closes without reading the body, and the reset that follows can fail the
/// write or the read: the answer received before it is still returned.
pub fn try_request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Option<Reply> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(READ_WAIT)).ok()?;
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    text.push_str("\r\n");
    let mut message = text.into_bytes();
    message.extend_from_slice(body);
    let _ = stream.write_all(&message);
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    parse_reply(&raw)
}

pub fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    try_request(port, method, path, headers, body).expect("the router answered")
}

fn parse_reply(raw: &[u8]) -> Option<Reply> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next()?;
    let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Some(Reply {
        status,
        headers,
        body: body.to_string(),
    })
}

/// A raw request/response exchange, for CONNECT and for malformed requests.
pub fn raw_exchange(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream.write_all(request.as_bytes()).expect("write");
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).into_owned()
}

/// Waits until every job driver under the home stops writing: a driver removes its own record
/// last, so once no driver.toml names a live process, nothing writes into the home again and
/// TempHome's drop cannot race a late record into existence.
pub fn wait_drivers_done(home_root: &std::path::Path) {
    // A detached driver writes its record within moments of the word that spawned it.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let jobs = home_root.join(".local/state/huddle/jobs");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let mut live = 0;
        for slug in std::fs::read_dir(&jobs).into_iter().flatten().flatten() {
            for dir in std::fs::read_dir(slug.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if let Some(record) = huddle_jobs::liveness::read_record(
                    &huddle_jobs::liveness::driver_record_path(&dir.path()),
                ) && huddle_procs::live::process_alive(record.pid, &record.start_token)
                {
                    live += 1;
                }
            }
        }
        if live == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Every file under `root` whose bytes contain `needle`, sorted. Folders are walked, links are
/// not followed, and an unreadable file counts as not containing it.
pub fn scan_home_for(root: &std::path::Path, needle: &str) -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, needle: &[u8], found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, needle, found);
            } else if kind.is_file()
                && fs::read(&path).is_ok_and(|bytes| {
                    !needle.is_empty() && bytes.windows(needle.len()).any(|w| w == needle)
                })
            {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, needle.as_bytes(), &mut found);
    found.sort();
    found
}
