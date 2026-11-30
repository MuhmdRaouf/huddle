use huddle_catalog::providers::provider_by_id;
use huddle_config::models_file::{chosen, models_path, set_chosen};
use huddle_config::{env::Env, paths::Paths};
use huddle_setup::provider_setup::enable;
use huddle_testkit::temp_home::TempHome;
use std::fs;

fn fixture() -> (TempHome, Paths) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let paths = Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths");
    (home, paths)
}

#[test]
fn x230_setup_ticks_the_newest_built_in() {
    let (_home, paths) = fixture();
    let zai = provider_by_id("zai").expect("zai");
    enable(&paths, zai).expect("enable");
    assert_eq!(
        chosen(&paths.config_dir, "zai").expect("read"),
        Some(vec!["glm-5.4".to_string()])
    );
}

#[test]
fn x230_an_existing_choice_is_kept() {
    let (_home, paths) = fixture();
    let kimi = provider_by_id("kimi").expect("kimi");
    let deepseek = provider_by_id("deepseek").expect("deepseek");
    set_chosen(&paths.config_dir, "kimi", &["kimi-k2.6".to_string()]).expect("seed kimi");
    set_chosen(&paths.config_dir, "deepseek", &[]).expect("seed deepseek");
    enable(&paths, kimi).expect("enable kimi");
    enable(&paths, deepseek).expect("enable deepseek");
    assert_eq!(
        chosen(&paths.config_dir, "kimi").expect("read"),
        Some(vec!["kimi-k2.6".to_string()])
    );
    assert_eq!(
        chosen(&paths.config_dir, "deepseek").expect("read"),
        Some(Vec::new())
    );
}

#[test]
fn x230_a_second_setup_writes_nothing() {
    let (_home, paths) = fixture();
    let zai = provider_by_id("zai").expect("zai");
    enable(&paths, zai).expect("first enable");
    let path = models_path(&paths.config_dir);
    let bytes = fs::read(&path).expect("read models.toml");
    let modified = fs::metadata(&path)
        .expect("meta")
        .modified()
        .expect("mtime");
    std::thread::sleep(std::time::Duration::from_millis(20));
    enable(&paths, zai).expect("second enable");
    assert_eq!(fs::read(&path).expect("read again"), bytes);
    assert_eq!(
        fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("mtime"),
        modified
    );
}

#[test]
fn q5_an_install_with_kimi_k3_picked_keeps_it() {
    let (_home, paths) = fixture();
    let kimi = provider_by_id("kimi").expect("kimi");
    set_chosen(&paths.config_dir, "kimi", &["kimi-k3".to_string()]).expect("seed kimi");
    enable(&paths, kimi).expect("first enable");
    let path = models_path(&paths.config_dir);
    let bytes = fs::read(&path).expect("read models.toml");
    let settings = paths.claude_dir.join("settings.json");
    let written = fs::read(&settings).expect("read settings");
    enable(&paths, kimi).expect("setup again");
    assert_eq!(
        chosen(&paths.config_dir, "kimi").expect("read"),
        Some(vec!["kimi-k3".to_string()])
    );
    assert_eq!(fs::read(&path).expect("read again"), bytes);
    assert_eq!(fs::read(&settings).expect("read settings again"), written);
    let text = String::from_utf8_lossy(&written).into_owned();
    assert!(text.contains("\"kimi-k3\""), "{text}");
    assert!(!text.contains("kimi-k3.1-pro"), "{text}");
}

#[test]
fn q5_a_new_install_picks_kimi_k3_1_pro() {
    let (_home, paths) = fixture();
    let kimi = provider_by_id("kimi").expect("kimi");
    enable(&paths, kimi).expect("enable");
    assert_eq!(
        chosen(&paths.config_dir, "kimi").expect("read"),
        Some(vec!["kimi-k3.1-pro".to_string()])
    );
}
