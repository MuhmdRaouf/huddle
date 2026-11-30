use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The test's PATH: its shims, then links to only the system tools dist/run calls (no real gh).
fn test_path(root: &Path, shims: &Path) -> String {
    let tools = huddle_testkit::script::dist_run_tools(root).expect("tools");
    format!("{}:{}", shims.display(), tools.display())
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn pinned_version() -> String {
    let text = fs::read_to_string(repo_root().join("plugin/dist/run")).expect("read dist/run");
    text.lines()
        .find_map(|l| l.strip_prefix("version="))
        .expect("version line")
        .to_string()
}

fn write_exec(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    write_executable(path, body).expect("write");
}

/// A PATH holding a fake `uname` and, when asked, a fake `cargo`.
fn shims(root: &Path, with_cargo: bool) -> PathBuf {
    let dir = root.join("shims");
    write_exec(
        &dir.join("uname"),
        "#!/bin/sh\ncase \"$1\" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n",
    );
    if with_cargo {
        let cargo = "#!/bin/sh\necho \"$PWD $*\" >> \"$HOME/cargo-calls\"\nmkdir -p target/release\nprintf '#!/bin/sh\\necho local huddle \"$@\"\\n' > target/release/huddle\nchmod 755 target/release/huddle\n";
        write_exec(&dir.join("cargo"), cargo);
    }
    dir
}

/// A checkout with the marker file.
fn checkout(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    write_exec(
        &dir.join("crates/huddle/Cargo.toml"),
        "[package]\nname = \"huddle\"\n",
    );
    dir
}

fn run(
    home: &TempHome,
    shim_dir: &Path,
    base: &str,
    source: Option<&Path>,
    script: &Path,
    args: &[&str],
) -> Output {
    let mut cmd = Command::new("sh");
    cmd.arg(script).args(args);
    cmd.env_clear().envs(home.env());
    cmd.env("PATH", test_path(home.root(), shim_dir));
    cmd.env("HUDDLE_DOWNLOAD_BASE", base);
    if let Some(s) = source {
        cmd.env("HUDDLE_SOURCE", s);
    }
    cmd.output().expect("run dist/run")
}

fn dist_run() -> PathBuf {
    repo_root().join("plugin/dist/run")
}

fn cargo_calls(root: &Path) -> String {
    fs::read_to_string(root.join("cargo-calls")).unwrap_or_default()
}

/// A PATH holding a fake `uname` for one platform.
fn platform_shims(root: &Path, kernel: &str, machine: &str) -> PathBuf {
    let dir = root.join("shims");
    write_exec(
        &dir.join("uname"),
        &format!("#!/bin/sh\ncase \"$1\" in -s) echo {kernel} ;; -m) echo {machine} ;; esac\n"),
    );
    dir
}

/// A `curl` for tests: `ok` copies a file:// URL to `-o`; otherwise it fails like a PATH curl
/// under TLS interception and records that it ran.
fn write_curl(path: &Path, ok: bool) {
    let body = if ok {
        "#!/bin/sh\nout=\nsrc=\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -o) out=$2; shift 2 ;;\n    --max-time) shift 2 ;;\n    -*) shift ;;\n    *) src=$1; shift ;;\n  esac\ndone\np=${src#file://}\nif [ -f \"$p\" ]; then\n  cat \"$p\" >\"$out\"\n  exit 0\nfi\nexit 22\n"
    } else {
        "#!/bin/sh\necho called >>\"$HOME/curl-saw-call\"\nexit 60\n"
    };
    write_exec(path, body);
}

fn sha256_hex(path: &Path) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg("sha256sum \"$0\" 2>/dev/null || shasum -a 256 \"$0\"")
        .arg(path)
        .output()
        .expect("run sha256");
    String::from_utf8(out.stdout)
        .expect("utf8")
        .split_whitespace()
        .next()
        .expect("a digest")
        .to_string()
}

