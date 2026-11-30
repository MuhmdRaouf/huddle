//! A provider's entries in Claude Code's `/model`: the picker rows, the `availableModels` ids
//! and the default effort levels, with a ledger that names what was added.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use huddle_catalog::models::{ModelInfo, claimed_by, info_of, models_for, neat_label};
use huddle_catalog::providers::Provider;
use huddle_config::atomic::write_atomic;
use huddle_config::models_file;
use huddle_config::paths::Paths;
use serde_json::{Map, Value};

use crate::ledger_file;
use crate::settings::{
    SettingsError, drop_pristine, load_doc, pristine_doc, save_pristine, settings_path, sha256_hex,
    write_doc,
};

/// What the provider added, so a later removal can take it back out.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLedger {
    pub created_file: bool,
    pub options_added: Vec<String>,
    pub available_appended: Vec<String>,
    pub efforts_added: BTreeMap<String, String>,
    pub created_model_picker: bool,
    pub created_options: bool,
    pub created_model_settings: bool,
    pub after_sha256: String,
}

/// What one `apply` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelOutcome {
    pub changed: bool,
    pub lines: Vec<String>,
}

/// The models the provider shows in `/model`: the user's ticks from `models.toml`, the newest
/// built-in one when the provider has no entry. A models.toml that cannot be read is a refusal,
/// so no row moves because of it.
fn wanted(paths: &Paths, provider: &Provider) -> Result<Vec<ModelInfo>, SettingsError> {
    let chosen = models_file::chosen(&paths.config_dir, provider.id).map_err(|error| {
        SettingsError::Toml {
            path: models_file::models_path(&paths.config_dir),
            message: error.to_string(),
        }
    })?;
    Ok(models_for(provider, chosen.as_deref()))
}

/// Makes Claude Code's settings.json hold exactly the wanted models' huddle entries: one
/// `modelPicker.options` row per model, the ids in `availableModels` when that list already
/// exists, and the default effort level per model that publishes one. An entry the ledger holds
/// under a wanted model's `[1m]` id moves to its plain id in place. A row an earlier huddle
/// wrote before it kept a ledger ([`earlier_huddle_row`]) is adopted into the ledger first. The
/// entries the ledger holds for a model no longer wanted go; an entry it does not hold is never
/// touched.
/// Idempotent: a run with nothing to change writes nothing. A result equal to the pristine copy
/// gets the pristine bytes. A wrong-typed key refuses with nothing written.
pub fn apply(paths: &Paths, provider: &'static Provider) -> Result<ModelOutcome, SettingsError> {
    apply_waiting(paths, provider, crate::settings::LOCK_WAIT)
}

