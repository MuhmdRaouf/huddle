use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const OLD: &str = "0.0.1";

/// The test's PATH: its shims, then links to only the system tools dist/run calls (no real gh).
fn test_path(root: &Path) -> String {
    let tools = huddle_testkit::script::dist_run_tools(root).expect("tools");
    format!("{}:{}", shims(root).display(), tools.display())
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn dist_run() -> PathBuf {
    repo_root().join("plugin/dist/run")
}

fn pinned_version() -> String {
    let text = fs::read_to_string(dist_run()).expect("read dist/run");
    text.lines()
        .find_map(|l| l.strip_prefix("version="))
        .expect("dist/run has a version= line")
        .to_string()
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

/// A stand-in binary: it answers `--version`, reports the router version kept in
/// `$HOME/router-version`, and a `router start` moves that file to its own version and logs
/// the call in `$HOME/router-calls`.
fn fake_binary(version: &str) -> String {
    format!(
        r#"#!/bin/sh
case "$*" in
  "--version") echo "huddle {version}" ;;
  "router status --json")
    [ -f "$HOME/router-version" ] || exit 6
    echo "{{\"running\":true,\"version\":\"$(cat "$HOME/router-version")\"}}" ;;
  "router start")
    echo "{version}" > "$HOME/router-version"
    echo "start {version}" >> "$HOME/router-calls" ;;
esac
"#
    )
}

fn shims(root: &Path) -> PathBuf {
    let dir = root.join("shims");
    fs::create_dir_all(&dir).expect("mkdir shims");
    write_executable(
        &dir.join("uname"),
        "#!/bin/sh\ncase \"$1\" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n",
    )
    .expect("write uname");
    dir
}

fn fake_release(root: &Path, version: &str, bad_digest: bool) -> String {
    let dir = root.join("release").join(format!("v{version}"));
    fs::create_dir_all(&dir).expect("mkdir release");
    let asset = dir.join("huddle-linux-amd64");
    fs::write(&asset, fake_binary(version)).expect("write asset");
    let digest = if bad_digest {
        "0".repeat(64)
    } else {
        sha256_hex(&asset)
    };
    fs::write(
        dir.join("SHA256SUMS"),
        format!("{digest}  huddle-linux-amd64\n"),
    )
    .expect("write sums");
    format!("file://{}", root.join("release").display())
}

/// A home with `version` installed, linked and running as the router.
fn install(root: &Path, version: &str) {
    let bin = root.join(".local/share/huddle/bin");
    fs::create_dir_all(&bin).expect("mkdir bin");
    write_executable(
        &bin.join(format!("huddle-{version}")),
        &fake_binary(version),
    )
    .expect("write binary");
    symlink(format!("huddle-{version}"), bin.join("huddle")).expect("link");
    fs::write(root.join("router-version"), version).expect("router version");
}

/// A fake "latest release" answer: GitHub's JSON with the tag, as a file:// URL.
fn latest_url(root: &Path, tag: &str) -> String {
    let path = root.join("latest.json");
    fs::write(
        &path,
        format!("{{\n  \"tag_name\": \"v{tag}\",\n  \"draft\": false\n}}\n"),
    )
    .expect("write latest");
    format!("file://{}", path.display())
}

fn update(home: &TempHome, base: &str, latest: &str) -> Output {
    let mut cmd = Command::new("sh");
    cmd.arg(dist_run()).arg("update");
    cmd.env_clear().envs(home.env());
    cmd.env("PATH", test_path(home.root()));
    cmd.env("HUDDLE_DOWNLOAD_BASE", base);
    cmd.env("HUDDLE_LATEST_URL", latest);
    cmd.output().expect("run dist/run update")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn link_of(root: &Path) -> PathBuf {
    fs::read_link(root.join(".local/share/huddle/bin/huddle")).expect("huddle is a symlink")
}

fn router_calls(root: &Path) -> String {
    fs::read_to_string(root.join("router-calls")).unwrap_or_default()
}

#[test]
fn e3_update_newer_published_switches_the_link_and_hands_the_router_over() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let new = pinned_version();
    install(&root, OLD);
    let base = fake_release(&root, &new, false);

    let out = update(&home, &base, &latest_url(&root, &new));

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(stdout_of(&out), format!("huddle {OLD} → {new}\n"));
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{new}")));
    assert!(
        root.join(format!(".local/share/huddle/bin/huddle-{OLD}"))
            .exists()
    );
    assert_eq!(router_calls(&root), format!("start {new}\n"));
    assert!(
        !root.join(".claude/settings.json").exists(),
        "update never touches settings.json"
    );
}

