use huddle_config::models_file::{
    ModelsFileError, chosen, forget, models_path, set_chosen, set_chosen_if_absent,
};
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn write_file(dir: &Path, text: &str) {
    fs::create_dir_all(dir).expect("mkdir");
    fs::write(models_path(dir), text).expect("write");
}

#[test]
fn x223_no_file_reads_as_no_choice() {
    let home = TempHome::new();
    assert_eq!(chosen(home.root(), "zai").expect("read"), None);
    set_chosen(home.root(), "kimi", &ids(&["kimi-k3"])).expect("set");
    assert_eq!(chosen(home.root(), "zai").expect("read"), None);
}

#[test]
fn x223_an_empty_list_is_a_choice() {
    let home = TempHome::new();
    set_chosen(home.root(), "zai", &[]).expect("set");
    assert_eq!(chosen(home.root(), "zai").expect("read"), Some(vec![]));
    let mode = fs::metadata(models_path(home.root()))
        .expect("meta")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o644);
}

#[test]
fn x223_set_keeps_order_drops_repeats_and_other_keys() {
    let home = TempHome::new();
    write_file(
        home.root(),
        "# my own note\n[other]\nkeep = 1\n\n[chosen]\nkimi = [\"kimi-k3\"]\n",
    );
    set_chosen(
        home.root(),
        "zai",
        &ids(&["glm-5.4", "glm-4.7", "glm-5.4", "glm-4.7"]),
    )
    .expect("set");
    assert_eq!(
        chosen(home.root(), "zai").expect("read"),
        Some(ids(&["glm-5.4", "glm-4.7"]))
    );
    assert_eq!(
        chosen(home.root(), "kimi").expect("read"),
        Some(ids(&["kimi-k3"]))
    );
    let text = fs::read_to_string(models_path(home.root())).expect("read file");
    assert!(text.contains("# my own note"), "{text}");
    assert!(text.contains("[other]\nkeep = 1"), "{text}");
}

#[test]
fn x223_a_second_identical_set_writes_nothing() {
    let home = TempHome::new();
    set_chosen(home.root(), "zai", &ids(&["glm-5.4", "glm-4.7"])).expect("set");
    let path = models_path(home.root());
    let bytes = fs::read(&path).expect("bytes");
    let mtime = fs::metadata(&path)
        .expect("meta")
        .modified()
        .expect("mtime");
    std::thread::sleep(std::time::Duration::from_millis(20));
    set_chosen(home.root(), "zai", &ids(&["glm-5.4", "glm-4.7", "glm-5.4"])).expect("no-op");
    assert_eq!(fs::read(&path).expect("bytes"), bytes);
    assert_eq!(
        fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("mtime"),
        mtime
    );
}

#[test]
fn x223_a_bad_id_writes_nothing() {
    let home = TempHome::new();
    set_chosen(home.root(), "zai", &ids(&["glm-5.4"])).expect("set");
    let path = models_path(home.root());
    let bytes = fs::read(&path).expect("bytes");
    let long = "a".repeat(129);
    for bad in ["glm 5.4", "glm-5.4\n", "", long.as_str(), "glm-é"] {
        let err = set_chosen(home.root(), "zai", &ids(&["glm-4.7", bad])).unwrap_err();
        assert!(
            matches!(err, ModelsFileError::BadModelId { .. }),
            "{bad:?}: {err:?}"
        );
        assert_eq!(fs::read(&path).expect("bytes"), bytes, "{bad:?}");
    }
    assert_eq!(
        chosen(home.root(), "zai").expect("read"),
        Some(ids(&["glm-5.4"]))
    );
}

#[test]
fn x223_forget_removes_only_that_provider() {
    let home = TempHome::new();
    set_chosen(home.root(), "zai", &ids(&["glm-5.4"])).expect("set");
    set_chosen(home.root(), "kimi", &ids(&["kimi-k3"])).expect("set");
    forget(home.root(), "zai").expect("forget");
    assert_eq!(chosen(home.root(), "zai").expect("read"), None);
    assert_eq!(
        chosen(home.root(), "kimi").expect("read"),
        Some(ids(&["kimi-k3"]))
    );
    forget(home.root(), "kimi").expect("forget");
    assert!(!models_path(home.root()).exists(), "nothing left: no file");
    forget(home.root(), "kimi").expect("forget with no file");

    write_file(home.root(), "# mine\n[chosen]\nzai = [\"glm-5.4\"]\n");
    forget(home.root(), "zai").expect("forget");
    let text = fs::read_to_string(models_path(home.root())).expect("a user line keeps the file");
    assert!(text.contains("# mine"), "{text}");
    assert_eq!(chosen(home.root(), "zai").expect("read"), None);
}

#[test]
fn c02_set_chosen_if_absent_keeps_an_entry_written_meanwhile() {
    let home = TempHome::new();
    set_chosen(home.root(), "kimi", &ids(&["kimi-k2.6"])).expect("set");
    let path = models_path(home.root());
    let bytes = fs::read(&path).expect("bytes");
    let wrote = set_chosen_if_absent(home.root(), "kimi", &ids(&["kimi-k3"])).expect("if absent");
    assert!(!wrote);
    assert_eq!(fs::read(&path).expect("bytes"), bytes);

    let fresh = TempHome::new();
    let wrote = set_chosen_if_absent(fresh.root(), "kimi", &ids(&["kimi-k3"])).expect("if absent");
    assert!(wrote);
    let other = TempHome::new();
    set_chosen(other.root(), "kimi", &ids(&["kimi-k3"])).expect("set");
    assert_eq!(
        fs::read(models_path(fresh.root())).expect("bytes"),
        fs::read(models_path(other.root())).expect("bytes")
    );
}
