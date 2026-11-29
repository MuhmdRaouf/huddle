mod e2e_support;

use e2e_support::{Daemon, request, scan_home_for};
use huddle_history::{Filter, History, Page, Range, StoredPart, TextStore, text_path};
use huddle_router::capture::zip::unpack;
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(10);
const LANE_ERROR_PADDING: usize = 80 * 1024;
static MADE: AtomicUsize = AtomicUsize::new(0);

/// A token no earlier run and no file of the repo holds. It opens with a short needle (14 hex
/// characters), so a leak cut short still carries it.
struct Canary {
    full: String,
    short: String,
}

fn fresh(label: &str) -> Canary {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let made = MADE.fetch_add(1, Ordering::SeqCst) as u128;
    let short = format!(
        "{:014x}",
        (nanos ^ pid ^ (made << 20)) & 0x00ff_ffff_ffff_ffff
    );
    let full = format!("{short}-CANARY-{label}-{pid}-{nanos}");
    Canary { full, short }
}

/// What a JSON string holds for `text`.
fn json_escaped(text: &str) -> String {
    let quoted = serde_json::to_string(text).unwrap_or_default();
    quoted.trim_matches('"').to_string()
}

/// The strings to look for: each canary whole and cut to its short front, raw and JSON-escaped.
fn needles(canaries: &[&Canary]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for canary in canaries {
        for text in [&canary.full, &canary.short] {
            for needle in [text.clone(), json_escaped(text)] {
                if !found.contains(&needle) {
                    found.push(needle);
                }
            }
        }
    }
    found
}

/// Every canary of one run. The first five are text a prompt or an answer holds: they belong in
/// `text.db` when capture is on. The last three are a request header, a client credential and
/// the lane key: they belong nowhere.
struct Canaries {
    request: Canary,
    answer: Canary,
    tool_input: Canary,
    tool_result: Canary,
    error: Canary,
    header: Canary,
    credential: Canary,
    lane_key: Canary,
}

impl Canaries {
    fn new() -> Canaries {
        Canaries {
            request: fresh("request"),
            answer: fresh("answer"),
            tool_input: fresh("toolinput"),
            tool_result: fresh("toolresult"),
            error: fresh("error"),
            header: fresh("header"),
            credential: fresh("credential"),
            lane_key: fresh("lanekey"),
        }
    }

    fn stored(&self) -> Vec<&Canary> {
        vec![
            &self.request,
            &self.answer,
            &self.tool_input,
            &self.tool_result,
            &self.error,
        ]
    }

    fn secret(&self) -> Vec<&Canary> {
        vec![&self.header, &self.credential, &self.lane_key]
    }

    fn all(&self) -> Vec<&Canary> {
        let mut all = self.stored();
        all.extend(self.secret());
        all
    }
}

fn message_answer(text: &str) -> String {
    format!(
        r#"{{"content":[{{"type":"text","text":"{text}"}}],"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","stop_reason":"end_turn","usage":{{"input_tokens":3,"output_tokens":4}}}}"#
    )
}

fn error_answer(text: &str) -> String {
    format!(r#"{{"error":{{"message":"{text}","type":"invalid_request_error"}},"type":"error"}}"#)
}

fn stream_answer(text: &str) -> Vec<String> {
    let event = |name: &str, data: String| format!("event: {name}\ndata: {data}\n\n");
    vec![
        event(
            "message_start",
            r#"{"type":"message_start","message":{"id":"msg_2","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":3,"output_tokens":0}}}"#.to_string(),
        ),
        event(
            "content_block_start",
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#.to_string(),
        ),
        event(
            "content_block_delta",
            format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#
            ),
        ),
        // A second delta long enough that the joined text is stored packed.
        event(
            "content_block_delta",
            format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{}"}}}}"#,
                " the router joins the deltas of one block.".repeat(10)
            ),
        ),
        event(
            "content_block_stop",
            r#"{"type":"content_block_stop","index":0}"#.to_string(),
        ),
        event(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}"#.to_string(),
        ),
        event("message_stop", r#"{"type":"message_stop"}"#.to_string()),
    ]
}

fn json_headers() -> Vec<(String, String)> {
    vec![("content-type".into(), "application/json".into())]
}

