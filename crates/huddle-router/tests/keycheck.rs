use huddle_catalog::providers::provider_by_id;
use huddle_router::keycheck::{Verdict, check_key, ping_model};
use huddle_router::upstream::{UpstreamClient, UpstreamConfig};
use huddle_testkit::fake_upstream::{FakeUpstream, Step};
use std::time::Duration;

fn client() -> UpstreamClient {
    UpstreamClient::new(UpstreamConfig {
        env: huddle_config::env::Env::with(&[]),
        roots: rustls::RootCertStore::empty(),
        idle: Duration::from_secs(1),
    })
}

async fn verdict_for(status: u16) -> Verdict {
    let fake = FakeUpstream::start(move |_, _| Step::answer(status, "{}")).await;
    check_key(&fake.url(), "the-key", "glm-5.3-flash", &client()).await
}

#[tokio::test]
async fn statuses_map_to_verdicts() {
    assert_eq!(verdict_for(200).await, Verdict::Accepted);
    assert_eq!(verdict_for(401).await, Verdict::Refused);
    assert_eq!(verdict_for(403).await, Verdict::Refused);
    assert_eq!(verdict_for(429).await, Verdict::Limited);
    assert_eq!(verdict_for(402).await, Verdict::Limited);
    assert_eq!(verdict_for(500).await, Verdict::Unexpected(500));
}

#[tokio::test]
async fn k10_any_other_status_keeps_its_number() {
    assert_eq!(verdict_for(400).await, Verdict::Unexpected(400));
    assert_eq!(verdict_for(404).await, Verdict::Unexpected(404));
    assert_eq!(verdict_for(503).await, Verdict::Unexpected(503));
}