/// A release directory on disk for one asset; `base` is its file:// URL.
fn platform_release(root: &Path, asset: &str) -> String {
    let dir = root.join("release").join(format!("v{}", pinned_version()));
    fs::create_dir_all(&dir).expect("mkdir release");
    let file = dir.join(asset);
    fs::write(&file, "#!/bin/sh\necho \"fake huddle $*\"\n").expect("write asset");
    fs::write(
        dir.join("SHA256SUMS"),
        format!("{}  {asset}\n", sha256_hex(&file)),
    )
    .expect("write sums");
    format!("file://{}", root.join("release").display())
}

/// `run` with extra variables for the child, such as `HUDDLE_CURL`.
fn run_env(
    home: &TempHome,
    shim_dir: &Path,
    base: &str,
    source: Option<&Path>,
    script: &Path,
    args: &[&str],
    extra: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new("sh");
    cmd.arg(script).args(args);
    cmd.env_clear().envs(home.env());
    cmd.env("PATH", test_path(home.root(), shim_dir));
    cmd.env("HUDDLE_DOWNLOAD_BASE", base);
    if let Some(s) = source {
        cmd.env("HUDDLE_SOURCE", s);
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.output().expect("run dist/run")
}

#[test]
fn no_release_builds_with_cargo_and_marks_the_binary_local() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let version = pinned_version();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "local huddle setup\n");
    let bin_dir = root.join(".local/share/huddle/bin");
    assert!(bin_dir.join(format!("huddle-{version}")).exists());
    assert!(bin_dir.join(format!("huddle-{version}.local")).exists());
    assert!(cargo_calls(&root).contains("build --release -p huddle"));
}

#[test]
fn no_cargo_says_what_to_install_and_exits_127() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    assert_eq!(out.status.code(), Some(127));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("huddle: no huddle release is published; install Rust (cargo) to build it from the marketplace checkout\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("huddle: could not download huddle"),
        "{stderr}"
    );
}

#[test]
fn a_tampered_release_never_falls_back_to_cargo() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let version = pinned_version();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    let dir = root.join("release").join(format!("v{version}"));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("huddle-linux-amd64"), "#!/bin/sh\n").expect("asset");
    fs::write(
        dir.join("SHA256SUMS"),
        format!("{}  huddle-linux-amd64\n", "0".repeat(64)),
    )
    .expect("sums");
    let base = format!("file://{}", root.join("release").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    assert_eq!(out.status.code(), Some(127));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("huddle: huddle download failed its checksum\n"),
        "{stderr}"
    );
    assert_eq!(
        cargo_calls(&root),
        "",
        "cargo must not run after a bad checksum"
    );
}

#[test]
fn the_checkout_is_found_above_the_script_and_a_new_run_rebuilds() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    let plugin_checkout = checkout(&root, "marketplace");
    let script = plugin_checkout.join("plugin/dist/run");
    fs::create_dir_all(script.parent().expect("parent")).expect("mkdir");
    fs::copy(dist_run(), &script).expect("copy script");
    let base = format!("file://{}", root.join("none").display());

    let first = run(&home, &shim_dir, &base, None, &script, &["setup"]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = run(&home, &shim_dir, &base, None, &script, &["setup"]);
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(
        cargo_calls(&root).lines().count(),
        2,
        "each setup run builds a local checkout"
    );
    assert!(
        cargo_calls(&root)
            .lines()
            .all(|l| l.starts_with(plugin_checkout.to_str().expect("utf8")))
    );
}

#[test]
fn darwin_downloads_through_the_system_curl_not_the_path_one() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = platform_shims(&root, "Darwin", "x86_64");
    // The PATH curl fails like the Nix one under TLS interception; the system curl trusts the
    // keychain. HUDDLE_CURL stands in for the system curl.
    write_curl(&shim_dir.join("curl"), false);
    write_curl(&root.join("system-curl"), true);
    let base = platform_release(&root, "huddle-darwin-amd64");

    let out = run_env(
        &home,
        &shim_dir,
        &base,
        None,
        &dist_run(),
        &["setup"],
        &[(
            "HUDDLE_CURL",
            root.join("system-curl").to_str().expect("utf8"),
        )],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fake huddle setup\n");
    assert!(!root.join("curl-saw-call").exists(), "the PATH curl ran");
}

