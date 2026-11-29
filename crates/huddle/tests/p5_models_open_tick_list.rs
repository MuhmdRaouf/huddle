//! P5: `huddle provider <p> models` off a terminal (how `/huddle:<p>:models` runs it in Claude
//! Code) prints the list and opens the dashboard's tick list for that provider. The real binary
//! runs in a temp home; the browser is a script that records the link it was handed.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;

/// A made-up key, so the list never asks the OS keystore.
const KEY: &str = "sk-p5-made-up-key-0123456789";

struct World {
    home: TempHome,
    browser: PathBuf,
    handed: PathBuf,
}

impl World {
    fn new() -> World {
        let home = TempHome::new();
        let handed = home.root().join("tmp/browser-url");
        let browser = home.root().join("tmp/fake-browser");
        fs::write(
            &browser,
            format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", handed.display()),
        )
        .expect("script");
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).expect("chmod");
        World {
            home,
            browser,
            handed,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.home.command(env!("CARGO_BIN_EXE_huddle"));
        command
            .args(args)
            .env("KIMI_API_KEY", KEY)
            .env("KIMI_BASE_URL", format!("http://127.0.0.1:{}", free_port()))
            .stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .env("HUDDLE_BROWSER", &self.browser)
            .output()
            .expect("run huddle")
    }

    /// The link the browser script got. The script starts detached, so it gets a moment.
    fn handed(&self) -> Option<String> {
        for _ in 0..100 {
            if let Ok(url) = fs::read_to_string(&self.handed) {
                return Some(url);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        None
    }

    fn tick_list(&self) -> String {
        format!(
            "http://127.0.0.1:{}/#providers?provider=kimi",
            self.home.router_port()
        )
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn p5_off_a_terminal_the_list_prints_and_opens_the_tick_list() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(stdout.contains("[x] kimi-k3  Kimi K3\n"), "{stdout}");
    assert!(
        stdout.ends_with(&format!("opened in your browser: {}\n", world.tick_list())),
        "{stdout}"
    );
    assert_eq!(world.handed(), Some(world.tick_list()));
}

#[test]
fn p5_no_open_prints_the_list_only() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models", "--no-open"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.ends_with("pick: huddle provider kimi models add <id>\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("browser"), "{stdout}");
    assert_eq!(world.handed(), None);
}

#[test]
fn p5_add_remove_and_set_never_open_the_browser() {
    let world = World::new();
    for args in [
        &["provider", "kimi", "models", "add", "kimi-k3"][..],
        &["provider", "kimi", "models", "remove", "kimi-k3"][..],
        &["provider", "kimi", "models", "set", "kimi-k3"][..],
    ] {
        let out = world.run(args);
        let stdout = text(&out.stdout);
        assert!(!stdout.contains("browser"), "{args:?}: {stdout}");
    }
    assert_eq!(world.handed(), None);
}

#[test]
fn p5_a_browser_that_cannot_start_still_prints_the_link_and_exits_0() {
    let world = World::new();
    let out = world
        .command(&["provider", "kimi", "models"])
        .env("HUDDLE_BROWSER", world.home.root().join("no-such-browser"))
        .output()
        .expect("run huddle");
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(
        stdout.ends_with(&format!("open in your browser: {}\n", world.tick_list())),
        "{stdout}"
    );
}
