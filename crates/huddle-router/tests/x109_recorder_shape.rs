//! X109: with capture on, the recorder writes the shape numbers of a request into its history row,
//! also when the row is inserted after the text is closed. With capture off the columns stay NULL.

use huddle_config::{env::Env, paths::Paths};
use huddle_history::{History, Row, ScanBudget, Shape};
use huddle_router::{
    capture::recorder::{Limits, RecorderSink},
    dispatch::{Router, RouterConfig},
    live::HistorySink,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

const STEP: Duration = Duration::from_secs(10);
const KEY: &str = "test-key-test-key-1234";

/// Writes a row to the history file `delay` after it finishes, as the daemon's writer does.
struct LateRows {
    db: PathBuf,
    delay: Duration,
    inserted: Arc<AtomicUsize>,
}

impl HistorySink for LateRows {
    fn finished(&self, row: Row) {
        let (db, delay, inserted) = (self.db.clone(), self.delay, Arc::clone(&self.inserted));
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if let Ok(mut history) = History::open(&db) {
                let _ = history.insert(&[row]);
                inserted.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    fn credited(&self, _credits: Vec<huddle_history::Credit>) {}
}

struct Rig {
    port: u16,
    inserted: Arc<AtomicUsize>,
    db: PathBuf,
    log: Arc<Mutex<Vec<String>>>,
    _stop: watch::Sender<bool>,
    _home: TempHome,
}

async fn rig(capture: bool, delay: Duration, limits: Limits) -> Rig {
    rig_writing_shapes_to(capture, delay, limits, |db, _| db.to_path_buf()).await
}

/// A rig whose shape writer opens the file `shape_db` names, given the history file and the
/// temp home's root.
async fn rig_writing_shapes_to(
    capture: bool,
    delay: Duration,
    limits: Limits,
    shape_db: impl FnOnce(&std::path::Path, &std::path::Path) -> PathBuf,
) -> Rig {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai = FakeUpstream::start(|_, _| {
        Step::answer(
            200,
            r#"{"type":"message","content":[{"type":"tool_use","id":"1","name":"a","input":{}}]}"#,
        )
    })
    .await;
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "x")).await;
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", KEY),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let db = huddle_history::text_path(&paths.state_dir).with_file_name("huddle.db");
    drop(History::open(&db).expect("create the history file"));
    let text = huddle_history::text_path(&paths.state_dir);
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let logged = Arc::clone(&log);
    let shape_db = shape_db(&db, home.root());
    let sink = Arc::new(
        RecorderSink::with_limits(
            text,
            Arc::new(move |line| {
                if let Ok(mut lines) = logged.lock() {
                    lines.push(line);
                }
            }),
            limits,
        )
        .write_shapes_to(shape_db),
    );
    let inserted = Arc::new(AtomicUsize::new(0));
    let rows: Arc<dyn HistorySink> = Arc::new(LateRows {
        db: db.clone(),
        delay,
        inserted: Arc::clone(&inserted),
    });
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new(
        RouterConfig {
            env,
            paths,
            port,
            anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
            log: Arc::new(|_| {}),
            history: Some(sink.tee(Some(rows))),
            dashboard_hosts: Arc::new(Vec::new),
            mcp: None,
        },
        &["zai".to_string()],
    );
    router
        .capture_flag()
        .store(capture, std::sync::atomic::Ordering::Relaxed);
    router.set_capture_boot(1);
    router.set_capture_sink(sink);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    std::mem::forget(anthropic);
    std::mem::forget(zai);
    Rig {
        port,
        inserted,
        db,
        log,
        _stop: stop,
        _home: home,
    }
}

async fn post(rig: &Rig, body: &str) {
    tokio::time::timeout(STEP, async {
        let mut stream = TcpStream::connect(("127.0.0.1", rig.port))
            .await
            .expect("connect");
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            rig.port,
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out).await;
    })
    .await
    .expect("the request finished in time");
}