#[test]
fn linux_downloads_through_the_curl_on_the_path() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = platform_shims(&root, "Linux", "x86_64");
    write_curl(&shim_dir.join("curl"), true);
    write_curl(&root.join("system-curl"), false);
    let base = platform_release(&root, "huddle-linux-amd64");

    let out = run_env(
        &home,
        &shim_dir,
        &base,
        None,
        &dist_run(),
        &["setup"],
        &[(
            "HUDDLE_CURL",
            root.join("system-curl").to_str().expect("utf8"),
        )],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fake huddle setup\n");
    assert!(!root.join("curl-saw-call").exists(), "the failing curl ran");
}

#[test]
fn t12_the_cargo_build_log_lives_in_the_cache_folder() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    assert_eq!(out.status.code(), Some(0));
    assert!(root.join(".cache/huddle/build.log").exists());
    assert!(!root.join(".local/share/huddle/bin/build.log").exists());
}

#[test]
fn t12_a_relative_cache_variable_is_ignored_by_the_script() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run_env(
        &home,
        &shim_dir,
        &base,
        Some(&src),
        &dist_run(),
        &["setup"],
        &[("XDG_CACHE_HOME", "relative-cache")],
    );

    assert_eq!(out.status.code(), Some(0));
    assert!(root.join(".cache/huddle/build.log").exists());
}

#[test]
fn x15_a_local_build_says_it_is_building_and_names_the_log() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let version = pinned_version();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let download =
        format!("huddle: downloading huddle {version} ({base}/v{version}/huddle-linux-amd64)\n");
    let log_path = root.join(".cache/huddle/build.log");
    let building = format!(
        "huddle: building huddle, this takes a few minutes; log: {}",
        log_path.display()
    );
    assert!(
        stderr.matches(building.as_str()).count() == 1,
        "the building line names the log exactly once: {stderr}"
    );
    let download_at = stderr.find(download.as_str()).expect("a download line");
    let building_at = stderr.find(building.as_str()).expect("the building line");
    assert!(
        download_at < building_at,
        "the building line follows the download line: {stderr}"
    );
}

#[test]
fn s49_a_failed_move_of_the_built_binary_exits_and_leaves_no_link() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let version = pinned_version();
    let shim_dir = shims(&root, true);
    write_exec(
        &shim_dir.join("mv"),
        "#!/bin/sh\ncase \"$3\" in */huddle-[0-9]*) exit 1 ;; esac\nexec /bin/mv \"$@\"\n",
    );
    let src = checkout(&root, "src");
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, Some(&src), &dist_run(), &["setup"]);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("could not copy the built huddle"),
        "{stderr}"
    );
    let bin_dir = root.join(".local/share/huddle/bin");
    let link = bin_dir.join("huddle");
    assert!(
        fs::symlink_metadata(&link).is_err() || link.exists(),
        "bin/huddle dangles"
    );
    let left: Vec<String> = fs::read_dir(&bin_dir)
        .expect("read bin")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".huddle.") || n == &format!("huddle-{version}.local"))
        .collect();
    assert!(left.is_empty(), "left in bin: {left:?}");
}

#[test]
fn s49_a_killed_download_leaves_no_temp_file() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    // The curl writes half a file, then the script is killed: its pid is in the temp name.
    write_exec(
        &shim_dir.join("curl"),
        "#!/bin/sh\nout=\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -o) out=$2; shift 2 ;;\n    *) shift ;;\n  esac\ndone\necho partial >\"$out\"\npid=${out##*/.huddle.}\npid=${pid%%.*}\nkill -TERM \"$pid\"\nexit 0\n",
    );
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, None, &dist_run(), &["setup"]);

    assert_eq!(
        out.status.code(),
        Some(143),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let left: Vec<String> = fs::read_dir(root.join(".cache/huddle"))
        .expect("read cache")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".huddle."))
        .collect();
    assert!(left.is_empty(), "temp files left in the cache: {left:?}");
}

