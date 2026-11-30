use huddle_catalog::providers::provider_by_id;
use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_setup::env_file::RouterTarget;
use huddle_setup::model_entries::{RemoveOutcome, apply, remove};
use huddle_setup::settings::{apply_proxy, backup_path, ledger_path, pristine_path, settings_path};
use huddle_setup::undo::{UndoOutcome, undo, undo_for_port};
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn fixture() -> (TempHome, Paths, RouterTarget) {
    let home = TempHome::new();
    let root = home.root().to_string_lossy().into_owned();
    let env = Env::with(&[("HOME", root.as_str())]);
    let paths = Paths::from_env(&env).expect("paths");
    let target = RouterTarget {
        port: 18999,
        router_url: "http://127.0.0.1:18999".into(),
        ca_pem: paths
            .ca_dir
            .join("huddle-ca.pem")
            .to_string_lossy()
            .into_owned(),
        process_https_proxy: None,
        ca_error: None,
    };
    (home, paths, target)
}

const ODD_FORMAT: &str = "{\n      \"a\":1,\n\t\"list\" : [1,   2],\n \"num\": 1.10\n}\n\n";

#[test]
fn undo_restores_an_unusually_formatted_file_byte_for_byte() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");

    apply_proxy(&paths, &target).expect("patch");
    assert_ne!(fs::read_to_string(&settings).expect("read"), ODD_FORMAT);

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read_to_string(&settings).expect("read"), ODD_FORMAT);
    assert!(!ledger_path(&paths).exists());
    assert!(!backup_path(&paths).exists());
}

#[test]
fn undo_deletes_a_settings_file_huddle_created() {
    let (_home, paths, target) = fixture();
    let settings = settings_path(&paths);

    apply_proxy(&paths, &target).expect("patch");
    assert!(settings.exists());

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert!(!settings.exists());
}

#[test]
fn undo_with_no_ledger_reports_nothing() {
    let (_home, paths, _target) = fixture();
    assert_eq!(undo(&paths).expect("undo"), UndoOutcome::Nothing);
}

/// An undo with nothing set up writes nothing: not even huddle's state folder.
#[test]
fn c03_an_undo_with_nothing_set_up_creates_no_state_folder() {
    let (_home, paths, _target) = fixture();
    assert!(!paths.state_dir.exists());
    assert_eq!(undo(&paths).expect("undo"), UndoOutcome::Nothing);
    assert!(!paths.state_dir.exists(), "undo created the state folder");
}

/// A provider remove with nothing set up writes nothing: not even huddle's state folder.
#[test]
fn c03_a_remove_with_nothing_set_up_creates_no_state_folder() {
    let (_home, paths, _target) = fixture();
    let kimi = provider_by_id("kimi").expect("kimi");
    assert!(!paths.state_dir.exists());
    assert_eq!(
        remove(&paths, kimi).expect("remove"),
        RemoveOutcome::Nothing
    );
    assert!(!paths.state_dir.exists(), "remove created the state folder");
}

/// Locks a folder at mode 000 and gives it back 0755 when dropped, so the temp home can be
/// cleaned up even when an assertion fails.
struct Unreadable<'a>(&'a std::path::Path);

impl<'a> Unreadable<'a> {
    /// `None` when the mode does not stop access (root ignores it): the caller skips.
    fn lock(dir: &'a std::path::Path) -> Option<Self> {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).expect("chmod 000");
        let guard = Unreadable(dir);
        if fs::read_dir(dir).is_ok() {
            eprintln!("skipped: mode 000 does not stop access here (running as root)");
            return None;
        }
        Some(guard)
    }
}

impl Drop for Unreadable<'_> {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
    }
}

