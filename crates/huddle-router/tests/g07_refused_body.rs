//! G07: a client that is still sending its body when the router refuses it reads the 413.

use huddle_router::discard::{DISCARD_SLACK, DISCARD_TIME, discard};
use huddle_router::server::{Handler, ServerLimits, anthropic_error, bind, receive, serve};
use hyper::body::{Body, Bytes, Frame, Incoming};
use hyper::{Request, StatusCode};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const LIMIT: u64 = 128 * 1024;

fn receiving(limit: u64) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        Box::pin(async move {
            match receive(req, limit).await {
                Ok(_) => anthropic_error(StatusCode::OK, "ok", "received"),
                Err(resp) => resp,
            }
        })
    })
}

async fn start(handler: Handler) -> u16 {
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    port
}

/// The client writes the whole over-limit body first and reads only after: the forced order of
/// a real SDK upload. The 413 must reach it every time, never a reset in its place.
#[tokio::test]
async fn g07_a_client_still_sending_reads_the_413() {
    let port = start(receiving(LIMIT)).await;
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let body = vec![b'x'; 160 * 1024];
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&body).await.expect("the whole body is written");
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out))
        .await
        .expect("answer in time")
        .expect("the 413 is read, not a reset");
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 413"), "got {text}");
    assert!(text.contains("request_too_large"), "got {text}");
}

const CHUNK: usize = 8 * 1024;

/// A client that never stops sending: a frame at every poll.
struct Endless;

impl Body for Endless {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&[b'x'; CHUNK])))))
    }
}

/// A client that never stops sending, one small frame every 5 ms.
struct Trickle(Pin<Box<tokio::time::Sleep>>);

impl Body for Trickle {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.0.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(()) => {
                let next = tokio::time::Instant::now() + Duration::from_millis(5);
                self.0.as_mut().reset(next);
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"x")))))
            }
        }
    }
}

#[test]
fn g07_the_bounds_are_the_limit_plus_64_kib_and_2_s() {
    assert_eq!(DISCARD_SLACK, 64 * 1024);
    assert_eq!(DISCARD_TIME, Duration::from_secs(2));
}

#[tokio::test]
async fn g07_the_discard_stops_at_its_byte_bound() {
    let bound = LIMIT + DISCARD_SLACK;
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        discard(Endless, bound, Duration::from_secs(10)),
    )
    .await
    .expect("the byte bound ends an endless body");
    assert!(read >= bound, "stopped early at {read}");
    assert!(read < bound + CHUNK as u64, "read {read} past the bound");
}

#[tokio::test]
async fn g07_the_discard_stops_at_its_time_bound() {
    let started = Instant::now();
    let sleep = Box::pin(tokio::time::sleep(Duration::ZERO));
    let read = discard(Trickle(sleep), u64::MAX, Duration::from_millis(100)).await;
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(100), "ended early: {took:?}");
    assert!(
        took < Duration::from_secs(5),
        "the time bound did not end it: {took:?}"
    );
    assert!(read > 0 && read < 1000, "read {read}");
}
