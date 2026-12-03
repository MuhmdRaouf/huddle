use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};

use crate::scan::{BytesInterner, Interner, Sums, push_bytes, push_digits, text_at, value_text};

use rusqlite::types::{Value, ValueRef};
use rusqlite::{Row as SqlRow, StatementStatus, params_from_iter};

use crate::error::HistoryError;
use crate::history::{History, from_db, to_db};
use crate::row::{Range, Row};
use crate::zone::Zone;

const MAX_PAGE: u64 = 500;

/// The reason word of a request the router refused for its message-threads beta. The client
/// resends without the beta, so the refusal is a request and never an error.
macro_rules! threads_beta {
    () => {
        "threads beta"
    };
}
pub const THREADS_BETA: &str = threads_beta!();

/// A request counts as an error on status 0 or 4xx/5xx, except 499 (the client left) and a
/// message-threads refusal.
const IS_ERROR: &str = concat!(
    "((status = 0 OR (status >= 400 AND status != 499)) AND reason IS NOT '",
    threads_beta!(),
    "')"
);

/// The first and last request time. One MIN or MAX alone is a single seek to an end of the time
/// index; both in one SELECT walk the whole index.
const BOUNDS: &str = "SELECT (SELECT MIN(at_ms) FROM requests), (SELECT MAX(at_ms) FROM requests)";

/// `IS_ERROR` for the status in column `status_at` and the reason in column `reason_at`,
/// decided in Rust so a scan steps plain columns only. The reason is read for an error status only.
fn is_error(r: &SqlRow<'_>, status_at: usize, reason_at: usize) -> rusqlite::Result<bool> {
    let status: i64 = r.get(status_at)?;
    if !error_status(status) {
        return Ok(false);
    }
    let reason = r.get_ref(reason_at)?;
    Ok(reason.as_str().ok() != Some(THREADS_BETA))
}

/// An error by status alone: 0, or 4xx/5xx except 499 (the client left).
fn error_status(status: i64) -> bool {
    status == 0 || (status >= 400 && status != 499)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    pub start_ms: u64,
    pub model: String,
    pub n: u64,
    pub err: u64,
    pub tok_in: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// The one-hour part of `cache_write`, over the rows that recorded the split.
    pub cache_write_1h: u64,
    /// Rows with cache writes and no recorded split.
    pub unsplit_n: u64,
    pub tok_out: u64,
    pub ttft_p50: Option<u64>,
    pub ttft_p95: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Session,
    Project,
    Model,
    Lane,
    /// Provider, status and failure reason, as `lane|status|reason` (an empty reason when none).
    Reason,
    /// An agent: its stored id, else `<session>:main` for a row with a session and no agent.
    Agent,
    /// A calendar day of the zone the query names (UTC by default), `YYYY-MM-DD`.
    Day,
}

impl GroupBy {
    /// The key columns a totals scan selects ahead of `model`, each followed by a comma. The key
    /// is built in Rust: an expression per row in SQL (a `COALESCE`, a string join) costs more
    /// than the scan of the columns themselves. A day and a reason reuse the scan's own `at_ms`
    /// and `status`.
    fn key_columns(self) -> &'static str {
        match self {
            GroupBy::Session => "session, ",
            GroupBy::Project => "project, ",
            GroupBy::Model => "model, ",
            GroupBy::Lane => "lane, ",
            GroupBy::Reason => "lane, reason, ",
            GroupBy::Agent => "session, agent, ",
            GroupBy::Day => "",
        }
    }

    /// How many columns `key_columns` names.
    fn key_width(self) -> usize {
        match self {
            GroupBy::Reason | GroupBy::Agent => 2,
            GroupBy::Day => 0,
            _ => 1,
        }
    }

    /// Writes the key of `r` into `key`, as the bytes `push_bytes` gives; `model_at` is the
    /// column of `model`, followed by `at_ms` and `status`. An unknown session, agent or project
    /// is the empty key. A day is its number since the epoch on `zone`'s calendar at the row's
    /// own time, which `totals` names afterwards.
    fn write_key(
        self,
        r: &SqlRow<'_>,
        model_at: usize,
        zone: &Zone,
        key: &mut Vec<u8>,
    ) -> rusqlite::Result<()> {
        key.clear();
        match self {
            GroupBy::Reason => {
                push_bytes(r, 0, key)?;
                key.push(b'|');
                push_bytes(r, model_at + 2, key)?;
                key.push(b'|');
                push_bytes(r, 1, key)?;
            }
            GroupBy::Agent => {
                push_bytes(r, 1, key)?;
                if key.is_empty() {
                    push_bytes(r, 0, key)?;
                    if !key.is_empty() {
                        key.extend_from_slice(b":main");
                    }
                }
            }
            GroupBy::Day => {
                let at: i64 = r.get(model_at + 1)?;
                push_digits(zone.day(at), key);
            }
            _ => push_bytes(r, 0, key)?,
        }
        Ok(())
    }
}

/// Rows a totals query keeps, decided in SQL. An empty list keeps every row; the empty name
/// stands for a row with no session or no project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Narrow {
    pub sessions: Vec<String>,
    pub projects: Vec<String>,
}

impl Narrow {
    /// Whether the rows kept are only named sessions' rows, which the session index finds.
    /// The empty name keeps rows with no session, which no index finds.
    fn by_session(&self) -> bool {
        !self.sessions.is_empty() && self.sessions.iter().all(|name| !name.is_empty())
    }

    /// The `AND` clauses for this filter, numbering its parameters from `?first`.
    fn clause(&self, first: usize) -> (String, Vec<Value>) {
        let mut sql = String::new();
        let mut args = Vec::new();
        for (column, names) in [("session", &self.sessions), ("project", &self.projects)] {
            if names.is_empty() {
                continue;
            }
            let marks: Vec<String> = names
                .iter()
                .filter(|name| !name.is_empty())
                .map(|name| {
                    args.push(Value::Text(name.clone()));
                    format!("?{}", first + args.len() - 1)
                })
                .collect();
            let mut tests = Vec::new();
            if !marks.is_empty() {
                tests.push(format!("{column} IN ({})", marks.join(",")));
            }
            if names.iter().any(String::is_empty) {
                tests.push(format!("COALESCE({column}, '') = ''"));
            }
            sql.push_str(&format!(" AND ({})", tests.join(" OR ")));
        }
        (sql, args)
    }
}

/// A p50 and a p95 in milliseconds; `None` when no row had a value.
pub type Percentiles = (Option<u64>, Option<u64>);

/// Token sums for one model, so a caller can price them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelUsage {
    pub model: String,
    pub n: u64,
    pub tok_in: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_1h: u64,
    pub unsplit_n: u64,
    pub tok_out: u64,
}

