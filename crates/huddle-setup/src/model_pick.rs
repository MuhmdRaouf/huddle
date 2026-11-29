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

/// Ids that passed `checked_ids`, each as the provider's own id. Only `checked_ids` builds one,
/// so `apply_pick` never stores an id that was not checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedIds(Vec<String>);

impl CheckedIds {
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<String> {
        self.0
    }
}

/// Where a pick ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickState {
    /// The pick is stored, and `/model` and the agent files follow it.
    Applied,
    /// The pick is stored only: the provider is not set up, so its setup applies it.
    NotSetUp,
    /// The pick could not be stored; nothing changed.
    SaveFailed,
    /// The pick is stored, but settings.json or the agent files could not follow it.
    ApplyFailed,
}

impl PickState {
    pub fn failed(self) -> bool {
        matches!(self, PickState::SaveFailed | PickState::ApplyFailed)
    }
}

/// What applying a pick did. `lines` are the lines to show, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickOutcome {
    pub state: PickState,
    pub lines: Vec<String>,
    pub changed: bool,
}

/// Checks every id as models.toml does and against the lane's prefixes, and gives each as the
/// provider's own id (`glm-5.4[1m]` is stored as `glm-5.4`). A refused id is named by its place.
pub fn checked_ids(provider: &Provider, ids: &[String]) -> Result<CheckedIds, IdRefused> {
    let mut out = Vec::new();
    for (place, id) in ids.iter().enumerate() {
        if !safe_id(id) || !claims(provider, id) {
            return Err(IdRefused { place: place + 1 });
        }
        out.push(info_of(provider, id).id);
    }
    Ok(CheckedIds(out))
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
    next: &CheckedIds,
) -> PickOutcome {
    let next = next.as_slice();
    let before: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    if let Err(error) = models_file::set_chosen(&paths.config_dir, provider.id, next) {
        return PickOutcome {
            state: PickState::SaveFailed,
            lines: vec![format!("could not save the choice: {error}")],
            changed: false,
        };
    }
    let enabled = huddle_config::providers_file::read_enabled(&paths.config_dir, &[provider.id])
        .unwrap_or_default();
    if enabled.iter().all(|id| id != provider.id) {
        return PickOutcome {
            state: PickState::NotSetUp,
            lines: vec![format!(
                "{} is not set up; {}setup shows the pick in /model.",
                provider.id, provider.slash
            )],
            changed: before != next,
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
        state: if failed {
            PickState::ApplyFailed
        } else {
            PickState::Applied
        },
        lines,
        changed,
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

    fn checked(ids: &[String]) -> CheckedIds {
        checked_ids(kimi(), ids).expect("checked")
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
        let outcome = apply_pick(&paths, kimi(), None, &checked(&next));
        assert_eq!(outcome.state, PickState::Applied, "{outcome:?}");
        assert!(outcome.changed, "{outcome:?}");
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

        let again = apply_pick(&paths, kimi(), Some(&next), &checked(&next));
        assert_eq!(again.state, PickState::Applied, "{again:?}");
        assert!(!again.changed, "{again:?}");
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
        let outcome = apply_pick(&paths, kimi(), None, &checked(&next));
        assert_eq!(outcome.state, PickState::NotSetUp, "{outcome:?}");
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
            checked_ids(zai, &strings(&["glm-5.4[1m]"])).map(CheckedIds::into_vec),
            Ok(strings(&["glm-5.4"]))
        );
    }

    #[test]
    fn x244_claude_ids_are_never_claimed() {
        for provider in providers() {
            assert_eq!(
                checked_ids(provider, &strings(&["claude-sonnet-4"])).err(),
                Some(IdRefused { place: 1 }),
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

    #[test]
    fn x246_a_choice_that_cannot_be_saved_is_save_failed() {
        let home = TempHome::new();
        let paths = paths_of(&home);
        std::fs::create_dir_all(paths.config_dir.parent().expect("parent")).expect("parent");
        std::fs::write(&paths.config_dir, "a file where the folder goes").expect("block");
        let outcome = apply_pick(&paths, kimi(), None, &checked(&strings(&["kimi-k9"])));
        assert_eq!(outcome.state, PickState::SaveFailed, "{outcome:?}");
        assert!(outcome.state.failed());
        assert!(outcome.lines[0].starts_with("could not save the choice: "));
    }
}
