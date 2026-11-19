/// One finished request. Times are epoch milliseconds; a token count of `None` is unknown.
/// No prompt, key or header value has a field here, so none can reach the database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    pub at_ms: u64,
    pub session: Option<String>,
    pub project: Option<String>,
    pub agent: Option<String>,
    pub model: String,
    pub lane: String,
    pub status: u16,
    pub reason: Option<String>,
    pub ttft_ms: Option<u64>,
    pub dur_ms: u64,
    pub tokens_in: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub tokens_out: Option<u64>,
    pub stop: Option<String>,
    pub upstream_id: Option<String>,
    /// Whether the answer streamed; `None` when no answer head arrived.
    pub stream: Option<bool>,
    /// Microseconds the router held the request before the first attempt left.
    pub router_us: Option<u64>,
    /// Bytes of the request body the router sent upstream; `None` when no body was sent.
    pub req_bytes: Option<u64>,
    /// Bytes of the answer the router handed to the client; `None` when no answer began.
    pub resp_bytes: Option<u64>,
    /// Attempts the request took before an answer began (1 or 2); `None` when none answered.
    pub attempts: Option<u8>,
    /// The connection that carried the answer: 0 a fresh dial, 1 a pooled socket; `None` when
    /// none answered.
    pub conn: Option<u8>,
    /// DNS, connect and TLS milliseconds of that dial; `None` on a pooled socket, when no dial
    /// step finished and when none answered.
    pub dial_ms: Option<u64>,
    /// The id the router gave the request while capture was on; `None` when capture was off.
    pub capture: Option<u64>,
    /// Cache-write tokens kept for one hour, a part of `cache_write`; `None` when the answer
    /// gave no split.
    pub cache_write_1h: Option<u64>,
}

/// Counts of what a captured request held and asked for, kept in the request's history row.
/// Numbers only: no text, name or hash. `None` is unknown: the body was not JSON or the request
/// has no answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Shape {
    /// Messages in the conversation.
    pub msgs: Option<i64>,
    /// Tools offered.
    pub tools: Option<i64>,
    /// `tool_use` blocks in the messages.
    pub tool_uses: Option<i64>,
    /// `tool_result` blocks in the messages.
    pub tool_results: Option<i64>,
    /// Serialized length of the system prompt.
    pub system_bytes: Option<i64>,
    /// Serialized length of the last user message.
    pub last_user_bytes: Option<i64>,
    /// `image` blocks in the messages.
    pub images: Option<i64>,
    /// `document` blocks in the messages.
    pub docs: Option<i64>,
    /// The request's `max_tokens`.
    pub max_tokens: Option<i64>,
    /// 1 when extended thinking was asked for, 0 when not.
    pub thinking: Option<i64>,
    /// The request's `thinking.budget_tokens`.
    pub thinking_budget: Option<i64>,
    /// `tool_use` blocks in the answer.
    pub answer_tool_calls: Option<i64>,
}

impl Row {
    /// Whether any token count of the row is known. This is the one meaning of "usage known":
    /// the history queries, the credit pass and the dashboard's note all agree with it.
    pub fn usage_known(&self) -> bool {
        self.tokens_in.is_some()
            || self.cache_read.is_some()
            || self.cache_write.is_some()
            || self.tokens_out.is_some()
    }
}

/// Usage and attribution read later from a session log, matched to a row by `upstream_id`.
/// `usage` is (input, cache read, cache write, output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub upstream_id: String,
    pub agent: Option<String>,
    pub project: Option<String>,
    pub usage: (u64, u64, u64, u64),
    pub stop: Option<String>,
}

/// A half-open time window: `from_ms <= at_ms < to_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub from_ms: u64,
    pub to_ms: u64,
}
