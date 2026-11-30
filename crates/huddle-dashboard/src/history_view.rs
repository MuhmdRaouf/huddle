//! huddle-dashboard: the history endpoint.
//!
//! `parse` turns a query string into a typed request, `answer` runs it against an open
//! database and prices the token sums. Neither touches the async runtime: the caller runs
//! them on a blocking thread.

use std::collections::BTreeMap;

use huddle_catalog::prices::{
    CLAUDE_PRICES_RETRIEVED, PRICES_RETRIEVED, TokenCounts, cost_usd, is_api_equivalent, price_of,
};
use huddle_config::clock::now_ms;
use huddle_history::{
    Bounds, Bucket, Cursor, Facet, FacetCounts, Filter, GroupBy, History, HistoryError, ModelUsage,
    Narrow, Page, Range, Row, Sort, SortKey, StatusClass, Total, Values, Zone,
};
use serde_json::{Value, json};

use huddle_router::tokens_note::tokens_note;

const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// The most rows one search page holds.
pub const MAX_LIMIT: u64 = 500;
const DEFAULT_LIMIT: u64 = 100;

/// The preset ranges, as the page names them, each with its length.
const PRESETS: [(&str, u64); 6] = [
    ("15m", 15 * MINUTE),
    ("1h", HOUR),
    ("24h", DAY),
    ("7d", 7 * DAY),
    ("30d", 30 * DAY),
    ("90d", 90 * DAY),
];

/// Bucket widths from fine to coarse; a window takes the finest one that gives at most
/// `MAX_BUCKETS` buckets.
const WIDTHS: [u64; 12] = [
    30 * SECOND,
    MINUTE,
    5 * MINUTE,
    10 * MINUTE,
    15 * MINUTE,
    30 * MINUTE,
    HOUR,
    2 * HOUR,
    3 * HOUR,
    6 * HOUR,
    12 * HOUR,
    DAY,
];
const MAX_BUCKETS: u64 = 120;

/// The largest zone offset a browser reports: UTC+14 is the farthest east, UTC-12 the farthest west.
const MAX_TZ_OFFSET_MIN: i32 = 840;

/// One time window the page asks for: a preset or a custom from-to, cut to the kept history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    name: &'static str,
    from_ms: u64,
    to_ms: u64,
    /// The start the window was cut to when it began before the kept history.
    clamped_from_ms: Option<u64>,
}

impl Window {
    /// The window from `from_ms` to `to_ms`, cut to start no earlier than `earliest_ms`.
    fn new(name: &'static str, from_ms: u64, to_ms: u64, earliest_ms: u64) -> Window {
        let clamped = from_ms < earliest_ms;
        Window {
            name,
            from_ms: from_ms.max(earliest_ms),
            to_ms,
            clamped_from_ms: clamped.then_some(earliest_ms),
        }
    }

    /// The bucket width: the finest step that keeps the window within `MAX_BUCKETS` buckets.
    pub fn width_ms(self) -> u64 {
        let length = self.to_ms.saturating_sub(self.from_ms);
        WIDTHS
            .iter()
            .copied()
            .find(|width| length.div_ceil(*width) <= MAX_BUCKETS)
            .unwrap_or(DAY)
    }

    fn range(self) -> Range {
        Range {
            from_ms: self.from_ms,
            to_ms: self.to_ms,
        }
    }
}

/// What a totals answer carries beyond the sums.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotalsShape {
    /// Each row's per-model split; `models=0` leaves it out.
    pub models: bool,
    /// The sessions or projects the totals keep, filtered in SQL.
    pub narrow: Narrow,
    /// The reader's zone; only day keys use it.
    pub zone: Zone,
}

/// One parsed history question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    Buckets {
        window: Window,
        session: Option<String>,
        project: Option<String>,
        /// The reader's zone; buckets are stretches of its local time.
        zone: Zone,
    },
    Totals(Window, GroupBy, TotalsShape),
    Search {
        window: Window,
        filter: Box<Filter>,
        page: Page,
        /// The facets whose value counts ride on the answer; none when not asked.
        facets: Vec<Facet>,
    },
    /// How much history the router keeps.
    Meta {
        retention: Retention,
    },
}

/// How much history the router keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    /// Rows older than this many days are pruned.
    Days(u64),
    /// Pruning is skipped; the cause names the file or the key, never their text.
    NotPruning(&'static str),
    /// Pruning is skipped because config.toml does not parse; the page's config banner says so,
    /// so the history note does not say it again.
    ConfigFault,
}