/// [`apply`] with its own wait for the settings lock; `Duration::ZERO` tries once and answers
/// `Locked` while another huddle command holds it.
pub fn apply_waiting(
    paths: &Paths,
    provider: &'static Provider,
    wait: std::time::Duration,
) -> Result<ModelOutcome, SettingsError> {
    let _lock = crate::settings::lock_settings_waiting(paths, wait)?;
    let settings = settings_path(paths);
    let (original, loaded) = load_doc(&settings)?;
    check_shapes(&settings, &loaded)?;
    let mut doc = loaded.clone();

    let ledger_file = ledger_path(paths, provider.id);
    let existing = read_ledger(&ledger_file)?;
    let mut ledger = existing.clone().unwrap_or_else(|| ModelLedger {
        created_file: original.is_none(),
        ..ModelLedger::default()
    });
    let models = wanted(paths, provider)?;
    let adopted = adopt_rows(&doc, &mut ledger, provider);
    let mut lines = move_1m_ids(&mut doc, &mut ledger, &models);
    lines.extend(add_entries(&settings, &mut doc, &mut ledger, &models)?);
    lines.extend(take_unwanted(provider, &mut doc, &mut ledger, &models));
    drop_empty_containers(&mut doc, &ledger);

    let changed = doc != loaded;
    if !changed && adopted.is_empty() {
        return Ok(ModelOutcome::default());
    }

    save_pristine(paths, original.as_deref())?;
    if existing.is_none()
        && let Some(bytes) = original.as_deref()
    {
        let backup = backup_path(paths, provider.id);
        write_atomic(&backup, bytes, 0o600).map_err(|source| SettingsError::Io {
            path: backup,
            source,
        })?;
    }
    // Only adopting rows changes the ledger and leaves settings.json as it is.
    let bytes = if !changed {
        Vec::new()
    } else {
        match pristine_doc(paths)? {
            Some((pristine, pristine_doc)) if pristine_doc == doc => {
                if read_if_there(&settings)? != original {
                    return Err(SettingsError::Changed { path: settings });
                }
                restore_bytes(&settings, &pristine)?;
                pristine
            }
            _ => write_doc(&settings, &doc, original.as_deref())?,
        }
    };
    // `remove` restores the backup when the file still hashes to `after_sha256`. Once another
    // writer changed the file since huddle's last write, the backup lacks that change; once a row
    // an earlier huddle wrote is adopted, the backup holds that row. Either way the hash stays
    // empty from then on, so `remove` takes out only huddle's entries.
    let others_wrote = !adopted.is_empty()
        || existing.as_ref().is_some_and(|before| {
            before.after_sha256.is_empty()
                || original.as_deref().map(sha256_hex).as_ref() != Some(&before.after_sha256)
        });
    ledger.after_sha256 = if others_wrote {
        String::new()
    } else {
        sha256_hex(&bytes)
    };
    write_ledger(&ledger_file, &ledger)?;
    Ok(ModelOutcome { changed, lines })
}

/// Whether a `modelPicker.options` row is exactly what a huddle version wrote for this provider:
/// the provider's lane claims the id, the row holds only `model`, `label` and `behavesAs`,
/// `behavesAs` is the value huddle writes for the id (absent when huddle writes none), and the
/// label is the catalog name, the derived neat label or the raw id. Any other row is the user's.
pub fn earlier_huddle_row(provider: &Provider, row: &Value) -> bool {
    let Some(row) = row.as_object() else {
        return false;
    };
    let (Some(id), Some(label)) = (
        row.get("model").and_then(Value::as_str),
        row.get("label").and_then(Value::as_str),
    ) else {
        return false;
    };
    let known_keys = row
        .keys()
        .all(|key| matches!(key.as_str(), "model" | "label" | "behavesAs"));
    let behaves_as = match row.get("behavesAs") {
        None => None,
        Some(Value::String(value)) => Some(value.as_str()),
        Some(_) => return false,
    };
    let info = info_of(provider, id);
    known_keys
        && claimed_by(id).is_some_and(|lane| lane.id == provider.id)
        && behaves_as == info.behaves_as
        && (label == info.label || label == neat_label(provider, id) || label == id)
}

/// Records in the ledger, as huddle's own, each row an earlier huddle wrote for this provider
/// that no ledger names yet, so `take_unwanted` and `remove` can take it out. Returns the ids.
fn adopt_rows(
    doc: &Map<String, Value>,
    ledger: &mut ModelLedger,
    provider: &Provider,
) -> Vec<String> {
    let Some(options) = doc
        .get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut adopted = Vec::new();
    for row in options {
        let Some(id) = row.get("model").and_then(Value::as_str) else {
            continue;
        };
        if earlier_huddle_row(provider, row)
            && !ledger.options_added.iter().any(|added| added == id)
        {
            ledger.options_added.push(id.to_string());
            adopted.push(id.to_string());
        }
    }
    adopted
}

