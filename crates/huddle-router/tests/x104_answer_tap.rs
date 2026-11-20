//! X104: with capture on, every answer's bytes reach the capture sink as `Answer` messages,
//! error answers, held prefixes and judged errors included, then one `End`. A cut or a client
//! that left still ends the capture. With capture off nothing is sent.

use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    capture::{CaptureMsg, CaptureSink, TOTAL_BYTES, budget::Budget},
    dispatch::{Router, RouterConfig},
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

const STEP: Duration = Duration::from_secs(10);
const KEY: &str = "test-key-test-key-1234";

/// Keeps every message and hands request bytes back to the budget the way a recorder does.
struct Collect {
    budget: Budget,
    msgs: Mutex<Vec<CaptureMsg>>,
    calls: AtomicUsize,
}

impl Collect {
    fn new() -> Arc<Collect> {
        Arc::new(Collect {
            budget: Budget::new(TOTAL_BYTES),
            msgs: Mutex::default(),
            calls: AtomicUsize::new(0),
        })
    }

    /// The answer bytes of every capture, in order, with each message's `encoded` flag.
    fn answer(&self) -> (Vec<u8>, Vec<bool>) {
        let mut out = Vec::new();
        let mut flags = Vec::new();
        for msg in self.msgs.lock().unwrap().iter() {
            if let CaptureMsg::Answer { data, encoded, .. } = msg {
                out.extend_from_slice(data);
                flags.push(*encoded);
            }
        }
        (out, flags)
    }

    /// Every `End` as (bytes, sse, status).
    fn ends(&self) -> Vec<(u64, bool, u16)> {
        self.msgs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|msg| match msg {
                CaptureMsg::End {
                    bytes, sse, status, ..
                } => Some((*bytes, *sse, *status)),
                _ => None,
            })
            .collect()
    }

    /// True when `End` is the last message of its capture.
    fn end_is_last(&self) -> bool {
        let msgs = self.msgs.lock().unwrap();
        let Some(at) = msgs
            .iter()
            .position(|msg| matches!(msg, CaptureMsg::End { .. }))
        else {
            return false;
        };
        msgs[at + 1..]
            .iter()
            .all(|msg| !matches!(msg, CaptureMsg::Answer { .. }))
    }

    fn holds(&self, needle: &[u8]) -> bool {
        self.msgs.lock().unwrap().iter().any(|msg| match msg {
            CaptureMsg::Request { data, .. } | CaptureMsg::Answer { data, .. } => {
                data.windows(needle.len()).any(|window| window == needle)
            }
            _ => false,
        })
    }
}

impl CaptureSink for Collect {
    fn budget(&self) -> &Budget {
        &self.budget
    }

    fn send(&self, msg: CaptureMsg) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let CaptureMsg::Request { data, .. } | CaptureMsg::Answer { data, .. } = &msg {
            self.budget.release(data.len() as u64);
        }
        self.msgs.lock().unwrap().push(msg);
    }
}

struct Rig {
    port: u16,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(
    capture: bool,
    sink: &Arc<Collect>,
    anthropic: FakeUpstream,
    zai: FakeUpstream,
) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", KEY),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: None,
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &["zai".to_string()],
    );
    router.capture_flag().store(capture, Ordering::Relaxed);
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
        _stop: stop,
        _home: home,
    }
}

fn idle_upstream() -> impl std::future::Future<Output = FakeUpstream> {
    FakeUpstream::start(|_, _| Step::answer(200, "x"))
}

/// Sends one model request to the router's plain port and reads the answer to its end.
async fn post(rig: &Rig, model: &str) -> Vec<u8> {
    post_with(rig, model, "").await
}

/// `post` with `extra` request header lines, each ending in `\r\n`.
async fn post_with(rig: &Rig, model: &str, extra: &str) -> Vec<u8> {
    let body = format!(r#"{{"model":"{model}","messages":[]}}"#);
    tokio::time::timeout(STEP, async {
        let mut stream = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
            rig.port,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out).await;
        out
    })
    .await
    .expect("the request finished in time")
}

