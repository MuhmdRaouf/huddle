//! `huddle provider <p> models [add|remove|set <id>...]`: lists the provider's models with the
//! picked ones marked, and changes the pick in models.toml, then makes `/model` and the agent
//! files follow it at once. The list is asked here, in the CLI process, never through the router.
//! An id is never echoed: it may be a pasted key.

use std::io::Write;
use std::sync::Arc;

use huddle_catalog::models::{base_id, claims, info_of, models_for};
use huddle_catalog::prices::price_of;
use huddle_catalog::providers::Provider;
use huddle_config::env::Env;
use huddle_config::models_file::{self, MAX_ID_BYTES};
use huddle_config::paths::Paths;
use huddle_dashboard::model_list::{KeysFor, ListSource, ModelLists, Trigger, catalog_list_urls};
use huddle_router::dispatch::os_roots;
use huddle_router::keycache::sources_for;
use huddle_router::upstream::{IDLE_TIMEOUT, UpstreamClient, UpstreamConfig};
use huddle_setup::agent_files::{self, AgentChange};
use huddle_setup::model_entries;

/// What the user asked the word to do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    List,
    Add(Vec<String>),
    Remove(Vec<String>),
    Set(Vec<String>),
}

/// The provider's list as the word shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    ids: Vec<String>,
    live: bool,
}

pub fn run(provider: &'static Provider, args: &[String], env: &Env) -> i32 {
    let Some(action) = parse(args) else {
        return usage(provider.id);
    };
    let paths = match Paths::from_env(env) {
        Ok(paths) => paths,
        Err(error) => return fail(&error.to_string()),
    };
    let current = match models_file::chosen(&paths.config_dir, provider.id) {
        Ok(current) => current,
        Err(error) => return fail(&format!("could not read the chosen models: {error}")),
    };
    if action == Action::List {
        let listed = ask_list(provider, env, &paths);
        let picked: Vec<String> = models_for(provider, current.as_deref())
            .into_iter()
            .map(|model| model.id)
            .collect();
        print_lines(&render(provider, &listed, &picked));
        return 0;
    }
    let next = match next_choice(provider, &action, current.as_deref()) {
        Ok(next) => next,
        Err(line) => return fail(&line),
    };
    pick(provider, &paths, current.as_deref(), &next)
}

/// `[]` lists; `add`/`remove` take one id or more; `set` takes any number, none included.
fn parse(args: &[String]) -> Option<Action> {
    let Some((word, ids)) = args.split_first() else {
        return Some(Action::List);
    };
    let ids = ids.to_vec();
    match word.as_str() {
        "add" if !ids.is_empty() => Some(Action::Add(ids)),
        "remove" if !ids.is_empty() => Some(Action::Remove(ids)),
        "set" => Some(Action::Set(ids)),
        _ => None,
    }
}

/// Checks every id as models.toml does and against the lane's prefixes, and gives each as the
/// provider's own id (`glm-5.4[1m]` is stored as `glm-5.4`). A refused id is named by its place.
fn checked_ids(provider: &Provider, ids: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (place, id) in ids.iter().enumerate() {
        if !safe_id(id) || !claims(provider, id) {
            return Err(format!(
                "id {} is not a {} model id (ids start with {})",
                place + 1,
                provider.display,
                provider.model_prefixes.join(" or ")
            ));
        }
        out.push(info_of(provider, id).id);
    }
    Ok(out)
}

/// Whether a typed id is safe to store and to name a file by: the whole id is at most 128 bytes,
/// and the id without one trailing `[1m]` is 1 or more bytes of `A-Z a-z 0-9 . _ -`, does not
/// start with a dot and holds no `..`.
fn safe_id(id: &str) -> bool {
    let base = base_id(id);
    id.len() <= MAX_ID_BYTES
        && !base.is_empty()
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !base.starts_with('.')
        && !base.contains("..")
}

/// The pick after the action. `add` and `remove` start from what `/model` shows now: the
/// newest built-in model when nothing is chosen yet.
fn next_choice(
    provider: &Provider,
    action: &Action,
    current: Option<&[String]>,
) -> Result<Vec<String>, String> {
    let now: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    let same = |a: &str, b: &str| base_id(a) == base_id(b);
    match action {
        Action::List => Ok(now),
        Action::Add(ids) => {
            let mut next = now;
            for id in checked_ids(provider, ids)? {
                if next.iter().all(|kept| !same(kept, &id)) {
                    next.push(id);
                }
            }
            Ok(next)
        }
        Action::Remove(ids) => {
            let gone = checked_ids(provider, ids)?;
            Ok(now
                .into_iter()
                .filter(|kept| gone.iter().all(|id| !same(kept, id)))
                .collect())
        }
        Action::Set(ids) => {
            let mut next: Vec<String> = Vec::new();
            for id in checked_ids(provider, ids)? {
                if next.iter().all(|kept| !same(kept, &id)) {
                    next.push(id);
                }
            }
            Ok(next)
        }
    }
}

