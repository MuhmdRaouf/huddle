//! A provider's models as the rest of huddle reads them: the built-in list, the user's choice and
//! the lane that claims an id.

use crate::providers::{ModelRef, Provider, providers};

/// One model as setup, the agents and the dashboard read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    /// The provider's id, also the agent file stem.
    pub id: String,
    /// The id written into settings.json and an agent's `model:` line.
    pub claude_id: String,
    pub label: String,
    pub behaves_as: Option<&'static str>,
    pub default_effort: Option<&'static str>,
}

/// The id without one trailing `[1m]`, the context suffix Claude Code adds.
pub fn base_id(id: &str) -> &str {
    id.strip_suffix("[1m]").unwrap_or(id)
}

/// Whether one of the provider's lane prefixes starts the id.
pub fn claims(provider: &Provider, id: &str) -> bool {
    let id = base_id(id);
    provider.model_prefixes.iter().any(|p| id.starts_with(p))
}

/// The provider whose longest lane prefix starts the id; a tie goes to the provider listed first.
pub fn claimed_by(id: &str) -> Option<&'static Provider> {
    let id = base_id(id);
    let mut best: Option<(&'static Provider, usize)> = None;
    for provider in providers() {
        for prefix in provider.model_prefixes {
            let longer = best.is_none_or(|(_, len)| prefix.len() > len);
            if id.starts_with(prefix) && longer {
                best = Some((provider, prefix.len()));
            }
        }
    }
    best.map(|(provider, _)| provider)
}

/// The provider's newest built-in model.
pub fn newest(provider: &Provider) -> Option<&'static ModelRef> {
    provider.builtin.first()
}

/// The built-in data for the id, or the id with a label `neat_label` derives and no hints.
pub fn info_of(provider: &Provider, id: &str) -> ModelInfo {
    let base = base_id(id);
    match provider.builtin.iter().find(|m| m.id == base) {
        Some(model) => from_ref(model),
        None => ModelInfo {
            id: id.to_string(),
            claude_id: id.to_string(),
            label: neat_label(provider, id),
            behaves_as: None,
            default_effort: None,
        },
    }
}

/// A label for an id the catalog does not name: the provider's family word, then each `-` or
/// `_` separated part of the rest with its first letter upper-cased, joined by spaces.
/// `glm-5.3-flashx` gives `GLM 5.3 Flashx`, `qwen3.9-plus` gives `Qwen 3.9 Plus`.
pub fn neat_label(provider: &Provider, id: &str) -> String {
    let base = base_id(id);
    let family = provider.model_family;
    let rest = match base.get(..family.len()) {
        Some(head) if head.eq_ignore_ascii_case(family) => &base[family.len()..],
        _ => base,
    };
    let mut words: Vec<String> = Vec::new();
    if rest.len() < base.len() {
        words.push(family.to_string());
    }
    for part in rest.split(['-', '_']).filter(|part| !part.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            words.push(first.to_uppercase().chain(chars).collect());
        }
    }
    words.join(" ")
}

/// Whether huddle knows the model: the catalog names it.
pub fn is_known(provider: &Provider, id: &str) -> bool {
    let base = base_id(id);
    provider.builtin.iter().any(|m| m.id == base)
}

/// The ids a model list shows, without `[1m]`, each once: the provider's live ids (`None` when
/// the listing failed: the built-in list) that huddle knows or that are picked or written in
/// `/model`, in list order; then each picked id, then each written id the lane claims, that the
/// list lacks.
pub fn shown_ids(
    provider: &Provider,
    live: Option<&[String]>,
    picked: &[String],
    written: &[String],
) -> Vec<String> {
    let built_in: Vec<&str> = provider.builtin.iter().map(|m| m.id).collect();
    let listed: Vec<&str> = match live {
        Some(ids) => ids.iter().map(|id| base_id(id)).collect(),
        None => built_in,
    };
    let held: Vec<&str> = picked
        .iter()
        .chain(written)
        .filter(|id| claims(provider, id))
        .map(|id| base_id(id))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let shown = listed
        .iter()
        .filter(|id| is_known(provider, id) || held.contains(id));
    for id in shown.chain(held.iter()) {
        if out.iter().all(|kept| kept != id) {
            out.push((*id).to_owned());
        }
    }
    out
}

/// The models to offer: the newest built-in one when nothing is chosen, else each chosen id the
/// lane claims, in order, once.
pub fn models_for(provider: &Provider, chosen: Option<&[String]>) -> Vec<ModelInfo> {
    let Some(chosen) = chosen else {
        return newest(provider).map(from_ref).into_iter().collect();
    };
    let mut out: Vec<ModelInfo> = Vec::new();
    for id in chosen {
        if !claims(provider, id) {
            continue;
        }
        let info = info_of(provider, id);
        if out.iter().all(|m| m.id != info.id) {
            out.push(info);
        }
    }
    out
}

fn from_ref(model: &ModelRef) -> ModelInfo {
    ModelInfo {
        id: model.id.to_string(),
        claude_id: model.claude_id.unwrap_or(model.id).to_string(),
        label: model.label.to_string(),
        behaves_as: model.behaves_as,
        default_effort: model.default_effort,
    }
}
