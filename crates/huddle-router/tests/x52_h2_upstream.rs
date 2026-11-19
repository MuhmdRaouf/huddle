//! X52: the client speaks HTTP/2 to an API host that offers it by ALPN, carrying concurrent
//! requests as streams of one connection, and HTTP/1.1 everywhere else.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt;
use huddle_config::{env::Env, paths::Paths};
use huddle_router::dispatch::{Router, RouterConfig, Tuning};
use huddle_router::server::{ServerLimits, bind, serve};
use huddle_router::trace::Conn;
use huddle_router::upstream::{
    IDLE_TIMEOUT, RequestBody, StreamedBody, UpstreamAnswer, UpstreamClient, UpstreamConfig,
    UpstreamRequest, WarmEnd, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::temp_home::TempHome;
use hyper::body::Bytes;
use hyper::header::{CONNECTION, HeaderMap, HeaderValue, UPGRADE};
use hyper::{Method, Uri};
use rustls::RootCertStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

fn trusting(upstream: &FakeUpstream) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(upstream.ca_der()))
        .expect("root");
    roots
}

/// A client that trusts `upstream` and takes its host as the API host.
fn api_client(upstream: &FakeUpstream) -> UpstreamClient {
    let target: Uri = upstream.url().parse().expect("uri");
    UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: trusting(upstream),
        idle: IDLE_TIMEOUT,
    })
    .with_api_host(&target)
}

fn messages(upstream: &FakeUpstream) -> Uri {
    format!("{}/v1/messages", upstream.url())
        .parse()
        .expect("uri")
}

fn post(uri: &Uri) -> UpstreamRequest {
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), uri, 2),
        url: uri.clone(),
        body: RequestBody::Whole(Bytes::from_static(b"{}")),
    }
}

async fn send(client: &UpstreamClient, request: UpstreamRequest) -> UpstreamAnswer {
    timeout(LIMIT, client.send(request))
        .await
        .expect("answer in time")
        .expect("answer")
}

/// Reads the body to its end and returns the status with the connection guard.
async fn read_all(answer: UpstreamAnswer) -> (u16, Vec<u8>) {
    let status = answer.status.as_u16();
    let body = timeout(LIMIT, answer.body.collect())
        .await
        .expect("body in time")
        .expect("body")
        .to_bytes()
        .to_vec();
    answer.conn.finish();
    (status, body)
}

/// An answer that stays open for a while, so requests sent together overlap.
fn slow_sse() -> Step {
    Step::sse(
        vec!["data: a\n\n".to_string(), "data: b\n\n".to_string()],
        Duration::from_millis(150),
    )
}

#[tokio::test]
async fn x52_an_h2_upstream_carries_concurrent_requests_on_one_connection() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| slow_sse()).await;
    let client = Arc::new(api_client(&upstream));
    let uri = messages(&upstream);
    let mut open = JoinSet::new();
    for _ in 0..8 {
        let client = Arc::clone(&client);
        let uri = uri.clone();
        open.spawn(async move { read_all(send(&client, post(&uri)).await).await });
    }
    while let Some(done) = open.join_next().await {
        let (status, body) = done.expect("task");
        assert_eq!(status, 200);
        assert_eq!(body, b"data: a\n\ndata: b\n\n");
    }
    assert_eq!(upstream.complete_requests(), 8);
    assert_eq!(
        upstream.connections(),
        1,
        "one connection carries every stream"
    );
    assert_eq!(upstream.negotiated(), vec!["h2".to_string()]);
}

#[tokio::test]
async fn x52_an_http1_upstream_still_works() {
    let upstream = FakeUpstream::start_tls(|_, _| Step::answer(200, "h1 ok")).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    for _ in 0..2 {
        assert_eq!(
            read_all(send(&client, post(&uri)).await).await,
            (200, b"h1 ok".to_vec())
        );
    }
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.raw.starts_with(b"POST /v1/messages HTTP/1.1\r\n")),
        "every request rode HTTP/1.1"
    );
    assert_eq!(upstream.connections(), 1, "the pooled socket is reused");
}

