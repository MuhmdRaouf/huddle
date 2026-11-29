//! Opens a link in the browser on this machine, for words that run without a terminal: the key
//! page and the models tick list. The link is always printed too, so a browser that does not
//! start costs nothing.

use std::process::{Command, Stdio};

use huddle_config::env::Env;

/// Something that can open a link. Tests hand a fake; words use [`SystemBrowser`].
pub trait Browser {
    /// True when the browser command started.
    fn open(&self, url: &str) -> bool;
}

/// `open` on macOS, `xdg-open` elsewhere; `HUDDLE_BROWSER` replaces either.
pub struct SystemBrowser<'a> {
    pub env: &'a Env,
}

impl Browser for SystemBrowser<'_> {
    fn open(&self, url: &str) -> bool {
        let default = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let program = self
            .env
            .get("HUDDLE_BROWSER")
            .filter(|value| !value.is_empty())
            .unwrap_or(default);
        Command::new(program)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
}
