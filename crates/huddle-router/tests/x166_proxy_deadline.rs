//! X166: a request dialled through an upstream proxy gives the proxy a deadline to answer CONNECT,
//! and fails the way a direct dial timeout fails.

use huddle_config::env::Env;
use huddle_router::dial::CONNECT_ANSWER_DEADLINE;
use huddle_router::upstream::{
    ProxyTarget, RequestBody, UpstreamClient, UpstreamConfig, UpstreamRequest, dial_tunnel,
    forward_headers,
};
use hyper::body::Bytes;
use hyper::{HeaderMap, Method, Uri};
use rustls::RootCertStore;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ANSWER: Duration = Duration::from_millis(300);

/// A proxy that accepts every connection and never answers.
async fn silent_proxy() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });
    port
}

fn client(proxy_port: u16) -> UpstreamClient {
    let env = Env::with(&[("HTTPS_PROXY", &format!("http://127.0.0.1:{proxy_port}"))]);
    UpstreamClient::new(UpstreamConfig {
        env,
        roots: RootCertStore::empty(),
        idle: Duration::from_secs(600),
    })
    .with_proxy_answer_deadline(ANSWER)
}

fn request() -> UpstreamRequest {
    let url: Uri = "https://api.z.ai/v1/messages".parse().expect("uri");
    UpstreamRequest {
        method: Method::POST,
        headers: forward_headers(&HeaderMap::new(), &url, 2),
        url,
        body: RequestBody::Whole(Bytes::from_static(b"{}")),
    }
}

#[tokio::test]
async fn x166_a_proxy_that_never_answers_connect_fails_the_request_in_time() {
    let client = client(silent_proxy().await);
    let started = Instant::now();
    let sent = tokio::time::timeout(Duration::from_secs(3), client.send(request()))
        .await
        .expect("a silent proxy fails the request within 3 s");
    let Err(failure) = sent else {
        panic!("the request must fail");
    };
    assert!(started.elapsed() >= ANSWER, "the deadline was not waited");
    assert_eq!(failure.code.as_str(), "ETIMEDOUT");
    let line = failure.trace.line();
    assert!(line.contains("phase=connect"), "{line}");
    assert!(line.contains("target=api"), "{line}");
    assert!(!line.contains("api.z.ai"), "{line}");
    assert!(!line.contains("127.0.0.1"), "{line}");
}

#[tokio::test]
async fn x166_a_slow_but_answering_proxy_still_works() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await;
            std::future::pending::<()>().await;
        }
    });
    let proxy = ProxyTarget {
        host: "127.0.0.1".into(),
        port,
        user: None,
    };
    let started = Instant::now();
    let tunnel = dial_tunnel(&proxy, "api.z.ai", 443, CONNECT_ANSWER_DEADLINE).await;
    assert!(tunnel.is_ok(), "{:?}", tunnel.err());
    assert!(started.elapsed() >= Duration::from_secs(2));
}