#[test]
fn e3_update_nothing_newer_says_so_and_does_nothing() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let new = pinned_version();
    install(&root, &new);
    let base = fake_release(&root, &new, false);

    let out = update(&home, &base, &latest_url(&root, &new));

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        stdout_of(&out),
        format!("huddle {new} is the latest published version. Nothing to update.\n")
    );
    assert_eq!(router_calls(&root), "");
}

#[test]
fn u1_update_says_only_the_latest_published_version() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let pinned = pinned_version();
    install(&root, &pinned);
    let base = fake_release(&root, &pinned, false);

    let out = update(&home, &base, &latest_url(&root, &pinned));

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        stdout_of(&out),
        format!("huddle {pinned} is the latest published version. Nothing to update.\n")
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{pinned}")));
}

#[test]
fn x12_plugin_ahead_of_the_binary_names_both_versions_and_exits_1() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let plugin = pinned_version();
    install(&root, OLD);
    let base = fake_release(&root, OLD, false);

    let out = update(&home, &base, &latest_url(&root, OLD));

    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains(OLD), "{stderr}");
    assert!(stderr.contains(&plugin), "{stderr}");
    assert!(stderr.contains("/huddle:setup"), "{stderr}");
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
    assert_eq!(router_calls(&root), "");
}

#[test]
fn e3_update_unreachable_github_keeps_the_installed_version() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    let base = fake_release(&root, &pinned_version(), false);
    let missing = format!("file://{}", root.join("no-such-answer.json").display());

    let out = update(&home, &base, &missing);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        stdout_of(&out),
        format!("huddle: could not check for updates (GitHub unreachable). You stay on {OLD}.\n")
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
    assert_eq!(router_calls(&root), "");
}

#[test]
fn e3_update_binary_newer_than_the_plugin_points_to_the_plugin_update() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let plugin = pinned_version();
    let newer = "99.0.0";
    install(&root, OLD);
    let base = fake_release(&root, newer, false);

    let out = update(&home, &base, &latest_url(&root, newer));

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        stdout_of(&out),
        format!("huddle {OLD} → {newer}\nPlugin is {plugin}: run /plugin to update it too.\n")
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{newer}")));
}

#[test]
fn e3_update_never_builds() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    // The release the answer names has no assets, so the download fails.
    let base = format!("file://{}", root.join("release").display());
    let cargo_log = root.join("cargo-calls");
    write_executable(
        &shims(&root).join("cargo"),
        &format!("#!/bin/sh\necho \"$*\" >> \"{}\"\n", cargo_log.display()),
    )
    .expect("write cargo shim");

    let out = update(&home, &base, &latest_url(&root, &pinned_version()));

    assert_ne!(out.status.code(), Some(0));
    assert!(!cargo_log.exists(), "update ran cargo");
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
}

#[test]
fn e3_update_refuses_a_bad_checksum() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let new = pinned_version();
    install(&root, OLD);
    let base = fake_release(&root, &new, true);

    let out = update(&home, &base, &latest_url(&root, &new));

    assert_ne!(out.status.code(), Some(0));
    assert_eq!(stdout_of(&out), "");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("failed its checksum"),
        "{out:?}"
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
    assert!(
        !root
            .join(format!(".local/share/huddle/bin/huddle-{new}"))
            .exists()
    );
    assert_eq!(router_calls(&root), "");
}

#[test]
fn e3_update_hands_a_stale_router_over_though_the_link_is_current() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let new = pinned_version();
    install(&root, &new);
    fs::write(root.join("router-version"), OLD).expect("stale router");
    let base = fake_release(&root, &new, false);

    let out = update(&home, &base, &latest_url(&root, &new));

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(stdout_of(&out), format!("huddle {OLD} → {new}\n"));
    assert_eq!(router_calls(&root), format!("start {new}\n"));
}

