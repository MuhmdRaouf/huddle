//! X146: a secret the model streams back in pieces is stored as `[redacted]`, never in fragments.

use huddle_config::{env::Env, paths::Paths};
use huddle_history::{Row, StoredPart, TextStore, text_path};
use huddle_router::{
    capture::{
        recorder::{FLAG_DROPPED, FLAG_REASSEMBLED, FLAG_SSE, RecorderSink},
        zip::unpack,
    },
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

const STEP: Duration = Duration::from_secs(10);
const KEY: &str = "test-key-test-key-1234";

#[derive(Default)]
struct Rows(Mutex<Vec<Row>>);

impl HistorySink for Rows {
    fn finished(&self, row: Row) {
        self.0.lock().unwrap().push(row);
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

struct Rig {
    port: u16,
    rows: Arc<Rows>,
    text: PathBuf,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(capture: bool, anthropic: FakeUpstream, zai: FakeUpstream) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", KEY),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let text = text_path(&paths.state_dir);
    let held: Arc<OnceLock<Weak<Router>>> = Arc::new(OnceLock::new());
    let keys = {
        let held = Arc::clone(&held);
        Arc::new(move || {
            held.get()
                .and_then(Weak::upgrade)
                .map_or_else(Vec::new, |router| router.held_keys())
        })
    };
    let sink = Arc::new(RecorderSink::new(text.clone(), Arc::new(|_| {}), keys));
    let rows = Arc::new(Rows::default());
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: Some(sink.tee(Some(rows.clone()))),
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &["zai".to_string()],
    );
    let _ = held.set(Arc::downgrade(&router));
    router
        .capture_flag()
        .store(capture, std::sync::atomic::Ordering::Relaxed);
    router.set_capture_boot(1);
    router.set_capture_sink(sink.clone());
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget(anthropic);
    std::mem::forget(zai);
    Rig {
        port,
        rows,
        text,
        _stop: stop,
        _home: home,
    }
}

fn idle() -> impl std::future::Future<Output = FakeUpstream> {
    FakeUpstream::start(|_, _| Step::answer(200, "x"))
}

async fn post(rig: &Rig, body: &str) {
    tokio::time::timeout(STEP, async {
        let mut stream = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            rig.port,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out).await;
    })
    .await
    .expect("the request finished in time");
}

async fn row(rig: &Rig, index: usize) -> Row {
    let deadline = Instant::now() + STEP;
    loop {
        if let Some(row) = rig.rows.0.lock().unwrap().get(index).cloned() {
            return row;
        }
        assert!(Instant::now() < deadline, "no history row {index}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A stored text with every part unpacked.
struct Plain {
    system: Vec<Vec<u8>>,
    tools: Vec<Vec<u8>>,
    messages: Vec<Vec<u8>>,
    answer: Vec<Vec<u8>>,
    flags: u8,
}

fn plain_of(parts: &[StoredPart]) -> Vec<Vec<u8>> {
    parts
        .iter()
        .map(|part| unpack(&part.body, part.z, part.raw_len).expect("a part unpacks"))
        .collect()
}

/// The stored text of a row's capture, once it is there.
async fn stored(rig: &Rig, row: &Row) -> Plain {
    let capture = row.capture.expect("the row has a capture id");
    let deadline = Instant::now() + STEP;
    loop {
        if let Ok(store) = TextStore::open_read(&rig.text)
            && let Ok(Some(text)) = store.get(capture)
        {
            return Plain {
                system: plain_of(&text.system),
                tools: plain_of(&text.tools),
                messages: plain_of(&text.messages),
                answer: plain_of(&text.answer),
                flags: text.flags,
            };
        }
        assert!(Instant::now() < deadline, "no text stored for {capture}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn turn(messages: Vec<Value>) -> String {
    json!({
        "model": "glm-5.3",
        "system": [{"type": "text", "text": "be brief"}],
        "tools": [{"name": "read", "input_schema": {"type": "object"}}],
        "stream": true,
        "messages": messages,
    })
    .to_string()
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

fn every_part(text: &Plain) -> Vec<&Vec<u8>> {
    [&text.system, &text.tools, &text.messages, &text.answer]
        .into_iter()
        .flatten()
        .collect()
}

fn contains(bytes: &[u8], needle: &str) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn raw_file_has(rig: &Rig, needle: &str) -> bool {
    std::fs::read_dir(rig.text.parent().expect("text folder"))
        .expect("text folder")
        .flatten()
        .any(|entry| contains(&std::fs::read(entry.path()).unwrap_or_default(), needle))
}

/// A made-up `sk-ant-` shape of repeated letters, in the three pieces the model streams it in.
const PIECES: [&str; 3] = ["sk-ant-api03-", "QQQQQQQQRRRR", "RRRRSSSSSSSS"];

fn key() -> String {
    PIECES.concat()
}

fn frame(data: &Value) -> String {
    let name = data["type"].as_str().unwrap_or("message");
    format!("event: {name}\ndata: {data}\n\n")
}

/// The frames of one streamed answer whose block 0 is `block` and whose deltas each carry one
/// piece of the key, wrapped by `delta`.
fn streamed(block: Value, delta: impl Fn(&str) -> Value) -> Vec<String> {
    let mut events = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
    ];
    events.extend(
        PIECES
            .iter()
            .map(|piece| json!({"type": "content_block_delta", "index": 0, "delta": delta(piece)})),
    );
    events.push(json!({"type": "content_block_stop", "index": 0}));
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}));
    events.push(json!({"type": "message_stop"}));
    events.iter().map(frame).collect()
}

/// Streams `frames` from the lane and returns the request's stored text.
async fn stream_through(frames: Vec<String>) -> (Rig, Plain) {
    let zai = FakeUpstream::start(move |_, _| Step::sse(frames.clone(), Duration::ZERO)).await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user("say it back")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    (r, text)
}

/// The stored answer holds `[redacted]`, and neither the key, nor any piece of it, nor two
/// pieces joined.
fn assert_blanked(r: &Rig, text: &Plain) {
    assert_eq!(text.answer.len(), 1, "one reassembled answer part");
    let answer = &text.answer[0];
    assert!(
        contains(answer, "[redacted]"),
        "{}",
        String::from_utf8_lossy(answer)
    );
    let mut fragments: Vec<String> = PIECES.iter().map(|piece| piece.to_string()).collect();
    fragments.push(PIECES[..2].concat());
    fragments.push(PIECES[1..].concat());
    fragments.push(key());
    for fragment in &fragments {
        assert!(
            every_part(text)
                .iter()
                .all(|part| !contains(part, fragment)),
            "{fragment} is stored"
        );
    }
    assert_eq!(
        text.flags & (FLAG_SSE | FLAG_REASSEMBLED | FLAG_DROPPED),
        FLAG_SSE | FLAG_REASSEMBLED
    );
    assert!(!raw_file_has(r, &key()), "the key is in the file bytes");
}

#[tokio::test]
async fn x146_a_key_split_across_three_text_deltas_is_blanked() {
    let frames = streamed(
        json!({"type": "text", "text": ""}),
        |piece| json!({"type": "text_delta", "text": piece}),
    );
    let (r, text) = stream_through(frames).await;
    assert_blanked(&r, &text);
    let answer = String::from_utf8_lossy(&text.answer[0]).into_owned();
    assert_eq!(answer, "text\n[redacted]\n\nstop: end_turn");
}

#[tokio::test]
async fn x146_a_key_split_across_a_tool_input_json_delta_is_blanked() {
    let block = json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}});
    let frames = streamed(block, |piece| {
        let partial = if piece == PIECES[0] {
            format!("{{\"token\": \"{piece}")
        } else if piece == PIECES[2] {
            format!("{piece}\"}}")
        } else {
            piece.to_string()
        };
        json!({"type": "input_json_delta", "partial_json": partial})
    });
    let (r, text) = stream_through(frames).await;
    assert_blanked(&r, &text);
    let answer = String::from_utf8_lossy(&text.answer[0]).into_owned();
    assert!(
        answer.starts_with("tool_use lookup\n{\"token\": \"[redacted]\"}"),
        "{answer}"
    );
}