#[tokio::test]
async fn x52_the_switch_off_keeps_http1() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::answer(200, "ok")).await;
    let client = api_client(&upstream).with_http2(false);
    let uri = messages(&upstream);
    assert_eq!(
        read_all(send(&client, post(&uri)).await).await,
        (200, b"ok".to_vec())
    );
    assert_eq!(upstream.negotiated(), vec!["http/1.1".to_string()]);
}

#[tokio::test]
async fn x52_an_upgrade_request_never_rides_h2() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::answer(200, "ok")).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let mut request = post(&uri);
    request
        .headers
        .insert(CONNECTION, HeaderValue::from_static("upgrade"));
    request
        .headers
        .insert(UPGRADE, HeaderValue::from_static("websocket"));
    let (status, _) = read_all(send(&client, request).await).await;
    assert_eq!(status, 200);
    assert_eq!(upstream.negotiated(), vec!["http/1.1".to_string()]);
}

#[tokio::test]
async fn x52_a_second_request_reports_conn_reused() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| slow_sse()).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let first = send(&client, post(&uri)).await;
    // The first stream is still open: a second HTTP/1.1 request would need its own socket.
    let second = send(&client, post(&uri)).await;
    assert_eq!(first.trace.conn, Conn::Fresh);
    assert!(
        first.trace.tls_ms.is_some(),
        "the first stream reports its dial"
    );
    assert_eq!(second.trace.conn, Conn::Reused);
    assert_eq!(second.trace.tls_ms, None);
    assert_eq!(read_all(first).await.0, 200);
    assert_eq!(read_all(second).await.0, 200);
    assert_eq!(upstream.connections(), 1);
}

#[tokio::test]
async fn x52_a_full_connection_dials_a_second_one() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::sse_head_then_silence()).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let mut open = Vec::new();
    for _ in 0..100 {
        open.push(send(&client, post(&uri)).await);
    }
    assert_eq!(
        upstream.connections(),
        1,
        "100 streams share one connection"
    );
    let next = send(&client, post(&uri)).await;
    assert_eq!(next.trace.conn, Conn::Fresh, "the 101st stream dials");
    assert_eq!(upstream.connections(), 2);
    drop(open);
    // A stream that ended frees its place on the first connection.
    let again = send(&client, post(&uri)).await;
    assert_eq!(again.trace.conn, Conn::Reused);
    assert_eq!(upstream.connections(), 2);
}

