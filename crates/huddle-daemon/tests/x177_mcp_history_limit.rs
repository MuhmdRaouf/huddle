//! X177: the dashboard's history reads and the MCP's history reads take their permits from one
//! limit of four, so together they never run more than four at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_daemon::mcp_http::history_permit;
use huddle_dashboard::history_cache::{CacheKey, HistoryCache, HistoryLimit, MAX_COMPUTING};
use huddle_history::ScanBudget;
use huddle_mcp::{HttpService, Machine, RouterSources, Sources};
use hyper::Request;
use hyper::body::Bytes;
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let until = Instant::now() + WAIT;
        while !*open {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            open = self
                .changed
                .wait_timeout(open, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }
}

fn machine() -> Machine {
    let env = Env::with(&[("HOME", "/nonexistent-x177")]);
    Machine {
        binary: "huddle".into(),
        paths: Paths::from_env(&env).expect("paths"),
        env,
        port: 1,
        scan: ScanBudget::new(),
    }
}

fn sources(limit: &Arc<HistoryLimit>) -> RouterSources {
    RouterSources {
        machine: machine(),
        history_permit: Some(history_permit(limit)),
    }
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn x177_mcp_and_dashboard_history_calls_share_four_permits() {
    let limit = Arc::new(HistoryLimit::default());
    let cache = Arc::new(HistoryCache::sharing(Arc::clone(&limit)));
    let gate = Arc::new(Gate::default());
    let computing = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let dashboard: Vec<_> = (0..MAX_COMPUTING)
        .map(|n| {
            let (cache, gate) = (Arc::clone(&cache), Arc::clone(&gate));
            let (computing, most) = (Arc::clone(&computing), Arc::clone(&most));
            std::thread::spawn(move || {
                let key = CacheKey {
                    query: format!("q{n}"),
                    newest: 0,
                    minute: 0,
                };
                cache.get_or_compute(key, || {
                    most.fetch_max(
                        computing.fetch_add(1, Ordering::SeqCst) + 1,
                        Ordering::SeqCst,
                    );
                    gate.pass();
                    computing.fetch_sub(1, Ordering::SeqCst);
                    Ok::<_, ()>("answer".to_string())
                })
            })
        })
        .collect();
    wait_for("four dashboard reads began", || {
        computing.load(Ordering::SeqCst) == MAX_COMPUTING
    });

    let mcp = {
        let (limit, computing, most) = (
            Arc::clone(&limit),
            Arc::clone(&computing),
            Arc::clone(&most),
        );
        std::thread::spawn(move || {
            let permit = sources(&limit).history_permit();
            most.fetch_max(
                computing.fetch_add(1, Ordering::SeqCst) + 1,
                Ordering::SeqCst,
            );
            computing.fetch_sub(1, Ordering::SeqCst);
            drop(permit);
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!mcp.is_finished(), "the MCP call waits for a permit");

    gate.release();
    for read in dashboard {
        read.join()
            .expect("a dashboard read ends")
            .expect("answers");
    }
    wait_for("the MCP call is answered when a permit is free", || {
        mcp.is_finished()
    });
    mcp.join().expect("the MCP call ends");
    let most = most.load(Ordering::SeqCst);
    assert!(most <= MAX_COMPUTING, "{most} reads ran at once");
}

/// X194: the wiring `serve.rs` builds hands one limit to both its ends. Four permits held
/// through the dashboard's cache make a permit asked through the MCP's sources wait, and one
/// released dashboard read grants it. The test drives `history_wiring`, the function `serve`
/// calls, and builds each end over what the daemon hands it: a cache sharing `dashboard`, as
/// `Dashboard::with_history_limit` makes, and router sources holding `mcp`, as
/// `mcp_http::service` makes for each tool call.
#[test]
fn x194_the_daemon_hands_one_limit_to_the_dashboard_and_the_mcp() {
    let wiring = huddle_daemon::serve::history_wiring();
    let cache = Arc::new(HistoryCache::sharing(Arc::clone(&wiring.dashboard)));
    let mcp_sources = RouterSources {
        machine: machine(),
        history_permit: Some(wiring.mcp),
    };
    let gate = Arc::new(Gate::default());
    let computing = Arc::new(AtomicUsize::new(0));
    let dashboard: Vec<_> = (0..MAX_COMPUTING)
        .map(|n| {
            let (cache, gate, computing) = (
                Arc::clone(&cache),
                Arc::clone(&gate),
                Arc::clone(&computing),
            );
            std::thread::spawn(move || {
                let key = CacheKey {
                    query: format!("q{n}"),
                    newest: 0,
                    minute: 0,
                };
                let _ = cache.get_or_compute(key, || {
                    computing.fetch_add(1, Ordering::SeqCst);
                    gate.pass();
                    Ok::<_, ()>("answer".to_string())
                });
            })
        })
        .collect();
    wait_for("four dashboard reads began", || {
        computing.load(Ordering::SeqCst) == MAX_COMPUTING
    });

    let mcp = std::thread::spawn(move || mcp_sources.history_permit());
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert!(
            !mcp.is_finished(),
            "the MCP permit did not wait for the dashboard's four"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    gate.release();
    for read in dashboard {
        read.join().expect("a dashboard read ends");
    }
    wait_for(
        "the MCP permit is granted when a dashboard read ends",
        || mcp.is_finished(),
    );
    drop(mcp.join().expect("the MCP permit ends"));
}

/// One MCP message sent to `service`: the answer's session id and its whole body, read to its
/// end.
async fn post(service: &HttpService, session: Option<&str>, message: &Value) -> (String, String) {
    let mut request = Request::post("/mcp")
        .header("Host", format!("127.0.0.1:{}", machine().port))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Protocol-Version", "2025-06-18");
    if let Some(session) = session {
        request = request.header("Mcp-Session-Id", session);
    }
    let request = request
        .body(Full::new(Bytes::from(message.to_string())))
        .expect("a request");
    let answer = service.handle(request).await;
    assert!(answer.status().is_success(), "{}", answer.status());
    let session = answer
        .headers()
        .get("Mcp-Session-Id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = answer.into_body().collect().await.expect("a body");
    (
        session,
        String::from_utf8_lossy(&body.to_bytes()).into_owned(),
    )
}

/// Opens a session with `service` and returns its id.
async fn open_session(service: &HttpService) -> String {
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "x214", "version": "0"}
        }
    });
    let (session, _) = tokio::time::timeout(WAIT, post(service, None, &initialize))
        .await
        .expect("initialize is answered");
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    tokio::time::timeout(WAIT, post(service, Some(&session), &ready))
        .await
        .expect("the session is ready");
    session
}

/// A call of `huddle_usage`, a tool that reads the history; the answer's text.
async fn usage_call(service: HttpService, session: String) -> String {
    let call = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "huddle_usage", "arguments": {}}
    });
    post(&service, Some(&session), &call).await.1
}

