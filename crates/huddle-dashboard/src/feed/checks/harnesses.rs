//! The harness table the dashboard shows: the rows `/huddle:setup` prints.

use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_harness::check::{Report, State, check_all};
use huddle_harness::entries::builtin;
use huddle_harness::search_path::{read_login_path, with_search_path};
use huddle_harness::user_entries::all_entries;
use std::sync::OnceLock;

use super::Phase;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    Broken,
    NotInstalled,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HarnessRow {
    pub id: String,
    pub name: String,
    pub status: Status,
    pub bin: String,
    pub version: String,
    pub flags: &'static str,
    pub report: String,
    pub access: Vec<String>,
    /// The first line of the error that stops a harness from starting; empty otherwise.
    pub why: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct HarnessesReport {
    pub state: Phase,
    /// When the table was last checked, in ms since the epoch.
    pub checked_ms: u64,
    pub rows: Vec<HarnessRow>,
}

/// One row from a harness's readiness report. The report's state decides the status; `why` is
/// the report's reason for a broken harness.
pub fn row(report: &Report) -> HarnessRow {
    let detail_of = |name: &str| {
        report
            .checks
            .iter()
            .find(|line| line.name == name && line.ok)
            .map(|line| line.detail.clone())
    };
    let bin = detail_of("binary");
    let version = detail_of("version");
    let status = match report.state {
        State::Ready => Status::Ready,
        State::Broken => Status::Broken,
        State::NotInstalled => Status::NotInstalled,
    };
    let why = match status {
        Status::Broken => report.reason.lines().next().unwrap_or_default().to_owned(),
        Status::Ready | Status::NotInstalled => String::new(),
    };
    HarnessRow {
        id: report.id.clone(),
        name: report.label.clone(),
        status,
        bin: bin.unwrap_or_default(),
        version: version.unwrap_or_default(),
        flags: if report.flags_verified {
            "checked"
        } else {
            "unverified"
        },
        report: report.report_kind.clone(),
        access: report.access.clone(),
        why,
    }
}

/// The harness check as a closure. The login shell is read once, on the first read (a blocking
/// thread, not the caller building the reader), and every read searches its folders first.
pub fn reader(env: &Env, paths: &Paths) -> impl Fn() -> HarnessesReport + Send + Sync + 'static {
    let starter = env.clone();
    let searched = OnceLock::new();
    let paths = paths.clone();
    move || {
        let env = searched
            .get_or_init(|| with_search_path(&starter, read_login_path(&starter).as_deref()));
        read(env, &paths)
    }
}