/// An install ledger behind a state folder huddle cannot read is not "nothing set up": undo
/// stops with an error, so settings.json is never left patched with nothing reported.
#[test]
fn c03_an_undo_behind_an_unreadable_state_folder_is_an_error() {
    let (_home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let Some(_unreadable) = Unreadable::lock(&paths.state_dir) else {
        return;
    };

    let outcome = undo(&paths);
    assert!(outcome.is_err(), "{outcome:?}");
}

/// A provider ledger behind a state folder huddle cannot read: remove stops with an error.
#[test]
fn c03_a_remove_behind_an_unreadable_state_folder_is_an_error() {
    let (_home, paths, _target) = fixture();
    let zai = provider_by_id("zai").expect("zai");
    apply(&paths, zai).expect("apply");
    let Some(_unreadable) = Unreadable::lock(&paths.state_dir) else {
        return;
    };

    let outcome = remove(&paths, zai);
    assert!(outcome.is_err(), "{outcome:?}");
}

#[test]
fn a_user_edit_after_the_patch_stays_and_huddles_keys_go() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, "{\"theme\":\"dark\"}\n").expect("write");
    apply_proxy(&paths, &target).expect("patch");

    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["userAdded"] = serde_json::json!(true);
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    let outcome = undo(&paths).expect("undo");
    assert_eq!(outcome, UndoOutcome::Restored { exact: false });
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["userAdded"], true);
    assert_eq!(after["theme"], "dark");
    assert!(after.get("env").is_none(), "{after}");
}

#[test]
fn a_result_equal_to_the_backup_gets_the_backups_own_bytes() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");
    apply_proxy(&paths, &target).expect("patch");

    // Something else re-serialized the file: same content, different bytes, hash no longer matches.
    let doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read_to_string(&settings).expect("read"), ODD_FORMAT);
}

#[test]
fn a_foreign_proxy_set_after_the_patch_is_left_alone() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, "{\"env\":{\"NO_PROXY\":\"corp\"}}\n").expect("write");
    apply_proxy(&paths, &target).expect("patch");

    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["env"]["HTTPS_PROXY"] = serde_json::json!("http://corp:3128");
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert_eq!(undo(&paths).expect("undo"), UndoOutcome::NotOurs);
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["env"]["HTTPS_PROXY"], "http://corp:3128");
    assert!(!ledger_path(&paths).exists());
}

/// The order a real machine sees: the provider sets up first, the install patch follows.
/// The bytes the user had before either patch must come back.
#[test]
fn provider_then_install_then_remove_then_undo_restores_the_original_bytes() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");
    let zai = provider_by_id("zai").expect("zai");

    apply(&paths, zai).expect("apply");
    let pristine = pristine_path(&paths);
    let mode = fs::metadata(&pristine)
        .expect("pristine")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    apply_proxy(&paths, &target).expect("patch");
    assert_eq!(
        fs::read(&pristine).expect("pristine"),
        ODD_FORMAT.as_bytes(),
        "the first writer's copy stands"
    );
    assert!(matches!(
        remove(&paths, zai).expect("remove"),
        RemoveOutcome::Removed { .. }
    ));
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read(&settings).expect("read"), ODD_FORMAT.as_bytes());
    assert!(!ledger_path(&paths).exists());
    assert!(!backup_path(&paths).exists());
    assert!(!pristine.exists());
}

/// A settings.json huddle created from nothing had no user bytes to keep, so no pristine copy
/// exists and the undo removes the file whole.
#[test]
fn a_settings_file_huddle_created_saves_no_pristine_copy() {
    let (_home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    assert!(!pristine_path(&paths).exists());
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert!(!settings_path(&paths).exists());
    assert!(!pristine_path(&paths).exists());
}

/// The other order: the install patch first, the provider on top. The existing restore path
/// already handles it; the pristine copy must not change its answer.
#[test]
fn install_then_provider_then_remove_then_undo_restores_the_original_bytes() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");
    let zai = provider_by_id("zai").expect("zai");

    apply_proxy(&paths, &target).expect("patch");
    apply(&paths, zai).expect("apply");
    assert!(matches!(
        remove(&paths, zai).expect("remove"),
        RemoveOutcome::Removed { .. }
    ));
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read(&settings).expect("read"), ODD_FORMAT.as_bytes());
    assert!(!ledger_path(&paths).exists());
    assert!(!backup_path(&paths).exists());
}

