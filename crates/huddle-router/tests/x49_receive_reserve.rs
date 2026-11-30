//! X49: `receive` holds only the bytes that have arrived, not the announced length.
//!
//! A counting allocator tracks live bytes (allocated minus freed, on every thread).

use huddle_router::server::{
    BODY_LIMIT, Handler, ServerLimits, anthropic_error, bind, receive, serve,
};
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

type Got = Arc<tokio::sync::Mutex<Vec<Vec<u8>>>>;

fn receiving(limit: u64, got: Got) -> Handler {
    Arc::new(move |req: Request<Incoming>| {
        let got = got.clone();
        Box::pin(async move {
            match receive(req, limit).await {
                Ok((_parts, body)) => {
                    got.lock().await.push(body.to_vec());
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

#[tokio::test]
async fn x49_an_announced_length_reserves_nothing_up_front() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(BODY_LIMIT, got)).await;
    let before = LIVE.load(Relaxed);
    let mut clients = Vec::new();
    for _ in 0..20 {
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        s.write_all(head(BODY_LIMIT).as_bytes())
            .await
            .expect("head");
        s.write_all(&[b'x'; 1024]).await.expect("body");
        clients.push(s);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let grown = LIVE.load(Relaxed) - before;
    assert!(
        grown < 16 * 1024 * 1024,
        "20 held connections pinned {grown} bytes"
    );
    drop(clients);
}

#[tokio::test]
async fn x49_a_body_of_1_mib_still_arrives_whole() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(BODY_LIMIT, got.clone())).await;
    let body: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(head(body.len() as u64).as_bytes())
        .await
        .expect("head");
    for chunk in body.chunks(16 * 1024) {
        s.write_all(chunk).await.expect("chunk");
    }
    let mut out = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"));
    let got = got.lock().await;
    assert_eq!(got.len(), 1);
    assert!(got[0] == body, "the delivered body differs");
}

#[tokio::test]
async fn x49_a_body_over_the_limit_is_still_413() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(128 * 1024, got.clone())).await;
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let body = vec![b'x'; 200 * 1024];
    s.write_all(head(body.len() as u64).as_bytes())
        .await
        .expect("head");
    s.write_all(&body).await.expect("body");
    let mut out = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 413"));
    assert!(got.lock().await.is_empty());
}

#[tokio::test]
async fn s64_an_announced_length_over_the_limit_is_413_before_any_body_byte() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(128 * 1024, got.clone())).await;
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    // The head alone announces a body past the limit; no body byte is ever sent.
    s.write_all(head(200 * 1024).as_bytes())
        .await
        .expect("head");
    let mut out = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut out))
        .await
        .expect("the 413 comes without waiting for the body")
        .expect("read");
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 413"));
    assert!(got.lock().await.is_empty());
}

#[tokio::test]
async fn x49_a_chunked_body_still_arrives_whole() {
    let _serial = SERIAL.lock().await;
    let got: Got = Arc::default();
    let port = start(receiving(BODY_LIMIT, got.clone())).await;
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(
        b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\ntransfer-encoding: chunked\r\n\r\n",
    )
    .await
    .expect("head");
    let mut want = Vec::new();
    for i in 0..8u8 {
        let chunk = vec![i; 10_000];
        s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await
            .expect("size");
        s.write_all(&chunk).await.expect("chunk");
        s.write_all(b"\r\n").await.expect("crlf");
        want.extend_from_slice(&chunk);
    }
    s.write_all(b"0\r\n\r\n").await.expect("end");
    let mut out = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 200"));
    let got = got.lock().await;
    assert_eq!(got.len(), 1);
    assert!(got[0] == want, "the delivered body differs");
}