#[test]
fn c04_a_hangup_exits_129_and_leaves_no_temp_file() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    // The curl writes half a file, then the terminal hangs up: the pid is in the temp name.
    write_exec(
        &shim_dir.join("curl"),
        "#!/bin/sh\nout=\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -o) out=$2; shift 2 ;;\n    *) shift ;;\n  esac\ndone\necho partial >\"$out\"\npid=${out##*/.huddle.}\npid=${pid%%.*}\nkill -HUP \"$pid\"\nexit 0\n",
    );
    let base = format!("file://{}", root.join("none").display());

    let out = run(&home, &shim_dir, &base, None, &dist_run(), &["setup"]);

    assert_eq!(
        out.status.code(),
        Some(129),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let left: Vec<String> = fs::read_dir(root.join(".cache/huddle"))
        .expect("read cache")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".huddle."))
        .collect();
    assert!(left.is_empty(), "temp files left in the cache: {left:?}");
}

/// A `curl` on PATH that writes `code` where `-w` puts the HTTP status and exits `rc`.
fn failing_curl(dir: &Path, code: &str, rc: u8) {
    write_exec(
        &dir.join("curl"),
        &format!("#!/bin/sh\nprintf '%s' '{code}'\nexit {rc}\n"),
    );
}

/// Setup against `https://releases.invalid/download` with a cargo shim and the given curl.
fn setup_with_curl(code: &str, rc: u8) -> (TempHome, Output) {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    failing_curl(&shim_dir, code, rc);
    let src = checkout(&root, "src");
    let out = run(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        Some(&src),
        &dist_run(),
        &["setup"],
    );
    (home, out)
}

#[test]
fn c04_an_http_503_is_named_and_builds_nothing() {
    let (home, out) = setup_with_curl("503", 22);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(stderr.contains("answered HTTP 503"), "{stderr}");
    assert!(
        !stderr.contains("no huddle release is published"),
        "{stderr}"
    );
    assert!(
        stderr.contains("huddle: could not download huddle"),
        "{stderr}"
    );
    assert!(cargo_calls(home.root()).is_empty(), "a build started");
}

#[test]
fn c04_a_write_failure_is_named_and_builds_nothing() {
    let (home, out) = setup_with_curl("", 23);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(stderr.contains("could not write the download"), "{stderr}");
    assert!(
        !stderr.contains("no huddle release is published"),
        "{stderr}"
    );
    assert!(cargo_calls(home.root()).is_empty(), "a build started");
}

#[test]
fn c04_a_real_http_404_means_no_release() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    failing_curl(&shim_dir, "404", 22);
    let src = checkout(&root, "src");

    let out = run(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        Some(&src),
        &dist_run(),
        &["setup"],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(
        stderr.contains("huddle: no huddle release is published; install Rust (cargo) to build it from the marketplace checkout\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("huddle: could not download huddle"),
        "{stderr}"
    );
    assert!(!stderr.contains("answered HTTP"), "{stderr}");
}

/// A `curl` on PATH that fails like a machine that is offline: it cannot resolve the host.
fn offline_curl(dir: &Path) {
    write_exec(&dir.join("curl"), "#!/bin/sh\nexit 6\n");
}

#[test]
fn s52_an_offline_setup_says_the_network_failed_and_builds_nothing() {
    for with_cargo in [false, true] {
        let home = TempHome::new();
        let root = home.root().to_path_buf();
        let shim_dir = shims(&root, with_cargo);
        offline_curl(&shim_dir);
        let src = checkout(&root, "src");
        let base = "https://releases.invalid/download";

        let out = run(&home, &shim_dir, base, Some(&src), &dist_run(), &["setup"]);

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(127), "cargo {with_cargo}: {stderr}");
        assert!(
            !stderr.contains("no huddle release is published"),
            "cargo {with_cargo}: an offline machine is told no release exists: {stderr}"
        );
        assert!(
            stderr.contains("could not reach"),
            "cargo {with_cargo}: the network failure is not named: {stderr}"
        );
        assert!(
            cargo_calls(&root).is_empty(),
            "cargo {with_cargo}: an offline setup started a local build"
        );
    }
}

