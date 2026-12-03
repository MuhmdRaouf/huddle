//! Request history in SQLite: one row per finished request, written off the caller's thread,
//! filled with usage later, and queried for the dashboard. The crate takes a path and plain values;
//! it knows nothing of the router, state folders or prices.

mod error;
mod history;
mod query;
mod row;
mod scan;
mod schema;
mod text;
mod unknown;
mod writer;
mod zone;

/// How long a row waits for a session log to credit its tokens.
pub const CREDIT_WAIT_MS: u64 = 3_600_000;

pub use error::HistoryError;
pub use history::{History, missing_usage_sql};
pub use query::{
    Bounds, Bucket, Cursor, Facet, FacetCounts, Filter, GroupBy, ModelUsage, Narrow, Page,
    Percentiles, SearchResult, Sort, SortKey, StatusClass, THREADS_BETA, Total, Values,
};
pub use row::{Credit, Range, Row, Shape};
pub use scan::ScanBudget;
pub use schema::{COLUMNS, STEPS, VERSION};
pub use text::{
    BoundedPart, BoundedText, FetchedText, Hash, StoredPart, StoredText, TextStore, Unpack,
    text_path,
};
pub use unknown::UnknownCounts;
pub use writer::{LazyHistory, Writer};
pub use zone::Zone;

#[cfg(test)]
mod p13_same_answers;