/// Why a request did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// 400, with the one-line reason.
    Bad(String),
    /// 404: no such view.
    UnknownView,
}

/// The pairs of a query string, percent-decoded.
fn pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (decode(key), decode(value))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
        match byte {
            b'+' => out.push(b' '),
            b'%' => match (hex(i + 1), hex(i + 2)) {
                (Some(high), Some(low)) => {
                    out.push((high * 16 + low) as u8);
                    i += 2;
                }
                _ => out.push(byte),
            },
            _ => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn bad(reason: impl Into<String>) -> Refusal {
    Refusal::Bad(reason.into())
}

/// The window a query names: `from` and `to` together (custom), or a preset `range`
/// (24 h when neither is given). A start before the kept history is cut to it; while pruning is
/// skipped every row is kept, so nothing is cut.
fn window_of(
    range: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
    now_ms: u64,
    retention: Retention,
) -> Result<Window, Refusal> {
    // While pruning is skipped every row is still on disk, so no window is cut.
    let earliest = match retention {
        Retention::Days(days) => now_ms.saturating_sub(days.saturating_mul(DAY)),
        Retention::NotPruning(_) | Retention::ConfigFault => 0,
    };
    let end = now_ms + 1;
    let window = match (from, to) {
        (None, None) => {
            let (name, length) = match range {
                None => PRESETS[2],
                Some(text) => PRESETS
                    .iter()
                    .copied()
                    .find(|(name, _)| *name == text)
                    .ok_or_else(|| bad("range must be 15m, 1h, 24h, 7d, 30d or 90d"))?,
            };
            Window::new(name, now_ms.saturating_sub(length), end, earliest)
        }
        (Some(from), Some(to)) => {
            let whole = |text: &str| {
                text.parse::<u64>()
                    .map_err(|_| bad("from and to must be whole milliseconds"))
            };
            Window::new("custom", whole(from)?, whole(to)?.min(end), earliest)
        }
        _ => return Err(bad("from and to go together")),
    };
    if window.from_ms >= window.to_ms {
        return Err(bad("from must be before to, inside the kept history"));
    }
    Ok(window)
}

/// The rows a totals question keeps: `session=<id>` or `sessions=<id>,<id>` when grouped by
/// session, `project=<name>` when grouped by project. The two session keys together name at
/// most `MAX_VALUES` ids.
fn narrow_of<'a>(by: GroupBy, get: &impl Fn(&str) -> Option<&'a str>) -> Result<Narrow, Refusal> {
    let mut narrow = Narrow::default();
    match by {
        GroupBy::Session | GroupBy::Agent => {
            narrow.sessions.extend(get("session").map(str::to_owned));
            narrow.sessions.extend(
                get("sessions")
                    .into_iter()
                    .flat_map(|ids| ids.split(','))
                    .take(MAX_VALUES + 1)
                    .map(str::to_owned),
            );
            if narrow.sessions.len() > MAX_VALUES {
                return Err(bad(format!("sessions takes at most {MAX_VALUES} values")));
            }
        }
        GroupBy::Project => narrow.projects.extend(get("project").map(str::to_owned)),
        _ => {}
    }
    Ok(narrow)
}

/// The most offset changes `tz` may list: two cover 90 days.
const MAX_TZ_CHANGES: usize = 8;

/// The reader's zone: `tz=<from_ms>:<offset_min>,...` (the offsets in force across the range,
/// `from_ms` strictly ascending), or `tz_offset_min=<offset_min>` for one offset, or UTC when
/// neither is given. Offsets are minutes east of UTC, at most `MAX_TZ_OFFSET_MIN` either way.
fn zone_of(tz: Option<&str>, tz_offset_min: Option<&str>) -> Result<Zone, Refusal> {
    let offset = |text: &str| {
        text.parse::<i32>()
            .ok()
            .filter(|minutes| (-MAX_TZ_OFFSET_MIN..=MAX_TZ_OFFSET_MIN).contains(minutes))
    };
    match (tz, tz_offset_min) {
        (None, None) => Ok(Zone::fixed(0)),
        (Some(_), Some(_)) => Err(bad("give tz or tz_offset_min, not both")),
        (None, Some(text)) => offset(text).map(Zone::fixed).ok_or_else(|| {
            bad(format!(
                "tz_offset_min must be a whole number of minutes from -{MAX_TZ_OFFSET_MIN} to {MAX_TZ_OFFSET_MIN}"
            ))
        }),
        (Some(text), None) => {
            let changes: Option<Vec<(u64, i32)>> = text
                .split(',')
                .take(MAX_TZ_CHANGES + 1)
                .map(|change| {
                    let (from_ms, minutes) = change.split_once(':')?;
                    Some((from_ms.parse::<u64>().ok()?, offset(minutes)?))
                })
                .collect();
            changes
                .filter(|changes| changes.len() <= MAX_TZ_CHANGES)
                .and_then(|changes| Zone::changes(&changes))
                .ok_or_else(|| {
                    bad(format!(
                        "tz must be 1 to {MAX_TZ_CHANGES} <from_ms>:<offset_min> changes, from_ms ascending, offsets from -{MAX_TZ_OFFSET_MIN} to {MAX_TZ_OFFSET_MIN} minutes"
                    ))
                })
        }
    }
}