/// A `mv` on PATH that refuses to move anything onto a versioned binary, as a full disk or a
/// read-only bin folder would; every other move goes through.
fn failing_copy_into_bin(root: &Path) {
    write_executable(
        &shims(root).join("mv"),
        "#!/bin/sh\ncase \"$3\" in */huddle-[0-9]*) exit 1 ;; esac\nexec /bin/mv \"$@\"\n",
    )
    .expect("write mv");
}

#[test]
fn s49_a_failed_copy_into_bin_keeps_the_working_install() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    let version = pinned_version();
    let base = fake_release(&root, &version, false);
    let latest = latest_url(&root, &version);
    failing_copy_into_bin(&root);

    let out = update(&home, &base, &latest);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("could not copy"), "{stderr}");
    assert!(!stderr.contains("could not download"), "{stderr}");
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
    let cache = root.join(".cache/huddle");
    let leftovers: Vec<String> = fs::read_dir(&cache)
        .map(|entries| {
            entries
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "downloads left in the cache: {leftovers:?}"
    );
    assert_eq!(temps_in_bin(&root), Vec::<String>::new());
}

/// The `.huddle.*` temp files left in the bin folder.
fn temps_in_bin(root: &Path) -> Vec<String> {
    fs::read_dir(root.join(".local/share/huddle/bin"))
        .expect("read bin")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".huddle."))
        .collect()
}

#[test]
fn s49_a_failed_link_switch_keeps_the_old_link_and_says_so() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    let version = pinned_version();
    let base = fake_release(&root, &version, false);
    let latest = latest_url(&root, &version);
    write_executable(
        &shims(&root).join("mv"),
        "#!/bin/sh\ncase \"$3\" in */bin/huddle) exit 1 ;; esac\nexec /bin/mv \"$@\"\n",
    )
    .expect("write mv");

    let out = update(&home, &base, &latest);

    assert_ne!(out.status.code(), Some(0), "stdout: {}", stdout_of(&out));
    assert!(
        !stdout_of(&out).contains('→'),
        "a failed link switch reported success: {}",
        stdout_of(&out)
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{OLD}")));
    assert_eq!(temps_in_bin(&root), Vec::<String>::new());
    assert_eq!(router_calls(&root), "", "the new router was started");
}

#[test]
fn s56_update_replaces_a_local_build_with_the_published_one_of_its_version() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    let version = pinned_version();
    install(&root, &version);
    let bin = root.join(".local/share/huddle/bin");
    fs::write(bin.join(format!("huddle-{version}.local")), "").expect("mark local");
    let base = fake_release(&root, &version, false);
    let latest = latest_url(&root, &version);

    let out = update(&home, &base, &latest);

    assert_eq!(out.status.code(), Some(0), "stdout: {}", stdout_of(&out));
    assert_eq!(
        stdout_of(&out),
        format!("huddle {version} (local build) → {version}\n")
    );
    assert!(
        !bin.join(format!("huddle-{version}.local")).exists(),
        "the local build is still marked local"
    );
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{version}")));
    assert_eq!(router_calls(&root), format!("start {version}\n"));
}

const ATTESTED: &str = "0.0.12";
const NOT_VERIFIED: &str = "huddle: checksum verified; attestation not verified";
/// The help text of a gh that has every flag the installer pins the verify with.
const HELP: &str = "--repo --cert-identity --deny-self-hosted-runners";

/// A `gh` on PATH. `auth` answers `gh auth status`; `help` is what `gh attestation verify --help`
/// prints (None: this gh has no attestation command); `verify` is the body run for
/// `gh attestation verify <file> ...`. Every verify call is logged in `$HOME/gh-verify`.
fn fake_gh(root: &Path, auth: bool, help: Option<&str>, verify: &str) {
    let script = format!(
        r#"#!/bin/sh
case "$1 $2" in
  "auth status") {auth} ;;
  "attestation verify")
    if [ "$3" = --help ]; then
      {help}
    fi
    echo "$*" >> "$HOME/gh-verify"
    {verify} ;;
  *) exit 1 ;;
esac
"#,
        auth = if auth { "exit 0" } else { "exit 1" },
        help = match help {
            Some(text) => format!("echo '{text}'; exit 0"),
            None => "exit 1".to_string(),
        },
    );
    write_executable(&shims(root).join("gh"), &script).expect("write gh");
}

