//! P2: `set` and `remove` clean the `/model` rows an earlier huddle wrote before it kept a ledger,
//! a row of the user's own is never touched, and the uninstall still restores the pristine bytes.

use std::fs;

use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_config::models_file::set_chosen;
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::env_file::RouterTarget;
use huddle_setup::ledger_file;
use huddle_setup::model_entries::{
    ModelLedger, RemoveOutcome, apply, earlier_huddle_row, equals_pristine, ledger_path, remove,
};
use huddle_setup::settings::{apply_proxy, settings_path};
use huddle_setup::undo::{UndoOutcome, undo};
use huddle_testkit::temp_home::TempHome;
use serde_json::{Map, Value, json};

const OPUS: &str = "claude-opus-5-5";

fn fixture() -> (TempHome, Paths) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    (home, paths)
}

fn zai() -> &'static Provider {
    provider_by_id("zai").expect("zai")
}

fn write_settings(paths: &Paths, value: &Value) -> Vec<u8> {
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let text = serde_json::to_string_pretty(value).expect("json") + "\n";
    fs::write(settings_path(paths), &text).expect("write");
    text.into_bytes()
}

fn doc(paths: &Paths) -> Value {
    serde_json::from_slice(&fs::read(settings_path(paths)).expect("read")).expect("json")
}

fn choose(paths: &Paths, ids: &[&str]) {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    set_chosen(&paths.config_dir, "zai", &ids).expect("models.toml");
}

