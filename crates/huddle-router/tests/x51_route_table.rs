//! X51: a route decision allocates nothing, matches the catalog's decision, and follows a reload.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use huddle_catalog::routing::{ResolvedIds, Route, decide_resolved};
use huddle_config::{env::Env, paths::Paths};
use huddle_router::{
    dispatch::{Router, RouterConfig},
    route_table::RouteTable,
    server::{ServerLimits, bind, serve},
};
use huddle_testkit::{
    fake_upstream::{FakeUpstream, Step},
    temp_home::TempHome,
};
use hyper::Uri;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
};

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const PROVIDERS: [&str; 5] = ["zai", "kimi", "deepseek", "minimax", "qwen"];

fn table() -> RouteTable {
    let resolved = PROVIDERS
        .iter()
        .map(|id| ResolvedIds {
            provider: id,
            ids: vec![format!("{id}-main"), format!("{id}-flash")],
        })
        .collect();
    RouteTable::new(PROVIDERS.to_vec(), resolved)
}

fn same(a: &Route, b: &Route) -> bool {
    match (a, b) {
        (Route::Anthropic, Route::Anthropic) => true,
        (Route::Lane(a), Route::Lane(b)) => a.id == b.id,
        _ => false,
    }
}

#[test]
fn x51_a_route_decision_allocates_nothing() {
    let table = table();
    let models = ["claude-opus-5-5", "kimi-main", "some-unknown-model"];
    for model in models {
        table.decide(model);
    }
    COUNT.with(|count| count.set(0));
    for _ in 0..1000 {
        for model in models {
            std::hint::black_box(table.decide(std::hint::black_box(model)));
        }
    }
    assert_eq!(COUNT.with(Cell::get), 0, "a decision allocates");
}

#[test]
fn x51_decisions_match_decide_resolved() {
    let table = table();
    let resolved: Vec<ResolvedIds> = PROVIDERS
        .iter()
        .map(|id| ResolvedIds {
            provider: id,
            ids: vec![format!("{id}-main"), format!("{id}-flash")],
        })
        .collect();
    let models = [
        "",
        "claude-opus-5-5",
        "zai-main",
        "zai-flash",
        "kimi-main",
        "kimi-flash",
        "deepseek-main",
        "minimax-flash",
        "qwen-main",
        "glm-5.3",
        "glm-5.3-flash",
        "kimi-k2",
        "deepseek-chat",
        "MiniMax-M2",
        "qwen3-coder",
        "qwen-unknown",
        "gpt-5",
        "unknown-model",
        "claude",
        "glm",
    ];
    assert_eq!(models.len(), 20);
    for model in models {
        let expected = decide_resolved(model, &PROVIDERS, &resolved);
        assert!(same(&table.decide(model), &expected), "model {model:?}");
    }
}

async fn post(port: u16, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream.read_to_end(&mut out),
    )
    .await
    .expect("answer in time")
    .expect("read");
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn x51_a_reload_changes_the_next_decision() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "from-anthropic")).await;
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "from-zai")).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", "test-key-test-key"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: None,
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(config, &["zai".to_string()]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });

    let lane = post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    assert!(lane.contains("from-zai"), "{lane}");

    router.reload(&["kimi".to_string()]);
    let after = post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    assert!(after.contains("from-anthropic"), "{after}");
    let _ = stop.send(true);
}

#[tokio::test]
async fn s57_removing_the_last_provider_drops_its_lane() {
    let anthropic = FakeUpstream::start(|_, _| Step::answer(200, "from-anthropic")).await;
    let zai = FakeUpstream::start(|_, _| Step::answer(200, "from-zai")).await;
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let zai_url = zai.url();
    let env = Env::with(&[
        ("HOME", root.as_str()),
        ("ZAI_ROUTER_URL", zai_url.as_str()),
        ("ZAI_API_KEY", "test-key-test-key"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = RouterConfig {
        env,
        paths,
        port,
        anthropic_url: anthropic.url().parse::<Uri>().expect("uri"),
        log: Arc::new(|_| {}),
        history: None,
        dashboard_hosts: Arc::new(Vec::new),
        mcp: None,
    };
    let router = Router::new(config, &["zai".to_string()]);
    let (stop, rx) = watch::channel(false);
    let handler = router.handler(None);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });

    let lane = post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    assert!(lane.contains("from-zai"), "{lane}");

    router.reload(&[]);
    assert!(router.providers().is_empty(), "{:?}", router.providers());
    assert!(
        router.held_keys().is_empty(),
        "the removed lane's key is still held"
    );
    let after = post(port, r#"{"model":"glm-5.3","messages":[]}"#).await;
    assert!(after.contains("from-anthropic"), "{after}");
    let _ = stop.send(true);
}
