//! X132: the TLS handshake of an upstream dial has one deadline. A pre-dial that stalls in it
//! gives up and frees what it held; a request dial that stalls in it fails with `ETIMEDOUT`.

use huddle_config::{env::Env, paths::Paths};
use huddle_pki::ca::load_or_create;
use huddle_router::dispatch::{Router, RouterConfig, Tuning, warm_api};
use huddle_router::live::HistorySink;
use huddle_router::server::{ServerLimits, bind, serve};
use huddle_router::upstream::{
    RequestBody, UpstreamClient, UpstreamConfig, UpstreamRequest, WarmEnd, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::temp_home::TempHome;
use hyper::body::Bytes;
use hyper::{HeaderMap, Method, Uri};
use rustls::RootCertStore;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

const DEADLINE: Duration = Duration::from_millis(300);
const PATIENCE: Duration = Duration::from_secs(3);

/// A TCP front for the upstream: the first connection is held silent, later ones are piped to
/// `forward` (or held silent too when there is none).
struct Relay {
    port: u16,
    accepted: Arc<AtomicUsize>,
    first_closed: Arc<AtomicBool>,
}

fn relay(forward: Option<SocketAddr>) -> Relay {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let first_closed = Arc::new(AtomicBool::new(false));
    let (count, closed) = (Arc::clone(&accepted), Arc::clone(&first_closed));
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(client) = incoming else { return };
            let nth = count.fetch_add(1, Ordering::SeqCst);
            match forward {
                Some(upstream) if nth > 0 => pipe(client, upstream),
                _ => hold(client, nth == 0, Arc::clone(&closed)),
            }
        }
    });
    Relay {
        port,
        accepted,
        first_closed,
    }
}

/// Reads and never answers; marks `closed` when the peer hangs up (first connection only).
fn hold(mut client: TcpStream, first: bool, closed: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while matches!(client.read(&mut buf), Ok(n) if n > 0) {}
        if first {
            closed.store(true, Ordering::SeqCst);
        }
    });
}

fn pipe(client: TcpStream, upstream: SocketAddr) {
    let Ok(server) = TcpStream::connect(upstream) else {
        return;
    };
    for (mut from, mut to) in [
        (client.try_clone(), server.try_clone()),
        (server.try_clone(), client.try_clone()),
    ]
    .into_iter()
    .filter_map(|(a, b)| Some((a.ok()?, b.ok()?)))
    {
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = from.read(&mut buf) {
                if n == 0 || to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(std::net::Shutdown::Both);
        });
    }
}

fn client(trust: &FakeUpstream) -> UpstreamClient {
    let mut roots = RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(trust.ca_der()))
        .expect("root");
    UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots,
        idle: Duration::from_secs(5),
    })
    .with_tls_deadline(DEADLINE)
}

fn url_of(relay: &Relay) -> Uri {
    format!("https://localhost:{}", relay.port)
        .parse()
        .expect("uri")
}

async fn until<F: Fn() -> bool>(ready: F) -> bool {
    let end = Instant::now() + PATIENCE;
    while Instant::now() < end {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ready()
}

#[tokio::test]
async fn x132_a_stalled_warm_gives_up() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let relay = relay(Some(upstream.addr()));
    let client = client(&upstream);
    let url = url_of(&relay);

    let started = Instant::now();
    let end = tokio::time::timeout(Duration::from_secs(1), client.warm(&url))
        .await
        .expect("a stalled warm returns within 1 s");
    assert!(matches!(end, WarmEnd::GaveUp(_)), "{end:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        until(|| relay.first_closed.load(Ordering::SeqCst)).await,
        "the held socket closes"
    );
    assert_eq!(client.idle_sockets(&url), 0);

    let end = tokio::time::timeout(PATIENCE, client.warm(&url))
        .await
        .expect("the second warm returns");
    assert!(matches!(end, WarmEnd::Pooled), "{end:?}");
    // An idle probe drops a socket whose connection task has not yet started.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(relay.accepted.load(Ordering::SeqCst), 2);
    assert!(until(|| client.idle_sockets(&url) == 1).await);
}

fn get(url: &Uri) -> UpstreamRequest {
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), url, 2),
        url: url.clone(),
        body: RequestBody::Whole(Bytes::from_static(b"{}")),
    }
}

#[tokio::test]
async fn x132_a_request_is_not_held_by_a_stalled_warm() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let relay = relay(Some(upstream.addr()));
    let client = Arc::new(client(&upstream));
    let url = url_of(&relay);

    let warming = {
        let (client, url) = (Arc::clone(&client), url.clone());
        tokio::spawn(async move { client.warm(&url).await })
    };
    assert!(until(|| relay.accepted.load(Ordering::SeqCst) == 1).await);

    let sent = Instant::now();
    let answer = tokio::time::timeout(PATIENCE, client.send(get(&url)))
        .await
        .expect("the request answers")
        .expect("send");
    let took = sent.elapsed();
    assert_eq!(answer.status.as_u16(), 200);
    assert!(took < Duration::from_millis(250), "answered in {took:?}");
    assert_eq!(relay.accepted.load(Ordering::SeqCst), 2);
    assert!(
        !warming.is_finished(),
        "the stalled warm is still running when the request answers"
    );
    warming.abort();
}

