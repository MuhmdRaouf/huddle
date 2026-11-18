//! huddle-router: the text endpoint.
//!
//! One captured request's stored text as JSON, read from `text.db` on a blocking thread. The
//! store is opened read-only and only when the file exists, so a read never creates anything.

use std::path::{Path, PathBuf};

use hyper::header::{CACHE_CONTROL, HeaderValue};
use hyper::{Response, StatusCode};
use serde_json::json;

use crate::dashboard::plain;
use crate::server::{RespBody, json_answer};
use huddle_history::{FetchedText, TextStore};

/// The `capture` number a query string asks for: `capture=<digits>` among `&`-separated pairs.
fn capture_of(query: &str) -> Option<u64> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("capture="))
        .and_then(|value| value.parse().ok())
}

/// Each part as a string; bytes that are not UTF-8 become U+FFFD.
fn strings(parts: &[Vec<u8>]) -> Vec<String> {
    parts
        .iter()
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

fn body_of(text: &FetchedText) -> String {
    json!({
        "system": strings(&text.system),
        "tools": strings(&text.tools),
        "messages": strings(&text.messages),
        "answer": strings(&text.answer),
        "flags": text.flags,
    })
    .to_string()
}

/// What one read found.
enum Found {
    Text(FetchedText),
    Nothing,
}

fn read(db: &Path, capture: u64) -> Result<Found, huddle_history::HistoryError> {
    if !db.exists() {
        return Ok(Found::Nothing);
    }
    Ok(match TextStore::open_read(db)?.get(capture)? {
        Some(text) => Found::Text(text),
        None => Found::Nothing,
    })
}

/// The answer for `GET /huddle-router/text?<query>`: 400 for a missing or bad `capture`, 404 when
/// no text is stored for it, 200 with the JSON otherwise. Never cached.
pub async fn answer(db: PathBuf, query: &str) -> Response<RespBody> {
    let Some(capture) = capture_of(query) else {
        return plain(StatusCode::BAD_REQUEST, "capture must be a number");
    };
    let mut response = match tokio::task::spawn_blocking(move || read(&db, capture)).await {
        Ok(Ok(Found::Text(text))) => json_answer(StatusCode::OK, body_of(&text)),
        Ok(Ok(Found::Nothing)) => plain(StatusCode::NOT_FOUND, "no text for that request"),
        Ok(Err(_)) | Err(_) => plain(StatusCode::INTERNAL_SERVER_ERROR, "text unavailable"),
    };
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
