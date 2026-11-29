//! X111: `GET /huddle-router/text?capture=<N>` serves one captured request's stored text as a
//! dashboard read: loopback and listed dashboard hosts, GET only, no-store, Origin checked.

mod admin_support;

use huddle_config::{env::Env, paths::Paths};
use huddle_dashboard::dashboard::DashboardInputs;
use huddle_history::{Hash, History, Row, StoredPart, StoredText, TextStore, text_path};
use huddle_router::{
    capture::zip::pack,
    dispatch::{Router, RouterConfig},
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

const CANARY: &str = "CANARY-x111-prompt-text";
const DASHBOARD_HOST: &str = "hub.example.test";
const MARKUP: &str = "<img src=x onerror=alert(1)>";
const HISTORY_MODEL: &str = "x155-history-model";

struct Rig {
    _home: TempHome,
    port: u16,
    text_db: PathBuf,
    lines: Arc<Mutex<Vec<String>>>,
    _stop: watch::Sender<bool>,
}

fn hash(byte: u8) -> Hash {
    [byte; 32]
}

fn seed(db: &std::path::Path) {
    let mut store = TextStore::open(db).expect("open");
    store
        .put(&StoredText {
            capture: 7,
            at_ms: 1_000,
            system: vec![hash(1)],
            tools: vec![hash(2)],
            messages: vec![hash(3), hash(4)],
            answer: vec![hash(5)],
            flags: 3,
            parts: vec![
                (hash(1), StoredPart::plain(b"system text".to_vec())),
                (hash(2), StoredPart::plain(b"tools text".to_vec())),
                (hash(3), StoredPart::plain(CANARY.as_bytes().to_vec())),
                (hash(4), StoredPart::plain(vec![b'o', b'k', 0xff])),
                (hash(5), StoredPart::plain(b"answer text".to_vec())),
            ],
        })
        .expect("put");
    store
        .put(&StoredText {
            capture: 50,
            at_ms: 2_000,
            messages: vec![hash(6)],
            parts: vec![(hash(6), StoredPart::plain(MARKUP.as_bytes().to_vec()))],
            ..StoredText::default()
        })
        .expect("put");
}

async fn rig(with_text: bool) -> Rig {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let text_db = text_path(&paths.state_dir);
    if with_text {
        seed(&text_db);
    }
    let lines = Arc::new(Mutex::new(Vec::new()));
    let log = {
        let lines = Arc::clone(&lines);
        Arc::new(move |line: String| lines.lock().expect("lines").push(line))
    };
    let history_db = home.root().join("huddle.db");
    History::open(&history_db)
        .expect("history")
        .insert(&[Row {
            at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            model: HISTORY_MODEL.to_string(),
            lane: "zai".to_string(),
            status: 200,
            dur_ms: 10,
            ..Row::default()
        }])
        .expect("insert");
    let dashboard = DashboardInputs {
        hosts: Arc::new(|| vec![DASHBOARD_HOST.to_string()]),
        text_db: text_db.clone(),
        history: Arc::new(move || History::open(&history_db).ok()),
        ..DashboardInputs::default()
    };
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new(
        RouterConfig {
            env: env.clone(),
            paths: paths.clone(),
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log,
            history: None,
            dashboard_hosts: Arc::clone(&dashboard.hosts),
            mcp: None,
        },
        &["zai".to_string()],
    );
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(Some(admin_support::admin_for(
        &router, dashboard, &env, &paths,
    )));
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget(anthropic);
    Rig {
        _home: home,
        port,
        text_db,
        lines,
        _stop: stop,
    }
}

struct Answer {
    head: String,
    body: String,
}

impl Answer {
    fn status(&self) -> u16 {
        self.head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("json body")
    }
}

async fn request(port: u16, method: &str, target: &str, host: &str, extra: &str) -> Answer {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out))
        .await
        .expect("answer in time")
        .expect("read");
    let out = String::from_utf8_lossy(&out).to_string();
    let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    Answer {
        head: head.to_string(),
        body: body.to_string(),
    }
}

