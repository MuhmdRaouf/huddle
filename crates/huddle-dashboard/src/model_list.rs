//! huddle-dashboard: model lists. Each enabled provider's own list of models, asked with the
//! user's key off the request path: at most once a day, or once a minute when the picker asks.
//! Only the ids the provider's lane claims are kept. Any failure reads the built-in list with
//! "list unknown". The key is read as a lane reads it, sent only to that provider's list URL and
//! never kept in a view.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use http_body_util::BodyExt;
use huddle_catalog::models::{claims, plain_id};
use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_config::env::Env;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, StatusCode, Uri};
use serde_json::Value;
use tokio::task::JoinSet;

use huddle_router::keycache::{KEY_BUDGET, KeyAnswer, KeyCache, STORE_SHARE};
use huddle_router::upstream::{RequestBody, UpstreamClient, UpstreamRequest, upstream_url};

pub use crate::quota::{KeysFor, UrlFor};

/// The fewest milliseconds between two daily asks of one provider.
const DAILY_GAP_MS: u64 = 24 * 3_600_000;
/// The fewest milliseconds between two asks the picker starts.
const PICKER_GAP_MS: u64 = 60_000;
/// One ask's ceiling, key read to last byte.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// The most answer bytes read.
const BODY_CAP: usize = 256 * 1024;
/// The most ids a listing may hold; one with more is a failed listing.
const MAX_IDS: usize = 500;
/// What the view says when an ask fails or its answer does not parse.
const UNKNOWN: &str = "list unknown";

/// What starts an ask: the router's daily tick or the picker opening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Daily,
    Picker,
}

impl Trigger {
    fn gap_ms(self) -> u64 {
        match self {
            Trigger::Daily => DAILY_GAP_MS,
            Trigger::Picker => PICKER_GAP_MS,
        }
    }
}

/// Where a view's ids come from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListSource {
    Live,
    BuiltIn,
}

/// One provider's models as the picker shows them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModelListView {
    pub ids: Vec<String>,
    pub source: ListSource,
    pub fetched_ms: Option<u64>,
    pub error: Option<String>,
    /// True until the list URL has been confirmed against a live key.
    pub unverified: bool,
}

impl ModelListView {
    fn built_in(provider: &Provider, fetched_ms: Option<u64>) -> ModelListView {
        ModelListView {
            ids: provider.builtin.iter().map(|m| m.id.to_owned()).collect(),
            source: ListSource::BuiltIn,
            fetched_ms,
            error: Some(UNKNOWN.to_owned()),
            unverified: true,
        }
    }

    fn live(ids: Vec<String>, fetched_ms: u64) -> ModelListView {
        ModelListView {
            ids,
            source: ListSource::Live,
            fetched_ms: Some(fetched_ms),
            error: None,
            unverified: true,
        }
    }
}

/// The catalog's list URL for each provider, moved by a non-empty `<P>_BASE_URL` in `env` to
/// that URL's scheme and host, as the quota ask is.
pub fn catalog_list_urls(env: &Env) -> UrlFor {
    crate::quota::moved_urls(env, |provider| provider.models_url)
}

#[derive(Default)]
struct Book {
    views: BTreeMap<String, ModelListView>,
    /// When each provider was last asked, in the caller's clock.
    asked_ms: HashMap<String, u64>,
}

