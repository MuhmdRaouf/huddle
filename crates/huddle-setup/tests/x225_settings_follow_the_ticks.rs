//! X225: Claude Code's settings hold exactly the ticked models' huddle entries, and the undo
//! still restores the file byte for byte after any sequence of choices.

use std::collections::BTreeMap;
use std::fs;

use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_config::models_file::{forget, set_chosen};
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::model_entries::{ModelLedger, RemoveOutcome, apply, ledger_path, remove};
use huddle_setup::settings::settings_path;
use huddle_setup::{ledger_file, settings::sha256_hex};
use huddle_testkit::temp_home::TempHome;
use serde_json::{Value, json};

const A: &str = "kimi-k3";
const B: &str = "kimi-k2.6";

/// A file with odd spacing, a tab and keys out of order: a rewrite would change its bytes.
const ODD: &str = "{\n\t\"theme\" :  \"dark\",\"zeta\":[1, 2],\n  \"alpha\":{ }\n}";

fn fixture() -> (TempHome, Paths) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    (home, paths)
}

fn kimi() -> &'static Provider {
    provider_by_id("kimi").expect("kimi")
}

fn write_settings(paths: &Paths, text: &str) {
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    fs::write(settings_path(paths), text).expect("write");
}

fn bytes(paths: &Paths) -> Option<Vec<u8>> {
    fs::read(settings_path(paths)).ok()
}

fn doc(paths: &Paths) -> Value {
    serde_json::from_slice(&fs::read(settings_path(paths)).expect("read")).expect("json")
}

fn choose(paths: &Paths, provider: &str, ids: &[&str]) {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    set_chosen(&paths.config_dir, provider, &ids).expect("models.toml");
}