/// Whether the document equals the pristine copy once every pristine row in an earlier huddle's
/// shape that the document no longer holds is left aside, whoever took it out (a provider's
/// remove or the user by hand): the pristine copy holds such rows when they predate every ledger,
/// so the undo puts them back with its bytes. Any other difference keeps the answer false.
pub fn equals_pristine(doc: &Map<String, Value>, pristine: &Map<String, Value>) -> bool {
    let mut kept = pristine.clone();
    let present: Vec<Value> = doc
        .get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(options) = kept
        .get_mut("modelPicker")
        .and_then(|picker| picker.get_mut("options"))
        .and_then(Value::as_array_mut)
    {
        options.retain(|row| {
            present.contains(row)
                || !row
                    .get("model")
                    .and_then(Value::as_str)
                    .and_then(claimed_by)
                    .is_some_and(|lane| earlier_huddle_row(lane, row))
        });
    }
    &kept == doc
}

/// Refuses a settings.json whose model keys have the wrong type, before anything changes.
fn check_shapes(settings: &Path, doc: &Map<String, Value>) -> Result<(), SettingsError> {
    let picker = doc.get("modelPicker");
    if picker.is_some_and(|picker| !picker.is_object()) {
        return Err(shape(
            settings.to_path_buf(),
            "modelPicker must be an object; nothing changed",
        ));
    }
    if picker
        .and_then(|picker| picker.get("options"))
        .is_some_and(|options| !options.is_array())
    {
        return Err(shape(
            settings.to_path_buf(),
            "modelPicker.options must be an array; nothing changed",
        ));
    }
    if doc
        .get("availableModels")
        .is_some_and(|available| !available.is_array())
    {
        return Err(shape(
            settings.to_path_buf(),
            "availableModels must be an array; nothing changed",
        ));
    }
    if doc
        .get("modelSettings")
        .is_some_and(|model_settings| !model_settings.is_object())
    {
        return Err(shape(
            settings.to_path_buf(),
            "modelSettings must be an object; nothing changed",
        ));
    }
    Ok(())
}

/// Moves what the ledger added under a wanted model's `[1m]` id to its plain id, each in its
/// place: the row, the `availableModels` id and the `modelSettings` entry, with the user's
/// effort kept. An id already present under the plain id is left for `take_unwanted`.
fn move_1m_ids(
    doc: &mut Map<String, Value>,
    ledger: &mut ModelLedger,
    models: &[ModelInfo],
) -> Vec<String> {
    let mut lines = Vec::new();
    for model in models {
        let new = model.claude_id.as_str();
        if new.ends_with("[1m]") {
            continue;
        }
        let old = format!("{new}[1m]");
        let mut moved = false;
        if ledger.options_added.contains(&old)
            && let Some(options) = doc
                .get_mut("modelPicker")
                .and_then(|picker| picker.get_mut("options"))
                .and_then(Value::as_array_mut)
            && !options
                .iter()
                .any(|row| row.get("model").and_then(Value::as_str) == Some(new))
        {
            for row in options.iter_mut().filter_map(Value::as_object_mut) {
                if row.get("model").and_then(Value::as_str) == Some(old.as_str()) {
                    row.insert("model".to_string(), Value::String(new.to_string()));
                    moved = true;
                }
            }
            rename_in(&mut ledger.options_added, &old, new);
        }
        if ledger.available_appended.contains(&old)
            && let Some(available) = doc.get_mut("availableModels").and_then(Value::as_array_mut)
            && !available.iter().any(|value| value.as_str() == Some(new))
        {
            for value in available.iter_mut() {
                if value.as_str() == Some(old.as_str()) {
                    *value = Value::String(new.to_string());
                }
            }
            rename_in(&mut ledger.available_appended, &old, new);
        }
        if let Some(level) = ledger.efforts_added.get(&old).cloned()
            && let Some(model_settings) =
                doc.get_mut("modelSettings").and_then(Value::as_object_mut)
            && !model_settings.contains_key(new)
        {
            let entries = std::mem::take(model_settings);
            *model_settings = entries
                .into_iter()
                .map(|(key, value)| {
                    if key == old {
                        (new.to_string(), value)
                    } else {
                        (key, value)
                    }
                })
                .collect();
            ledger.efforts_added.remove(&old);
            ledger.efforts_added.insert(new.to_string(), level);
        }
        if moved {
            lines.push(format!("renamed {old} to {new} in /model"));
        }
    }
    lines
}

