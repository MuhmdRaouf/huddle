//! X102: each daemon start gets its own boot number, kept in a 0600 file, so capture ids from
//! two processes of one home never meet.

use huddle_config::{env::Env, paths::Paths};
use huddle_daemon::capture_boot::{LOCK_WAIT, start, waits_on};
use huddle_history::{History, Row};
use huddle_router::capture::ids::CaptureIds;
use huddle_testkit::temp_home::TempHome;
use std::{
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Instant,
};

type Lines = Arc<Mutex<Vec<String>>>;

fn paths(home: &TempHome) -> Paths {
    let root = home.root().to_str().expect("utf8").to_string();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    std::fs::create_dir_all(&paths.state_dir).expect("state dir");
    paths
}

fn run(paths: &Paths) -> (Option<u32>, Vec<String>) {
    let lines: Lines = Arc::default();
    let sink = lines.clone();
    let boot = start(paths, &paths.state_dir.join("huddle.db"), &move |l| {
        sink.lock().unwrap().push(l)
    });
    let got = lines.lock().unwrap().clone();
    (boot, got)
}

#[test]
fn x102_two_processes_never_share_a_capture_id() {
    let home = TempHome::new();
    let paths = paths(&home);
    let (first, _) = run(&paths);
    let (second, _) = run(&paths);
    let (first, second) = (first.expect("boot"), second.expect("boot"));
    assert!(second > first);
    let (one, two) = (CaptureIds::new(first), CaptureIds::new(second));
    let mut all: Vec<u64> = (0..10_000)
        .flat_map(|_| [one.next(), two.next()])
        .flatten()
        .collect();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 20_000);
}

#[test]
fn x102_a_lost_boot_file_does_not_reuse_a_boot() {
    let home = TempHome::new();
    let paths = paths(&home);
    let mut history = History::open(&paths.state_dir.join("huddle.db")).expect("db");
    history
        .insert(&[Row {
            capture: Some((12 << 32) | 5),
            model: "m".into(),
            lane: "zai".into(),
            status: 200,
            ..Row::default()
        }])
        .expect("insert");
    drop(history);
    let (boot, _) = run(&paths);
    assert_eq!(boot, Some(13));
}

#[test]
fn x102_a_first_start_with_no_file_and_no_rows_is_boot_one() {
    let home = TempHome::new();
    let (boot, _) = run(&paths(&home));
    assert_eq!(boot, Some(1));
}

#[test]
fn x102_an_unwritable_boot_file_turns_ids_off() {
    let home = TempHome::new();
    let mut paths = paths(&home);
    // The boot file's folder is a regular file, so nothing can be written there.
    let blocker = home.root().join("blocker");
    std::fs::write(&blocker, b"x").expect("file");
    paths.capture_boot = blocker.join("capture-boot");
    let (boot, lines) = run(&paths);
    assert_eq!(boot, None);
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("capture ids off"))
            .count(),
        1,
        "{lines:?}"
    );
}

#[test]
fn x102_the_boot_file_is_0600() {
    let home = TempHome::new();
    let paths = paths(&home);
    run(&paths);
    let mode = std::fs::metadata(&paths.capture_boot)
        .expect("file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn x154_the_lock_retries_after_an_interrupt() {
    let now = Instant::now();
    let deadline = now + LOCK_WAIT;
    let interrupted = std::io::Error::from(std::io::ErrorKind::Interrupted);
    let busy = std::io::Error::from(std::io::ErrorKind::WouldBlock);
    let refused = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert!(
        waits_on(&interrupted, now, deadline),
        "an interrupted lock attempt waits on like a busy one"
    );
    assert!(
        waits_on(&busy, now, deadline),
        "a busy lock attempt waits on"
    );
    assert!(
        !waits_on(&busy, deadline, deadline),
        "the deadline ends the wait"
    );
    assert!(
        !waits_on(&refused, now, deadline),
        "an error that is neither busy nor interrupted ends the wait"
    );
}

#[test]
fn x102_racing_starts_never_share_a_boot() {
    let home = TempHome::new();
    let paths = Arc::new(paths(&home));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let paths = paths.clone();
            std::thread::spawn(move || (0..4).map(|_| run(&paths).0).collect::<Vec<Option<u32>>>())
        })
        .collect();
    let boots: Vec<Option<u32>> = workers
        .into_iter()
        .flat_map(|w| w.join().expect("thread"))
        .collect();
    assert!(
        boots.iter().all(Option::is_some),
        "a start gave up on the boot lock under load: {boots:?}"
    );
    let mut boots: Vec<u32> = boots.into_iter().flatten().collect();
    boots.sort_unstable();
    boots.dedup();
    assert_eq!(boots.len(), 32, "two starts shared a boot");
}

#[test]
fn x102_a_corrupt_boot_file_restarts_above_the_stored_ids() {
    let home = TempHome::new();
    let paths = paths(&home);
    let mut history = History::open(&paths.state_dir.join("huddle.db")).expect("db");
    history
        .insert(&[Row {
            capture: Some((7 << 32) | 1),
            model: "m".into(),
            lane: "zai".into(),
            status: 200,
            ..Row::default()
        }])
        .expect("insert");
    drop(history);
    std::fs::write(&paths.capture_boot, "not a number").expect("corrupt");
    assert_eq!(run(&paths).0, Some(8));
}