fn rows(paths: &Paths) -> Vec<(String, String)> {
    doc(paths)["modelPicker"]["options"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    (
                        row["model"].as_str().unwrap_or_default().to_string(),
                        row["label"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn target(paths: &Paths) -> RouterTarget {
    RouterTarget {
        port: 18999,
        router_url: "http://127.0.0.1:18999".into(),
        ca_pem: paths
            .ca_dir
            .join("huddle-ca.pem")
            .to_string_lossy()
            .into_owned(),
        process_https_proxy: None,
        ca_error: None,
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn ledger(paths: &Paths) -> ModelLedger {
    let path = ledger_path(paths, "zai");
    ledger_file::parse(&path, &fs::read(&path).expect("ledger")).expect("parse")
}

/// The owner's settings.json: two rows 0.0.9 wrote with no ledger, the flash one under its raw
/// id, and their default efforts.
fn pre_ledger_settings() -> Value {
    json!({
        "theme": "dark",
        "modelPicker": {"options": [
            {"model": "my-own", "label": "Mine"},
            {"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": OPUS},
            {"model": "glm-5.3-flash", "label": "glm-5.3-flash", "behavesAs": OPUS}
        ]},
        "modelSettings": {
            "glm-5.3": {"effortLevel": "xhigh"},
            "glm-5.3-flash": {"effortLevel": "xhigh"}
        }
    })
}

#[test]
fn p2_the_rule_matches_only_rows_an_earlier_huddle_wrote() {
    let zai = zai();
    let kimi = provider_by_id("kimi").expect("kimi");
    let cases: [(&str, Value, bool); 16] = [
        (
            "built-in name",
            json!({"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": OPUS}),
            true,
        ),
        (
            "raw id label",
            json!({"model": "glm-5.3-flash", "label": "glm-5.3-flash", "behavesAs": OPUS}),
            true,
        ),
        (
            "neat label",
            json!({"model": "glm-5.3-flash", "label": "GLM 5.3 Flash", "behavesAs": OPUS}),
            true,
        ),
        (
            "1m id 0.0.10 wrote",
            json!({"model": "glm-5.4[1m]", "label": "GLM 5.4", "behavesAs": OPUS}),
            true,
        ),
        (
            "live-only id, neat label, no behavesAs",
            json!({"model": "glm-5.9-turbo", "label": "GLM 5.9 Turbo"}),
            true,
        ),
        (
            "live-only id, raw label",
            json!({"model": "glm-5.9-turbo", "label": "glm-5.9-turbo"}),
            true,
        ),
        (
            "another behavesAs",
            json!({"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": "claude-sonnet-5-5"}),
            false,
        ),
        (
            "behavesAs missing",
            json!({"model": "glm-5.3", "label": "GLM 5.3"}),
            false,
        ),
        (
            "behavesAs on a live-only id",
            json!({"model": "glm-5.9-turbo", "label": "GLM 5.9 Turbo", "behavesAs": OPUS}),
            false,
        ),
        (
            "a label of the user's",
            json!({"model": "glm-5.3", "label": "My GLM", "behavesAs": OPUS}),
            false,
        ),
        (
            "label missing",
            json!({"model": "glm-5.3", "behavesAs": OPUS}),
            false,
        ),
        (
            "a key huddle never writes",
            json!({"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": OPUS, "description": "mine"}),
            false,
        ),
        (
            "another provider's id",
            json!({"model": "kimi-k3", "label": "Kimi K3", "behavesAs": OPUS}),
            false,
        ),
        (
            "an id no lane claims",
            json!({"model": "my-own", "label": "my-own"}),
            false,
        ),
        ("model missing", json!({"label": "GLM 5.3"}), false),
        ("not an object", json!("glm-5.3"), false),
    ];
    for (name, row, want) in cases {
        assert_eq!(earlier_huddle_row(zai, &row), want, "{name}: {row}");
    }
    assert!(earlier_huddle_row(
        kimi,
        &json!({"model": "kimi-k3", "label": "Kimi K3", "behavesAs": OPUS})
    ));
}

#[test]
fn p2_set_leaves_exactly_the_chosen_rows_on_the_owners_settings() {
    let (_home, paths) = fixture();
    // 0.0.10 added glm-5.4[1m] with a ledger; the two 0.0.9 rows are in no ledger.
    let mut settings = pre_ledger_settings();
    settings["modelPicker"]["options"]
        .as_array_mut()
        .expect("options")
        .push(json!({"model": "glm-5.4[1m]", "label": "GLM 5.4", "behavesAs": OPUS}));
    let before = write_settings(&paths, &settings);
    let old_ledger = ModelLedger {
        options_added: vec!["glm-5.4[1m]".to_string()],
        after_sha256: huddle_setup::settings::sha256_hex(&before),
        ..ModelLedger::default()
    };
    let path = ledger_path(&paths, "zai");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(
        &path,
        ledger_file::render(&path, &old_ledger).expect("render"),
    )
    .expect("ledger");

    choose(&paths, &["glm-5.4", "glm-5.3-flash"]);
    apply(&paths, zai()).expect("apply");
    assert_eq!(
        rows(&paths),
        vec![
            ("my-own".to_string(), "Mine".to_string()),
            ("glm-5.3-flash".to_string(), "GLM 5.3 Flash".to_string()),
            ("glm-5.4".to_string(), "GLM 5.4".to_string()),
        ]
    );
    assert_eq!(
        ledger(&paths).options_added,
        vec!["glm-5.4".to_string(), "glm-5.3-flash".to_string()]
    );

    assert!(matches!(
        remove(&paths, zai()).expect("remove"),
        RemoveOutcome::Removed { .. }
    ));
    assert_eq!(
        rows(&paths),
        vec![("my-own".to_string(), "Mine".to_string())]
    );
    assert_eq!(doc(&paths)["theme"], "dark");
}

#[test]
fn p2_an_adopted_row_that_stays_wanted_is_recorded_and_goes_on_untick() {
    let (_home, paths) = fixture();
    write_settings(&paths, &pre_ledger_settings());
    choose(&paths, &["glm-5.3", "glm-5.3-flash"]);
    apply(&paths, zai()).expect("adopt");
    assert_eq!(
        ledger(&paths).options_added,
        vec!["glm-5.3".to_string(), "glm-5.3-flash".to_string()]
    );

    choose(&paths, &["glm-5.3-flash"]);
    apply(&paths, zai()).expect("untick");
    assert_eq!(
        rows(&paths),
        vec![
            ("my-own".to_string(), "Mine".to_string()),
            ("glm-5.3-flash".to_string(), "GLM 5.3 Flash".to_string()),
        ]
    );
}

#[test]
fn p2_a_users_row_with_the_same_id_is_left_alone() {
    let (_home, paths) = fixture();
    let mine = json!({"model": "glm-5.3", "label": "GLM 5.3", "behavesAs": "claude-sonnet-5-5"});
    write_settings(&paths, &json!({"modelPicker": {"options": [mine.clone()]}}));

    choose(&paths, &["glm-5.4"]);
    apply(&paths, zai()).expect("apply");
    assert_eq!(doc(&paths)["modelPicker"]["options"][0], mine);
    assert!(
        ledger(&paths)
            .options_added
            .iter()
            .all(|id| id != "glm-5.3")
    );

    remove(&paths, zai()).expect("remove");
    assert_eq!(doc(&paths)["modelPicker"]["options"], json!([mine]));
}

#[test]
fn p2_uninstall_puts_the_pristine_rows_back_byte_for_byte() {
    let (_home, paths) = fixture();
    let pristine = write_settings(&paths, &pre_ledger_settings());
    // The install saves settings.json.pristine with the 0.0.9 rows in it.
    apply_proxy(&paths, &target(&paths)).expect("install");

    choose(&paths, &["glm-5.4", "glm-5.3-flash"]);
    apply(&paths, zai()).expect("set");
    let ids: Vec<String> = rows(&paths).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, vec!["my-own", "glm-5.3-flash", "glm-5.4"]);

    // The uninstall's order: each provider's remove, then the settings undo.
    remove(&paths, zai()).expect("remove");
    let ids: Vec<String> = rows(&paths).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, vec!["my-own"]);
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read(settings_path(&paths)).expect("read"), pristine);
}

#[test]
fn p7_the_pristine_comparison_still_fails_on_an_unrelated_edit_or_a_relabelled_row() {
    let pristine = object(pre_ledger_settings());
    let mut rows_gone = pre_ledger_settings();
    rows_gone["modelPicker"]["options"]
        .as_array_mut()
        .expect("options")
        .truncate(1);
    assert!(
        equals_pristine(&object(rows_gone.clone()), &pristine),
        "only the huddle-shaped rows are missing"
    );

    let mut edited = rows_gone.clone();
    edited["theme"] = json!("light");
    assert!(
        !equals_pristine(&object(edited), &pristine),
        "an unrelated key changed as well"
    );

    let mut relabelled = pre_ledger_settings();
    relabelled["modelPicker"]["options"][1]["label"] = json!("My GLM");
    assert!(
        !equals_pristine(&object(relabelled), &pristine),
        "a pristine row relabelled by the user"
    );
}

#[test]
fn p7_a_huddle_shaped_row_deleted_by_hand_comes_back_on_uninstall() {
    let (_home, paths) = fixture();
    let pristine = write_settings(&paths, &pre_ledger_settings());
    apply_proxy(&paths, &target(&paths)).expect("install");

    // The user deletes the 0.0.9 glm-5.3 row by hand; no provider command runs.
    let mut current = doc(&paths);
    current["modelPicker"]["options"]
        .as_array_mut()
        .expect("options")
        .remove(1);
    write_settings(&paths, &current);
    let ids: Vec<String> = rows(&paths).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, vec!["my-own", "glm-5.3-flash"]);

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read(settings_path(&paths)).expect("read"), pristine);
}
