use huddle_config::env::Env;
use huddle_harness::locate::{Located, locate};
use huddle_harness::resolve::{ResolveError, override_var};
use huddle_harness::table::{
    Access, AccessSpec, Binary, Caps, Check, Entry, FixedPath, Launcher, Prompt, ReportKind, Run,
    Session, SessionOwner, Transport, Wire,
};
use huddle_procs::stream::VersionProbe;
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn entry(fixed: Vec<FixedPath>) -> Entry {
    let mut access = BTreeMap::new();
    access.insert(
        Access::Write,
        AccessSpec {
            args: vec![],
            env: vec![],
        },
    );
    Entry {
        id: "mytool".into(),
        label: "My Tool".into(),
        binary: Binary {
            names: vec!["mytool".into()],
            env_var: None,
            fixed,
            launcher: Launcher::None,
            launch_env: vec![],
        },
        check: Check {
            version: vec!["--version".into()],
            install_hint: "i".into(),
            login_hint: "l".into(),
            verified: true,
        },
        run: Run {
            args: vec![],
            cwd_flag: None,
            prompt: Prompt {
                transport: Transport::Argv,
                flag: None,
                argv_text: None,
            },
            effort: None,
            access,
            after_access: vec![],
            session: Session {
                owner: SessionOwner::None,
                new: vec![],
                resume: vec![],
                missing: vec![],
            },
            line_cap: 1_048_576,
            reap_group: false,
        },
        wire: Wire::Text,
        caps: Caps {
            report: ReportKind::FreeText,
            notes: vec![],
        },
    }
}

fn script(dir: &Path, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("dir");
    let path = dir.join("mytool");
    write_executable(&path, &format!("#!/bin/sh\n{body}\n")).expect("write");
    path
}

const ABSENT: &str = "echo 'mytool: command not found' 1>&2; exit 127";
const WORKS: &str = "echo 'mytool 1.0'";

fn path_env(dirs: &[&Path]) -> Env {
    let joined: Vec<String> = dirs.iter().map(|dir| dir.display().to_string()).collect();
    Env::with(&[("PATH", joined.join(":").as_str())])
}

fn chosen_path(located: &Located) -> PathBuf {
    match located {
        Located::Chosen { resolved, .. } => resolved.path.clone(),
        other => panic!("expected Chosen, got {other:?}"),
    }
}

#[test]
fn x1_an_absent_candidate_is_skipped_in_either_folder_order() {
    let home = TempHome::new();
    let absent_dir = home.root().join("a");
    let works_dir = home.root().join("b");
    script(&absent_dir, ABSENT);
    let works = script(&works_dir, WORKS);
    let e = entry(vec![]);
    for dirs in [[&absent_dir, &works_dir], [&works_dir, &absent_dir]] {
        let located = locate(&e, &path_env(&[dirs[0], dirs[1]]));
        assert_eq!(chosen_path(&located), works);
        let Located::Chosen { probe, .. } = located else {
            unreachable!()
        };
        assert_eq!(
            probe,
            VersionProbe::Ran {
                first_line: "mytool 1.0".into()
            }
        );
    }
}

#[test]
fn x1_only_absent_candidates_mean_not_installed() {
    let home = TempHome::new();
    let first = home.root().join("a");
    let second = home.root().join("b");
    script(&first, ABSENT);
    script(&second, ABSENT);
    let e = entry(vec![]);
    assert_eq!(
        locate(&e, &path_env(&[&first, &second])),
        Located::NotInstalled {
            name: "mytool".into()
        }
    );
    assert_eq!(
        locate(&e, &path_env(&[&home.root().join("empty")])),
        Located::NotInstalled {
            name: "mytool".into()
        }
    );
}

#[test]
fn x1_a_candidate_that_exits_3_is_broken_and_not_skipped() {
    let home = TempHome::new();
    let broken_dir = home.root().join("a");
    let works_dir = home.root().join("b");
    let broken = script(&broken_dir, "echo 'login first' 1>&2; exit 3");
    script(&works_dir, WORKS);
    let located = locate(&entry(vec![]), &path_env(&[&broken_dir, &works_dir]));
    assert_eq!(chosen_path(&located), broken);
    let Located::Chosen { probe, .. } = located else {
        unreachable!()
    };
    assert!(matches!(probe, VersionProbe::Failed { code: Some(3), .. }));
}

#[test]
fn x1_an_override_is_never_skipped() {
    let home = TempHome::new();
    let over = script(&home.root().join("over"), ABSENT);
    let works_dir = home.root().join("b");
    script(&works_dir, WORKS);
    let e = entry(vec![]);
    let var = override_var(&e.id);
    let env = Env::with(&[
        (var.as_str(), over.to_str().expect("utf8")),
        ("PATH", works_dir.to_str().expect("utf8")),
    ]);
    let located = locate(&e, &env);
    assert_eq!(chosen_path(&located), over);
    let Located::Chosen { probe, .. } = located else {
        unreachable!()
    };
    assert!(matches!(
        probe,
        VersionProbe::Failed {
            code: Some(127),
            ..
        }
    ));

    let missing = home.root().join("no-such-file");
    let env = Env::with(&[(var.as_str(), missing.to_str().expect("utf8"))]);
    assert!(matches!(
        locate(&e, &env),
        Located::Unusable(ResolveError::NotExecutable { .. })
    ));
}

#[test]
fn x1_fixed_paths_are_tried_last() {
    let home = TempHome::new();
    let fixed = script(&home.root().join("apps"), WORKS);
    let e = entry(vec![FixedPath {
        os: std::env::consts::OS.to_string(),
        path: "~/apps/mytool".into(),
    }]);
    let home_dir = home.root().display().to_string();
    let empty = home.root().join("empty");

    let env = Env::with(&[
        ("HOME", home_dir.as_str()),
        ("PATH", empty.to_str().expect("utf8")),
    ]);
    assert_eq!(chosen_path(&locate(&e, &env)), fixed);

    let on_path_dir = home.root().join("bin");
    let on_path = script(&on_path_dir, WORKS);
    let env = Env::with(&[
        ("HOME", home_dir.as_str()),
        ("PATH", on_path_dir.to_str().expect("utf8")),
    ]);
    assert_eq!(chosen_path(&locate(&e, &env)), on_path);

    let absent_dir = home.root().join("absent");
    script(&absent_dir, ABSENT);
    let env = Env::with(&[
        ("HOME", home_dir.as_str()),
        ("PATH", absent_dir.to_str().expect("utf8")),
    ]);
    assert_eq!(chosen_path(&locate(&e, &env)), fixed);
}