/// One slice's sums per key and model, and its first-token times per key.
type TotalsPart = (HashMap<(String, String), Sums>, HashMap<String, Vec<u64>>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Total {
    pub key: String,
    pub n: u64,
    pub err: u64,
    pub tok_in: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_1h: u64,
    pub unsplit_n: u64,
    pub tok_out: u64,
    /// Of `n`, the rows whose tokens are unknown: their columns add nothing to the sums.
    pub n_unknown: u64,
    pub first_ms: u64,
    pub last_ms: u64,
    /// Time to first token over this key's rows that have one (nearest rank).
    pub ttft_p50: Option<u64>,
    pub ttft_p95: Option<u64>,
    pub models: Vec<ModelUsage>,
}

impl Total {
    fn absorb(&mut self, other: Total) {
        self.n += other.n;
        self.err += other.err;
        self.tok_in += other.tok_in;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_1h += other.cache_write_1h;
        self.unsplit_n += other.unsplit_n;
        self.tok_out += other.tok_out;
        self.n_unknown += other.n_unknown;
        self.first_ms = self.first_ms.min(other.first_ms);
        self.last_ms = self.last_ms.max(other.last_ms);
        // Percentiles of two groups cannot be combined from their own percentiles.
        self.ttft_p50 = None;
        self.ttft_p95 = None;
        for usage in other.models {
            match self.models.iter_mut().find(|m| m.model == usage.model) {
                Some(m) => {
                    m.n += usage.n;
                    m.tok_in += usage.tok_in;
                    m.cache_read += usage.cache_read;
                    m.cache_write += usage.cache_write;
                    m.cache_write_1h += usage.cache_write_1h;
                    m.unsplit_n += usage.unsplit_n;
                    m.tok_out += usage.tok_out;
                }
                None => self.models.push(usage),
            }
        }
        self.models.sort_by(|a, b| a.model.cmp(&b.model));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusClass {
    #[default]
    Any,
    Ok,
    Error,
    ClientLeft,
}

/// The values a column must be one of (`include`, when not empty) and must not be one of
/// (`exclude`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Values<T> {
    pub include: Vec<T>,
    pub exclude: Vec<T>,
}

impl<T> Default for Values<T> {
    fn default() -> Self {
        Values {
            include: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

impl<T> Values<T> {
    /// Exactly `one`.
    pub fn is(one: T) -> Values<T> {
        Values {
            include: vec![one],
            exclude: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }
}

/// A whole-number range; a missing end is open and both ends are inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bounds {
    pub lo: Option<u64>,
    pub hi: Option<u64>,
}

/// The input tokens a request paid full price for: the stored total minus the cache reads and
/// writes it holds. NULL when the total is unknown.
pub(crate) const FRESH_TOKENS_IN: &str =
    "MAX(0, tokens_in - COALESCE(cache_read, 0) - COALESCE(cache_write, 0))";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub range: Range,
    pub model: Values<String>,
    pub lane: Values<String>,
    pub session: Values<String>,
    pub agent: Values<String>,
    pub project: Values<String>,
    pub status: Values<StatusClass>,
    pub reason: Values<String>,
    pub dur: Bounds,
    pub ttft: Bounds,
    pub tok_in: Bounds,
    pub tok_out: Bounds,
    /// A prefix of the model, session, agent, upstream id or project (also after any slash).
    pub q: Option<String>,
    /// The order of a search; `-at` (newest first) by default.
    pub sort: Sort,
    /// Only rows older than this position; valid with the `-at` sort. `total` ignores it.
    pub before: Option<Cursor>,
}

/// The column a search orders by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    At,
    Dur,
    Ttft,
    TokIn,
    TokOut,
}

impl SortKey {
    /// The SQL expression of the column; the only text an ORDER BY takes from a sort.
    fn expression(self) -> &'static str {
        match self {
            SortKey::At => "at_ms",
            SortKey::Dur => "dur_ms",
            SortKey::Ttft => "ttft_ms",
            SortKey::TokIn => FRESH_TOKENS_IN,
            SortKey::TokOut => "tokens_out",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

impl Default for Sort {
    fn default() -> Sort {
        Sort {
            key: SortKey::At,
            desc: true,
        }
    }
}

impl Sort {
    /// The ORDER BY text: a missing value last in both directions, then the id in the same
    /// direction as the key.
    fn order_by(self) -> String {
        let direction = if self.desc { "DESC" } else { "ASC" };
        match self.key {
            SortKey::At => format!("at_ms {direction}, id {direction}"),
            key => format!(
                "{expression} IS NULL, {expression} {direction}, id {direction}",
                expression = key.expression()
            ),
        }
    }
}

/// A position in the `-at` order: the row after it is the first of the next page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub at_ms: u64,
    pub id: u64,
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.at_ms, self.id)
    }
}

impl Filter {
    pub fn new(range: Range) -> Filter {
        Filter {
            range,
            model: Values::default(),
            lane: Values::default(),
            session: Values::default(),
            agent: Values::default(),
            project: Values::default(),
            status: Values::default(),
            reason: Values::default(),
            dur: Bounds::default(),
            ttft: Bounds::default(),
            tok_in: Bounds::default(),
            tok_out: Bounds::default(),
            q: None,
            sort: Sort::default(),
            before: None,
        }
    }
}

/// `limit` is capped at 500.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub limit: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub rows: Vec<Row>,
    pub total: u64,
    /// The position after the last returned row when more rows follow; only for the `-at` sort.
    pub next: Option<Cursor>,
}

pub(crate) fn count(r: &SqlRow<'_>, i: usize) -> rusqlite::Result<u64> {
    Ok(from_db(r.get(i)?))
}

pub(crate) fn opt_count(r: &SqlRow<'_>, i: usize) -> rusqlite::Result<Option<u64>> {
    Ok(r.get::<_, Option<i64>>(i)?.map(from_db))
}

/// Column `i` of `r` as its lossy text, `None` when it holds NULL: a text column of a stored
/// row can hold bytes that are not UTF-8, and the lossy text keeps the search answering for
/// the rows around it.
pub(crate) fn opt_text(r: &SqlRow<'_>, i: usize) -> rusqlite::Result<Option<String>> {
    match r.get_ref(i)? {
        ValueRef::Null => Ok(None),
        value => Ok(Some(value_text(value).into_owned())),
    }
}

/// Adds `times` to the list of `key`. The first list for a key is moved in, not copied: a
/// 90-day scan holds about a million first-token times.
fn gather(lists: &mut HashMap<String, Vec<u64>>, key: String, mut times: Vec<u64>) {
    match lists.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(times);
        }
        Entry::Occupied(mut slot) => slot.get_mut().append(&mut times),
    }
}

/// The nearest-rank p50 and p95 of `times`, in any order. Each is one selection, not a sort:
/// the p95 selection leaves the values at or below it in front, and p50 is picked among them.
fn percentiles(times: &mut [u64]) -> (Option<u64>, Option<u64>) {
    let at = |pct: usize| (pct * times.len()).div_ceil(100).max(1) - 1;
    if times.is_empty() {
        return (None, None);
    }
    let (p50_at, p95_at) = (at(50), at(95));
    let (below, p95, _) = times.select_nth_unstable(p95_at);
    let p95 = *p95;
    let p50 = if p50_at < p95_at {
        *below.select_nth_unstable(p50_at).1
    } else {
        p95
    };
    (Some(p50), Some(p95))
}

impl History {
    /// The times of the oldest and the newest row, from two index lookups; `None` when the
    /// table is empty.
    pub(crate) fn bounds(&self) -> Result<Option<(u64, u64)>, HistoryError> {
        let (first, last): (Option<i64>, Option<i64>) = self
            .conn
            .query_row(BOUNDS, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(first
            .zip(last)
            .map(|(first, last)| (from_db(first), from_db(last))))
    }

    /// The table clause for a scan of `range`. A read narrowed to named sessions seeks the
    /// session index. Otherwise a range that holds every row reads the table in row order
    /// (`NOT INDEXED`): stepping the time index and looking each row up costs more than reading
    /// every row once.
    fn scanned(&self, range: Range, by_session: bool) -> Result<&'static str, HistoryError> {
        if by_session {
            return Ok("requests INDEXED BY requests_session_at_ms");
        }
        let whole = self
            .bounds()?
            .is_some_and(|(first, last)| range.from_ms <= first && last < range.to_ms);
        Ok(if whole {
            "requests NOT INDEXED"
        } else {
            "requests"
        })
    }