/// The most values one key may list.
const MAX_VALUES: usize = 50;

/// The values a repeated `name` includes and a repeated `-name` excludes. An empty value is
/// skipped, and the class `any` filters nothing.
fn values_of<T>(
    pairs: &[(String, String)],
    name: &str,
    read: impl Fn(&str) -> Result<T, Refusal>,
) -> Result<Values<T>, Refusal> {
    let list = |key: &str| -> Result<Vec<T>, Refusal> {
        let given: Vec<&str> = pairs
            .iter()
            .filter(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v.as_str())
            .collect();
        if given.len() > MAX_VALUES {
            return Err(bad(format!("{key} takes at most {MAX_VALUES} values")));
        }
        given.into_iter().map(&read).collect()
    };
    Ok(Values {
        include: list(name)?,
        exclude: list(&format!("-{name}"))?,
    })
}

/// The longest `q` a search takes, in characters.
const MAX_Q_CHARS: usize = 100;

/// The keys every view reads.
const COMMON_KEYS: [&str; 6] = ["view", "range", "from", "to", "tz_offset_min", "tz"];

/// The search filters: each also has a `-` exclude form, and both may repeat.
const SEARCH_FILTER_KEYS: [&str; 7] = [
    "model", "lane", "session", "agent", "project", "status", "reason",
];

/// The keys `view` reads once each besides `COMMON_KEYS`; none for a view that does not exist.
fn view_keys(view: &str) -> Option<&'static [&'static str]> {
    match view {
        "buckets" => Some(&["session", "project"]),
        "totals" => Some(&["by", "models", "session", "sessions", "project"]),
        "search" => Some(&[
            "limit", "offset", "sort", "before", "facets", "q", "dur", "ttft", "tok_in", "tok_out",
        ]),
        "meta" => Some(&[]),
        _ => None,
    }
}

/// Refuses a key `view` does not read, and a single-valued key given twice, even empty. The
/// refusal names a key only when the view reads it, so it never echoes the caller's own text.
fn check_keys(view: &str, pairs: &[(String, String)]) -> Result<(), Refusal> {
    let Some(own) = view_keys(view) else {
        return Ok(());
    };
    let mut seen: Vec<&str> = Vec::new();
    for (key, _) in pairs {
        let key = key.as_str();
        let filter = key.strip_prefix('-').unwrap_or(key);
        if view == "search" && SEARCH_FILTER_KEYS.contains(&filter) {
            continue;
        }
        if !COMMON_KEYS.contains(&key) && !own.contains(&key) {
            return Err(bad("unknown key"));
        }
        if seen.contains(&key) {
            return Err(bad(format!("{key} must be given once")));
        }
        seen.push(key);
    }
    Ok(())
}

/// The sort a search asks for: `at`, `dur`, `ttft`, `tok_in` or `tok_out`, `-` first for
/// descending; newest first when absent.
fn sort_of(text: Option<&str>) -> Result<Sort, Refusal> {
    let Some(text) = text else {
        return Ok(Sort::default());
    };
    let (desc, name) = match text.strip_prefix('-') {
        Some(name) => (true, name),
        None => (false, text),
    };
    let key = match name {
        "at" => SortKey::At,
        "dur" => SortKey::Dur,
        "ttft" => SortKey::Ttft,
        "tok_in" => SortKey::TokIn,
        "tok_out" => SortKey::TokOut,
        _ => {
            return Err(bad(
                "sort must be at, dur, ttft, tok_in or tok_out, `-` first for descending",
            ));
        }
    };
    Ok(Sort { key, desc })
}

