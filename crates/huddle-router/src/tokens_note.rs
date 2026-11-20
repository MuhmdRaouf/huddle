//! huddle-router: why a history row has no token counts. A row whose counts are known has no
//! note; the other rows get one of four codes and a plain sentence.

use huddle_history::{CREDIT_WAIT_MS, Row};

/// The status of a request the client abandoned before the answer ended.
const CLIENT_LEFT_STATUS: u16 = 499;

/// Why a row has no token counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokensNote {
    ClientLeft,
    Waiting,
    NotInLog,
    NoUsage,
}

impl TokensNote {
    /// The stable code the dashboard reads.
    pub fn code(self) -> &'static str {
        match self {
            Self::ClientLeft => "client_left",
            Self::Waiting => "waiting",
            Self::NotInLog => "not_in_log",
            Self::NoUsage => "no_usage",
        }
    }

    /// The plain sentence the dashboard shows.
    pub fn text(self) -> &'static str {
        match self {
            Self::ClientLeft => "The client left before the answer ended, so the count is unknown.",
            Self::Waiting => {
                "Waiting for Claude Code's session log. It usually lands within a minute."
            }
            Self::NotInLog => {
                "The answer was not read by the router and no session log names this request."
            }
            Self::NoUsage => "The provider's answer carried no token counts.",
        }
    }
}

/// The note for a row at `now_ms`, `None` when the counts are known.
pub fn tokens_note(row: &Row, now_ms: u64) -> Option<TokensNote> {
    if row.usage_known() {
        return None;
    }
    if row.status == CLIENT_LEFT_STATUS {
        return Some(TokensNote::ClientLeft);
    }
    // Only a Claude row waits: Claude Code's session log never credits a provider's request.
    if row.lane == "anthropic" && now_ms.saturating_sub(row.at_ms) < CREDIT_WAIT_MS {
        return Some(TokensNote::Waiting);
    }
    if row.lane == "anthropic" {
        return Some(TokensNote::NotInLog);
    }
    Some(TokensNote::NoUsage)
}
