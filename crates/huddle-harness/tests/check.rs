use huddle_config::env::Env;
use huddle_harness::check::{
    Report, SmokeRunner, State, check_all, check_entry, render_all_markdown, render_json,
    render_markdown,
};
use huddle_harness::entries::{builtin, find};
use huddle_harness::resolve::override_var;
use huddle_harness::table::Entry;
use huddle_testkit::script::write_executable;
use huddle_testkit::temp_home::TempHome;
use std::fs;
use std::path::Path;

fn tool(root: &Path, name: &str, version_line: &str, exit_code: i32) -> String {
    let path = root.join("bin").join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    write_executable(
        &path,
        &format!("#!/bin/sh\necho '{version_line}'\nexit {exit_code}\n"),
    )
    .expect("write");
    path.display().to_string()
}

fn with_override(entry: &Entry, path: &str) -> Env {
    let var = override_var(&entry.id);
    Env::with(&[(var.as_str(), path), ("PATH", "/usr/bin:/bin")])
}

#[test]
fn a_found_harness_with_a_version_is_ready() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let path = tool(home.root(), "omp", "omp/18.6.1", 0);
    let report = check_entry(&entry, &with_override(&entry, &path), None);
    assert!(report.ready);
    assert_eq!(report.id, "omp");
    assert_eq!(report.label, "Oh My Pi");
    assert_eq!(report.checks[0].name, "binary");
    assert_eq!(report.checks[0].detail, path);
    assert_eq!(
        report.checks[1],
        huddle_harness::check::CheckLine {
            name: "version".into(),
            ok: true,
            detail: "omp/18.6.1".into()
        }
    );
    assert!(report.flags_verified);
    assert_eq!(report.report_kind, "structured");
    assert_eq!(report.access, vec!["readonly", "exec", "write"]);
    assert!(report.resume);
    assert!(report.next_steps.is_empty());
    assert_eq!(report.checks.len(), 2);
}

#[test]
fn a_missing_binary_skips_the_version_and_tells_what_to_install() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let env = Env::with(&[("PATH", home.root().to_str().expect("utf8"))]);
    let report = check_entry(&entry, &env, None);
    assert!(!report.ready);
    assert!(!report.checks[0].ok);
    assert_eq!(report.checks[0].detail, "omp is not installed");
    assert_eq!(report.checks[1].detail, "not run: no binary");
    assert_eq!(report.next_steps, vec![entry.check.install_hint.clone()]);
}

#[test]
fn a_failing_version_probe_points_at_login() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let path = tool(home.root(), "omp", "boom", 1);
    let report = check_entry(&entry, &with_override(&entry, &path), None);
    assert!(!report.ready);
    assert!(!report.checks[1].ok);
    assert!(report.checks[1].detail.contains("(exit 1)"));
    assert_eq!(report.next_steps, vec![entry.check.login_hint.clone()]);
}

struct FakeSmoke(Result<String, String>);
impl SmokeRunner for FakeSmoke {
    fn smoke(&self, _entry: &Entry) -> Result<String, String> {
        self.0.clone()
    }
}

#[test]
fn a_smoke_run_joins_the_ready_rule_and_shows_its_line() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let path = tool(home.root(), "omp", "omp/18.6.1", 0);
    let env = with_override(&entry, &path);
    let ok = FakeSmoke(Ok(
        "ok: omp answered on zai/glm-5.3 (1 turn, $0.0001)".into()
    ));
    let report = check_entry(&entry, &env, Some(&ok));
    assert!(report.ready);
    assert_eq!(report.checks[2].name, "smoke");

    let bad = FakeSmoke(Err("crashed; run omp once and log in".into()));
    let report = check_entry(&entry, &env, Some(&bad));
    assert!(!report.ready);
    assert_eq!(report.checks[2].detail, "crashed; run omp once and log in");
}

