//! A provider's model pick: the id rule and the one path that applies a pick. The
//! `huddle provider <p> models` word and the dashboard's picker both call it. An id is never
//! echoed: it may be a pasted key.

use huddle_catalog::models::{base_id, claims, info_of, models_for};
use huddle_catalog::providers::Provider;
use huddle_config::models_file;
pub use huddle_config::models_file::MAX_ID_BYTES;
use huddle_config::paths::Paths;

use crate::agent_files::{self, AgentChange};
use crate::model_entries;

/// The 1-based place of the first id a pick refused. It never holds the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdRefused {
    pub place: usize,
}

impl IdRefused {
    /// The refusal as the command prints it.
    pub fn line(&self, provider: &Provider) -> String {
        format!(
            "id {} is not a {} model id (ids start with {})",
            self.place,
            provider.display,
            provider.model_prefixes.join(" or ")
        )
    }
}

/// What applying a pick did. `lines` are the lines to show, in order. `set_up` is whether the
/// provider is enabled; it is false too when the choice could not be saved, the one failure
/// that comes before that check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickOutcome {
    pub lines: Vec<String>,
    pub changed: bool,
    pub failed: bool,
    pub set_up: bool,
}

/// Checks every id as models.toml does and against the lane's prefixes, and gives each as the
/// provider's own id (`glm-5.4[1m]` is stored as `glm-5.4`). A refused id is named by its place.
pub fn checked_ids(provider: &Provider, ids: &[String]) -> Result<Vec<String>, IdRefused> {
    let mut out = Vec::new();
    for (place, id) in ids.iter().enumerate() {
        if !safe_id(id) || !claims(provider, id) {
            return Err(IdRefused { place: place + 1 });
        }
        out.push(info_of(provider, id).id);
    }
    Ok(out)
}

/// Whether a typed id is safe to store and to name a file by: the whole id is at most 128 bytes,
/// and the id without one trailing `[1m]` is 1 or more bytes of `A-Z a-z 0-9 . _ -`, does not
/// start with a dot and holds no `..`.
pub fn safe_id(id: &str) -> bool {
    let base = base_id(id);
    id.len() <= MAX_ID_BYTES
        && !base.is_empty()
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !base.starts_with('.')
        && !base.contains("..")
}