/// Replaces `old` with `new` in the list, once, keeping its place.
fn rename_in(ids: &mut [String], old: &str, new: &str) {
    if let Some(id) = ids.iter_mut().find(|id| id.as_str() == old) {
        *id = new.to_string();
    }
}

/// Adds each wanted model's row, `availableModels` id and default effort that is missing, names
/// a row huddle added whose label is missing or is its raw id, and records in the ledger what it
/// added. A label huddle did not write, or one that is already a name, is never replaced.
fn add_entries(
    settings: &Path,
    doc: &mut Map<String, Value>,
    ledger: &mut ModelLedger,
    models: &[ModelInfo],
) -> Result<Vec<String>, SettingsError> {
    let mut lines = Vec::new();
    if doc.get("modelPicker").is_none() {
        ledger.created_model_picker = true;
        doc.insert("modelPicker".to_string(), Value::Object(Map::new()));
    }
    let Some(picker) = doc.get_mut("modelPicker").and_then(Value::as_object_mut) else {
        return Err(shape(
            settings.to_path_buf(),
            "modelPicker must be an object; nothing changed",
        ));
    };
    if picker.get("options").is_none() {
        ledger.created_options = true;
        picker.insert("options".to_string(), Value::Array(Vec::new()));
    }
    let Some(options) = picker.get_mut("options").and_then(Value::as_array_mut) else {
        return Err(shape(
            settings.to_path_buf(),
            "modelPicker.options must be an array; nothing changed",
        ));
    };

    for model in models {
        let id = model.claude_id.as_str();
        let found = options
            .iter()
            .position(|row| row.get("model").and_then(Value::as_str) == Some(id));
        match found {
            None => {
                let mut row = Map::new();
                row.insert("model".to_string(), Value::String(id.to_string()));
                row.insert("label".to_string(), Value::String(model.label.clone()));
                if let Some(behaves_as) = model.behaves_as {
                    row.insert(
                        "behavesAs".to_string(),
                        Value::String(behaves_as.to_string()),
                    );
                }
                options.push(Value::Object(row));
                if !ledger.options_added.iter().any(|added| added == id) {
                    ledger.options_added.push(id.to_string());
                }
                lines.push(format!("added {} to /model", model.label));
            }
            Some(index) => {
                let Some(row) = options[index].as_object_mut() else {
                    continue;
                };
                let owned = ledger.options_added.iter().any(|added| added == id);
                let raw = row
                    .get("label")
                    .and_then(Value::as_str)
                    .is_none_or(|label| label == id);
                if owned && raw && model.label != id {
                    row.insert("label".to_string(), Value::String(model.label.clone()));
                    lines.push(format!("named {} in /model", model.label));
                }
            }
        }
    }

    if let Some(available) = doc.get_mut("availableModels").and_then(Value::as_array_mut) {
        for model in models {
            let id = model.claude_id.as_str();
            if !available.iter().any(|value| value.as_str() == Some(id)) {
                available.push(Value::String(id.to_string()));
                if !ledger.available_appended.iter().any(|added| added == id) {
                    ledger.available_appended.push(id.to_string());
                }
                lines.push(format!("added {} to availableModels", model.label));
            }
        }
    }

    for model in models {
        let Some(level) = model.default_effort else {
            continue;
        };
        let id = model.claude_id.as_str();
        if doc.get("modelSettings").is_none() {
            ledger.created_model_settings = true;
            doc.insert("modelSettings".to_string(), Value::Object(Map::new()));
        }
        let Some(model_settings) = doc.get_mut("modelSettings").and_then(Value::as_object_mut)
        else {
            return Err(shape(
                settings.to_path_buf(),
                "modelSettings must be an object; nothing changed",
            ));
        };
        let has_level = model_settings
            .get(id)
            .and_then(|entry| entry.get("effortLevel"))
            .is_some();
        if has_level {
            continue;
        }
        let entry = model_settings
            .entry(id.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(entry) = entry.as_object_mut() else {
            return Err(shape(
                settings.to_path_buf(),
                format!("modelSettings.{id} must be an object; nothing changed"),
            ));
        };
        entry.insert("effortLevel".to_string(), Value::String(level.to_string()));
        ledger
            .efforts_added
            .entry(id.to_string())
            .or_insert_with(|| level.to_string());
        lines.push(format!("set {} default effort to {level}", model.label));
    }
    Ok(lines)
}

/// Takes out what the ledger added for models no longer wanted and drops those ids from it.
fn take_unwanted(
    provider: &Provider,
    doc: &mut Map<String, Value>,
    ledger: &mut ModelLedger,
    models: &[ModelInfo],
) -> Vec<String> {
    let unwanted = |id: &String| models.iter().all(|model| &model.claude_id != id);
    let rows: Vec<String> = ledger
        .options_added
        .iter()
        .filter(|id| unwanted(id))
        .cloned()
        .collect();
    let available: Vec<String> = ledger
        .available_appended
        .iter()
        .filter(|id| unwanted(id))
        .cloned()
        .collect();
    let efforts: BTreeMap<String, String> = ledger
        .efforts_added
        .iter()
        .filter(|(id, _)| unwanted(id))
        .map(|(id, level)| (id.clone(), level.clone()))
        .collect();

    let mut lines: Vec<String> = take_rows(doc, &rows)
        .into_iter()
        .map(|(label, _)| format!("took {label} out of /model"))
        .collect();
    lines.extend(take_available(doc, &available).into_iter().map(|id| {
        format!(
            "took {} out of availableModels",
            info_of(provider, &id).label
        )
    }));
    take_efforts(doc, &efforts);

    ledger.options_added.retain(|id| !rows.contains(id));
    ledger
        .available_appended
        .retain(|id| !available.contains(id));
    ledger
        .efforts_added
        .retain(|id, _| !efforts.contains_key(id));
    lines
}

/// Takes the `modelPicker.options` rows whose model is one of `ids` out; returns each removed
/// row's label (its id when it has none) and id.
fn take_rows(doc: &mut Map<String, Value>, ids: &[String]) -> Vec<(String, String)> {
    let Some(options) = doc
        .get_mut("modelPicker")
        .and_then(|picker| picker.get_mut("options"))
        .and_then(Value::as_array_mut)
    else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    options.retain(|row| {
        let Some(id) = row.get("model").and_then(Value::as_str) else {
            return true;
        };
        if !ids.iter().any(|added| added == id) {
            return true;
        }
        let label = row.get("label").and_then(Value::as_str).unwrap_or(id);
        taken.push((label.to_string(), id.to_string()));
        false
    });
    taken
}

/// Takes the `availableModels` ids that are among `ids` out; returns the ones it removed.
fn take_available(doc: &mut Map<String, Value>, ids: &[String]) -> Vec<String> {
    let Some(available) = doc.get_mut("availableModels").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    available.retain(|value| match value.as_str() {
        Some(id) if ids.iter().any(|added| added == id) => {
            taken.push(id.to_string());
            false
        }
        _ => true,
    });
    taken
}

/// Takes each `modelSettings.<id>.effortLevel` out that still holds the level huddle set, and the
/// entry when it is then empty. A level the user changed stays.
fn take_efforts(doc: &mut Map<String, Value>, efforts: &BTreeMap<String, String>) {
    let Some(model_settings) = doc.get_mut("modelSettings").and_then(Value::as_object_mut) else {
        return;
    };
    for (id, level) in efforts {
        let Some(entry) = model_settings
            .get_mut(id.as_str())
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        if entry.get("effortLevel").and_then(Value::as_str) != Some(level.as_str()) {
            continue;
        }
        entry.shift_remove("effortLevel");
        if entry.is_empty() {
            model_settings.shift_remove(id.as_str());
        }
    }
}

/// Drops `modelPicker.options`, `modelPicker` and `modelSettings` when huddle created them and
/// they are empty.
fn drop_empty_containers(doc: &mut Map<String, Value>, ledger: &ModelLedger) {
    if ledger.created_options
        && let Some(picker) = doc.get_mut("modelPicker").and_then(Value::as_object_mut)
        && picker
            .get("options")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        picker.shift_remove("options");
    }
    let empty = |doc: &Map<String, Value>, key: &str| {
        doc.get(key)
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
    };
    if ledger.created_model_picker && empty(doc, "modelPicker") {
        doc.shift_remove("modelPicker");
    }
    if ledger.created_model_settings && empty(doc, "modelSettings") {
        doc.shift_remove("modelSettings");
    }
}

