//! huddle-dashboard: the text endpoint.
//!
//! One captured request's stored text as JSON, read from `text.db` on a blocking thread. The
//! store is opened read-only and only when the file exists, so a read never creates anything.
//! A message is cut at 1 MiB and the whole answer at 8 MiB, counted on the plain text; at most
//! two reads run at once. Compressed parts are unpacked here; one that does not unpack reads
//! `[not readable]` and sets the `UNREADABLE` flag.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyper::header::{CACHE_CONTROL, HeaderName, HeaderValue};
use hyper::{Response, StatusCode};
use serde_json::{Value, json};

use crate::dashboard::plain;
use huddle_history::{BoundedPart, BoundedText, TextStore};
use huddle_router::capture::zip::unpack_prefix;
use huddle_router::server::{RespBody, json_answer};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// The most bytes of one part the answer carries.
const PART_CAP: usize = 1024 * 1024;
/// The most bytes of text the whole answer carries.
const ANSWER_CAP: usize = 8 * 1024 * 1024;

/// `flags` bit: a stored part did not unpack, so it reads `[not readable]`.
const UNREADABLE: u8 = 16;
/// What a part that does not unpack reads as.
const NOT_READABLE: &str = "[not readable]";

/// Limits the reads that run at once: a read past the limit waits for a slot, then gives up.
pub struct TextReads {
    slots: Arc<Semaphore>,
    wait: Duration,
    deadline: Duration,
}

impl TextReads {
    pub fn new(at_once: usize, wait: Duration, deadline: Duration) -> TextReads {
        TextReads {
            slots: Arc::new(Semaphore::new(at_once)),
            wait,
            deadline,
        }
    }

    /// A slot, or None when none frees up within the wait.
    async fn slot(&self) -> Option<OwnedSemaphorePermit> {
        timeout(self.wait, Arc::clone(&self.slots).acquire_owned())
            .await
            .ok()?
            .ok()
    }
}

impl Default for TextReads {
    /// Two reads at once, a third waits 5 s; a whole read takes 10 s at most.
    fn default() -> TextReads {
        TextReads::new(2, Duration::from_secs(5), Duration::from_secs(10))
    }
}

/// The `capture` number a query string asks for: `capture=<digits>` among `&`-separated pairs.
fn capture_of(query: &str) -> Option<u64> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("capture="))
        .and_then(|value| value.parse().ok())
}

/// Each part as a string; bytes that are not UTF-8 become U+FFFD.
fn strings(parts: &[BoundedPart]) -> Vec<String> {
    parts
        .iter()
        .map(|part| match part.unreadable {
            true => NOT_READABLE.to_string(),
            false => String::from_utf8_lossy(&part.bytes).into_owned(),
        })
        .collect()
}

fn any_unreadable(text: &BoundedText) -> bool {
    [&text.system, &text.tools, &text.messages, &text.answer]
        .into_iter()
        .flatten()
        .any(|part| part.unreadable)
}

/// One `{in, index, bytes}` entry for each part that was cut: `bytes` is its full length.
fn cuts(text: &BoundedText) -> Vec<Value> {
    [
        ("system", &text.system),
        ("tools", &text.tools),
        ("messages", &text.messages),
        ("answer", &text.answer),
    ]
    .into_iter()
    .flat_map(|(name, parts)| {
        parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.cut())
            .map(move |(index, part)| json!({"in": name, "index": index, "bytes": part.len}))
    })
    .collect()
}

fn body_of(text: &BoundedText) -> String {
    let cuts = cuts(text);
    json!({
        "at_ms": text.at_ms,
        "system": strings(&text.system),
        "tools": strings(&text.tools),
        "messages": strings(&text.messages),
        "answer": strings(&text.answer),
        "flags": text.flags | if any_unreadable(text) { UNREADABLE } else { 0 },
        "cut": !cuts.is_empty(),
        "cuts": cuts,
    })
    .to_string()
}

/// What one read found.
enum Found {
    Text(BoundedText),
    Nothing,
}

fn read(db: &Path, capture: u64) -> Result<Found, huddle_history::HistoryError> {
    if !db.exists() {
        return Ok(Found::Nothing);
    }
    Ok(
        match TextStore::open_read(db)?.get_bounded(
            capture,
            PART_CAP,
            ANSWER_CAP,
            &unpack_prefix,
        )? {
            Some(text) => Found::Text(text),
            None => Found::Nothing,
        },
    )
}

/// The answer for `GET /huddle-router/text?<query>`: 400 for a missing or bad `capture`, 404 when
/// no text is stored for it, 503 when no read slot frees up or the read overruns its deadline,
/// 200 with the JSON otherwise. Never cached, never sniffed.
pub async fn answer(db: PathBuf, query: &str, reads: &TextReads) -> Response<RespBody> {
    let Some(capture) = capture_of(query) else {
        return plain(StatusCode::BAD_REQUEST, "capture must be a number");
    };
    let mut response = match timeout(reads.deadline, bounded_read(db, capture, reads)).await {
        Ok(Some(Ok(Found::Text(text)))) => json_answer(StatusCode::OK, body_of(&text)),
        Ok(Some(Ok(Found::Nothing))) => plain(StatusCode::NOT_FOUND, "no text for that request"),
        Ok(Some(Err(()))) => plain(StatusCode::INTERNAL_SERVER_ERROR, "text unavailable"),
        Ok(None) | Err(_) => plain(StatusCode::SERVICE_UNAVAILABLE, "text reads are busy"),
    };
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// One read under a slot, which the blocking thread holds until it ends. None: no slot.
async fn bounded_read(db: PathBuf, capture: u64, reads: &TextReads) -> Option<Result<Found, ()>> {
    let slot = reads.slot().await?;
    let done = tokio::task::spawn_blocking(move || {
        let found = read(&db, capture);
        drop(slot);
        found
    })
    .await;
    Some(match done {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(_)) | Err(_) => Err(()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn x112_a_third_reader_waits() {
        let reads = TextReads::new(2, Duration::from_millis(100), Duration::from_secs(10));
        let first = reads.slot().await.expect("first slot");
        let _second = reads.slot().await.expect("second slot");
        let started = std::time::Instant::now();
        assert!(reads.slot().await.is_none(), "a third reader is refused");
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "after waiting"
        );
        drop(first);
        assert!(reads.slot().await.is_some(), "a freed slot is taken");
    }

    #[tokio::test]
    async fn x112_a_busy_answer_is_503() {
        let reads = TextReads::new(1, Duration::from_millis(50), Duration::from_secs(10));
        let _held = reads.slot().await.expect("slot");
        let response = answer(PathBuf::from("/nonexistent/text.db"), "capture=1", &reads).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
