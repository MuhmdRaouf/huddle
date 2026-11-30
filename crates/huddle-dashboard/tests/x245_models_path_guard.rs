//! X245: `/huddle-router/models` reaches the admin handler only from the dashboard page, on the
//! loopback or through a configured dashboard host: a GET (the list read) and a JSON POST (the
//! pick write). Every other request to the path is refused by the entry and never forwarded.

use huddle_router::server::{
    EntryCtx, Handler, MODELS_PATH, ServerLimits, bind, entry_handler, full_body, serve,
};
use hyper::Request;
use hyper::Response;
use hyper::body::Incoming;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const DASHBOARD_HOST: &str = "hub.example";

fn counting(tag: &'static str, seen: Arc<AtomicUsize>) -> Handler {
    Arc::new(move |_req: Request<Incoming>| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.fetch_add(1, Ordering::SeqCst);
            Response::new(full_body(tag))
        })
    })
}

struct Rig {
    port: u16,
    admin: Arc<AtomicUsize>,
    forwards: Arc<AtomicUsize>,
}

async fn entry() -> Rig {
    entry_on(true).await
}

/// The entry with the Host guard's port set, or with none (`with_port` false).
async fn entry_on(with_port: bool) -> Rig {
    let admin = Arc::new(AtomicUsize::new(0));
    let forwards = Arc::new(AtomicUsize::new(0));
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handler = entry_handler(Arc::new(EntryCtx {
        port: with_port.then_some(port),
        connect: counting("connect", Arc::default()),
        forward: counting("forward", forwards.clone()),
        providers: Arc::new(Vec::new),
        fds: Arc::default(),
        history: None,
        admin: Some(counting("admin", admin.clone())),
        dashboard_hosts: Arc::new(|| vec![DASHBOARD_HOST.to_string()]),
        config_faults: Arc::new(Vec::new),
    }));
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        port,
        admin,
        forwards,
    }
}