/// A change of the user's own between the patches is not huddle's to take back: the file keeps
/// its shape and their key, and loses only huddle's keys.
#[test]
fn a_user_change_between_the_patches_stays_after_undo() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");
    let zai = provider_by_id("zai").expect("zai");

    apply(&paths, zai).expect("apply");
    apply_proxy(&paths, &target).expect("patch");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["userAdded"] = serde_json::json!(true);
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert!(matches!(
        remove(&paths, zai).expect("remove"),
        RemoveOutcome::Removed { .. }
    ));
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["userAdded"], true);
    assert_eq!(after["a"], 1);
    assert!(after.get("env").is_none(), "{after}");
    assert!(after.get("modelPicker").is_none(), "{after}");
    assert_ne!(fs::read(&settings).expect("read"), ODD_FORMAT.as_bytes());
}

/// A user with their own proxy gets base-URL mode. Undo after another writer touched the file
/// takes the router base URL and tool search out, and leaves the user's proxy alone.
#[test]
fn s67_base_url_mode_undo_takes_the_router_base_url_out() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(
        &settings,
        "{\"env\":{\"HTTPS_PROXY\":\"http://corp:3128\"}}\n",
    )
    .expect("write");
    apply_proxy(&paths, &target).expect("patch");
    let patched: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(
        patched["env"]["ANTHROPIC_BASE_URL"],
        "http://127.0.0.1:18999"
    );

    let mut doc = patched;
    doc["userAdded"] = serde_json::json!(true);
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["env"]["HTTPS_PROXY"], "http://corp:3128");
    assert!(after["env"].get("ANTHROPIC_BASE_URL").is_none(), "{after}");
    assert!(after["env"].get("ENABLE_TOOL_SEARCH").is_none(), "{after}");
    assert_eq!(after["userAdded"], true);
    assert!(!ledger_path(&paths).exists());
}

/// A base URL the user pointed elsewhere after a base-URL install is theirs: undo keeps it.
#[test]
fn s67_a_base_url_the_user_repointed_stays() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(
        &settings,
        "{\"env\":{\"HTTPS_PROXY\":\"http://corp:3128\"}}\n",
    )
    .expect("write");
    apply_proxy(&paths, &target).expect("patch");

    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["env"]["ANTHROPIC_BASE_URL"] = serde_json::json!("https://gateway.corp");
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["env"]["ANTHROPIC_BASE_URL"], "https://gateway.corp");
    assert_eq!(after["env"]["HTTPS_PROXY"], "http://corp:3128");
}

/// A dotfiles-managed settings.json is a symlink: undo writes the original back through the
/// link, so the link stays and its target loses huddle's keys.
#[test]
fn s68_undo_keeps_a_symlinked_settings_file_a_link() {
    let (home, paths, target) = fixture();
    let real = home.root().join("dotfiles").join("claude-settings.json");
    fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
    fs::write(&real, ODD_FORMAT).expect("write");
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    std::os::unix::fs::symlink(&real, &settings).expect("link");

    apply_proxy(&paths, &target).expect("patch");
    assert_ne!(fs::read_to_string(&real).expect("read"), ODD_FORMAT);

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    let meta = fs::symlink_metadata(&settings).expect("meta");
    assert!(meta.file_type().is_symlink(), "the link is gone");
    assert_eq!(fs::read_to_string(&real).expect("read"), ODD_FORMAT);
}

/// A NO_PROXY list the user changed after huddle merged its entries in is the user's now: undo
/// leaves it as the user left it.
#[test]
fn s69_a_no_proxy_the_user_edited_after_the_patch_stays() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, "{\"env\":{\"NO_PROXY\":\"corp.local\"}}\n").expect("write");
    apply_proxy(&paths, &target).expect("patch");

    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(doc["env"]["NO_PROXY"], "corp.local,localhost,127.0.0.1");
    doc["env"]["NO_PROXY"] = serde_json::json!("corp.local,localhost,127.0.0.1,other.local");
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    undo(&paths).expect("undo");
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(
        after["env"]["NO_PROXY"],
        "corp.local,localhost,127.0.0.1,other.local"
    );
    assert!(after["env"].get("HTTPS_PROXY").is_none(), "{after}");
}

/// A CA path the user pointed elsewhere after the patch is the user's: undo keeps it.
#[test]
fn s69_a_ca_path_the_user_repointed_stays() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, "{\"theme\":\"dark\"}\n").expect("write");
    apply_proxy(&paths, &target).expect("patch");

    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["env"]["NODE_EXTRA_CA_CERTS"] = serde_json::json!("/corp/ca.pem");
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    undo(&paths).expect("undo");
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["env"]["NODE_EXTRA_CA_CERTS"], "/corp/ca.pem");
    assert!(after["env"].get("HTTPS_PROXY").is_none(), "{after}");
}

