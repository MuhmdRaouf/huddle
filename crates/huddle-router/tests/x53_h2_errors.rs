//! X53: on a shared HTTP/2 connection, a stalled reader never starves another stream, a GOAWAY
//! or a refused stream never costs a request that got no answer byte, a dead idle connection
//! leaves the pool, and a silent handshake gives up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use huddle_config::env::Env;
use huddle_router::trace::Conn;
use huddle_router::upstream::{
    FailureCode, IDLE_TIMEOUT, MAX_STREAMS_PER_CONN, RequestBody, StreamedBody, UpstreamAnswer,
    UpstreamClient, UpstreamConfig, UpstreamRequest, WarmEnd, forward_headers,
};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use hyper::Method;
use hyper::Uri;
use hyper::body::Bytes;
use hyper::header::HeaderMap;
use rustls::RootCertStore;
use tokio::task::JoinSet;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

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

#[tokio::test]
async fn x53_a_stalled_reader_never_blocks_another_stream() {
    // Four answers of 4 MiB nobody reads, then a 1 KiB one on the same connection.
    let upstream = FakeUpstream::start_tls_h2(|_, number| {
        if number <= 4 {
            Step::answer(200, vec![b'a'; 4 * MIB])
        } else {
            Step::answer(200, vec![b'b'; KIB])
        }
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let mut stalled = Vec::new();
    for _ in 0..4 {
        stalled.push(send(&client, post(&uri)).await);
    }
    // The stalled answers fill every window they are given before the next stream starts.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let (status, body) = timeout(Duration::from_secs(1), async {
        read_all(send(&client, post(&uri)).await).await
    })
    .await
    .expect("the small answer is not starved by the stalled readers");
    assert_eq!(status, 200);
    assert_eq!(body.len(), KIB);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        upstream.connections(),
        1,
        "every stream shares one connection"
    );
    drop(stalled);
}

/// The stalled-stream test reads the cap from the router, so the two cannot drift.
#[test]
fn x181_the_stream_cap_is_a_hundred() {
    assert_eq!(MAX_STREAMS_PER_CONN, 100);
}

#[tokio::test]
async fn x53_stalled_clients_never_freeze_another_stream() {
    // Every stream but one carries a 1 MiB answer its client never reads; the last stream on
    // the same connection must still get its whole 1 MiB.
    let stalled_count = MAX_STREAMS_PER_CONN - 1;
    let upstream = FakeUpstream::start_tls_h2(move |_, number| {
        if number <= stalled_count {
            Step::answer(200, vec![b'a'; MIB])
        } else {
            Step::answer(200, vec![b'b'; MIB])
        }
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let mut stalled = Vec::new();
    for _ in 0..stalled_count {
        stalled.push(send(&client, post(&uri)).await);
    }
    // The stalled answers fill every window they are given before the last stream starts.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, body) = timeout(Duration::from_secs(5), async {
        read_all(send(&client, post(&uri)).await).await
    })
    .await
    .expect("the last stream gets its whole answer while the others stall");
    assert_eq!(status, 200);
    assert_eq!(body.len(), MIB);
    assert_eq!(
        upstream.connections(),
        1,
        "every stream shares one connection"
    );
    drop(stalled);
}

#[tokio::test]
async fn x53_a_goaway_after_an_answer_starts_a_new_connection() {
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::GoAwayAfterAnswer,
        _ => Step::answer(200, "second"),
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    assert_eq!(
        read_all(send(&client, post(&uri)).await).await,
        (200, b"ok".to_vec())
    );
    let second = timeout(LIMIT, client.send(post(&uri)))
        .await
        .expect("answer in time")
        .expect("a GOAWAY never turns into a failure");
    assert_eq!(read_all(second).await, (200, b"second".to_vec()));
    assert_eq!(upstream.connections(), 2);
}

#[tokio::test]
async fn x53_a_goaway_while_requests_arrive_never_fails_one() {
    // A burst rides connection 1 while it goes away: every request ends in an answer.
    let upstream = FakeUpstream::start_tls_h2(|conn, number| match (conn, number) {
        (1, 1) => Step::GoAwayAfterAnswer,
        _ => Step::answer(200, "after"),
    })
    .await;
    let client = Arc::new(api_client(&upstream));
    let uri = messages(&upstream);
    let first = send(&client, post(&uri)).await;
    let mut burst = JoinSet::new();
    for _ in 0..8 {
        let client = Arc::clone(&client);
        let uri = uri.clone();
        burst.spawn(async move {
            let answer = timeout(LIMIT, client.send(post(&uri)))
                .await
                .expect("answer in time")
                .expect("a GOAWAY never turns into a failure");
            read_all(answer).await.0
        });
    }
    assert_eq!(read_all(first).await.0, 200);
    while let Some(done) = burst.join_next().await {
        assert_eq!(done.expect("task"), 200);
    }
}