/// The most facets one search lists.
const MAX_FACETS: usize = 6;

/// The facets `facets=a,b` names: known names only, each once, at most six.
fn facets_of(text: Option<&str>) -> Result<Vec<Facet>, Refusal> {
    let wrong = || bad("facets must list model, lane, project, status, reason or agent, each once");
    let mut found = Vec::new();
    for name in text.into_iter().flat_map(|text| text.split(',')) {
        let facet = match name {
            "model" => Facet::Model,
            "lane" => Facet::Lane,
            "project" => Facet::Project,
            "status" => Facet::Status,
            "reason" => Facet::Reason,
            "agent" => Facet::Agent,
            _ => return Err(wrong()),
        };
        if found.contains(&facet) || found.len() == MAX_FACETS {
            return Err(wrong());
        }
        found.push(facet);
    }
    Ok(found)
}

/// A cursor as `<at_ms>:<id>`.
fn cursor_of(text: Option<&str>) -> Result<Option<Cursor>, Refusal> {
    let Some(text) = text else {
        return Ok(None);
    };
    let whole = |part: &str| part.parse::<u64>().ok();
    match text.split_once(':') {
        Some((at, id)) => match (whole(at), whole(id)) {
            (Some(at_ms), Some(id)) => Ok(Some(Cursor { at_ms, id })),
            _ => Err(bad("before must be <at_ms>:<id>")),
        },
        None => Err(bad("before must be <at_ms>:<id>")),
    }
}

/// The range a key names as `lo..hi`, `lo..` or `..hi`; an absent or empty key is open.
fn bounds_of(pairs: &[(String, String)], key: &str) -> Result<Bounds, Refusal> {
    let Some((_, text)) = pairs.iter().find(|(k, v)| k == key && !v.is_empty()) else {
        return Ok(Bounds::default());
    };
    let wrong = || {
        bad(format!(
            "{key} must be lo..hi, lo.. or ..hi in whole numbers"
        ))
    };
    let (lo, hi) = text.split_once("..").ok_or_else(wrong)?;
    let end = |part: &str| -> Result<Option<u64>, Refusal> {
        if part.is_empty() {
            return Ok(None);
        }
        part.parse::<u64>().map(Some).map_err(|_| wrong())
    };
    let bounds = Bounds {
        lo: end(lo)?,
        hi: end(hi)?,
    };
    match bounds {
        Bounds { lo: None, hi: None } => Err(wrong()),
        Bounds {
            lo: Some(lo),
            hi: Some(hi),
        } if lo > hi => Err(bad(format!("{key} has a start above its end"))),
        _ => Ok(bounds),
    }
}