/// Waits until the sink has an `End`.
async fn ended(sink: &Collect) {
    let deadline = Instant::now() + STEP;
    while sink.ends().is_empty() {
        assert!(Instant::now() < deadline, "no End reached the sink");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn x104_a_streamed_answer_reaches_the_sink_whole_then_end() {
    let chunks: Vec<String> = (0..5)
        .map(|n| format!("event: ping\ndata: {{\"n\":{n}}}\n\n"))
        .collect();
    let whole = chunks.concat();
    let sent = chunks.clone();
    let anthropic =
        FakeUpstream::start(move |_, _| Step::sse(sent.clone(), Duration::from_millis(15))).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post(&rig, "claude-haiku-5-5").await;
    ended(&sink).await;
    let (bytes, flags) = sink.answer();
    assert_eq!(bytes, whole.as_bytes());
    assert!(flags.iter().all(|encoded| !encoded));
    assert_eq!(sink.ends(), vec![(whole.len() as u64, true, 200)]);
    assert!(sink.end_is_last());
}

#[tokio::test]
async fn x104_a_gzip_answer_is_sent_with_encoded_true() {
    let packed: Vec<u8> = (0u8..=255).cycle().take(3000).collect();
    let body = packed.clone();
    let anthropic = FakeUpstream::start(move |_, _| {
        Step::raw(
            200,
            vec![("content-encoding".to_string(), "gzip".to_string())],
            body.clone(),
        )
    })
    .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post(&rig, "claude-haiku-5-5").await;
    ended(&sink).await;
    let (bytes, flags) = sink.answer();
    assert_eq!(bytes, packed);
    assert!(!flags.is_empty() && flags.iter().all(|encoded| *encoded));
    assert_eq!(sink.ends(), vec![(packed.len() as u64, false, 200)]);
}

async fn encoded_answer_is_flagged(headers: Vec<(String, String)>) {
    let anthropic = FakeUpstream::start(move |_, _| {
        Step::raw(200, headers.clone(), b"sk-test-MARKER".to_vec())
    })
    .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post(&rig, "claude-haiku-5-5").await;
    ended(&sink).await;
    let (_, flags) = sink.answer();
    assert!(!flags.is_empty() && flags.iter().all(|encoded| *encoded));
}

#[tokio::test]
async fn x165_a_non_ascii_encoding_value_stores_no_body() {
    encoded_answer_is_flagged(vec![("content-encoding".into(), "gzip\u{e9}".into())]).await;
}

#[tokio::test]
async fn x165_a_second_encoding_header_after_identity_stores_no_body() {
    encoded_answer_is_flagged(vec![
        ("content-encoding".into(), "identity".into()),
        ("content-encoding".into(), "gzip".into()),
    ])
    .await;
}

#[tokio::test]
async fn x165_an_encoded_request_stores_no_body_and_is_marked_lost() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post_with(&rig, "claude-haiku-5-5", "Content-Encoding: gzip\r\n").await;
    ended(&sink).await;
    let msgs = sink.msgs.lock().unwrap();
    assert!(
        msgs.iter()
            .any(|msg| matches!(msg, CaptureMsg::Dropped { .. })),
        "the capture is marked lost"
    );
    assert!(
        msgs.iter()
            .all(|msg| !matches!(msg, CaptureMsg::Request { .. })),
        "no request byte reaches the sink"
    );
}

#[tokio::test]
async fn x191_an_encoded_request_on_a_lane_stores_no_body_and_is_marked_lost() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, idle_upstream().await, zai).await;
    post_with(&rig, "glm-5.3", "Content-Encoding: gzip\r\n").await;
    ended(&sink).await;
    let msgs = sink.msgs.lock().unwrap();
    assert!(
        msgs.iter()
            .any(|msg| matches!(msg, CaptureMsg::Dropped { .. })),
        "the capture is marked lost"
    );
    assert!(
        msgs.iter()
            .all(|msg| !matches!(msg, CaptureMsg::Request { .. })),
        "no request byte reaches the sink"
    );
}

#[tokio::test]
async fn x104_an_error_answer_is_sent() {
    let text = r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#;
    let anthropic = FakeUpstream::start(move |_, _| Step::answer(529, text)).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post(&rig, "claude-haiku-5-5").await;
    ended(&sink).await;
    assert_eq!(sink.answer().0, text.as_bytes());
    assert_eq!(sink.ends(), vec![(text.len() as u64, false, 529)]);
}

#[tokio::test]
async fn x104_an_oversize_lane_error_is_not_captured() {
    // An error answer past the inspect limit leaves without the key blanking, so none of its
    // bytes, the held prefix included, may reach the sink.
    let mut big = format!("bad key {KEY} in request ");
    big.extend((0..200_000u32).map(|n| char::from(b'a' + (n % 26) as u8)));
    let body = big.clone();
    let zai = FakeUpstream::start(move |_, _| Step::answer(500, body.clone())).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, idle_upstream().await, zai).await;
    let out = post(&rig, "glm-5.3").await;
    assert!(
        out.windows(big.len()).any(|w| w == big.as_bytes()),
        "the client got the answer unchanged"
    );
    ended(&sink).await;
    assert!(sink.answer().0.is_empty(), "no Answer bytes");
    assert!(!sink.holds(KEY.as_bytes()), "the key reached the sink");
    let kinds: Vec<&str> = sink
        .msgs
        .lock()
        .unwrap()
        .iter()
        .map(|msg| match msg {
            CaptureMsg::Request { .. } => "request",
            CaptureMsg::Answer { .. } => "answer",
            CaptureMsg::Dropped { .. } => "dropped",
            CaptureMsg::End { .. } => "end",
        })
        .filter(|kind| *kind != "request")
        .collect();
    assert_eq!(kinds, vec!["dropped", "end"]);
    assert_eq!(sink.ends(), vec![(big.len() as u64, false, 500)]);
}

