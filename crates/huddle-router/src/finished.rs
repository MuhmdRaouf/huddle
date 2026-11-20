//! huddle-router: what a finished request becomes: its history row, its failure reason and its
//! token counts.

use huddle_history::Row;

use crate::rows::RecentRow;
use crate::sse::Usage;
use crate::trace::Conn;

/// The history row of a finished request; its project is unknown until a log names it.
pub(crate) fn history_row(row: &RecentRow) -> Row {
    Row {
        at_ms: row.at_ms,
        session: row.session.clone(),
        project: None,
        agent: row.agent.clone(),
        model: row.model.clone(),
        lane: row.lane.clone(),
        status: row.status,
        reason: row.reason.clone(),
        ttft_ms: row.ttft_ms,
        dur_ms: row.dur_ms,
        tokens_in: row.tokens_in,
        cache_read: row.cache_read,
        cache_write: row.cache_write,
        tokens_out: row.tokens_out,
        stop: row.stop.clone(),
        upstream_id: row.upstream_id.clone(),
        stream: row.stats.stream,
        router_us: row.router_us,
        req_bytes: row.stats.req_bytes,
        resp_bytes: row.stats.resp_bytes,
        attempts: row.stats.attempts,
        conn: row.stats.attempts.and(row.conn).map(|conn| match conn {
            Conn::Fresh => 0,
            Conn::Reused => 1,
        }),
        dial_ms: row.stats.attempts.and(row.dial_ms),
        capture: row.capture,
        cache_write_1h: row.cache_write_1h,
    }
}

/// The status the router records when the client left before the answer.
pub(crate) const CLIENT_LEFT: u16 = 499;

/// A failure on the lane's side. Status 0 stands for a request that never got an answer;
/// a client that left is not a lane problem.
pub(crate) fn is_error(status: u16) -> bool {
    status != CLIENT_LEFT && (status == 0 || status >= 400)
}

pub(crate) fn reason(status: u16, error: Option<&str>) -> Option<String> {
    if !is_error(status) && status != CLIENT_LEFT {
        return None;
    }
    let text = error.map(str::to_lowercase).unwrap_or_default();
    let word = if text.contains("timeout") || text.contains("timed out") {
        "timeout"
    } else if text.contains("refused") {
        "refused"
    } else {
        match status {
            429 => "quota",
            529 => "overloaded",
            CLIENT_LEFT => "client left",
            _ => "upstream",
        }
    };
    Some(word.to_string())
}

/// Every token the prompt cost, cache reads and writes included.
pub(crate) fn prompt_tokens(usage: &Usage) -> u64 {
    [
        usage.input_tokens,
        usage.cache_creation_input_tokens,
        usage.cache_read_input_tokens,
    ]
    .into_iter()
    .flatten()
    .map(non_negative)
    .sum()
}

pub(crate) fn non_negative(tokens: i64) -> u64 {
    tokens.max(0) as u64
}