/// Parses `query` (the part after `?`) at time `now_ms`.
pub fn parse(query: &str, now_ms: u64, retention: Retention) -> Result<Query, Refusal> {
    let pairs = pairs(query);
    let get = |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    };
    if let Some(view) = get("view") {
        check_keys(view, &pairs)?;
    }
    let window = window_of(get("range"), get("from"), get("to"), now_ms, retention)?;
    let zone = zone_of(get("tz"), get("tz_offset_min"))?;
    match get("view") {
        None => Err(bad("view is required: buckets, totals, search or meta")),
        Some("meta") => Ok(Query::Meta { retention }),
        Some("buckets") => Ok(Query::Buckets {
            window,
            session: get("session").map(str::to_owned),
            project: get("project").map(str::to_owned),
            zone,
        }),
        Some("totals") => {
            let by = match get("by") {
                None => GroupBy::Model,
                Some("session") => GroupBy::Session,
                Some("project") => GroupBy::Project,
                Some("model") => GroupBy::Model,
                Some("lane") => GroupBy::Lane,
                Some("reason") => GroupBy::Reason,
                Some("agent") => GroupBy::Agent,
                Some("day") => GroupBy::Day,
                Some(_) => {
                    return Err(bad(
                        "by must be session, project, model, lane, reason, agent or day",
                    ));
                }
            };
            let shape = TotalsShape {
                models: get("models") != Some("0"),
                narrow: narrow_of(by, &get)?,
                zone,
            };
            Ok(Query::Totals(window, by, shape))
        }
        Some("search") => {
            let mut filter = Filter::new(window.range());
            filter.model = values_of(&pairs, "model", |v| Ok(v.to_owned()))?;
            filter.lane = values_of(&pairs, "lane", |v| Ok(v.to_owned()))?;
            filter.session = values_of(&pairs, "session", |v| Ok(v.to_owned()))?;
            filter.agent = values_of(&pairs, "agent", |v| Ok(v.to_owned()))?;
            filter.project = values_of(&pairs, "project", |v| Ok(v.to_owned()))?;
            filter.reason = values_of(&pairs, "reason", |v| Ok(v.to_owned()))?;
            filter.dur = bounds_of(&pairs, "dur")?;
            filter.ttft = bounds_of(&pairs, "ttft")?;
            filter.tok_in = bounds_of(&pairs, "tok_in")?;
            filter.tok_out = bounds_of(&pairs, "tok_out")?;
            filter.q = match get("q") {
                Some(text) if text.chars().count() > MAX_Q_CHARS => {
                    return Err(bad(format!("q takes at most {MAX_Q_CHARS} characters")));
                }
                other => other.map(str::to_owned),
            };
            filter.status = values_of(&pairs, "status", |v| match v {
                "any" => Ok(StatusClass::Any),
                "ok" => Ok(StatusClass::Ok),
                "error" => Ok(StatusClass::Error),
                "left" => Ok(StatusClass::ClientLeft),
                _ => Err(bad("status must be any, ok, error or left")),
            })?;
            let number = |name: &str, default: u64| match get(name) {
                None => Ok(default),
                Some(text) => text
                    .parse::<u64>()
                    .map_err(|_| bad(format!("{name} must be a whole number"))),
            };
            let page = Page {
                limit: number("limit", DEFAULT_LIMIT)?.min(MAX_LIMIT),
                offset: number("offset", 0)?,
            };
            filter.sort = sort_of(get("sort"))?;
            filter.before = cursor_of(get("before"))?;
            if filter.before.is_some() && (page.offset != 0 || filter.sort != Sort::default()) {
                return Err(bad("before takes sort=-at and no offset"));
            }
            Ok(Query::Search {
                window,
                filter: Box::new(filter),
                page,
                facets: facets_of(get("facets"))?,
            })
        }
        Some(_) => Err(Refusal::UnknownView),
    }
}

/// Token sums as stored: the input total holds the cache reads and writes, and `cache_write_1h`
/// is the one-hour part of `cache_write`.
#[derive(Clone, Copy)]
struct Sums {
    tok_in: u64,
    cache_read: u64,
    cache_write: u64,
    cache_write_1h: u64,
    out: u64,
}

impl Sums {
    fn cost(&self, model: &str) -> f64 {
        cost_usd(
            model,
            &TokenCounts::from_stored(
                self.tok_in,
                self.out,
                self.cache_read,
                self.cache_write,
                self.cache_write_1h,
            ),
        )
    }
}

fn bucket_sums(b: &Bucket) -> Sums {
    Sums {
        tok_in: b.tok_in,
        cache_read: b.cache_read,
        cache_write: b.cache_write,
        cache_write_1h: b.cache_write_1h,
        out: b.tok_out,
    }
}

fn usage_sums(m: &ModelUsage) -> Sums {
    Sums {
        tok_in: m.tok_in,
        cache_read: m.cache_read,
        cache_write: m.cache_write,
        cache_write_1h: m.cache_write_1h,
        out: m.tok_out,
    }
}

/// What the cache reads saved: the same tokens at the full input rate minus what they cost.
fn cache_saved(model: &str, cache_read: u64) -> f64 {
    price_of(model).map_or(0.0, |p| {
        (cache_read as f64 / 1_000_000.0) * (p.input - p.cache_read)
    })
}

/// A row's cost; unknown when any count is unknown or the model has no price.
fn row_cost(row: &Row) -> Option<f64> {
    price_of(&row.model)?;
    let total = row.tokens_in?;
    let out = row.tokens_out?;
    Some(
        Sums {
            tok_in: total,
            cache_read: row.cache_read.unwrap_or(0),
            cache_write: row.cache_write.unwrap_or(0),
            cache_write_1h: row.cache_write_1h.unwrap_or(0),
            out,
        }
        .cost(&row.model),
    )
}

