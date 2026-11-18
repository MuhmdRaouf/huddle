use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Recorded, Step},
    ports::free_port,
    temp_home::TempHome,
};
use hyper::Uri;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

const BODY: &str = r#"{"model":"claude-haiku-5-5","messages":[]}"#;
const GZIP_BYTES: [u8; 5] = [0x1f, 0x8b, 0x00, 0x42, 0x42];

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
    rows: Arc<Collect>,
    anthropic: FakeUpstream,
    port: u16,
    stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(anthropic: FakeUpstream) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let port = free_port();
    let rows = Arc::new(Collect::default());
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        dashboard: huddle_router::dashboard::DashboardInputs::default(),
        mcp: None,
    };
    let router = Router::new(config, &[]);
    let listener = bind(port).await.expect("bind");
    let (stop, rx) = watch::channel(false);
    let handler = router.handler();
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        rows,
        anthropic,
        port,
        stop,
        _home: home,
    }
}

/// Posts a message with the extra request headers and returns the raw answer.
async fn post(port: u16, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let extra: String = extra.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
        BODY.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out))
        .await
        .expect("timely")
        .expect("read");
    out
}

async fn rows(rig: &Rig) -> Vec<huddle_history::Row> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let rows = rig.rows.rows.lock().unwrap().clone();
        if !rows.is_empty() {
            return rows;
        }
        assert!(std::time::Instant::now() < deadline, "no row");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn encodings(seen: &Recorded) -> Vec<&str> {
    seen.headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("accept-encoding"))
        .map(|(_, v)| v.as_str())
        .collect()
}

#[tokio::test]
async fn x105_the_upstream_sees_identity_whatever_the_client_offered() {
    let r = rig(FakeUpstream::start(|_, _| Step::answer(200, "ok")).await).await;
    post(r.port, &[("accept-encoding", "br, gzip")]).await;
    post(r.port, &[]).await;
    post(r.port, &[("accept-encoding", "identity")]).await;
    let seen = r.anthropic.requests();
    assert_eq!(seen.len(), 3);
    for one in &seen {
        assert_eq!(encodings(one), vec!["identity"], "{:?}", one.headers);
    }
    let _ = r.stop.send(true);
}

#[tokio::test]
async fn x105_a_non_streamed_answer_yields_token_counts() {
    let json = r#"{"id":"msg_1","type":"message","usage":{"input_tokens":21,"output_tokens":34}}"#;
    let r = rig(FakeUpstream::start(move |_, _| {
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            json,
        )
    })
    .await)
    .await;
    let answer = post(r.port, &[("accept-encoding", "br, gzip")]).await;
    assert!(String::from_utf8_lossy(&answer).contains("msg_1"));
    let row = &rows(&r).await[0];
    assert_eq!(row.lane, "anthropic");
    assert_eq!(row.tokens_in, Some(21));
    assert_eq!(row.tokens_out, Some(34));
    let _ = r.stop.send(true);
}

#[tokio::test]
async fn x105_a_streamed_answer_still_yields_token_counts() {
    let sse = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":78}}\n\n";
    let r = rig(FakeUpstream::start(move |_, _| {
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "text/event-stream".to_string())],
            sse,
        )
    })
    .await)
    .await;
    post(r.port, &[("accept-encoding", "br, gzip")]).await;
    let row = &rows(&r).await[0];
    assert_eq!(row.tokens_in, Some(12));
    assert_eq!(row.tokens_out, Some(78));
    let _ = r.stop.send(true);
}

#[tokio::test]
async fn x105_an_answer_that_arrives_compressed_anyway_passes_untouched() {
    let r = rig(FakeUpstream::start(|_, _| {
        Step::raw(
            200,
            vec![
                ("content-encoding".into(), "gzip".into()),
                ("request-id".into(), "req_1".into()),
            ],
            GZIP_BYTES.to_vec(),
        )
    })
    .await)
    .await;
    let out = post(r.port, &[("accept-encoding", "br, gzip")]).await;
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("head end")
        + 4;
    let head = String::from_utf8_lossy(&out[..split]).to_lowercase();
    assert!(head.contains("content-encoding: gzip"), "{head}");
    assert!(head.contains("request-id: req_1"), "{head}");
    assert_eq!(&out[split..], &GZIP_BYTES, "bytes pass untouched");
    let _ = r.stop.send(true);
}
