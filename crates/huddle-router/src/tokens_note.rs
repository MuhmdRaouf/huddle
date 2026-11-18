//! huddle-router: why a history row has no token counts. A row whose counts are known has no
//! note; the other rows get one of four codes and a plain sentence.

use huddle_history::{CREDIT_WAIT_MS, Row};

/// The status of a request the client abandoned before the answer ended.
const CLIENT_LEFT_STATUS: u16 = 499;

/// The note for a row at `now_ms`: a code and its text, `None` when the counts are known.
pub fn tokens_note(row: &Row, now_ms: u64) -> Option<(&'static str, &'static str)> {
    if row.usage_known() {
        return None;
    }
    if row.status == CLIENT_LEFT_STATUS {
        return Some((
            "client_left",
            "The client left before the answer ended, so the count is unknown.",
        ));
    }
    // Only a Claude row waits: Claude Code's session log never credits a provider's request.
    if row.lane == "anthropic" && now_ms.saturating_sub(row.at_ms) < CREDIT_WAIT_MS {
        return Some((
            "waiting",
            "Waiting for Claude Code's session log. It usually lands within a minute.",
        ));
    }
    if row.lane == "anthropic" {
        return Some((
            "not_in_log",
            "The answer was not read by the router and no session log names this request.",
        ));
    }
    Some(("no_usage", "The provider's answer carried no token counts."))
}