fn envelope(view: &str, window: Window) -> serde_json::Map<String, Value> {
    let Value::Object(mut map) = json!({
        "view": view,
        "range": window.name,
        "from_ms": window.from_ms,
        "to_ms": window.to_ms,
        "prices_retrieved": PRICES_RETRIEVED,
        "claude_prices_retrieved": CLAUDE_PRICES_RETRIEVED,
    }) else {
        return serde_json::Map::new();
    };
    if let Some(clamped) = window.clamped_from_ms {
        map.insert("clamped_from_ms".into(), json!(clamped));
    }
    map
}

/// The answer to `query` as JSON.
/// `aliases` maps an old folder name to the repository it belongs to, for project totals.
pub fn answer(
    history: &History,
    query: &Query,
    aliases: &BTreeMap<String, String>,
) -> Result<Value, HistoryError> {
    match query {
        Query::Buckets {
            window,
            session,
            project,
            zone,
        } => {
            let buckets = history.buckets_in(
                window.range(),
                window.width_ms(),
                session.as_deref(),
                project.as_deref(),
                zone.clone(),
            )?;
            let rows: Vec<Value> = buckets
                .iter()
                .map(|b| {
                    json!({
                        "start_ms": b.start_ms, "model": b.model, "n": b.n, "err": b.err,
                        "tok_in": b.tok_in, "cache_read": b.cache_read,
                        "cache_write": b.cache_write, "tok_out": b.tok_out,
                        "ttft_p50": b.ttft_p50, "ttft_p95": b.ttft_p95,
                        "cache_write_1h": b.cache_write_1h,
                        "cost_usd": bucket_sums(b).cost(&b.model),
                        "cost_exact": b.unsplit_n == 0,
                    })
                })
                .collect();
            let mut out = envelope("buckets", *window);
            out.insert("width_ms".into(), json!(window.width_ms()));
            out.insert("buckets".into(), Value::Array(rows));
            Ok(Value::Object(out))
        }
        Query::Totals(window, GroupBy::Reason, _) => {
            let totals = history.totals(window.range(), GroupBy::Reason)?;
            let rows: Vec<Value> = totals.iter().filter_map(reason_row).collect();
            let mut out = envelope("totals", *window);
            out.insert("by".into(), json!(group_name(GroupBy::Reason)));
            out.insert("totals".into(), Value::Array(rows));
            Ok(Value::Object(out))
        }
        Query::Totals(window, by, shape) => {
            let mut overall = None;
            let totals = match by {
                GroupBy::Day => history.totals_in(window.range(), *by, shape.zone.clone())?,
                GroupBy::Model | GroupBy::Lane => {
                    let (totals, ttft) =
                        history.totals_with_ttft(window.range(), *by, &shape.narrow)?;
                    overall = Some(ttft);
                    totals
                }
                _ => history.totals_with_aliases(window.range(), *by, aliases, &shape.narrow)?,
            };
            let rows: Vec<Value> = totals
                .iter()
                .map(|t| {
                    let cost: f64 = t.models.iter().map(|m| usage_sums(m).cost(&m.model)).sum();
                    let unpriced = t.models.iter().filter(|m| price_of(&m.model).is_none());
                    let mut row = json!({
                        "key": t.key, "n": t.n, "err": t.err, "tok_in": t.tok_in,
                        "cache_read": t.cache_read, "cache_write": t.cache_write,
                        "cache_write_1h": t.cache_write_1h,
                        "cost_exact": t.unsplit_n == 0,
                        "tok_out": t.tok_out, "n_unknown": t.n_unknown,
                        "first_ms": t.first_ms, "last_ms": t.last_ms,
                        "ttft_p50": t.ttft_p50, "ttft_p95": t.ttft_p95,
                        "cost_usd": cost,
                        "api_equivalent": t.models.iter().any(|m| is_api_equivalent(&m.model)),
                        "priced": t.models.iter().all(|m| price_of(&m.model).is_some()),
                        "unpriced_n": unpriced.clone().map(|m| m.n).sum::<u64>(),
                        "unpriced_tokens": unpriced.map(|m| m.tok_in + m.tok_out).sum::<u64>(),
                        "cache_saved_usd": t
                            .models
                            .iter()
                            .map(|m| cache_saved(&m.model, m.cache_read))
                            .sum::<f64>(),
                    });
                    if shape.models {
                        let models: Vec<Value> = t
                            .models
                            .iter()
                            .map(|m| {
                                json!({
                                    "model": m.model, "n": m.n, "tok_in": m.tok_in,
                                    "cache_read": m.cache_read, "cache_write": m.cache_write,
                                    "cache_write_1h": m.cache_write_1h,
                                    "cost_exact": m.unsplit_n == 0,
                                    "tok_out": m.tok_out,
                                    "cost_usd": usage_sums(m).cost(&m.model),
                                    "priced": price_of(&m.model).is_some(),
                                    "cache_saved_usd": cache_saved(&m.model, m.cache_read),
                                })
                            })
                            .collect();
                        row["models"] = Value::Array(models);
                    }
                    row
                })
                .collect();
            let mut out = envelope("totals", *window);
            out.insert("by".into(), json!(group_name(*by)));
            if let Some((p50, p95)) = overall {
                out.insert("ttft_p50".into(), json!(p50));
                out.insert("ttft_p95".into(), json!(p95));
            }
            out.insert("totals".into(), Value::Array(rows));
            Ok(Value::Object(out))
        }
        Query::Search {
            window,
            filter,
            page,
            facets,
        } => {
            let (found, counts) = if facets.is_empty() {
                (history.search(Filter::clone(filter), *page)?, Vec::new())
            } else {
                history.search_with_facets(Filter::clone(filter), *page, facets)?
            };
            let now = now_ms();
            let rows: Vec<Value> = found.rows.iter().map(|r| row_json(r, now)).collect();
            let mut out = envelope("search", *window);
            out.insert("total".into(), json!(found.total));
            out.insert("limit".into(), json!(page.limit));
            out.insert("offset".into(), json!(page.offset));
            out.insert("next".into(), json!(found.next.map(|c| c.to_string())));
            out.insert("rows".into(), Value::Array(rows));
            if !facets.is_empty() {
                let cut: Vec<&str> = counts
                    .iter()
                    .filter(|c| c.cut)
                    .map(|c| facet_name(c.facet))
                    .collect();
                out.insert("facets_cut".into(), json!(cut));
                out.insert("facets".into(), facets_json(counts));
            }
            Ok(Value::Object(out))
        }
        Query::Meta { retention } => Ok(meta_answer(*retention)),
    }
}

