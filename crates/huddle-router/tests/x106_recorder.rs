//! X106: with capture on, a finished request's system prompt, tools, messages and answer are in
//! `text.db`, each distinct message once. With capture off the folder is never created.

use huddle_config::{env::Env, paths::Paths};
use huddle_history::{Row, StoredPart, TextStore, text_path};
use huddle_router::{
    capture::{
        CaptureMsg, CaptureSink,
        recorder::{Limits, RecorderSink},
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
use hyper::{Uri, body::Bytes};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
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
    sink: Arc<RecorderSink>,
    text: PathBuf,
    state: PathBuf,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(capture: bool, limits: Limits, anthropic: FakeUpstream, zai: FakeUpstream) -> Rig {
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
    let state = paths.state_dir.clone();
    let sink = Arc::new(RecorderSink::with_limits(
        text.clone(),
        Arc::new(|_| {}),
        limits,
    ));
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
        sink,
        text,
        state,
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
    at_ms: u64,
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
                at_ms: text.at_ms,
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

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("a JSON element")
}

fn turn(messages: Vec<Value>) -> String {
    json!({
        "model": "glm-5.3",
        "system": [{"type": "text", "text": "be brief"}],
        "tools": [{"name": "read", "input_schema": {"type": "object"}}],
        "messages": messages,
    })
    .to_string()
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

#[tokio::test]
async fn x106_a_request_and_its_answer_land_in_text_db() {
    let zai =
        FakeUpstream::start(|_, _| Step::answer(200, r#"{"type":"message","content":[]}"#)).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    post(&r, &turn(vec![user("hello"), user("again")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert_eq!(text.system.len(), 1);
    assert_eq!(json_of(&text.system[0])["text"], "be brief");
    assert_eq!(text.tools.len(), 1);
    assert_eq!(json_of(&text.tools[0])["name"], "read");
    assert_eq!(text.messages.len(), 2);
    assert_eq!(json_of(&text.messages[1]), user("again"));
    assert_eq!(
        text.answer,
        vec![br#"{"type":"message","content":[]}"#.to_vec()]
    );
    assert_eq!(text.flags, 0);
    assert_eq!(text.at_ms, row.at_ms, "the text carries its row's own time");
}

#[tokio::test]
async fn x106_a_message_in_the_next_turn_is_stored_once() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    let first = user("the first message");
    post(&r, &turn(vec![first.clone()])).await;
    let one = row(&r, 0).await;
    stored(&r, &one).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    // The next turn resends the first message with a cache mark on it and adds one.
    let mut marked = first.clone();
    marked["content"][0]["cache_control"] = json!({"type": "ephemeral"});
    post(&r, &turn(vec![marked, user("the second message")])).await;
    let two = row(&r, 1).await;
    let second = stored(&r, &two).await;
    assert_eq!(
        json_of(&second.messages[0]),
        first,
        "the mark is not stored"
    );
    // Dropping the first text leaves its system, tools and first message in use by the second:
    // only its own answer part goes, so the shared parts were stored once.
    let mut store = TextStore::open(&r.text).expect("open");
    let report = store
        .prune(i64::try_from(two.at_ms).expect("ms"), u64::MAX)
        .expect("prune");
    assert_eq!(
        (report.texts, report.parts),
        (1, 0),
        "answers are identical here: one part"
    );
}

#[tokio::test]
async fn x106_a_non_json_body_is_stored_raw_with_its_flag() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), anthropic, idle().await).await;
    post(&r, "this is not json").await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert_eq!(text.flags & 8, 8);
    assert_eq!(text.messages, vec![b"this is not json".to_vec()]);
    assert!(text.system.is_empty() && text.tools.is_empty());
}

#[tokio::test]
async fn x106_a_dropped_capture_says_so_and_keeps_what_arrived() {
    // The budget fits the request and not the answer, so the capture is dropped at the answer.
    let body = turn(vec![user("hello")]);
    let answer = "a".repeat(4096);
    let zai = FakeUpstream::start(move |_, _| Step::answer(200, answer.clone())).await;
    let limits = Limits {
        budget: body.len() as u64 + 100,
        ..Limits::default()
    };
    let r = rig(true, limits, idle().await, zai).await;
    post(&r, &body).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert_eq!(text.flags & 1, 1, "the record says it is incomplete");
    assert_eq!(json_of(&text.messages[0]), user("hello"));
    assert!(text.answer.is_empty());
}

#[tokio::test]
async fn x106_the_budget_is_released_after_each_text() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    for _ in 0..3 {
        post(&r, &turn(vec![user("hello")])).await;
    }
    let last = row(&r, 2).await;
    stored(&r, &last).await;
    let deadline = Instant::now() + STEP;
    while r.sink.budget().used() != 0 {
        assert!(
            Instant::now() < deadline,
            "the budget holds {}",
            r.sink.budget().used()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn x106_off_never_creates_the_text_folder() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(false, Limits::default(), idle().await, zai).await;
    post(&r, &turn(vec![user("hello")])).await;
    row(&r, 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !r.state.join("text").exists(),
        "capture off created the text folder"
    );
}

#[tokio::test]
async fn x106_a_pending_capture_with_no_end_is_cleaned_up() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let limits = Limits {
        end_wait: Duration::from_millis(200),
        row_wait: Duration::from_millis(200),
        ..Limits::default()
    };
    let r = rig(false, limits, idle().await, zai).await;
    // A request that never gets an answer: its bytes come back and no text is stored for it.
    assert!(r.sink.budget().take(11));
    r.sink.send(CaptureMsg::Request {
        capture: 5,
        data: Bytes::from_static(b"hello world"),
    });
    // The same, with its history row in: the record is closed as incomplete.
    assert!(r.sink.budget().take(2));
    r.sink.send(CaptureMsg::Request {
        capture: 6,
        data: Bytes::from_static(b"{}"),
    });
    r.sink.tee(None).finished(Row {
        at_ms: 1_000,
        capture: Some(6),
        ..Row::default()
    });
    let deadline = Instant::now() + STEP;
    while r.sink.budget().used() != 0 {
        assert!(Instant::now() < deadline, "the bytes were never released");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let store = TextStore::open_read(&r.text).expect("open");
    assert!(store.get(5).expect("get").is_none(), "no row, no text");
    let closed = store
        .get(6)
        .expect("get")
        .expect("the row's capture is stored");
    assert_eq!(closed.flags & 1, 1);
    assert_eq!(closed.at_ms, 1_000);
}

#[tokio::test]
async fn x106_a_lane_error_that_is_not_captured_leaves_no_key_in_text_db() {
    let mut big = format!("bad key {KEY} in request ");
    big.extend((0..200_000u32).map(|n| char::from(b'a' + (n % 26) as u8)));
    let zai = FakeUpstream::start(move |_, _| Step::answer(500, big.clone())).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    post(&r, &turn(vec![user("hello")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    let all: Vec<&Vec<u8>> = [&text.system, &text.tools, &text.messages, &text.answer]
        .into_iter()
        .flatten()
        .collect();
    assert!(
        all.iter()
            .all(|part| !part.windows(KEY.len()).any(|w| w == KEY.as_bytes())),
        "the key reached text.db"
    );
    assert!(text.answer.is_empty());
    assert_eq!(text.flags & 1, 1);
}

/// A message of `len` bytes of code and prose that differs from every other `n`.
fn bulky(n: usize, len: usize) -> Value {
    let unit = format!(
        "fn handler_{n}(request: &Request) -> Result<Answer, Error> {{ let body = request.body()?; \
         log::info!(\"handled request {n} with {{}} bytes\", body.len()); Ok(Answer::new(body)) }}\n\
         The reviewer asked why handler {n} copies the body before it answers, and the author \
         explained that the router needs the bytes after the lane has taken them.\n"
    );
    let text: String = unit.chars().cycle().take(len).collect();
    user(&text)
}

#[tokio::test]
async fn x115_the_same_text_in_two_turns_is_still_one_part() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    let long = bulky(1, 5000);
    post(&r, &turn(vec![long.clone()])).await;
    let one = row(&r, 0).await;
    stored(&r, &one).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    post(&r, &turn(vec![long.clone(), user("and one more")])).await;
    let two = row(&r, 1).await;
    let second = stored(&r, &two).await;
    assert_eq!(json_of(&second.messages[0]), long);
    let mut store = TextStore::open(&r.text).expect("open");
    let report = store
        .prune(i64::try_from(two.at_ms).expect("ms"), u64::MAX)
        .expect("prune");
    assert_eq!(
        (report.texts, report.parts),
        (1, 0),
        "the packed message, system, tools and answer are shared: nothing else to drop"
    );
}

#[tokio::test]
async fn x115_a_700_kb_conversation_stores_in_under_half_its_size() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    let messages: Vec<Value> = (0..70).map(|n| bulky(n, 10_000)).collect();
    post(&r, &turn(messages)).await;
    let row = row(&r, 0).await;
    stored(&r, &row).await;
    let store = TextStore::open_read(&r.text).expect("open");
    let text = store
        .get(row.capture.expect("capture id"))
        .expect("get")
        .expect("text");
    let parts: Vec<&StoredPart> = [&text.system, &text.tools, &text.messages, &text.answer]
        .into_iter()
        .flatten()
        .collect();
    let plain: u64 = parts.iter().map(|part| part.raw_len).sum();
    let kept: u64 = parts.iter().map(|part| part.body.len() as u64).sum();
    assert!(plain >= 700_000, "plain text is {plain} bytes");
    assert!(kept * 2 < plain, "{kept} stored bytes for {plain} plain");
}

#[tokio::test]
async fn x114_the_recorder_reopens_a_removed_file() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let r = rig(true, Limits::default(), idle().await, zai).await;
    post(&r, &turn(vec![user("before the forget")])).await;
    let first = row(&r, 0).await;
    stored(&r, &first).await;
    TextStore::forget(&r.state).expect("forget");
    assert!(!r.text.exists(), "forget removed the file");
    post(&r, &turn(vec![user("after the forget")])).await;
    let second = row(&r, 1).await;
    let text = stored(&r, &second).await;
    assert_eq!(json_of(&text.messages[0]), user("after the forget"));
    let store = TextStore::open_read(&r.text).expect("open");
    let capture = first.capture.expect("capture id");
    assert!(
        store.get(capture).expect("get").is_none(),
        "the forgotten text did not come back"
    );
}

#[tokio::test]
async fn x212_a_forget_between_start_and_finish_stores_nothing() {
    let r = rig(true, Limits::default(), idle().await, idle().await).await;
    tokio::time::timeout(
        STEP,
        r.sink.forget(1).expect("a forget starts the recorder"),
    )
    .await
    .expect("answered in time")
    .expect("answered");
    let send_request = |capture: u64| {
        let body = turn(vec![user("hello")]);
        assert!(r.sink.budget().take(body.len() as u64));
        r.sink.send(CaptureMsg::Request {
            capture,
            data: Bytes::from(body),
        });
    };
    let finish = |capture: u64| {
        r.sink.send(CaptureMsg::End {
            capture,
            bytes: 0,
            sse: false,
            status: 200,
        });
        r.sink.tee(None).finished(Row {
            capture: Some(capture),
            at_ms: 1,
            ..Row::default()
        });
    };
    let row_of = |capture: u64| Row {
        capture: Some(capture),
        at_ms: 1,
        ..Row::default()
    };
    send_request(7);
    let done = r.sink.forget(8).expect("a started recorder answers");
    tokio::time::timeout(STEP, done)
        .await
        .expect("answered in time")
        .expect("answered");
    TextStore::forget(&r.state).expect("forget");
    finish(7);
    send_request(9);
    finish(9);
    stored(&r, &row_of(9)).await;
    let store = TextStore::open_read(&r.text).expect("open");
    assert!(
        store.get(7).expect("get").is_none(),
        "7 was in flight at the forget"
    );
    assert_eq!(r.sink.budget().used(), 0);
}

#[tokio::test]
async fn x212_a_forget_before_the_recorder_starts_covers_an_older_id() {
    let r = rig(true, Limits::default(), idle().await, idle().await).await;
    let done = r.sink.forget(5).expect("a forget starts the recorder");
    tokio::time::timeout(STEP, done)
        .await
        .expect("answered in time")
        .expect("answered");
    for capture in [3, 6] {
        let body = turn(vec![user("hello")]);
        assert!(r.sink.budget().take(body.len() as u64));
        r.sink.send(CaptureMsg::Request {
            capture,
            data: Bytes::from(body),
        });
        r.sink.send(CaptureMsg::End {
            capture,
            bytes: 0,
            sse: false,
            status: 200,
        });
        r.sink.tee(None).finished(Row {
            capture: Some(capture),
            at_ms: 1,
            ..Row::default()
        });
    }
    stored(
        &r,
        &Row {
            capture: Some(6),
            at_ms: 1,
            ..Row::default()
        },
    )
    .await;
    let store = TextStore::open_read(&r.text).expect("open");
    assert!(
        store.get(3).expect("get").is_none(),
        "3 took its id before the forget"
    );
    assert_eq!(r.sink.budget().used(), 0);
}

#[tokio::test]
async fn s59_an_answer_that_streams_past_end_wait_is_still_stored() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let limits = Limits {
        end_wait: Duration::from_millis(400),
        ..Limits::default()
    };
    let r = rig(false, limits, idle().await, zai).await;
    let request = turn(vec![user("think long")]);
    assert!(r.sink.budget().take(request.len() as u64));
    r.sink.send(CaptureMsg::Request {
        capture: 7,
        data: Bytes::from(request),
    });
    // The answer keeps streaming for three times `end_wait`, never pausing longer than a
    // quarter of it: a live stream, not a stalled one.
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(r.sink.budget().take(1));
        r.sink.send(CaptureMsg::Answer {
            capture: 7,
            data: Bytes::from_static(b"x"),
            encoded: false,
        });
    }
    r.sink.send(CaptureMsg::End {
        capture: 7,
        bytes: 12,
        sse: false,
        status: 200,
    });
    r.sink.tee(None).finished(Row {
        at_ms: 2_000,
        capture: Some(7),
        ..Row::default()
    });
    let deadline = Instant::now() + STEP;
    let text = loop {
        if let Ok(store) = TextStore::open_read(&r.text)
            && let Some(text) = store.get(7).expect("get")
        {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the long answer's text was never stored"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(text.flags & 1, 0, "stored whole, not cut at end_wait");
    assert_eq!(text.at_ms, 2_000);
}
