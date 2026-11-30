//! Scans of the request table that add rows into maps in memory on the calling thread.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use rusqlite::Row as SqlRow;
use rusqlite::types::ValueRef;

use crate::error::HistoryError;
use crate::history::History;
use crate::query::opt_count;
use crate::row::Range;

/// A grouped column as its text, whatever SQLite holds in it: TEXT and the bytes of a BLOB
/// with `U+FFFD` where they are not UTF-8, an integer as its digits, a real in its shortest
/// decimal form with a `.0` on a whole value, NULL as the empty text. The text columns of
/// the schema keep a number as text, so integer and real arms matter for a column another
/// tool declared without that affinity.
pub(crate) fn value_text<'r>(value: ValueRef<'r>) -> Cow<'r, str> {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes),
        ValueRef::Integer(n) => Cow::Owned(n.to_string()),
        ValueRef::Real(x) => Cow::Owned(format!("{x:?}")),
        ValueRef::Null => Cow::Borrowed(""),
    }
}

/// Column `i` of `r` as `value_text` reads it.
pub(crate) fn text_at<'r>(r: &'r SqlRow<'_>, i: usize) -> rusqlite::Result<Cow<'r, str>> {
    Ok(value_text(r.get_ref(i)?))
}

/// Appends column `i` to `out` as the bytes of `value_text`, before its lossy UTF-8 step: TEXT
/// and BLOB bytes as stored, an integer's digits, a real in `value_text`'s form, nothing for
/// NULL. A scan keys its rows by these bytes and reads each distinct key as text once, so no
/// row's text is checked on its own; the lossy step of a joined key equals the join of each
/// part's, since the separators are ASCII.
pub(crate) fn push_bytes(r: &SqlRow<'_>, i: usize, out: &mut Vec<u8>) -> rusqlite::Result<()> {
    match r.get_ref(i)? {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => out.extend_from_slice(bytes),
        ValueRef::Integer(n) => push_digits(n, out),
        other => out.extend_from_slice(value_text(other).as_bytes()),
    }
    Ok(())
}

/// Appends the decimal digits of `n`, with a leading `-` when it is negative.
pub(crate) fn push_digits(n: i64, out: &mut Vec<u8>) {
    if n < 0 {
        out.push(b'-');
    }
    let start = out.len();
    let mut rest = n.unsigned_abs();
    loop {
        out.push(b'0' + (rest % 10) as u8);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if let Some(digits) = out.get_mut(start..) {
        digits.reverse();
    }
}

/// A hasher for the names a scan looks up once per row, eight bytes per step. The names come
/// from this machine's own history file, so the scan needs speed, not the flood resistance of
/// the default SipHash, which takes a few percent of a 90-day totals call.
#[derive(Default)]
struct NameHasher(u64);

impl NameHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
        }
        if !rest.is_empty() {
            let mut eight = [0u8; 8];
            if let Some(front) = eight.get_mut(..rest.len()) {
                front.copy_from_slice(rest);
            }
            self.add(u64::from_le_bytes(eight));
        }
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        // The table picks a bucket from the low bits; the multiply leaves its best bits high.
        self.0.rotate_left(26)
    }
}

type NameMap<K> = HashMap<K, usize, BuildHasherDefault<NameHasher>>;

/// Numbers each distinct byte string once, in first-seen order.
#[derive(Default)]
pub(crate) struct BytesInterner {
    ids: NameMap<Vec<u8>>,
    pub(crate) names: Vec<Vec<u8>>,
}

impl BytesInterner {
    pub(crate) fn id(&mut self, name: &[u8]) -> usize {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.names.len();
        self.ids.insert(name.to_vec(), id);
        self.names.push(name.to_vec());
        id
    }

    /// Each name as `value_text` reads it, by id.
    pub(crate) fn texts(&self) -> Vec<String> {
        self.names
            .iter()
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect()
    }
}

/// Numbers each distinct name once, in first-seen order.
#[derive(Default)]
pub(crate) struct Interner {
    ids: NameMap<String>,
    pub(crate) names: Vec<String>,
}

impl Interner {
    pub(crate) fn id(&mut self, name: &str) -> usize {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.names.len();
        self.ids.insert(name.to_owned(), id);
        self.names.push(name.to_owned());
        id
    }
}