pub struct ModelLists {
    client: Arc<UpstreamClient>,
    keys_for: KeysFor,
    url_for: UrlFor,
    ask_timeout: Duration,
    keys: Mutex<HashMap<String, Arc<KeyCache>>>,
    book: Mutex<Book>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ModelLists {
    pub fn new(client: Arc<UpstreamClient>, keys_for: KeysFor, url_for: UrlFor) -> Arc<ModelLists> {
        ModelLists::with_ask_timeout(client, keys_for, url_for, ASK_TIMEOUT)
    }

    /// As `new`, with `ask_timeout` as each ask's ceiling in place of `ASK_TIMEOUT`; a longer
    /// value is held to `ASK_TIMEOUT`.
    pub fn with_ask_timeout(
        client: Arc<UpstreamClient>,
        keys_for: KeysFor,
        url_for: UrlFor,
        ask_timeout: Duration,
    ) -> Arc<ModelLists> {
        Arc::new(ModelLists {
            client,
            keys_for,
            url_for,
            ask_timeout: ask_timeout.min(ASK_TIMEOUT),
            keys: Mutex::new(HashMap::new()),
            book: Mutex::new(Book::default()),
        })
    }

    /// The last list of each provider asked so far, by provider id.
    pub fn view(&self) -> BTreeMap<String, ModelListView> {
        lock(&self.book).views.clone()
    }

    /// Asks every enabled provider whose last ask is older than the trigger's gap, all at once,
    /// and stores the lists. A provider with no list URL reads its built-in list without an ask.
    pub async fn refresh(&self, now_ms: u64, enabled: &[String], trigger: Trigger) {
        let due = self.claim(now_ms, enabled, trigger.gap_ms());
        let mut asks = JoinSet::new();
        for (provider, url) in due {
            let key = self.key_cache(provider);
            let client = Arc::clone(&self.client);
            let ceiling = self.ask_timeout;
            asks.spawn(async move {
                let ids = tokio::time::timeout(ceiling, ask(&client, provider, &url, &key))
                    .await
                    .ok()
                    .flatten();
                let view = match ids {
                    Some(ids) => ModelListView::live(ids, now_ms),
                    None => ModelListView::built_in(provider, Some(now_ms)),
                };
                (provider.id, view)
            });
        }
        while let Some(done) = asks.join_next().await {
            if let Ok((id, view)) = done {
                lock(&self.book).views.insert(id.to_owned(), view);
            }
        }
    }

    /// The providers to ask now with their URLs, marked as asked so a second caller skips them.
    fn claim(
        &self,
        now_ms: u64,
        enabled: &[String],
        gap_ms: u64,
    ) -> Vec<(&'static Provider, String)> {
        let mut book = lock(&self.book);
        let mut due = Vec::new();
        for id in enabled {
            let Some(provider) = provider_by_id(id) else {
                continue;
            };
            let Some(url) = (self.url_for)(provider) else {
                book.views
                    .entry(id.clone())
                    .or_insert_with(|| ModelListView::built_in(provider, None));
                continue;
            };
            let fresh = book
                .asked_ms
                .get(id)
                .is_some_and(|at| now_ms.saturating_sub(*at) < gap_ms);
            if !fresh {
                book.asked_ms.insert(id.clone(), now_ms);
                due.push((provider, url));
            }
        }
        due
    }

    fn key_cache(&self, provider: &'static Provider) -> Arc<KeyCache> {
        let mut keys = lock(&self.keys);
        let cache = keys
            .entry(provider.id.to_owned())
            .or_insert_with(|| Arc::new(KeyCache::new((self.keys_for)(provider), STORE_SHARE)));
        Arc::clone(cache)
    }
}

/// One ask: the claimed ids, or `None` on any failure.
async fn ask(
    client: &UpstreamClient,
    provider: &'static Provider,
    url: &str,
    keys: &KeyCache,
) -> Option<Vec<String>> {
    let KeyAnswer::Found(key) = keys.get(KEY_BUDGET).await else {
        return None;
    };
    let request = build_request(url, provider, key.expose())?;
    let answer = client.send(request).await.ok()?;
    let status = answer.status;
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        // The key is refused: the next ask reads the stores again.
        keys.clear();
    }
    let mut body = answer.body;
    let conn = answer.conn;
    let bytes = read_capped(&mut body).await;
    conn.finish();
    if !status.is_success() {
        return None;
    }
    parse(provider, &bytes?)
}

/// The body up to the cap; `None` when it fails or runs past the cap.
async fn read_capped(body: &mut hyper::body::Incoming) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.ok()?;
        if let Some(data) = frame.data_ref() {
            if bytes.len() + data.len() > BODY_CAP {
                return None;
            }
            bytes.extend_from_slice(data);
        }
    }
    Some(bytes)
}