/// Checks every harness, builtin then user entries, with no smoke run. Each version probe is
/// capped by the harness crate's own timeout, so one hung binary cannot hold the page. An
/// unreadable `harnesses.toml` leaves the builtin table.
pub fn read(env: &Env, paths: &Paths) -> HarnessesReport {
    let entries =
        all_entries(&paths.config_dir.join("harnesses.toml")).unwrap_or_else(|_| builtin());
    HarnessesReport {
        state: Phase::Ready,
        checked_ms: huddle_config::clock::now_ms(),
        rows: check_all(&entries, env).iter().map(row).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_harness::check::{CheckLine, State};
    use huddle_testkit::temp_home::TempHome;

    fn line(name: &str, ok: bool, detail: &str) -> CheckLine {
        CheckLine {
            name: name.into(),
            ok,
            detail: detail.into(),
        }
    }

    fn report(binary: CheckLine, version: CheckLine) -> Report {
        let ready = binary.ok && version.ok;
        let state = match (binary.ok, ready) {
            (false, _) => State::NotInstalled,
            (true, true) => State::Ready,
            (true, false) => State::Broken,
        };
        let reason = [&binary, &version]
            .into_iter()
            .find(|line| !line.ok)
            .map(|line| line.detail.clone())
            .unwrap_or_default();
        Report {
            id: "codex".into(),
            label: "Codex CLI".into(),
            ready,
            state,
            reason,
            checks: vec![binary, version],
            flags_verified: true,
            report_kind: "extracted".into(),
            resume: true,
            access: vec!["readonly".into(), "write".into()],
            notes: Vec::new(),
            next_steps: Vec::new(),
        }
    }

    #[test]
    fn a_ready_harness_carries_its_binary_version_flags_and_access() {
        let r = report(
            line("binary", true, "/usr/bin/codex"),
            line("version", true, "codex 1.2.3"),
        );
        assert_eq!(
            row(&r),
            HarnessRow {
                id: "codex".into(),
                name: "Codex CLI".into(),
                status: Status::Ready,
                bin: "/usr/bin/codex".into(),
                version: "codex 1.2.3".into(),
                flags: "checked",
                report: "extracted".into(),
                access: vec!["readonly".into(), "write".into()],
                why: String::new(),
            }
        );
    }

    #[test]
    fn x2_states_follow_the_report() {
        let missing = row(&report(
            line("binary", false, "codex is not installed"),
            line("version", false, "not run: no binary"),
        ));
        assert_eq!(missing.status, Status::NotInstalled);
        assert_eq!(missing.why, "");
        assert_eq!((missing.bin.as_str(), missing.version.as_str()), ("", ""));
        let failing = row(&report(
            line("binary", true, "/usr/bin/codex"),
            line(
                "version",
                false,
                "command failed: codex --version\nsecond line",
            ),
        ));
        assert_eq!(failing.status, Status::Broken);
        assert_eq!(failing.why, "command failed: codex --version");
        assert_eq!(failing.bin, "/usr/bin/codex");
        assert_eq!(failing.version, "");
        let ready = row(&report(
            line("binary", true, "/usr/bin/codex"),
            line("version", true, "codex 1"),
        ));
        assert_eq!(ready.status, Status::Ready);
        assert_eq!(ready.why, "");
        let json =
            serde_json::to_string(&[missing.status, failing.status, ready.status]).expect("json");
        assert_eq!(json, r#"["not_installed","broken","ready"]"#);
    }

    #[test]
    fn unverified_flags_say_so() {
        let mut r = report(line("binary", true, "/b"), line("version", true, "v"));
        r.flags_verified = false;
        assert_eq!(row(&r).flags, "unverified");
    }

    #[test]
    fn a_machine_with_an_empty_path_lists_the_table_and_finds_no_path_only_harness() {
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let env = Env::with(&[("HOME", root.as_str()), ("PATH", "")]);
        let paths = Paths::from_env(&env).expect("paths");
        let report = read(&env, &paths);
        assert_eq!(report.state, Phase::Ready);
        assert!(report.rows.len() >= 5, "{} rows", report.rows.len());
        // Some entries also try fixed install paths on the real disk, so pin one that does not.
        let codex = report.rows.iter().find(|r| r.id == "codex").expect("codex");
        assert_eq!(codex.status, Status::NotInstalled);
    }

    #[test]
    fn s15_building_the_reader_does_not_run_the_login_shell() {
        let home = TempHome::new();
        let root = home.root().display().to_string();
        let shell = home.root().join("login-shell");
        let ran = home.root().join("login-shell-ran");
        huddle_testkit::script::write_executable(
            &shell,
            &format!("#!/bin/sh\n: > '{}'\nprintf %s /usr/bin\n", ran.display()),
        )
        .expect("shell");
        let shell = shell.display().to_string();
        let env = Env::with(&[
            ("HOME", root.as_str()),
            ("PATH", ""),
            ("SHELL", shell.as_str()),
        ]);
        let paths = Paths::from_env(&env).expect("paths");
        let read = reader(&env, &paths);
        // The daemon builds the reader on its async engine; the shell runs on the first read,
        // which the cache makes on a blocking thread.
        assert!(
            !ran.exists(),
            "the login shell ran while the reader was built"
        );
        let _ = read();
        assert!(ran.exists(), "the first read runs the login shell");
    }
}