#[tokio::test]
async fn x53_a_request_on_a_going_away_connection_is_sent_again() {
    // Stream 1 stays open, so connection 1 is up but takes no new stream after its GOAWAY.
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::GoAwayDuringAnswer,
        _ => Step::answer(200, "after"),
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let open = send(&client, post(&uri)).await;
    // The GOAWAY reaches the client while stream 1 is still open.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let next = timeout(LIMIT, client.send(post(&uri)))
        .await
        .expect("answer in time")
        .expect("a GOAWAY never turns into a failure");
    assert_eq!(
        next.attempts, 2,
        "the first try met the going-away connection"
    );
    assert_eq!(read_all(next).await, (200, b"after".to_vec()));
    assert_eq!(upstream.connections(), 2);
    drop(open);
}

#[tokio::test]
async fn x53_a_refused_stream_retries_on_a_new_connection() {
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::RefuseStream,
        _ => Step::answer(200, "after refusal"),
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let answer = timeout(LIMIT, client.send(post(&uri)))
        .await
        .expect("answer in time")
        .expect("a refused stream is sent again");
    assert_eq!(answer.attempts, 2);
    assert_eq!(answer.trace.conn, Conn::Fresh);
    assert_eq!(read_all(answer).await, (200, b"after refusal".to_vec()));
    assert_eq!(upstream.connections(), 2);
    assert_eq!(upstream.requests().len(), 2);
}

#[tokio::test]
async fn x53_a_burst_refused_together_rides_one_new_connection() {
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::RefuseStream,
        _ => Step::answer(200, "after refusal"),
    })
    .await;
    let client = Arc::new(api_client(&upstream));
    let uri = messages(&upstream);
    let mut burst = JoinSet::new();
    for _ in 0..8 {
        let client = Arc::clone(&client);
        let uri = uri.clone();
        burst.spawn(async move { read_all(send(&client, post(&uri)).await).await });
    }
    while let Some(done) = timeout(LIMIT, burst.join_next())
        .await
        .expect("burst in time")
    {
        assert_eq!(done.expect("task"), (200, b"after refusal".to_vec()));
    }
    assert_eq!(
        upstream.connections(),
        2,
        "the refused streams retry on one new connection"
    );
}

/// Sends one request whose stream the upstream ends before any answer head, and returns the
/// failure.
async fn fails_before_the_head(step: Step) -> FakeUpstream {
    let upstream = FakeUpstream::start_tls_h2(move |_, _| step.clone()).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let failure = timeout(LIMIT, client.send(post(&uri)))
        .await
        .expect("the call ends")
        .err()
        .expect("the failure is final");
    assert!(!failure.client_closed);
    upstream
}

#[tokio::test]
async fn x53_a_stream_reset_for_another_reason_is_final() {
    let upstream = fails_before_the_head(Step::ResetStream).await;
    assert_eq!(
        upstream.requests().len(),
        1,
        "the request is never sent twice"
    );
    assert_eq!(upstream.connections(), 1);
}

#[tokio::test]
async fn x53_a_stream_a_goaway_covers_is_final() {
    let upstream = fails_before_the_head(Step::GoAwayCoveringThenClose).await;
    assert_eq!(
        upstream.requests().len(),
        1,
        "the request is never sent twice"
    );
    assert_eq!(upstream.connections(), 1);
}

#[tokio::test]
async fn x53_a_protocol_error_from_the_upstream_is_final() {
    // The upstream breaks the protocol after reading the request: the client's own h2 ends the
    // connection with a GOAWAY of its own, which says nothing about whether the request ran.
    let upstream = FakeUpstream::start_tls_h2_broken_frame().await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let failure = timeout(LIMIT, client.send(post(&uri)))
        .await
        .expect("the call ends")
        .err()
        .expect("a protocol error is final");
    assert!(!failure.client_closed);
    assert_eq!(
        upstream.requests().len(),
        1,
        "the request is never sent twice"
    );
    assert_eq!(upstream.connections(), 1);
}

fn patterned(len: usize) -> Bytes {
    (0..len as u64)
        .map(|at| (at ^ (at >> 8)) as u8)
        .collect::<Vec<u8>>()
        .into()
}