fn update_with(home: &TempHome, extra: &[(&str, &str)]) -> Output {
    let root = home.root();
    let base = fake_release(root, ATTESTED, false);
    let latest = latest_url(root, ATTESTED);
    let mut cmd = Command::new("sh");
    cmd.arg(dist_run()).arg("update");
    cmd.env_clear().envs(home.env());
    cmd.env("PATH", test_path(root));
    cmd.env("HUDDLE_DOWNLOAD_BASE", base);
    cmd.env("HUDDLE_LATEST_URL", latest);
    cmd.envs(extra.iter().copied());
    cmd.output().expect("run dist/run update")
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn gh_verify_calls(root: &Path) -> String {
    fs::read_to_string(root.join("gh-verify")).unwrap_or_default()
}

/// Every entry of the bin folder: name, link target or bytes.
fn bin_snapshot(root: &Path) -> Vec<(String, String)> {
    let bin = root.join(".local/share/huddle/bin");
    let mut entries: Vec<(String, String)> = fs::read_dir(&bin)
        .expect("read bin")
        .map(|e| {
            let path = e.expect("entry").path();
            let name = path
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned();
            let what = match fs::read_link(&path) {
                Ok(target) => format!("-> {}", target.display()),
                Err(_) => String::from_utf8_lossy(&fs::read(&path).expect("read")).into_owned(),
            };
            (name, what)
        })
        .collect();
    entries.sort();
    entries
}

/// An update to ATTESTED with this fake gh installs it and says the attestation was not
/// verified, for `cause`.
fn installs_unverified(
    gh: Option<(bool, Option<&str>, &str)>,
    extra: &[(&str, &str)],
    cause: &str,
) {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    if let Some((auth, help, verify)) = gh {
        fake_gh(&root, auth, help, verify);
    }

    let out = update_with(&home, extra);

    assert_eq!(out.status.code(), Some(0), "{cause}: {}", stderr_of(&out));
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{ATTESTED}")));
    assert!(
        stderr_of(&out).contains(&format!("{NOT_VERIFIED} ({cause})\n")),
        "{cause}: {}",
        stderr_of(&out)
    );
}

/// An update to ATTESTED whose verify ends with this body installs nothing.
fn refuses(verify: &str) {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    fake_gh(&root, true, Some(HELP), verify);
    let before = bin_snapshot(&root);

    let out = update_with(&home, &[]);

    assert_ne!(out.status.code(), Some(0), "{verify}: {}", stdout_of(&out));
    assert!(
        stderr_of(&out).contains("failed its attestation check"),
        "{verify}: {}",
        stderr_of(&out)
    );
    assert_eq!(bin_snapshot(&root), before, "{verify}: bin changed");
    assert_eq!(router_calls(&root), "", "{verify}");
    let cache: Vec<String> = fs::read_dir(root.join(".cache/huddle"))
        .map(|d| {
            d.map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(cache.is_empty(), "{verify}: left in the cache: {cache:?}");
}

#[test]
fn s75_without_gh_the_checksum_is_checked_and_the_attestation_is_said_unverified() {
    installs_unverified(None, &[], "gh is not installed");
}

#[test]
fn s75_a_gh_not_signed_in_installs_on_the_checksum_and_says_so() {
    installs_unverified(
        Some((false, Some(HELP), "exit 0")),
        &[],
        "gh is not signed in",
    );
}

#[test]
fn s75_a_gh_without_attestations_installs_on_the_checksum_and_says_so() {
    installs_unverified(
        Some((true, None, "exit 0")),
        &[],
        "gh is too old for attestations",
    );
}

#[test]
fn s75_a_gh_without_the_identity_flags_installs_on_the_checksum_and_says_so() {
    installs_unverified(
        Some((true, Some("--repo --owner"), "exit 0")),
        &[],
        "gh is too old for attestations",
    );
}

#[test]
fn s75_a_verified_attestation_installs_and_says_nothing_more() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    fake_gh(&root, true, Some(HELP), "exit 0");

    let out = update_with(&home, &[]);

    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(link_of(&root), PathBuf::from(format!("huddle-{ATTESTED}")));
    assert!(
        !stderr_of(&out).contains("attestation"),
        "{}",
        stderr_of(&out)
    );
    let calls = gh_verify_calls(&root);
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 1, "{calls}");
    let cache = root.join(".cache/huddle/.huddle.");
    let rest = lines[0]
        .strip_prefix(&format!("attestation verify {}", cache.display()))
        .unwrap_or_else(|| panic!("verify ran on another file: {calls}"));
    assert!(
        rest.ends_with(&format!(
            ".download --repo MuhmdRaouf/huddle --cert-identity https://github.com/MuhmdRaouf/huddle/.github/workflows/release.yml@refs/tags/v{ATTESTED} --deny-self-hosted-runners"
        )),
        "verify is not pinned to release.yml at the tag: {calls}"
    );
}

#[test]
fn s75_a_failed_attestation_installs_nothing() {
    refuses("exit 1");
}

#[test]
fn s75_no_attestation_for_the_file_refuses() {
    refuses("echo 'Error: no attestations found for subject' >&2; exit 1");
}

#[test]
fn s75_an_unknown_gh_failure_refuses() {
    refuses(
        "echo 'Error: verifying with issuer \"sigstore.dev\": certificate identity mismatch' >&2; exit 1",
    );
}

#[test]
fn s75_a_mismatch_that_quotes_network_words_refuses() {
    refuses(
        r#"echo 'Error: verifying with issuer "sigstore.dev": no matching CertificateIdentity found, last error: expected SAN value "https://github.com/MuhmdRaouf/huddle/.github/workflows/release.yml@refs/tags/v0.0.12", got "https://github.com/MuhmdRaouf/huddle/.github/workflows/HTTP 503 rate limit.yml@refs/heads/x"' >&2; exit 1"#,
    );
}

#[test]
fn s75_no_attestation_with_a_network_word_refuses() {
    refuses("echo 'Error: no attestations found (after HTTP 503, connection reset)' >&2; exit 1");
}

#[test]
fn s75_a_gh_api_error_installs_on_the_checksum_and_says_so() {
    for verify in [
        "echo 'HTTP 503: Service Unavailable (https://api.github.com/...)' >&2; exit 1",
        "echo 'HTTP 429: API rate limit exceeded' >&2; exit 1",
        "echo 'error connecting to api.github.com: dial tcp: lookup api.github.com: no such host' >&2; exit 1",
        "echo 'TLS handshake timeout' >&2; exit 1",
    ] {
        installs_unverified(
            Some((true, Some(HELP), verify)),
            &[],
            "gh could not reach GitHub",
        );
    }
}

#[test]
fn s75_a_gh_that_needs_a_sign_in_installs_on_the_checksum_and_says_so() {
    installs_unverified(
        Some((
            true,
            Some(HELP),
            "echo 'authentication required' >&2; exit 4",
        )),
        &[],
        "gh is not signed in",
    );
}

#[test]
fn s75_a_release_before_attestations_is_not_verified() {
    let home = TempHome::new();
    let root = home.root().to_path_buf();
    install(&root, OLD);
    fake_gh(&root, true, Some(HELP), "exit 1");
    let base = fake_release(&root, "0.0.11", false);
    let latest = latest_url(&root, "0.0.11");

    let out = update(&home, &base, &latest);

    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert_eq!(gh_verify_calls(&root), "");
    assert!(stderr_of(&out).contains(&format!(
        "{NOT_VERIFIED} (huddle 0.0.11 has no attestation)\n"
    )));
}

#[test]
fn s75_a_gh_that_hangs_does_not_hold_the_update() {
    let started = std::time::Instant::now();
    installs_unverified(
        Some((true, Some(HELP), "exec sleep 30")),
        &[("HUDDLE_GH_TIMEOUT", "1")],
        "gh did not answer in 1 s",
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn s75_a_timeout_that_is_not_1_to_30_never_switches_verification_off() {
    for timeout in ["abc", "0", "-5", "31", "99999999999999999999"] {
        let home = TempHome::new();
        let root = home.root().to_path_buf();
        install(&root, OLD);
        fake_gh(&root, true, Some(HELP), "sleep 1; exit 0");

        let out = update_with(&home, &[("HUDDLE_GH_TIMEOUT", timeout)]);

        assert_eq!(out.status.code(), Some(0), "{timeout}: {}", stderr_of(&out));
        assert!(
            !stderr_of(&out).contains(NOT_VERIFIED),
            "{timeout}: verification was skipped: {}",
            stderr_of(&out)
        );
        assert_eq!(gh_verify_calls(&root).lines().count(), 1, "{timeout}");
    }
}