/// The shape of the newest captured row; `None` while no row has a capture id.
fn shape(rig: &Rig) -> Option<Shape> {
    let history = History::open_read(&rig.db, &ScanBudget::new()).expect("open");
    let capture = history.max_capture().expect("max")?;
    history.shape(capture).expect("shape")
}

fn turn() -> String {
    json!({
        "model": "glm-5.3",
        "max_tokens": 1000,
        "system": "be brief",
        "tools": [{"name": "read", "input_schema": {"type": "object"}}],
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string()
}

#[tokio::test]
async fn x109_a_row_that_arrives_after_the_text_still_gets_its_numbers() {
    let limits = Limits {
        shape_retry: Duration::from_millis(50),
        ..Limits::default()
    };
    let r = rig(true, Duration::from_millis(600), limits).await;
    post(&r, &turn()).await;
    let deadline = Instant::now() + STEP;
    loop {
        if let Some(shape) = shape(&r).filter(|shape| shape.msgs.is_some()) {
            assert_eq!(shape.msgs, Some(1));
            assert_eq!(shape.tools, Some(1));
            assert_eq!(shape.max_tokens, Some(1000));
            assert_eq!(shape.answer_tool_calls, Some(1));
            assert_eq!(shape.thinking, Some(0));
            break;
        }
        assert!(Instant::now() < deadline, "the row never got its numbers");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn x109_capture_off_leaves_the_columns_null() {
    let r = rig(false, Duration::from_millis(10), Limits::default()).await;
    post(&r, &turn()).await;
    let deadline = Instant::now() + STEP;
    while r.inserted.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < deadline, "no row");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let history = History::open_read(&r.db, &ScanBudget::new()).expect("open");
    assert_eq!(
        history.max_capture().expect("max"),
        None,
        "no row has a capture id"
    );
    assert_eq!(history.shape(1).expect("shape"), None);
}

fn shape_warnings(rig: &Rig) -> usize {
    rig.log.lock().map_or(0, |lines| {
        lines
            .iter()
            .filter(|line| line.contains("shape numbers could not be written"))
            .count()
    })
}

#[tokio::test]
async fn x206_a_failed_shape_write_logs_once() {
    let limits = Limits {
        shape_retry: Duration::from_millis(50),
        ..Limits::default()
    };
    // An empty file opens as a database with no tables, so every shape write fails.
    let r = rig_writing_shapes_to(true, Duration::from_millis(10), limits, |_, root| {
        let broken = root.join("broken-shape.db");
        std::fs::write(&broken, b"").expect("empty file");
        broken
    })
    .await;
    post(&r, &turn()).await;
    let deadline = Instant::now() + STEP;
    while shape_warnings(&r) == 0 {
        assert!(Instant::now() < deadline, "no warning about the shape");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    post(&r, &turn()).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(shape_warnings(&r), 1, "later failures stay silent");
    let lines = r.log.lock().expect("log").clone();
    assert!(
        lines.iter().all(|line| !line.contains("broken-shape")),
        "the line names no path: {lines:?}"
    );
}

#[tokio::test]
async fn x210_a_shape_writer_that_cannot_open_logs_once() {
    let limits = Limits {
        shape_retry: Duration::from_millis(50),
        ..Limits::default()
    };
    // A directory where the file should be: the shape writer cannot open it.
    let r = rig_writing_shapes_to(true, Duration::from_millis(10), limits, |_, root| {
        let unopenable = root.join("unopenable-shape.db");
        std::fs::create_dir(&unopenable).expect("directory");
        unopenable
    })
    .await;
    post(&r, &turn()).await;
    let deadline = Instant::now() + STEP;
    while shape_warnings(&r) == 0 {
        assert!(Instant::now() < deadline, "no warning about the shape");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    post(&r, &turn()).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(shape_warnings(&r), 1, "later failures stay silent");
    let lines = r.log.lock().expect("log").clone();
    assert!(
        lines.iter().all(|line| !line.contains("unopenable-shape")),
        "the line names no path: {lines:?}"
    );
}