#[tokio::test]
async fn x53_a_refused_stream_with_a_body_past_the_prefix_is_final() {
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::RefuseStream,
        _ => Step::answer(200, "a second attempt"),
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let data = patterned(3 * MIB);
    let body = StreamedBody::new(data.len() as u64);
    let routing = body.hold();
    let filler = {
        let body = Arc::clone(&body);
        let data = data.clone();
        tokio::spawn(async move {
            let mut at = 0;
            while at < data.len() {
                let end = (at + 64 * KIB).min(data.len());
                body.push(data.slice(at..end)).await;
                at = end;
            }
        })
    };
    let request = UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), &uri, data.len() as u64),
        url: uri.clone(),
        body: RequestBody::Streamed(body),
    };
    let failure = timeout(LIMIT, client.send(request))
        .await
        .expect("the call ends")
        .err()
        .expect("a body that cannot replay keeps the refusal");
    drop(routing);
    filler.abort();
    assert!(!failure.client_closed);
    assert_eq!(upstream.connections(), 1, "no second attempt");
    assert_eq!(upstream.requests().len(), 1);
}

#[tokio::test]
async fn x53_a_stream_that_sent_a_byte_is_never_retried() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| {
        Step::sse_then_cut(vec!["data: a\n\n".to_string()], Duration::from_millis(50))
    })
    .await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let answer = send(&client, post(&uri)).await;
    assert_eq!(answer.status.as_u16(), 200);
    let read = timeout(LIMIT, answer.body.collect())
        .await
        .expect("the body ends in time");
    assert!(read.is_err(), "the reset reaches the reader");
    assert_eq!(upstream.connections(), 1, "no second attempt");
    assert_eq!(upstream.requests().len(), 1);
}

#[tokio::test]
async fn x53_an_idle_dead_connection_is_not_reused() {
    let upstream = FakeUpstream::start_tls_h2(|conn, _| match conn {
        1 => Step::AnswerThenGoSilent,
        _ => Step::answer(200, "fresh"),
    })
    .await;
    let client = api_client(&upstream)
        .with_h2_keep_alive(Duration::from_millis(100), Duration::from_millis(200));
    let uri = messages(&upstream);
    assert_eq!(
        read_all(send(&client, post(&uri)).await).await,
        (200, b"ok".to_vec())
    );
    // The silent connection stops answering pings and leaves the pool.
    timeout(Duration::from_secs(5), async {
        while client.idle_sockets(&uri) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("keep-alive finds the dead connection");
    let next = send(&client, post(&uri)).await;
    assert_eq!(next.trace.conn, Conn::Fresh);
    assert_eq!(read_all(next).await, (200, b"fresh".to_vec()));
    assert_eq!(upstream.connections(), 2);
}

#[tokio::test]
async fn x53_a_stalled_h2_handshake_gives_up() {
    let upstream = FakeUpstream::start_tls_h2_silent().await;
    let client =
        Arc::new(api_client(&upstream).with_h2_handshake_deadline(Duration::from_millis(300)));
    let uri = messages(&upstream);
    // A cold burst: one request leads the dial, the others wait on it, then dial for themselves.
    let started = Instant::now();
    let mut burst = JoinSet::new();
    for _ in 0..3 {
        let client = Arc::clone(&client);
        let uri = uri.clone();
        burst.spawn(async move {
            timeout(LIMIT, client.send(post(&uri)))
                .await
                .expect("the request ends in time")
                .err()
                .expect("a silent handshake fails")
        });
    }
    while let Some(done) = burst.join_next().await {
        let failure = done.expect("task");
        assert_eq!(failure.code, FailureCode::ETimedOut);
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the handshake deadline holds: {:?}",
        started.elapsed()
    );
    let warmed = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("a pre-dial gives up in time");
    assert!(matches!(warmed, WarmEnd::Skipped));
}

#[tokio::test]
async fn x53_a_second_pre_dial_of_an_h2_host_does_not_dial() {
    let upstream = FakeUpstream::start_tls_h2(|_, _| Step::answer(200, "ok")).await;
    let client = api_client(&upstream);
    let uri = messages(&upstream);
    let first = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("warm in time");
    assert!(matches!(first, WarmEnd::Pooled));
    let second = timeout(LIMIT, client.warm(&uri))
        .await
        .expect("warm in time");
    assert!(matches!(second, WarmEnd::Skipped));
    assert_eq!(upstream.connections(), 1);
}