/// A GET with `host` naming the upstream and the key in `authorization`: raw for Z.ai, which
/// takes no `Bearer`, and `Bearer` for the rest.
fn build_request(url: &str, provider: &Provider, key: &str) -> Option<UpstreamRequest> {
    let target = Uri::try_from(url).ok()?;
    let authority = target.authority()?.as_str().to_owned();
    let path = target
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_owned();
    let authorization = if provider.id == "zai" {
        key.to_owned()
    } else {
        format!("Bearer {key}")
    };
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_str(&authority).ok()?);
    let mut value = HeaderValue::from_str(&authorization).ok()?;
    value.set_sensitive(true);
    headers.insert("authorization", value);
    headers.insert("accept", HeaderValue::from_static("application/json"));
    let origin = Uri::try_from(format!("{}://{}", target.scheme_str()?, authority)).ok()?;
    Some(UpstreamRequest {
        url: upstream_url(&origin, &path).ok()?,
        method: Method::GET,
        headers,
        body: RequestBody::Whole(hyper::body::Bytes::new()),
    })
}

/// `data[].id` in answer order, kept when the lane claims it and `plain_id` passes (ids become
/// agent file names and settings entries, so a path or quote never passes), repeats dropped.
/// `None` when the shape differs, no id is kept, or more than 500 are.
fn parse(provider: &Provider, body: &[u8]) -> Option<Vec<String>> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let data = json.get("data")?.as_array()?;
    let mut ids: Vec<String> = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if plain_id(id) && claims(provider, id) && ids.iter().all(|kept| kept != id) {
            if ids.len() == MAX_IDS {
                return None;
            }
            ids.push(id.to_owned());
        }
    }
    (!ids.is_empty()).then_some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_router::keycache::KeySources;
    use huddle_router::upstream::UpstreamConfig;

    fn lists_with(ask_timeout: Duration) -> Arc<ModelLists> {
        let client = Arc::new(UpstreamClient::new(UpstreamConfig {
            env: Env::with(&[]),
            roots: rustls::RootCertStore::empty(),
            idle: Duration::from_secs(1),
        }));
        ModelLists::with_ask_timeout(
            client,
            Arc::new(|_| KeySources {
                env_key: None,
                os: None,
                file: Arc::new(|| Ok(None)),
            }),
            Arc::new(|_| None),
            ask_timeout,
        )
    }

    #[test]
    fn x241_an_ask_timeout_never_passes_the_ceiling() {
        assert_eq!(lists_with(Duration::from_secs(60)).ask_timeout, ASK_TIMEOUT);
        assert_eq!(
            lists_with(Duration::from_secs(1)).ask_timeout,
            Duration::from_secs(1)
        );
    }

    #[test]
    fn q4_a_listing_keeps_plain_ids_and_more_than_500_is_a_failed_listing() {
        let kimi = provider_by_id("kimi").expect("kimi");
        let body = br#"{"data":[{"id":"kimi-k3"},{"id":"kimi-../../x"},{"id":"kimi-a b"},
            {"id":"kimi-a/b"},{"id":"kimi-k9\n"},{"id":"kimi-k9\u0000"},{"id":"kimi-k9[1m]"},
            {"id":"kimi-k9"},{"id":"moonshot-v1"},{"id":"kimi-k3"}]}"#;
        assert_eq!(
            parse(kimi, body),
            Some(vec![
                "kimi-k3".to_owned(),
                "kimi-k9[1m]".to_owned(),
                "kimi-k9".to_owned()
            ])
        );
        let many = |n: usize| {
            let rows: Vec<String> = (0..n).map(|i| format!(r#"{{"id":"kimi-n{i}"}}"#)).collect();
            format!(r#"{{"data":[{}]}}"#, rows.join(","))
        };
        assert_eq!(
            parse(kimi, many(500).as_bytes()).map(|ids| ids.len()),
            Some(500)
        );
        assert_eq!(parse(kimi, many(501).as_bytes()), None);
        const { assert!(BODY_CAP <= 1024 * 1024, "the stricter cap stays") };
    }
}
