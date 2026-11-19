use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_dashboard::feed::checks::harnesses::reader;
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::fs;

#[test]
fn x22_the_daemon_reads_the_login_shell_once() {
    let home = TempHome::new();
    let count = home.root().join("shell-calls");
    let shell = home.root().join("fake-shell");
    write_executable(
        &shell,
        &format!(
            "#!/bin/sh\necho call >> '{}'\nprintf %s /login/bin\n",
            count.display()
        ),
    )
    .expect("write shell");
    let env = Env::with(&[
        ("HOME", home.root().to_str().expect("utf8")),
        ("SHELL", shell.to_str().expect("utf8")),
        ("PATH", "/nonexistent"),
    ]);
    let paths = Paths::from_env(&env).expect("paths");
    let read = reader(&env, &paths);
    read();
    read();
    let calls = fs::read_to_string(&count).expect("count file");
    assert_eq!(calls.lines().count(), 1);
}