async fn raw(port: u16, req: String) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    s.write_all(req.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn req(method: &str, host: &str, extra: &str) -> String {
    let body = r#"{"provider":"zai","chosen":[]}"#;
    format!(
        "{method} {MODELS_PATH} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn get(host: &str, extra: &str) -> String {
    format!(
        "GET {MODELS_PATH}?provider=zai HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra}\r\n"
    )
}

fn body_of(resp: &str) -> &str {
    resp.split("\r\n\r\n").nth(1).unwrap_or("")
}

fn local(rig: &Rig) -> String {
    format!("127.0.0.1:{}", rig.port)
}

fn json_from(origin: &str) -> String {
    format!("Origin: {origin}\r\nContent-Type: application/json\r\n")
}

fn assert_refused(rig: &Rig, resp: &str, status: &str, typ: &str, message: &str) {
    assert!(resp.starts_with(&format!("HTTP/1.1 {status}")), "{resp}");
    assert_eq!(
        body_of(resp),
        format!(r#"{{"type":"error","error":{{"type":"{typ}","message":"{message}"}}}}"#)
    );
    assert_eq!(rig.admin.load(Ordering::SeqCst), 0, "admin reached: {resp}");
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0, "forwarded: {resp}");
}

fn assert_only_get_and_post(rig: &Rig, resp: &str, method: &str) {
    assert!(
        resp.to_ascii_lowercase()
            .contains("\r\nallow: get, post\r\n"),
        "{method}: {resp}"
    );
    assert_refused(
        rig,
        resp,
        "405",
        "invalid_request_error",
        "huddle-router router: only GET and POST",
    );
}

#[tokio::test]
async fn x245_a_local_json_post_reaches_the_admin_handler() {
    let rig = entry().await;
    for origin in [
        format!("http://127.0.0.1:{}", rig.port),
        format!("http://LOCALHOST:{}", rig.port),
        format!("http://[::1]:{}", rig.port),
    ] {
        let extra = format!(
            "{}Sec-Fetch-Site: same-origin\r\n",
            json_from(&origin).replace("application/json", "application/json; charset=utf-8")
        );
        let resp = raw(rig.port, req("POST", &local(&rig), &extra)).await;
        assert_eq!(body_of(&resp), "admin", "{origin}: {resp}");
    }
    assert_eq!(rig.admin.load(Ordering::SeqCst), 3);
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn x245_a_dashboard_host_with_a_port_is_421() {
    let rig = entry().await;
    let origin = format!("https://{DASHBOARD_HOST}");
    let host = format!("{DASHBOARD_HOST}:{}", rig.port);
    for method in ["POST", "GET"] {
        let resp = raw(rig.port, req(method, &host, &json_from(&origin))).await;
        assert_refused(
            &rig,
            &resp,
            "421",
            "invalid_request_error",
            "huddle-router router: wrong Host",
        );
    }
}

#[tokio::test]
async fn x245_a_dashboard_host_with_a_loopback_origin_is_refused() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for method in ["POST", "GET"] {
        let resp = raw(rig.port, req(method, DASHBOARD_HOST, &json_from(&origin))).await;
        assert_refused(
            &rig,
            &resp,
            "403",
            "permission_error",
            "huddle-router router: wrong Origin",
        );
    }
}

#[tokio::test]
async fn p6_a_dashboard_host_with_its_https_origin_reaches_the_admin_handler() {
    let rig = entry().await;
    let origin = format!("https://{DASHBOARD_HOST}");
    let post = format!("{}Sec-Fetch-Site: same-origin\r\n", json_from(&origin));
    let resp = raw(rig.port, req("POST", DASHBOARD_HOST, &post)).await;
    assert_eq!(body_of(&resp), "admin", "{resp}");
    let resp = raw(rig.port, get(DASHBOARD_HOST, "")).await;
    assert_eq!(body_of(&resp), "admin", "{resp}");
    assert_eq!(rig.admin.load(Ordering::SeqCst), 2);
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn x245_no_origin_is_refused() {
    let rig = entry().await;
    let extra = "Content-Type: application/json\r\n";
    let resp = raw(rig.port, req("POST", &local(&rig), extra)).await;
    assert_refused(
        &rig,
        &resp,
        "403",
        "permission_error",
        "huddle-router router: wrong Origin",
    );
}

#[tokio::test]
async fn x245_a_dashboard_host_origin_is_refused() {
    let rig = entry().await;
    for origin in [
        format!("https://{DASHBOARD_HOST}"),
        format!("http://{DASHBOARD_HOST}:{}", rig.port),
        format!("https://127.0.0.1:{}", rig.port),
        "http://127.0.0.1:1".to_string(),
        "null".to_string(),
    ] {
        let resp = raw(rig.port, req("POST", &local(&rig), &json_from(&origin))).await;
        assert_refused(
            &rig,
            &resp,
            "403",
            "permission_error",
            "huddle-router router: wrong Origin",
        );
    }
}

#[tokio::test]
async fn x245_cross_site_is_refused() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for site in ["cross-site", "same-site", "none"] {
        let extra = format!("{}Sec-Fetch-Site: {site}\r\n", json_from(&origin));
        let resp = raw(rig.port, req("POST", &local(&rig), &extra)).await;
        assert_refused(
            &rig,
            &resp,
            "403",
            "permission_error",
            "huddle-router router: cross-site read",
        );
    }
}

#[tokio::test]
async fn x245_a_delete_is_405() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for method in ["DELETE", "PATCH", "OPTIONS"] {
        let resp = raw(rig.port, req(method, &local(&rig), &json_from(&origin))).await;
        assert_only_get_and_post(&rig, &resp, method);
    }
}

#[tokio::test]
async fn x245_a_put_is_405_with_allow() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    let extra = format!("{}Sec-Fetch-Site: same-origin\r\n", json_from(&origin));
    let resp = raw(rig.port, req("PUT", &local(&rig), &extra)).await;
    assert_only_get_and_post(&rig, &resp, "PUT");
}

#[tokio::test]
async fn x245_a_local_get_reaches_the_admin_handler() {
    let rig = entry().await;
    let origins = [
        None,
        Some(format!("http://127.0.0.1:{}", rig.port)),
        Some(format!("http://LOCALHOST:{}", rig.port)),
        Some(format!("http://[::1]:{}", rig.port)),
    ];
    for origin in &origins {
        for site in [None, Some("same-origin")] {
            let mut extra = String::new();
            if let Some(origin) = origin {
                extra.push_str(&format!("Origin: {origin}\r\n"));
            }
            if let Some(site) = site {
                extra.push_str(&format!("Sec-Fetch-Site: {site}\r\n"));
            }
            let resp = raw(rig.port, get(&local(&rig), &extra)).await;
            assert!(
                resp.starts_with("HTTP/1.1 200"),
                "{origin:?} {site:?}: {resp}"
            );
            assert_eq!(body_of(&resp), "admin", "{origin:?} {site:?}: {resp}");
        }
    }
    assert_eq!(rig.admin.load(Ordering::SeqCst), origins.len() * 2);
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn x245_a_cross_site_get_is_refused() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for site in ["cross-site", "same-site", "none"] {
        for with_origin in [true, false] {
            let mut extra = String::new();
            if with_origin {
                extra.push_str(&format!("Origin: {origin}\r\n"));
            }
            extra.push_str(&format!("Sec-Fetch-Site: {site}\r\n"));
            let resp = raw(rig.port, get(&local(&rig), &extra)).await;
            assert_refused(
                &rig,
                &resp,
                "403",
                "permission_error",
                "huddle-router router: cross-site read",
            );
        }
    }
    for origin in [
        format!("https://{DASHBOARD_HOST}"),
        format!("http://{DASHBOARD_HOST}:{}", rig.port),
        "https://evil.example".to_string(),
        "null".to_string(),
    ] {
        let extra = format!("Origin: {origin}\r\n");
        let resp = raw(rig.port, get(&local(&rig), &extra)).await;
        assert_refused(
            &rig,
            &resp,
            "403",
            "permission_error",
            "huddle-router router: wrong Origin",
        );
    }
}

