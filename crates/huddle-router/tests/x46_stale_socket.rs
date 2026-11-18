//! X46: a stale pooled socket earns one retry on a fresh socket only while the body is not fully
//! sent and no answer byte came back; a reused socket that closes after the full send is final
//! and its log line names `reason=stale-socket-after-full-send`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use huddle_config::env::Env;
use huddle_router::anthropic::{PassCtx, pass_through_handler};
use huddle_router::server::{BODY_LIMIT, ServerLimits, bind, serve};
use huddle_router::upstream::{
    Failure, FailureCode, IDLE_TIMEOUT, RequestBody, StreamedBody, UpstreamAnswer, UpstreamClient,
    UpstreamConfig, UpstreamRequest, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use hyper::{Method, Uri};
use rustls::RootCertStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::yield_now;

const KIB64: usize = 64 * 1024;
const MIB: usize = 1024 * 1024;
/// Every call in this file ends well inside this limit; a hang is a failure, not a stall.
const LIMIT: Duration = Duration::from_secs(20);

fn client_with(idle: Duration) -> UpstreamClient {
    UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: RootCertStore::empty(),
        idle,
    })
}

fn client() -> UpstreamClient {
    client_with(IDLE_TIMEOUT)
}

fn request(url: &str, body: RequestBody, len: u64) -> UpstreamRequest {
    let uri: Uri = url.parse().expect("uri");
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), &uri, len),
        url: uri,
        body,
    }
}

/// Keeps socket 1 open and idle in the pool, so the next attempt rides a reused socket.
async fn warm(c: &UpstreamClient, url: &str) {
    let first = c
        .send(request(
            url,
            RequestBody::Whole(Bytes::from_static(b"{}")),
            2,
        ))
        .await
        .expect("warm");
    let conn = first.conn;
    let _ = first.body.collect().await.expect("warm body");
    conn.finish();
    let uri: Uri = url.parse().expect("uri");
    while c.idle_sockets(&uri) != 1 {
        yield_now().await;
    }
}

/// Bytes that depend on their offset, so a reordered, lost or doubled chunk changes the body.
fn patterned(len: usize) -> Bytes {
    (0..len as u64)
        .map(|at| (at ^ (at >> 8) ^ (at >> 16)) as u8)
        .collect::<Vec<u8>>()
        .into()
}

async fn push_range(stream: &StreamedBody, data: &Bytes, from: usize, to: usize) {
    let mut at = from;
    while at < to {
        let end = (at + KIB64).min(to);
        stream.push(data.slice(at..end)).await;
        at = end;
    }
}

/// Sends `data` as a streamed body whose last chunk waits until `release` says so, so the body
/// is still filling when the reused socket fails.
async fn send_filling(
    c: &UpstreamClient,
    url: &str,
    data: &Bytes,
    release: impl Fn() -> bool + Send + 'static,
) -> Result<UpstreamAnswer, Failure> {
    let stream = StreamedBody::new(data.len() as u64);
    let routing = stream.hold();
    let filler = {
        let stream = Arc::clone(&stream);
        let data = data.clone();
        tokio::spawn(async move {
            let tail = data.len() - KIB64;
            push_range(&stream, &data, 0, tail).await;
            while !release() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            push_range(&stream, &data, tail, data.len()).await;
        })
    };
    let result = tokio::time::timeout(
        LIMIT,
        c.send(request(
            url,
            RequestBody::Streamed(stream),
            data.len() as u64,
        )),
    )
    .await
    .expect("the call ends");
    drop(routing);
    filler.abort();
    result
}

type Lines = Arc<Mutex<Vec<String>>>;