    /// Per bucket start (a multiple of `width_ms`) and model: counts, token sums, TTFT percentiles.
    /// `session` and `project` narrow the rows to one session or one project.
    pub fn buckets(
        &self,
        range: Range,
        width_ms: u64,
        session: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<Bucket>, HistoryError> {
        self.buckets_in(range, width_ms, session, project, 0)
    }

    /// `buckets` on the local time of `zone` (an `i32` is a fixed offset in minutes east of
    /// UTC): a bucket is a `width_ms` stretch of the zone's local time, starting where that
    /// stretch starts under the offset in force there.
    pub fn buckets_in(
        &self,
        range: Range,
        width_ms: u64,
        session: Option<&str>,
        project: Option<&str>,
        zone: impl Into<Zone>,
    ) -> Result<Vec<Bucket>, HistoryError> {
        if width_ms == 0 {
            return Err(HistoryError::ZeroWidth);
        }
        let zone = zone.into();
        let parts = self.sliced_in(range, width_ms, &zone, |history, slice| {
            history.buckets_part(slice, width_ms, &zone, session, project)
        })?;
        // The slices are disjoint and aligned to the width, so their buckets are already in order.
        Ok(parts.into_iter().flatten().collect())
    }

    /// The statement `buckets_part` reads `range` with, and its parameters.
    fn buckets_sql(
        &self,
        range: Range,
        session: Option<&str>,
        project: Option<&str>,
    ) -> Result<(String, Vec<Value>), HistoryError> {
        let mut args = vec![
            Value::Integer(to_db(range.from_ms)),
            Value::Integer(to_db(range.to_ms)),
        ];
        let mut narrow = String::new();
        for (column, wanted) in [("session", session), ("project", project)] {
            if let Some(value) = wanted {
                args.push(Value::Text(value.to_owned()));
                narrow.push_str(&format!(" AND {column} = ?{}", args.len()));
            }
        }
        let sql = format!(
            "SELECT model, at_ms, status, tokens_in, cache_read, cache_write, tokens_out, ttft_ms,
                    cache_write_1h, reason
             FROM {table} WHERE at_ms >= ?1 AND at_ms < ?2{narrow}",
            table = self.scanned(range, session.is_some())?
        );
        Ok((sql, args))
    }

    fn buckets_part(
        &self,
        range: Range,
        width_ms: u64,
        zone: &Zone,
        session: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<Bucket>, HistoryError> {
        let (sql, args) = self.buckets_sql(range, session, project)?;
        let mut stmt = self.conn.prepare(&sql)?;
        let mut models = Interner::default();
        let mut cells: HashMap<(u64, usize), (Sums, Vec<u64>)> = HashMap::new();
        let mut rows = stmt.query(params_from_iter(&args))?;
        while let Some(r) = rows.next()? {
            let model = models.id(&text_at(r, 0)?);
            let at = count(r, 1)?;
            let (sums, ttft) = cells
                .entry((zone.bucket_start(at, width_ms), model))
                .or_default();
            sums.add(at, is_error(r, 2, 9)?, r, 3, 8)?;
            if let Some(ms) = opt_count(r, 7)? {
                ttft.push(ms);
            }
        }
        let mut buckets: Vec<Bucket> = cells
            .into_iter()
            .map(|((start_ms, model), (sums, mut ttft))| {
                let (ttft_p50, ttft_p95) = percentiles(&mut ttft);
                Bucket {
                    start_ms,
                    model: models.names.get(model).cloned().unwrap_or_default(),
                    n: sums.n,
                    err: sums.err,
                    tok_in: sums.tok_in,
                    cache_read: sums.cache_read,
                    cache_write: sums.cache_write,
                    cache_write_1h: sums.cache_write_1h,
                    unsplit_n: sums.unsplit_n,
                    tok_out: sums.tok_out,
                    ttft_p50,
                    ttft_p95,
                }
            })
            .collect();
        buckets.sort_by(|a, b| (a.start_ms, &a.model).cmp(&(b.start_ms, &b.model)));
        Ok(buckets)
    }

    /// Per key, ordered by key: counts, token sums, first and last request, and the per-model sums.
    ///
    /// Each slice of the range adds its rows into a map in memory (a `GROUP BY` over a million
    /// rows spends most of its time in SQLite's temporary sorter); the slices then merge.
    pub fn totals(&self, range: Range, by: GroupBy) -> Result<Vec<Total>, HistoryError> {
        self.totals_in(range, by, 0)
    }

    /// `totals`, with `GroupBy::Day` keyed by the days of `zone`'s calendar (an `i32` is a
    /// fixed offset in minutes east of UTC).
    pub fn totals_in(
        &self,
        range: Range,
        by: GroupBy,
        zone: impl Into<Zone>,
    ) -> Result<Vec<Total>, HistoryError> {
        self.totals_narrow(range, by, zone, &Narrow::default())
    }

    /// `totals_in` over the rows `narrow` keeps; the filter is part of the SQL, so rows it
    /// drops are never read.
    pub fn totals_narrow(
        &self,
        range: Range,
        by: GroupBy,
        zone: impl Into<Zone>,
        narrow: &Narrow,
    ) -> Result<Vec<Total>, HistoryError> {
        let (totals, _) = self.totals_read(range, by, &zone.into(), narrow, false)?;
        Ok(totals)
    }

    /// `totals_narrow` in UTC, with the first-token p50 and p95 of every row it kept, from the
    /// same read.
    pub fn totals_with_ttft(
        &self,
        range: Range,
        by: GroupBy,
        narrow: &Narrow,
    ) -> Result<(Vec<Total>, Percentiles), HistoryError> {
        self.totals_read(range, by, &Zone::fixed(0), narrow, true)
    }

    /// One read of `range` into totals; `overall` also gathers every kept row's first-token
    /// time for the pair of percentiles it returns, which is `(None, None)` otherwise.
    fn totals_read(
        &self,
        range: Range,
        by: GroupBy,
        zone: &Zone,
        narrow: &Narrow,
        overall: bool,
    ) -> Result<(Vec<Total>, Percentiles), HistoryError> {
        let parts = self.sliced_in(range, 1, &Zone::fixed(0), |history, slice| {
            history.totals_part(slice, by, zone, narrow)
        })?;
        let mut merged: BTreeMap<String, BTreeMap<String, Sums>> = BTreeMap::new();
        let mut ttft: HashMap<String, Vec<u64>> = HashMap::new();
        for (sums, times) in parts {
            for ((key, model), sums) in sums {
                merged
                    .entry(key)
                    .or_default()
                    .entry(model)
                    .or_default()
                    .merge(&sums);
            }
            for (key, times) in times {
                gather(&mut ttft, key, times);
            }
        }
        let overall = if overall {
            let mut every: Vec<u64> = ttft.values().flatten().copied().collect();
            percentiles(&mut every)
        } else {
            (None, None)
        };
        let totals = merged
            .into_iter()
            .map(|(key, per_model)| {
                let mut times = ttft.remove(&key).unwrap_or_default();
                let (ttft_p50, ttft_p95) = percentiles(&mut times);
                let mut total = Total {
                    ttft_p50,
                    ttft_p95,
                    key,
                    n: 0,
                    err: 0,
                    tok_in: 0,
                    cache_read: 0,
                    cache_write: 0,
                    cache_write_1h: 0,
                    unsplit_n: 0,
                    tok_out: 0,
                    n_unknown: 0,
                    first_ms: u64::MAX,
                    last_ms: 0,
                    models: Vec::with_capacity(per_model.len()),
                };
                for (model, sums) in per_model {
                    total.n += sums.n;
                    total.err += sums.err;
                    total.tok_in += sums.tok_in;
                    total.cache_read += sums.cache_read;
                    total.cache_write += sums.cache_write;
                    total.cache_write_1h += sums.cache_write_1h;
                    total.unsplit_n += sums.unsplit_n;
                    total.tok_out += sums.tok_out;
                    total.n_unknown += sums.n_unknown;
                    total.first_ms = total.first_ms.min(sums.first_ms);
                    total.last_ms = total.last_ms.max(sums.last_ms);
                    total.models.push(ModelUsage {
                        model,
                        n: sums.n,
                        tok_in: sums.tok_in,
                        cache_read: sums.cache_read,
                        cache_write: sums.cache_write,
                        cache_write_1h: sums.cache_write_1h,
                        unsplit_n: sums.unsplit_n,
                        tok_out: sums.tok_out,
                    });
                }
                total
            })
            .collect();
        Ok((totals, overall))
    }

    /// The statement `totals_part` reads `range` with, and its parameters.
    fn totals_sql(
        &self,
        range: Range,
        by: GroupBy,
        narrow: &Narrow,
    ) -> Result<(String, Vec<Value>), HistoryError> {
        let (kept, extra) = narrow.clause(3);
        let mut args = vec![
            Value::Integer(to_db(range.from_ms)),
            Value::Integer(to_db(range.to_ms)),
        ];
        args.extend(extra);
        let sql = format!(
            "SELECT {key}model, at_ms, status, tokens_in, cache_read, cache_write, tokens_out,
                    ttft_ms, cache_write_1h, reason
             FROM {table} WHERE at_ms >= ?1 AND at_ms < ?2{kept}",
            key = by.key_columns(),
            table = self.scanned(range, narrow.by_session())?
        );
        Ok((sql, args))
    }

    fn totals_part(
        &self,
        range: Range,
        by: GroupBy,
        zone: &Zone,
        narrow: &Narrow,
    ) -> Result<TotalsPart, HistoryError> {
        let (sql, args) = self.totals_sql(range, by, narrow)?;
        let mut stmt = self.conn.prepare(&sql)?;
        let model_at = by.key_width();
        let mut keys = BytesInterner::default();
        let mut models = BytesInterner::default();
        // A row costs one name lookup: its key's bytes, its model's bytes and the key's length
        // name a pair, and a pair's key and model are looked up once, when it first appears.
        let mut pairs = BytesInterner::default();
        let mut pair_ids: Vec<(usize, usize)> = Vec::new();
        let mut sums: Vec<Sums> = Vec::new();
        let mut times: Vec<Vec<u64>> = Vec::new();
        let mut pair = Vec::new();
        let mut rows = stmt.query(params_from_iter(&args))?;
        while let Some(r) = rows.next()? {
            by.write_key(r, model_at, zone, &mut pair)?;
            let key_len = pair.len();
            push_bytes(r, model_at, &mut pair)?;
            let model_end = pair.len();
            pair.extend_from_slice(&key_len.to_le_bytes());
            let id = pairs.id(&pair);
            if id == pair_ids.len() {
                let key = keys.id(pair.get(..key_len).unwrap_or_default());
                let model = models.id(pair.get(key_len..model_end).unwrap_or_default());
                pair_ids.push((key, model));
                sums.push(Sums::default());
                if times.len() <= key {
                    times.resize_with(key + 1, Vec::new);
                }
            }
            if let Some(sums) = sums.get_mut(id) {
                let at = count(r, model_at + 1)?;
                sums.add(
                    at,
                    is_error(r, model_at + 2, model_at + 9)?,
                    r,
                    model_at + 3,
                    model_at + 8,
                )?;
            }
            let key_times = pair_ids.get(id).and_then(|(key, _)| times.get_mut(*key));
            if let (Some(ms), Some(key_times)) = (opt_count(r, model_at + 7)?, key_times) {
                key_times.push(ms);
            }
        }
        let names = if by == GroupBy::Day {
            self.day_names(&keys.names)?
        } else {
            keys.texts()
        };
        let model_names = models.texts();
        // Two byte keys can read as one text when both hold bytes that are not UTF-8: their
        // sums merge here.
        let mut merged: HashMap<(String, String), Sums> = HashMap::new();
        for ((key, model), sums) in pair_ids.into_iter().zip(sums) {
            let name = names.get(key).cloned().unwrap_or_default();
            let model = model_names.get(model).cloned().unwrap_or_default();
            merged.entry((name, model)).or_default().merge(&sums);
        }
        let mut merged_times: HashMap<String, Vec<u64>> = HashMap::new();
        for (name, times) in names.into_iter().zip(times) {
            gather(&mut merged_times, name, times);
        }
        Ok((merged, merged_times))
    }

    /// Time to first token p50 and p95 over every row of `range` that has one (nearest rank).
    pub fn ttft_percentiles(
        &self,
        range: Range,
    ) -> Result<(Option<u64>, Option<u64>), HistoryError> {
        let parts = self.sliced(range, 1, |history, slice| {
            let mut stmt = history.conn.prepare(
                "SELECT ttft_ms FROM requests
                 WHERE at_ms >= ?1 AND at_ms < ?2 AND ttft_ms IS NOT NULL",
            )?;
            let mut rows = stmt.query([to_db(slice.from_ms), to_db(slice.to_ms)])?;
            let mut times = Vec::new();
            while let Some(r) = rows.next()? {
                times.push(count(r, 0)?);
            }
            Ok(times)
        })?;
        let mut times: Vec<u64> = parts.into_iter().flatten().collect();
        Ok(percentiles(&mut times))
    }

    /// The `YYYY-MM-DD` name of each day number in `numbers` (decimal text), in the same order.
    fn day_names(&self, numbers: &[Vec<u8>]) -> Result<Vec<String>, HistoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT strftime('%Y-%m-%d', ?1 * 86400, 'unixepoch')")?;
        numbers
            .iter()
            .map(|n| {
                let day: i64 = std::str::from_utf8(n)
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                Ok(stmt.query_row([day], |r| r.get::<_, String>(0))?)
            })
            .collect()
    }

    /// `totals`, with each project key found in `aliases` replaced by its value and the groups
    /// that now share a key merged. Other groupings are returned as `totals` gives them.
    pub fn totals_with_aliases(
        &self,
        range: Range,
        by: GroupBy,
        aliases: &BTreeMap<String, String>,
        narrow: &Narrow,
    ) -> Result<Vec<Total>, HistoryError> {
        if by != GroupBy::Project || aliases.is_empty() {
            return self.totals_narrow(range, by, 0, narrow);
        }
        // A project asked for by its repository name also holds the rows of every alias of it.
        let mut projects = narrow.projects.clone();
        for (folder, repo) in aliases {
            if narrow.projects.contains(repo) {
                projects.push(folder.clone());
            }
        }
        let narrow = Narrow {
            sessions: narrow.sessions.clone(),
            projects,
        };
        let totals = self.totals_narrow(range, by, 0, &narrow)?;
        let mut merged: BTreeMap<String, Total> = BTreeMap::new();
        for mut total in totals {
            if let Some(repo) = aliases.get(&total.key) {
                total.key.clone_from(repo);
            }
            match merged.get_mut(&total.key) {
                Some(into) => into.absorb(total),
                None => {
                    merged.insert(total.key.clone(), total);
                }
            }
        }
        Ok(merged.into_values().collect())
    }

    /// Matching rows in the filter's order, one page of them, and the count across all pages.
    ///
    /// SQLite skips `offset` rows and the search reads the next `limit + 1` in the sort order;
    /// one extra row tells whether another page follows. A long range counts its slices on
    /// their own connections; in the time order the slices follow each other, so the page is
    /// read from the slices it falls in only, at the offset their counts give.
    pub fn search(&self, filter: Filter, page: Page) -> Result<SearchResult, HistoryError> {
        let slices = self.slices_of(filter.range, 1, &Zone::fixed(0))?;
        self.search_in(filter, page, slices)
    }

    fn search_in(
        &self,
        filter: Filter,
        page: Page,
        slices: Vec<Range>,
    ) -> Result<SearchResult, HistoryError> {
        let limit = page.limit.min(MAX_PAGE);
        let take = limit.saturating_add(1);
        let (total, mut found) = if let [_] = slices.as_slice() {
            self.search_part(&filter, take, page.offset)?
        } else {
            let counts = self.run_slices(slices.clone(), |history, slice| {
                history.count_part(&Filter {
                    range: slice,
                    ..filter.clone()
                })
            })?;
            let total = counts.iter().sum();
            let found = if filter.sort.key == SortKey::At && filter.before.is_none() {
                self.page_of_slices(&filter, slices.into_iter().zip(counts), take, page.offset)?
            } else {
                self.page_part(&filter, take, page.offset)?
            };
            (total, found)
        };
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let more = found.len() > limit;
        found.truncate(limit);
        let next = match (more, found.last()) {
            (true, Some((id, row))) if filter.sort == Sort::default() => Some(Cursor {
                at_ms: row.at_ms,
                id: *id,
            }),
            _ => None,
        };
        let rows = found.into_iter().map(|(_, row)| row).collect();
        Ok(SearchResult { rows, total, next })
    }

    /// `take` rows after the first `skip` in the time order, read from the slices they fall in.
    /// The slices hold disjoint, consecutive times, so the order runs through them one after
    /// another, last first when it is descending. The counts, read on other connections a
    /// moment earlier, only find the slice the page starts in; each slice is then read for every
    /// row still missing, so a row written or pruned since its count never leaves a gap in the
    /// page or shortens it.
    fn page_of_slices(
        &self,
        filter: &Filter,
        counted: impl DoubleEndedIterator<Item = (Range, u64)>,
        mut take: u64,
        mut skip: u64,
    ) -> Result<Vec<(u64, Row)>, HistoryError> {
        let ordered: Vec<(Range, u64)> = if filter.sort.desc {
            counted.rev().collect()
        } else {
            counted.collect()
        };
        let mut found = Vec::new();
        for (slice, n) in ordered {
            if take == 0 {
                break;
            }
            if skip >= n {
                skip -= n;
                continue;
            }
            let part = Filter {
                range: slice,
                ..filter.clone()
            };
            let got = self.page_part(&part, take, skip)?;
            take = take.saturating_sub(got.len() as u64);
            found.extend(got);
            skip = 0;
        }
        Ok(found)
    }

    fn search_part(
        &self,
        filter: &Filter,
        take: u64,
        skip: u64,
    ) -> Result<(u64, Vec<(u64, Row)>), HistoryError> {
        Ok((
            self.count_part(filter)?,
            self.page_part(filter, take, skip)?,
        ))
    }

    /// The rows the filter keeps, ignoring `before`.
    fn count_part(&self, filter: &Filter) -> Result<u64, HistoryError> {
        let (clause, args) = where_clause(filter);
        let total: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM requests WHERE {clause}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )?;
        Ok(from_db(total))
    }

