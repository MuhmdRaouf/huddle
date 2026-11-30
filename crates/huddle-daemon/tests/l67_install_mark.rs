//! L67: a router a hook started needs the install mark. When an uninstall removes the mark after
//! the hook looked, the router takes the lock, finds no mark and leaves without writing anything.

use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::serve::{ServeOptions, ServeOutcome};
use huddle_daemon::supervisor;
use huddle_testkit::{
    ports::{free_port, listen},
    temp_home::TempHome,
};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};
use tokio::{net::TcpSocket, sync::watch};

fn options(home: &TempHome, mark: PathBuf, port: u16) -> (ServeOptions, Arc<Mutex<Vec<String>>>) {
    let root = home.root().to_str().expect("utf8").to_string();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&lines);
    let opts = ServeOptions {
        env,
        paths,
        port,
        version: "test".into(),
        takeover: false,
        by: "session-start".into(),
        install_mark: Some(mark),
        signal: Arc::default(),
        log: Arc::new(move |line| sink.lock().expect("lines").push(line)),
        output: None,
        executable: std::env::current_exe().ok(),
    };
    (opts, lines)
}

#[tokio::test]
async fn l67_a_router_without_the_install_mark_leaves_nothing_after_taking_the_lock() {
    let home = TempHome::new();
    let mark = home.root().join(".local/state/huddle/settings-ledger.toml");
    let (opts, lines) = options(&home, mark, free_port());
    let run_dir = opts.paths.run_dir.clone();
    let state_dir = opts.paths.state_dir.clone();
    let (_stop_tx, stop_rx) = watch::channel(false);

    let outcome = supervisor::run(opts, stop_rx).await.expect("run");

    assert_eq!(outcome, ServeOutcome::Stopped);
    assert!(!run_dir.exists(), "{} is left", run_dir.display());
    assert!(!state_dir.exists(), "{} is left", state_dir.display());
    assert!(
        lines.lock().expect("lines").is_empty(),
        "nothing is logged: {:?}",
        lines.lock().expect("lines")
    );
}

#[tokio::test]
async fn l67_a_router_without_the_mark_takes_back_only_what_it_made() {
    // The run folder was there before this start: it stays with what it holds; only the lock
    // file this start made goes.
    let home = TempHome::new();
    let (opts, _lines) = options(&home, home.root().join("no-mark"), free_port());
    let run_dir = opts.paths.run_dir.clone();
    std::fs::create_dir_all(&run_dir).expect("mkdir");
    std::fs::write(run_dir.join("keep"), "x").expect("write");
    let (_stop_tx, stop_rx) = watch::channel(false);

    let outcome = supervisor::run(opts, stop_rx).await.expect("run");

    assert_eq!(outcome, ServeOutcome::Stopped);
    assert!(
        run_dir.join("keep").exists(),
        "a file it did not make stays"
    );
    assert!(!run_dir.join("router.lock").exists(), "its lock file goes");
}

#[tokio::test]
async fn l73_a_router_without_the_mark_leaves_before_it_binds_or_logs() {
    // The port is held by the test from the moment the test learns it, so a start that got as
    // far as the bind would fail and log it.
    let home = TempHome::new();
    let taken = listen();
    let taken_port = taken.local_addr().expect("addr").port();
    let (opts, lines) = options(&home, home.root().join("no-mark"), taken_port);
    assert_eq!(opts.port, taken_port, "the supervisor gets the held port");
    let run_dir = opts.paths.run_dir.clone();
    let state_dir = opts.paths.state_dir.clone();
    let (_stop_tx, stop_rx) = watch::channel(false);

    let outcome = supervisor::run(opts, stop_rx).await.expect("run");

    assert_eq!(outcome, ServeOutcome::Stopped);
    assert!(!run_dir.exists(), "{} is left", run_dir.display());
    assert!(!state_dir.exists(), "{} is left", state_dir.display());
    assert!(lines.lock().expect("lines").is_empty());
}

/// The helper pair the held-port pattern relies on: a port a test holds through `listen` is
/// kernel-picked, a port another test leases through `free_port` comes from the lease range, and
/// the two never overlap, so a held port is never handed out a second time and never lets go.
#[test]
fn x121_the_port_a_test_holds_is_never_chosen_by_another_test() {
    const WORKERS: usize = 40;
    let held: Arc<Mutex<Vec<u16>>> = Arc::default();
    let barrier = Arc::new(Barrier::new(WORKERS));
    let (tx, rx) = mpsc::channel::<(std::net::TcpListener, u16)>();
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let held = Arc::clone(&held);
            let barrier = Arc::clone(&barrier);
            let tx = tx.clone();
            std::thread::spawn(move || {
                let listener = listen();
                let port = listener.local_addr().expect("addr").port();
                held.lock().expect("held").push(port);
                barrier.wait();
                let taken: HashSet<u16> = held.lock().expect("held").iter().copied().collect();
                for _ in 0..10 {
                    let leased = free_port();
                    assert!(
                        !taken.contains(&leased),
                        "free_port returned held port {leased}"
                    );
                }
                tx.send((listener, port)).expect("send");
            })
        })
        .collect();
    drop(tx);
    let mut listeners = Vec::with_capacity(WORKERS);
    for _ in 0..WORKERS {
        listeners.push(rx.recv().expect("listener back"));
    }
    for worker in workers {
        worker.join().expect("worker");
    }
    for (listener, port) in listeners {
        assert_eq!(
            listener.local_addr().expect("addr").port(),
            port,
            "still bound"
        );
        let probe = TcpSocket::new_v4().expect("socket");
        let err = probe
            .bind(SocketAddr::from(([127, 0, 0, 1], port)))
            .expect_err("a held port refuses a bind");
        assert_eq!(err.kind(), ErrorKind::AddrInUse, "held port {port}");
    }
}
