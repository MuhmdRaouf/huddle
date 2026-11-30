//! P4: `huddle provider <p> models` on a terminal is a checkbox list; off a terminal it prints
//! the list as before. The binary runs on the slave side of a pseudo-terminal, in a temp home,
//! with an in-process fake for the provider's list URL.

use std::os::unix::io::{FromRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::temp_home::TempHome;

/// A made-up key, so the list never asks the OS keystore.
const KEY: &str = "sk-p4-made-up-key-0123456789";
const LIST: &str = r#"{"data":[{"id":"kimi-k2.6"},{"id":"kimi-k3.1-pro"}]}"#;
const HELP: &str = "esc or q leaves";
const WAIT: Duration = Duration::from_secs(20);

fn fake_list() -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(|_, _| Step::answer(200, LIST)))
}

fn config_dir(home: &TempHome) -> PathBuf {
    home.root().join(".config/huddle")
}

fn enable_kimi(home: &TempHome) {
    huddle_config::providers_file::set_enabled(&config_dir(home), "kimi", true).expect("enable");
}

fn chosen(home: &TempHome) -> Option<Vec<String>> {
    huddle_config::models_file::chosen(&config_dir(home), "kimi").expect("models.toml")
}

/// The local flags of one pty side, without PENDIN, which the kernel sets by itself.
fn lflag(fd: RawFd) -> libc::tcflag_t {
    let mut state = unsafe { std::mem::zeroed::<libc::termios>() };
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut state) }, 0);
    state.c_lflag & !libc::PENDIN
}

/// `huddle provider kimi models` with a pseudo-terminal for stdin, stdout and stderr.
struct Pty {
    master: RawFd,
    slave: RawFd,
    child: Child,
    seen: String,
}

impl Pty {
    fn spawn(home: &TempHome, url: &str) -> Pty {
        let (mut master, mut slave) = (0, 0);
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty");
        let dup = |fd: RawFd| unsafe { Stdio::from_raw_fd(libc::dup(fd)) };
        let child = Command::new(env!("CARGO_BIN_EXE_huddle"))
            .args(["provider", "kimi", "models"])
            .env_clear()
            .envs(home.env())
            .env("KIMI_BASE_URL", url)
            .env("KIMI_API_KEY", KEY)
            .stdin(dup(slave))
            .stdout(dup(slave))
            .stderr(dup(slave))
            .spawn()
            .expect("spawn");
        Pty {
            master,
            slave,
            child,
            seen: String::new(),
        }
    }

