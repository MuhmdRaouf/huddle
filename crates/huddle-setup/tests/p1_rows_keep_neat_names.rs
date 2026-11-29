//! P1: the rows and agents huddle writes to `/model` show with a neat name and a plain GLM 5.4
//! id; a label huddle does not own, or one it owns that is already a name, is never replaced.

use std::collections::BTreeMap;
use std::fs;

use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_config::models_file::set_chosen;
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::agent_files::sync_provider;
use huddle_setup::ledger_file;
use huddle_setup::model_entries::{
    ModelLedger, RemoveOutcome, apply, backup_path, ledger_path, remove,
};
use huddle_setup::settings::{pristine_path, settings_path, sha256_hex};
use huddle_testkit::temp_home::TempHome;
use serde_json::{Value, json};

fn fixture() -> (TempHome, Paths) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    (home, paths)
}

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("provider")
}

fn choose(paths: &Paths, provider: &str, ids: &[&str]) {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    set_chosen(&paths.config_dir, provider, &ids).expect("models.toml");
}

fn write_settings(paths: &Paths, text: &str) {
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    fs::write(settings_path(paths), text).expect("write");
}

fn doc(paths: &Paths) -> Value {
    serde_json::from_slice(&fs::read(settings_path(paths)).expect("read")).expect("json")
}