#[tokio::test]
async fn x52_a_cancelled_upload_resets_the_h2_stream() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::answer(200, "ok")).await;
    let client = Arc::new(api_client(&upstream));
    let uri = messages(&upstream);
    let body = StreamedBody::new(6);
    body.push(Bytes::from_static(b"ab")).await;
    let request = UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), &uri, 6),
        url: uri.clone(),
        body: RequestBody::Streamed(body.clone()),
    };
    let sending = {
        let client = Arc::clone(&client);
        tokio::spawn(async move { client.send(request).await.map(|_| ()) })
    };
    // The first two bytes are on the stream, the other four never come.
    timeout(LIMIT, async {
        while upstream.connections() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stream opens in time");
    tokio::time::sleep(Duration::from_millis(100)).await;
    sending.abort();
    let seen = timeout(LIMIT, async {
        loop {
            if let Some(seen) = upstream.requests().pop() {
                return seen;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stream ends in time");
    assert!(!seen.complete, "a short body never reads as finished");
    let error = seen.body_error.unwrap_or_default();
    assert!(
        error.contains("stream error received"),
        "the client reset the stream: {error}"
    );
    let next = send(&client, post(&uri)).await;
    assert_eq!(next.trace.conn, Conn::Reused, "the connection carries on");
    assert_eq!(read_all(next).await, (200, b"ok".to_vec()));
    assert_eq!(upstream.connections(), 1);
}

/// A router whose Anthropic origin is `anthropic`, trusting its certificate.
struct RouterRig {
    port: u16,
    router: Arc<Router>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn router_rig(anthropic: &FakeUpstream) -> RouterRig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let roots = trusting(anthropic);
    let router = Router::with_roots(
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

const MESSAGE: &str = r#"{"model":"claude-haiku-5-5","messages":[]}"#;

/// Opens a client connection to the router and sends one message with hop-by-hop headers.
async fn start_message(port: u16) -> TcpStream {
    let mut stream = timeout(LIMIT, TcpStream::connect(("127.0.0.1", port)))
        .await
        .expect("connect in time")
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: gzip\r\nKeep-Alive: timeout=5\r\nTE: trailers\r\nX-Drop: 1\r\nConnection: close, x-drop\r\nContent-Length: {}\r\n\r\n{MESSAGE}",
        MESSAGE.len()
    );
    timeout(LIMIT, stream.write_all(head.as_bytes()))
        .await
        .expect("write in time")
        .expect("write");
    stream
}

async fn read_to_end(mut stream: TcpStream) -> String {
    let mut out = Vec::new();
    timeout(LIMIT, stream.read_to_end(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    String::from_utf8_lossy(&out).into_owned()
}

async fn until_in_flight(router: &Router, want: usize) {
    timeout(LIMIT, async {
        while router.live().copy(0, &[]).in_flight.len() != want {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{want} requests in flight in time"));
}

#[tokio::test]
async fn x52_an_anthropic_request_through_the_router_rides_h2() {
    let upstream = FakeUpstream::start_tls_h2(|_, number| {
        if number == 1 {
            // A stream that keeps sending, so the router meets the client's leave.
            Step::sse(
                vec!["data: x\n\n".to_string(); 400],
                Duration::from_millis(25),
            )
        } else {
            Step::answer(200, "ok")
        }
    })
    .await;
    let rig = router_rig(&upstream).await;

    // A client that leaves mid-answer leaves nothing in flight.
    let mut leaving = start_message(rig.port).await;
    let mut head = [0u8; 12];
    timeout(LIMIT, leaving.read_exact(&mut head))
        .await
        .expect("head in time")
        .expect("head");
    assert_eq!(&head, b"HTTP/1.1 200");
    until_in_flight(&rig.router, 1).await;
    drop(leaving);
    until_in_flight(&rig.router, 0).await;

    // The connection stays usable for the next request.
    let answer = read_to_end(start_message(rig.port).await).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.ends_with("\r\n\r\n2\r\nok\r\n0\r\n\r\n"), "{answer}");
    assert_eq!(upstream.negotiated(), vec!["h2".to_string()]);
    assert_eq!(upstream.connections(), 1);

    let seen = upstream.requests();
    assert_eq!(seen.len(), 2);
    for one in &seen {
        assert_eq!(one.method, "POST");
        assert_eq!(one.path, "/v1/messages");
        assert_eq!(one.header("host"), None, "{:?}", one.headers);
        assert_eq!(one.header("accept-encoding"), Some("identity"));
        for hop in ["connection", "keep-alive", "te", "upgrade", "x-drop"] {
            assert_eq!(one.header(hop), None, "{hop}: {:?}", one.headers);
        }
        assert_eq!(one.body, MESSAGE.as_bytes());
    }
}

#[tokio::test]
async fn x152_a_second_warm_of_an_h2_host_is_skipped() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::answer(200, "ok")).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let first = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("warm in time");
    assert!(matches!(first, WarmEnd::Pooled), "{first:?}");
    let second = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("warm in time");
    assert!(matches!(second, WarmEnd::Skipped), "{second:?}");
    assert_eq!(upstream.connections(), 1, "the second warm dials nothing");
}

#[tokio::test]
async fn x52_a_pre_dial_to_an_h2_api_host_is_shared() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| slow_sse()).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let warmed = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("warm in time");
    assert!(matches!(warmed, WarmEnd::Pooled));
    assert_eq!(client.idle_sockets(&uri), 1);
    let first = send(&client, post(&uri)).await;
    let second = send(&client, post(&uri)).await;
    assert_eq!(
        first.trace.conn,
        Conn::Reused,
        "the first request rides the pre-dial"
    );
    assert_eq!(
        second.trace.conn,
        Conn::Reused,
        "and so does the next, beside it"
    );
    assert_eq!(read_all(first).await.0, 200);
    assert_eq!(read_all(second).await.0, 200);
    assert_eq!(upstream.connections(), 1);
    assert_eq!(upstream.negotiated(), vec!["h2".to_string()]);
}