    fn send(&self, bytes: &[u8]) {
        let written = unsafe { libc::write(self.master, bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(written, bytes.len() as isize, "write to the terminal");
        std::thread::sleep(Duration::from_millis(150));
    }

    fn pump(&mut self, wait: Duration) {
        let mut poll = libc::pollfd {
            fd: self.master,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, wait.as_millis() as i32) } > 0 {
            let mut buf = [0u8; 4096];
            let count = unsafe { libc::read(self.master, buf.as_mut_ptr().cast(), buf.len()) };
            if count > 0 {
                self.seen
                    .push_str(&String::from_utf8_lossy(&buf[..count as usize]));
            }
        }
    }

    /// Reads until `needle` shows `times` times or the budget ends.
    fn read_until(&mut self, needle: &str, times: usize) -> bool {
        let start = Instant::now();
        while start.elapsed() < WAIT {
            if self.seen.matches(needle).count() >= times {
                return true;
            }
            self.pump(Duration::from_millis(100));
        }
        false
    }

    /// The child's exit code, after draining its output.
    fn finish(&mut self) -> i32 {
        let start = Instant::now();
        while start.elapsed() < WAIT {
            self.pump(Duration::from_millis(50));
            if let Some(status) = self.child.try_wait().expect("wait") {
                self.pump(Duration::from_millis(50));
                return status.code().unwrap_or(-1);
            }
        }
        let _ = self.child.kill();
        panic!("the child never exited; saw: {}", self.seen);
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        unsafe {
            libc::close(self.master);
            libc::close(self.slave);
        }
    }
}

#[test]
fn p4_space_ticks_and_enter_saves_like_set() {
    let home = TempHome::new();
    enable_kimi(&home);
    let fake = fake_list();
    let mut pty = Pty::spawn(&home, &fake.url());
    let before = lflag(pty.slave);
    assert!(pty.read_until(HELP, 1), "{}", pty.seen);
    assert!(
        pty.seen.contains("> [ ] kimi-k2.6  Kimi K2.6"),
        "{}",
        pty.seen
    );
    assert!(
        pty.seen.contains("  [x] kimi-k3.1-pro  Kimi K3.1 Pro"),
        "{}",
        pty.seen
    );
    pty.send(b" ");
    assert!(pty.read_until("> [x] kimi-k2.6", 1), "{}", pty.seen);
    pty.send(b"\r");
    let code = pty.finish();
    assert_eq!(code, 0, "{}", pty.seen);
    assert_eq!(
        chosen(&home),
        Some(vec!["kimi-k2.6".to_owned(), "kimi-k3.1-pro".to_owned()])
    );
    assert!(
        pty.seen
            .contains("Restart Claude Code to see the change in /model."),
        "the result lines of set: {}",
        pty.seen
    );
    assert_eq!(lflag(pty.slave), before, "the terminal mode comes back");
}

#[test]
fn p4_esc_and_q_leave_without_change() {
    for leave in [&b"\x1b"[..], b"q", b"\x03"] {
        let home = TempHome::new();
        enable_kimi(&home);
        let fake = fake_list();
        let mut pty = Pty::spawn(&home, &fake.url());
        let before = lflag(pty.slave);
        assert!(pty.read_until(HELP, 1), "{}", pty.seen);
        pty.send(b"j");
        pty.send(b" ");
        assert!(pty.read_until("> [ ] kimi-k3.1-pro", 1), "{}", pty.seen);
        pty.send(leave);
        let code = pty.finish();
        assert_eq!(code, 0, "{leave:?}: {}", pty.seen);
        assert!(pty.seen.contains("no change"), "{leave:?}: {}", pty.seen);
        assert_eq!(chosen(&home), None, "{leave:?}: nothing saved");
        assert_eq!(lflag(pty.slave), before, "the terminal mode comes back");
    }
}

#[test]
fn p4_nothing_ticked_asks_before_removing_all() {
    let home = TempHome::new();
    enable_kimi(&home);
    let fake = fake_list();
    let mut pty = Pty::spawn(&home, &fake.url());
    assert!(pty.read_until(HELP, 1), "{}", pty.seen);
    pty.send(b"\x1b[B");
    pty.send(b" ");
    assert!(pty.read_until("> [ ] kimi-k3.1-pro", 1), "{}", pty.seen);
    pty.send(b"\r");
    assert!(pty.read_until("remove all models?", 1), "{}", pty.seen);
    assert_eq!(chosen(&home), None, "the first enter saves nothing");
    pty.send(b"\r");
    let code = pty.finish();
    assert_eq!(code, 0, "{}", pty.seen);
    assert_eq!(chosen(&home), Some(Vec::new()));
}

#[test]
fn p4_off_a_terminal_the_list_prints_and_exits() {
    let home = TempHome::new();
    enable_kimi(&home);
    let fake = fake_list();
    let out = Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(["provider", "kimi", "models"])
        .env_clear()
        .envs(home.env())
        .env("KIMI_BASE_URL", fake.url())
        .env("KIMI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("[ ] kimi-k2.6  Kimi K2.6\n"), "{stdout}");
    assert!(
        stdout.contains("[x] kimi-k3.1-pro  Kimi K3.1 Pro"),
        "{stdout}"
    );
    assert!(!stdout.contains(HELP), "{stdout}");
    assert!(!stdout.contains('\x1b'), "no terminal codes: {stdout}");
    assert_eq!(chosen(&home), None);
}
