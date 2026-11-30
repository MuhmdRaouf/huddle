//! huddle-dashboard: the model picker's two answers. A GET lists one provider's models, asked
//! when the picker opens; a POST saves the ticked ids through the pick path the daemon hands in,
//! the one the `models` command applies. No id the user sent, key, header or upstream body text
//! is ever part of an answer.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Limited};
use huddle_catalog::models::{base_id, claims, models_for};
use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_catalog::shown::shown_list;
use huddle_config::clock::now_ms;
use huddle_config::models_file;
use huddle_config::paths::Paths;
use hyper::body::Incoming;
use hyper::{Response, StatusCode};
use serde::{Deserialize, Serialize};

use crate::model_list::{ListSource, ModelListView, ModelLists, Trigger};
use huddle_router::server::{RespBody, json_answer};

/// The largest pick body read.
pub const MAX_BODY_BYTES: usize = 8 * 1024;
/// The most ids one pick holds.
pub const MAX_IDS: usize = 64;
/// The longest a pick body takes to arrive.
const BODY_WAIT: Duration = Duration::from_secs(10);

/// The rule and the path a pick goes through. The daemon hands one in; the dashboard never
/// stores an id any other way.
pub trait PickPath: Send + Sync {
    /// Whether `id` may be listed: the rule a pick checks each id by.
    fn listable(&self, provider: &'static Provider, id: &str) -> bool;
    /// Checks every id, then stores the pick and makes `/model` and the agent files follow it.
    /// A refused id stores nothing. Blocking: run it off the async task.
    fn pick(
        &self,
        paths: &Paths,
        provider: &'static Provider,
        current: Option<&[String]>,
        ids: &[String],
    ) -> PickResult;
}

/// What a pick did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickResult {
    /// An id was refused and nothing was written. The line names the id's place, never the id.
    Refused(String),
    Done(PickDone),
}

/// A pick that passed the id check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickDone {
    pub state: PickState,
    pub changed: bool,
    pub lines: Vec<String>,
}

/// Where a pick ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PickState {
    /// Stored, and `/model` and the agent files follow it.
    Applied,
    /// Stored only: the provider is not set up.
    NotSetUp,
    /// Not stored; nothing changed.
    SaveFailed,
    /// Stored, but settings.json or the agent files could not follow it.
    ApplyFailed,
}

impl PickState {
    fn failed(self) -> bool {
        matches!(self, PickState::SaveFailed | PickState::ApplyFailed)
    }
}

/// What the picker path needs: the list fetcher, the paths, and the pick path.
pub struct ModelPicker {
    pub lists: Arc<ModelLists>,
    pub paths: Paths,
    pub pick: Arc<dyn PickPath>,
}

/// One model as the picker shows it: `name` is the name a person reads (`Name (id)` only when
/// two rows share a name), `state` is `known`, `new` or `kept`, and `id` goes back in the POST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedModel {
    pub id: String,
    pub name: String,
    pub picked: bool,
    pub state: &'static str,
}

/// The GET answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListAnswer {
    pub provider: String,
    pub source: ListSource,
    pub error: Option<String>,
    pub models: Vec<ListedModel>,
    /// How many new models the list leaves out.
    pub more_new: usize,
}

/// The POST answer for a pick that passed the id check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PickAnswer {
    pub state: PickState,
    pub changed: bool,
    pub failed: bool,
    pub lines: Vec<String>,
    pub restart: bool,
}

/// The POST body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickBody {
    pub provider: String,
    pub ids: Vec<String>,
}

/// A request the picker path refuses, with its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub error: String,
}

impl Refusal {
    fn new(status: StatusCode, error: impl Into<String>) -> Refusal {
        Refusal {
            status,
            error: error.into(),
        }
    }

    fn unknown_provider() -> Refusal {
        Refusal::new(StatusCode::NOT_FOUND, "unknown provider")
    }

    fn answer(&self) -> Response<RespBody> {
        json_answer(
            self.status,
            serde_json::json!({ "error": self.error }).to_string(),
        )
    }
}

