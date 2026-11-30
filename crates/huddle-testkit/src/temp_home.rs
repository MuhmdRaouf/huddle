//! A private home directory for every test child.

use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::guard::{processes_naming, record_home};
use crate::ports;

/// How long a drop waits for the record of a router whose lock file exists.
const LATE_RECORD_WAIT: Duration = Duration::from_secs(3);

/// How long a drop keeps removing the home while a writer still recreates it. A loaded runner
/// can hold a child's last writes for seconds; a drop that gives up earlier leaves the folder.
const REMOVAL_BUDGET: Duration = Duration::from_secs(15);

/// The file in a home's root that names the test that made it, so the suite guard can say who
/// left the home behind.
pub const TEST_NAME_FILE: &str = ".test-name";

const KEPT_FROM_PARENT: &[&str] = &["LANG", "LC_ALL", "LC_CTYPE", "USER", "LOGNAME"];

/// A directory under the OS per-user temp directory, removed on drop. Nothing here touches the
/// parent's environment: the variables reach only the children built by `command`.
pub struct TempHome {
    root: PathBuf,
    vars: Vec<(String, String)>,
    router_port: u16,
}

impl TempHome {
    /// Makes the directory, or panics: a test cannot run without it.
    #[allow(clippy::new_without_default)]
    pub fn new() -> TempHome {
        match TempHome::try_new() {
            Ok(home) => home,
            Err(err) => panic!("temp home: {err}"),
        }
    }

    fn try_new() -> io::Result<TempHome> {
        let temp = std::env::temp_dir();
        if let Some(tree) = inside_git_tree(&temp) {
            return Err(io::Error::other(format!(
                "the temp directory {} is inside the git work tree {}",
                temp.display(),
                tree.display()
            )));
        }
        let root = make_root(&temp)?;
        for dir in [
            ".claude",
            ".config",
            ".local/state",
            ".local/share",
            ".cache",
            "tmp",
            "r",
        ] {
            fs::create_dir_all(root.join(dir))?;
        }
        let name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        fs::write(root.join(TEST_NAME_FILE), format!("{name}\n"))?;
        if let Some(folder) = root.file_name().and_then(OsStr::to_str) {
            record_home(&temp, folder, &name);
        }
        let router_port = ports::free_port();
        let inherited: Vec<(String, String)> = KEPT_FROM_PARENT
            .iter()
            .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
            .collect();
        let vars = child_env(&inherited, &root, router_port);
        Ok(TempHome {
            root,
            vars,
            router_port,
        })
    }

    /// The directory, spelled as HOME names it.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory with symlinks resolved: what git prints.
    pub fn canonical_root(&self) -> io::Result<PathBuf> {
        self.root.canonicalize()
    }

    /// The router port every child of this home is told to use.
    pub fn router_port(&self) -> u16 {
        self.router_port
    }

    /// The variables a child gets: `command.env_clear().envs(home.env())`.
    pub fn env(&self) -> Vec<(String, String)> {
        self.vars.clone()
    }

    /// A command that starts with exactly this home's variables.
    pub fn command<S: AsRef<OsStr>>(&self, program: S) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        command.envs(self.vars.iter().map(|(name, value)| (name, value)));
        command
    }
}

impl TempHome {
    /// Waits up to `within` for the router record a detached start writes. Answers whether it
    /// appeared. A test that caused a spawn ends with this, so its drop can stop the router.
    pub fn settle_router(&self, within: Duration) -> bool {
        let record = self.root.join("r/huddle/router.toml");
        let deadline = Instant::now() + within;
        while !record.exists() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        true
    }
}

/// Removes the home. It finds and stops every process that names the home, and keeps removing
/// until the folder stays gone for a moment. A thread of the test's own process is not in the
/// process table: a test ends its own writers before it drops the home.
impl Drop for TempHome {
    fn drop(&mut self) {
        // A router a hook spawned can write its record after the test body ends: when its
        // lock file is already here, wait for the record before stopping it.
        if self.root.join("r/huddle/router.lock").exists() {
            self.settle_router(LATE_RECORD_WAIT);
        }
        stop_key_page_helpers(&self.root);
        stop_recorded_router(&self.root);
        // A child's last writes can land while the tree is being removed, and a writer can start
        // late: look again for writers and remove again until the folder stays gone.
        let deadline = Instant::now() + REMOVAL_BUDGET;
        loop {
            stop_writers_under(&self.root);
            let removed = fs::remove_dir_all(&self.root).is_ok();
            std::thread::sleep(Duration::from_millis(25));
            if (removed && !self.root.exists()) || Instant::now() >= deadline {
                return;
            }
        }
    }
}