/// X214: the MCP service the daemon mounts runs its history reads on the permit it is given.
/// Built with the wiring's `mcp` end, its `huddle_usage` call waits while four permits are held
/// through the dashboard's cache, and is answered when they are released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x214_the_mcp_service_runs_on_the_wirings_permit() {
    let wiring = huddle_daemon::serve::history_wiring();
    let cache = Arc::new(HistoryCache::sharing(Arc::clone(&wiring.dashboard)));
    let service = huddle_daemon::mcp_http::service("0.0.0", machine(), Arc::clone(&wiring.mcp));
    let session = open_session(&service).await;
    let free = tokio::time::timeout(WAIT, usage_call(service.clone(), session.clone()))
        .await
        .expect("a usage call is answered while the permits are free");
    assert!(free.contains("structuredContent"), "{free}");

    let gate = Arc::new(Gate::default());
    let computing = Arc::new(AtomicUsize::new(0));
    let dashboard: Vec<_> = (0..MAX_COMPUTING)
        .map(|n| {
            let (cache, gate, computing) = (
                Arc::clone(&cache),
                Arc::clone(&gate),
                Arc::clone(&computing),
            );
            std::thread::spawn(move || {
                let key = CacheKey {
                    query: format!("q{n}"),
                    newest: 0,
                    minute: 0,
                };
                let _ = cache.get_or_compute(key, || {
                    computing.fetch_add(1, Ordering::SeqCst);
                    gate.pass();
                    Ok::<_, ()>("answer".to_string())
                });
            })
        })
        .collect();
    wait_for("four dashboard reads began", || {
        computing.load(Ordering::SeqCst) == MAX_COMPUTING
    });

    let mut mcp = tokio::spawn(usage_call(service, session));
    let early = tokio::time::timeout(Duration::from_secs(2), &mut mcp).await;
    assert!(
        early.is_err(),
        "the MCP history read did not wait for the dashboard's four: {early:?}"
    );

    gate.release();
    let answer = tokio::time::timeout(WAIT, mcp)
        .await
        .expect("the MCP call is answered when a permit is free")
        .expect("the MCP call ends");
    assert!(answer.contains("structuredContent"), "{answer}");
    for read in dashboard {
        read.join().expect("a dashboard read ends");
    }
}