/// What one `remove` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// No ledger: this provider added nothing.
    Nothing,
    /// The settings are back; `exact` is true when the bytes equal the original.
    Removed { exact: bool, lines: Vec<String> },
}

/// Takes the provider's entries back out of Claude Code's settings.json, the ledger's way: a
/// file nothing else touched comes back byte for byte, a file something else changed keeps its
/// new shape and loses only this provider's entries. The ledger and the backup go with them.
/// When the provider's ledger is not found (not merely unreadable) it returns
/// [`RemoveOutcome::Nothing`] without taking the settings lock, so it creates no state folder;
/// otherwise the ledger is read again under it.
pub fn remove(paths: &Paths, provider: &'static Provider) -> Result<RemoveOutcome, SettingsError> {
    if matches!(ledger_path(paths, provider.id).try_exists(), Ok(false)) {
        return Ok(RemoveOutcome::Nothing);
    }
    let _lock = crate::settings::lock_settings(paths)?;
    let Some(ledger) = read_ledger(&ledger_path(paths, provider.id))? else {
        return Ok(RemoveOutcome::Nothing);
    };
    let settings = settings_path(paths);
    let backup = backup_path(paths, provider.id);
    let current = read_if_there(&settings)?;

    // The file still holds the bytes this provider wrote: the original comes straight back.
    if let Some(bytes) = &current
        && sha256_hex(bytes) == ledger.after_sha256
    {
        if ledger.created_file {
            remove_file_if_there(&settings)?;
        } else {
            let original = fs::read(&backup).map_err(|source| SettingsError::Io {
                path: backup.clone(),
                source,
            })?;
            restore_bytes(&settings, &original)?;
        }
        drop_files(paths, provider.id)?;
        drop_pristine(paths)?;
        return Ok(RemoveOutcome::Removed {
            exact: true,
            lines: ledger_lines(&ledger),
        });
    }

    // The file is gone: nothing of this provider's is left to take out.
    if current.is_none() {
        drop_files(paths, provider.id)?;
        drop_pristine(paths)?;
        return Ok(RemoveOutcome::Removed {
            exact: true,
            lines: ledger_lines(&ledger),
        });
    }

    // Something else changed the file: take only this provider's entries back out.
    let (_, mut doc) = load_doc(&settings)?;
    let mut lines = Vec::new();
    if !take_rows(&mut doc, &ledger.options_added).is_empty() {
        lines.push(format!(
            "took {} out of /model",
            ledger.options_added.join(" and ")
        ));
    }
    if !take_available(&mut doc, &ledger.available_appended).is_empty() {
        lines.push(format!(
            "took {} out of availableModels",
            ledger.available_appended.join(" and ")
        ));
    }
    take_efforts(&mut doc, &ledger.efforts_added);
    drop_empty_containers(&mut doc, &ledger);

    // This provider created the file and nothing of the user's is left: the file goes.
    if ledger.created_file && doc.is_empty() {
        remove_file_if_there(&settings)?;
        drop_files(paths, provider.id)?;
        drop_pristine(paths)?;
        return Ok(RemoveOutcome::Removed { exact: true, lines });
    }

    // What is left equals the pristine copy: its own bytes come back, formatting included,
    // however many other writers touched the file in between.
    if let Some((bytes, pristine)) = pristine_doc(paths)?
        && doc == pristine
    {
        restore_bytes(&settings, &bytes)?;
        drop_files(paths, provider.id)?;
        drop_pristine(paths)?;
        return Ok(RemoveOutcome::Removed { exact: true, lines });
    }

    // A result equal to the backup gets the backup's own bytes, unusual formatting included.
    if let Ok((Some(original), backup_doc)) = load_doc(&backup)
        && doc == backup_doc
    {
        restore_bytes(&settings, &original)?;
        drop_files(paths, provider.id)?;
        drop_pristine(paths)?;
        return Ok(RemoveOutcome::Removed { exact: true, lines });
    }

    write_doc(&settings, &doc, current.as_deref())?;
    drop_files(paths, provider.id)?;
    drop_pristine(paths)?;
    Ok(RemoveOutcome::Removed {
        exact: false,
        lines,
    })
}

