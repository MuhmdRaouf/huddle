//! A provider enabled on this machine: its lane in providers.toml first, so huddle-router sees
//! it as soon as it reloads, then its first model choice when it has none, then its `/model` entries.

use huddle_catalog::models::newest;
use huddle_catalog::providers::Provider;
use huddle_config::models_file;
use huddle_config::paths::Paths;

use crate::model_entries;
use crate::settings::SettingsError;

/// Why enabling a provider did not happen; nothing but providers.toml and models.toml may have changed.
#[derive(Debug)]
pub enum ProviderSetupError {
    Providers(String),
    Settings(SettingsError),
}

impl std::fmt::Display for ProviderSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderSetupError::Providers(message) => write!(f, "{message}"),
            ProviderSetupError::Settings(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ProviderSetupError {}

/// What one `enable` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderEnabled {
    pub lines: Vec<String>,
    pub changed: bool,
}

/// Records the provider in providers.toml, ticks its newest built-in model when it has no choice
/// yet, then writes its /model entries.
pub fn enable(
    paths: &Paths,
    provider: &'static Provider,
) -> Result<ProviderEnabled, ProviderSetupError> {
    huddle_config::providers_file::set_enabled(&paths.config_dir, provider.id, true)
        .map_err(|error| ProviderSetupError::Providers(error.to_string()))?;
    choose_newest_if_unchosen(paths, provider)
        .map_err(|error| ProviderSetupError::Providers(error.to_string()))?;
    let outcome = model_entries::apply(paths, provider).map_err(ProviderSetupError::Settings)?;
    Ok(ProviderEnabled {
        lines: outcome.lines,
        changed: outcome.changed,
    })
}

/// A provider with no entry in models.toml gets its newest built-in model; an existing entry,
/// an empty one included, is the user's choice and stays.
fn choose_newest_if_unchosen(
    paths: &Paths,
    provider: &Provider,
) -> Result<(), models_file::ModelsFileError> {
    if models_file::chosen(&paths.config_dir, provider.id)?.is_some() {
        return Ok(());
    }
    match newest(provider) {
        Some(model) => {
            models_file::set_chosen(&paths.config_dir, provider.id, &[model.id.to_string()])
        }
        None => Ok(()),
    }
}