    /// `take` rows after the first `skip` of the filter's order, with their ids.
    fn page_part(
        &self,
        filter: &Filter,
        take: u64,
        skip: u64,
    ) -> Result<Vec<(u64, Row)>, HistoryError> {
        let (mut clause, mut args) = where_clause(filter);
        if let Some(cursor) = filter.before {
            args.push(Value::Integer(to_db(cursor.at_ms)));
            args.push(Value::Integer(to_db(cursor.id)));
            clause.push_str(&format!(
                " AND (at_ms, id) < (?{}, ?{})",
                args.len() - 1,
                args.len()
            ));
        }
        args.push(Value::Integer(to_db(take)));
        args.push(Value::Integer(to_db(skip)));
        let mut stmt = self.conn.prepare(&format!(
            "SELECT at_ms, session, project, agent, model, lane, status, reason, ttft_ms, dur_ms,
                    tokens_in, cache_read, cache_write, tokens_out, stop, upstream_id,
                    stream, router_us, req_bytes, resp_bytes, attempts, conn, dial_ms, capture,
                    cache_write_1h, id
             FROM requests WHERE {clause} ORDER BY {order} LIMIT ?{take} OFFSET ?{skip}",
            order = filter.sort.order_by(),
            take = args.len() - 1,
            skip = args.len()
        ))?;
        let rows = stmt
            .query_map(params_from_iter(args.iter()), |r| {
                let row = Row {
                    at_ms: count(r, 0)?,
                    // Any text column of a stored row can hold bytes that are not UTF-8; the
                    // lossy text keeps the search working for the rows around it.
                    session: opt_text(r, 1)?,
                    project: opt_text(r, 2)?,
                    agent: opt_text(r, 3)?,
                    model: text_at(r, 4)?.into_owned(),
                    lane: text_at(r, 5)?.into_owned(),
                    status: r.get(6)?,
                    reason: opt_text(r, 7)?,
                    ttft_ms: opt_count(r, 8)?,
                    dur_ms: count(r, 9)?,
                    tokens_in: opt_count(r, 10)?,
                    cache_read: opt_count(r, 11)?,
                    cache_write: opt_count(r, 12)?,
                    tokens_out: opt_count(r, 13)?,
                    stop: opt_text(r, 14)?,
                    upstream_id: opt_text(r, 15)?,
                    stream: r.get(16)?,
                    router_us: opt_count(r, 17)?,
                    req_bytes: opt_count(r, 18)?,
                    resp_bytes: opt_count(r, 19)?,
                    attempts: r.get(20)?,
                    conn: r.get(21)?,
                    dial_ms: opt_count(r, 22)?,
                    capture: opt_count(r, 23)?,
                    cache_write_1h: opt_count(r, 24)?,
                };
                Ok((count(r, 25)?, row))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

/// A column the filter bar lists values of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Facet {
    Model,
    Lane,
    Project,
    Status,
    Reason,
    Agent,
}

/// The most values one facet lists; one more is read to tell whether the list is cut.
const FACET_VALUES: u64 = 20;

/// One facet's values with their row counts, the most common first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetCounts {
    pub facet: Facet,
    pub values: Vec<(String, u64)>,
    /// Whether more values exist than `values` lists.
    pub cut: bool,
}

impl Facet {
    const ALL: [Facet; 6] = [
        Facet::Model,
        Facet::Lane,
        Facet::Project,
        Facet::Status,
        Facet::Reason,
        Facet::Agent,
    ];

    /// The column the value comes from.
    fn column(self) -> &'static str {
        match self {
            Facet::Model => "model",
            Facet::Lane => "lane",
            Facet::Project => "project",
            Facet::Status => "status",
            Facet::Reason => "reason",
            Facet::Agent => "agent",
        }
    }
}

impl History {
    /// `search` and `facets` over one snapshot: the total, the page and the facet counts all
    /// describe the rows that existed when the read began, however many arrive meanwhile.
    pub fn search_with_facets(
        &self,
        filter: Filter,
        page: Page,
        names: &[Facet],
    ) -> Result<(SearchResult, Vec<FacetCounts>), HistoryError> {
        self.search_then(filter, page, names, || {})
    }