#[tokio::test]
async fn x146_a_key_split_across_a_thinking_delta_is_blanked() {
    let frames = streamed(
        json!({"type": "thinking", "thinking": ""}),
        |piece| json!({"type": "thinking_delta", "thinking": piece}),
    );
    let (r, text) = stream_through(frames).await;
    assert_blanked(&r, &text);
    let answer = String::from_utf8_lossy(&text.answer[0]).into_owned();
    assert!(answer.starts_with("thinking\n[redacted]"), "{answer}");
}

#[tokio::test]
async fn x146_a_non_streamed_answer_is_stored_as_before() {
    let body = r#"{"type":"message","content":[{"type":"text","text":"plain answer"}]}"#;
    let zai = FakeUpstream::start(move |_, _| Step::answer(200, body)).await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user("hello")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert_eq!(text.answer, vec![body.as_bytes().to_vec()]);
    assert_eq!(text.flags & (FLAG_SSE | FLAG_REASSEMBLED | FLAG_DROPPED), 0);
}

#[tokio::test]
async fn x146_a_stream_with_no_parsable_frame_stores_no_raw_bytes_and_says_dropped() {
    let raw = format!("event: content_block_delta\ndata: not json {}\n\n", key());
    let (r, text) = stream_through(vec![raw]).await;
    assert!(text.answer.is_empty(), "no answer part is stored");
    assert_eq!(
        text.flags & (FLAG_SSE | FLAG_REASSEMBLED | FLAG_DROPPED),
        FLAG_SSE | FLAG_DROPPED
    );
    assert!(
        every_part(&text)
            .iter()
            .all(|part| !contains(part, "not json"))
    );
    assert!(
        !raw_file_has(&r, "not json"),
        "raw stream bytes are on disk"
    );
}