/// One line per model: the list's ids in order, then each picked id the list lacks.
fn render(provider: &Provider, listed: &Listed, picked: &[String]) -> Vec<String> {
    let mut lines = vec![if listed.live {
        format!("list: live from {}", provider.display)
    } else {
        "list: built-in (the live list is unknown)".to_owned()
    }];
    let mut shown: Vec<&str> = Vec::new();
    let in_list = listed.ids.iter().map(String::as_str);
    let extra = picked
        .iter()
        .map(String::as_str)
        .filter(|id| listed.ids.iter().all(|l| base_id(l) != base_id(id)));
    for id in in_list.chain(extra.collect::<Vec<_>>()) {
        if shown.iter().any(|seen| base_id(seen) == base_id(id)) {
            continue;
        }
        shown.push(id);
        let mark = if picked.iter().any(|p| base_id(p) == base_id(id)) {
            "[x]"
        } else {
            "[ ]"
        };
        let info = info_of(provider, id);
        let mut line = format!("{mark} {}", info.claude_id);
        if provider.builtin.iter().any(|m| m.id == base_id(id)) {
            line.push_str(&format!("  {}", info.label));
        }
        if price_of(&info.id).is_none() {
            line.push_str("  no price");
        }
        lines.push(line);
    }
    lines.push(format!(
        "pick: huddle provider {} models add <id>",
        provider.id
    ));
    lines
}

/// One ask of the provider's list with the user's key, at most 10 s. Any failure is the
/// built-in list.
fn ask_list(provider: &'static Provider, env: &Env, paths: &Paths) -> Listed {
    let built_in = Listed {
        ids: provider.builtin.iter().map(|m| m.id.to_owned()).collect(),
        live: false,
    };
    let client = Arc::new(UpstreamClient::new(UpstreamConfig {
        env: env.clone(),
        roots: os_roots(&|_| {}),
        idle: IDLE_TIMEOUT,
    }));
    let key_env = env.clone();
    let key_paths = paths.clone();
    let keys_for: KeysFor = Arc::new(move |p| sources_for(p, &key_env, &key_paths));
    let lists = ModelLists::new(client, keys_for, catalog_list_urls(env));
    let enabled = [provider.id.to_owned()];
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return built_in;
    };
    runtime.block_on(lists.refresh(huddle_config::clock::now_ms(), &enabled, Trigger::Picker));
    match lists.view().remove(provider.id) {
        Some(view) if view.source == ListSource::Live => Listed {
            ids: view.ids,
            live: true,
        },
        _ => built_in,
    }
}