/// The models to show: the rows `shown_list` keeps (the known ids of a live list, else the
/// built-in list, then the new ones, then each picked or written id the list lacks) that the
/// lane claims and the rule allows.
pub fn list_answer(
    provider: &'static Provider,
    view: Option<&ModelListView>,
    picked: &[String],
    written: &[String],
    listable: &dyn Fn(&str) -> bool,
) -> ListAnswer {
    let (live, source, error) = match view {
        Some(view) if view.source == ListSource::Live => {
            (Some(view.ids.as_slice()), ListSource::Live, None)
        }
        Some(view) => (None, ListSource::BuiltIn, view.error.clone()),
        None => (None, ListSource::BuiltIn, None),
    };
    let error = match source {
        ListSource::Live => None,
        ListSource::BuiltIn => error.or_else(|| Some("list unknown".to_owned())),
    };
    let shown = shown_list(provider, live, picked, written);
    let models = shown
        .rows
        .into_iter()
        .filter(|row| claims(provider, &row.id) && listable(&row.id))
        .map(|row| ListedModel {
            picked: picked.iter().any(|p| base_id(p) == row.id),
            state: row.kind.word(),
            name: row.shown,
            id: row.id,
        })
        .collect();
    ListAnswer {
        provider: provider.id.to_owned(),
        source,
        error,
        models,
        more_new: shown.more_new,
    }
}

/// The POST answer for a finished pick: 500 when it failed, else 200.
pub fn pick_answer(done: PickDone) -> (StatusCode, PickAnswer) {
    let failed = done.state.failed();
    let answer = PickAnswer {
        restart: done.changed && done.state == PickState::Applied,
        state: done.state,
        changed: done.changed,
        failed,
        lines: done.lines,
    };
    let status = if failed {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };
    (status, answer)
}

/// Decodes a pick body. The refusal never holds the body's text: an unknown field may be a key.
pub fn decode_body(bytes: &[u8]) -> Result<PickBody, Refusal> {
    let body: PickBody = serde_json::from_slice(bytes).map_err(|_| {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "the body is not {\"provider\":<id>,\"ids\":[<id>...]}",
        )
    })?;
    if body.ids.len() > MAX_IDS {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            format!("a pick holds at most {MAX_IDS} ids"),
        ));
    }
    Ok(body)
}

/// The provider a query or body names, when it is enabled.
fn enabled_provider(id: &str, enabled: &[String]) -> Result<&'static Provider, Refusal> {
    match provider_by_id(id) {
        Some(provider) if enabled.iter().any(|e| e == provider.id) => Ok(provider),
        _ => Err(Refusal::unknown_provider()),
    }
}

/// The provider id of a `provider=<id>` query, the only form the GET takes.
fn queried_provider(query: Option<&str>) -> Result<&str, Refusal> {
    match query.and_then(|q| q.strip_prefix("provider=")) {
        Some(id) if !id.is_empty() && !id.contains(['&', '=']) => Ok(id),
        _ => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "the query is provider=<id>",
        )),
    }
}

/// The ids the provider shows in `/model` now. Blocking: it reads models.toml.
fn picked_now(paths: &Paths, provider: &Provider) -> Result<Option<Vec<String>>, Refusal> {
    models_file::chosen(&paths.config_dir, provider.id).map_err(|_| {
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not read the chosen models",
        )
    })
}

/// The model ids `/model` holds now: `modelPicker.options` of Claude Code's settings. An
/// unreadable file reads as none. Blocking: it reads settings.json.
fn written_now(paths: &Paths) -> Vec<String> {
    let text = std::fs::read_to_string(paths.claude_dir.join("settings.json")).ok();
    let doc: Option<serde_json::Value> = text.and_then(|text| serde_json::from_str(&text).ok());
    doc.as_ref()
        .and_then(|doc| doc.get("modelPicker")?.get("options")?.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("model")?.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Runs `job` on the blocking pool; a job that cannot finish is a 500.
async fn off_task<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(job).await.unwrap_or_else(|_| {
        Err(Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the pick did not finish",
        ))
    })
}

impl ModelPicker {
    /// The GET answer: asks the provider's list once (at most once a minute), then shapes it.
    pub async fn list(&self, query: Option<&str>, enabled: &[String]) -> Response<RespBody> {
        match self.try_list(query, enabled).await {
            Ok(answer) => json_answer(
                StatusCode::OK,
                serde_json::to_string(&answer).unwrap_or_default(),
            ),
            Err(refusal) => refusal.answer(),
        }
    }