    /// `search_with_facets`, running `between` after the search and before the facet pass.
    fn search_then(
        &self,
        filter: Filter,
        page: Page,
        names: &[Facet],
        mut between: impl FnMut(),
    ) -> Result<(SearchResult, Vec<FacetCounts>), HistoryError> {
        let snapshot = self.conn.unchecked_transaction()?;
        // The search reads on this connection only, so it shares the snapshot with the facets.
        let found = self.search_in(filter.clone(), page, vec![filter.range])?;
        between();
        let counts = self.facets(&filter, names)?;
        snapshot.commit()?;
        Ok((found, counts))
    }
}

/// What one facet pass cost SQLite: the statements it prepared and the virtual-machine steps
/// they ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PassCost {
    pub statements: u64,
    pub vm_steps: u64,
}

impl History {
    /// For each facet in `names`, its top 20 values under `filter` minus that facet's own
    /// lists. `before` and `sort` do not apply.
    ///
    /// A superseded request is not interrupted: one pass is a single read of the range, so
    /// a shared interrupt handle and a request generation would cost more than the work they
    /// save. The page drops a stale answer.
    pub fn facets(
        &self,
        filter: &Filter,
        names: &[Facet],
    ) -> Result<Vec<FacetCounts>, HistoryError> {
        self.facet_pass(filter, names).map(|(counts, _)| counts)
    }

    /// One grouped statement over the rows the shared tests keep. Each facet's own tests are a
    /// bit of `ok` instead of a clause, so a row counts for a facet when every other facet's
    /// bit is set.
    fn facet_pass(
        &self,
        filter: &Filter,
        names: &[Facet],
    ) -> Result<(Vec<FacetCounts>, PassCost), HistoryError> {
        if names.is_empty() {
            return Ok((Vec::new(), PassCost::default()));
        }
        let Conditions { args, tests } = conditions(filter);
        let shared: Vec<&str> = tests
            .iter()
            .filter(|(owner, _)| owner.is_none())
            .map(|(_, test)| test.as_str())
            .collect();
        let owned: Vec<(Facet, String)> = Facet::ALL
            .into_iter()
            .filter_map(|facet| {
                let own: Vec<&str> = tests
                    .iter()
                    .filter(|(owner, _)| *owner == Some(facet))
                    .map(|(_, test)| test.as_str())
                    .collect();
                (!own.is_empty()).then(|| (facet, own.join(" AND ")))
            })
            .collect();
        let bit_of = |facet: Facet| owned.iter().position(|(f, _)| *f == facet);
        let mut columns: Vec<&str> = names.iter().map(|facet| facet.column()).collect();
        let ok_at = columns.len();
        let ok_expression;
        if !owned.is_empty() {
            let bits: Vec<String> = owned
                .iter()
                .enumerate()
                .map(|(i, (_, test))| format!("((CASE WHEN {test} THEN 1 ELSE 0 END) << {i})"))
                .collect();
            ok_expression = bits.join(" | ");
            columns.push(&ok_expression);
        }
        // The status facet's value needs the reason too: a message-threads refusal is `ok`.
        let reason_at = columns.len();
        if names.contains(&Facet::Status) {
            columns.push("reason");
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM requests WHERE {}",
            columns.join(", "),
            shared.join(" AND ")
        ))?;
        let mut cost = PassCost {
            statements: 1,
            vm_steps: 0,
        };
        let every_bit = (1_i64 << owned.len()) - 1;
        let mut names_seen: Vec<Interner> = names.iter().map(|_| Interner::default()).collect();
        let mut counted: Vec<HashMap<(usize, i64), u64>> = vec![HashMap::new(); names.len()];
        {
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            while let Some(r) = rows.next()? {
                let ok: i64 = if owned.is_empty() { 0 } else { r.get(ok_at)? };
                for (i, facet) in names.iter().enumerate() {
                    let id = match facet {
                        Facet::Status => {
                            let reason = r.get_ref(reason_at)?;
                            names_seen[i].id(status_class(r.get(i)?, reason.as_str().ok()))
                        }
                        _ => names_seen[i].id(&text_at(r, i)?),
                    };
                    *counted[i].entry((id, ok)).or_default() += 1;
                }
            }
        }
        cost.vm_steps = u64::try_from(stmt.get_status(StatementStatus::VmStep)).unwrap_or_default();
        let counted: Vec<Vec<(String, u64)>> = names
            .iter()
            .zip(counted)
            .zip(&names_seen)
            .map(|((facet, found), seen)| {
                let own = bit_of(*facet).map_or(0, |bit| 1_i64 << bit);
                let mut per_value: HashMap<usize, u64> = HashMap::new();
                for ((id, ok), n) in found {
                    if ok | own == every_bit {
                        *per_value.entry(id).or_default() += n;
                    }
                }
                per_value
                    .into_iter()
                    .map(|(id, n)| (seen.names[id].clone(), n))
                    .collect()
            })
            .collect();
        let counts = names
            .iter()
            .zip(counted)
            .map(|(facet, mut values)| {
                values.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                let cut = values.len() as u64 > FACET_VALUES;
                values.truncate(FACET_VALUES as usize);
                FacetCounts {
                    facet: *facet,
                    values,
                    cut,
                }
            })
            .collect();
        Ok((counts, cost))
    }
}

/// The facet value of a status code and reason, the class `Facet::Status` expresses in SQL.
fn status_class(status: i64, reason: Option<&str>) -> &'static str {
    if error_status(status) && reason != Some(THREADS_BETA) {
        "error"
    } else if status == 499 {
        "left"
    } else {
        "ok"
    }
}

/// The SQL condition for one status class; `Any` has none.
fn status_test(class: &StatusClass) -> Option<&'static str> {
    match class {
        StatusClass::Any => None,
        StatusClass::Ok => Some(concat!(
            "((status > 0 AND status < 400) OR reason IS '",
            threads_beta!(),
            "')"
        )),
        StatusClass::Error => Some(IS_ERROR),
        StatusClass::ClientLeft => Some("status = 499"),
    }
}

/// A filter as AND-ed tests over numbered arguments. Only column names and `?N` marks are
/// formatted into the text; every value is a bound argument.
struct Conditions {
    args: Vec<Value>,
    /// The tests in the order `where_clause` writes them, each with the facet it belongs to;
    /// `None` for a test no facet owns (range, session, bounds, prefix).
    tests: Vec<(Option<Facet>, String)>,
}

fn conditions(filter: &Filter) -> Conditions {
    let mut args = vec![
        Value::Integer(to_db(filter.range.from_ms)),
        Value::Integer(to_db(filter.range.to_ms)),
    ];
    let mut tests = vec![(None, String::from("at_ms >= ?1 AND at_ms < ?2"))];
    let texts = [
        ("model", Some(Facet::Model), &filter.model),
        ("lane", Some(Facet::Lane), &filter.lane),
        ("session", None, &filter.session),
        ("agent", Some(Facet::Agent), &filter.agent),
        ("project", Some(Facet::Project), &filter.project),
        ("reason", Some(Facet::Reason), &filter.reason),
    ];
    for (column, facet, values) in texts {
        for (keyword, names) in [("IN", &values.include), ("NOT IN", &values.exclude)] {
            if names.is_empty() {
                continue;
            }
            let marks: Vec<String> = names
                .iter()
                .map(|name| {
                    args.push(Value::Text(name.clone()));
                    format!("?{}", args.len())
                })
                .collect();
            tests.push((
                facet,
                format!("COALESCE({column}, '') {keyword} ({})", marks.join(",")),
            ));
        }
    }
    let included: Vec<&str> = filter
        .status
        .include
        .iter()
        .filter_map(status_test)
        .collect();
    if !included.is_empty() {
        tests.push((Some(Facet::Status), format!("({})", included.join(" OR "))));
    }
    for test in filter.status.exclude.iter().filter_map(status_test) {
        tests.push((Some(Facet::Status), format!("NOT {test}")));
    }
    let bounded = [
        ("dur_ms", &filter.dur),
        ("ttft_ms", &filter.ttft),
        (FRESH_TOKENS_IN, &filter.tok_in),
        ("tokens_out", &filter.tok_out),
    ];
    for (expression, bounds) in bounded {
        for (operator, end) in [(">=", bounds.lo), ("<=", bounds.hi)] {
            if let Some(value) = end {
                args.push(Value::Integer(to_db(value)));
                tests.push((None, format!("{expression} {operator} ?{}", args.len())));
            }
        }
    }
    if let Some(prefix) = filter.q.as_deref().filter(|q| !q.is_empty()) {
        args.push(Value::Text(format!("{}%", escape_like(prefix))));
        let at_start = args.len();
        args.push(Value::Text(format!("%/{}%", escape_like(prefix))));
        let after_slash = args.len();
        let columns = ["model", "session", "agent", "upstream_id", "project"];
        let mut likes: Vec<String> = columns
            .iter()
            .map(|column| format!("{column} LIKE ?{at_start} ESCAPE '\\'"))
            .collect();
        likes.push(format!("project LIKE ?{after_slash} ESCAPE '\\'"));
        tests.push((None, format!("({})", likes.join(" OR "))));
    }
    Conditions { args, tests }
}