/// A fake Anthropic: a JSON answer, then an event stream, then a `400` whose body holds the
/// error canary.
fn anthropic(c: &Canaries) -> FakeUpstream {
    let answer = message_answer(&c.answer.full);
    let stream = stream_answer(&c.answer.full);
    let error = error_answer(&c.error.full);
    let calls = AtomicUsize::new(0);
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Step::answer_with_headers(200, json_headers(), answer.clone()),
                1 => Step::sse(stream.clone(), Duration::from_millis(5)),
                _ => Step::answer_with_headers(400, json_headers(), error.clone()),
            }
        }))
}

/// A fake zai: a JSON answer, then a `400` larger than the router's inspect limit whose body
/// holds the lane key.
fn zai(c: &Canaries) -> FakeUpstream {
    let answer = message_answer(&c.answer.full);
    let mut oversize = error_answer(&c.lane_key.full);
    oversize.push_str(&" ".repeat(LANE_ERROR_PADDING));
    let calls = AtomicUsize::new(0);
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Step::answer_with_headers(200, json_headers(), answer.clone())
            } else {
                Step::answer_with_headers(400, json_headers(), oversize.clone())
            }
        }))
}

fn request_body(model: &str, c: &Canaries, stream: bool) -> String {
    format!(
        r#"{{"system":"{req} system","model":"{model}","stream":{stream},"max_tokens":16,"messages":[{{"role":"user","content":"{req} message"}},{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_1","name":"lookup","input":{{"query":"{input} input"}}}}]}},{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_1","content":"{result} result"}}]}}]}}"#,
        req = c.request.full,
        input = c.tool_input.full,
        result = c.tool_result.full,
    )
}

impl Canaries {
    fn request_headers(&self) -> Vec<(String, String)> {
        vec![
            ("content-type".into(), "application/json".into()),
            ("x-canary-header".into(), self.header.full.clone()),
            (
                "authorization".into(),
                format!("Bearer {}", self.credential.full),
            ),
            ("x-api-key".into(), self.credential.full.clone()),
        ]
    }
}

/// The capture store and its sqlite companions: the only files a canary may reach. Any other
/// `text.db*` name, in any folder, is a leak like every other file.
fn is_text_db(state: &Path, path: &Path) -> bool {
    path.parent() == Some(state.join("text").as_path())
        && matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("text.db" | "text.db-wal" | "text.db-shm")
        )
}

struct Run {
    daemon: Daemon,
    canaries: Canaries,
    _anthropic: FakeUpstream,
    _zai: FakeUpstream,
}

impl Run {
    fn state(&self) -> PathBuf {
        self.daemon.home.root().join(".local/state/huddle")
    }

    fn is_text_db(&self, path: &Path) -> bool {
        is_text_db(&self.state(), path)
    }

    /// Files of the home holding `needle`, `text.db` and its companions left out.
    fn leaks_outside_text_db(&self, needle: &str) -> Vec<PathBuf> {
        scan_home_for(self.daemon.home.root(), needle)
            .into_iter()
            .filter(|path| !self.is_text_db(path))
            .collect()
    }
}