    async fn try_list(
        &self,
        query: Option<&str>,
        enabled: &[String],
    ) -> Result<ListAnswer, Refusal> {
        let provider = enabled_provider(queried_provider(query)?, enabled)?;
        self.lists
            .refresh(now_ms(), &[provider.id.to_owned()], Trigger::Picker)
            .await;
        let view = self.lists.view().remove(provider.id);
        let paths = self.paths.clone();
        let (current, written) = off_task(move || {
            let current = picked_now(&paths, provider)?;
            Ok((current, written_now(&paths)))
        })
        .await?;
        let picked: Vec<String> = models_for(provider, current.as_deref())
            .into_iter()
            .map(|model| model.id)
            .collect();
        let rule = Arc::clone(&self.pick);
        let listable = move |id: &str| rule.listable(provider, id);
        Ok(list_answer(
            provider,
            view.as_ref(),
            &picked,
            &written,
            &listable,
        ))
    }

    /// The POST answer: reads at most `MAX_BODY_BYTES`, checks it, then applies the pick on
    /// the blocking pool.
    pub async fn save(&self, body: Incoming, enabled: &[String]) -> Response<RespBody> {
        match self.try_save(body, enabled).await {
            Ok((status, answer)) => {
                json_answer(status, serde_json::to_string(&answer).unwrap_or_default())
            }
            Err(refusal) => refusal.answer(),
        }
    }

    async fn try_save(
        &self,
        body: Incoming,
        enabled: &[String],
    ) -> Result<(StatusCode, PickAnswer), Refusal> {
        let too_big = || {
            Refusal::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("the body is over {MAX_BODY_BYTES} bytes"),
            )
        };
        let bytes = tokio::time::timeout(BODY_WAIT, Limited::new(body, MAX_BODY_BYTES).collect())
            .await
            .map_err(|_| Refusal::new(StatusCode::REQUEST_TIMEOUT, "the body did not arrive"))?
            .map_err(|_| too_big())?
            .to_bytes();
        let PickBody { provider, ids } = decode_body(&bytes)?;
        let provider = enabled_provider(&provider, enabled)?;
        let paths = self.paths.clone();
        let path = Arc::clone(&self.pick);
        let result = off_task(move || {
            let current = picked_now(&paths, provider)?;
            Ok(path.pick(&paths, provider, current.as_deref(), &ids))
        })
        .await?;
        match result {
            PickResult::Refused(line) => Err(Refusal::new(StatusCode::BAD_REQUEST, line)),
            PickResult::Done(done) => Ok(pick_answer(done)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kimi() -> &'static Provider {
        provider_by_id("kimi").expect("kimi")
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn live(ids: &[&str]) -> ModelListView {
        ModelListView {
            ids: strings(ids),
            source: ListSource::Live,
            fetched_ms: Some(1),
            error: None,
            unverified: true,
        }
    }

    fn any_id(_: &str) -> bool {
        true
    }

    #[test]
    fn x246_the_list_marks_picked_and_its_state() {
        let view = live(&["kimi-k9", "kimi-k3"]);
        let answer = list_answer(
            kimi(),
            Some(&view),
            &strings(&["kimi-k3", "kimi-k8"]),
            &[],
            &any_id,
        );
        let json = serde_json::to_value(&answer).expect("json");
        assert_eq!(
            json,
            serde_json::json!({
                "provider": "kimi", "source": "live", "error": null, "more_new": 0,
                "models": [
                    {"id": "kimi-k3", "name": "Kimi K3", "picked": true, "state": "known"},
                    {"id": "kimi-k9", "name": "Kimi K9", "picked": false, "state": "new"},
                    {"id": "kimi-k8", "name": "Kimi K8", "picked": true, "state": "kept"},
                ]
            })
        );
    }

    #[test]
    fn q1_the_answer_lists_known_then_new_then_kept_ones() {
        let view = live(&["kimi-k9", "kimi-k3", "kimi-k8", "kimi-k2.6", "kimi-k7"]);
        let answer = list_answer(
            kimi(),
            Some(&view),
            &strings(&["kimi-k8"]),
            &strings(&["kimi-k7", "glm-5.4"]),
            &any_id,
        );
        let ids: Vec<(&str, bool)> = answer
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.picked))
            .collect();
        assert_eq!(
            ids,
            [
                ("kimi-k3", false),
                ("kimi-k2.6", false),
                ("kimi-k7", false),
                ("kimi-k8", true),
                ("kimi-k9", false)
            ]
        );
    }