/// One failing provider, status and reason from a `lane|status|reason` total; the groups that
/// hold no error (a good answer, a client that left) have no row.
fn reason_row(total: &Total) -> Option<Value> {
    if total.err == 0 {
        return None;
    }
    let mut parts = total.key.splitn(3, '|');
    let lane = parts.next()?;
    let status: u64 = parts.next()?.parse().ok()?;
    let reason = parts.next().filter(|reason| !reason.is_empty());
    Some(json!({
        "lane": lane, "status": status, "reason": reason, "n": total.err,
        "first_ms": total.first_ms, "last_ms": total.last_ms,
        "models": total.models.iter().map(|m| m.model.as_str()).collect::<Vec<_>>(),
    }))
}

fn facet_name(facet: Facet) -> &'static str {
    match facet {
        Facet::Model => "model",
        Facet::Lane => "lane",
        Facet::Project => "project",
        Facet::Status => "status",
        Facet::Reason => "reason",
        Facet::Agent => "agent",
    }
}

fn facets_json(counts: Vec<FacetCounts>) -> Value {
    let named = counts.into_iter().map(|c| {
        let values: Vec<Value> = c
            .values
            .iter()
            .map(|(v, n)| json!({"v": v, "n": n}))
            .collect();
        (facet_name(c.facet).to_string(), Value::Array(values))
    });
    Value::Object(named.collect())
}

fn meta_answer(retention: Retention) -> Value {
    match retention {
        Retention::Days(days) => json!({ "view": "meta", "keep_days": days }),
        Retention::NotPruning(cause) => {
            json!({ "view": "meta", "keep_days": null, "not_pruning": cause })
        }
        Retention::ConfigFault => {
            json!({ "view": "meta", "keep_days": null, "config_fault": true })
        }
    }
}

fn group_name(by: GroupBy) -> &'static str {
    match by {
        GroupBy::Session => "session",
        GroupBy::Project => "project",
        GroupBy::Model => "model",
        GroupBy::Lane => "lane",
        GroupBy::Reason => "reason",
        GroupBy::Agent => "agent",
        GroupBy::Day => "day",
    }
}