/// An installed huddle `version`, linked: it answers `--version` and echoes every other call.
fn installed(root: &Path, version: &str, local: bool) {
    let bin = root.join(".local/share/huddle/bin");
    write_exec(
        &bin.join(format!("huddle-{version}")),
        &format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo \"huddle {version}\"; exit 0; }}\necho \"installed huddle {version} $*\"\n"
        ),
    );
    if local {
        fs::write(bin.join(format!("huddle-{version}.local")), "").expect("mark local");
    }
    std::os::unix::fs::symlink(format!("huddle-{version}"), bin.join("huddle")).expect("link");
}

fn link_of(root: &Path) -> PathBuf {
    fs::read_link(root.join(".local/share/huddle/bin/huddle")).expect("huddle is a link")
}

/// A folder holding only the tools dist/run needs, without curl: links to the system ones.
fn tools_without_curl(root: &Path) -> PathBuf {
    let dir = root.join("tools");
    fs::create_dir_all(&dir).expect("mkdir tools");
    for tool in [
        "mkdir",
        "chmod",
        "mv",
        "rm",
        "ln",
        "readlink",
        "sed",
        "dirname",
        "sleep",
        "shasum",
        "sha256sum",
        "cp",
        "cat",
    ] {
        for folder in ["/bin", "/usr/bin"] {
            let path = Path::new(folder).join(tool);
            if path.exists() && !dir.join(tool).exists() {
                std::os::unix::fs::symlink(&path, dir.join(tool)).expect("link tool");
            }
        }
    }
    dir
}

fn run_without_curl(home: &TempHome, shim_dir: &Path, source: &Path, args: &[&str]) -> Output {
    let tools = tools_without_curl(home.root());
    // The PATH below has no sh: the child resolves its program on it.
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(dist_run()).args(args);
    cmd.env_clear().envs(home.env());
    cmd.env(
        "PATH",
        format!("{}:{}", shim_dir.display(), tools.display()),
    );
    cmd.env("HUDDLE_DOWNLOAD_BASE", "https://releases.invalid/download");
    cmd.env("HUDDLE_SOURCE", source);
    cmd.output().expect("run dist/run")
}

#[test]
fn s83_an_unreachable_download_with_nothing_installed_stops() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    offline_curl(&shim_dir);
    let src = checkout(&root, "src");

    let out = run(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        Some(&src),
        &dist_run(),
        &["setup"],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(
        stderr.contains("huddle: could not download huddle"),
        "{stderr}"
    );
    assert!(fs::symlink_metadata(root.join(".local/share/huddle/bin/huddle")).is_err());
    assert!(cargo_calls(&root).is_empty());
}

#[test]
fn s83_an_unreachable_download_keeps_an_installed_build_and_sets_up_with_it() {
    // An older release under a newer plugin, and a local build of the plugin's own version.
    for (version, local) in [("0.0.1".to_string(), false), (pinned_version(), true)] {
        let home = TempHome::new();
        let root = home.root().to_path_buf();
        let shim_dir = shims(&root, true);
        offline_curl(&shim_dir);
        let src = checkout(&root, "src");
        installed(&root, &version, local);

        let out = run(
            &home,
            &shim_dir,
            "https://releases.invalid/download",
            Some(&src),
            &dist_run(),
            &["setup", "--install"],
        );

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{version}: {stderr}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("installed huddle {version} setup --install\n")
        );
        assert!(
            stderr.contains(&format!("keeping the installed huddle {version}")),
            "{stderr}"
        );
        assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{version}")));
        assert!(cargo_calls(&root).is_empty(), "{version}: a build started");
    }
}

#[test]
fn s83_no_curl_is_named_and_stops_when_nothing_is_installed() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");

    let out = run_without_curl(&home, &shim_dir, &src, &["setup"]);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(stderr.contains("curl is not installed"), "{stderr}");
    assert!(!stderr.contains("could not reach"), "{stderr}");
    assert!(cargo_calls(&root).is_empty(), "a build started");
}

#[test]
fn s83_no_curl_keeps_an_installed_build() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    let src = checkout(&root, "src");
    installed(&root, "0.0.1", false);

    let out = run_without_curl(&home, &shim_dir, &src, &["setup", "--install"]);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("curl is not installed"), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "installed huddle 0.0.1 setup --install\n"
    );
}

