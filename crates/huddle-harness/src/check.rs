//! The readiness report `/huddle:setup` prints: one object per harness, rendered as Markdown
//! or JSON.

use crate::locate::{Located, locate};
use crate::runner::{RunCtx, new_session_key, run_turn};
use crate::table::{Access, Brief, Entry, ReportKind, RunStats, SessionRef};
use huddle_config::env::Env;
use huddle_config::files::{DIR_MODE, create_dir};
use huddle_procs::stream::{VERSION_TIMEOUT, VersionProbe};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct CheckLine {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// What the checks say about a harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    /// The binary starts and a check fails.
    Broken,
    /// The binary cannot be started, or a wrapper around it exits 127.
    NotInstalled,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Report {
    pub id: String,
    pub label: String,
    pub ready: bool,
    pub state: State,
    /// Empty when ready; else the first failing check's own words.
    pub reason: String,
    pub checks: Vec<CheckLine>,
    pub flags_verified: bool,
    /// "structured", "extracted" or "plain text".
    pub report_kind: String,
    pub resume: bool,
    /// "readonly", "exec", "write", in table order.
    pub access: Vec<String>,
    pub notes: Vec<String>,
    pub next_steps: Vec<String>,
}

/// One real, cheap model call.
pub trait SmokeRunner {
    fn smoke(&self, entry: &Entry) -> Result<String, String>;
}

/// The wall clock of one smoke run: a cold first start plus one short answer.
pub const SMOKE_TIMEOUT: Duration = Duration::from_millis(120_000);

/// The prompt the smoke run sends: the harness answers with the one word "ok".
pub const SMOKE_PROMPT: &str = "This is a check that you run. Use no tools. End at once with a report whose summary is the one word \"ok\", with no files and no open items.";

/// One smoke run in a throwaway directory, on the user's own login.
pub struct TurnSmoke<'a> {
    pub env: &'a Env,
    /// A throwaway directory: the cwd of the smoke run and where its logs go (`<dir>/<id>`).
    pub dir: PathBuf,
}

impl SmokeRunner for TurnSmoke<'_> {
    fn smoke(&self, entry: &Entry) -> Result<String, String> {
        let hint = |reason: String| {
            format!(
                "{reason}; run {} once and log in / configure it; huddle uses it as it is",
                entry.id
            )
        };
        let work = self.dir.join(&entry.id);
        create_dir(&work, DIR_MODE)
            .map_err(|err| hint(format!("cannot make {}: {err}", work.display())))?;
        let key = new_session_key().map_err(|err| hint(err.to_string()))?;
        let access = if entry.run.accepted_access().contains(&Access::Readonly) {
            Access::Readonly
        } else {
            Access::Write
        };
        let brief = Brief {
            prompt: SMOKE_PROMPT.to_string(),
            access,
            effort: None,
            session: SessionRef::New { key },
        };
        let log_dir = work.join("logs");
        let mut ctx = RunCtx::new(self.env, work, log_dir);
        ctx.timeout = Some(SMOKE_TIMEOUT);
        match run_turn(entry, &brief, &ctx) {
            Err(error) => Err(hint(error.to_string())),
            Ok(outcome) => match outcome.failure {
                Some(text) => Err(hint(text)),
                None => Ok(answered(entry, &outcome.stats)),
            },
        }
    }
}

/// The success line: which harness answered, with its own numbers when it reports any.
fn answered(entry: &Entry, stats: &RunStats) -> String {
    if stats.turns == 0 {
        return format!("ok: {} answered", entry.id);
    }
    let on = match &stats.model {
        Some(model) => format!(" on {model}"),
        None => String::new(),
    };
    let turns = if stats.turns == 1 { "turn" } else { "turns" };
    let cost = if stats.cost_usd < 1.0 {
        format!("{:.4}", stats.cost_usd)
    } else {
        format!("{:.2}", stats.cost_usd)
    };
    format!(
        "ok: {} answered{} ({}'s own numbers: {} {}, ${})",
        entry.id, on, entry.id, stats.turns, turns, cost
    )
}