/// The WHERE clause for a filter and its numbered arguments.
fn where_clause(filter: &Filter) -> (String, Vec<Value>) {
    let Conditions { args, tests } = conditions(filter);
    let texts: Vec<&str> = tests.iter().map(|(_, test)| test.as_str()).collect();
    (texts.join(" AND "), args)
}

/// `text` with the LIKE wildcards and the escape character made literal.
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use huddle_testkit::temp_home::TempHome;

    use crate::history::History;

    #[test]
    fn l57_the_bounds_query_seeks_both_ends_of_the_time_index() {
        let home = TempHome::new();
        let history = History::open(&home.root().join("scratch/history/huddle.db")).expect("open");
        let mut stmt = history
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", super::BOUNDS))
            .expect("plan");
        let plan: Vec<String> = stmt
            .query_map([], |r| r.get(3))
            .expect("plan")
            .collect::<Result<_, _>>()
            .expect("plan");
        assert!(
            plan.iter().all(|step| !step.starts_with("SCAN requests")),
            "the bounds walk the table: {plan:?}"
        );
        assert_eq!(
            plan.iter()
                .filter(|step| step.starts_with("SEARCH requests"))
                .count(),
            2,
            "{plan:?}"
        );
    }
}

#[cfg(test)]
mod x133 {
    use std::collections::BTreeMap;

    use huddle_testkit::temp_home::TempHome;
    use rusqlite::StatementStatus;

    use super::{
        FACET_VALUES, Facet, FacetCounts, Filter, GroupBy, IS_ERROR, Page, StatusClass, Values,
        count, params_from_iter, where_clause,
    };
    use crate::history::{History, to_db};
    use crate::row::{Range, Row};

    const ALL_FACETS: [Facet; 6] = Facet::ALL;

    fn db(home: &TempHome) -> std::path::PathBuf {
        home.root().join("scratch/history/huddle.db")
    }

    fn all() -> Range {
        Range {
            from_ms: 0,
            to_ms: u64::MAX / 2,
        }
    }

    /// A row whose columns cycle through a few values and, on a stride, are NULL.
    fn varied(i: u64, models: u64) -> Row {
        Row {
            at_ms: 1_000 + i,
            model: format!("model-{}", (i / 4) % models),
            lane: ["zai", "kimi", "anthropic", "deepseek"][(i % 4) as usize].into(),
            status: [200, 0, 499, 500, 401, 399, 429][(i % 7) as usize],
            dur_ms: 50 + i % 500,
            session: (!i.is_multiple_of(11)).then(|| format!("session-{}", i % 3)),
            project: (!i.is_multiple_of(13)).then(|| format!("project-{}", i % 5)),
            agent: (!i.is_multiple_of(5)).then(|| format!("agent-{}", i % 6)),
            reason: i
                .is_multiple_of(9)
                .then(|| ["timeout", "rate limit"][(i % 2) as usize].into()),
            ..Row::default()
        }
    }

    fn history_of(rows: u64, models: u64) -> (TempHome, History) {
        let home = TempHome::new();
        let mut history = History::open(&db(&home)).expect("open");
        let rows: Vec<Row> = (0..rows).map(|i| varied(i, models)).collect();
        history.insert(&rows).expect("insert");
        (home, history)
    }

    /// The facet counts as one statement per facet, each over the filter minus its own lists.
    /// Returns the counts and the virtual-machine steps of all the statements.
    fn old_facets(history: &History, filter: &Filter, names: &[Facet]) -> (Vec<FacetCounts>, u64) {
        let mut steps = 0;
        let counts = names
            .iter()
            .map(|facet| {
                let (clause, args) = where_clause(&without_own(*facet, filter));
                let value = expression(*facet);
                let take = FACET_VALUES + 1;
                let mut stmt = history
                    .conn
                    .prepare(&format!(
                        "SELECT {value} AS v, COUNT(*) AS n FROM requests WHERE {clause}
                         GROUP BY v ORDER BY n DESC, v LIMIT {take}"
                    ))
                    .expect("prepare");
                let mut values = stmt
                    .query_map(params_from_iter(args.iter()), |r| {
                        Ok((r.get::<_, String>(0)?, count(r, 1)?))
                    })
                    .expect("query")
                    .collect::<Result<Vec<_>, _>>()
                    .expect("rows");
                steps += u64::try_from(stmt.get_status(StatementStatus::VmStep)).unwrap_or(0);
                let cut = values.len() as u64 > FACET_VALUES;
                values.truncate(FACET_VALUES as usize);
                FacetCounts {
                    facet: *facet,
                    values,
                    cut,
                }
            })
            .collect();
        (counts, steps)
    }

    /// The SQL expression of a facet's value; a missing value is the empty string.
    fn expression(facet: Facet) -> String {
        match facet {
            Facet::Model => "COALESCE(model, '')".to_string(),
            Facet::Lane => "COALESCE(lane, '')".to_string(),
            Facet::Project => "COALESCE(project, '')".to_string(),
            Facet::Reason => "COALESCE(reason, '')".to_string(),
            Facet::Agent => "COALESCE(agent, '')".to_string(),
            Facet::Status => format!(
                "CASE WHEN {IS_ERROR} THEN 'error' WHEN status = 499 THEN 'left' ELSE 'ok' END"
            ),
        }
    }

