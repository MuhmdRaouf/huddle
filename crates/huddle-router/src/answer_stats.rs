//! huddle-router: the numbers one answer adds to its history row, filled in as the answer passes.

/// What the router learned about one answer; a field stays `None` until the router sees it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AnswerStats {
    /// Whether the answer is an event stream; known once its head arrives.
    pub stream: Option<bool>,
}