/// A pass-through to `target`, with its log lines collected.
async fn pass_rig(target: String) -> (u16, Lines, watch::Sender<bool>) {
    let notes: Lines = Arc::default();
    let sink = notes.clone();
    let ctx = Arc::new(PassCtx {
        client: Arc::new(client()),
        target: target.parse().expect("target"),
        body_limit: BODY_LIMIT,
        note: Arc::new(move |l: &str| sink.lock().expect("lines").push(l.to_string())),
        on_outcome: None,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (stop, rx) = watch::channel(false);
    tokio::spawn(async move {
        serve(
            listener,
            pass_through_handler(ctx),
            ServerLimits::default(),
            rx,
        )
        .await
        .expect("serve")
    });
    (port, notes, stop)
}

async fn get(port: u16, path: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\n\r\n");
    s.write_all(request.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

async fn wait_line(lines: &Lines, needle: &str) -> String {
    for _ in 0..400 {
        if let Some(line) = lines
            .lock()
            .expect("lines")
            .iter()
            .find(|l| l.contains(needle))
        {
            return line.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no line with {needle}: {:?}", lines.lock().expect("lines"));
}

#[tokio::test]
async fn x46_a_full_send_on_a_reused_socket_is_counted_not_retried() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadAllThenClose,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let body = Bytes::from_static(b"{\"model\":\"claude-opus-5-5\"}");
    let len = body.len() as u64;
    let failure = tokio::time::timeout(LIMIT, c.send(request(&url, RequestBody::Whole(body), len)))
        .await
        .expect("the call ends")
        .err()
        .expect("the call fails");
    assert!(!failure.client_closed);
    assert!(failure.stale_full_send, "the full send is counted");
    assert_eq!(upstream.connections(), 1, "no retry on another socket");
    let on_conn_1: Vec<_> = upstream
        .requests()
        .into_iter()
        .filter(|r| r.connection == 1 && r.complete)
        .collect();
    assert_eq!(on_conn_1.len(), 2, "the warm-up and the one full request");

    let logged = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadAllThenClose,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let (port, lines, _stop) = pass_rig(logged.url()).await;
    assert!(get(port, "/v1/warm").await.contains(" 200 "));
    let answer = get(port, "/v1/x").await;
    assert!(answer.contains(" 502 "), "{answer}");
    let line = wait_line(&lines, "GET /v1/x ").await;
    assert!(
        line.ends_with(" reason=stale-socket-after-full-send"),
        "{line}"
    );
    assert!(line.contains("conn=reused"), "{line}");
    assert_eq!(logged.connections(), 1, "the pass-through never retried");
}

#[tokio::test]
async fn x46_a_part_of_a_head_is_never_retried() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::PartialHeadThenClose,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let data = patterned(512 * 1024);
    let probe = upstream.clone();
    let failure = send_filling(&c, &url, &data, move || probe.connections() == 2)
        .await
        .err()
        .expect("an answer byte arrived: the failure is final");
    assert!(!failure.client_closed);
    assert!(!failure.stale_full_send, "the body was not fully sent");
    assert_eq!(upstream.connections(), 1, "no retry on another socket");
}

#[tokio::test]
async fn x46_a_socket_that_closes_before_the_body_is_fully_sent_is_retried_once() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadThenReset(100 * 1024),
        _ => Step::answer(200, "retried"),
    })
    .await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let data = patterned(512 * 1024);
    let probe = upstream.clone();
    let answer = send_filling(&c, &url, &data, move || probe.connections() == 2)
        .await
        .expect("the retry answers");
    assert_eq!(answer.status.as_u16(), 200);
    assert_eq!(upstream.connections(), 2, "one fresh connection");
    let complete: Vec<_> = upstream
        .requests()
        .into_iter()
        .filter(|r| r.complete && r.body.len() == data.len())
        .collect();
    assert_eq!(complete.len(), 1, "one full copy");
    assert_eq!(complete[0].connection, 2);
    assert!(
        complete[0].body == data,
        "the retry sent the body byte for byte"
    );
}

#[tokio::test]
async fn x46_a_body_past_the_prefix_is_never_retried() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadThenReset(2 * MIB),
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let data = patterned(3 * MIB);
    let failure = send_filling(&c, &url, &data, || false)
        .await
        .err()
        .expect("the client gets the cut");
    assert!(!failure.client_closed);
    assert!(!failure.stale_full_send);
    assert_eq!(upstream.connections(), 1, "no second attempt");
}

