//! Q4: a model the provider lists that huddle does not know shows after the known ones, marked
//! new, by name only; a tick writes it like a known model without hints; a hostile id from the
//! listing never shows and `add` refuses it with nothing written. Against the real binary in a
//! temp home, with an in-process fake for the list URL.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use huddle_testkit::{ports::free_port, temp_home::TempHome};
use serde_json::Value;

/// A made-up key; it must never reach the output.
const KEY: &str = "sk-q4-made-up-key-0123456789";
/// One id huddle knows, one it does not, and one hostile id.
const LIST: &str = r#"{"data":[{"id":"kimi-k9-max"},{"id":"kimi-k3"},{"id":"kimi-../../evil"}]}"#;

fn fake_list() -> FakeUpstream {
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(FakeUpstream::start(|_, _| Step::answer(200, LIST)))
}

fn huddle(home: &TempHome, args: &[&str], base_url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_huddle"))
        .args(args)
        .env_clear()
        .envs(home.env())
        .env("HUDDLE_ROUTER_PORT", free_port().to_string())
        .env("KIMI_BASE_URL", base_url)
        .env("KIMI_API_KEY", KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run huddle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn settings(home: &TempHome) -> PathBuf {
    home.root().join(".claude/settings.json")
}

fn agents(home: &TempHome) -> PathBuf {
    home.root().join(".claude/agents")
}

fn ledger(home: &TempHome) -> String {
    fs::read_to_string(
        home.root()
            .join(".local/state/huddle/providers/kimi-ledger.toml"),
    )
    .unwrap_or_default()
}

/// Picks Kimi K3 alone, so no test leans on which model setup picks.
fn pick_k3(home: &TempHome) {
    huddle_config::models_file::set_chosen(
        &home.root().join(".config/huddle"),
        "kimi",
        &["kimi-k3".to_owned()],
    )
    .expect("pick");
}

fn chosen(home: &TempHome) -> Option<Vec<String>> {
    huddle_config::models_file::chosen(&home.root().join(".config/huddle"), "kimi")
        .expect("models.toml")
}

/// Every file under the temp home, so a write outside `agents/` would show.
fn all_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                out.push(path.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn q4_the_print_shows_known_then_new_by_name_never_the_hostile_id() {
    let home = TempHome::new();
    pick_k3(&home);
    let fake = fake_list();
    let out = huddle(&home, &["provider", "kimi", "models"], &fake.url());
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    let rows: Vec<&str> = stdout.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(rows, ["[x] Kimi K3", "[ ] Kimi K9 Max  new"], "{stdout}");
    assert!(!stdout.contains("evil"), "{stdout}");
    assert!(!stdout.contains("kimi-"), "no id: {stdout}");
    assert!(!stdout.contains("price"), "{stdout}");

    let json = huddle(
        &home,
        &["provider", "kimi", "models", "--json"],
        &fake.url(),
    );
    let rows: Value = serde_json::from_slice(&json.stdout).expect("json");
    let states: Vec<(&str, &str, &str)> = rows
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| {
            (
                r["id"].as_str().expect("id"),
                r["name"].as_str().expect("name"),
                r["state"].as_str().expect("state"),
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            ("kimi-k3", "Kimi K3", "known"),
            ("kimi-k9-max", "Kimi K9 Max", "new")
        ]
    );
    assert!(
        rows.as_array()
            .expect("rows")
            .iter()
            .all(|r| r.get("price").is_none())
    );
}

#[test]
fn q4_a_ticked_new_model_is_written_removed_and_undone() {
    let home = TempHome::new();
    huddle_config::providers_file::set_enabled(&home.root().join(".config/huddle"), "kimi", true)
        .expect("enable kimi");
    let before = b"{ \"theme\":\"dark\" }\n";
    fs::write(settings(&home), before).expect("settings");
    pick_k3(&home);
    let fake = fake_list();

    let add = huddle(
        &home,
        &["provider", "kimi", "models", "add", "Kimi K9 Max"],
        &fake.url(),
    );
    let stdout = text(&add.stdout);
    assert_eq!(add.status.code(), Some(0), "{stdout}{}", text(&add.stderr));
    assert!(stdout.contains("added Kimi K9 Max to /model\n"), "{stdout}");
    assert!(!stdout.contains("(kimi-"), "{stdout}");
    assert_eq!(
        chosen(&home),
        Some(vec!["kimi-k3".to_owned(), "kimi-k9-max".to_owned()])
    );
    let doc: Value =
        serde_json::from_slice(&fs::read(settings(&home)).expect("settings")).expect("json");
    let row = doc["modelPicker"]["options"]
        .as_array()
        .expect("options")
        .iter()
        .find(|r| r["model"] == "kimi-k9-max")
        .expect("the new model's row")
        .clone();
    assert_eq!(
        row,
        serde_json::json!({"model": "kimi-k9-max", "label": "Kimi K9 Max"}),
        "no behaves-as for a model huddle does not name"
    );
    assert!(
        doc.get("modelSettings")
            .and_then(|m| m.get("kimi-k9-max"))
            .is_none(),
        "no default effort: {doc}"
    );
    assert!(agents(&home).join("kimi-k9-max.md").is_file());
    assert!(ledger(&home).contains("kimi-k9-max"), "{}", ledger(&home));

    let by_id = huddle(
        &home,
        &["provider", "kimi", "models", "add", "kimi-k9-max"],
        &fake.url(),
    );
    assert_eq!(by_id.status.code(), Some(0), "{}", text(&by_id.stderr));

    let remove = huddle(
        &home,
        &["provider", "kimi", "models", "remove", "kimi k9 max"],
        &fake.url(),
    );
    let removed = text(&remove.stdout);
    assert_eq!(
        remove.status.code(),
        Some(0),
        "{removed}{}",
        text(&remove.stderr)
    );
    assert!(
        removed.contains("took Kimi K9 Max out of /model\n"),
        "{removed}"
    );
    assert!(!agents(&home).join("kimi-k9-max.md").exists());
    let json = fs::read_to_string(settings(&home)).expect("settings");
    assert!(!json.contains("kimi-k9-max"), "{json}");

    let again = huddle(
        &home,
        &["provider", "kimi", "models", "add", "kimi-k9-max"],
        &fake.url(),
    );
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    let undo = huddle(&home, &["uninstall"], &fake.url());
    assert_eq!(undo.status.code(), Some(0), "{}", text(&undo.stdout));
    assert_eq!(fs::read(settings(&home)).expect("settings"), before);
    assert!(!agents(&home).join("kimi-k9-max.md").exists());
}

#[test]
fn q4_a_hostile_id_is_refused_and_nothing_is_written() {
    let home = TempHome::new();
    huddle_config::providers_file::set_enabled(&home.root().join(".config/huddle"), "kimi", true)
        .expect("enable kimi");
    pick_k3(&home);
    let fake = fake_list();
    let files_before = all_files(home.root());
    for hostile in ["kimi-../../evil", "kimi-a/b", "kimi-a b", "kimi-x\n", KEY] {
        for word in ["add", "set"] {
            let out = huddle(
                &home,
                &["provider", "kimi", "models", word, hostile],
                &fake.url(),
            );
            let stderr = text(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{word} {hostile:?}: {stderr}");
            assert_eq!(
                stderr,
                "model 1 is not a Moonshot Kimi model huddle lists; the names are: \
                 Kimi K3, Kimi K9 Max\n"
            );
            assert!(text(&out.stdout).is_empty());
        }
    }
    assert_eq!(chosen(&home), Some(vec!["kimi-k3".to_owned()]));
    assert!(!settings(&home).exists());
    assert!(!agents(&home).exists());
    let files_after = all_files(home.root());
    assert_eq!(files_after, files_before, "nothing written anywhere");
    assert!(!home.root().join("evil.md").exists());
}