#[test]
fn the_smoke_never_runs_without_a_binary() {
    struct NeverRun;
    impl SmokeRunner for NeverRun {
        fn smoke(&self, _: &Entry) -> Result<String, String> {
            panic!("must not run")
        }
    }
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let env = Env::with(&[("PATH", home.root().to_str().expect("utf8"))]);
    let report = check_entry(&entry, &env, Some(&NeverRun));
    assert_eq!(
        report.checks[2].detail,
        "not run: fix the lines above first"
    );
}

#[test]
fn unverified_flags_are_said_out_loud() {
    let home = TempHome::new();
    let entry = find("grok").expect("grok");
    let path = tool(home.root(), "grok", "grok 1.0", 0);
    let report = check_entry(&entry, &with_override(&entry, &path), None);
    assert!(!report.flags_verified);
    assert!(report.next_steps.iter().any(|s| s.contains("unverified")));
    let text = render_markdown(&report);
    assert!(text.contains("Flags: unverified until a smoke run"));
    assert!(text.contains("Report: plain text"));
}

#[test]
fn the_markdown_report_reads_as_specified() {
    let report = Report {
        id: "omp".into(),
        label: "Oh My Pi".into(),
        ready: false,
        state: State::NotInstalled,
        reason: "omp is not installed".into(),
        checks: vec![
            huddle_harness::check::CheckLine {
                name: "binary".into(),
                ok: false,
                detail: "omp is not installed".into(),
            },
            huddle_harness::check::CheckLine {
                name: "version".into(),
                ok: false,
                detail: "not run: no binary".into(),
            },
        ],
        flags_verified: true,
        report_kind: "checked".into(),
        resume: true,
        access: vec!["readonly".into(), "exec".into(), "write".into()],
        notes: vec!["a note".into()],
        next_steps: vec!["Install Oh My Pi and make sure `omp` is on PATH.".into()],
    };
    let expected = "# Oh My Pi (omp)\nStatus: not installed\nChecks:\n- binary: FAILED: omp is not installed\n- version: FAILED: not run: no binary\nFlags: checked\nReport: checked\nResume: yes\nAccess: readonly, exec, write\nNotes:\n- a note\nNext steps:\n- Install Oh My Pi and make sure `omp` is on PATH.\n";
    assert_eq!(render_markdown(&report), expected);
}

#[test]
fn every_builtin_entry_gets_a_report() {
    let home = TempHome::new();
    // A stand-in for the app-bundled ZCode CLI: without it the check would resolve the
    // entry through the app's fixed install paths and start the real app.
    let zcode_bin = tool(home.root(), "zcode", "zcode/1.0", 0);
    let env = Env::with(&[
        ("PATH", home.root().to_str().expect("utf8")),
        ("ZCODE_CLI", zcode_bin.as_str()),
    ]);
    let reports = check_all(&builtin(), &env);
    assert_eq!(reports.len(), builtin().len());
    let table = render_all_markdown(&reports);
    assert!(table.starts_with("| Harness | Status | Version or reason | Binary | Resume | Report | Access |\n|---|---|---|---|---|---|---|\n"));
    assert!(table.contains("| ZCode (zcode) | ready |"), "{table}");
    let old = ["needs", "attention", ""].join(" ");
    assert!(!table.contains(old.trim()), "{table}");
    let not_installed = table
        .lines()
        .find(|line| line.starts_with("Not installed ("))
        .expect("not installed line");
    assert!(not_installed.contains("omp"), "{not_installed}");
    assert!(not_installed.contains("grok"), "{not_installed}");
    let json: serde_json::Value =
        serde_json::from_str(&huddle_harness::check::render_all_json(&reports)).expect("json");
    assert_eq!(json.as_array().map(|a| a.len()), Some(reports.len()));
    let one: serde_json::Value = serde_json::from_str(&render_json(&reports[0])).expect("json");
    assert_eq!(one["id"], "amp");
    let zcode = reports
        .iter()
        .find(|report| report.id == "zcode")
        .expect("zcode report");
    assert!(
        zcode.checks[0].ok,
        "zcode binary check failed: {}",
        zcode.checks[0].detail
    );
    assert!(
        zcode.checks[0]
            .detail
            .starts_with(home.root().to_str().expect("utf8")),
        "zcode resolved outside the temp home: {}",
        zcode.checks[0].detail
    );
}