#[tokio::test]
async fn x104_a_compressed_lane_error_is_not_captured() {
    // A compressed lane error is never judged, so it is withheld the same way.
    let zai = FakeUpstream::start(move |_, _| {
        Step::raw(
            500,
            vec![("content-encoding".to_string(), "gzip".to_string())],
            KEY.as_bytes().to_vec(),
        )
    })
    .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, idle_upstream().await, zai).await;
    post(&rig, "glm-5.3").await;
    ended(&sink).await;
    assert!(sink.answer().0.is_empty());
    assert!(!sink.holds(KEY.as_bytes()));
}

#[tokio::test]
async fn x104_a_judged_lane_error_is_sent_with_the_key_blanked() {
    let zai =
        FakeUpstream::start(move |_, _| Step::answer(500, format!("bad key {KEY} in request")))
            .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, idle_upstream().await, zai).await;
    post(&rig, "glm-5.3").await;
    ended(&sink).await;
    assert!(!sink.holds(KEY.as_bytes()), "the key reached the sink");
    let (bytes, _) = sink.answer();
    assert_eq!(bytes, b"bad key [key redacted] in request");
    assert_eq!(sink.ends(), vec![(bytes.len() as u64, false, 500)]);
}

#[tokio::test]
async fn x104_a_judged_lane_error_that_passes_is_sent() {
    let zai = FakeUpstream::start(move |_, _| Step::answer(500, "upstream exploded")).await;
    let sink = Collect::new();
    let rig = rig(true, &sink, idle_upstream().await, zai).await;
    post(&rig, "glm-5.3").await;
    ended(&sink).await;
    assert_eq!(sink.answer().0, b"upstream exploded");
    assert_eq!(sink.ends(), vec![(17, false, 500)]);
}

#[tokio::test]
async fn x104_a_client_that_leaves_still_ends_the_capture() {
    let chunks: Vec<String> = (0..40)
        .map(|n| format!("event: ping\ndata: {{\"n\":{n}}}\n\n"))
        .collect();
    let anthropic =
        FakeUpstream::start(move |_, _| Step::sse(chunks.clone(), Duration::from_millis(100)))
            .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    let mut stream = tokio::time::timeout(STEP, TcpStream::connect(("127.0.0.1", rig.port)))
        .await
        .expect("connected in time")
        .expect("connect");
    let body = r#"{"model":"claude-haiku-5-5","messages":[]}"#;
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n{body}",
        rig.port,
        body.len()
    );
    tokio::time::timeout(STEP, stream.write_all(head.as_bytes()))
        .await
        .expect("written in time")
        .expect("write");
    let mut got = vec![0u8; 512];
    let count = tokio::time::timeout(STEP, stream.read(&mut got))
        .await
        .expect("an answer head")
        .expect("read");
    assert!(count > 0);
    drop(stream);
    ended(&sink).await;
    let ends = sink.ends();
    assert_eq!(ends.len(), 1);
    assert!(ends[0].1, "an event stream");
    assert!(sink.end_is_last());
}

#[tokio::test]
async fn x150_a_cut_upstream_still_ends_the_capture() {
    let chunks: Vec<String> = (0..3)
        .map(|n| format!("event: ping\ndata: {{\"n\":{n}}}\n\n"))
        .collect();
    let anthropic = FakeUpstream::start(move |_, _| {
        Step::sse_then_cut(chunks.clone(), Duration::from_millis(15))
    })
    .await;
    let sink = Collect::new();
    let rig = rig(true, &sink, anthropic, idle_upstream().await).await;
    post(&rig, "claude-haiku-5-5").await;
    ended(&sink).await;
    assert_eq!(sink.ends().len(), 1);
    assert!(sink.end_is_last());
}

#[tokio::test]
async fn x104_off_adds_nothing() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let zai = FakeUpstream::start(|_, _| Step::answer(500, "bad")).await;
    let sink = Collect::new();
    let rig = rig(false, &sink, anthropic, zai).await;
    post(&rig, "claude-haiku-5-5").await;
    post(&rig, "glm-5.3").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sink.calls.load(Ordering::SeqCst), 0);
    assert_eq!(sink.budget.used(), 0);
}
