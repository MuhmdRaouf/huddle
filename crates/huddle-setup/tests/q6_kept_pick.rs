use huddle_catalog::providers::provider_by_id;
use huddle_config::models_file::{chosen, forget, models_path, set_chosen};
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::provider_setup::enable;
use huddle_setup::{kept_pick, model_entries};
use huddle_testkit::temp_home::TempHome;
use std::fs;

const USER_SETTINGS: &str = "{\n  \"theme\": \"dark\"\n}\n";

fn fixture() -> (TempHome, Paths) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    fs::create_dir_all(&paths.claude_dir).expect("mkdir claude");
    fs::write(paths.claude_dir.join("settings.json"), USER_SETTINGS).expect("settings");
    (home, paths)
}

/// Kimi set up by an older release: its kimi-k3 row and ledger written, no models.toml entry.
fn old_kimi(paths: &Paths) {
    let kimi = provider_by_id("kimi").expect("kimi");
    set_chosen(&paths.config_dir, "kimi", &["kimi-k3".to_string()]).expect("seed");
    model_entries::apply(paths, kimi).expect("old row");
    forget(&paths.config_dir, "kimi").expect("drop the pick");
}

fn rows(paths: &Paths) -> String {
    fs::read_to_string(paths.claude_dir.join("settings.json")).expect("settings")
}

#[test]
fn q6_setup_again_on_an_old_install_keeps_kimi_k3() {
    let (_home, paths) = fixture();
    old_kimi(&paths);
    let kimi = provider_by_id("kimi").expect("kimi");
    let before = rows(&paths);

    enable(&paths, kimi).expect("setup again");

    assert_eq!(
        chosen(&paths.config_dir, "kimi").expect("read"),
        Some(vec!["kimi-k3".to_string()])
    );
    assert_eq!(rows(&paths), before);
    assert!(!rows(&paths).contains("kimi-k3.1-pro"));
}

#[test]
fn q6_a_recorded_pick_is_never_rewritten() {
    let (_home, paths) = fixture();
    old_kimi(&paths);
    let kimi = provider_by_id("kimi").expect("kimi");
    set_chosen(&paths.config_dir, "kimi", &[]).expect("unticked all");
    let bytes = fs::read(models_path(&paths.config_dir)).expect("models.toml");

    kept_pick::record(&paths, kimi).expect("record");

    assert_eq!(
        fs::read(models_path(&paths.config_dir)).expect("models.toml"),
        bytes
    );
}

#[test]
fn q6_an_unreadable_models_toml_is_refused_and_moves_no_row() {
    let (_home, paths) = fixture();
    old_kimi(&paths);
    let kimi = provider_by_id("kimi").expect("kimi");
    let corrupt = b"[chosen\nkimi = nope\n";
    fs::write(models_path(&paths.config_dir), corrupt).expect("corrupt");
    let before = rows(&paths);

    assert!(kept_pick::record(&paths, kimi).is_err());
    assert!(model_entries::apply(&paths, kimi).is_err());
    assert!(enable(&paths, kimi).is_err());

    assert_eq!(rows(&paths), before);
    assert_eq!(
        fs::read(models_path(&paths.config_dir)).expect("models.toml"),
        corrupt
    );
}

#[test]
fn q6_remove_after_the_kept_pick_restores_settings_byte_for_byte() {
    let (_home, paths) = fixture();
    old_kimi(&paths);
    let kimi = provider_by_id("kimi").expect("kimi");

    kept_pick::record(&paths, kimi).expect("record");
    model_entries::apply(&paths, kimi).expect("apply");
    model_entries::remove(&paths, kimi).expect("remove");

    assert_eq!(rows(&paths), USER_SETTINGS);
}
