//! huddle-router: the numbers one answer adds to its history row, filled in as the answer passes.

/// What the router learned about one answer; a field stays `None` until the router sees it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AnswerStats {
    /// Whether the answer is an event stream; known once its head arrives.
    pub stream: Option<bool>,
    /// How many attempts the request took until its head arrived: 1 or 2.
    pub attempts: Option<u8>,
    /// Bytes of the request body handed to the upstream.
    pub req_bytes: Option<u64>,
    /// Bytes of the answer handed to the client; set when the answer ends.
    pub resp_bytes: Option<u64>,
}
