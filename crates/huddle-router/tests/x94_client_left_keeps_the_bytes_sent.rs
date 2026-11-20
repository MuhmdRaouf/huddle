use huddle_config::{env::Env, paths::Paths};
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

async fn start(
    zai: String,
    anthropic: String,
) -> (u16, Arc<Collect>, watch::Sender<bool>, TempHome) {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai.as_str()),
        ("ZAI_API_KEY", "test-key-test-key"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: Some(rows.clone()),
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(config, &["zai".to_string()]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    (port, rows, stop, home)
}

async fn rows_after(rows: &Collect, count: usize) -> Vec<huddle_history::Row> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let got = rows.rows.lock().unwrap().clone();
        if got.len() >= count {
            return got;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "only {} rows",
            got.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn x94_a_client_that_leaves_keeps_the_bytes_already_handed_over() {
    let chunks: Vec<String> = (0..40)
        .map(|i| format!("data: {{\"n\":{i},\"pad\":\"{}\"}}\n\n", "z".repeat(200)))
        .collect();
    let zai =
        FakeUpstream::start(move |_, _| Step::sse(chunks.clone(), Duration::from_millis(100)))
            .await;
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let (port, rows, stop, _home) = start(zai.url(), anthropic.url()).await;
    std::mem::forget((zai, anthropic));

    let body = r#"{"model":"glm-5.3","messages":[]}"#;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut buf = [0u8; 4096];
        let mut seen = Vec::new();
        while !String::from_utf8_lossy(&seen).contains("\"n\":0") {
            let n = stream.read(&mut buf).await.expect("read");
            assert!(n > 0, "closed before the first chunk");
            seen.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("the first chunk arrived within 10 seconds");

    let row = rows_after(&rows, 1).await.remove(0);
    assert_eq!(row.status, 499);
    assert!(
        row.resp_bytes.is_some_and(|bytes| bytes > 0),
        "resp_bytes {:?}",
        row.resp_bytes
    );
    assert_eq!(row.req_bytes, Some(body.len() as u64));
    let _ = stop.send(true);
}
