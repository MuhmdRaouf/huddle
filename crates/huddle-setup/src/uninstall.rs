//! The uninstall work: every set-up provider's remove, the settings undo, the router stop, the MCP
//! token, the managed agent files, then huddle's own folders. Each step reports a line; a step's
//! failure never stops the rest.

use std::path::Path;
use std::process::Command;

use huddle_catalog::providers::provider_ids;
use huddle_config::env::Env;
use huddle_config::paths::{DEFAULT_ROUTER_PORT, Paths};
use huddle_config::providers_file::read_enabled;

use crate::agent_files::remove_managed;
use crate::erase::{self, Erased};
use crate::settings;
use crate::undo::{UndoOutcome, undo_for_port};
use crate::user_bin_link;

/// The lines one uninstall says, in the order the steps ran.
pub struct UninstallReport {
    pub lines: Vec<String>,
}

/// The last line of a run that changed something: open sessions still hold the proxy setting the
/// undo took out, or still point at the router this run stopped.
pub const RESTART_LINE: &str =
    "Restart Claude Code: open sessions still point at the stopped router.";

/// Runs the steps in this order: each set-up provider's remove, the settings undo, the router
/// stop, the MCP token, the agent files, huddle's folders. The undo removes the install ledger
/// before the stop, so no hook starts a router after the stop has looked, and a router a hook
/// started just before exits without writing anything. Each step's failure is reported in
/// `lines` and the rest still run.
pub fn run(env: &Env, paths: &Paths, exe: &Path) -> UninstallReport {
    let router_port = huddle_config::paths::router_port(env).unwrap_or(DEFAULT_ROUTER_PORT);
    let mut lines = Vec::new();
    // No providers file (or an unreadable one) means nothing was ever set up.
    let enabled = read_enabled(&paths.config_dir, &provider_ids()).unwrap_or_default();
    let mut unremoved_provider = None;
    for id in &enabled {
        match Command::new(exe)
            .args(["provider", id.as_str(), "remove"])
            .output()
        {
            Ok(out) if out.status.success() => lines.push(format!("removed {id}")),
            Ok(out) => {
                unremoved_provider.get_or_insert(id.clone());
                lines.push(format!(
                    "could not remove {id}: {}",
                    first_line(&out.stderr)
                ));
            }
            Err(error) => {
                unremoved_provider.get_or_insert(id.clone());
                lines.push(format!("could not remove {id}: {error}"));
            }
        }
    }

    // The state folder holds the ledger and the pristine copy: it stays while the settings are
    // not restored, so a retry still has what it needs.
    let mut settings_restored = true;
    // The settings undo touched keys at least one session still holds.
    let mut settings_changed = false;
    // The ledger goes with the settings undo, so the link is read and removed first.
    match settings::user_bin_link_recorded(paths) {
        Ok(true) => match user_bin_link::remove_if_ours(paths) {
            Ok(true) => lines.push("removed ~/.local/bin/huddle".to_string()),
            Ok(false) => {}
            Err(error) => lines.push(format!("could not remove ~/.local/bin/huddle: {error}")),
        },
        Ok(false) => {}
        Err(error) => {
            settings_restored = false;
            lines.push(format!("could not read the install ledger: {error}"));
        }
    }

    match undo_for_port(paths, router_port) {
        Ok(UndoOutcome::Nothing) => {
            lines.push("nothing to undo in settings.json".to_string());
        }
        Ok(UndoOutcome::Restored { exact: true }) => {
            settings_changed = true;
            lines.push("restored settings.json".to_string());
        }
        Ok(UndoOutcome::Restored { exact: false }) => {
            settings_changed = true;
            lines.push("removed huddle's keys from settings.json".to_string());
        }
        Ok(UndoOutcome::NotOurs) => {
            lines.push("settings.json no longer points at huddle-router; left it alone".to_string())
        }
        Err(error) => {
            settings_restored = false;
            lines.push(format!("could not undo settings.json: {error}"));
        }
    }

    let mut router_stopped = true;
    let mut stopped_a_router = false;
    match Command::new(exe).args(["router", "stop"]).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if stdout.contains("not running") {
                // The router was already down: nothing to undo there.
            } else if out.status.success() {
                stopped_a_router = true;
                lines.push("stopped huddle-router".to_string());
            } else {
                router_stopped = false;
                lines.push(format!(
                    "could not stop huddle-router: {}",
                    first_line(&out.stderr)
                ));
            }
        }
        Err(error) => {
            router_stopped = false;
            lines.push(format!("could not stop huddle-router: {error}"));
        }
    }

    let token = huddle_config::mcp_token::token_path(paths);
    match std::fs::remove_file(&token) {
        Ok(()) => lines.push("removed the MCP token".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => lines.push(format!("could not remove the MCP token: {error}")),
    }

    if let Err(error) = remove_managed(paths) {
        lines.push(format!("could not remove the agent files: {error}"));
    }

    let folders = erase::folders(paths);
    for dir in folders.iter().cloned() {
        let held = if dir == paths.config_dir {
            unremoved_provider
                .as_ref()
                .map(|id| format!("{id} was not removed; providers.toml stays for a retry"))
        } else if dir == paths.state_dir && !settings_restored {
            Some("settings.json is not restored; the ledger stays for a retry".to_string())
        } else if !router_stopped
            && [&paths.state_dir, &paths.run_dir, &paths.data_dir].contains(&&dir)
        {
            Some("huddle-router is still running".to_string())
        } else {
            None
        };
        if let Some(reason) = held {
            lines.push(format!("left in place: {} ({reason})", dir.display()));
            continue;
        }
        match erase::erase(paths, &dir) {
            Erased::Removed => lines.push(format!("removed {}", dir.display())),
            Erased::Absent => {}
            // A folder inside another one this run deletes goes with it: no line of its own.
            Erased::LeftInPlace(_) if erase::is_inside_a_deleted(paths, &dir, &folders) => {}
            Erased::LeftInPlace(reason) => {
                lines.push(format!("left in place: {} ({reason})", dir.display()));
            }
        }
    }

    // A run that touched settings.json or stopped the router leaves every open session pointing
    // at the old state: the restart line closes the report.
    if settings_changed || stopped_a_router {
        lines.push(RESTART_LINE.to_owned());
    }

    UninstallReport { lines }
}

/// The first line of a command's stderr; empty when the stderr is empty.
fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}
