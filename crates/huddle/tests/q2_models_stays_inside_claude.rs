//! Q2: `huddle provider <p> models` off a terminal (how `/huddle:<p>:models` runs it in Claude
//! Code) prints the list and the tick list's link and opens nothing; `--open` opens the tick list;
//! `--json` prints the shown rows for Claude's dialog. The real binary runs in a temp home; the
//! browser is a script that records the link it was handed.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Output, Stdio};

use huddle_testkit::ports::free_port;
use huddle_testkit::temp_home::TempHome;
use serde_json::{Value, json};

/// A made-up key, so the list never asks the OS keystore.
const KEY: &str = "sk-q2-made-up-key-0123456789";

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

    fn run(&self, args: &[&str]) -> Output {
        self.home
            .command(env!("CARGO_BIN_EXE_huddle"))
            .args(args)
            .env("KIMI_API_KEY", KEY)
            .env("KIMI_BASE_URL", format!("http://127.0.0.1:{}", free_port()))
            .env("HUDDLE_BROWSER", &self.browser)
            .stdin(Stdio::null())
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
fn q2_the_bare_word_prints_the_list_and_the_link_and_opens_nothing() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(stdout.contains("[x] Kimi K3.1 Pro\n"), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines[lines.len() - 2].starts_with("pick: huddle provider kimi models add \""),
        "{stdout}"
    );
    assert!(
        stdout.ends_with(&format!("\nopen in your browser: {}\n", world.tick_list())),
        "{stdout}"
    );
    assert_eq!(world.handed(), None, "the bare word opens no browser");
}

#[test]
fn q2_open_opens_the_tick_list() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models", "--open"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(stdout.contains("[x] Kimi K3.1 Pro\n"), "{stdout}");
    assert!(
        stdout.ends_with(&format!("opened in your browser: {}\n", world.tick_list())),
        "{stdout}"
    );
    assert_eq!(world.handed(), Some(world.tick_list()));
}

#[test]
fn q2_no_open_is_not_a_word() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models", "--no-open"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stdout));
    assert!(
        !text(&out.stderr).contains("--no-open"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(world.handed(), None);
}

#[test]
fn q2_json_prints_the_shown_rows_and_opens_nothing() {
    let world = World::new();
    let out = world.run(&["provider", "kimi", "models", "--json"]);
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    let rows: Value = serde_json::from_str(&stdout).expect("one JSON value");
    let rows = rows.as_array().expect("an array of rows");
    let picked = rows
        .iter()
        .find(|row| row["id"] == "kimi-k3.1-pro")
        .expect("the newest kimi model is listed");
    assert_eq!(
        picked,
        &json!({"id": "kimi-k3.1-pro", "name": "Kimi K3.1 Pro", "state": "known", "picked": true,
                "written": false})
    );
    for row in rows {
        let mut keys: Vec<&String> = row.as_object().expect("a row").keys().collect();
        keys.sort();
        assert_eq!(keys, ["id", "name", "picked", "state", "written"], "{row}");
    }
    assert_eq!(world.handed(), None);
}
