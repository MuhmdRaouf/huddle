//! X177: the dashboard's history reads and the MCP's history reads take their permits from one
//! limit of four, so together they never run more than four at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_daemon::mcp_http::history_permit;
use huddle_dashboard::history_cache::{CacheKey, HistoryCache, HistoryLimit, MAX_COMPUTING};
use huddle_mcp::{Machine, RouterSources, Sources};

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
/// calls, and builds each end the way the daemon builds it: the cache from
/// `Dashboard::with_history_limit`, the sources from `mcp_http::service`.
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