/// The report lines a ledger's removal produces: the /model ids when options went, the
/// availableModels ids when any did.
fn ledger_lines(ledger: &ModelLedger) -> Vec<String> {
    let mut lines = Vec::new();
    if !ledger.options_added.is_empty() {
        lines.push(format!(
            "took {} out of /model",
            ledger.options_added.join(" and ")
        ));
    }
    if !ledger.available_appended.is_empty() {
        lines.push(format!(
            "took {} out of availableModels",
            ledger.available_appended.join(" and ")
        ));
    }
    lines
}

/// `<state_dir>/providers/<provider>-ledger.toml`.
pub fn ledger_path(paths: &Paths, provider: &str) -> PathBuf {
    paths
        .state_dir
        .join("providers")
        .join(format!("{provider}-ledger.toml"))
}

/// `settings.json.<provider>-backup`, beside settings.json.
pub fn backup_path(paths: &Paths, provider: &str) -> PathBuf {
    let mut path = settings_path(paths).into_os_string();
    path.push(format!(".{provider}-backup"));
    PathBuf::from(path)
}

/// A shape refusal against settings.json.
fn shape(path: PathBuf, what: impl Into<String>) -> SettingsError {
    SettingsError::Shape {
        path,
        what: what.into(),
    }
}

pub(crate) fn read_ledger(path: &Path) -> Result<Option<ModelLedger>, SettingsError> {
    match fs::read(path) {
        Ok(bytes) => ledger_file::parse(path, &bytes).map(Some),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SettingsError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn write_ledger(path: &Path, ledger: &ModelLedger) -> Result<(), SettingsError> {
    let text = ledger_file::render(path, ledger)?;
    write_atomic(path, text.as_bytes(), 0o600).map_err(|source| SettingsError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// The file's bytes, None when it is missing.
fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>, SettingsError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SettingsError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes `bytes` over `path` atomically, the file's current mode kept. A symlinked path is
/// written through its target, so the link stays.
fn restore_bytes(path: &Path, bytes: &[u8]) -> Result<(), SettingsError> {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mode = match fs::metadata(&real) {
        Ok(meta) => meta.permissions().mode() & 0o777,
        Err(_) => 0o600,
    };
    write_atomic(&real, bytes, mode).map_err(|source| SettingsError::Io {
        path: real.clone(),
        source,
    })
}

/// The ledger and the backup go once the settings are back.
fn drop_files(paths: &Paths, provider: &str) -> Result<(), SettingsError> {
    remove_file_if_there(&ledger_path(paths, provider))?;
    remove_file_if_there(&backup_path(paths, provider))?;
    Ok(())
}

fn remove_file_if_there(path: &Path) -> Result<(), SettingsError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SettingsError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}