#[test]
fn s83_update_keeps_an_unreachable_download_an_error() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    installed(&root, "0.0.1", false);
    // GitHub answers the latest release; the download itself cannot be reached.
    let latest = root.join("latest.json");
    fs::write(&latest, "{\"tag_name\": \"v9.9.9\"}\n").expect("latest");
    write_exec(
        &shim_dir.join("curl"),
        "#!/bin/sh\nout=\nsrc=\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    -o) out=$2; shift 2 ;;\n    --max-time|-H|--proto|--proto-redir) shift 2 ;;\n    -*) shift ;;\n    *) src=$1; shift ;;\n  esac\ndone\ncase \"$src\" in file://*) cat \"${src#file://}\" ;; *) exit 6 ;; esac\n",
    );

    let out = run_env(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        None,
        &dist_run(),
        &["update"],
        &[("HUDDLE_LATEST_URL", &format!("file://{}", latest.display()))],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(127), "{stderr}");
    assert!(!stderr.contains("keeping the installed"), "{stderr}");
    assert_eq!(link_of(&root), PathBuf::from("huddle-0.0.1"));
}

#[test]
fn s83_update_without_curl_names_it_and_stays() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, false);
    let src = checkout(&root, "src");
    installed(&root, "0.0.1", false);

    let out = run_without_curl(&home, &shim_dir, &src, &["update"]);

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "huddle: could not check for updates (curl is not installed). You stay on 0.0.1.\n"
    );
    assert_eq!(link_of(&root), PathBuf::from("huddle-0.0.1"));
}

#[test]
fn c04_an_unreachable_download_with_a_broken_install_stops_and_says_why() {
    // A link to a binary whose --version fails, and a link to nothing.
    for broken in ["fails", "dangling"] {
        let home = TempHome::new();
        let root = home.root().to_path_buf();
        let shim_dir = shims(&root, true);
        offline_curl(&shim_dir);
        let src = checkout(&root, "src");
        let bin = root.join(".local/share/huddle/bin");
        fs::create_dir_all(&bin).expect("mkdir bin");
        if broken == "fails" {
            write_exec(&bin.join("huddle-0.0.1"), "#!/bin/sh\nexit 1\n");
        }
        std::os::unix::fs::symlink("huddle-0.0.1", bin.join("huddle")).expect("link");

        let out = run(
            &home,
            &shim_dir,
            "https://releases.invalid/download",
            Some(&src),
            &dist_run(),
            &["setup", "--install"],
        );

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(127), "{broken}: {stderr}");
        assert!(
            !stderr.contains("keeping the installed"),
            "{broken}: {stderr}"
        );
        assert!(
            stderr.contains("huddle: could not download huddle"),
            "{broken}: {stderr}"
        );
        assert!(cargo_calls(&root).is_empty(), "{broken}: a build started");
    }
}

#[test]
fn s83_a_cache_folder_that_cannot_be_made_keeps_an_installed_build() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    offline_curl(&shim_dir);
    let src = checkout(&root, "src");
    installed(&root, "0.0.1", false);
    // A file where the cache folder goes: it cannot be made.
    fs::create_dir_all(root.join(".cache")).expect("mkdir .cache");
    fs::write(root.join(".cache/huddle"), "").expect("block the cache folder");

    let out = run(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        Some(&src),
        &dist_run(),
        &["setup", "--install"],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("keeping the installed huddle 0.0.1"),
        "{stderr}"
    );
}

#[test]
fn s83_an_absolute_link_is_kept_under_its_version() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let shim_dir = shims(&root, true);
    offline_curl(&shim_dir);
    let src = checkout(&root, "src");
    installed(&root, "0.0.1", false);
    let bin = root.join(".local/share/huddle/bin");
    fs::remove_file(bin.join("huddle")).expect("unlink");
    std::os::unix::fs::symlink(bin.join("huddle-0.0.1"), bin.join("huddle")).expect("link");

    let out = run(
        &home,
        &shim_dir,
        "https://releases.invalid/download",
        Some(&src),
        &dist_run(),
        &["setup", "--install"],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("keeping the installed huddle 0.0.1\n"),
        "the kept line names a path, not a version: {stderr}"
    );
}