/// Runs the cheap checks in order: binary, version, then the smoke run when one is wired.
/// The binary is chosen by `locate`, which probes the version with the harness env, never the
/// caller's whole environment, and in the env's HOME, never the caller's directory.
pub fn check_entry(entry: &Entry, env: &Env, smoke: Option<&dyn SmokeRunner>) -> Report {
    let (binary_line, version_line, mut state, mut reason) = match locate(entry, env) {
        Located::NotInstalled { name } => {
            let reason = format!("{name} is not installed");
            (
                failed_binary(&reason),
                not_run("no binary"),
                State::NotInstalled,
                reason,
            )
        }
        Located::Unusable(error) => {
            let reason = error.to_string();
            (
                failed_binary(&reason),
                not_run("no binary"),
                State::NotInstalled,
                reason,
            )
        }
        Located::Chosen { resolved, probe } => {
            let binary = CheckLine {
                name: "binary".into(),
                ok: true,
                detail: resolved.path.display().to_string(),
            };
            match probe_reason(&probe) {
                None => (binary, version_ok(&probe), State::Ready, String::new()),
                Some(reason) => (
                    binary,
                    CheckLine {
                        name: "version".into(),
                        ok: false,
                        detail: reason.clone(),
                    },
                    State::Broken,
                    reason,
                ),
            }
        }
    };
    let smoke_line = smoke.map(|runner| {
        if binary_line.ok && version_line.ok {
            match runner.smoke(entry) {
                Ok(text) => CheckLine {
                    name: "smoke".into(),
                    ok: true,
                    detail: text,
                },
                Err(text) => CheckLine {
                    name: "smoke".into(),
                    ok: false,
                    detail: text,
                },
            }
        } else {
            CheckLine {
                name: "smoke".into(),
                ok: false,
                detail: "not run: fix the lines above first".into(),
            }
        }
    });
    let smoke_ok = match &smoke_line {
        Some(line) => line.ok,
        None => true,
    };
    let ready = binary_line.ok && version_line.ok && smoke_ok;
    if let Some(line) = smoke_line
        .as_ref()
        .filter(|line| !line.ok && state == State::Ready)
    {
        state = State::Broken;
        reason = line.detail.lines().next().unwrap_or_default().to_string();
    }
    let next_steps = next_steps(entry, &binary_line, &version_line, smoke_line.as_ref());
    let mut checks = vec![binary_line, version_line];
    if let Some(line) = &smoke_line {
        checks.push(line.clone());
    }
    Report {
        id: entry.id.clone(),
        label: entry.label.clone(),
        ready,
        state,
        reason,
        checks,
        flags_verified: entry.check.verified,
        report_kind: report_kind_word(&entry.caps.report).to_string(),
        resume: !entry.run.session.resume.is_empty(),
        access: entry
            .run
            .accepted_access()
            .into_iter()
            .map(|level| level.as_str().to_string())
            .collect(),
        notes: entry.caps.notes.clone(),
        next_steps,
    }
}

fn failed_binary(reason: &str) -> CheckLine {
    CheckLine {
        name: "binary".into(),
        ok: false,
        detail: reason.to_string(),
    }
}

fn not_run(why: &str) -> CheckLine {
    CheckLine {
        name: "version".into(),
        ok: false,
        detail: format!("not run: {why}"),
    }
}

fn version_ok(probe: &VersionProbe) -> CheckLine {
    let detail = match probe {
        VersionProbe::Ran { first_line } => first_line.clone(),
        _ => String::new(),
    };
    CheckLine {
        name: "version".into(),
        ok: true,
        detail,
    }
}

/// Why a probe is not a good version: the tool's own first error line with its exit code, the
/// timeout, an empty answer, or the spawn error. None when the tool printed a version.
fn probe_reason(probe: &VersionProbe) -> Option<String> {
    match probe {
        VersionProbe::Ran { first_line } if first_line.is_empty() => {
            Some("printed no version".to_string())
        }
        VersionProbe::Ran { .. } => None,
        VersionProbe::Failed {
            code,
            signal,
            stderr_line,
        } => {
            let how = match (code, signal) {
                (Some(code), _) => format!("exit {code}"),
                (None, Some(signal)) => format!("signal {signal}"),
                (None, None) => "no exit code".to_string(),
            };
            let said = if stderr_line.is_empty() {
                "failed with no message"
            } else {
                stderr_line
            };
            Some(format!("{said} ({how})"))
        }
        VersionProbe::NotStarted { message, .. } => Some(message.clone()),
        VersionProbe::TimedOut => Some(format!("timed out after {} s", VERSION_TIMEOUT.as_secs())),
    }
}

/// Every entry, no smoke run.
pub fn check_all(entries: &[Entry], env: &Env) -> Vec<Report> {
    entries
        .iter()
        .map(|entry| check_entry(entry, env, None))
        .collect()
}