/// Runs `huddle` with `args` in the daemon's home, feeding `input` to its stdin, and fails the
/// test when it has not exited within `WAIT`.
fn run_huddle(daemon: &Daemon, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(daemon.home.env())
        .env("HUDDLE_ROUTER_PORT", daemon.port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn huddle");
    // The pipes are drained while the child runs: a child that fills a pipe over the wait loop
    // would otherwise block on a reader this test only starts after it exits.
    let stdout_pipe = child.stdout.take().expect("stdout");
    let stderr_pipe = child.stderr.take().expect("stderr");
    let read_stdout = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut pipe = stdout_pipe;
        let _ = pipe.read_to_end(&mut out);
        out
    });
    let read_stderr = std::thread::spawn(move || {
        let mut err = Vec::new();
        let mut pipe = stderr_pipe;
        let _ = pipe.read_to_end(&mut err);
        err
    });
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let deadline = Instant::now() + WAIT;
    let exited = loop {
        if child.try_wait().expect("try wait").is_some() {
            break true;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let output = Output {
        status: child.wait().expect("wait"),
        stdout: read_stdout.join().expect("stdout reader"),
        stderr: read_stderr.join().expect("stderr reader"),
    };
    assert!(
        exited,
        "huddle {args:?} did not exit within 10 s: {output:?}"
    );
    output
}

fn huddle(daemon: &Daemon, args: &[&str]) {
    let output = run_huddle(daemon, args, "");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

/// What the stdio MCP server answers for the usage, errors and router log tools.
fn mcp_answers(daemon: &Daemon) -> String {
    let call = |id: u32, tool: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{tool}","arguments":{{}}}}}}"#
        )
    };
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"x107","version":"0"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        call(2, "huddle_usage"),
        call(3, "huddle_errors"),
        call(4, "huddle_router_log"),
    ]
    .join("\n")
        + "\n";
    let output = run_huddle(daemon, &["mcp"], &input);
    assert_eq!(
        output.status.code(),
        Some(0),
        "huddle mcp exited badly: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // Each tool call is answered, so the canary scan below reads answers, not an empty server.
    for id in [2u64, 3, 4] {
        let answered = text.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .is_some_and(|answer| answer["id"].as_u64() == Some(id))
        });
        assert!(answered, "no answer to tool call {id}: {text}");
    }
    text
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The five requests of a run, in order: the fake upstreams answer by call number.
const SENDS: [(&str, bool, u16); 5] = [
    ("claude-opus-5-5", false, 200),
    ("glm-5.3", false, 200),
    ("claude-opus-5-5", true, 200),
    ("claude-opus-5-5", false, 400),
    ("glm-5.3", false, 400),
];

/// Starts a daemon with a fake Anthropic and a fake zai, turns capture on when asked, sends the
/// five requests, and waits until their rows are in the history.
fn run(capture: bool) -> (Run, Vec<Value>) {
    let canaries = Canaries::new();
    let anthropic = anthropic(&canaries);
    let zai = zai(&canaries);
    let daemon = Daemon::start(
        &["zai"],
        &[
            ("HUDDLE_ROUTER_ANTHROPIC_URL", anthropic.url()),
            ("ZAI_BASE_URL", zai.url()),
            ("ZAI_API_KEY", canaries.lane_key.full.clone()),
        ],
    );
    let run = Run {
        daemon,
        canaries,
        _anthropic: anthropic,
        _zai: zai,
    };
    if capture {
        huddle(&run.daemon, &["capture", "on"]);
        let log = run.state().join("router.log");
        wait_for("the router to see capture on", || {
            fs::read_to_string(&log)
                .ok()
                .filter(|text| text.contains("huddle-router: capture on"))
        });
    }
    let headers = run.canaries.request_headers();
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for (model, stream, status) in SENDS {
        let body = request_body(model, &run.canaries, stream);
        let reply = request(
            run.daemon.port,
            "POST",
            "/v1/messages",
            &headers,
            body.as_bytes(),
        );
        assert_eq!(reply.status, status, "{model}: {}", reply.body.len());
    }
    let rows = wait_for("five history rows", || {
        let rows = search_rows(run.daemon.port).1;
        let ready =
            rows.len() >= SENDS.len() && (!capture || rows.iter().all(|r| r["capture"].is_u64()));
        ready.then_some(rows)
    });
    (run, rows)
}

