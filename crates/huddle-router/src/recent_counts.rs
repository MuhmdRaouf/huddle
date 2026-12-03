//! What the dashboard derives from the live state, counted by the server so the snapshot can go
//! without the rows: the window counts and each session's totals over the same window, from the
//! per-model samples, and each lane's failure causes, from the recent rows.

use std::collections::{BTreeMap, HashMap};

use huddle_history::THREADS_BETA;

use crate::rows::{LaneRow, RecentRow};
use crate::stats::{ModelSeries, WINDOW_MS, window_ttft};

const CLIENT_LEFT: u16 = 499;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct RecentCounts {
    /// Finished requests in the window that ended with 499.
    pub cancelled_15m: u32,
    /// Finished requests in the window that failed on the lane's side: an error status (400 or more,
    /// not 499) or none at all (0).
    pub failed_15m: u32,
    /// First-token p50 over every finished request in the window, all models ranked together.
    pub ttft_p50: Option<u64>,
    /// First-token p95 over the same requests.
    pub ttft_p95: Option<u64>,
    /// Finished requests in the window, by the session that sent them.
    pub by_session: BTreeMap<String, SessionCounts>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SessionCounts {
    pub requests: u32,
    pub errors: u32,
    /// Fresh input plus cache writes plus cache reads.
    pub tokens_in: u64,
    pub cache_read: u64,
    pub tokens_out: u64,
}

/// One failure cause of a lane in the window: the router's reason, else the status.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CauseCount {
    pub cause: String,
    pub count: u32,
}

/// A failure on the lane's side: an error status, but not a client that left and not a
/// message-threads refusal, which the client resends without the beta.
fn is_error(row: &RecentRow) -> bool {
    row.status >= 400 && row.status != CLIENT_LEFT && row.reason.as_deref() != Some(THREADS_BETA)
}

/// The window's counts from every model's samples, so they cover the whole 15 minutes however
/// many requests it holds. Visits each sample once. A series keeps 2000 samples and at most 64
/// models are tracked, so a request past either limit is not counted.
pub fn count(models: &HashMap<String, ModelSeries>, now_ms: u64) -> RecentCounts {
    let since = now_ms.saturating_sub(WINDOW_MS);
    let (ttft_p50, ttft_p95) = window_ttft(models, now_ms);
    let mut counts = RecentCounts {
        ttft_p50,
        ttft_p95,
        ..RecentCounts::default()
    };
    for sample in models
        .values()
        .flat_map(|series| series.samples.iter())
        .filter(|sample| sample.at_ms >= since)
    {
        counts.cancelled_15m += u32::from(sample.cancelled);
        counts.failed_15m += u32::from(sample.failed);
        let Some(session) = &sample.session else {
            continue;
        };
        if !counts.by_session.contains_key(&**session) {
            counts
                .by_session
                .insert(session.to_string(), SessionCounts::default());
        }
        let Some(entry) = counts.by_session.get_mut(&**session) else {
            continue;
        };
        entry.requests += 1;
        entry.errors += u32::from(sample.failed);
        entry.tokens_in += sample.tokens_in;
        entry.cache_read += sample.cache_read;
        entry.tokens_out += sample.tokens_out;
    }
    counts
}

/// Sets each lane's `quota_out` and `causes` from the rows in the window.
pub fn mark_lanes(lanes: &mut [LaneRow], recent: &[RecentRow], now_ms: u64) {
    let since = now_ms.saturating_sub(WINDOW_MS);
    for lane in lanes {
        let rows: Vec<&RecentRow> = recent
            .iter()
            .filter(|row| row.lane == lane.id && row.at_ms >= since)
            .collect();
        lane.quota_out = rows
            .iter()
            .max_by_key(|row| row.at_ms)
            .is_some_and(|row| row.status == 429 && row.reason.as_deref() == Some("quota"));
        let mut causes: Vec<CauseCount> = Vec::new();
        // Oldest first, so equal counts keep the order the causes first appeared in.
        for row in rows.into_iter().rev() {
            if !is_error(row) {
                continue;
            }
            let cause = row.reason.clone().unwrap_or_else(|| row.status.to_string());
            match causes.iter_mut().find(|c| c.cause == cause) {
                Some(found) => found.count += 1,
                None => causes.push(CauseCount { cause, count: 1 }),
            }
        }
        causes.sort_by_key(|c| std::cmp::Reverse(c.count));
        lane.causes = causes;
    }
}
