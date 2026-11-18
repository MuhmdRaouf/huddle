use std::fs;

use huddle_config::capture::{self, CaptureSettings};
use huddle_testkit::temp_home::TempHome;

#[test]
fn x101_a_missing_file_means_off_7_days_2048_mb() {
    let home = TempHome::new();
    let settings = capture::read(&home.root().join("none.toml")).expect("defaults");
    assert_eq!(
        settings,
        CaptureSettings {
            enabled: false,
            keep_days: 7,
            max_mb: 2048
        }
    );
    let path = home.root().join("config.toml");
    fs::write(&path, "[dashboard]\nhosts = []\n").expect("write");
    assert_eq!(capture::read(&path), Ok(CaptureSettings::default()));
}

#[test]
fn x101_set_enabled_keeps_comments_and_other_tables() {
    let home = TempHome::new();
    let path = home.root().join("cfg").join("config.toml");
    let text = "# mine\n[dashboard]\n# my hosts\nhosts = [\"a.example\"]\n\n[capture]\n# days\nkeep_days = 3\n";
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, text).expect("write");

    assert_eq!(capture::set_enabled(&path, true), Ok(true));
    let after = fs::read_to_string(&path).expect("file");
    assert!(after.contains("# mine"), "{after}");
    assert!(after.contains("# my hosts"), "{after}");
    assert!(after.contains("# days"), "{after}");
    assert!(after.contains("hosts = [\"a.example\"]"), "{after}");
    assert!(after.contains("keep_days = 3"), "{after}");
    assert!(after.contains("enabled = true"), "{after}");
    let read = capture::read(&path).expect("read");
    assert!(read.enabled);
    assert_eq!(read.keep_days, 3);
    assert_eq!(read.max_mb, 2048);

    assert_eq!(capture::set_enabled(&path, true), Ok(false), "no change");
    assert_eq!(fs::read_to_string(&path).expect("file"), after);
    assert_eq!(capture::set_enabled(&path, false), Ok(true));
    assert!(!capture::read(&path).expect("read").enabled);
}

#[test]
fn x101_set_enabled_creates_the_default_file_with_a_capture_table() {
    let home = TempHome::new();
    let path = home.root().join("cfg").join("config.toml");
    assert_eq!(capture::set_enabled(&path, true), Ok(true));
    let text = fs::read_to_string(&path).expect("file");
    assert!(text.contains("[capture]"), "{text}");
    assert!(text.contains("max_mb = 2048"), "{text}");
    assert!(capture::read(&path).expect("read").enabled);
}

#[test]
fn x101_a_bad_value_is_an_error() {
    let home = TempHome::new();
    let path = home.root().join("config.toml");
    for text in [
        "[capture]\nenabled = \"yes\"\n",
        "[capture]\nkeep_days = -1\n",
        "[capture]\nmax_mb = \"big\"\n",
        "not = [toml",
    ] {
        fs::write(&path, text).expect("write");
        assert!(capture::read(&path).is_err(), "{text:?} must be refused");
        assert!(capture::set_enabled(&path, true).is_err(), "{text:?}");
        assert_eq!(fs::read_to_string(&path).expect("file"), text);
    }
}