/// Stops every process whose command line or environment names this home, so none can write
/// into the folder again once it is removed. The home's name is random, so only a process this
/// test caused matches. Looks again after each kill, because a killed shell can have forked.
fn stop_writers_under(root: &Path) {
    let dir = root.display().to_string();
    for _ in 0..50 {
        let Ok(found) = processes_naming(&dir) else {
            return;
        };
        if found.is_empty() {
            return;
        }
        for (pid, _) in found {
            // SAFETY: kill only sends a signal; the pid was read from ps a moment ago.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Stops each key page helper this home's runtime folder records. A helper otherwise lives
/// for its full ten minutes after the test is gone. Only a pid whose command line is a
/// `key-page` helper is signalled.
fn stop_key_page_helpers(root: &Path) {
    let Ok(entries) = fs::read_dir(root.join("r/huddle")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("key-page-") && name.ends_with(".toml")) {
            continue;
        }
        let Some(pid) = fs::read_to_string(entry.path()).ok().and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("pid = "))
                .and_then(|pid| pid.trim().parse::<libc::pid_t>().ok())
        }) else {
            continue;
        };
        let command = Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        if command.trim_end().ends_with(" key-page") {
            // SAFETY: the pid is live and its command line is a key page helper.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

/// Stops the router this home's runtime folder records: a hook or a word can start one that
/// outlives the test. Only a pid whose command line is a `router serve` is signalled.
fn stop_recorded_router(root: &Path) {
    let Some(pid) = fs::read_to_string(root.join("r/huddle/router.toml"))
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("pid = "))
                .and_then(|pid| pid.trim().parse::<libc::pid_t>().ok())
        })
    else {
        return;
    };
    let command = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    if command.contains(" router serve") {
        // SAFETY: the pid is live and its command line is a router serve.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

/// The full environment of a child rooted at `root`: the machine variables named in
/// `KEPT_FROM_PARENT`, then the private directories. Every other inherited variable is left out,
/// so owner keys, proxies and Claude Code session variables never reach a child. The child's
/// `PATH` holds the temp home's `bin` first, then the system folders: a harness check in a test
/// finds no real harness CLI from the owner's PATH. A test that sets `PATH` itself still wins.
/// A local address nothing listens on: port 9, the discard service, closed on every test machine.
const CLOSED_PORT_URL: &str = "http://127.0.0.1:9";

pub fn child_env(
    inherited: &[(String, String)],
    root: &Path,
    router_port: u16,
) -> Vec<(String, String)> {
    let path = |rel: &str| root.join(rel).display().to_string();
    let mut vars: Vec<(String, String)> = inherited
        .iter()
        .filter(|(name, _)| KEPT_FROM_PARENT.contains(&name.as_str()))
        .cloned()
        .collect();
    for (name, value) in [
        ("HOME", root.display().to_string()),
        // The temp home's bin first: a test's stand-in beats the system folders; the system
        // folders keep git, sh and ps working without the owner's own PATH.
        ("PATH", format!("{}/bin:/usr/bin:/bin", root.display())),
        ("CLAUDE_CONFIG_DIR", path(".claude")),
        ("XDG_CONFIG_HOME", path(".config")),
        ("XDG_STATE_HOME", path(".local/state")),
        ("XDG_DATA_HOME", path(".local/share")),
        ("XDG_CACHE_HOME", path(".cache")),
        ("XDG_RUNTIME_DIR", path("r")),
        ("TMPDIR", path("tmp")),
        ("HUDDLE_KEYS", "files".to_string()),
        // No test opens a real browser: this one does nothing.
        ("HUDDLE_BROWSER", "true".to_string()),
        ("HUDDLE_ROUTER_PORT", router_port.to_string()),
        // A test that forgets its ZCode stand-in resolves the entry to this missing path
        // instead of the app's fixed install paths on the test machine.
        ("ZCODE_CLI", path("no-zcode")),
        // A test that forgets its fake upstream fails here instead of calling a real provider.
        ("ZAI_BASE_URL", CLOSED_PORT_URL.to_string()),
        ("KIMI_BASE_URL", CLOSED_PORT_URL.to_string()),
        ("DEEPSEEK_BASE_URL", CLOSED_PORT_URL.to_string()),
        ("MINIMAX_BASE_URL", CLOSED_PORT_URL.to_string()),
        ("QWEN_BASE_URL", CLOSED_PORT_URL.to_string()),
        // The same for Anthropic, where every `claude-*` and unclaimed model goes.
        ("HUDDLE_ROUTER_ANTHROPIC_URL", CLOSED_PORT_URL.to_string()),
    ] {
        vars.push((name.to_string(), value));
    }
    vars
}

/// The nearest folder at or above `dir` that holds a `.git` entry, after symlinks.
pub fn inside_git_tree(dir: &Path) -> Option<PathBuf> {
    let resolved = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    resolved
        .ancestors()
        .find(|folder| folder.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}

fn make_root(temp: &Path) -> io::Result<PathBuf> {
    for _ in 0..64 {
        let tag = RandomState::new().build_hasher().finish() as u32 & 0x00ff_ffff;
        let root = temp.join(format!("h{tag:06x}"));
        match DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return Ok(root),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("no unused name for a temp home"))
}

impl TempHome {
    /// Runs git in `dir` and answers its trimmed stdout. Git sees no config of the owner's.
    pub fn git(&self, dir: &Path, args: &[&str]) -> io::Result<String> {
        let output = self
            .command("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn make_repo(&self) -> io::Result<PathBuf> {
        let repo = self.root.join("repo");
        fs::create_dir(&repo)?;
        self.git(&repo, &["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            self.git(&repo, &["config", key, value])?;
        }
        fs::write(repo.join("README.md"), "# test repo\n")?;
        self.git(&repo, &["add", "-A"])?;
        self.git(&repo, &["commit", "-q", "-m", "init"])?;
        Ok(repo)
    }
}