/// Running sums of one key and model.
pub(crate) struct Sums {
    pub(crate) n: u64,
    pub(crate) err: u64,
    pub(crate) tok_in: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_write: u64,
    /// The one-hour part of `cache_write`, over the rows that recorded the split.
    pub(crate) cache_write_1h: u64,
    pub(crate) tok_out: u64,
    /// Rows with cache writes and no recorded split: their writes count at the five-minute rate.
    pub(crate) unsplit_n: u64,
    /// Rows whose tokens are still unknown: their columns hold no counts for the sums.
    pub(crate) n_unknown: u64,
    pub(crate) first_ms: u64,
    pub(crate) last_ms: u64,
}

impl Default for Sums {
    fn default() -> Sums {
        Sums {
            n: 0,
            err: 0,
            tok_in: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: 0,
            tok_out: 0,
            unsplit_n: 0,
            n_unknown: 0,
            first_ms: u64::MAX,
            last_ms: 0,
        }
    }
}

impl Sums {
    /// Adds a row at `at` whose four token columns, from `first` on, are tokens_in, cache_read,
    /// cache_write and tokens_out. A row with no token counts joins the sums as zeros and
    /// counts in `n_unknown`, so a reader can tell an empty group from an unknown one. Column
    /// `one_hour_at` holds the row's cache_write_1h.
    pub(crate) fn add(
        &mut self,
        at: u64,
        err: bool,
        r: &SqlRow<'_>,
        first: usize,
        one_hour_at: usize,
    ) -> rusqlite::Result<()> {
        self.n += 1;
        self.err += u64::from(err);
        let tok_in = opt_count(r, first)?;
        self.tok_in += tok_in.unwrap_or(0);
        self.cache_read += opt_count(r, first + 1)?.unwrap_or(0);
        let cache_write = opt_count(r, first + 2)?.unwrap_or(0);
        let one_hour = opt_count(r, one_hour_at)?;
        self.cache_write += cache_write;
        // A split larger than the writes it divides is a bad row: it counts at most all of them.
        self.cache_write_1h += one_hour.unwrap_or(0).min(cache_write);
        self.unsplit_n += u64::from(cache_write > 0 && one_hour.is_none());
        self.tok_out += opt_count(r, first + 3)?.unwrap_or(0);
        self.n_unknown += u64::from(tok_in.is_none());
        self.first_ms = self.first_ms.min(at);
        self.last_ms = self.last_ms.max(at);
        Ok(())
    }
}

impl Sums {
    /// Adds the sums of another slice.
    pub(crate) fn merge(&mut self, other: &Sums) {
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
    }
}

impl History {
    /// Runs `work` over `range` on this handle's one read connection and returns its result as
    /// the single slice. No thread and no connection is created: a call's memory is its own
    /// maps and one connection's page cache. The grid arguments are the callers' bucket
    /// alignment, which one whole scan has no use for.
    pub(crate) fn sliced<T>(
        &self,
        range: Range,
        align_ms: u64,
        work: impl Fn(&History, Range) -> Result<T, HistoryError>,
    ) -> Result<Vec<T>, HistoryError> {
        self.sliced_in(range, align_ms, 0, work)
    }

    /// `sliced`, with the bucket grid shifted by `offset_ms`.
    pub(crate) fn sliced_in<T>(
        &self,
        range: Range,
        _align_ms: u64,
        _offset_ms: i64,
        work: impl Fn(&History, Range) -> Result<T, HistoryError>,
    ) -> Result<Vec<T>, HistoryError> {
        work(self, range).map(|one| vec![one])
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::thread;

    use huddle_testkit::temp_home::TempHome;

    use crate::history::History;
    use crate::row::Range;
    use crate::scan::push_digits;

    const DAY: u64 = 86_400_000;

    #[test]
    fn l26_a_history_call_spawns_no_threads() {
        let home = TempHome::new();
        let history = History::open(&home.root().join("scratch/history/huddle.db")).expect("open");
        let seen = Mutex::new(Vec::new());
        let range = Range {
            from_ms: 0,
            to_ms: 90 * DAY,
        };
        let parts = history
            .sliced_in(range, DAY, 0, |_, slice| {
                seen.lock().expect("lock").push(thread::current().id());
                Ok(slice)
            })
            .expect("sliced");
        let seen = seen.into_inner().expect("lock");
        assert!(!parts.is_empty());
        assert!(
            seen.iter().all(|id| *id == thread::current().id()),
            "a slice ran on another thread: {seen:?}"
        );
    }

    #[test]
    fn x257_digits_match_the_decimal_text_of_every_integer() {
        for n in [0, 7, -7, 10, 200, 429, -86_400_000, i64::MAX, i64::MIN] {
            let mut out = b"key|".to_vec();
            push_digits(n, &mut out);
            assert_eq!(out, format!("key|{n}").into_bytes(), "{n}");
        }
    }
}