/// Stores the pick, then, when the provider is set up, makes `/model` and the agent files
/// follow it. A provider not set up keeps the pick for its setup.
pub fn apply_pick(
    paths: &Paths,
    provider: &'static Provider,
    current: Option<&[String]>,
    next: &[String],
) -> PickOutcome {
    let before: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    if let Err(error) = models_file::set_chosen(&paths.config_dir, provider.id, next) {
        return PickOutcome {
            lines: vec![format!("could not save the choice: {error}")],
            failed: true,
            ..PickOutcome::default()
        };
    }
    let enabled = huddle_config::providers_file::read_enabled(&paths.config_dir, &[provider.id])
        .unwrap_or_default();
    if enabled.iter().all(|id| id != provider.id) {
        return PickOutcome {
            lines: vec![format!(
                "{} is not set up; {}setup shows the pick in /model.",
                provider.id, provider.slash
            )],
            changed: before != next,
            ..PickOutcome::default()
        };
    }
    let mut lines = Vec::new();
    let mut failed = false;
    let mut changed = before != next;
    match model_entries::apply(paths, provider) {
        Ok(outcome) => {
            changed |= outcome.changed;
            lines.extend(outcome.lines);
        }
        Err(error) => {
            failed = true;
            lines.push(format!("could not update settings.json: {error}"));
        }
    }
    match agent_files::sync_provider(paths, provider) {
        Ok(AgentChange { done, kept }) => {
            if !done.is_empty() {
                lines.push(format!("agents: {}", done.join(", ")));
            }
            lines.extend(
                kept.iter()
                    .map(|name| format!("{name} exists and is not huddle's; left as it is")),
            );
        }
        Err(error) => {
            failed = true;
            lines.push(format!("could not write the agents: {error}"));
        }
    }
    if changed && !failed {
        lines.push("Restart Claude Code to see the change in /model.".to_owned());
    }
    PickOutcome {
        lines,
        changed,
        failed,
        set_up: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_catalog::providers::{provider_by_id, providers};
    use huddle_config::env::Env;
    use huddle_testkit::temp_home::TempHome;

    fn kimi() -> &'static Provider {
        provider_by_id("kimi").expect("kimi")
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn paths_of(home: &TempHome) -> Paths {
        let root = home.root().to_string_lossy().into_owned();
        Paths::from_env(&Env::with(&[("HOME", root.as_str())])).expect("paths")
    }

    #[test]
    fn x244_apply_pick_writes_the_choice_settings_and_agents() {
        let home = TempHome::new();
        let paths = paths_of(&home);
        huddle_config::providers_file::set_enabled(&paths.config_dir, "kimi", true)
            .expect("enable");
        let next = strings(&["kimi-k3", "kimi-k9"]);
        let outcome = apply_pick(&paths, kimi(), None, &next);
        assert!(
            outcome.set_up && outcome.changed && !outcome.failed,
            "{outcome:?}"
        );
        assert_eq!(
            huddle_config::models_file::chosen(&paths.config_dir, "kimi").expect("models"),
            Some(next.clone())
        );
        let settings =
            std::fs::read_to_string(paths.claude_dir.join("settings.json")).expect("settings");
        assert!(settings.contains("kimi-k9"), "{settings}");
        assert!(paths.claude_dir.join("agents/kimi-k9.md").is_file());
        assert!(
            outcome
                .lines
                .iter()
                .any(|l| l == "agents: kimi-k3, kimi-k9"),
            "{outcome:?}"
        );
        assert_eq!(
            outcome.lines.last().map(String::as_str),
            Some("Restart Claude Code to see the change in /model.")
        );

        let again = apply_pick(&paths, kimi(), Some(&next), &next);
        assert!(again.set_up && !again.changed && !again.failed, "{again:?}");
        assert!(
            again.lines.iter().all(|l| !l.starts_with("Restart")),
            "{again:?}"
        );
    }

    #[test]
    fn x244_a_provider_not_set_up_keeps_the_pick_only() {
        let home = TempHome::new();
        let paths = paths_of(&home);
        let next = strings(&["kimi-k9"]);
        let outcome = apply_pick(&paths, kimi(), None, &next);
        assert!(!outcome.set_up && !outcome.failed, "{outcome:?}");
        assert_eq!(
            outcome.lines,
            strings(&["kimi is not set up; /huddle:kimi:setup shows the pick in /model."])
        );
        assert_eq!(
            huddle_config::models_file::chosen(&paths.config_dir, "kimi").expect("models"),
            Some(next)
        );
        assert!(!paths.claude_dir.join("settings.json").exists());
        assert!(!paths.claude_dir.join("agents").exists());
    }

    #[test]
    fn x244_a_refused_id_names_its_place_not_the_id() {
        let pasted = "sk-paste-of-a-secret-key-1234";
        let refused =
            checked_ids(kimi(), &strings(&["kimi-k3", "kimi-k9", pasted])).expect_err("refused");
        assert_eq!(refused, IdRefused { place: 3 });
        let line = refused.line(kimi());
        assert_eq!(
            line,
            "id 3 is not a Moonshot Kimi model id (ids start with kimi-)"
        );
        assert!(!line.contains(pasted));
        let zai = provider_by_id("zai").expect("zai");
        assert_eq!(
            checked_ids(zai, &strings(&["glm-5.4[1m]"])),
            Ok(strings(&["glm-5.4"]))
        );
    }

    #[test]
    fn x244_claude_ids_are_never_claimed() {
        for provider in providers() {
            assert_eq!(
                checked_ids(provider, &strings(&["claude-sonnet-4"])),
                Err(IdRefused { place: 1 }),
                "{}",
                provider.id
            );
        }
    }

    #[test]
    fn x241_a_long_id_with_its_suffix_is_refused_without_echo() {
        let at_cap = format!("kimi-{}[1m]", "x".repeat(MAX_ID_BYTES - 9));
        assert_eq!(at_cap.len(), MAX_ID_BYTES);
        assert!(safe_id(&at_cap));
        let over = format!("kimi-{}[1m]", "x".repeat(MAX_ID_BYTES - 8));
        assert!(!safe_id(&over));
        let refused = checked_ids(kimi(), &strings(&["kimi-k3", &over])).expect_err("refused");
        assert!(!refused.line(kimi()).contains(&over));
    }
}
