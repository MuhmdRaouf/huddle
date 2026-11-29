//! X108: text stored in `text.db` holds neither a key the router holds nor a known secret shape.

use huddle_config::{env::Env, paths::Paths};
use huddle_history::{Row, StoredPart, TextStore, text_path};
use huddle_router::{
    capture::{
        recorder::RecorderSink,
        zip::{pack, unpack},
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

/// Whether a file in the text folder holds `needle` in its stored bytes. A packed part hides its
/// text from this scan, so it is a second check only: `every_part` over the unpacked parts is the
/// one that proves a key was blanked.
fn raw_file_has(rig: &Rig, needle: &str) -> bool {
    std::fs::read_dir(rig.text.parent().expect("text folder"))
        .expect("text folder")
        .flatten()
        .any(|entry| contains(&std::fs::read(entry.path()).unwrap_or_default(), needle))
}

#[tokio::test]
async fn x108_a_pasted_key_never_reaches_text_db() {
    let pasted = format!("ghp_{}", "a".repeat(30));
    let zai = FakeUpstream::start(|_, _| Step::answer(200, r#"{"type":"message"}"#)).await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user(&format!("my token is {pasted} ok"))])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert!(
        every_part(&text)
            .iter()
            .all(|part| !contains(part, &pasted))
    );
    assert!(contains(&text.messages[0], "[redacted]"));
    assert!(!raw_file_has(&r, &pasted), "the key is in the stored bytes");
}

#[tokio::test]
async fn x108_the_lane_key_in_a_prompt_is_redacted() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, r#"{"type":"message"}"#)).await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user(&format!("the key is {KEY}"))])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert!(every_part(&text).iter().all(|part| !contains(part, KEY)));
    assert!(contains(&text.messages[0], "[redacted]"));
    assert!(!raw_file_has(&r, KEY), "the key is in the stored bytes");
}

#[tokio::test]
async fn x108_a_provider_error_that_quotes_the_key_is_stored_blanked() {
    let zai =
        FakeUpstream::start(|_, _| Step::answer(500, format!("bad key {KEY} in request"))).await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user("hello")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert!(!text.answer.is_empty(), "the error answer is stored");
    assert!(every_part(&text).iter().all(|part| !contains(part, KEY)));
    assert!(!raw_file_has(&r, KEY), "the key is in the stored bytes");
}

#[tokio::test]
async fn x150_a_held_key_in_a_recorder_only_answer_is_blanked() {
    let zai = FakeUpstream::start(|_, _| {
        Step::answer(
            200,
            format!(r#"{{"type":"message","text":"the key is {KEY}"}}"#),
        )
    })
    .await;
    let r = rig(true, idle().await, zai).await;
    post(&r, &turn(vec![user("hello")])).await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert!(!text.answer.is_empty(), "the answer is stored");
    assert!(every_part(&text).iter().all(|part| !contains(part, KEY)));
    assert!(contains(&text.answer[0], "[redacted]"));
    assert!(!raw_file_has(&r, KEY), "the key is in the stored bytes");
}

#[test]
fn x208_the_unpacked_scan_finds_a_key_the_packed_bytes_hide() {
    let key = format!("ghp_{}", "a".repeat(30));
    let prose = "a line of ordinary prose that compresses well. ".repeat(20);
    let plain = format!("{prose}{key}{prose}").into_bytes();
    let (body, z) = pack(&plain);
    assert!(z, "the part is packed");
    assert!(
        !contains(&body, &key),
        "the packed bytes hide the key from a plain-bytes scan"
    );
    let text = Plain {
        system: vec![],
        tools: vec![],
        messages: plain_of(&[StoredPart {
            body,
            z,
            raw_len: plain.len() as u64,
        }]),
        answer: vec![],
    };
    assert!(
        every_part(&text).iter().any(|part| contains(part, &key)),
        "the unpacked scan finds the key"
    );
}

#[tokio::test]
async fn x211_a_url_password_is_blanked_in_stored_text() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, r#"{"type":"message"}"#)).await;
    let r = rig(true, idle().await, zai).await;
    post(
        &r,
        &turn(vec![user(
            "clone https://bob:hunter2pw@example.test/repo now",
        )]),
    )
    .await;
    let row = row(&r, 0).await;
    let text = stored(&r, &row).await;
    assert!(
        every_part(&text)
            .iter()
            .all(|part| !contains(part, "hunter2pw"))
    );
    assert!(contains(
        &text.messages[0],
        "https://bob:[redacted]@example.test/repo"
    ));
}