    #[test]
    fn x246_a_failed_ask_says_list_unknown() {
        let failed = ModelListView {
            ids: strings(&["kimi-k3"]),
            source: ListSource::BuiltIn,
            fetched_ms: Some(1),
            error: Some("list unknown".to_owned()),
            unverified: true,
        };
        for view in [Some(&failed), None] {
            let answer = list_answer(kimi(), view, &strings(&["kimi-k3"]), &[], &any_id);
            assert_eq!(answer.source, ListSource::BuiltIn);
            assert_eq!(answer.error.as_deref(), Some("list unknown"));
            assert!(answer.models.iter().any(|m| m.id == "kimi-k3" && m.picked));
        }
        let json =
            serde_json::to_value(list_answer(kimi(), None, &[], &[], &any_id)).expect("json");
        assert_eq!(json["source"], "built-in");
    }

    #[test]
    fn x246_unclaimed_and_claude_ids_never_listed() {
        let view = live(&[
            "claude-sonnet-4",
            "glm-5.4",
            "kimi-k3",
            "kimi-bad id",
            "kimi-../x",
        ]);
        let safe = |_: &str| true;
        let answer = list_answer(
            kimi(),
            Some(&view),
            &strings(&["claude-opus-4", "kimi-k3"]),
            &[],
            &safe,
        );
        let ids: Vec<&str> = answer.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["kimi-k3"]);
    }

    #[test]
    fn x246_a_bad_body_is_400_without_echo() {
        let pasted = "sk-paste-of-a-secret-key-1234";
        let unknown = format!(r#"{{"provider":"kimi","ids":[],"{pasted}":1}}"#);
        let many: Vec<String> = (0..=MAX_IDS).map(|n| format!("kimi-k{n}")).collect();
        let over = serde_json::json!({"provider": "kimi", "ids": many}).to_string();
        for body in [unknown.as_str(), over.as_str(), "not json", r#"{"ids":[]}"#] {
            let refusal = decode_body(body.as_bytes()).expect_err("refused");
            assert_eq!(refusal.status, StatusCode::BAD_REQUEST, "{body}");
            assert!(!refusal.error.contains(pasted));
        }
        let fine = decode_body(br#"{"provider":"kimi","ids":[]}"#).expect("empty ids");
        assert!(fine.ids.is_empty());
        let (status, answer) = pick_answer(PickDone {
            state: PickState::ApplyFailed,
            changed: true,
            lines: strings(&["could not update settings.json: denied"]),
        });
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(answer.failed && !answer.restart);
        let (status, answer) = pick_answer(PickDone {
            state: PickState::Applied,
            changed: true,
            lines: Vec::new(),
        });
        assert_eq!(status, StatusCode::OK);
        assert!(answer.restart && !answer.failed);
    }

    #[test]
    fn q4_the_answer_shows_names_and_states_and_no_price() {
        let view = live(&["kimi-k3", "kimi-K3", "kimi-k9", "kimi-a/b"]);
        let answer = list_answer(kimi(), Some(&view), &strings(&["kimi-k9"]), &[], &any_id);
        let json = serde_json::to_value(&answer).expect("json");
        assert_eq!(
            json["models"],
            serde_json::json!([
                {"id": "kimi-k3", "name": "Kimi K3 (kimi-k3)", "picked": false, "state": "known"},
                {"id": "kimi-K3", "name": "Kimi K3 (kimi-K3)", "picked": false, "state": "new"},
                {"id": "kimi-k9", "name": "Kimi K9", "picked": true, "state": "new"},
            ])
        );
        let text = json.to_string();
        assert!(!text.contains("price"), "{text}");
        let ids: Vec<String> = (10..40).map(|n| format!("kimi-n{n}")).collect();
        let many = ModelListView { ids, ..live(&[]) };
        let answer = list_answer(kimi(), Some(&many), &[], &[], &any_id);
        assert_eq!((answer.models.len(), answer.more_new), (20, 10));
    }
}
