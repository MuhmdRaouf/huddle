use huddle_config::atomic::write_atomic;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::os::unix::fs::PermissionsExt;

/// The temp file is opened fresh (`create_new`, 0600): a link planted at the first temp name is
/// never followed, so the bytes never land outside, and the target ends at the asked mode.
#[test]
fn s71_a_planted_link_at_the_temp_name_never_receives_the_bytes() {
    let home = TempHome::new();
    let dir = home.root().join("state");
    fs::create_dir_all(&dir).expect("mkdir");
    let target = dir.join("secret.json");
    let outside = home.root().join("outside");
    fs::write(&outside, "").expect("outside");
    let first_temp = dir.join(format!(".secret.json.{}.0.tmp", std::process::id()));
    std::os::unix::fs::symlink(&outside, &first_temp).expect("plant");

    write_atomic(&target, b"token", 0o600).expect("write");

    assert_eq!(fs::read(&target).expect("target"), b"token");
    assert_eq!(
        fs::metadata(&target).expect("meta").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read_to_string(&outside).expect("outside"), "");
    assert!(
        fs::symlink_metadata(&first_temp)
            .expect("the planted link")
            .file_type()
            .is_symlink()
    );
}
