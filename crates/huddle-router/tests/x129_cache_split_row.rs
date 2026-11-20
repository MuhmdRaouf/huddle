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
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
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

const WITH_SPLIT: &str = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1,\"cache_creation_input_tokens\":300,\"cache_creation\":{\"ephemeral_5m_input_tokens\":100,\"ephemeral_1h_input_tokens\":200}}}}\n\n";
const WITHOUT_SPLIT: &str = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1,\"cache_creation_input_tokens\":300}}}\n\n";

async fn wait_for(rows: &Collect, count: usize) -> Vec<huddle_history::Row> {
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
async fn x129_an_answer_with_the_split_stores_the_one_hour_part() {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let anthropic = FakeUpstream::start(move |_, _| {
        let sse = if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            WITH_SPLIT
        } else {
            WITHOUT_SPLIT
        };
        Step::answer_with_headers(
            200,
            vec![("content-type".to_string(), "text/event-stream".to_string())],
            sse,
        )
    })
    .await;
    let env = Env::with(&[("HOME", root.as_str())]);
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
    let router = Router::new(config, &[]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget(anthropic);

    post(port, r#"{"model":"claude-opus-5-5","messages":[]}"#).await;
    let first = wait_for(&rows, 1).await;
    assert_eq!(first[0].cache_write, Some(300));
    assert_eq!(first[0].cache_write_1h, Some(200));

    post(port, r#"{"model":"claude-opus-5-5","messages":[]}"#).await;
    let both = wait_for(&rows, 2).await;
    assert_eq!(both[1].cache_write, Some(300));
    assert_eq!(both[1].cache_write_1h, None);
    let _ = stop.send(true);
}
