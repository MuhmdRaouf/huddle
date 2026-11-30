//! S90: a providers.toml that does not parse never stops the router from starting. The router
//! starts with no provider lane, Claude models reach Anthropic, a provider model is refused
//! with an answer naming the file, and the hook still brings a stopped router back.

mod e2e_support;

use e2e_support::{request, upstream};
use huddle_testkit::settle::wait_gone;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::process::Output;
use std::thread;
use std::time::{Duration, Instant};

const KEY: &str = "FAKE-TOKEN-0000";
const BROKEN: &str = "providers = [\"kimi\"\nFAKE-TOKEN-0000 = = 1\n";
const JSON: (&str, &str) = ("content-type", "application/json");
const CLAUDE_BODY: &[u8] = br#"{"model":"claude-test","max_tokens":1,"messages":[]}"#;
const KIMI_BODY: &[u8] = br#"{"model":"kimi-k3","max_tokens":1,"messages":[]}"#;

struct Home {
    home: TempHome,
    anthropic: String,
    kimi: String,
}

impl Home {
    fn huddle(&self, args: &[&str]) -> Output {
        self.home
            .command(env!("CARGO_BIN_EXE_huddle"))
            .args(args)
            .env("HUDDLE_ROUTER_ANTHROPIC_URL", &self.anthropic)
            .env("KIMI_BASE_URL", &self.kimi)
            .env("KIMI_API_KEY", KEY)
            .output()
            .expect("run huddle")
    }

    fn break_providers(&self) {
        let dir = self.home.root().join(".config/huddle");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("providers.toml"), BROKEN).expect("write");
    }

    fn port(&self) -> u16 {
        self.home.router_port()
    }

    /// Waits until the router answers its health path; the answer's body.
    fn healthy(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(reply) =
                e2e_support::try_request(self.port(), "GET", "/huddle-router/health", &[], b"")
                && reply.status == 200
                && reply.body.contains("huddle-router")
            {
                return reply.body;
            }
            assert!(Instant::now() < deadline, "the router never answered");
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop(&self) {
        let _ = self.huddle(&["router", "stop"]);
    }
}

fn home() -> (Home, impl Sized, impl Sized) {
    let anthropic = upstream(r#"{"from":"anthropic"}"#);
    let kimi = upstream(r#"{"from":"kimi"}"#);
    let home = Home {
        home: TempHome::new(),
        anthropic: anthropic.url(),
        kimi: kimi.url(),
    };
    (home, anthropic, kimi)
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn s90_a_broken_providers_file_does_not_stop_the_start() {
    let (home, _anthropic, _kimi) = home();
    home.break_providers();

    let out = home.huddle(&["router", "start"]);
    let said = text(&out);
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(
        said.contains("providers.toml does not parse (line 2, column "),
        "{said}"
    );
    assert!(!said.contains(KEY), "{said}");

    let health = home.healthy();
    assert!(health.contains("\"providers\":[]"), "{health}");
    let claude = request(home.port(), "POST", "/v1/messages", &[JSON], CLAUDE_BODY);
    assert_eq!(claude.status, 200, "{}", claude.body);
    assert!(claude.body.contains("anthropic"), "{}", claude.body);
    let kimi = request(home.port(), "POST", "/v1/messages", &[JSON], KIMI_BODY);
    assert_eq!(kimi.status, 400, "{}", kimi.body);
    assert!(kimi.body.contains("providers.toml"), "{}", kimi.body);
    assert!(!kimi.body.contains(KEY), "{}", kimi.body);
    home.stop();

    // The same through the session-start hook: it needs an install, then a stopped router.
    let setup = home.huddle(&["setup", "--install"]);
    assert_eq!(setup.status.code(), Some(0), "{}", text(&setup));
    home.stop();
    home.break_providers();
    let hook = home.huddle(&["hook", "session-start"]);
    assert_eq!(hook.status.code(), Some(0), "{}", text(&hook));
    let health = home.healthy();
    assert!(health.contains("\"providers\":[]"), "{health}");
    home.home.settle_router(Duration::from_secs(10));
    assert!(
        wait_gone(
            home.home.root(),
            "router start --by",
            Duration::from_secs(10)
        ),
        "the detached router start ended"
    );
    home.stop();
}
