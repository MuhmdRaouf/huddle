//! huddle-router: the rows the live state keeps and the dashboard shows. The recorder fills them
//! and the dashboard's snapshot carries them.

use crate::answer_stats::AnswerStats;
use crate::live::{LaneMeta, LaneStats};
use crate::recent_counts::CauseCount;
use crate::stats::percentile;
use crate::trace::Conn;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LastError {
    pub at_ms: u64,
    pub lane: String,
    pub model: String,
    pub status: u16,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LaneRow {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub models: String,
    pub setup: Option<String>,
    pub key: Option<bool>,
    pub requests: u64,
    pub errors: u64,
    pub ttft_p50_ms: Option<u64>,
    pub ttft_p95_ms: Option<u64>,
    /// The same value as `ttft_p50_ms`.
    pub ttft_p50: Option<u64>,
    pub last: Option<LaneLast>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// The lane's latest answer in the last 15 minutes was a 429 for quota.
    pub quota_out: bool,
    /// Why the lane's requests failed in the last 15 minutes, most common first.
    pub causes: Vec<CauseCount>,
}

/// The status of a lane's latest answer and when it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LaneLast {
    pub status: u16,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RecentRow {
    pub id: u64,
    /// Moves to a new number from the ring's counter when the row is created and when its agent
    /// or tokens are credited, so a feed sends a row again when it changes.
    pub rev: u64,
    pub at_ms: u64,
    pub session: Option<String>,
    pub model: String,
    pub lane: String,
    pub status: u16,
    pub reason: Option<String>,
    pub ttft_ms: Option<u64>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    /// The agent the request is credited to; filled from the session logs.
    pub agent: Option<String>,
    pub dur_ms: u64,
    pub router_ms: Option<u64>,
    /// `fresh` or `reused`: the socket the first attempt ran on.
    pub conn: Option<Conn>,
    /// DNS, connect and TLS milliseconds of a fresh dial; `None` for a reused socket.
    pub dial_ms: Option<u64>,
    /// Microseconds the router held the request before the first attempt left.
    pub router_us: Option<u64>,
    #[serde(skip)]
    pub stats: AnswerStats,
    #[serde(skip)]
    pub capture: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    #[serde(skip)]
    pub cache_write_1h: Option<u64>,
    pub stop: Option<String>,
    /// The upstream's `request-id`, the key that joins a request to a session log line.
    pub upstream_id: Option<String>,
    /// How many sessions readings have left this row without its agent or tokens; past
    /// `PENDING_READS` it no longer counts as awaiting credit. Not part of the JSON.
    #[serde(skip)]
    pub(crate) pending_reads: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct InFlightRow {
    pub id: u64,
    pub started_ms: u64,
    pub last_byte_ms: u64,
    pub session: Option<String>,
    pub model: String,
    pub lane: String,
    pub agent: Option<String>,
}

pub(crate) fn lane_row(meta: &LaneMeta, stats: Option<&LaneStats>) -> LaneRow {
    let empty = LaneStats::default();
    let stats = stats.unwrap_or(&empty);
    let mut sorted: Vec<u64> = stats.ttfts.iter().copied().collect();
    sorted.sort_unstable();
    LaneRow {
        id: meta.id.clone(),
        name: meta.name.clone(),
        enabled: meta.enabled,
        models: meta.models.clone(),
        setup: meta.setup.clone(),
        key: meta.key,
        requests: stats.requests,
        errors: stats.errors,
        ttft_p50_ms: percentile(&sorted, 50),
        ttft_p95_ms: percentile(&sorted, 95),
        ttft_p50: percentile(&sorted, 50),
        last: stats.last,
        tokens_in: stats.tokens_in,
        tokens_out: stats.tokens_out,
        quota_out: false,
        causes: Vec::new(),
    }
}
