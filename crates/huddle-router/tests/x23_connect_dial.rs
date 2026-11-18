use huddle_config::env::Env;
use huddle_router::connect::{ConnectCtx, DialFn, TUNNEL_IDLE, TunnelTracker, connect_handler};
use huddle_router::server::{ServerLimits, bind, serve};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const TARGET: &str = "secret-host.example:443";

async fn router(dial: Option<DialFn>, lines: Arc<Mutex<Vec<String>>>) -> u16 {
    let ctx = Arc::new(ConnectCtx {
        idle: TUNNEL_IDLE,
        log: Arc::new(move |l| lines.lock().expect("lines").push(l)),
        env: Env::with(&[]),
        dial,
        tunnels: TunnelTracker::new(),
        decrypt: None,
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        let _keep = _tx;
        serve(listener, connect_handler(ctx), ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    port
}

async fn head_of(port: u16, target: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut byte))
            .await
            .expect("head within 5 s")
            .expect("read");
        if n == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

#[tokio::test]
async fn x23_a_failed_blind_dial_line_names_target_and_family_not_the_host() {
    let refused: DialFn = Arc::new(|_target: String| {
        Box::pin(async move { Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)) })
    });
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let port = router(Some(refused), lines.clone()).await;
    let head = head_of(port, TARGET).await;
    assert!(head.starts_with("HTTP/1.1 502"), "{head}");
    let lines = lines.lock().expect("lines").clone();
    assert_eq!(
        lines,
        vec![
            "CONNECT -> 502 error ECONNREFUSED phase=connect peer=- conn=fresh target=other family=-"
                .to_owned()
        ]
    );
    assert!(!lines[0].contains("secret-host"));
}

#[tokio::test]
async fn x23_a_name_that_resolves_only_to_this_machine_is_still_refused() {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let port = router(None, lines).await;
    // `app.localhost` names this machine by its suffix: the refusal comes before any lookup.
    let head = head_of(port, "app.localhost:443").await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
}
