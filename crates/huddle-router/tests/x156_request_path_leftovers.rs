//! X156: the request path's small leftovers: a dial failure names the address it failed on, the
//! newest returned socket is the first one reused, a body that ends short is never a full send,
//! the warm give-up line keeps the peer's family, and a handshake error names the API target.

use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener as StdListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use huddle_config::env::Env;
use huddle_router::dial::race;
use huddle_router::dispatch::warm_api;
use huddle_router::upstream::{
    IDLE_TIMEOUT, RequestBody, StreamedBody, UpstreamClient, UpstreamConfig, UpstreamRequest,
    forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use hyper::body::Bytes;
use hyper::{HeaderMap, Method, Uri};
use rustls::RootCertStore;
use tokio::net::TcpStream;

const PATIENCE: Duration = Duration::from_secs(3);

/// A call that outlives `PATIENCE` fails the test instead of hanging it.
async fn bounded<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, fut)
        .await
        .expect("the call ended within the patience")
}

fn addr(text: &str) -> SocketAddr {
    text.parse().expect("addr")
}

fn plain_client() -> UpstreamClient {
    UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle: IDLE_TIMEOUT,
    })
}

fn post(url: &Uri, body: RequestBody, len: u64) -> UpstreamRequest {
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), url, len),
        url: url.clone(),
        body,
    }
}

fn small(url: &Uri) -> UpstreamRequest {
    post(url, RequestBody::Whole(Bytes::from_static(b"{}")), 2)
}

#[tokio::test]
async fn x156_a_dial_failure_names_the_address_it_failed_on() {
    // The IPv6 attempt hangs until its deadline; the IPv4 attempt is refused at once. The error
    // the failure carries is the IPv6 attempt's timeout, so the address is the IPv6 one.
    let hung = addr("[2001:db8::1]:443");
    let refused = addr("192.0.2.1:443");
    let failure = tokio::time::timeout(
        PATIENCE,
        race(
            vec![hung, refused],
            Duration::from_millis(20),
            Duration::from_millis(150),
            move |a| async move {
                if a == refused {
                    return Err::<TcpStream, _>(io::Error::from(ErrorKind::ConnectionRefused));
                }
                std::future::pending::<()>().await;
                Err(io::Error::other("never"))
            },
        ),
    )
    .await
    .expect("the race ended")
    .expect_err("nothing connects");
    assert_eq!(failure.error.kind(), ErrorKind::TimedOut);
    assert_eq!(failure.last, Some(hung));
}

#[tokio::test]
async fn x156_a_returned_socket_is_the_newest_idle_one() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) | (2, 1) => Step::answer(200, "first"),
        (2, _) => Step::answer(200, "newest"),
        _ => Step::answer(200, "oldest"),
    })
    .await;
    let client = plain_client();
    let url: Uri = format!("{}/v1/messages", upstream.url())
        .parse()
        .expect("uri");

    // Two requests in flight at once ride two sockets; the second socket returns last.
    let a = bounded(client.send(small(&url))).await.expect("a");
    let b = bounded(client.send(small(&url))).await.expect("b");
    for answer in [a, b] {
        let conn = answer.conn;
        let _ = bounded(answer.body.collect()).await.expect("body");
        conn.finish();
    }
    assert!(until(|| client.idle_sockets(&url) == 2).await);

    let third = bounded(client.send(small(&url))).await.expect("third");
    let body = bounded(third.body.collect())
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], b"newest");
}

#[tokio::test]
async fn x156_a_body_shorter_than_declared_is_never_a_full_send() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadThenReset(100),
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let client = plain_client();
    let url: Uri = format!("{}/v1/messages", upstream.url())
        .parse()
        .expect("uri");
    let first = bounded(client.send(small(&url))).await.expect("warm");
    let conn = first.conn;
    let _ = bounded(first.body.collect()).await.expect("warm body");
    conn.finish();
    assert!(until(|| client.idle_sockets(&url) == 1).await);

    // The client declared 1000 bytes and delivered 600, then went away: the attempt is not a
    // full send, and a body that cannot be replayed is not sent again either.
    let stream = StreamedBody::new(1000);
    let routing = stream.hold();
    stream.push(Bytes::from(vec![b'p'; 600])).await;
    stream.fail();
    let failed = bounded(client.send(post(&url, RequestBody::Streamed(stream), 1000)))
        .await
        .err()
        .expect("the send fails");
    drop(routing);
    assert!(failed.client_closed);
    assert_eq!(upstream.connections(), 1, "no second attempt");
}

/// A listener that accepts every connection and never answers.
fn silent_listener() -> (u16, StdListener) {
    let listener = StdListener::bind(("127.0.0.1", 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    (port, listener)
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
async fn x156_a_warm_give_up_line_keeps_its_peer() {
    let (port, listener) = silent_listener();
    let held = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&held);
    std::thread::spawn(move || {
        for incoming in listener.incoming().flatten() {
            sink.lock().expect("held").push(incoming);
        }
    });
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    let mut roots = RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(upstream.ca_der()))
        .expect("root");
    let client = Arc::new(
        UpstreamClient::new(UpstreamConfig {
            env: Env::with(&[]),
            roots,
            idle: Duration::from_secs(5),
        })
        .with_tls_deadline(Duration::from_millis(300)),
    );
    let url: Uri = format!("https://127.0.0.1:{port}").parse().expect("uri");
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&lines);
    let warm = warm_api(
        client,
        url,
        Arc::new(move |line| sink.lock().expect("lines").push(line)),
    );

    warm();
    assert!(until(|| !lines.lock().expect("lines").is_empty()).await);
    let lines = lines.lock().expect("lines");
    assert!(lines[0].contains("family=v4"), "{}", lines[0]);
    assert!(!lines[0].contains("127.0.0.1"), "{}", lines[0]);
}

#[tokio::test]
async fn x156_a_bad_cert_handshake_error_names_the_api_target() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "{}")).await;
    // No root trusts the fake's CA, so the handshake fails on the certificate.
    let client = plain_client();
    let url: Uri = format!("https://localhost:{}", upstream.port())
        .parse()
        .expect("uri");
    let Err(failure) = bounded(client.send(small(&url))).await else {
        panic!("the handshake must fail");
    };
    let line = failure.trace.line();
    assert!(line.contains("phase=tls"), "{line}");
    assert!(line.contains("target=api"), "{line}");
}

#[tokio::test]
async fn x156_a_warm_spawns_nothing_when_an_idle_socket_exists() {
    let upstream = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let client = Arc::new(plain_client());
    let url: Uri = upstream.url().parse().expect("uri");
    assert!(matches!(
        bounded(client.warm(&url)).await,
        huddle_router::upstream::WarmEnd::Pooled
    ));
    assert!(until(|| client.idle_sockets(&url) == 1).await);

    let warm = warm_api(Arc::clone(&client), url, Arc::new(|_| {}));
    let alive = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    warm();
    let after = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    assert_eq!(after, alive, "no pre-dial task was spawned");
}
