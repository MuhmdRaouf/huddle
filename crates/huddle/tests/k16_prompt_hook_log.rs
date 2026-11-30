//! K16: the prompt hook says in router.log why it restarts the router, and the router says who
//! started it.

use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

fn huddle(home: &TempHome, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("CLAUDE_CONFIG_DIR", home.root().join(".claude"))
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .output()
        .expect("run huddle")
}

fn port_open(port: u16) -> bool {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().expect("addr");
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

fn wait_for(port: u16, want_open: bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if port_open(port) == want_open {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

struct StopOnDrop<'a>(&'a TempHome, u16);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = huddle(self.0, self.1, &["router", "stop"]);
    }
}

fn log_of(home: &TempHome) -> String {
    std::fs::read_to_string(home.root().join(".local/state/huddle/router.log")).unwrap_or_default()
}

#[test]
fn k16_the_prompt_hook_logs_why_it_restarts_the_router() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    assert_eq!(
        huddle(&home, port, &["setup", "--install"]).status.code(),
        Some(0)
    );
    assert!(wait_for(port, true), "router up after setup");
    assert_eq!(
        huddle(&home, port, &["router", "stop"]).status.code(),
        Some(0)
    );
    assert!(wait_for(port, false), "router stopped");

    huddle(&home, port, &["hook", "prompt-submit"]);
    assert!(wait_for(port, true), "the router came back");
    thread::sleep(Duration::from_millis(500));

    let log = log_of(&home);
    assert!(
        log.contains("huddle-router: prompt-submit probe: no router record"),
        "{log}"
    );
    assert!(log.contains("by=prompt-submit"), "{log}");
    assert!(log.contains("by=setup"), "{log}");
    assert!(
        log.contains("exit pid=") && log.contains("reason=SIGTERM"),
        "{log}"
    );
}

#[test]
fn s09_a_router_that_cannot_start_is_retried_once_a_minute_not_on_every_prompt() {
    let home = TempHome::new();
    let port = free_port();
    let state = home.root().join(".local/state/huddle");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("settings-ledger.toml"), "").unwrap();
    let _stop = StopOnDrop(&home, port);
    // The router's port bound by this test and never listened on: the hook's probe finds no
    // router, and every daemon a start spawns fails to listen on the port and exits.
    let _held = HeldPort::bind(port);
    for _ in 0..3 {
        huddle(&home, port, &["hook", "prompt-submit"]);
        thread::sleep(Duration::from_millis(300));
    }
    let starts = log_of(&home).matches("starting the router").count();
    assert_eq!(starts, 1, "{}", log_of(&home));
    assert!(!port_open(port));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !log_of(&home).contains("cannot listen on") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        log_of(&home).contains("cannot listen on"),
        "the start failed on the held port: {}",
        log_of(&home)
    );
}

/// A TCP socket bound to 127.0.0.1:port that never listens, closed on drop. A connect to the
/// port finds no listener, and a second bind to it fails with "address in use".
struct HeldPort {
    _fd: OwnedFd,
}

impl HeldPort {
    fn bind(port: u16) -> HeldPort {
        // SAFETY: plain socket calls on a descriptor this test owns from here on.
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
        // SAFETY: fd is a fresh descriptor nothing else owns.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: an all-zero sockaddr_in is a valid value.
        let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        #[cfg(target_os = "macos")]
        {
            addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        }
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        // SAFETY: addr is a valid sockaddr_in of the length passed.
        let bound = unsafe {
            libc::bind(
                owned.as_raw_fd(),
                std::ptr::addr_of!(addr).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        assert_eq!(bound, 0, "bind: {}", std::io::Error::last_os_error());
        HeldPort { _fd: owned }
    }
}