#[tokio::test]
async fn one_post_with_the_key_only_in_the_authorization_header() {
    let fake = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    let base = format!("{}///", fake.url());
    check_key(&base, "the-key", "glm-5.3-flash", &client()).await;
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/messages");
    assert_eq!(request.body, br#"{"model":"glm-5.3-flash","max_tokens":1,"messages":[{"role":"user","content":"ping"}]}"#);
    let auth: Vec<_> = request
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .collect();
    assert_eq!(auth.len(), 1);
    assert_eq!(auth[0].1, "Bearer the-key");
    assert!(!String::from_utf8_lossy(&request.body).contains("the-key"));
}

#[tokio::test]
async fn a_bad_url_is_unknown_not_a_panic() {
    assert_eq!(
        check_key("not a url", "k", "m", &client()).await,
        Verdict::Unknown
    );
}

/// Z.ai answers 400 to an HTTP/1.1 request without `Host`, so the check names the upstream's
/// host and port like any client.
#[tokio::test]
async fn the_check_sends_the_host_it_asks() {
    let fake = FakeUpstream::start(|_, _| Step::answer(200, "{}")).await;
    check_key(&fake.url(), "the-key", "glm-5.3-flash", &client()).await;
    let requests = fake.requests();
    let expected = format!("127.0.0.1:{}", fake.port());
    assert_eq!(requests[0].header("host"), Some(expected.as_str()));
}

#[test]
fn x231_zai_pings_glm_5_4() {
    assert_eq!(ping_model(provider_by_id("zai").expect("zai")), "glm-5.4");
    for id in ["zai", "kimi", "deepseek", "minimax", "qwen"] {
        let provider = provider_by_id(id).expect("provider");
        assert_eq!(ping_model(provider), provider.ping, "{id}");
    }
}

async fn verdict_for_answer(status: u16, body: impl Into<String>, key: &str) -> Verdict {
    let body: String = body.into();
    let fake = FakeUpstream::start(move |_, _| Step::answer(status, body.as_bytes())).await;
    check_key(&fake.url(), key, "glm-5.4", &client()).await
}

#[tokio::test]
async fn x240_a_model_not_found_answer_means_the_key_was_taken() {
    let body = r#"{"type":"error","error":{"type":"not_found_error","message":"model: glm-5.4"}}"#;
    assert_eq!(
        verdict_for_answer(404, body, "good-key").await,
        Verdict::ModelUnavailable
    );
}

#[tokio::test]
async fn x240_a_plan_locked_model_on_403_keeps_the_key() {
    let body = r#"{"error":{"code":"1311","message":"this model is not included in your plan"}}"#;
    assert_eq!(
        verdict_for_answer(403, body, "good-key").await,
        Verdict::ModelUnavailable
    );
}

#[tokio::test]
async fn x240_a_bad_key_is_refused() {
    let body = r#"{"error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
    assert_eq!(
        verdict_for_answer(401, body, "bad-key").await,
        Verdict::Refused
    );
}

#[tokio::test]
async fn x240_a_key_error_on_403_is_still_refused() {
    let body = r#"{"error":{"message":"model access denied: invalid api key"}}"#;
    assert_eq!(
        verdict_for_answer(403, body, "good-key").await,
        Verdict::Refused
    );
}

#[tokio::test]
async fn x240_an_empty_or_huge_body_keeps_todays_verdict() {
    assert_eq!(
        verdict_for_answer(404, "{}", "good-key").await,
        Verdict::Unexpected(404)
    );
    let padding = "m".repeat(5000);
    let huge = format!(r#"{{"error":{{"type":"not_found_error","message":"model {padding}"}}}}"#);
    assert!(huge.len() > 4096);
    assert_eq!(
        verdict_for_answer(404, huge, "good-key").await,
        Verdict::Unexpected(404)
    );
}

/// Made-up shapes, not taken from any provider: a numeric code and a `param` naming the model.
#[tokio::test]
async fn x240_a_numeric_code_or_a_model_param_still_reads_as_a_model_error() {
    let numeric = r#"{"error":{"code":1211,"message":"Unknown Model, check the model name"}}"#;
    assert_eq!(
        verdict_for_answer(400, numeric, "good-key").await,
        Verdict::ModelUnavailable
    );
    let param = r#"{"error":{"param":"model","message":"unsupported value"}}"#;
    assert_eq!(
        verdict_for_answer(422, param, "good-key").await,
        Verdict::ModelUnavailable
    );
    let rate = r#"{"error":{"type":"not_found_error","message":"model: glm-5.4"}}"#;
    assert_eq!(
        verdict_for_answer(429, rate, "good-key").await,
        Verdict::Limited
    );
    assert_eq!(
        verdict_for_answer(401, rate, "good-key").await,
        Verdict::Refused
    );
}

/// A 403 is the one status where a model error stores a key that would otherwise be refused, so
/// any key or account word in any field keeps it refused.
#[tokio::test]
async fn x240_a_403_key_error_with_a_model_trigger_is_still_refused() {
    let not_found = r#"{"error":{"type":"not_found_error","message":"invalid api key"}}"#;
    assert_eq!(
        verdict_for_answer(403, not_found, "bad-key").await,
        Verdict::Refused
    );
    let param = r#"{"error":{"param":"model","code":"invalid_api_key"}}"#;
    assert_eq!(
        verdict_for_answer(403, param, "bad-key").await,
        Verdict::Refused
    );
}

#[tokio::test]
async fn x240_a_403_auth_type_naming_a_model_is_refused() {
    let body =
        r#"{"error":{"type":"authentication_error","message":"not allowed to use model glm-5.4"}}"#;
    assert_eq!(
        verdict_for_answer(403, body, "bad-key").await,
        Verdict::Refused
    );
}

#[tokio::test]
async fn x240_a_403_not_found_that_names_no_model_is_refused() {
    let body = r#"{"error":{"type":"not_found_error","message":"Not Found"}}"#;
    assert_eq!(
        verdict_for_answer(403, body, "bad-key").await,
        Verdict::Refused
    );
    assert_eq!(
        verdict_for_answer(404, body, "good-key").await,
        Verdict::ModelUnavailable
    );
}

#[tokio::test]
async fn x240_a_403_naming_an_account_state_is_refused() {
    for body in [
        r#"{"error":{"message":"access to model glm-5.4 disabled: account suspended"}}"#,
        r#"{"error":{"message":"model access revoked"}}"#,
        r#"{"error":{"message":"model glm-5.4: user banned"}}"#,
        r#"{"error":{"message":"model glm-5.4 is disabled"}}"#,
    ] {
        assert_eq!(
            verdict_for_answer(403, body, "bad-key").await,
            Verdict::Refused,
            "{body}"
        );
    }
}

#[tokio::test]
async fn x240_a_403_key_word_in_any_other_field_is_refused() {
    let body = r#"{"error":{"message":"model glm-5.4 not allowed","reason":"invalid key"}}"#;
    assert_eq!(
        verdict_for_answer(403, body, "bad-key").await,
        Verdict::Refused
    );
}