fn rows(paths: &Paths) -> Vec<String> {
    doc(paths)["modelPicker"]["options"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["model"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn ledger(paths: &Paths, provider: &str) -> ModelLedger {
    let path = ledger_path(paths, provider);
    ledger_file::parse(&path, &fs::read(&path).expect("ledger")).expect("parse")
}

#[test]
fn x225_unticking_takes_out_only_huddles_row() {
    let (_home, paths) = fixture();
    write_settings(
        &paths,
        r#"{"modelPicker":{"options":[{"model":"my-own","label":"Mine"}]},"availableModels":["sonnet"]}"#,
    );
    choose(&paths, "kimi", &[A, B]);
    apply(&paths, kimi()).expect("first");
    assert_eq!(rows(&paths), vec!["my-own", A, B]);

    choose(&paths, "kimi", &[A]);
    let outcome = apply(&paths, kimi()).expect("second");
    assert!(outcome.changed);
    assert!(
        outcome
            .lines
            .iter()
            .any(|line| line == "took Kimi K2.6 (kimi-k2.6) out of /model"),
        "{:?}",
        outcome.lines
    );
    assert_eq!(rows(&paths), vec!["my-own", A]);
    assert_eq!(doc(&paths)["availableModels"], json!(["sonnet", A]));
    let ledger = ledger(&paths, "kimi");
    assert_eq!(ledger.options_added, vec![A.to_string()]);
    assert_eq!(ledger.available_appended, vec![A.to_string()]);
}

#[test]
fn x225_no_choice_means_the_newest_only() {
    let (_home, paths) = fixture();
    let zai = provider_by_id("zai").expect("zai");
    // The settings and ledger an earlier huddle wrote for glm-5.3 and glm-5.3-flash, no file before.
    let old = serde_json::to_string_pretty(&json!({
        "modelPicker": {"options": [
            {"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": "claude-opus-5-5"},
            {"model": "glm-5.3-flash", "label": "GLM 5.3 Flash", "behavesAs": "claude-opus-5-5"}
        ]},
        "modelSettings": {
            "glm-5.3": {"effortLevel": "xhigh"},
            "glm-5.3-flash": {"effortLevel": "xhigh"}
        }
    }))
    .expect("json")
        + "\n";
    write_settings(&paths, &old);
    let old_ledger = ModelLedger {
        created_file: true,
        options_added: vec!["glm-5.3".to_string(), "glm-5.3-flash".to_string()],
        available_appended: Vec::new(),
        efforts_added: BTreeMap::from([
            ("glm-5.3".to_string(), "xhigh".to_string()),
            ("glm-5.3-flash".to_string(), "xhigh".to_string()),
        ]),
        created_model_picker: true,
        created_options: true,
        created_model_settings: true,
        after_sha256: sha256_hex(old.as_bytes()),
    };
    let path = ledger_path(&paths, "zai");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &path,
        ledger_file::render(&path, &old_ledger).expect("render"),
    )
    .expect("ledger");

    let outcome = apply(&paths, zai).expect("apply");
    assert!(outcome.changed);
    let after = doc(&paths);
    assert_eq!(
        after["modelPicker"]["options"],
        json!([{"model": "glm-5.4[1m]", "label": "GLM 5.4", "behavesAs": "claude-opus-5-5"}])
    );
    assert_eq!(
        after["modelSettings"],
        json!({"glm-5.4[1m]": {"effortLevel": "xhigh"}})
    );
    let ledger = ledger(&paths, "zai");
    assert_eq!(ledger.options_added, vec!["glm-5.4[1m]".to_string()]);
    assert_eq!(
        ledger.efforts_added,
        BTreeMap::from([("glm-5.4[1m]".to_string(), "xhigh".to_string())])
    );

    assert!(matches!(
        remove(&paths, zai).expect("remove"),
        RemoveOutcome::Removed { exact: true, .. }
    ));
    assert_eq!(bytes(&paths), None, "huddle created the file, so it goes");
}

#[test]
fn x225_a_second_apply_writes_nothing() {
    let (_home, paths) = fixture();
    write_settings(&paths, ODD);
    for choice in [&[A, B][..], &[B][..], &[][..]] {
        choose(&paths, "kimi", choice);
        apply(&paths, kimi()).expect("first");
        let settings = bytes(&paths);
        let ledger = fs::read(ledger_path(&paths, "kimi")).expect("ledger");
        let outcome = apply(&paths, kimi()).expect("second");
        assert!(!outcome.changed, "{choice:?}: {:?}", outcome.lines);
        assert!(outcome.lines.is_empty(), "{choice:?}");
        assert_eq!(bytes(&paths), settings, "{choice:?}");
        assert_eq!(
            fs::read(ledger_path(&paths, "kimi")).expect("ledger"),
            ledger,
            "{choice:?}"
        );
    }
}

#[test]
fn x225_any_sequence_then_remove_restores_the_bytes() {
    let sequence: [&[&str]; 5] = [&[A], &[A, B], &[B], &[], &[A]];
    for start in [Some(ODD), None] {
        let (_home, paths) = fixture();
        if let Some(text) = start {
            write_settings(&paths, text);
        }
        for choice in sequence {
            choose(&paths, "kimi", choice);
            apply(&paths, kimi()).expect("apply");
            let want: Vec<&str> = choice.to_vec();
            if bytes(&paths).is_some() {
                assert_eq!(rows(&paths), want, "{start:?} {choice:?}");
            }
        }
        assert!(matches!(
            remove(&paths, kimi()).expect("remove"),
            RemoveOutcome::Removed { exact: true, .. }
        ));
        assert_eq!(
            bytes(&paths),
            start.map(|text| text.as_bytes().to_vec()),
            "{start:?}"
        );
        assert!(!ledger_path(&paths, "kimi").exists());
    }
}

#[test]
fn x225_back_to_the_first_choice_writes_the_pristine_bytes() {
    let (_home, paths) = fixture();
    write_settings(&paths, ODD);
    choose(&paths, "kimi", &[A, B]);
    apply(&paths, kimi()).expect("ticked");
    assert_ne!(bytes(&paths), Some(ODD.as_bytes().to_vec()));

    choose(&paths, "kimi", &[]);
    let outcome = apply(&paths, kimi()).expect("unticked");
    assert!(outcome.changed);
    assert_eq!(bytes(&paths), Some(ODD.as_bytes().to_vec()));
    assert!(
        ledger_path(&paths, "kimi").exists(),
        "the ledger stays for remove"
    );

    choose(&paths, "kimi", &[A]);
    apply(&paths, kimi()).expect("ticked again");
    assert_eq!(rows(&paths), vec![A]);
}

#[test]
fn x225_a_user_edit_in_between_keeps_its_shape() {
    let (_home, paths) = fixture();
    write_settings(&paths, ODD);
    choose(&paths, "kimi", &[A, B]);
    apply(&paths, kimi()).expect("ticked");

    // The user adds a key and a row of their own, in their own formatting.
    let mut edited = doc(&paths);
    edited["mine"] = json!(1);
    edited["modelPicker"]["options"]
        .as_array_mut()
        .expect("options")
        .push(json!({"model": "my-own", "label": "Mine"}));
    write_settings(&paths, &serde_json::to_string(&edited).expect("json"));

    choose(&paths, "kimi", &[B]);
    apply(&paths, kimi()).expect("unticked");
    let after = doc(&paths);
    assert_eq!(after["mine"], 1);
    assert_eq!(rows(&paths), vec![B, "my-own"]);

    assert!(matches!(
        remove(&paths, kimi()).expect("remove"),
        RemoveOutcome::Removed { exact: false, .. }
    ));
    let mut want: Value = serde_json::from_str(ODD).expect("odd");
    want["modelPicker"] = json!({"options": [{"model": "my-own", "label": "Mine"}]});
    want["mine"] = json!(1);
    assert_eq!(doc(&paths), want);
}

#[test]
fn x225_an_effort_the_user_changed_is_kept_on_untick() {
    let (_home, paths) = fixture();
    write_settings(&paths, "{}\n");
    choose(&paths, "kimi", &[A, B]);
    apply(&paths, kimi()).expect("ticked");
    assert_eq!(doc(&paths)["modelSettings"][A]["effortLevel"], "xhigh");

    let mut edited = doc(&paths);
    edited["modelSettings"][A]["effortLevel"] = json!("low");
    write_settings(
        &paths,
        &serde_json::to_string_pretty(&edited).expect("json"),
    );

    choose(&paths, "kimi", &[B]);
    apply(&paths, kimi()).expect("unticked");
    let after = doc(&paths);
    assert_eq!(after["modelSettings"][A]["effortLevel"], "low");
    assert_eq!(rows(&paths), vec![B]);
    assert!(ledger(&paths, "kimi").efforts_added.is_empty());

    forget(&paths.config_dir, "kimi").expect("forget");
    remove(&paths, kimi()).expect("remove");
    assert_eq!(doc(&paths)["modelSettings"][A]["effortLevel"], "low");
}

#[test]
fn x225_a_symlinked_settings_file_stays_a_link() {
    let (home, paths) = fixture();
    let target = home.root().join("dotfiles").join("claude-settings.json");
    fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    fs::write(&target, ODD).expect("target");
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    std::os::unix::fs::symlink(&target, settings_path(&paths)).expect("link");
    let is_link = |step: &str| {
        let meta = fs::symlink_metadata(settings_path(&paths)).expect("meta");
        assert!(meta.file_type().is_symlink(), "{step}: the link is gone");
    };

    choose(&paths, "kimi", &[A, B]);
    apply(&paths, kimi()).expect("ticked");
    is_link("ticked");

    choose(&paths, "kimi", &[]);
    apply(&paths, kimi()).expect("unticked");
    is_link("unticked");
    assert_eq!(fs::read(&target).expect("target"), ODD.as_bytes());

    remove(&paths, kimi()).expect("remove");
    is_link("remove");
    assert_eq!(fs::read(&target).expect("target"), ODD.as_bytes());
}