fn row_json(row: &Row, now_ms: u64) -> Value {
    let note = tokens_note(row, now_ms).map(|n| json!({"code": n.code(), "text": n.text()}));
    json!({
        "at_ms": row.at_ms, "session": row.session, "project": row.project,
        "agent": row.agent, "model": row.model, "lane": row.lane, "status": row.status,
        "reason": row.reason, "ttft_ms": row.ttft_ms, "dur_ms": row.dur_ms,
        "tokens_in": row.tokens_in, "cache_read": row.cache_read,
        "cache_write": row.cache_write, "tokens_out": row.tokens_out,
        "usage_known": row.usage_known(),
        "tokens_note": note,
        "stop": row.stop, "upstream_id": row.upstream_id,
        "stream": row.stream, "router_us": row.router_us,
        "req_bytes": row.req_bytes, "resp_bytes": row.resp_bytes,
        "attempts": row.attempts, "conn": row.conn, "dial_ms": row.dial_ms,
        "capture": row.capture,
        "cache_write_1h": row.cache_write_1h,
        "cost_usd": row_cost(row),
        "cost_exact": !(row.cache_write.unwrap_or(0) > 0 && row.cache_write_1h.is_none()),
    })
}

/// The answer with no database: the same shape, no rows.
pub fn empty_answer(query: &Query) -> Value {
    let (view, window) = match query {
        Query::Buckets { window, .. } => ("buckets", *window),
        Query::Totals(window, ..) => ("totals", *window),
        Query::Search { window, .. } => ("search", *window),
        Query::Meta { retention } => return meta_answer(*retention),
    };
    let mut out = envelope(view, window);
    match query {
        Query::Buckets { window, .. } => {
            out.insert("width_ms".into(), json!(window.width_ms()));
            out.insert("buckets".into(), json!([]));
        }
        Query::Totals(_, by, _) => {
            out.insert("by".into(), json!(group_name(*by)));
            out.insert("totals".into(), json!([]));
        }
        Query::Search { page, facets, .. } => {
            if !facets.is_empty() {
                let none = facets
                    .iter()
                    .map(|f| (facet_name(*f).to_string(), json!([])));
                out.insert("facets_cut".into(), json!([]));
                out.insert("facets".into(), Value::Object(none.collect()));
            }
            out.insert("total".into(), json!(0));
            out.insert("limit".into(), json!(page.limit));
            out.insert("offset".into(), json!(page.offset));
            out.insert("next".into(), Value::Null);
            out.insert("rows".into(), json!([]));
        }
        Query::Meta { .. } => {}
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x102_a_search_row_carries_its_capture_id_as_a_number_or_null() {
        let captured = Row {
            capture: Some(1_763_400_000_123_456),
            ..Row::default()
        };
        assert_eq!(
            row_json(&captured, 0)["capture"],
            json!(1_763_400_000_123_456_u64)
        );
        assert!(row_json(&Row::default(), 0)["capture"].is_null());
    }

    #[test]
    fn x102_a_cache_only_row_reads_usage_known_with_no_note() {
        let cache_only = Row {
            cache_read: Some(40),
            ..Row::default()
        };
        let json = row_json(&cache_only, u64::MAX / 2);
        assert_eq!(json["usage_known"], true);
        assert!(json["tokens_note"].is_null());
    }

    #[test]
    fn s42_totals_by_model_or_lane_read_the_range_once() {
        // The overall first-token percentiles come with the totals; a second call reads the
        // whole range again.
        let second_pass = concat!("ttft_", "percentiles(");
        let calls = include_str!("history_view.rs").matches(second_pass).count();
        assert_eq!(calls, 0, "the totals answer reads the range a second time");
    }

    #[test]
    fn s45_a_sessions_list_past_the_value_cap_is_refused() {
        let ids = |n: usize| {
            (0..n)
                .map(|i| format!("s{i}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        let now = 1_800_000_000_000;
        let at_cap = format!(
            "view=totals&by=session&range=24h&sessions={}",
            ids(MAX_VALUES)
        );
        assert!(parse(&at_cap, now, Retention::Days(90)).is_ok());
        let past = format!(
            "view=totals&by=session&range=24h&sessions={}",
            ids(MAX_VALUES + 1)
        );
        assert_eq!(
            parse(&past, now, Retention::Days(90)).err(),
            Some(Refusal::Bad(format!(
                "sessions takes at most {MAX_VALUES} values"
            ))),
        );
        let with_one = format!(
            "view=totals&by=session&range=24h&session=x&sessions={}",
            ids(MAX_VALUES)
        );
        assert!(
            parse(&with_one, now, Retention::Days(90)).is_err(),
            "session and sessions count together"
        );
    }
}
