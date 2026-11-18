//! X102: while capture is on, each model request carries a distinct capture id into its history
//! row; while it is off, the row has none.

use huddle_config::{env::Env, paths::Paths};
use huddle_pki::ca::{ROUTER_HOST, load_or_create};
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
use rustls::pki_types::{CertificateDer, ServerName};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};
use tokio_rustls::TlsConnector;

const GLM: &str = r#"{"model":"glm-5.3","messages":[]}"#;
const CLAUDE: &str = r#"{"model":"claude-haiku-5-5","messages":[]}"#;
const STEP: Duration = Duration::from_secs(5);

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
    router: Arc<Router>,
    port: u16,
    rows: Arc<Collect>,
    ca_der: Vec<u8>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(capture: bool, booted: bool, zai: &FakeUpstream, anthropic: &FakeUpstream) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", "test-key-test-key"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let ca = load_or_create(&paths.ca_dir, SystemTime::now()).expect("ca");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let rows = Arc::new(Collect::default());
    let router = Router::new(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: Some(rows.clone()),
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &["zai".to_string()],
    );
    router.capture_flag().store(capture, Ordering::Relaxed);
    if booted {
        router.set_capture_boot(1);
    }
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        router,
        port,
        rows,
        ca_der: ca.cert_der().to_vec(),
        _stop: stop,
        _home: home,
    }
}

async fn post(port: u16, body: &str) {
    tokio::time::timeout(STEP, async {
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

fn tls_client(ca_der: &[u8]) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(ca_der.to_vec()))
        .expect("root");
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsConnector::from(Arc::new(config))
}

/// Sends one model request through a decrypted tunnel.
async fn post_decrypted(rig: &Rig, body: &str) {
    tokio::time::timeout(STEP, async {
        let mut tcp = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let target = format!("{ROUTER_HOST}:443");
        tcp.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .expect("write");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tcp.read_exact(&mut byte).await.expect("read head");
            head.push(byte[0]);
        }
        let name = ServerName::try_from(ROUTER_HOST.to_string()).expect("name");
        let mut tls = tls_client(&rig.ca_der)
            .connect(name, tcp)
            .await
            .expect("handshake");
        let request = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        tls.write_all(request.as_bytes()).await.expect("write");
        let mut out = Vec::new();
        let _ = tls.read_to_end(&mut out).await;
    })
    .await
    .expect("the decrypted request finished within 5 seconds");
}

async fn rows_after(rows: &Collect, count: usize) -> Vec<huddle_history::Row> {
    let deadline = std::time::Instant::now() + STEP;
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

async fn fakes() -> (FakeUpstream, FakeUpstream) {
    (
        FakeUpstream::start(|_, _| Step::answer(200, "ok")).await,
        FakeUpstream::start(|_, _| Step::answer(200, "ok")).await,
    )
}

#[tokio::test]
async fn x102_with_capture_on_each_row_has_a_distinct_capture_id() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(true, true, &zai, &anthropic).await;
    for _ in 0..3 {
        post(rig.port, GLM).await;
    }
    let rows = rows_after(&rig.rows, 3).await;
    let mut ids: Vec<u64> = rows
        .iter()
        .map(|row| row.capture.expect("a capture id"))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3, "{rows:?}");
}

#[tokio::test]
async fn x102_with_capture_off_every_row_has_none() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(false, true, &zai, &anthropic).await;
    post(rig.port, GLM).await;
    post(rig.port, CLAUDE).await;
    let rows = rows_after(&rig.rows, 2).await;
    assert!(rows.iter().all(|row| row.capture.is_none()), "{rows:?}");
}

#[tokio::test]
async fn x102_turning_capture_on_and_off_follows_the_flag() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(false, true, &zai, &anthropic).await;
    post(rig.port, GLM).await;
    rig.router.capture_flag().store(true, Ordering::Relaxed);
    post(rig.port, GLM).await;
    rig.router.capture_flag().store(false, Ordering::Relaxed);
    post(rig.port, GLM).await;
    let rows = rows_after(&rig.rows, 3).await;
    let captured = rows.iter().filter(|row| row.capture.is_some()).count();
    assert_eq!(captured, 1, "{rows:?}");
}

#[tokio::test]
async fn x102_a_decrypted_request_gets_one_too() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(true, true, &zai, &anthropic).await;
    post_decrypted(&rig, CLAUDE).await;
    let rows = rows_after(&rig.rows, 1).await;
    assert!(rows[0].capture.is_some(), "{rows:?}");
}

#[tokio::test]
async fn x102_without_a_boot_number_every_row_has_none() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(true, false, &zai, &anthropic).await;
    post(rig.port, GLM).await;
    let rows = rows_after(&rig.rows, 1).await;
    assert!(rows[0].capture.is_none(), "{rows:?}");
}

#[tokio::test]
async fn x102_ids_carry_the_boot_number_in_their_high_half() {
    let (zai, anthropic) = fakes().await;
    let rig = rig(true, true, &zai, &anthropic).await;
    post(rig.port, GLM).await;
    let rows = rows_after(&rig.rows, 1).await;
    assert_eq!(rows[0].capture.expect("an id") >> 32, 1);
}
