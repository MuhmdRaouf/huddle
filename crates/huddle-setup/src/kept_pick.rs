//! The recorded pick of a set-up provider. A provider set up before models.toml held its pick
//! keeps the models huddle already wrote into `/model` for it: they become its recorded pick, so
//! a release whose newest built-in model is another one never moves its row or agent. Only a
//! provider huddle has written nothing for gets the newest built-in model.

use huddle_catalog::models::{base_id, is_known, newest, plain_id};
use huddle_catalog::providers::Provider;
use huddle_config::models_file::{self, ModelsFileError};
use huddle_config::paths::Paths;
use serde_json::{Map, Value};

use crate::model_entries::{ModelLedger, earlier_huddle_row, ledger_path, read_ledger};
use crate::settings::{SettingsError, load_doc, settings_path};

/// What models.toml holds for the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    /// No file, or no entry for the provider.
    Missing,
    /// The provider's entry, an empty list included.
    Ids(Vec<String>),
}

/// Why the pick could not be read or recorded; nothing was written.
#[derive(Debug)]
pub enum KeptPickError {
    Models(ModelsFileError),
    Settings(SettingsError),
}

impl std::fmt::Display for KeptPickError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeptPickError::Models(error) => write!(f, "{error}"),
            KeptPickError::Settings(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for KeptPickError {}

/// The ids to record as the provider's pick, None when an entry is already there (it is never
/// overwritten). With no entry, the pick is what huddle wrote into `/model` for the provider, in
/// that order, an id the catalog knows without its `[1m]` suffix, and only ids `/model` can show
/// ([`plain_id`]); with no such id written, the newest built-in model.
pub fn pick_to_record(
    provider: &Provider,
    recorded: &Recorded,
    written: &[String],
) -> Option<Vec<String>> {
    match recorded {
        Recorded::Ids(_) => None,
        Recorded::Missing => {
            let mut ids: Vec<String> = Vec::new();
            for id in written {
                let id = if is_known(provider, id) {
                    base_id(id)
                } else {
                    id.as_str()
                };
                if plain_id(id) && ids.iter().all(|seen| seen != id) {
                    ids.push(id.to_string());
                }
            }
            if ids.is_empty() {
                return newest(provider).map(|model| vec![model.id.to_string()]);
            }
            Some(ids)
        }
    }
}

/// The `/model` rows huddle wrote for the provider that settings.json still holds: the ledger's
/// rows in the order it added them, then each row in an earlier huddle's shape
/// ([`earlier_huddle_row`]) the ledger does not name, in the file's order.
pub fn written_rows(
    provider: &Provider,
    doc: &Map<String, Value>,
    ledger: Option<&ModelLedger>,
) -> Vec<String> {
    let rows: Vec<&Value> = doc
        .get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
        .map(|options| options.iter().collect())
        .unwrap_or_default();
    let id_of = |row: &Value| row.get("model").and_then(Value::as_str).map(str::to_string);
    let present: Vec<String> = rows.iter().filter_map(|row| id_of(row)).collect();
    let mut ids: Vec<String> = ledger
        .map(|ledger| ledger.options_added.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|id| present.contains(id))
        .cloned()
        .collect();
    for row in rows {
        if let Some(id) = id_of(row)
            && earlier_huddle_row(provider, row)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// Records the provider's pick in models.toml when it has none (see [`pick_to_record`]). An
/// unreadable models.toml, settings.json or ledger is an error and nothing is written, so the
/// caller leaves the provider's rows and agents as they are. A recorded pick is never changed,
/// a pick saved after the read included: the write checks for an entry under the file's lock.
pub fn record(paths: &Paths, provider: &Provider) -> Result<(), KeptPickError> {
    let recorded = match models_file::chosen(&paths.config_dir, provider.id) {
        Ok(None) => Recorded::Missing,
        Ok(Some(ids)) => Recorded::Ids(ids),
        Err(error) => return Err(KeptPickError::Models(error)),
    };
    if recorded != Recorded::Missing {
        return Ok(());
    }
    let (_, doc) = load_doc(&settings_path(paths)).map_err(KeptPickError::Settings)?;
    let ledger = read_ledger(&ledger_path(paths, provider.id)).map_err(KeptPickError::Settings)?;
    let written = written_rows(provider, &doc, ledger.as_ref());
    match pick_to_record(provider, &recorded, &written) {
        Some(ids) => models_file::set_chosen_if_absent(&paths.config_dir, provider.id, &ids)
            .map(|_| ())
            .map_err(KeptPickError::Models),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_catalog::providers::provider_by_id;
    use serde_json::json;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn q6_pick_to_record_table() {
        let kimi = provider_by_id("kimi").expect("kimi");
        let cases: [(Recorded, Vec<String>, Option<Vec<String>>); 7] = [
            // A fresh setup: nothing written, the newest built-in model.
            (Recorded::Missing, ids(&[]), Some(ids(&["kimi-k3.1-pro"]))),
            // An old install: what huddle wrote, in that order.
            (
                Recorded::Missing,
                ids(&["kimi-k3"]),
                Some(ids(&["kimi-k3"])),
            ),
            (
                Recorded::Missing,
                ids(&["kimi-k2.6", "kimi-k3"]),
                Some(ids(&["kimi-k2.6", "kimi-k3"])),
            ),
            // A known id loses its [1m] suffix; repeats go.
            (
                Recorded::Missing,
                ids(&["kimi-k3[1m]", "kimi-k3"]),
                Some(ids(&["kimi-k3"])),
            ),
            // An id the catalog no longer knows is kept as written.
            (
                Recorded::Missing,
                ids(&["kimi-k0-retired"]),
                Some(ids(&["kimi-k0-retired"])),
            ),
            // A recorded pick, an empty one included, stays.
            (Recorded::Ids(ids(&["kimi-k3"])), ids(&[]), None),
            (Recorded::Ids(Vec::new()), ids(&["kimi-k3"]), None),
        ];
        for (recorded, written, want) in cases {
            assert_eq!(
                pick_to_record(kimi, &recorded, &written),
                want,
                "{recorded:?} {written:?}"
            );
        }
    }

    #[test]
    fn c02_pick_to_record_drops_ids_that_are_not_plain() {
        let kimi = provider_by_id("kimi").expect("kimi");
        let newest_id = newest(kimi).expect("newest").id.to_string();
        let long_id = format!("kimi-{}", "a".repeat(92));
        assert_eq!(long_id.len(), 97);
        let cases: [(Vec<String>, Option<Vec<String>>); 3] = [
            // No plain id left: the newest built-in model, as with nothing written.
            (ids(&["kimi-k3 beta"]), Some(vec![newest_id])),
            // An id past the length limit goes; the plain one stays.
            (
                vec![long_id, "kimi-k3".to_string()],
                Some(ids(&["kimi-k3"])),
            ),
            (ids(&["kimi-k3"]), Some(ids(&["kimi-k3"]))),
        ];
        for (written, want) in cases {
            assert_eq!(
                pick_to_record(kimi, &Recorded::Missing, &written),
                want,
                "{written:?}"
            );
        }
    }

    #[test]
    fn q6_written_rows_are_the_ledgers_then_earlier_huddle_rows_still_in_the_file() {
        let kimi = provider_by_id("kimi").expect("kimi");
        let doc = json!({"modelPicker": {"options": [
            {"model": "kimi-k2.6", "label": "Kimi K2.6"},
            {"model": "kimi-k3", "label": "Kimi K3", "behavesAs": "claude-opus-5-5"},
            {"model": "kimi-k3.1-pro", "label": "my own row", "behavesAs": "claude-opus-5-5"},
            {"model": "glm-5.4", "label": "GLM 5.4"}
        ]}});
        let doc = doc.as_object().expect("object").clone();
        let ledger = ModelLedger {
            options_added: ids(&["kimi-k3", "kimi-k2.7-code"]),
            ..ModelLedger::default()
        };
        assert_eq!(
            written_rows(kimi, &doc, Some(&ledger)),
            ids(&["kimi-k3", "kimi-k2.6"])
        );
        assert_eq!(
            written_rows(kimi, &doc, None),
            ids(&["kimi-k2.6", "kimi-k3"])
        );
        assert!(written_rows(kimi, &Map::new(), Some(&ledger)).is_empty());
    }
}