#[derive(Default)]
struct Rows {
    rows: Mutex<Vec<huddle_history::Row>>,
}

impl HistorySink for Rows {
    fn finished(&self, row: huddle_history::Row) {
        self.rows.lock().unwrap().push(row);
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

/// A router whose Anthropic origin rides `relay` and trusts `roots`; the caller holds the
/// history rows and the log lines it passed in.
struct RouterRig {
    port: u16,
    router: Arc<Router>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn router_rig(
    relay: &Relay,
    roots: RootCertStore,
    rows: Arc<Rows>,
    lines: Arc<Mutex<Vec<String>>>,
) -> RouterRig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let _ca = load_or_create(&paths.ca_dir, SystemTime::now()).expect("ca");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let sink = Arc::clone(&lines);
    let router = Router::with_roots(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: format!("https://localhost:{}", relay.port)
                .parse::<Uri>()
                .expect("uri"),
            log: Arc::new(move |line| {
                if let Ok(mut all) = sink.lock() {
                    all.push(line);
                }
            }),
            history: Some(rows.clone()),
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &[],
        Tuning::default(),
        Arc::new(move || Ok(roots.clone())),
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        let _ = serve(listener, handler, ServerLimits::default(), rx).await;
    });
    RouterRig {
        port,
        router,
        _stop: stop,
        _home: home,
    }
}

/// Polls `done` for up to 10 s.
async fn within(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A request whose TLS handshake times out: the in-flight row frees, the history row is a 504 on
/// the anthropic lane, and the dial-failure line names `phase=tls`.
#[tokio::test]
async fn x152_a_timed_out_handshake_row_names_the_tls_phase() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let relay = relay(Some(upstream.addr()));
    let mut roots = RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(upstream.ca_der()))
        .expect("root");
    let rows = Arc::new(Rows::default());
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let rig = router_rig(&relay, roots, Arc::clone(&rows), Arc::clone(&lines)).await;

    let body = br#"{"model":"claude-sonnet-4","stream":true,"messages":[]}"#.to_vec();
    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", rig.port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        rig.port,
        body.len()
    );
    client.write_all(head.as_bytes()).await.expect("head");
    client.write_all(&body).await.expect("body");

    // The dial holds in its handshake, and the request sits in flight until the deadline frees it.
    within("the request in flight", || {
        rig.router.live().copy(0, &[]).in_flight.len() == 1
    })
    .await;
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut answer))
        .await
        .expect("the failure answer arrives in time")
        .expect("read");
    assert!(
        String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 504"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    within("the in-flight row freed", || {
        rig.router.live().copy(0, &[]).in_flight.is_empty()
    })
    .await;
    within("the history row", || rows.rows.lock().unwrap().len() == 1).await;
    let all = rows.rows.lock().unwrap().clone();
    assert_eq!(all[0].status, 504, "the dial failure is a 504");
    assert_eq!(all[0].lane, "anthropic");
    within("the phase=tls line", || {
        lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains("phase=tls"))
            .count()
            == 1
    })
    .await;
}

#[tokio::test]
async fn x132_a_request_dial_that_stalls_in_tls_fails_within_the_deadline() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let relay = relay(None);
    let client = client(&upstream);
    let url = url_of(&relay);

    let started = Instant::now();
    let failed = tokio::time::timeout(Duration::from_secs(1), client.send(get(&url)))
        .await
        .expect("a stalled handshake fails within 1 s");
    let Err(failure) = failed else {
        panic!("the request must fail");
    };
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(failure.code.as_str(), "ETIMEDOUT");
    assert!(
        failure.trace.line().contains("phase=tls"),
        "{}",
        failure.trace.line()
    );
}

#[tokio::test]
async fn x132_the_give_up_line_names_the_api_and_no_host() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let relay = relay(None);
    let client = Arc::new(client(&upstream));
    let url = url_of(&relay);
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&lines);
    let warm = warm_api(
        Arc::clone(&client),
        url,
        Arc::new(move |line| sink.lock().unwrap().push(line)),
    );

    warm();
    assert!(until(|| !lines.lock().unwrap().is_empty()).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lines = lines.lock().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("target=api"), "{}", lines[0]);
    assert!(lines[0].contains("phase=tls"), "{}", lines[0]);
    assert!(!lines[0].contains("localhost"), "{}", lines[0]);
    assert!(!lines[0].contains("127.0.0.1"), "{}", lines[0]);
}