async fn get_text(r: &Rig, query: &str) -> Answer {
    let host = format!("127.0.0.1:{}", r.port);
    request(
        r.port,
        "GET",
        &format!("/huddle-router/text{query}"),
        &host,
        "",
    )
    .await
}

#[tokio::test]
async fn x111_the_loopback_gets_the_stored_text() {
    let r = rig(true).await;
    let a = get_text(&r, "?capture=7").await;
    assert_eq!(a.status(), 200, "{}", a.head);
    let json = a.json();
    assert_eq!(json["system"], serde_json::json!(["system text"]));
    assert_eq!(json["tools"], serde_json::json!(["tools text"]));
    assert_eq!(
        json["messages"],
        serde_json::json!([CANARY, "ok\u{fffd}"]),
        "a part that is not UTF-8 is converted lossily"
    );
    assert_eq!(json["answer"], serde_json::json!(["answer text"]));
    assert_eq!(json["flags"], 3);
}

#[tokio::test]
async fn x111_a_listed_dashboard_host_gets_it() {
    let r = rig(true).await;
    let a = request(
        r.port,
        "GET",
        "/huddle-router/text?capture=7",
        DASHBOARD_HOST,
        &format!("Origin: https://{DASHBOARD_HOST}\r\n"),
    )
    .await;
    assert_eq!(a.status(), 200, "{}", a.head);
    assert_eq!(a.json()["system"], serde_json::json!(["system text"]));
}

#[tokio::test]
async fn x111_an_unlisted_host_is_refused() {
    let r = rig(true).await;
    let a = request(
        r.port,
        "GET",
        "/huddle-router/text?capture=7",
        "evil.example.test",
        "",
    )
    .await;
    assert_eq!(a.status(), 421, "{}", a.head);
    assert!(!a.body.contains(CANARY));
}

#[tokio::test]
async fn x111_a_foreign_origin_is_refused() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    let a = request(
        r.port,
        "GET",
        "/huddle-router/text?capture=7",
        &host,
        "Origin: https://evil.example.test\r\n",
    )
    .await;
    assert_eq!(a.status(), 403, "{}", a.head);
    assert!(!a.body.contains(CANARY));
}

#[tokio::test]
async fn x111_the_answer_is_no_store() {
    let r = rig(true).await;
    let a = get_text(&r, "?capture=7").await;
    assert!(
        a.head
            .to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{}",
        a.head
    );
    assert!(a.head.to_ascii_lowercase().contains("application/json"));
}

#[tokio::test]
async fn x111_a_post_is_refused() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    let a = request(r.port, "POST", "/huddle-router/text?capture=7", &host, "").await;
    assert_eq!(a.status(), 404, "{}", a.head);
    assert!(!a.body.contains(CANARY));
    let host = DASHBOARD_HOST;
    let a = request(r.port, "POST", "/huddle-router/text?capture=7", host, "").await;
    assert_eq!(a.status(), 421, "{}", a.head);
}

#[tokio::test]
async fn x111_a_missing_id_is_404() {
    let r = rig(true).await;
    let a = get_text(&r, "?capture=8").await;
    assert_eq!(a.status(), 404, "{}", a.head);
}

#[tokio::test]
async fn x111_a_missing_text_db_is_404_and_creates_nothing() {
    let r = rig(false).await;
    let a = get_text(&r, "?capture=7").await;
    assert_eq!(a.status(), 404, "{}", a.head);
    assert!(!r.text_db.exists(), "the read created the file");
    assert!(
        !r.text_db.parent().is_some_and(|dir| dir.exists()),
        "the read created the folder"
    );
}

#[tokio::test]
async fn x114_the_text_endpoint_refuses_a_symlinked_store() {
    let r = rig(false).await;
    let real = r.text_db.with_file_name("real.db");
    std::fs::create_dir_all(r.text_db.parent().expect("parent")).expect("dir");
    seed(&real);
    std::os::unix::fs::symlink(&real, &r.text_db).expect("symlink");
    let a = get_text(&r, "?capture=7").await;
    assert_eq!(a.status(), 500, "{}", a.head);
    assert!(!a.body.contains(CANARY), "{}", a.body);
}

