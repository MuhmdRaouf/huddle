use huddle_config::env::Env;
use huddle_harness::locate::{Located, locate};
use huddle_harness::search_path::{read_login_path, search_path, with_search_path};
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn shell(home: &TempHome, body: &str) -> Env {
    let path = home.root().join("fake-shell");
    write_executable(&path, &format!("#!/bin/sh\n{body}\n")).expect("write shell");
    Env::with(&[
        ("SHELL", path.to_str().expect("utf8")),
        ("HOME", home.root().to_str().expect("utf8")),
    ])
}

#[test]
fn x22_the_login_shell_path_is_read() {
    let home = TempHome::new();
    let env = shell(&home, r#"printf %s "/login/a:/login/b""#);
    assert_eq!(read_login_path(&env).as_deref(), Some("/login/a:/login/b"));
}

#[test]
fn x22_a_slow_shell_times_out_at_3s_and_gives_none() {
    let home = TempHome::new();
    let env = shell(&home, "sleep 30");
    let started = Instant::now();
    assert_eq!(read_login_path(&env), None);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn x22_a_failing_shell_gives_none() {
    let home = TempHome::new();
    assert_eq!(read_login_path(&shell(&home, "printf %s /x; exit 1")), None);
    assert_eq!(read_login_path(&shell(&home, "exit 0")), None);
    let missing = Env::with(&[("SHELL", "/nonexistent/shell"), ("HOME", "/h")]);
    assert_eq!(read_login_path(&missing), None);
}

#[test]
fn x22_login_folders_come_before_the_starters() {
    assert_eq!(
        search_path(Some("/l1:/l2"), "/s1:/s2", "/home/u"),
        "/l1:/l2:/s1:/s2"
    );
    assert_eq!(search_path(None, "/s1:/s2", "/home/u"), "/s1:/s2");
}

#[test]
fn x22_duplicates_keep_their_first_place() {
    assert_eq!(
        search_path(Some("/a:/b:/a"), "/b:/c:/a:/c", "/home/u"),
        "/a:/b:/c"
    );
}

#[test]
fn x22_wrapper_folders_are_skipped() {
    let home = "/home/u";
    let starter = format!(
        "{home}/.paradev/bin:{home}/.paradev-x/bin:{home}/.superset-y/bin:{home}/.superset/bin:/usr/bin"
    );
    assert_eq!(
        search_path(Some("/opt/bin"), &starter, home),
        "/opt/bin:/usr/bin"
    );
}

#[test]
fn x22_a_wrapper_folder_outside_home_is_kept() {
    assert_eq!(
        search_path(None, "/srv/.paradev/bin:/usr/bin", "/home/u"),
        "/srv/.paradev/bin:/usr/bin"
    );
}

fn tool(dir: &Path, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("dir");
    let path = dir.join("mytool");
    write_executable(&path, &format!("#!/bin/sh\n{body}\n")).expect("write");
    path
}

#[test]
fn x22_the_real_binary_wins_over_a_wrapper_with_the_same_name() {
    let home = TempHome::new();
    let root = home.root().to_str().expect("utf8").to_string();
    let wrapper = tool(&home.root().join(".paradev/bin"), "echo wrapper");
    let real = tool(&home.root().join("real"), "echo 'mytool 1.0'");
    let starter = format!(
        "{}:{}",
        wrapper.parent().expect("dir").display(),
        real.parent().expect("dir").display()
    );
    let env = Env::with(&[("PATH", starter.as_str()), ("HOME", root.as_str())]);
    let searched = with_search_path(&env, None);
    let located = locate(&entry(), &searched);
    match located {
        Located::Chosen { resolved, .. } => assert_eq!(resolved.path, real),
        other => panic!("expected Chosen, got {other:?}"),
    }
    assert_eq!(
        searched.get("PATH"),
        Some(real.parent().expect("dir").to_str().expect("utf8"))
    );
}

fn entry() -> huddle_harness::table::Entry {
    huddle_harness::entries::builtin()
        .into_iter()
        .next()
        .map(|mut entry| {
            entry.binary.names = vec!["mytool".into()];
            entry.binary.env_var = None;
            entry.binary.fixed = vec![];
            entry
        })
        .expect("a builtin entry")
}