/// Install and login hints for the failing checks, then the unverified-flags notice.
fn next_steps(
    entry: &Entry,
    binary: &CheckLine,
    version: &CheckLine,
    smoke: Option<&CheckLine>,
) -> Vec<String> {
    let mut steps = Vec::new();
    if !binary.ok {
        steps.push(entry.check.install_hint.clone());
    }
    if binary.ok && !version.ok && !steps.contains(&entry.check.login_hint) {
        steps.push(entry.check.login_hint.clone());
    }
    if let Some(line) = smoke
        && !line.ok
        && !steps.contains(&entry.check.login_hint)
    {
        steps.push(entry.check.login_hint.clone());
    }
    if !entry.check.verified {
        steps.push(format!(
            "Flags for {} come from a table of CLI options and are unverified: run /huddle:setup {} --smoke to prove them.",
            entry.label, entry.id
        ));
    }
    steps
}

fn report_kind_word(kind: &ReportKind) -> &'static str {
    match kind {
        ReportKind::Checked => "structured",
        ReportKind::Extracted => "extracted",
        ReportKind::FreeText => "plain text",
    }
}

fn status_word(state: State) -> &'static str {
    match state {
        State::Ready => "ready",
        State::Broken => "broken",
        State::NotInstalled => "not installed",
    }
}

/// A check cell: the detail, or `FAILED:` before it when the check failed.
fn cell(line: &CheckLine) -> String {
    if line.ok {
        line.detail.clone()
    } else {
        format!("FAILED: {}", line.detail)
    }
}

pub fn render_markdown(report: &Report) -> String {
    let mut text = format!("# {} ({})\n", report.label, report.id);
    text.push_str(&format!("Status: {}\n", status_word(report.state)));
    text.push_str("Checks:\n");
    for line in &report.checks {
        text.push_str(&format!("- {}: {}\n", line.name, cell(line)));
    }
    text.push_str(if report.flags_verified {
        "Flags: checked\n"
    } else {
        "Flags: unverified until a smoke run\n"
    });
    text.push_str(&format!("Report: {}\n", report.report_kind));
    text.push_str(if report.resume {
        "Resume: yes\n"
    } else {
        "Resume: no\n"
    });
    text.push_str(&format!("Access: {}\n", report.access.join(", ")));
    if !report.notes.is_empty() {
        text.push_str("Notes:\n");
        for note in &report.notes {
            text.push_str(&format!("- {note}\n"));
        }
    }
    if !report.next_steps.is_empty() {
        text.push_str("Next steps:\n");
        for step in &report.next_steps {
            text.push_str(&format!("- {step}\n"));
        }
    }
    text
}

/// The installed harnesses as one Markdown table, ready first and then broken with the reason,
/// followed by the unverified-flags line and one line naming the harnesses that are not
/// installed. With no installed harness the table gives way to one plain line.
pub fn render_all_markdown(reports: &[Report]) -> String {
    let installed: Vec<&Report> = reports
        .iter()
        .filter(|report| report.state != State::NotInstalled)
        .collect();
    let mut text = String::new();
    if installed.is_empty() {
        text.push_str("No harness is installed.\n");
    } else {
        text.push_str(
            "| Harness | Status | Version or reason | Binary | Resume | Report | Access |\n\
             |---|---|---|---|---|---|---|\n",
        );
        for order in [State::Ready, State::Broken] {
            for report in installed.iter().filter(|report| report.state == order) {
                let version_or_reason = if report.state == State::Ready {
                    report.checks[1].detail.clone()
                } else {
                    report.reason.clone()
                };
                text.push_str(&format!(
                    "| {} ({}) | {} | {} | {} | {} | {} | {} |\n",
                    report.label,
                    report.id,
                    status_word(report.state),
                    version_or_reason,
                    cell(&report.checks[0]),
                    if report.resume { "yes" } else { "no" },
                    report.report_kind,
                    report.access.join(", ")
                ));
            }
        }
    }
    let unverified: Vec<&str> = installed
        .iter()
        .filter(|report| !report.flags_verified)
        .map(|report| report.id.as_str())
        .collect();
    if !unverified.is_empty() {
        text.push_str(&format!(
            "Flags not yet run by huddle: {} (run /huddle:setup <id> --smoke to prove them)\n",
            unverified.join(", ")
        ));
    }
    let missing: Vec<&str> = reports
        .iter()
        .filter(|report| report.state == State::NotInstalled)
        .map(|report| report.id.as_str())
        .collect();
    if !missing.is_empty() {
        text.push_str(&format!(
            "Not installed ({}): {}. Details for one: /huddle:setup <id>\n",
            missing.len(),
            missing.join(", ")
        ));
    }
    text
}

/// The struct holds only strings, bools and vectors, so serialization cannot fail.
pub fn render_json(report: &Report) -> String {
    serde_json::to_string_pretty(report).unwrap_or_default()
}

pub fn render_all_json(reports: &[Report]) -> String {
    serde_json::to_string_pretty(reports).unwrap_or_default()
}