#[tokio::test]
async fn x111_a_bad_capture_value_is_400() {
    let r = rig(true).await;
    for query in ["", "?capture=", "?capture=abc", "?capture=-1", "?other=7"] {
        let a = get_text(&r, query).await;
        assert_eq!(a.status(), 400, "{query}: {}", a.head);
    }
}

/// A marker that sits only in `text.db`: the text endpoint serves it, and the state, history and
/// live reads, each over a seeded history row, never do.
#[tokio::test]
async fn x111_state_live_and_history_never_hold_the_text() {
    let r = rig(true).await;
    let own = get_text(&r, "?capture=7").await;
    assert!(own.body.contains(CANARY), "the marker is readable on /text");
    let host = format!("127.0.0.1:{}", r.port);
    for path in [
        "/huddle-router/state",
        "/huddle-router/history?view=search",
        "/huddle-router/history?view=meta",
    ] {
        let a = request(r.port, "GET", path, &host, "").await;
        assert_eq!(a.status(), 200, "{path}: {}", a.head);
        assert!(a.body.len() > 2, "{path} answered nothing: {}", a.body);
        assert!(!a.body.contains(CANARY), "{path} holds the text");
    }
    let search = request(
        r.port,
        "GET",
        "/huddle-router/history?view=search",
        &host,
        "",
    )
    .await;
    assert!(
        search.body.contains(HISTORY_MODEL),
        "the seeded row is served"
    );
    // The live feed streams; read its first frame only.
    let mut stream = TcpStream::connect(("127.0.0.1", r.port))
        .await
        .expect("connect");
    stream
        .write_all(format!("GET /huddle-router/live HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut chunk = vec![0u8; 262_144];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
        .await
        .expect("live frame in time")
        .expect("read");
    let frame = String::from_utf8_lossy(&chunk[..n]).to_string();
    assert!(frame.contains("200"), "the live feed answered: {frame}");
    assert!(!frame.contains(CANARY));
}

#[tokio::test]
async fn x167_every_admin_answer_says_nosniff() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    for path in [
        "/huddle-router/state",
        "/huddle-router/history?view=meta",
        "/huddle-router/text?capture=999999",
        "/",
    ] {
        let a = request(r.port, "GET", path, &host, "").await;
        assert!(
            a.head
                .to_ascii_lowercase()
                .contains("x-content-type-options: nosniff"),
            "{path}: {}",
            a.head
        );
    }
    let mut stream = TcpStream::connect(("127.0.0.1", r.port))
        .await
        .expect("connect");
    stream
        .write_all(format!("GET /huddle-router/live HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .expect("write");
    let mut chunk = vec![0u8; 262_144];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
        .await
        .expect("live frame in time")
        .expect("read");
    let head = String::from_utf8_lossy(&chunk[..n]).to_ascii_lowercase();
    assert!(head.contains("x-content-type-options: nosniff"), "{head}");
}

/// Every answer kind of the dashboard says `nosniff`, named with its status: the gzipped page,
/// the page notice for a client that takes no gzip, and each refusal. The wrapper in
/// `Dashboard::answer` sets the header for every route, so a later route that bypasses it is
/// seen here.
#[tokio::test]
async fn x178_every_answer_kind_says_nosniff() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    for (path, extra, status) in [
        ("/", "Accept-Encoding: gzip\r\n", 200),
        ("/", "", 406),
        ("/huddle-router/state?recent_after=x", "", 400),
        ("/huddle-router/history?view=search&dur=a..b", "", 400),
        ("/huddle-router/history?view=search&zzcanary=1", "", 400),
        (
            "/huddle-router/history?view=search&limit=1&limit=2",
            "",
            400,
        ),
        ("/huddle-router/history?view=nope", "", 404),
        ("/huddle-router/text?capture=abc", "", 400),
    ] {
        let a = request(r.port, "GET", path, &host, extra).await;
        assert_eq!(a.status(), status, "{path}: {}", a.head);
        if status == 200 {
            assert!(
                a.head
                    .to_ascii_lowercase()
                    .contains("content-encoding: gzip"),
                "{path}: {}",
                a.head
            );
        }
        assert!(
            a.head
                .to_ascii_lowercase()
                .contains("x-content-type-options: nosniff"),
            "{path}: {}",
            a.head
        );
    }
    // The live feed streams; its refusal is a plain answer, read from the head only.
    let mut stream = TcpStream::connect(("127.0.0.1", r.port))
        .await
        .expect("connect");
    stream
        .write_all(
            format!("GET /huddle-router/live?recent_after=x HTTP/1.1\r\nHost: {host}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write");
    let mut chunk = vec![0u8; 262_144];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
        .await
        .expect("live frame in time")
        .expect("read");
    let head = String::from_utf8_lossy(&chunk[..n]).to_string();
    assert_eq!(head.split_whitespace().nth(1), Some("400"), "live: {head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("x-content-type-options: nosniff"),
        "live: {head}"
    );
}

/// Markup in a prompt reaches the page as JSON text and is put on it with `textContent`, so it
/// renders as characters and never runs.
#[tokio::test]
async fn x155_html_looking_text_is_served_as_json_and_rendered_inert() {
    let r = rig(true).await;
    let a = get_text(&r, "?capture=50").await;
    assert_eq!(a.json()["messages"][0], MARKUP);
    assert!(
        a.head
            .to_lowercase()
            .contains("content-type: application/json")
    );
    let page = huddle_dashboard::PAGE;
    let start = page.find("/* text:start */").expect("text section");
    let end = page.find("/* text:end */").expect("text section end");
    let section = &page[start..end];
    assert!(
        section.contains("n.textContent="),
        "text goes in with textContent"
    );
    assert!(
        !section.contains("innerHTML"),
        "the text section never writes markup"
    );
}

#[tokio::test]
async fn x112_the_answer_carries_its_time_and_nosniff() {
    let r = rig(true).await;
    let a = get_text(&r, "?capture=7").await;
    assert_eq!(a.json()["at_ms"], 1_000);
    assert_eq!(a.json()["cut"], false);
    assert!(
        a.head
            .to_ascii_lowercase()
            .contains("x-content-type-options: nosniff"),
        "{}",
        a.head
    );
}

#[tokio::test]
async fn x112_a_huge_message_is_cut_not_loaded() {
    let r = rig(true).await;
    let mut store = TextStore::open(&r.text_db).expect("open");
    let big = vec![b'x'; 5 * 1024 * 1024];
    store
        .put(&StoredText {
            capture: 8,
            at_ms: 2_000,
            messages: vec![hash(9), hash(10)],
            parts: vec![
                (hash(9), StoredPart::plain(big)),
                (hash(10), StoredPart::plain(b"tail".to_vec())),
            ],
            ..StoredText::default()
        })
        .expect("put");
    let a = get_text(&r, "?capture=8").await;
    assert_eq!(a.status(), 200, "{}", a.head);
    let json = a.json();
    let messages = json["messages"].as_array().expect("messages");
    assert_eq!(messages[0].as_str().expect("text").len(), 1024 * 1024);
    assert_eq!(messages[1], "tail");
    assert_eq!(json["cut"], true);
    assert_eq!(
        json["cuts"],
        serde_json::json!([{"in": "messages", "index": 0, "bytes": 5 * 1024 * 1024}])
    );
}

#[tokio::test]
async fn x112_a_whole_answer_stops_at_eight_mib() {
    let r = rig(true).await;
    let mut store = TextStore::open(&r.text_db).expect("open");
    let parts: Vec<(Hash, StoredPart)> = (20u8..30)
        .map(|b| (hash(b), StoredPart::plain(vec![b'y'; 1024 * 1024])))
        .collect();
    store
        .put(&StoredText {
            capture: 9,
            at_ms: 3_000,
            messages: parts.iter().map(|(h, _)| *h).collect(),
            parts,
            ..StoredText::default()
        })
        .expect("put");
    let a = get_text(&r, "?capture=9").await;
    let json = a.json();
    let total: usize = json["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m.as_str().expect("text").len())
        .sum();
    assert_eq!(total, 8 * 1024 * 1024);
    assert_eq!(json["cut"], true);
}

#[tokio::test]
async fn x111_a_read_leaves_no_log_line() {
    let r = rig(true).await;
    let _ = get_text(&r, "?capture=7").await;
    let _ = get_text(&r, "?capture=8").await;
    let lines = r.lines.lock().expect("lines").clone();
    assert!(
        lines.iter().all(|l| !l.contains("/huddle-router/text")),
        "{lines:?}"
    );
}

fn packed(plain: &[u8]) -> StoredPart {
    let (body, z) = pack(plain);
    StoredPart {
        body,
        z,
        raw_len: plain.len() as u64,
    }
}

fn seed_one(db: &std::path::Path, part: StoredPart) {
    TextStore::open(db)
        .expect("open")
        .put(&StoredText {
            capture: 9,
            at_ms: 1,
            messages: vec![hash(1)],
            parts: vec![(hash(1), part)],
            ..StoredText::default()
        })
        .expect("put");
}

#[tokio::test]
async fn x115_the_endpoint_returns_plain_text_for_a_packed_part() {
    let r = rig(false).await;
    let plain = "a packed message ".repeat(200);
    let part = packed(plain.as_bytes());
    assert!(part.z, "the fixture is packed");
    seed_one(&r.text_db, part);
    let a = get_text(&r, "?capture=9").await;
    assert_eq!(a.status(), 200, "{}", a.head);
    assert_eq!(a.json()["messages"], serde_json::json!([plain]));
    assert_eq!(a.json()["cut"], false);
}

#[tokio::test]
async fn x115_a_4_mib_packed_message_is_cut_at_1_mib_on_a_char_boundary() {
    let r = rig(false).await;
    let plain = "é and prose ".repeat(4 * 1024 * 1024 / 13);
    let part = packed(plain.as_bytes());
    assert!(part.z && part.body.len() < 1024 * 1024);
    seed_one(&r.text_db, part);
    let a = get_text(&r, "?capture=9").await;
    assert_eq!(a.status(), 200, "{}", a.head);
    let json = a.json();
    let message = json["messages"][0].as_str().expect("a string");
    assert!(message.len() <= 1024 * 1024 && message.len() > 1024 * 1024 - 4);
    assert!(!message.contains('\u{fffd}'), "cut on a char boundary");
    assert_eq!(json["cut"], true);
    assert_eq!(json["cuts"][0]["bytes"], plain.len());
}

#[tokio::test]
async fn x115_a_part_that_does_not_unpack_reads_not_readable_and_sets_the_flag() {
    let r = rig(false).await;
    let mut part = packed("a corrupt message ".repeat(200).as_bytes());
    let mid = part.body.len() / 2;
    part.body[mid] ^= 0xff;
    part.body.truncate(part.body.len() - 3);
    seed_one(&r.text_db, part);
    let a = get_text(&r, "?capture=9").await;
    assert_eq!(a.status(), 200, "{}", a.head);
    assert_eq!(a.json()["messages"], serde_json::json!(["[not readable]"]));
    assert_eq!(a.json()["flags"], 16);
}

/// A packed part longer than the read cap still reads its first bytes: the capped read of the
/// stored body keeps enough of the compressed stream.
#[tokio::test]
async fn x155_a_packed_part_past_the_read_cap_still_reads_its_prefix() {
    let home = TempHome::new();
    let db = text_path(home.root());
    let mut state = 0x2545_f491_u32;
    let plain: Vec<u8> = (0..256 * 1024)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            b'a' + (state >> 24) as u8 % 26
        })
        .collect();
    let part = packed(&plain);
    assert!(part.z && part.body.len() > 3 * 1024, "{}", part.body.len());
    seed_one(&db, part);
    let text = TextStore::open_read(&db)
        .expect("open")
        .get_bounded(9, 1024, 1024, &huddle_router::capture::zip::unpack_prefix)
        .expect("read")
        .expect("text");
    let got = &text.messages[0];
    assert!(!got.unreadable);
    assert_eq!(got.len, plain.len() as u64);
    assert_eq!(got.bytes, plain[..1024]);
}

const DATA_PATHS: [&str; 4] = [
    "/huddle-router/state",
    "/huddle-router/live",
    "/huddle-router/history?view=meta",
    "/huddle-router/text?capture=7",
];

/// A GET whose answer is read up to its first chunk, so the live feed ends the read too.
async fn first_chunk(port: u16, target: &str, host: &str, extra: &str) -> Answer {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n");
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut chunk = vec![0u8; 262_144];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
        .await
        .expect("answer in time")
        .expect("read");
    let out = String::from_utf8_lossy(&chunk[..n]).to_string();
    let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    Answer {
        head: head.to_string(),
        body: body.to_string(),
    }
}

#[tokio::test]
async fn x168_a_cross_site_read_from_an_unknown_origin_is_refused() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    for path in DATA_PATHS {
        for site in ["cross-site", "Cross-Site"] {
            for origin in ["Origin: https://evil.example.test\r\n", ""] {
                let extra = format!("Sec-Fetch-Site: {site}\r\n{origin}");
                let a = first_chunk(r.port, path, &host, &extra).await;
                assert_eq!(a.status(), 403, "{path} {extra:?}: {}", a.head);
                assert!(a.body.contains("permission_error"), "{path}: {}", a.body);
                assert!(!a.body.contains(CANARY), "{path} holds the text");
            }
        }
    }
}

#[tokio::test]
async fn x168_a_localhost_page_reading_127_0_0_1_still_works() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    let extra = format!(
        "Sec-Fetch-Site: cross-site\r\nOrigin: http://localhost:{}\r\n",
        r.port
    );
    for path in DATA_PATHS {
        let a = first_chunk(r.port, path, &host, &extra).await;
        assert_eq!(a.status(), 200, "{path}: {}", a.head);
    }
}

