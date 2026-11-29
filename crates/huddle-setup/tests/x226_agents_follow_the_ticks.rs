use std::fs;
use std::path::PathBuf;

use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_config::env::Env;
use huddle_config::models_file::set_chosen;
use huddle_config::paths::Paths;
use huddle_setup::agent_files::{remove_provider, sync, sync_provider};
use huddle_testkit::temp_home::TempHome;

fn paths_for(home: &TempHome) -> Paths {
    let root = home.root().to_string_lossy().into_owned();
    Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths")
}

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("provider")
}

fn agents(paths: &Paths) -> PathBuf {
    let dir = paths.claude_dir.join("agents");
    fs::create_dir_all(&dir).expect("mkdir agents");
    dir
}

fn managed(stem: &str) -> String {
    format!("---\nname: {stem}\nmodel: {stem}\nmanaged-by: huddle\n---\n\nold\n")
}

fn choose(paths: &Paths, provider: &str, ids: &[&str]) {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    set_chosen(&paths.config_dir, provider, &ids).expect("set chosen");
}

#[test]
fn x226_unticking_deletes_only_that_managed_file() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    let zai = provider("zai");

    choose(&paths, "zai", &["glm-5.4", "glm-4.7"]);
    let change = sync_provider(&paths, zai).expect("sync");
    assert_eq!(change.done, vec!["glm-5.4", "glm-4.7"]);
    let text = fs::read_to_string(dir.join("glm-4.7.md")).expect("glm-4.7");
    assert!(text.contains("\nname: glm-4.7\n"), "{text}");
    assert!(text.contains("\nmodel: glm-4.7\n"), "{text}");
    assert!(text.contains("\nmanaged-by: huddle\n"), "{text}");

    choose(&paths, "zai", &["glm-5.4"]);
    sync_provider(&paths, zai).expect("sync after untick");
    assert!(dir.join("glm-5.4.md").exists());
    assert!(!dir.join("glm-4.7.md").exists());
}

#[test]
fn x226_a_users_own_file_is_never_deleted() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    let zai = provider("zai");
    let theirs = "---\nname: glm-4.7\n---\nmine\n";
    fs::write(dir.join("glm-4.7.md"), theirs).expect("write theirs");
    fs::write(dir.join("glm-5.4.md"), theirs).expect("write theirs");

    choose(&paths, "zai", &["glm-5.4"]);
    let change = sync_provider(&paths, zai).expect("sync");
    assert!(change.done.is_empty(), "{change:?}");
    assert_eq!(change.kept, vec!["glm-5.4.md"]);
    assert_eq!(
        fs::read_to_string(dir.join("glm-4.7.md")).expect("read"),
        theirs
    );
    assert_eq!(
        fs::read_to_string(dir.join("glm-5.4.md")).expect("read"),
        theirs
    );

    remove_provider(&paths, zai).expect("remove");
    assert_eq!(
        fs::read_to_string(dir.join("glm-4.7.md")).expect("read"),
        theirs
    );
    assert_eq!(
        fs::read_to_string(dir.join("glm-5.4.md")).expect("read"),
        theirs
    );
}

#[test]
fn x226_no_choice_keeps_the_newest_only() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    fs::write(dir.join("glm-5.3.md"), managed("glm-5.3")).expect("write");
    fs::write(dir.join("glm-5.3-flash.md"), managed("glm-5.3-flash")).expect("write");

    let change = sync_provider(&paths, provider("zai")).expect("sync");
    assert_eq!(change.done, vec!["glm-5.4"]);
    assert!(!dir.join("glm-5.3.md").exists());
    assert!(!dir.join("glm-5.3-flash.md").exists());
    let text = fs::read_to_string(dir.join("glm-5.4.md")).expect("glm-5.4");
    assert!(text.contains("\nname: glm-5.4\n"), "{text}");
    assert!(text.contains("\nmodel: glm-5.4[1m]\n"), "{text}");
    assert!(text.contains("\ncolor: green\n"), "{text}");
}

#[test]
fn x226_remove_deletes_old_managed_names_too() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    let zai = provider("zai");
    sync_provider(&paths, zai).expect("sync");
    fs::write(dir.join("glm-5.3.md"), managed("glm-5.3")).expect("write");
    fs::write(dir.join("kimi-k3.md"), managed("kimi-k3")).expect("write");

    let mut change = remove_provider(&paths, zai).expect("remove");
    change.done.sort();
    assert_eq!(change.done, vec!["glm-5.3", "glm-5.4"]);
    assert!(!dir.join("glm-5.3.md").exists());
    assert!(!dir.join("glm-5.4.md").exists());
    assert!(
        dir.join("kimi-k3.md").exists(),
        "another provider's file stays"
    );
}

#[test]
fn x226_the_claude_family_sync_keeps_provider_files() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    fs::write(dir.join("kimi-k9.md"), managed("kimi-k9")).expect("write");
    fs::write(dir.join("opus-4.1.md"), managed("opus-4.1")).expect("write");

    sync(&paths).expect("sync");
    assert!(dir.join("kimi-k9.md").exists());
    assert!(
        !dir.join("opus-4.1.md").exists(),
        "an old family file still goes"
    );
}

#[test]
fn x226_an_unsafe_model_id_writes_no_file() {
    let home = TempHome::new();
    let paths = paths_for(&home);
    let dir = agents(&paths);
    fs::create_dir_all(dir.join("glm-x")).expect("mkdir glm-x");

    choose(&paths, "zai", &["glm-x/../../evil", "glm-4.7"]);
    let change = sync_provider(&paths, provider("zai")).expect("sync");
    assert_eq!(change.done, vec!["glm-4.7"]);
    assert!(change.kept.is_empty(), "{change:?}");
    assert!(dir.join("glm-4.7.md").exists());
    assert!(
        !paths.claude_dir.join("evil.md").exists(),
        "nothing outside agents/"
    );
    let inside: Vec<_> = fs::read_dir(dir.join("glm-x"))
        .expect("read glm-x")
        .collect();
    assert!(inside.is_empty(), "nothing in a subfolder");
}