/// Stores the pick, then, when the provider is set up, makes `/model` and the agent files
/// follow it. A provider not set up keeps the pick for its setup.
fn pick(
    provider: &'static Provider,
    paths: &Paths,
    current: Option<&[String]>,
    next: &[String],
) -> i32 {
    let before: Vec<String> = models_for(provider, current)
        .into_iter()
        .map(|model| model.id)
        .collect();
    if let Err(error) = models_file::set_chosen(&paths.config_dir, provider.id, next) {
        return fail(&format!("could not save the choice: {error}"));
    }
    let enabled = huddle_config::providers_file::read_enabled(&paths.config_dir, &[provider.id])
        .unwrap_or_default();
    if enabled.iter().all(|id| id != provider.id) {
        print_lines(&[format!(
            "{} is not set up; {}setup shows the pick in /model.",
            provider.id, provider.slash
        )]);
        return 0;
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
    print_lines(&lines);
    if failed { 1 } else { 0 }
}

fn print_lines(lines: &[String]) {
    let mut out = std::io::stdout();
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
}

fn fail(line: &str) -> i32 {
    let _ = writeln!(std::io::stderr(), "{line}");
    1
}

/// A word `models` does not know. The words after `models` are never printed.
fn usage(provider: &str) -> i32 {
    let _ = write!(
        std::io::stderr(),
        "huddle provider {provider} models: unknown action (not shown, in case it is a key).

  huddle provider {provider} models                 list the models; [x] shows in /model
  huddle provider {provider} models add <id>...     show these too
  huddle provider {provider} models remove <id>...  stop showing these
  huddle provider {provider} models set <id>...     show exactly these
"
    );
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_catalog::providers::provider_by_id;

    fn kimi() -> &'static Provider {
        provider_by_id("kimi").expect("kimi")
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn x238_the_listing_marks_picked_and_unpriced() {
        let listed = Listed {
            ids: strings(&["kimi-k9", "kimi-k3", "kimi-k2.6"]),
            live: true,
        };
        let lines = render(kimi(), &listed, &strings(&["kimi-k9", "kimi-k3"]));
        assert_eq!(
            lines,
            strings(&[
                "list: live from Moonshot Kimi",
                "[x] kimi-k9  no price",
                "[x] kimi-k3  Kimi K3",
                "[ ] kimi-k2.6  Kimi K2.6",
                "pick: huddle provider kimi models add <id>",
            ])
        );
        let zai = provider_by_id("zai").expect("zai");
        let built_in = Listed {
            ids: strings(&["glm-5.4"]),
            live: false,
        };
        let lines = render(zai, &built_in, &strings(&["glm-5.4"]));
        assert_eq!(lines[0], "list: built-in (the live list is unknown)");
        assert_eq!(lines[1], "[x] glm-5.4[1m]  GLM 5.4  no price");
    }

    #[test]
    fn x238_a_picked_id_the_list_lacks_is_shown() {
        let listed = Listed {
            ids: strings(&["kimi-k3"]),
            live: true,
        };
        let lines = render(kimi(), &listed, &strings(&["kimi-k8", "kimi-k3"]));
        assert_eq!(lines[1], "[x] kimi-k3  Kimi K3");
        assert_eq!(lines[2], "[x] kimi-k8  no price");
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn x238_an_unclaimed_id_is_refused_without_echo() {
        let pasted = "sk-paste-of-a-secret-key-1234";
        for ids in [
            strings(&["kimi-k3", pasted]),
            strings(&["kimi-k3", "kimi- spaced"]),
            strings(&["kimi-k3", &format!("kimi-{}", "x".repeat(130))]),
            strings(&["kimi-k3", "kimi-a/../b"]),
            strings(&["kimi-k3", "kimi-.."]),
            strings(&["kimi-k3", "kimi-\"x"]),
            strings(&["kimi-k3", "kimi-a\\b"]),
            strings(&["kimi-k3", "kimi-a$b"]),
            strings(&["kimi-k3", "kimi-k9[1m][1m]"]),
            strings(&["kimi-k3", "kimi-k9[2m]"]),
        ] {
            let refused =
                next_choice(kimi(), &Action::Add(ids.clone()), None).expect_err("refused");
            assert_eq!(
                refused,
                "id 2 is not a Moonshot Kimi model id (ids start with kimi-)"
            );
            assert!(!refused.contains(&ids[1]));
        }
        assert_eq!(parse(&strings(&["bogus", pasted])), None);
        let qwen = provider_by_id("qwen").expect("qwen");
        let dotted = Action::Add(strings(&[".qwen"]));
        assert!(next_choice(qwen, &dotted, None).is_err());
        let fine = Action::Add(strings(&["kimi-k9[1m]", "kimi-K_9.1"]));
        assert!(next_choice(kimi(), &fine, None).is_ok());
    }

    #[test]
    fn x241_a_long_id_with_its_suffix_is_refused_without_echo() {
        let at_cap = format!("kimi-{}[1m]", "x".repeat(MAX_ID_BYTES - 9));
        assert_eq!(at_cap.len(), MAX_ID_BYTES);
        assert!(safe_id(&at_cap));
        let over = format!("kimi-{}[1m]", "x".repeat(MAX_ID_BYTES - 8));
        assert!(!safe_id(&over));
        let ids = strings(&["kimi-k3", &over]);
        let refused = next_choice(kimi(), &Action::Add(ids), None).expect_err("refused");
        assert!(!refused.contains(&over));
    }

    #[test]
    fn x238_add_remove_set_from_no_choice() {
        let add = Action::Add(strings(&["kimi-k9", "kimi-k3"]));
        assert_eq!(
            next_choice(kimi(), &add, None),
            Ok(strings(&["kimi-k3", "kimi-k9"]))
        );
        let remove = Action::Remove(strings(&["kimi-k3"]));
        assert_eq!(next_choice(kimi(), &remove, None), Ok(Vec::new()));
        let set = Action::Set(strings(&["kimi-k2.6", "kimi-k9", "kimi-k2.6"]));
        assert_eq!(
            next_choice(kimi(), &set, Some(&strings(&["kimi-k3"]))),
            Ok(strings(&["kimi-k2.6", "kimi-k9"]))
        );
        assert_eq!(parse(&strings(&["set"])), Some(Action::Set(Vec::new())));
        assert_eq!(parse(&strings(&["add"])), None);
        let zai = provider_by_id("zai").expect("zai");
        let add = Action::Add(strings(&["glm-5.4[1m]"]));
        assert_eq!(next_choice(zai, &add, None), Ok(strings(&["glm-5.4"])));
    }
}