/// The raw body of the search and its rows.
fn search_rows(port: u16) -> (String, Vec<Value>) {
    let reply = request(
        port,
        "GET",
        "/huddle-router/history?view=search&range=24h&limit=200",
        &[],
        b"",
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    let doc: Value = serde_json::from_str(&reply.body).expect("history json");
    let rows = doc["rows"].as_array().cloned().unwrap_or_default();
    (reply.body, rows)
}

/// What `/live` sends in its first second.
fn live_head(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("timeout");
    stream
        .write_all(
            format!("GET /huddle-router/live HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
                .as_bytes(),
        )
        .expect("write");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn contains(parts: &[StoredPart], needle: &str) -> bool {
    parts.iter().any(|part| {
        let bytes = unpack(&part.body, part.z, part.raw_len).expect("a part unpacks");
        String::from_utf8_lossy(&bytes).contains(needle)
    })
}

fn row_is(row: &Value, lane: &str, status: u64) -> bool {
    row["lane"] == lane && row["status"] == status
}

#[test]
fn x107_a_canary_reaches_only_text_db_when_capture_is_on() {
    let (run, rows) = run(true);
    let c = &run.canaries;

    // The recorder stores a text on its own thread once it has both the answer's end and the
    // row, so a row can be in the history before its text is in text.db.
    let path = text_path(&run.state());
    let store = wait_for("every row's text in text.db", || {
        let store = TextStore::open_read(&path).ok()?;
        let stored = rows.iter().all(|row| {
            row["capture"]
                .as_u64()
                .is_some_and(|id| matches!(store.get(id), Ok(Some(_))))
        });
        stored.then_some(store)
    });
    let mut answers_read = 0;
    for row in &rows {
        let id = row["capture"].as_u64().expect("a capture id");
        let text = store.get(id).expect("read text").expect("a stored text");
        assert!(contains(&text.system, &c.request.full), "system of {id}");
        assert!(
            contains(&text.messages, &c.request.full),
            "messages of {id}"
        );
        assert!(
            contains(&text.messages, &c.tool_input.full),
            "tool input of {id}"
        );
        assert!(
            contains(&text.messages, &c.tool_result.full),
            "tool result of {id}"
        );
        if row["status"] == 200 {
            assert!(contains(&text.answer, &c.answer.full), "answer of {id}");
            answers_read += 1;
        } else if row_is(row, "anthropic", 400) {
            assert!(contains(&text.answer, &c.error.full), "error of {id}");
            answers_read += 1;
        }
    }
    assert_eq!(answers_read, 4, "{rows:?}");
    let packed = rows.iter().any(|row| {
        let id = row["capture"].as_u64().expect("a capture id");
        let text = store.get(id).expect("read text").expect("a stored text");
        [&text.system, &text.messages, &text.answer]
            .iter()
            .any(|parts| parts.iter().any(|part| part.z))
    });
    assert!(
        packed,
        "the positive control reads at least one packed part"
    );

    // Text a prompt or an answer holds is in text.db and in no other file.
    for needle in needles(&c.stored()) {
        let outside = run.leaks_outside_text_db(&needle);
        assert!(
            outside.is_empty(),
            "{needle} found outside text.db: {outside:?}"
        );
    }
    // A header value, a credential and the lane key are in no file at all.
    for needle in needles(&c.secret()) {
        let found = scan_home_for(run.daemon.home.root(), &needle);
        assert!(found.is_empty(), "{needle} found on disk: {found:?}");
    }
    // The router did forward them: the header canary and the credential reached Anthropic and
    // the lane key reached zai in its auth header. Their absence on disk is then a stripped
    // secret, not one that never left the client.
    let saw_header = |upstream: &FakeUpstream, name: &str, value: &str| {
        upstream.requests().iter().any(|seen| {
            seen.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case(name) && v == value)
        })
    };
    assert!(
        saw_header(&run._anthropic, "x-canary-header", &c.header.full),
        "the header canary never reached Anthropic"
    );
    assert!(
        saw_header(
            &run._anthropic,
            "authorization",
            &format!("Bearer {}", c.credential.full)
        ),
        "the credential never reached Anthropic"
    );
    assert!(
        saw_header(
            &run._zai,
            "authorization",
            &format!("Bearer {}", c.lane_key.full)
        ),
        "the lane key never reached zai"
    );

    let places = [
        (
            "/state",
            request(run.daemon.port, "GET", "/huddle-router/state", &[], b"").body,
        ),
        ("/live", live_head(run.daemon.port)),
        ("history search", search_rows(run.daemon.port).0),
        (
            "router log",
            fs::read_to_string(run.state().join("router.log")).unwrap_or_default(),
        ),
        ("router stdout and stderr", run.daemon.output_text()),
        ("mcp usage, errors and log", mcp_answers(&run.daemon)),
    ];
    for needle in needles(&c.all()) {
        for (name, body) in &places {
            assert!(!body.contains(&needle), "{needle} is in {name}");
        }
    }

    for name in ["huddle.db", "huddle.db-wal"] {
        let bytes = fs::read(run.state().join(name)).unwrap_or_default();
        for needle in needles(&c.all()) {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{needle} is in {name}"
            );
        }
    }
}

#[test]
fn x107_with_capture_off_the_canary_is_nowhere_on_disk() {
    let (run, rows) = run(false);
    assert!(rows.iter().all(|row| row["capture"].is_null()), "{rows:?}");
    // Give a recorder that wrongly ran time to write.
    std::thread::sleep(Duration::from_secs(1));
    let home = run.daemon.home.root();
    for needle in needles(&run.canaries.all()) {
        let found = scan_home_for(home, &needle);
        assert!(found.is_empty(), "{needle} is on disk: {found:?}");
    }
    assert!(!run.state().join("text").exists(), "a text folder exists");
}

#[test]
fn x107_the_canary_scan_finds_a_planted_leak() {
    let (run, _) = run(true);
    let log = run.state().join("router.log");
    let copy = run.state().join("planted-router-log-copy.txt");
    let mut text = fs::read_to_string(&log).unwrap_or_default();
    text.push_str(&format!("body: {}\n", run.canaries.request.full));
    fs::write(&copy, text).expect("plant");
    for needle in needles(&[&run.canaries.request]) {
        assert_eq!(run.leaks_outside_text_db(&needle), vec![copy.clone()]);
    }
}

#[test]
fn x107_a_leak_cut_to_40_chars_is_found_by_the_short_needle() {
    let (run, _) = run(true);
    let copy = run.state().join("cut-leak.txt");
    let cut: String = run.canaries.request.full.chars().take(40).collect();
    assert!(cut.len() < run.canaries.request.full.len());
    fs::write(&copy, format!("body: {cut}\n")).expect("plant");
    let short = run.leaks_outside_text_db(&run.canaries.request.short);
    assert!(short.contains(&copy), "{short:?}");
    let whole = run.leaks_outside_text_db(&run.canaries.request.full);
    assert!(!whole.contains(&copy), "the full needle misses a cut leak");
}

/// A body whose system prompt and message are long enough to be stored compressed.
fn body(canary: &str) -> Vec<u8> {
    let padding = "the reviewer asked why the router copies the body. ".repeat(20);
    serde_json::json!({
        "model": "glm-5.3",
        "system": [{"type": "text", "text": format!("{canary} {padding}")}],
        "messages": [{"role": "user", "content": format!("{canary} {padding}")}],
    })
    .to_string()
    .into_bytes()
}

#[test]
fn x115_the_canary_is_found_in_text_db_after_unpacking_and_nowhere_else() {
    let canary = format!("CANARY-x115-{}", std::process::id());
    let zai = e2e_support::upstream("{\"from\":\"zai\"}");
    let daemon = Daemon::start(
        &["zai"],
        &[
            ("ZAI_BASE_URL", zai.url()),
            ("ZAI_API_KEY", "abcdefghijklmnop".to_string()),
        ],
    );
    fs::write(
        daemon.config_dir.join("config.toml"),
        "[capture]\nenabled = true\n",
    )
    .expect("turn capture on");
    let state = daemon.home.root().join(".local/state/huddle");
    let json = ("content-type", "application/json");
    // The router reads the setting on its next poll: send until a request leaves a stored text.
    let deadline = Instant::now() + WAIT;
    let text = loop {
        let reply = request(daemon.port, "POST", "/v1/messages", &[json], &body(&canary));
        assert_eq!(reply.status, 200, "{}", reply.body);
        std::thread::sleep(Duration::from_millis(300));
        let capture = History::open(&state.join("huddle.db"))
            .and_then(|history| {
                history.search(
                    Filter::new(Range {
                        from_ms: 0,
                        to_ms: u64::MAX / 2,
                    }),
                    Page {
                        limit: 100,
                        offset: 0,
                    },
                )
            })
            .ok()
            .and_then(|found| found.rows.iter().find_map(|row| row.capture));
        let stored = capture.and_then(|capture| {
            TextStore::open_read(&text_path(&state))
                .ok()
                .and_then(|store| store.get(capture).ok().flatten())
        });
        if let Some(text) = stored {
            break text;
        }
        assert!(Instant::now() < deadline, "no text was stored in 10 s");
    };

    let plain = |part: &huddle_history::StoredPart| {
        String::from_utf8(unpack(&part.body, part.z, part.raw_len).expect("a part unpacks"))
            .expect("utf8")
    };
    assert!(
        text.system[0].z && text.messages[0].z,
        "long parts are packed"
    );
    assert!(plain(&text.system[0]).contains(&canary));
    assert!(plain(&text.messages[0]).contains(&canary));

    let elsewhere: Vec<_> = scan_home_for(daemon.home.root(), &canary)
        .into_iter()
        .filter(|path| !is_text_db(&state, path))
        .collect();
    assert!(elsewhere.is_empty(), "the canary reached {elsewhere:?}");
}

/// A fake zai that streams `frames` as an event stream.
fn streaming_zai(frames: Vec<String>) -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| {
            Step::sse(frames.clone(), Duration::from_millis(5))
        }))
}

