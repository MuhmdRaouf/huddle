//! An install set up before models.toml recorded a pick keeps the model huddle wrote for it when
//! a session starts on a release whose newest built-in model is another one.

use huddle_catalog::providers::provider_by_id;
use huddle_config::models_file::{chosen, forget, models_path, set_chosen};
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::{agent_files, model_entries};
use huddle_testkit::ports::free_port;
use huddle_testkit::settle::wait_gone;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::{Duration, Instant};

/// Provider, the pick an older release wrote, the newest built-in model of this release.
const CASES: [(&str, &str, &str); 3] = [
    ("kimi", "kimi-k3", "kimi-k3.1-pro"),
    ("minimax", "MiniMax-M3", "MiniMax-M3.1-Flash"),
    ("qwen", "qwen3.8-max", "qwen4-max"),
];

fn env_of(home: &TempHome, port: u16) -> Vec<(String, String)> {
    let mut vars = home.env();
    vars.push((
        "CLAUDE_CONFIG_DIR".into(),
        home.root().join(".claude").display().to_string(),
    ));
    vars.push(("HUDDLE_ROUTER_PORT".into(), port.to_string()));
    vars
}

fn paths_of(home: &TempHome, port: u16) -> Paths {
    let vars = env_of(home, port);
    let pairs: Vec<(&str, &str)> = vars
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    Paths::from_env(&Env::with(&pairs)).expect("paths")
}

fn huddle(home: &TempHome, port: u16, args: &[&str]) -> Output {
    let mut cmd = home.command(env!("CARGO_BIN_EXE_huddle"));
    cmd.args(args).envs(env_of(home, port));
    cmd.output().expect("run huddle")
}

/// Stops the router the hook starts detached, once the test is over.
struct StopOnDrop<'a>(&'a TempHome, u16);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let address = format!("127.0.0.1:{}", self.1);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = huddle(self.0, self.1, &["router", "stop"]);
            let serving = std::net::TcpStream::connect_timeout(
                &address.parse().expect("loopback address"),
                Duration::from_millis(250),
            )
            .is_ok();
            if !serving || Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn session_start(home: &TempHome, port: u16) {
    let out = huddle(home, port, &["hook", "session-start"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    home.settle_router(Duration::from_secs(10));
    assert!(
        wait_gone(home.root(), "router start --by", Duration::from_secs(10)),
        "the detached router start ended"
    );
}

/// A provider an older release set up: enabled, its `/model` row, ledger and agent file written
/// for `old`, and no entry for it in models.toml.
fn old_install(home: &TempHome, port: u16, provider_id: &str, old: &str) -> Paths {
    let paths = paths_of(home, port);
    let provider = provider_by_id(provider_id).expect("provider");
    let state = home.root().join(".local/state/huddle");
    fs::create_dir_all(&state).expect("mkdir state");
    fs::write(state.join("settings-ledger.toml"), "{}\n").expect("ledger");
    fs::create_dir_all(&paths.config_dir).expect("mkdir config");
    fs::write(
        paths.config_dir.join("providers.toml"),
        format!("providers = [\"{provider_id}\"]\n"),
    )
    .expect("providers");
    set_chosen(&paths.config_dir, provider_id, &[old.to_string()]).expect("seed pick");
    model_entries::apply(&paths, provider).expect("write the old row");
    agent_files::sync_provider(&paths, provider).expect("write the old agent");
    forget(&paths.config_dir, provider_id).expect("drop the recorded pick");
    assert_eq!(chosen(&paths.config_dir, provider_id).expect("read"), None);
    paths
}

fn rows(paths: &Paths) -> Vec<String> {
    let text = fs::read_to_string(paths.claude_dir.join("settings.json")).expect("settings");
    let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
    doc["modelPicker"]["options"]
        .as_array()
        .expect("options")
        .iter()
        .filter_map(|row| row["model"].as_str().map(str::to_string))
        .collect()
}

fn agent(paths: &Paths, id: &str) -> PathBuf {
    paths.claude_dir.join("agents").join(format!("{id}.md"))
}

/// Each file's text, None when missing, so a failure prints readable text.
fn snapshot(paths: &Paths, ids: &[&str]) -> Vec<Option<String>> {
    let mut files = vec![
        paths.claude_dir.join("settings.json"),
        models_path(&paths.config_dir),
    ];
    files.extend(ids.iter().map(|id| agent(paths, id)));
    files
        .iter()
        .map(|file| {
            fs::read(file)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        })
        .collect()
}

#[test]
fn q6_a_session_start_keeps_the_pick_huddle_wrote() {
    for (provider_id, old, newest) in CASES {
        let home = TempHome::new();
        let port = free_port();
        let _stop = StopOnDrop(&home, port);
        let paths = old_install(&home, port, provider_id, old);

        session_start(&home, port);

        let shown = rows(&paths);
        assert!(shown.iter().any(|id| id == old), "{provider_id}: {shown:?}");
        assert!(
            shown.iter().all(|id| id != newest),
            "{provider_id}: {shown:?}"
        );
        assert!(agent(&paths, old).exists(), "{provider_id}: old agent kept");
        assert!(
            !agent(&paths, newest).exists(),
            "{provider_id}: no agent for {newest}"
        );
        assert_eq!(
            chosen(&paths.config_dir, provider_id).expect("read"),
            Some(vec![old.to_string()]),
            "{provider_id}: the pick is recorded"
        );

        let before = snapshot(&paths, &[old, newest]);
        session_start(&home, port);
        assert_eq!(
            snapshot(&paths, &[old, newest]),
            before,
            "{provider_id}: a second session start changes no byte"
        );
    }
}

#[test]
fn q6_an_unreadable_models_toml_moves_nothing_and_is_not_overwritten() {
    let (provider_id, old, newest) = CASES[0];
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    let paths = old_install(&home, port, provider_id, old);
    let corrupt = b"[chosen\nkimi = not toml\n".to_vec();
    fs::write(models_path(&paths.config_dir), &corrupt).expect("corrupt models.toml");
    let before = snapshot(&paths, &[old, newest]);

    session_start(&home, port);

    assert_eq!(snapshot(&paths, &[old, newest]), before);
    assert_eq!(
        fs::read(models_path(&paths.config_dir)).expect("read"),
        corrupt
    );
}

#[test]
fn q6_an_unknown_written_id_is_kept_and_recorded() {
    let home = TempHome::new();
    let port = free_port();
    let _stop = StopOnDrop(&home, port);
    let paths = old_install(&home, port, "kimi", "kimi-k0-retired");

    session_start(&home, port);

    assert!(rows(&paths).iter().any(|id| id == "kimi-k0-retired"));
    assert!(agent(&paths, "kimi-k0-retired").exists());
    assert!(!agent(&paths, "kimi-k3.1-pro").exists());
    assert_eq!(
        chosen(&paths.config_dir, "kimi").expect("read"),
        Some(vec!["kimi-k0-retired".to_string()])
    );
}