/// The ledger write fails (a full disk, a crash) during the install patch. settings.json must not
/// be left patched with no ledger: a re-run then records the patch, and undo gives back the
/// original bytes.
#[test]
fn s70_a_failed_ledger_write_leaves_the_patch_undoable() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");
    // Folders at every temp name the ledger write may take make it fail.
    let ledger = ledger_path(&paths);
    let blockers: Vec<_> = (0..100)
        .map(|i| {
            paths.state_dir.join(format!(
                ".settings-ledger.toml.{}.{i}.tmp",
                std::process::id()
            ))
        })
        .collect();
    for blocker in &blockers {
        fs::create_dir_all(blocker).expect("block");
    }

    assert!(apply_proxy(&paths, &target).is_err());
    assert!(!ledger.exists());
    for blocker in &blockers {
        fs::remove_dir(blocker).expect("unblock");
    }

    apply_proxy(&paths, &target).expect("re-run");
    assert!(ledger.exists(), "the re-run recorded no ledger");
    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read_to_string(&settings).expect("read"), ODD_FORMAT);
    assert!(!backup_path(&paths).exists());
}

/// A crash between the ledger write and the settings write leaves the ledger as the patch wrote
/// it and settings.json still the original bytes: undo gives those bytes back.
#[test]
fn c03_a_crash_after_the_ledger_write_undoes_to_the_original() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(&settings, ODD_FORMAT).expect("write");

    apply_proxy(&paths, &target).expect("patch");
    assert!(ledger_path(&paths).exists());
    fs::write(&settings, ODD_FORMAT).expect("the settings write never happened");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read_to_string(&settings).expect("read"), ODD_FORMAT);
    assert!(!ledger_path(&paths).exists());
    assert!(!backup_path(&paths).exists());
}

/// The pristine copy holds the user's settings, tokens included. It is written through a fresh
/// temp file opened 0600: a file or link already sitting at a temp name never receives it.
#[test]
fn s71_the_pristine_copy_never_lands_in_a_planted_temp_file() {
    let (home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    fs::create_dir_all(&paths.state_dir).expect("mkdir");
    let settings = settings_path(&paths);
    let original = "{\"env\":{\"ANTHROPIC_API_KEY\":\"sk-test-not-real\"}}\n";
    fs::write(&settings, original).expect("write");
    let outside = home.root().join("outside");
    fs::write(&outside, "").expect("outside");
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).expect("chmod");
    // The first temp name the writer tries for the pristine copy.
    let first_temp = paths.state_dir.join(format!(
        ".settings.json.pristine.{}.0.tmp",
        std::process::id()
    ));
    std::os::unix::fs::symlink(&outside, &first_temp).expect("plant");

    apply_proxy(&paths, &target).expect("patch");
    assert_eq!(
        fs::read(pristine_path(&paths)).expect("pristine"),
        original.as_bytes()
    );
    let mode = fs::metadata(pristine_path(&paths))
        .expect("pristine")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(fs::read_to_string(&outside).expect("outside"), "");
    fs::remove_file(&first_temp).expect("remove the planted link");
}

/// Moves the settings.json huddle created into a dotfiles folder and links it back, as stow or
/// chezmoi do. Returns the link's target.
fn s77_move_behind_a_link(home: &TempHome, paths: &Paths) -> std::path::PathBuf {
    let real = home.root().join("dotfiles").join("claude-settings.json");
    fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
    fs::rename(settings_path(paths), &real).expect("move");
    std::os::unix::fs::symlink(&real, settings_path(paths)).expect("link");
    real
}

