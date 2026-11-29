//! X227: huddle asks each provider for its model list with the user's key, at most once a day (or
//! once a minute when the picker asks), keeps the ids the lane claims and reads the built-in list
//! with "list unknown" on any failure.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use huddle_catalog::providers::Provider;
use huddle_config::env::Env;
use huddle_dashboard::model_list::{
    ASK_TIMEOUT, ListSource, ModelListView, ModelLists, Trigger, catalog_list_urls,
};
use huddle_dashboard::quota::UrlFor;
use huddle_keystore::port::SecretString;
use huddle_router::keycache::{KeyRead, KeySources};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};

const T0: u64 = 1_794_000_000_000;
const HOUR: u64 = 3_600_000;

fn client() -> Arc<UpstreamClient> {
    Arc::new(UpstreamClient::new(UpstreamConfig {
        env: Env::with(&[]),
        roots: rustls::RootCertStore::empty(),
        idle: Duration::from_secs(1),
    }))
}

fn key_of(provider: &'static Provider) -> SecretString {
    SecretString::new(format!("made-up-key-{}", provider.id))
}

fn url_for(urls: Vec<(&'static str, String)>) -> UrlFor {
    Arc::new(move |provider| {
        urls.iter()
            .find(|(id, _)| *id == provider.id)
            .map(|(_, url)| url.clone())
    })
}

fn lists(urls: Vec<(&'static str, String)>) -> Arc<ModelLists> {
    ModelLists::new(
        client(),
        Arc::new(|provider| {
            let file: KeyRead = Arc::new(|| Ok(None));
            KeySources {
                env_key: Some(key_of(provider)),
                os: None,
                file,
            }
        }),
        url_for(urls),
    )
}

fn enabled(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

async fn answering(status: u16, body: &str) -> FakeUpstream {
    let body = body.to_owned();
    FakeUpstream::start(move |_, _| Step::answer(status, &body)).await
}

fn header(fake: &FakeUpstream, index: usize, name: &str) -> Option<String> {
    fake.requests()[index]
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

const KIMI_BODY: &str = r#"{"object":"list","data":[
 {"id":"kimi-k9","object":"model","owned_by":"moonshot"},
 {"id":"moonshot-v1-8k","object":"model","owned_by":"moonshot"},
 {"id":"kimi-k9","object":"model","owned_by":"moonshot"},
 {"id":"kimi bad id","object":"model"},
 {"id":"kimi-k8-turbo","object":"model"}]}"#;

fn built_in_ids(id: &str) -> Vec<String> {
    huddle_catalog::providers::provider_by_id(id)
        .expect("a provider")
        .builtin
        .iter()
        .map(|m| m.id.to_owned())
        .collect()
}

#[tokio::test]
async fn x227_a_list_keeps_only_ids_the_lane_claims() {
    let fake = answering(200, KIMI_BODY).await;
    let lists = lists(vec![("kimi", format!("{}/v1/models", fake.url()))]);
    lists.refresh(T0, &enabled(&["kimi"]), Trigger::Daily).await;
    let view = lists.view().remove("kimi").expect("kimi row");
    assert_eq!(
        view,
        ModelListView {
            ids: vec!["kimi-k9".to_owned(), "kimi-k8-turbo".to_owned()],
            source: ListSource::Live,
            fetched_ms: Some(T0),
            error: None,
            unverified: true,
        }
    );
    let request = &fake.requests()[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1/models");
}

#[tokio::test]
async fn x227_an_id_with_a_path_or_quote_is_dropped() {
    let fake = answering(
        200,
        r#"{"data":[{"id":"kimi-/../x"},{"id":"kimi-a\"b"},{"id":"kimi-.."},{"id":"kimi-k9"}]}"#,
    )
    .await;
    let lists = lists(vec![("kimi", format!("{}/v1/models", fake.url()))]);
    lists.refresh(T0, &enabled(&["kimi"]), Trigger::Daily).await;
    assert_eq!(lists.view()["kimi"].ids, vec!["kimi-k9".to_owned()]);
}

#[tokio::test]
async fn x227_a_failure_reads_built_in_with_list_unknown() {
    let big = format!(
        r#"{{"data":[{{"id":"kimi-k9"}}],"pad":"{}"}}"#,
        "x".repeat(300 * 1024)
    );
    let cases: Vec<(u16, String)> = vec![
        (500, r#"{"data":[{"id":"kimi-k9"}]}"#.to_owned()),
        (200, "not json".to_owned()),
        (200, r#"{"models":["kimi-k9"]}"#.to_owned()),
        (200, r#"{"data":[{"id":"moonshot-v1-8k"}]}"#.to_owned()),
        (200, big),
    ];
    for (status, body) in cases {
        let fake = answering(status, &body).await;
        let lists = lists(vec![("kimi", format!("{}/v1/models", fake.url()))]);
        lists.refresh(T0, &enabled(&["kimi"]), Trigger::Daily).await;
        let view = lists.view().remove("kimi").expect("a row");
        assert_eq!(view.source, ListSource::BuiltIn, "{status} {}", body.len());
        assert_eq!(view.ids, built_in_ids("kimi"));
        assert_eq!(view.error.as_deref(), Some("list unknown"));
        assert_eq!(view.fetched_ms, Some(T0));
    }

    // A host that does not answer is the same.
    let closed = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let down_url = format!("{}/v1/models", closed.url());
    drop(closed);
    let lists_down = lists(vec![("kimi", down_url)]);
    lists_down
        .refresh(T0, &enabled(&["kimi"]), Trigger::Daily)
        .await;
    assert_eq!(lists_down.view()["kimi"].source, ListSource::BuiltIn);

    // A provider with no list URL reads the built-in list without an ask.
    let no_url = lists(vec![]);
    no_url.refresh(T0, &enabled(&["zai"]), Trigger::Daily).await;
    let zai = &no_url.view()["zai"];
    assert_eq!(zai.ids, built_in_ids("zai"));
    assert_eq!(zai.error.as_deref(), Some("list unknown"));

    // A provider that sends its head and then nothing gives up at the ask's ceiling, 10 s by
    // default and 1 s here.
    assert_eq!(ASK_TIMEOUT, Duration::from_secs(10));
    let silent = FakeUpstream::start(|_, _| Step::sse_head_then_silence()).await;
    let lists = ModelLists::with_ask_timeout(
        client(),
        Arc::new(|provider| KeySources {
            env_key: Some(key_of(provider)),
            os: None,
            file: Arc::new(|| Ok(None)),
        }),
        url_for(vec![("kimi", format!("{}/v1/models", silent.url()))]),
        Duration::from_secs(1),
    );
    let started = Instant::now();
    tokio::time::timeout(
        Duration::from_secs(5),
        lists.refresh(T0, &enabled(&["kimi"]), Trigger::Daily),
    )
    .await
    .expect("the ask ends at its own ceiling");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(lists.view()["kimi"].error.as_deref(), Some("list unknown"));
}

#[tokio::test]
async fn x227_daily_asks_once_per_24_hours() {
    let fake = answering(200, KIMI_BODY).await;
    let lists = lists(vec![("kimi", format!("{}/v1/models", fake.url()))]);
    let on = enabled(&["kimi"]);
    lists.refresh(T0, &on, Trigger::Daily).await;
    assert_eq!(fake.requests().len(), 1);
    lists.refresh(T0 + 23 * HOUR, &on, Trigger::Daily).await;
    assert_eq!(fake.requests().len(), 1, "a day has not passed");
    lists.refresh(T0 + 24 * HOUR, &on, Trigger::Daily).await;
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(lists.view()["kimi"].fetched_ms, Some(T0 + 24 * HOUR));
}

#[tokio::test]
async fn x227_picker_asks_at_most_once_a_minute() {
    let fake = answering(200, KIMI_BODY).await;
    let lists = lists(vec![("kimi", format!("{}/v1/models", fake.url()))]);
    let on = enabled(&["kimi"]);
    lists.refresh(T0, &on, Trigger::Picker).await;
    lists.refresh(T0 + 59_999, &on, Trigger::Picker).await;
    assert_eq!(fake.requests().len(), 1);
    lists.refresh(T0 + 60_000, &on, Trigger::Picker).await;
    assert_eq!(fake.requests().len(), 2);
    // The daily tick right after a picker ask asks nothing.
    lists.refresh(T0 + 61_000, &on, Trigger::Daily).await;
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn x227_the_key_goes_only_to_its_provider_and_never_into_the_view() {
    let kimi = answering(200, KIMI_BODY).await;
    let zai = answering(200, r#"{"data":[{"id":"glm-9"},{"id":"kimi-k9"}]}"#).await;
    let lists = lists(vec![
        ("kimi", format!("{}/v1/models", kimi.url())),
        ("zai", format!("{}/api/paas/v4/models", zai.url())),
    ]);
    lists
        .refresh(T0, &enabled(&["kimi", "zai"]), Trigger::Daily)
        .await;
    assert_eq!(
        header(&kimi, 0, "authorization").as_deref(),
        Some("Bearer made-up-key-kimi")
    );
    // Z.ai takes the raw key.
    assert_eq!(
        header(&zai, 0, "authorization").as_deref(),
        Some("made-up-key-zai")
    );
    let view = lists.view();
    assert_eq!(view["zai"].ids, vec!["glm-9".to_owned()]);
    let json = serde_json::to_string(&view).expect("json");
    assert!(!json.contains("made-up-key"), "{json}");
    assert!(json.contains(r#""source":"live""#), "{json}");
}

#[tokio::test]
async fn x227_a_refused_key_is_read_again_next_time() {
    let asked = Arc::new(AtomicUsize::new(0));
    let fake = FakeUpstream::start(move |_, _| {
        if asked.fetch_add(1, Ordering::SeqCst) == 0 {
            Step::answer(401, "{}")
        } else {
            Step::answer(200, KIMI_BODY)
        }
    })
    .await;
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let url = format!("{}/v1/models", fake.url());
    let lists = ModelLists::new(
        client(),
        Arc::new(move |_| {
            let counted = Arc::clone(&counted);
            let file: KeyRead = Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(Some(SecretString::new("made-up-key".to_owned())))
            });
            KeySources {
                env_key: None,
                os: None,
                file,
            }
        }),
        url_for(vec![("kimi", url)]),
    );
    let on = enabled(&["kimi"]);
    lists.refresh(T0, &on, Trigger::Picker).await;
    assert_eq!(lists.view()["kimi"].source, ListSource::BuiltIn);
    lists.refresh(T0 + 60_000, &on, Trigger::Picker).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2, "the key is read again");
    assert_eq!(lists.view()["kimi"].source, ListSource::Live);
}

#[tokio::test]
async fn x227_a_base_url_moves_the_ask() {
    let env = Env::with(&[("KIMI_BASE_URL", "http://127.0.0.1:7777/anthropic")]);
    let urls = catalog_list_urls(&env);
    let kimi = huddle_catalog::providers::provider_by_id("kimi").expect("kimi");
    assert_eq!(
        urls(kimi).as_deref(),
        Some("http://127.0.0.1:7777/v1/models")
    );
    let zai = huddle_catalog::providers::provider_by_id("zai").expect("zai");
    assert_eq!(urls(zai).as_deref(), zai.models_url);
}
