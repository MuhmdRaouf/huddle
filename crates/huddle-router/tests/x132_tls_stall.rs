//! X132: the TLS handshake of an upstream dial has one deadline. A pre-dial that stalls in it
//! gives up and frees what it held; a request dial that stalls in it fails with `ETIMEDOUT`.

use huddle_config::env::Env;
use huddle_router::dispatch::warm_api;
use huddle_router::upstream::{
    RequestBody, UpstreamClient, UpstreamConfig, UpstreamRequest, WarmEnd, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use hyper::body::Bytes;
use hyper::{HeaderMap, Method, Uri};
use rustls::RootCertStore;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    warming.abort();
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
