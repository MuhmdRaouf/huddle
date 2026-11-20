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
async fn x96_a_first_request_is_fresh_with_a_dial_time() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let (port, rows, stop, _home) = start(zai.url(), anthropic.url()).await;
    std::mem::forget((zai, anthropic));

    post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;

    let row = rows_after(&rows, 1).await.remove(0);
    assert_eq!(row.conn, Some(0));
    assert!(row.dial_ms.is_some(), "a dial happened: {row:?}");
    let _ = stop.send(true);
}

#[tokio::test]
async fn x96_a_second_request_on_the_pooled_socket_is_reused_with_no_dial_time() {
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "ok")).await;
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let (port, rows, stop, _home) = start(zai.url(), anthropic.url()).await;
    std::mem::forget((zai, anthropic));

    post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    rows_after(&rows, 1).await;
    post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;

    let second = rows_after(&rows, 2).await.remove(1);
    assert_eq!(second.conn, Some(1));
    assert_eq!(second.dial_ms, None);
    let _ = stop.send(true);
}

#[tokio::test]
async fn x96_a_refused_request_has_neither() {
    let zai = format!("http://127.0.0.1:{}", free_port());
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let (port, rows, stop, _home) = start(zai, anthropic.url()).await;
    std::mem::forget(anthropic);

    post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;

    let row = rows_after(&rows, 1).await.remove(0);
    assert_eq!(row.conn, None);
    assert_eq!(row.dial_ms, None);
    let _ = stop.send(true);
}
