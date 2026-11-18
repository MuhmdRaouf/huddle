//! X124: the request body buffer never grows past the announced length.
//!
//! A counting allocator tracks live bytes (allocated minus freed, on every thread).

use huddle_router::server::{
    BODY_LIMIT, Handler, ServerLimits, anthropic_error, bind, receive, serve,
};
use hyper::body::Bytes;
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(new_size as isize - layout.size() as isize, Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// The tests share one allocator, so they run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type Got = Arc<tokio::sync::Mutex<Vec<Bytes>>>;

// The handler keeps the delivered `Bytes`, so the buffer's whole allocation stays live.
fn receiving(got: Got) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        let got = got.clone();
        Box::pin(async move {
            match receive(req, BODY_LIMIT).await {
                Ok((_parts, body)) => {
                    got.lock().await.push(body);
                    anthropic_error(StatusCode::OK, "ok", "received")
                }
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

fn head(announced: u64) -> String {
    format!("POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\ncontent-length: {announced}\r\n\r\n")
}

/// Writes `bytes`, failing the test when the server stops reading for 5 s.
async fn send(s: &mut TcpStream, bytes: &[u8]) {
    tokio::time::timeout(Duration::from_secs(5), s.write_all(bytes))
        .await
        .expect("write in time")
        .expect("write");
}

async fn answered_200(s: &mut TcpStream) {
    let mut out = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(20), s.read_exact(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"));
}

/// Sends `len` bytes with an honest length in 16 KiB writes; returns the live growth once the
/// handler holds the delivered body.
async fn growth_for(len: usize) -> isize {
    let got: Got = Arc::default();
    let port = start(receiving(got.clone())).await;
    let body: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let before = LIVE.load(Relaxed);
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(head(len as u64).as_bytes())
        .await
        .expect("head");
    for chunk in body.chunks(16 * 1024) {
        send(&mut s, chunk).await;
    }
    answered_200(&mut s).await;
    let grown = LIVE.load(Relaxed) - before;
    let got = got.lock().await;
    assert_eq!(got.len(), 1);
    assert!(got[0][..] == body[..], "the delivered body differs");
    grown
}

#[tokio::test]
async fn x124_a_33_mib_body_holds_at_most_its_length_plus_one_chunk() {
    let _serial = SERIAL.lock().await;
    let len = 33 * 1024 * 1024;
    let grown = growth_for(len).await;
    assert!(
        grown <= (len + 1024 * 1024) as isize,
        "a {len} byte body held {grown} bytes"
    );
}

#[tokio::test]
async fn x124_a_16_mib_body_holds_at_most_its_length_plus_one_chunk() {
    let _serial = SERIAL.lock().await;
    let len = 16 * 1024 * 1024;
    let grown = growth_for(len).await;
    assert!(
        grown <= (len + 1024 * 1024) as isize,
        "a {len} byte body held {grown} bytes"
    );
}

#[tokio::test]
async fn x124_a_body_with_no_length_still_arrives_whole() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(got.clone())).await;
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(
        b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\ntransfer-encoding: chunked\r\n\r\n",
    )
    .await
    .expect("head");
    let mut want = Vec::new();
    for i in 0..192u32 {
        let chunk: Vec<u8> = (0..16 * 1024).map(|j| ((i + j) % 251) as u8).collect();
        s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await
            .expect("size");
        send(&mut s, &chunk).await;
        send(&mut s, b"\r\n").await;
        want.extend_from_slice(&chunk);
    }
    s.write_all(b"0\r\n\r\n").await.expect("end");
    answered_200(&mut s).await;
    let got = got.lock().await;
    assert_eq!(got.len(), 1);
    assert!(got[0][..] == want[..], "the delivered body differs");
}

#[tokio::test]
async fn x124_a_small_body_still_arrives_whole() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(got.clone())).await;
    let body: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(head(body.len() as u64).as_bytes())
        .await
        .expect("head");
    send(&mut s, &body).await;
    answered_200(&mut s).await;
    let got = got.lock().await;
    assert_eq!(got.len(), 1);
    assert!(got[0][..] == body[..], "the delivered body differs");
}