#[test]
fn a_version_probe_never_runs_in_the_callers_directory() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");
    let bin = home.root().join("probe-bin").join("omp");
    fs::create_dir_all(bin.parent().expect("parent")).expect("dir");
    write_executable(
        &bin,
        "#!/bin/sh\npwd > probe_cwd.txt\nprintf 'omp/18.6.1\\n'\n",
    )
    .expect("write");
    let report = {
        let var = override_var(&entry.id);
        let path = bin.display().to_string();
        let env = Env::with(&[
            (var.as_str(), path.as_str()),
            ("HOME", home.root().to_str().expect("utf8")),
            ("PATH", "/usr/bin:/bin"),
        ]);
        check_entry(&entry, &env, None)
    };
    let failed: Vec<String> = report
        .checks
        .iter()
        .filter(|line| !line.ok)
        .map(|line| format!("{}: {}", line.name, line.detail))
        .collect();
    assert!(failed.is_empty(), "failing checks: {failed:?}");
    assert!(
        home.root().join("probe_cwd.txt").exists(),
        "the probe runs in the env's HOME"
    );
    assert!(
        !Path::new("probe_cwd.txt").exists(),
        "the probe never runs in the caller's cwd"
    );
}

#[test]
fn x1_report_states_and_reasons() {
    let home = TempHome::new();
    let entry = find("omp").expect("omp");

    let ready = tool(home.root(), "omp", "omp/18.6.1", 0);
    let report = check_entry(&entry, &with_override(&entry, &ready), None);
    assert_eq!(report.state, State::Ready);
    assert_eq!(report.reason, "");

    let broken_path = home.root().join("broken/omp");
    fs::create_dir_all(broken_path.parent().expect("parent")).expect("dir");
    write_executable(
        &broken_path,
        "#!/bin/sh\necho 'please log in' 1>&2\necho more 1>&2\nexit 3\n",
    )
    .expect("write");
    let path = broken_path.display().to_string();
    let report = check_entry(&entry, &with_override(&entry, &path), None);
    assert_eq!(report.state, State::Broken);
    assert_eq!(report.reason, "please log in (exit 3)");
    assert!(report.checks[0].ok);
    assert!(!report.checks[1].ok);

    let empty_dir = home.root().join("empty");
    fs::create_dir_all(&empty_dir).expect("dir");
    let env = Env::with(&[("PATH", empty_dir.to_str().expect("utf8"))]);
    let report = check_entry(&entry, &env, None);
    assert_eq!(report.state, State::NotInstalled);
    assert_eq!(report.reason, "omp is not installed");
    assert!(!report.checks[0].ok);

    let wrapper_dir = home.root().join("wrapper");
    fs::create_dir_all(&wrapper_dir).expect("dir");
    write_executable(
        &wrapper_dir.join("omp"),
        "#!/bin/sh\necho 'omp: command not found' 1>&2\nexit 127\n",
    )
    .expect("write");
    let env = Env::with(&[("PATH", wrapper_dir.to_str().expect("utf8"))]);
    let report = check_entry(&entry, &env, None);
    assert_eq!(report.state, State::NotInstalled);
    assert_eq!(report.reason, "omp is not installed");

    let sleeper = home.root().join("sleeper/omp");
    fs::create_dir_all(sleeper.parent().expect("parent")).expect("dir");
    write_executable(&sleeper, "#!/bin/sh\nexec sleep 30\n").expect("write");
    let path = sleeper.display().to_string();
    let started = std::time::Instant::now();
    let report = check_entry(&entry, &with_override(&entry, &path), None);
    assert_eq!(report.state, State::Broken);
    assert_eq!(report.reason, "timed out after 10 s");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));

    let silent = tool(home.root(), "silent/omp", "", 0);
    let report = check_entry(&entry, &with_override(&entry, &silent), None);
    assert_eq!(report.state, State::Broken);
    assert_eq!(report.reason, "printed no version");
}

