//! Counting the successful Anthropic rows whose tokens are still unknown.

use crate::error::HistoryError;
use crate::history::{History, UNKNOWN_USAGE, to_db};

const DAY_MS: u64 = 86_400_000;

/// How many rows of a window still have no token count, split by what a reader can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnknownCounts {
    /// Rows that carry an upstream id: a session log could still name them.
    pub with_id: u64,
    /// Of `with_id`, the rows more than a day old: the logs had their chance.
    pub older_than_day: u64,
    /// Rows with no upstream id: no log can ever name them.
    pub without_id: u64,
}

impl History {
    /// Counts the status-200 Anthropic rows of the last `window_ms` whose tokens are unknown.
    /// Reads through the time index, like `missing_usage`.
    pub fn unknown_usage_counts(
        &self,
        now_ms: u64,
        window_ms: u64,
    ) -> Result<UnknownCounts, HistoryError> {
        let sql = format!(
            "SELECT COALESCE(SUM(upstream_id IS NOT NULL), 0),
                    COALESCE(SUM(upstream_id IS NOT NULL AND at_ms < ?2), 0),
                    COALESCE(SUM(upstream_id IS NULL), 0)
             FROM requests INDEXED BY requests_at_ms
             WHERE at_ms >= ?1 AND status = 200 AND lane = 'anthropic' AND {UNKNOWN_USAGE}"
        );
        let since = now_ms.saturating_sub(window_ms);
        let day_ago = now_ms.saturating_sub(DAY_MS);
        let (with_id, older, without_id): (i64, i64, i64) =
            self.conn
                .query_row(&sql, [to_db(since), to_db(day_ago)], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        Ok(UnknownCounts {
            with_id: count(with_id),
            older_than_day: count(older),
            without_id: count(without_id),
        })
    }
}