/// A settings.json huddle created, now a link into the user's dotfiles: undo keeps the link and
/// writes an empty settings object through it, so a re-link brings back no proxy.
#[test]
fn s77_undo_empties_a_created_file_behind_a_link() {
    let (home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let real = s77_move_behind_a_link(&home, &paths);

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    let settings = settings_path(&paths);
    let meta = fs::symlink_metadata(&settings).expect("the link is gone");
    assert!(meta.file_type().is_symlink());
    assert_eq!(fs::read_link(&settings).expect("link"), real);
    assert_eq!(fs::read_to_string(&real).expect("target"), "{}\n");
}

/// A relative link into the dotfiles folder stays the same relative link after undo.
#[test]
fn c03_a_relative_link_stays_a_relative_link() {
    let (home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let settings = settings_path(&paths);
    let real = home.root().join("dotfiles").join("claude-settings.json");
    fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
    fs::rename(&settings, &real).expect("move");
    let relative = std::path::Path::new("../dotfiles/claude-settings.json");
    std::os::unix::fs::symlink(relative, &settings).expect("link");
    assert_eq!(
        fs::canonicalize(&settings).expect("resolve"),
        fs::canonicalize(&real).expect("resolve")
    );

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    let meta = fs::symlink_metadata(&settings).expect("the link is gone");
    assert!(meta.file_type().is_symlink());
    assert_eq!(fs::read_link(&settings).expect("link"), relative);
    assert_eq!(fs::read_to_string(&real).expect("target"), "{}\n");
}

/// settings.json links to a link, which links to the file: both links stay as they were.
#[test]
fn c03_a_chain_of_two_links_stays_a_chain() {
    let (home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let real = s77_move_behind_a_link(&home, &paths);
    let settings = settings_path(&paths);
    let middle = home.root().join("dotfiles").join("current-settings.json");
    std::os::unix::fs::symlink(&real, &middle).expect("middle link");
    fs::remove_file(&settings).expect("unlink");
    std::os::unix::fs::symlink(&middle, &settings).expect("outer link");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    for (link, points_to) in [(&settings, &middle), (&middle, &real)] {
        let meta = fs::symlink_metadata(link).expect("a link is gone");
        assert!(meta.file_type().is_symlink(), "{}", link.display());
        assert_eq!(&fs::read_link(link).expect("link"), points_to);
    }
    assert_eq!(fs::read_to_string(&real).expect("target"), "{}\n");
}

/// A link target the user keeps at 0644 is still 0644 after undo writes through it.
#[test]
fn c03_a_target_at_0644_keeps_0644() {
    let (home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let real = s77_move_behind_a_link(&home, &paths);
    fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).expect("chmod");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    let settings = settings_path(&paths);
    let meta = fs::symlink_metadata(&settings).expect("the link is gone");
    assert!(meta.file_type().is_symlink());
    assert_eq!(fs::read_link(&settings).expect("link"), real);
    assert_eq!(fs::read_to_string(&real).expect("target"), "{}\n");
    let mode = fs::metadata(&real).expect("target").permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
}

/// The same file with a key the user added after the install: the key stays, huddle's go.
#[test]
fn s77_a_users_key_behind_the_link_stays() {
    let (home, paths, target) = fixture();
    apply_proxy(&paths, &target).expect("patch");
    let real = s77_move_behind_a_link(&home, &paths);
    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&real).expect("read")).expect("json");
    doc["theme"] = serde_json::json!("dark");
    fs::write(&real, serde_json::to_string(&doc).expect("ser")).expect("write");

    undo(&paths).expect("undo");
    let settings = settings_path(&paths);
    assert!(
        fs::symlink_metadata(&settings)
            .expect("the link is gone")
            .file_type()
            .is_symlink()
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&real).expect("read")).expect("json");
    assert_eq!(after, serde_json::json!({"theme": "dark"}));
}

/// Settings that still name an older huddle router (the default port, from an earlier install):
/// setup moves the proxy and drops the base URL. Uninstall must not bring the old router address
/// back in either key: that router is stopped.
#[test]
fn s76_uninstall_never_brings_back_an_old_router_address() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    let old = format!(
        "http://127.0.0.1:{}",
        huddle_config::paths::DEFAULT_ROUTER_PORT
    );
    let original = format!(
        "{{\"theme\":\"dark\",\"env\":{{\"HTTPS_PROXY\":\"{old}\",\"ANTHROPIC_BASE_URL\":\"{old}\"}}}}\n"
    );
    fs::write(&settings, &original).expect("write");
    apply_proxy(&paths, &target).expect("patch");
    let patched = fs::read_to_string(&settings).expect("read");
    assert!(!patched.contains("ANTHROPIC_BASE_URL"), "{patched}");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after["theme"], "dark");
    assert!(after["env"].get("ANTHROPIC_BASE_URL").is_none(), "{after}");
    assert!(after["env"].get("HTTPS_PROXY").is_none(), "{after}");
}