#[tokio::test]
async fn x168_a_configured_dashboard_host_still_works() {
    let r = rig(true).await;
    for site in ["cross-site", "same-site"] {
        let extra = format!("Sec-Fetch-Site: {site}\r\nOrigin: https://{DASHBOARD_HOST}\r\n");
        for path in DATA_PATHS {
            let a = first_chunk(r.port, path, DASHBOARD_HOST, &extra).await;
            assert_eq!(a.status(), 200, "{path} {site}: {}", a.head);
        }
    }
}

#[tokio::test]
async fn x168_a_request_with_no_fetch_metadata_still_works() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    for extra in [
        "",
        "Sec-Fetch-Site: same-origin\r\n",
        "Sec-Fetch-Site: same-site\r\n",
        "Sec-Fetch-Site: none\r\n",
    ] {
        for path in DATA_PATHS {
            let a = first_chunk(r.port, path, &host, extra).await;
            assert_eq!(a.status(), 200, "{path} {extra:?}: {}", a.head);
        }
    }
}

#[tokio::test]
async fn x168_a_refusal_says_nosniff() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    let wrong_host = request(
        r.port,
        "GET",
        "/huddle-router/state",
        "evil.example.test",
        "",
    )
    .await;
    let wrong_origin = request(
        r.port,
        "GET",
        "/huddle-router/text?capture=7",
        &host,
        "Origin: https://evil.example.test\r\n",
    )
    .await;
    let post = request(r.port, "POST", "/huddle-router/state", &host, "").await;
    let cross_site = request(
        r.port,
        "GET",
        "/huddle-router/state",
        &host,
        "Sec-Fetch-Site: cross-site\r\n",
    )
    .await;
    for (name, a, status) in [
        ("wrong host", wrong_host, 421),
        ("wrong origin", wrong_origin, 403),
        ("post", post, 404),
        ("cross-site", cross_site, 403),
    ] {
        assert_eq!(a.status(), status, "{name}: {}", a.head);
        assert!(
            a.head
                .to_ascii_lowercase()
                .contains("x-content-type-options: nosniff"),
            "{name}: {}",
            a.head
        );
    }
}

#[tokio::test]
async fn x200_a_post_to_health_is_a_404_with_nosniff() {
    let r = rig(true).await;
    let host = format!("127.0.0.1:{}", r.port);
    let a = request(r.port, "POST", "/huddle-router/health", &host, "").await;
    assert_eq!(a.status(), 404, "{}", a.head);
    assert!(
        a.head
            .to_ascii_lowercase()
            .contains("x-content-type-options: nosniff"),
        "{}",
        a.head
    );
}