/// Each `modelPicker.options` row as (model, label).
fn rows(paths: &Paths) -> Vec<(String, String)> {
    doc(paths)["modelPicker"]["options"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    (
                        row["model"].as_str().unwrap_or("").to_string(),
                        row["label"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn write_ledger(paths: &Paths, provider: &str, ledger: &ModelLedger) {
    let path = ledger_path(paths, provider);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let text = ledger_file::render(&path, ledger).expect("render");
    fs::write(&path, text).expect("write ledger");
}

fn read_ledger(paths: &Paths, provider: &str) -> ModelLedger {
    let path = ledger_path(paths, provider);
    ledger_file::parse(&path, &fs::read(&path).expect("ledger")).expect("parse")
}

/// The owner's settings after 0.0.10: GLM 5.3 from an earlier huddle, the flash row whose label
/// 0.0.10 replaced with its id, and GLM 5.4 under its `[1m]` id.
const OWNER: &str = r#"{
  "theme": "dark",
  "modelPicker": {
    "options": [
      {"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": "claude-opus-5-5"},
      {"model": "glm-5.3-flash", "label": "glm-5.3-flash", "behavesAs": "claude-opus-5-5"},
      {"model": "glm-5.4[1m]", "label": "GLM 5.4", "behavesAs": "claude-opus-5-5"}
    ]
  },
  "modelSettings": {"glm-5.4[1m]": {"effortLevel": "xhigh"}}
}
"#;

#[test]
fn p1_the_owners_rows_end_with_neat_names_and_a_plain_glm_5_4() {
    let (_home, paths) = fixture();
    write_settings(&paths, OWNER);
    // The flash row is in the ledger as the adoption of earlier huddle rows leaves it.
    write_ledger(
        &paths,
        "zai",
        &ModelLedger {
            options_added: vec!["glm-5.3-flash".into(), "glm-5.4[1m]".into()],
            efforts_added: BTreeMap::from([("glm-5.4[1m]".into(), "xhigh".into())]),
            after_sha256: sha256_hex(OWNER.as_bytes()),
            ..ModelLedger::default()
        },
    );
    choose(&paths, "zai", &["glm-5.4", "glm-5.3-flash"]);

    let outcome = apply(&paths, provider("zai")).expect("apply");
    assert!(outcome.changed);
    assert_eq!(
        rows(&paths),
        pairs(&[
            ("glm-5.3", "GLM 5.3"),
            ("glm-5.3-flash", "GLM 5.3 Flash"),
            ("glm-5.4", "GLM 5.4"),
        ])
    );
    let settings = doc(&paths);
    assert_eq!(
        settings["modelSettings"],
        json!({"glm-5.4": {"effortLevel": "xhigh"}, "glm-5.3-flash": {"effortLevel": "xhigh"}})
    );
    let ledger = read_ledger(&paths, "zai");
    assert_eq!(ledger.options_added, ["glm-5.3-flash", "glm-5.4"]);
    assert_eq!(
        ledger.efforts_added,
        BTreeMap::from([
            ("glm-5.3-flash".to_string(), "xhigh".to_string()),
            ("glm-5.4".to_string(), "xhigh".to_string()),
        ])
    );
    assert!(
        !fs::read_to_string(settings_path(&paths))
            .expect("read")
            .contains("[1m]")
    );

    let again = apply(&paths, provider("zai")).expect("again");
    assert!(!again.changed, "{:?}", again.lines);
}

#[test]
fn p1_the_1m_row_keeps_its_place_and_the_users_effort() {
    let (_home, paths) = fixture();
    let before = r#"{"modelPicker":{"options":[{"model":"glm-5.4[1m]","label":"GLM 5.4","behavesAs":"claude-opus-5-5"},{"model":"mine","label":"Mine"}]},"availableModels":["glm-5.4[1m]","sonnet"],"modelSettings":{"glm-5.4[1m]":{"effortLevel":"high"},"mine":{"effortLevel":"low"}}}"#;
    write_settings(&paths, before);
    write_ledger(
        &paths,
        "zai",
        &ModelLedger {
            options_added: vec!["glm-5.4[1m]".into()],
            available_appended: vec!["glm-5.4[1m]".into()],
            efforts_added: BTreeMap::from([("glm-5.4[1m]".into(), "xhigh".into())]),
            ..ModelLedger::default()
        },
    );
    choose(&paths, "zai", &["glm-5.4"]);

    apply(&paths, provider("zai")).expect("apply");
    let settings = doc(&paths);
    assert_eq!(
        rows(&paths),
        pairs(&[("glm-5.4", "GLM 5.4"), ("mine", "Mine")])
    );
    assert_eq!(settings["availableModels"], json!(["glm-5.4", "sonnet"]));
    assert_eq!(
        settings["modelSettings"],
        json!({"glm-5.4": {"effortLevel": "high"}, "mine": {"effortLevel": "low"}})
    );
    let ledger = read_ledger(&paths, "zai");
    assert_eq!(ledger.available_appended, ["glm-5.4"]);
}

#[test]
fn p1_a_1m_row_huddle_does_not_own_stays_as_it_is() {
    let (_home, paths) = fixture();
    let before = r#"{"modelPicker":{"options":[{"model":"glm-5.4[1m]","label":"My long GLM"}]}}"#;
    write_settings(&paths, before);
    choose(&paths, "zai", &["glm-5.4"]);

    apply(&paths, provider("zai")).expect("apply");
    assert_eq!(
        rows(&paths),
        pairs(&[("glm-5.4[1m]", "My long GLM"), ("glm-5.4", "GLM 5.4")])
    );
}

#[test]
fn p1_a_label_huddle_does_not_own_is_never_touched() {
    let (_home, paths) = fixture();
    write_settings(
        &paths,
        r#"{"modelPicker":{"options":[{"model":"kimi-k3","label":"My K3"}]}}"#,
    );
    choose(&paths, "kimi", &["kimi-k3"]);

    apply(&paths, provider("kimi")).expect("apply");
    assert_eq!(rows(&paths), pairs(&[("kimi-k3", "My K3")]));
}

#[test]
fn p1_an_owned_label_is_repaired_only_when_it_is_the_raw_id() {
    let (_home, paths) = fixture();
    write_settings(
        &paths,
        r#"{"modelPicker":{"options":[{"model":"kimi-k9","label":"kimi-k9"},{"model":"kimi-k8","label":"Kimi K8 beta"}]}}"#,
    );
    write_ledger(
        &paths,
        "kimi",
        &ModelLedger {
            options_added: vec!["kimi-k9".into(), "kimi-k8".into()],
            ..ModelLedger::default()
        },
    );
    choose(&paths, "kimi", &["kimi-k9", "kimi-k8"]);

    apply(&paths, provider("kimi")).expect("apply");
    assert_eq!(
        rows(&paths),
        pairs(&[("kimi-k9", "Kimi K9"), ("kimi-k8", "Kimi K8 beta")])
    );
}

#[test]
fn p1_undo_after_the_1m_rewrite_still_restores_the_original_bytes() {
    let (_home, paths) = fixture();
    let original = "{\n\t\"theme\" :  \"dark\"\n}";
    let written = r#"{"theme":"dark","modelPicker":{"options":[{"model":"glm-5.4[1m]","label":"GLM 5.4","behavesAs":"claude-opus-5-5"}]},"modelSettings":{"glm-5.4[1m]":{"effortLevel":"xhigh"}}}"#;
    write_settings(&paths, written);
    fs::create_dir_all(&paths.state_dir).expect("mkdir state");
    fs::write(pristine_path(&paths), original).expect("pristine");
    fs::write(backup_path(&paths, "zai"), original).expect("backup");
    write_ledger(
        &paths,
        "zai",
        &ModelLedger {
            options_added: vec!["glm-5.4[1m]".into()],
            efforts_added: BTreeMap::from([("glm-5.4[1m]".into(), "xhigh".into())]),
            created_model_picker: true,
            created_options: true,
            created_model_settings: true,
            after_sha256: sha256_hex(written.as_bytes()),
            ..ModelLedger::default()
        },
    );
    choose(&paths, "zai", &["glm-5.4"]);

    apply(&paths, provider("zai")).expect("apply");
    assert_eq!(rows(&paths), pairs(&[("glm-5.4", "GLM 5.4")]));
    let outcome = remove(&paths, provider("zai")).expect("remove");
    assert!(
        matches!(outcome, RemoveOutcome::Removed { exact: true, .. }),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(settings_path(&paths)).expect("read"),
        original
    );
}

#[test]
fn p1_the_glm_5_4_agent_names_the_plain_id() {
    let (_home, paths) = fixture();
    let dir = paths.claude_dir.join("agents");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("glm-5.4.md"),
        "---\nname: glm-5.4\nmodel: glm-5.4[1m]\nmanaged-by: huddle\n---\n\nold\n",
    )
    .expect("old agent");
    choose(&paths, "zai", &["glm-5.4", "glm-5.3-flash"]);

    sync_provider(&paths, provider("zai")).expect("sync");
    let glm = fs::read_to_string(dir.join("glm-5.4.md")).expect("glm-5.4.md");
    assert!(glm.contains("\nmodel: glm-5.4\n"), "{glm}");
    let flash = fs::read_to_string(dir.join("glm-5.3-flash.md")).expect("flash");
    assert!(
        flash.contains("You are the GLM 5.3 Flash implementation"),
        "{flash}"
    );
}