/// The same old addresses, with a user edit after the install (the slow path): the old router
/// keys stay out and the user's edit stays.
#[test]
fn s76_the_slow_path_drops_an_old_router_address_too() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    let old = format!(
        "http://127.0.0.1:{}",
        huddle_config::paths::DEFAULT_ROUTER_PORT
    );
    fs::write(
        &settings,
        format!("{{\"env\":{{\"HTTPS_PROXY\":\"{old}\",\"ANTHROPIC_BASE_URL\":\"{old}\"}}}}\n"),
    )
    .expect("write");
    apply_proxy(&paths, &target).expect("patch");
    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    doc["userAdded"] = serde_json::json!(true);
    fs::write(&settings, serde_json::to_string(&doc).expect("ser")).expect("write");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after, serde_json::json!({"userAdded": true}));
}

/// A user's own local gateway on another loopback port is not a huddle router: undo gives the
/// file back byte for byte with it.
#[test]
fn s76_a_local_gateway_on_another_port_is_kept() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    let original = "{\"env\":{\"HTTPS_PROXY\":\"http://127.0.0.1:4000\"}}\n";
    fs::write(&settings, original).expect("write");
    apply_proxy(&paths, &target).expect("patch");

    assert_eq!(
        undo(&paths).expect("undo"),
        UndoOutcome::Restored { exact: true }
    );
    assert_eq!(fs::read_to_string(&settings).expect("read"), original);
}

/// An old address on the port huddle's router is configured on (the fixture's 18999) is a huddle
/// router too, as setup judges it: uninstall takes it out, not only the default port's.
#[test]
fn s76_an_old_address_on_huddles_own_port_is_dropped() {
    let (_home, paths, target) = fixture();
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    fs::write(
        &settings,
        "{\"theme\":\"dark\",\"env\":{\"HTTPS_PROXY\":\"http://127.0.0.1:18999\",\"ANTHROPIC_BASE_URL\":\"http://127.0.0.1:18999\"}}\n",
    )
    .expect("write");
    apply_proxy(&paths, &target).expect("patch");

    assert_eq!(
        undo_for_port(&paths, target.port).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings).expect("read")).expect("json");
    assert_eq!(after, serde_json::json!({"theme": "dark"}));
}

/// A symlinked settings.json at 0644 holding an old router address: the fast path writes the
/// cleaned file through the link, the link stays, the target keeps its mode, and the outcome
/// says the bytes are not the original's.
#[test]
fn s76_a_linked_file_with_an_old_address_stays_a_link_with_its_mode() {
    let (home, paths, target) = fixture();
    let real = home.root().join("dotfiles").join("claude-settings.json");
    fs::create_dir_all(real.parent().expect("parent")).expect("mkdir");
    let old = format!(
        "http://127.0.0.1:{}",
        huddle_config::paths::DEFAULT_ROUTER_PORT
    );
    fs::write(
        &real,
        format!("{{\"theme\":\"dark\",\"env\":{{\"HTTPS_PROXY\":\"{old}\"}}}}\n"),
    )
    .expect("write");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).expect("chmod");
    fs::create_dir_all(&paths.claude_dir).expect("mkdir");
    let settings = settings_path(&paths);
    std::os::unix::fs::symlink(&real, &settings).expect("link");
    apply_proxy(&paths, &target).expect("patch");

    assert_eq!(
        undo_for_port(&paths, target.port).expect("undo"),
        UndoOutcome::Restored { exact: false }
    );
    let meta = fs::symlink_metadata(&settings).expect("meta");
    assert!(meta.file_type().is_symlink(), "the link is gone");
    assert_eq!(fs::read_link(&settings).expect("link"), real);
    assert_eq!(
        fs::metadata(&real).expect("meta").permissions().mode() & 0o777,
        0o644
    );
    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(&real).expect("read")).expect("json");
    assert_eq!(after, serde_json::json!({"theme": "dark"}));
}
