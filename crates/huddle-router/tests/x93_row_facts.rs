use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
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

async fn post(port: u16, body: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.expect("read");
    })
    .await
    .expect("the router answered within 5 seconds");
}

#[tokio::test]
async fn x93_a_streamed_and_a_whole_answer_store_stream_and_router_us() {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let sse = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\n";
    let streamed = FakeUpstream::start(move |_, _| {
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "text/event-stream".to_string())],
            sse,
        )
    })
    .await;
    let whole = FakeUpstream::start(|_, _| {
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            "{\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}",
        )
    })
    .await;
    let anthropic = FakeUpstream::start(move |_, _| {
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "text/event-stream".to_string())],
            sse,
        )
    })
    .await;
    let closed_url = format!("http://127.0.0.1:{}", free_port());
    let streamed_url = streamed.url();
    let whole_url = whole.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", streamed_url.as_str()),
        ("ZAI_API_KEY", "test-key-test-key"),
        ("KIMI_ROUTER_URL", whole_url.as_str()),
        ("KIMI_API_KEY", "test-key-test-key"),
        ("DEEPSEEK_ROUTER_URL", closed_url.as_str()),
        ("DEEPSEEK_API_KEY", "test-key-test-key"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(
        config,
        &[
            "zai".to_string(),
            "kimi".to_string(),
            "deepseek".to_string(),
        ],
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget((anthropic, streamed, whole));

    post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    post(port, r#"{"model":"kimi-k2","messages":[]}"#).await;
    post(port, r#"{"model":"claude-opus-5-5","messages":[]}"#).await;
    post(port, r#"{"model":"deepseek-chat","messages":[]}"#).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let got = loop {
        let got = rows.rows.lock().unwrap().clone();
        if got.len() >= 4 {
            break got;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "only {} rows",
            got.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let by = |lane: &str| got.iter().find(|r| r.lane == lane).expect("row").clone();
    let (z, k, a, d) = (by("zai"), by("kimi"), by("anthropic"), by("deepseek"));
    assert_eq!(z.stream, Some(true));
    assert_eq!(k.stream, Some(false));
    assert_eq!(a.stream, Some(true));
    assert_eq!(d.stream, None, "no answer head arrived");
    assert!(z.router_us.is_some() && k.router_us.is_some());
    let _ = stop.send(true);
}
