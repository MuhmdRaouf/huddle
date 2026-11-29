//! huddle-router: keycheck.
//!
//! Proves a stored provider key with one small request: one `POST /v1/messages`, one output
//! token, no redirects, a 20 second ceiling, the key only in the `authorization` header. The
//! status decides the verdict, and for 400, 403, 404 and 422 the error body may show the refusal
//! is about the ping model, not the key. At most 4 KiB of that body is read, only to make that
//! one call; the rest is dropped, and no error text is ever kept.

use std::time::Duration;

use http_body_util::BodyExt;
use huddle_catalog::providers::Provider;
use hyper::body::Bytes;
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, StatusCode, Uri};
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokio::time::Instant;

use crate::upstream::{
    ConnGuard, FailureCode, RequestBody, UpstreamAnswer, UpstreamClient, UpstreamRequest,
    upstream_url,
};

/// The one request's ceiling, the error body read included.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// The most of an error body the check reads; a longer body is not read as a model error.
const BODY_CAP: usize = 4096;

/// What the provider's answer said about the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The provider answered 2xx: the key works.
    Accepted,
    /// 402 or 429: the key is good but the provider takes no requests yet (quota or balance).
    Limited,
    /// The provider took the key, but the ping model is not on this account: a 400, 404 or 422
    /// whose error body is about the model, or a 403 whose body names the model, with no key or
    /// account word in any field.
    ModelUnavailable,
    /// 401, or a 403 whose body is not about the model: the provider rejected the key.
    Refused,
    /// Any other status, kept so the report can name it.
    Unexpected(u16),
    /// A network failure, a timeout or an unusable base URL: no answer at all.
    Unknown,
}

/// One request, 20 s, no redirect. A network failure, timeout or unusable base URL is Unknown.
pub async fn check_key(base_url: &str, key: &str, model: &str, client: &UpstreamClient) -> Verdict {
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let request = match build_request(base_url, key, model) {
        Ok(request) => request,
        Err(_) => return Verdict::Unknown,
    };
    let answer = match tokio::time::timeout_at(deadline, client.send(request)).await {
        Ok(Ok(answer)) => answer,
        // A timeout and a network failure look the same from here, and neither keeps text.
        _ => return Verdict::Unknown,
    };
    let UpstreamAnswer {
        status,
        mut body,
        conn,
        ..
    } = answer;
    let head = if may_name_the_model(status) {
        read_capped(client.idle(), deadline, &mut body).await
    } else {
        None
    };
    let verdict = verdict_of(status, head.as_deref().unwrap_or_default());
    drain(client.idle(), body, conn).await;
    verdict
}

/// The model the check asks for: the provider's `ping` model.
pub fn ping_model(provider: &Provider) -> &'static str {
    provider.ping
}

/// The one request: trailing `/` collapsed off the base, `/v1/messages`, the key in
/// `authorization` alone and `host` naming the upstream, which HTTP/1.1 requires. Any part that
/// cannot ride the wire is `EUpstream`, read as Unknown.
fn build_request(base_url: &str, key: &str, model: &str) -> Result<UpstreamRequest, FailureCode> {
    let target =
        Uri::try_from(base_url.trim_end_matches('/')).map_err(|_| FailureCode::EUpstream)?;
    let host = target.authority().ok_or(FailureCode::EUpstream)?.as_str();
    let headers = request_headers(host, key)?;
    Ok(UpstreamRequest {
        url: upstream_url(&target, "/v1/messages")?,
        method: Method::POST,
        headers,
        body: RequestBody::Whole(Bytes::from(format!(
            r#"{{"model":"{model}","max_tokens":1,"messages":[{{"role":"user","content":"ping"}}]}}"#
        ))),
    })
}

/// The four headers the check sends. A value that is not a legal header byte string is
/// `EUpstream`, never a panic and never a leaked key.
fn request_headers(host: &str, key: &str) -> Result<HeaderMap, FailureCode> {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("host", host.to_string()),
        ("authorization", format!("Bearer {key}")),
        ("anthropic-version", "2023-06-01".to_string()),
        ("content-type", "application/json".to_string()),
    ] {
        let value = HeaderValue::from_str(&value).map_err(|_| FailureCode::EUpstream)?;
        headers.insert(name, value);
    }
    Ok(headers)
}

/// The statuses whose error body may show the refusal is about the model, not the key.
fn may_name_the_model(status: StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 404 | 422)
}