#[test]
fn x146_a_canary_split_over_frames_never_reaches_text_db() {
    // A made-up `sk-ant-` shape: a fixed front, then repeated letters unique to this run.
    let tail = format!("{}QQQQRRRRSSSS", std::process::id());
    let pieces = [
        "sk-ant-api03-".to_string(),
        tail[..8].to_string(),
        tail[8..].to_string(),
    ];
    let key = pieces.concat();
    let event = |name: &str, data: String| format!("event: {name}\ndata: {data}\n\n");
    let mut frames = vec![event(
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#
            .to_string(),
    )];
    frames.extend(pieces.iter().map(|piece| {
        event(
            "content_block_delta",
            format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{piece}"}}}}"#
            ),
        )
    }));
    frames.push(event(
        "message_delta",
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#.to_string(),
    ));
    let zai = streaming_zai(frames);
    let daemon = Daemon::start(
        &["zai"],
        &[
            ("ZAI_BASE_URL", zai.url()),
            ("ZAI_API_KEY", "abcdefghijklmnop".to_string()),
        ],
    );
    fs::write(
        daemon.config_dir.join("config.toml"),
        "[capture]\nenabled = true\n",
    )
    .expect("turn capture on");
    let state = daemon.home.root().join(".local/state/huddle");
    let json = ("content-type", "application/json");
    let body = br#"{"model":"glm-5.3","stream":true,"max_tokens":16,"messages":[{"role":"user","content":"say it back"}]}"#;
    // The router reads the setting on its next poll: send until a request leaves a stored text.
    let deadline = Instant::now() + WAIT;
    let text = loop {
        let reply = request(daemon.port, "POST", "/v1/messages", &[json], body);
        assert_eq!(reply.status, 200, "{}", reply.body);
        std::thread::sleep(Duration::from_millis(300));
        let capture = History::open(&state.join("huddle.db"))
            .and_then(|history| {
                history.search(
                    Filter::new(Range {
                        from_ms: 0,
                        to_ms: u64::MAX / 2,
                    }),
                    Page {
                        limit: 100,
                        offset: 0,
                    },
                )
            })
            .ok()
            .and_then(|found| found.rows.iter().find_map(|row| row.capture));
        let stored = capture.and_then(|capture| {
            TextStore::open_read(&text_path(&state))
                .ok()
                .and_then(|store| store.get(capture).ok().flatten())
        });
        if let Some(text) = stored {
            break text;
        }
        assert!(Instant::now() < deadline, "no text was stored in 10 s");
    };

    assert!(
        contains(&text.answer, "text\n[redacted]"),
        "the streamed answer is stored blanked"
    );
    let mut fragments = pieces.to_vec();
    fragments.push(pieces[..2].concat());
    fragments.push(pieces[1..].concat());
    fragments.push(key);
    for fragment in fragments.iter().skip(1) {
        assert!(!contains(&text.answer, fragment), "{fragment} is stored");
        let found = scan_home_for(daemon.home.root(), fragment);
        assert!(found.is_empty(), "{fragment} is on disk: {found:?}");
    }
    assert!(
        !contains(&text.answer, &pieces[0]),
        "the key's front is stored"
    );
}
