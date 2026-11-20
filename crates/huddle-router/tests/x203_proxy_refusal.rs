//! X203: the error for a refused proxy CONNECT names the status and never the target host.

use huddle_router::dial::CONNECT_ANSWER_DEADLINE;
use huddle_router::upstream::{ProxyTarget, dial_tunnel};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn x203_a_refused_connect_error_names_no_host() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
        }
    });
    let proxy = ProxyTarget {
        host: "127.0.0.1".into(),
        port,
        user: None,
    };
    let opened = tokio::time::timeout(
        Duration::from_secs(5),
        dial_tunnel(&proxy, "api.z.ai", 443, CONNECT_ANSWER_DEADLINE),
    )
    .await
    .expect("a refusing proxy answers at once");
    let Err(error) = opened else {
        panic!("a 403 must fail the tunnel");
    };
    let text = error.to_string();
    assert!(text.contains("403"), "{text}");
    assert!(!text.contains("api.z.ai"), "{text}");
    assert!(!text.contains("443"), "{text}");
}