#[tokio::test]
async fn x46_a_fresh_socket_is_never_retried() {
    let upstream = FakeUpstream::start(|_, _| Step::ReadThenReset(100 * 1024)).await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    let data = patterned(512 * 1024);
    let probe = upstream.clone();
    let failure = send_filling(&c, &url, &data, move || probe.connections() == 2)
        .await
        .err()
        .expect("a fresh socket's failure is final");
    assert!(!failure.stale_full_send, "a fresh socket is never stale");
    assert_eq!(upstream.connections(), 1);
}

#[tokio::test]
async fn x46_a_timeout_is_never_retried() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        (1, 2) => Step::ReadAllThenHold,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let c = client_with(Duration::from_millis(300));
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let failure = tokio::time::timeout(
        LIMIT,
        c.send(request(
            &url,
            RequestBody::Whole(Bytes::from_static(b"{}")),
            2,
        )),
    )
    .await
    .expect("the call ends")
    .err()
    .expect("timeout");
    assert_eq!(failure.code, FailureCode::ETimedOut);
    assert!(!failure.stale_full_send, "silence is not a closed socket");
    assert_eq!(upstream.connections(), 1);
}

#[tokio::test]
async fn x46_a_second_close_is_final() {
    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "warm"),
        _ => Step::ReadThenReset(100 * 1024),
    })
    .await;
    let c = client();
    let url = format!("{}/v1/messages", upstream.url());
    warm(&c, &url).await;

    let data = patterned(512 * 1024);
    let probe = upstream.clone();
    let failure = send_filling(&c, &url, &data, move || probe.connections() == 3)
        .await
        .err()
        .expect("the retry's failure is final");
    assert!(!failure.client_closed);
    assert_eq!(upstream.connections(), 2, "one retry, never a second");
}

#[tokio::test]
async fn x46_a_lane_stale_socket_after_full_send_names_its_reason() {
    use huddle_catalog::providers::provider_by_id;
    use huddle_keystore::port::SecretString;
    use huddle_router::keycache::{KeyRead, KeySources};
    use huddle_router::lane::Lane;
    use huddle_testkit::temp_home::TempHome;
    use hyper::{Request, StatusCode};

    let upstream = FakeUpstream::start(|conn, req| match (conn, req) {
        (1, 1) => Step::answer(200, "{}"),
        (1, 2) => Step::ReadAllThenClose,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let target = upstream.url();
    let env = Env::with(&[("HOME", root.as_str()), ("ZAI_ROUTER_URL", target.as_str())]);
    let read: KeyRead = Arc::new(|| Ok(Some(SecretString::new("test-key-test-key".to_string()))));
    let lines: Lines = Arc::default();
    let sink = lines.clone();
    let shared = Arc::new(client());
    let lane = Lane::build(
        provider_by_id("zai").expect("zai"),
        &env,
        KeySources {
            env_key: None,
            os: None,
            file: read,
        },
        Arc::clone(&shared),
        Arc::new(move |l| sink.lock().expect("lines").push(l)),
    )
    .expect("lane");
    let forward = |lane: Arc<Lane>| async move {
        let parts = Request::builder()
            .method(Method::POST)
            .uri("/v1/messages")
            .body(())
            .expect("request")
            .into_parts()
            .0;
        let body = Bytes::from_static(br#"{"model":"glm-5.3","messages":[]}"#);
        tokio::time::timeout(LIMIT, lane.forward(parts, body, "glm-5.3"))
            .await
            .expect("the call ends")
    };

    let warm = forward(Arc::clone(&lane)).await;
    assert_eq!(warm.status(), StatusCode::OK);
    let _ = tokio::time::timeout(LIMIT, warm.into_body().collect())
        .await
        .expect("warm body ends");
    let uri: Uri = format!("{target}/v1/messages").parse().expect("uri");
    tokio::time::timeout(LIMIT, async {
        while shared.idle_sockets(&uri) != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the warm socket is pooled");

    let failed = forward(Arc::clone(&lane)).await;
    assert_eq!(failed.status(), StatusCode::BAD_GATEWAY);
    let line = wait_line(&lines, "-> zai 502").await;
    assert!(
        line.ends_with(" reason=stale-socket-after-full-send"),
        "{line}"
    );
    assert!(line.contains("conn=reused"), "{line}");
    assert_eq!(upstream.connections(), 1, "the lane never retried");
}