#[test]
fn x2_report_words_are_plain() {
    let home = TempHome::new();
    let kind_of = |id: &str| {
        let entry = find(id).expect("entry");
        let path = tool(home.root(), id, "v 1.0", 0);
        check_entry(&entry, &with_override(&entry, &path), None).report_kind
    };
    assert_eq!(kind_of("omp"), "structured");
    assert_eq!(kind_of("grok"), "plain text");
}

/// A report with the two check lines `check_entry` builds: binary and version.
fn hand(
    id: &str,
    label: &str,
    state: State,
    reason: &str,
    flags_verified: bool,
    resume: bool,
) -> Report {
    let binary = huddle_harness::check::CheckLine {
        name: "binary".into(),
        ok: state != State::NotInstalled,
        detail: if state == State::NotInstalled {
            format!("{id} is not installed")
        } else {
            format!("/bin/{id}")
        },
    };
    let version = huddle_harness::check::CheckLine {
        name: "version".into(),
        ok: state == State::Ready,
        detail: if state == State::Ready {
            format!("{id}/1.0")
        } else if state == State::Broken {
            reason.to_string()
        } else {
            "not run: no binary".into()
        },
    };
    Report {
        id: id.into(),
        label: label.into(),
        ready: state == State::Ready,
        state,
        reason: reason.into(),
        checks: vec![binary, version],
        flags_verified,
        report_kind: "structured".into(),
        resume,
        access: vec!["readonly".into()],
        notes: vec![],
        next_steps: vec![],
    }
}

#[test]
fn x21_table_lists_installed_first_then_names_the_rest() {
    let reports = vec![
        hand(
            "omp",
            "Oh My Pi",
            State::Broken,
            "please log in (exit 3)",
            false,
            false,
        ),
        hand("opencode", "OpenCode", State::Ready, "", true, true),
        hand(
            "codex",
            "Codex CLI",
            State::NotInstalled,
            "codex is not installed",
            false,
            false,
        ),
        hand(
            "pi",
            "Pi",
            State::NotInstalled,
            "pi is not installed",
            false,
            false,
        ),
    ];
    let text = render_all_markdown(&reports);
    assert_eq!(
        text.lines().next(),
        Some("| Harness | Status | Version or reason | Binary | Resume | Report | Access |")
    );
    let rows: Vec<&str> = text.lines().filter(|line| line.starts_with("| ")).collect();
    assert_eq!(rows.len(), 3, "{text}");
    assert_eq!(
        rows[0],
        "| Harness | Status | Version or reason | Binary | Resume | Report | Access |"
    );
    assert!(
        rows[1].starts_with("| OpenCode (opencode) | ready | opencode/1.0 | /bin/opencode | yes |"),
        "{}",
        rows[1]
    );
    assert!(
        rows[2].starts_with("| Oh My Pi (omp) | broken | please log in (exit 3) | /bin/omp | no |"),
        "{}",
        rows[2]
    );
    assert!(!rows[2].contains("FAILED:"), "{}", rows[2]);
    assert!(
        text.contains(
            "Flags not yet run by huddle: omp (run /huddle:setup <id> --smoke to prove them)"
        ),
        "{text}"
    );
    assert!(
        !text.contains("Flags not yet run by huddle: codex"),
        "{text}"
    );
    assert!(
        text.contains("Not installed (2): codex, pi. Details for one: /huddle:setup <id>"),
        "{text}"
    );
    assert!(
        !text
            .lines()
            .filter(|line| line.starts_with('|'))
            .any(|line| line.contains("| Codex CLI (codex) |") || line.contains("| Pi (pi) |")),
        "{text}"
    );
}

#[test]
fn x21_no_installed_harness_has_no_table() {
    let reports = vec![
        hand(
            "codex",
            "Codex CLI",
            State::NotInstalled,
            "codex is not installed",
            false,
            false,
        ),
        hand(
            "pi",
            "Pi",
            State::NotInstalled,
            "pi is not installed",
            false,
            false,
        ),
    ];
    let text = render_all_markdown(&reports);
    assert_eq!(
        text,
        "No harness is installed.\nNot installed (2): codex, pi. Details for one: /huddle:setup <id>\n"
    );
}
