//! Model routing: which lane serves a model id.

use crate::models::base_id;
use crate::providers::{Provider, provider_by_id};

/// The lane a model routes to: Anthropic or one provider's lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Anthropic,
    Lane(&'static Provider),
}

/// The ids a lane answers to exactly: its built-in ids, then the `<P>_MODEL_MAIN` and
/// `<P>_MODEL_FLASH` values when set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIds {
    pub provider: &'static str,
    pub ids: Vec<String>,
}

/// `decide_resolved(model, enabled, &[])`.
pub fn decide(model: &str, enabled: &[&str]) -> Route {
    decide_resolved(model, enabled, &[])
}

/// Rule, in this order:
/// 1. `model` empty, or starting `claude-`: `Route::Anthropic`.
/// 2. For each id in `enabled` (in the given order), any of its resolved ids equal to `model` wins.
/// 3. Else, over every `enabled` provider's `model_prefixes`, the longest prefix `model` starts with wins;
///    a tie goes to the provider earlier in `enabled`.
/// 4. Else `Route::Anthropic`.
///
/// `model` is matched without one trailing `[1m]`. Prefixes are case-sensitive. A name in `enabled` no catalog provider owns is ignored. An entry of
/// `resolved` replaces that provider's built-in ids in step 2; providers without an entry use the built-in ids.
pub fn decide_resolved(model: &str, enabled: &[&str], resolved: &[ResolvedIds]) -> Route {
    let model = base_id(model);
    if model.is_empty() || model.starts_with("claude-") {
        return Route::Anthropic;
    }
    for name in enabled {
        let Some(provider) = provider_by_id(name) else {
            continue;
        };
        let Some(entry) = resolved.iter().find(|r| r.provider == provider.id) else {
            if provider.builtin.iter().any(|m| m.id == model) {
                return Route::Lane(provider);
            }
            continue;
        };
        if entry.ids.iter().any(|id| id == model) {
            return Route::Lane(provider);
        }
    }
    let mut best: Option<(&'static Provider, usize)> = None;
    for name in enabled {
        let Some(provider) = provider_by_id(name) else {
            continue;
        };
        for prefix in provider.model_prefixes {
            let longer = match best {
                None => true,
                Some((_, len)) => prefix.len() > len,
            };
            if model.starts_with(prefix) && longer {
                best = Some((provider, prefix.len()));
            }
        }
    }
    best.map_or(Route::Anthropic, |(provider, _)| Route::Lane(provider))
}