/// The status decides; for 400, 404 and 422 an error body about the model means the key was
/// taken, and a 403 only when the body names the model itself. 401 is always Refused. `body` is
/// read for that one call and never kept.
fn verdict_of(status: StatusCode, body: &[u8]) -> Verdict {
    let sign = model_sign(body);
    match status.as_u16() {
        200..=299 => Verdict::Accepted,
        403 if sign == Some(ModelSign::Named) => Verdict::ModelUnavailable,
        400 | 404 | 422 if sign.is_some() => Verdict::ModelUnavailable,
        401 | 403 => Verdict::Refused,
        402 | 429 => Verdict::Limited,
        code => Verdict::Unexpected(code),
    }
}

/// The error answer shape every provider shares: `{"error": {"type", "code", "message", "param"}}`.
#[derive(Deserialize)]
struct ErrorAnswer {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    #[serde(rename = "type")]
    kind: Option<String>,
    code: Option<ErrorCode>,
    message: Option<String>,
    param: Option<String>,
}

/// `code` is a string at some providers and a number at others; only a string can name the model.
#[derive(Deserialize)]
#[serde(untagged)]
enum ErrorCode {
    Text(String),
    Other(IgnoredAny),
}

/// Words that tie an error to the key or the account: any one of them in any field keeps the
/// status's own verdict.
const KEY_WORDS: [&str; 8] = [
    "key",
    "auth",
    "token",
    "credential",
    "revok",
    "suspend",
    "banned",
    "disabled",
];

/// True when `text`, already lowercased, holds any of the key words.
fn names_a_key_word(text: &[u8]) -> bool {
    KEY_WORDS.iter().any(|word| {
        text.windows(word.len())
            .any(|window| window == word.as_bytes())
    })
}

/// How an error body points at the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelSign {
    /// `param` is `model`, or `code` or `message` contains `model`.
    Named,
    /// Only `type` is `not_found_error`; the body names no model.
    NotFound,
}

/// How the body points at the model, or `None` when the body holds a key word anywhere, does not
/// decode or names no model. The key words are checked first, so no model sign outweighs them.
fn model_sign(body: &[u8]) -> Option<ModelSign> {
    if names_a_key_word(&body.to_ascii_lowercase()) {
        return None;
    }
    let ErrorAnswer { error } = serde_json::from_slice::<ErrorAnswer>(body).ok()?;
    let lower = |field: Option<&str>| field.unwrap_or_default().to_ascii_lowercase();
    let kind = lower(error.kind.as_deref());
    let code = match &error.code {
        Some(ErrorCode::Text(text)) => text.to_ascii_lowercase(),
        Some(ErrorCode::Other(_)) | None => String::new(),
    };
    let message = lower(error.message.as_deref());
    let param = lower(error.param.as_deref());
    // The decoded fields are checked again: a JSON escape such as `\u006bey` hides a word from
    // the raw text.
    if [&kind, &code, &message, &param]
        .iter()
        .any(|field| names_a_key_word(field.as_bytes()))
    {
        return None;
    }
    if param == "model" || code.contains("model") || message.contains("model") {
        Some(ModelSign::Named)
    } else if kind == "not_found_error" {
        Some(ModelSign::NotFound)
    } else {
        None
    }
}

/// Reads the body to its end if it fits in `BODY_CAP` bytes before the check's deadline. A body
/// that runs longer, stalls past the client's idle budget or breaks is `None`.
async fn read_capped(idle: Duration, deadline: Instant, body: &mut Incoming) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    loop {
        let wait = deadline.min(Instant::now() + idle);
        match tokio::time::timeout_at(wait, body.frame()).await {
            Ok(None) => return Some(head),
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    if head.len() + data.len() > BODY_CAP {
                        return None;
                    }
                    head.extend_from_slice(&data);
                }
            }
            Ok(Some(Err(_))) | Err(_) => return None,
        }
    }
}

/// Reads the rest of the answer body to its end so the connection returns to the pool, dropping
/// every byte. A body that stalls past the client's idle budget or breaks only loses the
/// connection; the verdict is already decided.
async fn drain(idle: Duration, mut body: Incoming, conn: ConnGuard) {
    while let Ok(Some(Ok(_))) = tokio::time::timeout(idle, body.frame()).await {}
    conn.finish();
}