#[tokio::test]
async fn x245_a_non_json_post_is_415() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for typ in [
        None,
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
    ] {
        let extra = match typ {
            Some(t) => format!("Origin: {origin}\r\nContent-Type: {t}\r\n"),
            None => format!("Origin: {origin}\r\n"),
        };
        let resp = raw(rig.port, req("POST", &local(&rig), &extra)).await;
        assert_refused(
            &rig,
            &resp,
            "415",
            "invalid_request_error",
            "huddle-router router: JSON only",
        );
    }
}

#[tokio::test]
async fn x245_the_path_is_never_forwarded() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    let dashboard = format!("{DASHBOARD_HOST}:{}", rig.port);
    let cases = [
        req("POST", &dashboard, &json_from(&origin)),
        req("POST", &local(&rig), "Content-Type: application/json\r\n"),
        req("POST", &local(&rig), &json_from("https://hub.example")),
        req(
            "POST",
            &local(&rig),
            &format!("{}Sec-Fetch-Site: cross-site\r\n", json_from(&origin)),
        ),
        req("GET", &local(&rig), &json_from(&origin)),
        req("POST", &local(&rig), &format!("Origin: {origin}\r\n")),
        req("POST", &local(&rig), &json_from(&origin)),
        req("PUT", &local(&rig), &json_from(&origin)),
        get(&dashboard, ""),
        get(&local(&rig), "Sec-Fetch-Site: cross-site\r\n"),
        get(&local(&rig), ""),
    ];
    for case in cases {
        let _ = raw(rig.port, case).await;
    }
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0);
    assert_eq!(rig.admin.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn x245_with_no_port_the_path_is_refused() {
    let rig = entry_on(false).await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    let post = format!("{}Sec-Fetch-Site: same-origin\r\n", json_from(&origin));
    for case in [req("POST", &local(&rig), &post), get(&local(&rig), "")] {
        let resp = raw(rig.port, case).await;
        assert_refused(
            &rig,
            &resp,
            "403",
            "permission_error",
            "huddle-router router: wrong Origin",
        );
    }
}

#[tokio::test]
async fn x248_a_lookalike_origin_is_refused() {
    let rig = entry().await;
    for origin in [
        "http://localhost.evil.com".to_string(),
        "http://127.0.0.1.evil.com".to_string(),
        format!("http://127.0.0.1:{}.evil.com", rig.port),
    ] {
        for method in ["POST", "GET"] {
            let resp = raw(rig.port, req(method, &local(&rig), &json_from(&origin))).await;
            assert_refused(
                &rig,
                &resp,
                "403",
                "permission_error",
                "huddle-router router: wrong Origin",
            );
        }
    }
}

#[tokio::test]
async fn x248_a_multipart_or_text_post_is_415() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    for typ in [
        "multipart/form-data; boundary=x",
        "text/plain; application/json",
    ] {
        let extra = format!("Origin: {origin}\r\nContent-Type: {typ}\r\n");
        let resp = raw(rig.port, req("POST", &local(&rig), &extra)).await;
        assert_refused(
            &rig,
            &resp,
            "415",
            "invalid_request_error",
            "huddle-router router: JSON only",
        );
    }
}

#[tokio::test]
async fn x248_an_uppercase_json_type_is_accepted() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    let extra = json_from(&origin).replace("application/json", "APPLICATION/JSON");
    let resp = raw(rig.port, req("POST", &local(&rig), &extra)).await;
    assert_eq!(body_of(&resp), "admin", "{resp}");
    assert_eq!(rig.admin.load(Ordering::SeqCst), 1);
    assert_eq!(rig.forwards.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn x248_a_rebinding_host_is_421() {
    let rig = entry().await;
    let origin = format!("http://127.0.0.1:{}", rig.port);
    let host = format!("evil.example:{}", rig.port);
    for case in [req("POST", &host, &json_from(&origin)), get(&host, "")] {
        let resp = raw(rig.port, case).await;
        assert_refused(
            &rig,
            &resp,
            "421",
            "invalid_request_error",
            "huddle-router router: wrong Host",
        );
    }
}