    /// `filter` without a facet's own include and exclude lists.
    fn without_own(facet: Facet, filter: &Filter) -> Filter {
        let mut other = filter.clone();
        match facet {
            Facet::Model => other.model = Values::default(),
            Facet::Lane => other.lane = Values::default(),
            Facet::Project => other.project = Values::default(),
            Facet::Status => other.status = Values::default(),
            Facet::Reason => other.reason = Values::default(),
            Facet::Agent => other.agent = Values::default(),
        }
        other
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn x133_six_facets_take_one_statement() {
        let (_home, history) = history_of(100_000, 7);
        let (counts, cost) = history
            .facet_pass(&Filter::new(all()), &ALL_FACETS)
            .expect("pass");
        assert_eq!(counts.len(), 6);
        assert_eq!(cost.statements, 1, "statements: {}", cost.statements);
    }

    #[test]
    fn x133_the_pass_does_a_fraction_of_the_old_work() {
        let (_home, history) = history_of(100_000, 7);
        let filter = Filter::new(all());
        let (_, old_steps) = old_facets(&history, &filter, &ALL_FACETS);
        let (_, cost) = history.facet_pass(&filter, &ALL_FACETS).expect("pass");
        eprintln!(
            "X133 vm_steps: old {old_steps} over 6 statements, new {} over {}",
            cost.vm_steps, cost.statements
        );
        assert!(
            cost.vm_steps * 3 <= old_steps,
            "new {} steps against old {old_steps}",
            cost.vm_steps
        );
    }

    #[test]
    fn x133_answers_match_the_per_facet_queries() {
        let (_home, history) = history_of(2_000, 7);
        let mut cases: Vec<(&str, Filter)> = vec![("no filter", Filter::new(all()))];
        let mut with = |label, edit: &dyn Fn(&mut Filter)| {
            let mut filter = Filter::new(all());
            edit(&mut filter);
            cases.push((label, filter));
        };
        with("include a model", &|f| {
            f.model = Values::is("model-2".into())
        });
        with("exclude a lane", &|f| {
            f.lane.exclude = strings(&["zai"]);
        });
        with("include two facets", &|f| {
            f.model = Values::is("model-1".into());
            f.lane = Values::is("kimi".into());
        });
        with("include one value of one facet and exclude another", &|f| {
            f.project.include = strings(&["project-1", "project-2"]);
            f.agent.exclude = strings(&["agent-1"]);
        });
        with("the unknown value included", &|f| {
            f.model.include = strings(&[""]);
            f.project.include = strings(&[""]);
            f.agent.include = strings(&[""]);
            f.reason.include = strings(&[""]);
        });
        with("the unknown value excluded", &|f| {
            f.project.exclude = strings(&[""]);
            f.agent.exclude = strings(&[""]);
            f.reason.exclude = strings(&[""]);
        });
        with("status classes included", &|f| {
            f.status.include = vec![StatusClass::Ok, StatusClass::ClientLeft];
        });
        with("a status class excluded", &|f| {
            f.status.exclude = vec![StatusClass::Error];
            f.reason.include = strings(&["timeout"]);
        });
        with("session, prefix and a duration bound", &|f| {
            f.session = Values::is("session-1".into());
            f.q = Some("model-".into());
            f.dur.lo = Some(100);
            f.dur.hi = Some(400);
        });
        for (label, filter) in &cases {
            let (old, _) = old_facets(&history, filter, &ALL_FACETS);
            let new = history.facets(filter, &ALL_FACETS).expect("facets");
            assert_eq!(new, old, "{label}");
            for facet in ALL_FACETS {
                let one = history.facets(filter, &[facet]).expect("facets");
                let (expected, _) = old_facets(&history, filter, &[facet]);
                assert_eq!(one, expected, "{label}: {facet:?} alone");
            }
        }
    }

    #[test]
    fn x133_the_top_20_cut_matches_the_per_facet_queries() {
        for models in [25, 20, 21, 5] {
            let (_home, history) = history_of(2_000, models);
            let mut filter = Filter::new(all());
            filter.lane = Values::is("zai".into());
            let (old, _) = old_facets(&history, &filter, &ALL_FACETS);
            let new = history.facets(&filter, &ALL_FACETS).expect("facets");
            assert_eq!(new, old, "{models} models");
            let model = &new[0];
            assert_eq!(model.cut, models > 20, "{models} models");
            assert_eq!(model.values.len() as u64, models.min(20), "{models} models");
        }
    }

    #[test]
    fn x133_counts_and_facets_agree_while_rows_arrive() {
        let home = TempHome::new();
        let mut reader = History::open(&db(&home)).expect("open");
        let rows: Vec<Row> = (0..300).map(|i| varied(i, 4)).collect();
        reader.insert(&rows).expect("insert");
        let mut writer = History::open(&db(&home)).expect("open writer");
        let mut arrived = 0;
        let (found, counts) = reader
            .search_then(
                Filter::new(all()),
                Page {
                    limit: 10,
                    offset: 0,
                },
                &[Facet::Lane, Facet::Model],
                || {
                    let more: Vec<Row> = (300..350).map(|i| varied(i, 4)).collect();
                    writer.insert(&more).expect("insert while reading");
                    arrived += more.len();
                },
            )
            .expect("search");
        assert_eq!(arrived, 50);
        assert_eq!(found.total, 300);
        for facet in &counts {
            let sum: u64 = facet.values.iter().map(|(_, n)| n).sum();
            assert_eq!(sum, found.total, "{:?}", facet.facet);
        }
        let later = reader
            .search_with_facets(
                Filter::new(all()),
                Page {
                    limit: 1,
                    offset: 0,
                },
                &[Facet::Lane],
            )
            .expect("search");
        assert_eq!(later.0.total, 350);
        let by_lane: BTreeMap<_, _> = later.1[0].values.iter().cloned().collect();
        assert_eq!(by_lane.values().sum::<u64>(), 350);
    }

    /// A stored row whose `model` column holds bytes that are not UTF-8: `facets` and the
    /// search with facets answer for the rows around it, the broken row counted under its
    /// lossy text.
    #[test]
    fn x180_a_row_with_broken_text_does_not_fail_the_facets() {
        let home = TempHome::new();
        let mut history = History::open(&db(&home)).expect("open");
        let mut rows: Vec<Row> = (0..20).map(|i| varied(i, 4)).collect();
        let broken = varied(20, 4);
        let broken_at = broken.at_ms;
        rows.push(broken);
        history.insert(&rows).expect("insert");
        let updated = history
            .conn
            .execute(
                "UPDATE requests SET model = CAST(x'66ff6f' AS TEXT) WHERE at_ms = ?1",
                params_from_iter([to_db(broken_at)]),
            )
            .expect("update");
        assert_eq!(updated, 1);
        let counts = history
            .facets(&Filter::new(all()), &ALL_FACETS)
            .expect("facets");
        assert_eq!(counts.len(), 6);
        for facet in &counts {
            let sum: u64 = facet.values.iter().map(|(_, n)| n).sum();
            assert_eq!(sum, 21, "{:?} counts every row", facet.facet);
        }
        let models = counts
            .iter()
            .find(|f| f.facet == Facet::Model)
            .expect("model facet");
        let values: BTreeMap<_, _> = models.values.iter().cloned().collect();
        assert_eq!(
            values.get("f\u{fffd}o"),
            Some(&1),
            "the broken row counts once under its lossy text"
        );
        let (found, counts) = history
            .search_with_facets(
                Filter::new(all()),
                Page {
                    limit: 50,
                    offset: 0,
                },
                &ALL_FACETS,
            )
            .expect("search with facets");
        assert_eq!(found.total, 21);
        for facet in &counts {
            let sum: u64 = facet.values.iter().map(|(_, n)| n).sum();
            assert_eq!(sum, 21, "{:?} counts every row", facet.facet);
        }
    }

    /// A stored row whose text column holds bytes that are not UTF-8: the search returns the
    /// row with the lossy text and the rows around it unchanged, and the session and project
    /// totals count every row. One database per column the search reads.
    #[test]
    fn x197_a_row_with_broken_text_in_any_column_is_still_returned() {
        let columns = [
            "session",
            "project",
            "agent",
            "lane",
            "reason",
            "stop",
            "upstream_id",
        ];
        let failed: Vec<String> = columns
            .iter()
            .filter_map(|column| {
                broken_text_search(column)
                    .err()
                    .map(|why| format!("{column}: {why}"))
            })
            .collect();
        assert!(
            failed.is_empty(),
            "a row with broken text failed the page: {failed:#?}"
        );
    }

    /// The scenario for one column: 20 valid rows and one whose `column` holds bytes that are
    /// not UTF-8; the search returns every row, the broken one under its lossy text and the
    /// valid ones unchanged, and the session and project totals count every row.
    fn broken_text_search(column: &str) -> Result<(), String> {
        let home = TempHome::new();
        let mut history = History::open(&db(&home)).map_err(|e| format!("open: {e}"))?;
        let mut rows: Vec<Row> = (0..20).map(|i| varied(i, 4)).collect();
        let broken = varied(20, 4);
        let broken_at = broken.at_ms;
        rows.push(broken);
        history.insert(&rows).map_err(|e| format!("insert: {e}"))?;
        let updated = history
            .conn
            .execute(
                &format!("UPDATE requests SET {column} = CAST(x'66ff6f' AS TEXT) WHERE at_ms = ?1"),
                params_from_iter([to_db(broken_at)]),
            )
            .map_err(|e| format!("update: {e}"))?;
        if updated != 1 {
            return Err(format!("the update set {updated} rows"));
        }
        let found = history
            .search(
                Filter::new(all()),
                Page {
                    limit: 50,
                    offset: 0,
                },
            )
            .map_err(|e| format!("search: {e}"))?;
        if found.total != 21 {
            return Err(format!("the total {} is not every row", found.total));
        }
        if found.rows.len() != 21 {
            return Err(format!("the page holds {} rows", found.rows.len()));
        }
        let lossy = "f\u{fffd}o";
        let shown = match found.rows.iter().find(|r| r.at_ms == broken_at) {
            None => return Err("the broken row is not on the page".into()),
            Some(row) => match column {
                "session" => row.session.as_deref(),
                "project" => row.project.as_deref(),
                "agent" => row.agent.as_deref(),
                "lane" => Some(row.lane.as_str()),
                "reason" => row.reason.as_deref(),
                "stop" => row.stop.as_deref(),
                "upstream_id" => row.upstream_id.as_deref(),
                other => return Err(format!("no such column {other}")),
            },
        };
        if shown != Some(lossy) {
            return Err(format!("the broken row shows {shown:?}"));
        }
        let mut kept = found.rows.clone();
        kept.retain(|r| r.at_ms != broken_at);
        kept.sort_by_key(|r| r.at_ms);
        if kept != rows[..20] {
            return Err("the rows around it changed".into());
        }
        for by in [GroupBy::Session, GroupBy::Project] {
            let groups = history
                .totals(all(), by)
                .map_err(|e| format!("{by:?} totals: {e}"))?;
            let counted: u64 = groups.iter().map(|t| t.n).sum();
            if counted != 21 {
                return Err(format!("{by:?} totals count {counted} rows"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod p11 {
    use super::percentiles;

    /// The nearest-rank percentiles of `times`, read from a sorted copy.
    fn sorted_ranks(times: &[u64]) -> (Option<u64>, Option<u64>) {
        let mut sorted = times.to_vec();
        sorted.sort_unstable();
        let rank = |pct: usize| {
            let at = (pct * sorted.len()).div_ceil(100).max(1);
            sorted.get(at - 1).copied()
        };
        (rank(50), rank(95))
    }

    #[test]
    fn p11_percentiles_read_a_list_in_any_order() {
        let lists: [Vec<u64>; 6] = [
            vec![],
            vec![7],
            vec![9, 1],
            vec![5, 5, 5, 1, 9],
            (0..1000).rev().collect(),
            (0..997).map(|i| (i * 7919) % 4000).collect(),
        ];
        for list in lists {
            let mut times = list.clone();
            assert_eq!(percentiles(&mut times), sorted_ranks(&list), "{list:?}");
        }
    }
}

#[cfg(test)]
mod p13 {
    use huddle_testkit::temp_home::TempHome;

    use super::{Filter, Sort, SortKey};
    use crate::history::History;
    use crate::row::{Range, Row};

    const DAY: u64 = 86_400_000;
    const NOW: u64 = 1_800_000_000_000;

    /// A reader over 4,000 rows spread across 90 days, the slices it cuts and the true count of
    /// each.
    fn sliced() -> (TempHome, History, Filter, Vec<(Range, u64)>) {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        let rows: Vec<Row> = (0..4_000)
            .map(|i| Row {
                at_ms: NOW - 90 * DAY + i * (90 * DAY / 4_000),
                model: format!("model-{}", i % 3),
                lane: "zai".into(),
                status: 200,
                dur_ms: 100 + i,
                ..Row::default()
            })
            .collect();
        History::open(&path)
            .expect("open")
            .insert(&rows)
            .expect("insert");
        let reader = History::open_read(&path, &crate::ScanBudget::new())
            .expect("open read")
            .slicing_from(1);
        let filter = Filter::new(Range {
            from_ms: NOW - 90 * DAY,
            to_ms: NOW + 1,
        });
        let slices = reader
            .slices_of(filter.range, 1, &crate::Zone::fixed(0))
            .expect("slices");
        assert_eq!(slices.len(), 4, "{slices:?}");
        let counted = slices
            .into_iter()
            .map(|slice| {
                let part = Filter {
                    range: slice,
                    ..filter.clone()
                };
                (slice, reader.count_part(&part).expect("count"))
            })
            .collect();
        (home, reader, filter, counted)
    }

    /// Checks the sliced page, read with `counts` in place of the true counts, against the page
    /// one statement reads: the same rows, and one past the limit, which `more` and `next` are
    /// derived from.
    fn same_page(
        reader: &History,
        filter: &Filter,
        counted: &[(Range, u64)],
        counts: [u64; 4],
        take: u64,
        skip: u64,
    ) {
        let given: Vec<(Range, u64)> = counted
            .iter()
            .zip(counts)
            .map(|((slice, _), n)| (*slice, n))
            .collect();
        let got = reader
            .page_of_slices(filter, given.into_iter(), take, skip)
            .expect("page");
        let want = reader.page_part(filter, take, skip).expect("page");
        assert_eq!(want.len() as u64, take, "the fixture holds a full page");
        let ids = |page: &[(u64, Row)]| page.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(
            ids(&got),
            ids(&want),
            "counts {counts:?}, take {take}, skip {skip}"
        );
        assert_eq!(got, want, "counts {counts:?}, take {take}, skip {skip}");
    }

    #[test]
    fn p13_a_page_across_slices_ignores_counts_that_are_off() {
        let (_home, reader, filter, counted) = sliced();
        let truth: Vec<u64> = counted.iter().map(|(_, n)| *n).collect();
        let [a, b, c, d] = [truth[0], truth[1], truth[2], truth[3]];
        // Newest first: the newest slice counted one short (a row arrived after its count) and
        // five long, with the page crossing into the slice before it.
        for newest in [d - 1, d + 5] {
            same_page(&reader, &filter, &counted, [a, b, c, newest], d + 21, 0);
            same_page(&reader, &filter, &counted, [a, b, c, newest], 61, d - 30);
        }
        // Oldest first: the oldest slice counted long (rows pruned after its count) and short.
        let mut ascending = filter.clone();
        ascending.sort = Sort {
            key: SortKey::At,
            desc: false,
        };
        for oldest in [a + 50, a - 1] {
            same_page(&reader, &ascending, &counted, [oldest, b, c, d], a + 21, 0);
            same_page(&reader, &ascending, &counted, [oldest, b, c, d], 61, a - 30);
        }
    }
}

#[cfg(test)]
mod s41 {
    use huddle_testkit::temp_home::TempHome;

    use crate::history::History;

    /// The plan steps of `sql` with `args`.
    fn plan(history: &History, sql: &str, args: &[rusqlite::types::Value]) -> Vec<String> {
        let mut stmt = history
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("plan");
        stmt.query_map(rusqlite::params_from_iter(args), |r| r.get(3))
            .expect("plan")
            .collect::<Result<_, _>>()
            .expect("plan")
    }

    #[test]
    fn s41_a_session_narrowed_read_of_the_whole_history_seeks_the_session_index() {
        let home = TempHome::new();
        let mut history =
            History::open(&home.root().join("scratch/history/huddle.db")).expect("open");
        let rows: Vec<crate::Row> = (0..40)
            .map(|n| crate::Row {
                at_ms: 1_000 + n,
                model: "glm-5.3".into(),
                lane: "zai".into(),
                session: Some(format!("s{}", n % 4)),
                ..crate::Row::default()
            })
            .collect();
        history.insert(&rows).expect("insert");
        // A range that holds every row, as `range=90d` does on a database kept 90 days.
        let whole = crate::Range {
            from_ms: 0,
            to_ms: 1_000_000,
        };
        let narrow = super::Narrow {
            sessions: vec!["s1".into(), "s2".into()],
            projects: Vec::new(),
        };
        let (sql, args) = history
            .totals_sql(whole, super::GroupBy::Session, &narrow)
            .expect("totals sql");
        let steps = plan(&history, &sql, &args);
        assert!(
            steps
                .iter()
                .any(|step| step.contains("requests_session_at_ms")),
            "session-narrowed totals read every row: {steps:?}"
        );
        let (sql, args) = history
            .buckets_sql(whole, Some("s1"), None)
            .expect("buckets sql");
        let steps = plan(&history, &sql, &args);
        assert!(
            steps
                .iter()
                .any(|step| step.contains("requests_session_at_ms")),
            "session buckets read every row: {steps:?}"
        );
        // Without a session the whole history is still read in row order.
        let (sql, args) = history
            .totals_sql(whole, super::GroupBy::Model, &super::Narrow::default())
            .expect("totals sql");
        let steps = plan(&history, &sql, &args);
        assert!(
            steps.iter().all(|step| step.starts_with("SCAN requests")),
            "{steps:?}"
        );
    }
}

#[cfg(test)]
mod n02 {
    use huddle_testkit::temp_home::TempHome;

    use super::{Facet, Filter, GroupBy, Page, StatusClass, Values};
    use crate::history::History;
    use crate::row::{Range, Row};

    fn all() -> Range {
        Range {
            from_ms: 0,
            to_ms: u64::MAX / 2,
        }
    }

    fn row(at_ms: u64, status: u16, reason: Option<&str>) -> Row {
        Row {
            at_ms,
            model: "glm-5.3-flash".into(),
            lane: "zai".into(),
            status,
            reason: reason.map(str::to_owned),
            dur_ms: 10,
            ..Row::default()
        }
    }

    fn history() -> (TempHome, History) {
        let home = TempHome::new();
        let mut history =
            History::open(&home.root().join("scratch/history/huddle.db")).expect("open");
        history
            .insert(&[
                row(1_000, 200, None),
                row(2_000, 400, Some("threads beta")),
                row(3_000, 400, Some("upstream")),
            ])
            .expect("insert");
        (home, history)
    }

    #[test]
    fn n02_usage_and_the_error_filter_skip_a_threads_refusal() {
        let (_home, history) = history();

        let totals = history.totals(all(), GroupBy::Lane).expect("totals");
        assert_eq!(totals.len(), 1);
        assert_eq!((totals[0].n, totals[0].err), (3, 1), "{totals:?}");
        let buckets = history.buckets(all(), 60_000, None, None).expect("buckets");
        let n: u64 = buckets.iter().map(|b| b.n).sum();
        let err: u64 = buckets.iter().map(|b| b.err).sum();
        assert_eq!((n, err), (3, 1), "{buckets:?}");

        let page = Page {
            limit: 10,
            offset: 0,
        };
        let mut errors = Filter::new(all());
        errors.status = Values::is(StatusClass::Error);
        let found = history.search(errors.clone(), page).expect("search");
        assert_eq!(found.total, 1);
        assert_eq!(found.rows[0].reason.as_deref(), Some("upstream"));
        let mut ok = Filter::new(all());
        ok.status = Values::is(StatusClass::Ok);
        let found = history.search(ok, page).expect("search");
        assert_eq!(found.total, 2, "the refusal is an ok row");
        let mut not_errors = Filter::new(all());
        not_errors.status.exclude = vec![StatusClass::Error];
        let found = history.search(not_errors, page).expect("search");
        assert_eq!(found.total, 2);

        let facets = history
            .facets(&Filter::new(all()), &[Facet::Status])
            .expect("facets");
        let mut status = facets[0].values.clone();
        status.sort();
        assert_eq!(status, vec![("error".into(), 1), ("ok".into(), 2)]);
        let narrowed = history
            .facets(&errors, &[Facet::Status, Facet::Reason])
            .expect("facets");
        assert_eq!(narrowed[1].values, vec![("upstream".into(), 1)]);
    }
}
