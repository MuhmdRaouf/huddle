use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

fn huddle(home: &TempHome, port: u16, args: &[&str], extra: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", port.to_string())
        .envs(extra.iter().copied())
        .stdin(Stdio::null())
        .output()
        .expect("run")
}

fn fake_answering(status: u16) -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(move |_, _| Step::answer(status, "{}")))
}

fn stored_zai_key(home: &TempHome) {
    let dir = home.root().join(".config/huddle/keys");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod");
    let file = dir.join("zai");
    fs::write(&file, "ZAI_API_KEY=abcdefghijklmnop\n").expect("write");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("chmod");
}

fn agent(home: &TempHome, id: &str) -> PathBuf {
    home.root().join(".claude/agents").join(format!("{id}.md"))
}

fn setup(home: &TempHome, port: u16, status: u16) -> String {
    let fake = fake_answering(status);
    let output = huddle(
        home,
        port,
        &["provider", "zai", "setup"],
        &[("ZAI_BASE_URL", fake.url().as_str())],
    );
    let _ = huddle(home, port, &["router", "stop"], &[]);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn k2_setup_writes_the_providers_two_agents() {
    let home = TempHome::new();
    let port = free_port();
    stored_zai_key(&home);
    let stdout = setup(&home, port, 200);
    assert!(stdout.contains("agents: glm-5.4\n"), "{stdout}");
    let text = fs::read_to_string(agent(&home, "glm-5.4")).expect("agent file");
    assert!(text.contains("\nname: glm-5.4\n"), "{text}");
    assert!(text.contains("\nmodel: glm-5.4[1m]\n"), "{text}");
    assert!(text.contains("\nmanaged-by: huddle\n"), "{text}");
    assert!(!text.contains("zai:"), "{text}");
    assert!(!text.contains("/zai:setup"), "{text}");
    assert!(!agent(&home, "glm-5.3").exists());
    assert!(!agent(&home, "glm-5.3-flash").exists());
    let again = setup(&home, port, 200);
    assert!(again.contains("agents: glm-5.4\n"), "{again}");
}

#[test]
fn k2_a_refused_key_writes_no_agents() {
    let home = TempHome::new();
    let port = free_port();
    stored_zai_key(&home);
    let stdout = setup(&home, port, 401);
    assert!(stdout.contains("refused"), "{stdout}");
    assert!(!agent(&home, "glm-5.4").exists());
}

#[test]
fn k2_remove_deletes_only_huddles_agent_files() {
    let home = TempHome::new();
    let port = free_port();
    stored_zai_key(&home);
    let dir = home.root().join(".claude/agents");
    fs::create_dir_all(&dir).expect("mkdir");
    let theirs = "---\nname: glm-5.4\n---\nmine\n";
    fs::write(agent(&home, "glm-5.4"), theirs).expect("write");
    fs::write(agent(&home, "glm-4.7"), theirs).expect("write");

    let stdout = setup(&home, port, 200);
    assert!(
        stdout.contains("glm-5.4.md exists and is not huddle's; left as it is"),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(agent(&home, "glm-5.4")).expect("read"),
        theirs
    );

    let removed = huddle(&home, port, &["provider", "zai", "remove"], &[]);
    let out = String::from_utf8_lossy(&removed.stdout).into_owned();
    assert!(!out.contains("out of agents"), "{out}");
    for id in ["glm-5.4", "glm-4.7"] {
        assert_eq!(fs::read_to_string(agent(&home, id)).expect("read"), theirs);
    }
}

#[test]
fn k2_uninstall_removes_provider_agents() {
    let home = TempHome::new();
    let port = free_port();
    stored_zai_key(&home);
    setup(&home, port, 200);
    assert!(agent(&home, "glm-5.4").exists());
    let _ = huddle(&home, port, &["uninstall"], &[]);
    let _ = huddle(&home, port, &["router", "stop"], &[]);
    assert!(!agent(&home, "glm-5.4").exists());
}

fn managed(stem: &str) -> String {
    format!("---\nname: {stem}\nmodel: {stem}\nmanaged-by: huddle\n---\n\nold\n")
}

fn models_toml(home: &TempHome) -> PathBuf {
    home.root().join(".config/huddle/models.toml")
}

fn choose(home: &TempHome, ids: &str) {
    fs::write(models_toml(home), format!("[chosen]\nzai = [{ids}]\n")).expect("models.toml");
}

/// The hook as a session runs it, against a port something already listens on, so it starts no
/// router of its own.
fn session_start(home: &TempHome, port: u16) -> Output {
    huddle(
        home,
        port,
        &["hook", "session-start"],
        &[("ZAI_API_KEY", "abcdefghijklmnop")],
    )
}

#[test]
fn x226_session_start_syncs_the_ticked_agents() {
    let home = TempHome::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let state = home.root().join(".local/state/huddle");
    fs::create_dir_all(&state).expect("mkdir state");
    fs::write(state.join("settings-ledger.toml"), "{}\n").expect("ledger");
    let config = home.root().join(".config/huddle");
    fs::create_dir_all(&config).expect("mkdir config");
    fs::write(config.join("providers.toml"), "providers = [\"zai\"]\n").expect("providers");
    let agents = home.root().join(".claude/agents");
    fs::create_dir_all(&agents).expect("mkdir agents");
    fs::write(agent(&home, "glm-5.3"), managed("glm-5.3")).expect("write");
    fs::write(agent(&home, "glm-5.3-flash"), managed("glm-5.3-flash")).expect("write");

    let out = session_start(&home, port);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(agent(&home, "glm-5.4").exists());
    assert!(!agent(&home, "glm-5.3").exists(), "the old main agent goes");
    assert!(
        !agent(&home, "glm-5.3-flash").exists(),
        "the old flash agent goes"
    );

    choose(&home, "\"glm-5.4\", \"glm-4.7\"");
    assert_eq!(session_start(&home, port).status.code(), Some(0));
    assert!(agent(&home, "glm-5.4").exists());
    assert!(agent(&home, "glm-4.7").exists());

    choose(&home, "\"glm-4.7\"");
    assert_eq!(session_start(&home, port).status.code(), Some(0));
    assert!(
        !agent(&home, "glm-5.4").exists(),
        "an unticked model's agent goes"
    );
    assert!(agent(&home, "glm-4.7").exists());
    drop(listener);
}

#[test]
fn x226_remove_forgets_the_choice() {
    let home = TempHome::new();
    let port = free_port();
    stored_zai_key(&home);
    setup(&home, port, 200);
    choose(&home, "\"glm-5.4\", \"glm-4.7\"");
    let stdout = setup(&home, port, 200);
    assert!(stdout.contains("agents: glm-5.4, glm-4.7"), "{stdout}");

    let removed = huddle(&home, port, &["provider", "zai", "remove"], &[]);
    let _ = huddle(&home, port, &["router", "stop"], &[]);
    let out = String::from_utf8_lossy(&removed.stdout).into_owned();
    assert_eq!(removed.status.code(), Some(0), "{out}");
    assert!(
        out.contains("took glm-4.7 and glm-5.4 out of agents"),
        "{out}"
    );
    assert!(!agent(&home, "glm-5.4").exists());
    assert!(!agent(&home, "glm-4.7").exists());
    let left = fs::read_to_string(models_toml(&home)).unwrap_or_default();
    assert!(!left.contains("zai"), "{left}");
}
