//! Scans of the request table that add rows into maps in memory: a long range in slices, a
//! thread and read connection each, a short one on the calling thread.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

use rusqlite::Row as SqlRow;
use rusqlite::types::ValueRef;

use crate::error::HistoryError;
use crate::history::{History, to_db};
use crate::query::opt_count;
use crate::row::Range;
use crate::zone::Zone;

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

/// The connections a long range is read on, a slice of the range each.
pub(crate) const LONG_SLICES: usize = 4;

/// A range this long or longer is read in slices; a shorter one on the calling thread.
const LONG_FROM_MS: u64 = 30 * 86_400_000;

/// A long range is read in slices only when it holds about this many rows or more. Fewer rows
/// take one connection under 60 ms on this Mac, and each slice holds its own page cache and its
/// own map of every key it meets, so slicing a small history costs memory for little time.
pub(crate) const SLICE_FROM_ROWS: u64 = 200_000;

/// The most scan threads the process runs at once: one long call's slices. A long call takes a
/// thread for each of its slices before it starts and waits while fewer are free, so
/// concurrent long calls queue instead of multiplying, and the dashboard's four reads at once
/// scan one after another. Two long calls side by side hold more than 100 MB at their peak
/// when ten 90-day calls arrive at once on a million rows.
const SCAN_THREADS: usize = LONG_SLICES;

/// The scan threads one process runs at once. The process builds one and hands a clone to
/// every handle it opens for reading, so all its long calls share the same `SCAN_THREADS`. It
/// holds a count, not data: a call that waits for it holds no other lock and no connection.
#[derive(Clone)]
pub struct ScanBudget(Arc<ThreadBudget>);

struct ThreadBudget {
    free: Mutex<usize>,
    freed: Condvar,
}

impl ScanBudget {
    /// A budget of `SCAN_THREADS` free threads.
    pub fn new() -> ScanBudget {
        ScanBudget(Arc::new(ThreadBudget {
            free: Mutex::new(SCAN_THREADS),
            freed: Condvar::new(),
        }))
    }

    /// Waits until `n` threads are free, then takes them. `n` is at most `SCAN_THREADS`.
    fn take(&self, n: usize) -> Threads<'_> {
        debug_assert!(
            n <= SCAN_THREADS,
            "{n} slices for {SCAN_THREADS} scan threads"
        );
        let n = n.min(SCAN_THREADS);
        let budget = &self.0;
        let mut free = budget.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free < n {
            free = budget
                .freed
                .wait(free)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *free -= n;
        Threads { budget, n }
    }
}

impl Default for ScanBudget {
    fn default() -> ScanBudget {
        ScanBudget::new()
    }
}

/// `n` scan threads taken from a budget; dropping it gives them back, on every path.
struct Threads<'b> {
    budget: &'b ThreadBudget,
    n: usize,
}

impl Drop for Threads<'_> {
    fn drop(&mut self) {
        let mut free = self
            .budget
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *free += self.n;
        self.budget.freed.notify_all();
    }
}

/// Cuts `lo..hi` into up to `parts` consecutive slices whose inner edges are `align_ms` bucket
/// starts of `zone`, so a bucket never straddles two slices. The first slice starts at
/// `range.from_ms` and the last ends at `range.to_ms`, so together they cover `range` exactly.
fn cut(range: Range, lo: u64, hi: u64, align_ms: u64, zone: &Zone, parts: u64) -> Vec<Range> {
    let step = hi.saturating_sub(lo) / parts.max(1);
    let mut edges = vec![range.from_ms];
    for i in 1..parts {
        let edge = zone.bucket_start(lo + i * step, align_ms);
        if edges.last().is_some_and(|last| edge > *last) && edge < range.to_ms {
            edges.push(edge);
        }
    }
    edges.push(range.to_ms);
    edges
        .windows(2)
        .map(|w| Range {
            from_ms: w[0],
            to_ms: w[1],
        })
        .collect()
}

impl History {
    /// This handle with every range read on its own connection, as one slice.
    #[cfg(test)]
    pub(crate) fn one_connection(mut self) -> History {
        self.slices = 1;
        self
    }

    /// This handle with a long range read in slices from `rows` rows on.
    #[cfg(test)]
    pub(crate) fn slicing_from(mut self, rows: u64) -> History {
        self.slice_from_rows = rows;
        self
    }

    /// The slices `sliced_in` reads `range` in. A range of 30 days or more over a file, holding
    /// about `SLICE_FROM_ROWS` rows or more, on a handle with a scan budget, is cut into
    /// `LONG_SLICES` parts of the rows' time span, on the `align_ms` bucket starts of `zone`;
    /// anything else is one slice.
    pub(crate) fn slices_of(
        &self,
        range: Range,
        align_ms: u64,
        zone: &Zone,
    ) -> Result<Vec<Range>, HistoryError> {
        let whole = vec![range];
        let long = range.to_ms.saturating_sub(range.from_ms) >= LONG_FROM_MS;
        if self.slices < 2 || self.budget.is_none() || !long || self.file().is_none() {
            return Ok(whole);
        }
        let Some((first, last)) = self.bounds()? else {
            return Ok(whole);
        };
        let lo = range.from_ms.max(first);
        let hi = range.to_ms.min(last.saturating_add(1));
        if lo >= hi || self.rows_about(lo, hi)? < self.slice_from_rows {
            return Ok(whole);
        }
        Ok(cut(range, lo, hi, align_ms, zone, self.slices as u64))
    }

    /// About how many rows `lo..hi` holds: the span of the row ids at its two ends, from two
    /// seeks of the time index. Rows come in time order, so the span counts them, plus any
    /// removed between; it only decides how a range is read, never what the answer is.
    fn rows_about(&self, lo: u64, hi: u64) -> Result<u64, HistoryError> {
        let (first, last): (Option<i64>, Option<i64>) = self.conn.query_row(
            "SELECT (SELECT id FROM requests INDEXED BY requests_at_ms
                     WHERE at_ms >= ?1 ORDER BY at_ms LIMIT 1),
                    (SELECT id FROM requests INDEXED BY requests_at_ms
                     WHERE at_ms < ?2 ORDER BY at_ms DESC LIMIT 1)",
            [to_db(lo), to_db(hi)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(first
            .zip(last)
            .map_or(0, |(first, last)| last.abs_diff(first).saturating_add(1)))
    }

    /// The path of this handle's file; `None` for a database with no file.
    fn file(&self) -> Option<&str> {
        self.conn.path().filter(|path| !path.is_empty())
    }

    /// Runs `work` over `range` and returns its results in slice order. A long range runs one
    /// slice per thread, each on its own read connection opened and closed by that thread; a
    /// short one runs whole on this handle's connection and this thread.
    pub(crate) fn sliced<T: Send>(
        &self,
        range: Range,
        align_ms: u64,
        work: impl Fn(&History, Range) -> Result<T, HistoryError> + Sync,
    ) -> Result<Vec<T>, HistoryError> {
        self.sliced_in(range, align_ms, &Zone::fixed(0), work)
    }

    /// `sliced`, with the slice edges on the `align_ms` bucket starts of `zone`.
    pub(crate) fn sliced_in<T: Send>(
        &self,
        range: Range,
        align_ms: u64,
        zone: &Zone,
        work: impl Fn(&History, Range) -> Result<T, HistoryError> + Sync,
    ) -> Result<Vec<T>, HistoryError> {
        let slices = self.slices_of(range, align_ms, zone)?;
        self.run_slices(slices, work)
    }

    /// Runs `work` over each of `slices`: one slice on this thread and connection, several on a
    /// thread and read connection each, joined before this returns, on success and on error.
    pub(crate) fn run_slices<T: Send>(
        &self,
        slices: Vec<Range>,
        work: impl Fn(&History, Range) -> Result<T, HistoryError> + Sync,
    ) -> Result<Vec<T>, HistoryError> {
        let (Some(path), Some(budget), [_, _, ..]) =
            (self.file(), self.budget.as_ref(), slices.as_slice())
        else {
            return slices.into_iter().map(|slice| work(self, slice)).collect();
        };
        let _threads = budget.take(slices.len());
        let work = &work;
        thread::scope(|scope| {
            let jobs: Vec<_> = slices
                .into_iter()
                .map(|slice| {
                    thread::Builder::new()
                        .name("history-scan".into())
                        .spawn_scoped(scope, move || {
                            let reader = History::open_read(Path::new(path), budget)?;
                            work(&reader, slice)
                        })
                })
                .collect();
            jobs.into_iter()
                .map(|job| match job {
                    Ok(job) => job.join().unwrap_or(Err(HistoryError::Worker)),
                    Err(err) => Err(HistoryError::Io(err)),
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use huddle_testkit::temp_home::TempHome;

    use crate::history::History;
    use crate::row::{Range, Row};
    use crate::scan::{LONG_SLICES, SCAN_THREADS, ScanBudget, push_digits};
    use crate::zone::Zone;

    const DAY: u64 = 86_400_000;

    /// A database at `path` with one row an hour over the 90 days before `now`.
    fn hourly(path: &std::path::Path, now: u64) {
        let mut history = History::open(path).expect("open");
        let rows: Vec<Row> = (0..90 * 24)
            .map(|h| Row {
                at_ms: now - 90 * DAY + h * 3_600_000,
                model: "m".into(),
                lane: "zai".into(),
                status: 200,
                ..Row::default()
            })
            .collect();
        history.insert(&rows).expect("insert");
    }

    /// The threads `sliced_in` ran its slices on, for a range of `days` ending at `now`.
    fn threads_for(history: &History, now: u64, days: u64) -> Vec<thread::ThreadId> {
        let seen = Mutex::new(Vec::new());
        let range = Range {
            from_ms: now - days * DAY,
            to_ms: now + 1,
        };
        history
            .sliced_in(range, DAY, &Zone::fixed(0), |_, slice| {
                seen.lock().expect("lock").push(thread::current().id());
                Ok(slice)
            })
            .expect("sliced");
        seen.into_inner().expect("lock")
    }

    #[test]
    fn p13_a_ninety_day_call_reads_on_four_connections_and_a_seven_day_call_on_one() {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        let now = 1_800_000_000_000;
        hourly(&path, now);
        let history = History::open_read(&path, &ScanBudget::new())
            .expect("open read")
            .slicing_from(1);
        let long = threads_for(&history, now, 90);
        let distinct: HashSet<_> = long.iter().collect();
        assert_eq!(long.len(), 4, "90 days ran {} slices", long.len());
        assert_eq!(distinct.len(), 4, "90 days ran on {distinct:?}");
        assert!(!distinct.contains(&thread::current().id()));
        let short = threads_for(&history, now, 7);
        assert_eq!(
            short,
            vec![thread::current().id()],
            "7 days left this thread"
        );
        let edge = threads_for(&history, now, 29);
        assert_eq!(
            edge,
            vec![thread::current().id()],
            "29 days left this thread"
        );
    }

    #[test]
    fn p13_a_long_range_over_few_rows_reads_on_one_connection() {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        let now = 1_800_000_000_000;
        hourly(&path, now);
        let history = History::open_read(&path, &ScanBudget::new()).expect("open read");
        assert_eq!(threads_for(&history, now, 90), vec![thread::current().id()]);
        let rows = 90 * 24;
        let at_the_line = History::open_read(&path, &ScanBudget::new())
            .expect("open read")
            .slicing_from(rows);
        assert_eq!(threads_for(&at_the_line, now, 90).len(), LONG_SLICES);
        let above = History::open_read(&path, &ScanBudget::new())
            .expect("open read")
            .slicing_from(rows + 1);
        assert_eq!(threads_for(&above, now, 90), vec![thread::current().id()]);
    }

    #[test]
    fn p13_concurrent_long_calls_queue_for_scan_threads() {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        let now = 1_800_000_000_000;
        hourly(&path, now);
        let live = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        let range = Range {
            from_ms: now - 90 * DAY,
            to_ms: now + 1,
        };
        let budget = ScanBudget::new();
        thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let history = History::open_read(&path, &budget)
                        .expect("open read")
                        .slicing_from(1);
                    let parts = history
                        .sliced_in(range, DAY, &Zone::fixed(0), |_, slice| {
                            let now_live = live.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(now_live, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(30));
                            live.fetch_sub(1, Ordering::SeqCst);
                            Ok(slice)
                        })
                        .expect("sliced");
                    assert_eq!(parts.len(), LONG_SLICES);
                });
            }
        });
        let most = most.into_inner();
        assert!(most <= SCAN_THREADS, "{most} scan threads ran at once");
        assert!(
            most >= LONG_SLICES,
            "no call ran its slices side by side: {most}"
        );
    }

    #[test]
    fn p14_two_readers_on_two_budgets_share_no_scan_threads() {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        let now = 1_800_000_000_000;
        hourly(&path, now);
        let (first, second) = (ScanBudget::new(), ScanBudget::new());
        let open = |budget: ScanBudget| {
            History::open_read(&path, &budget)
                .expect("open read")
                .slicing_from(1)
        };
        let range = Range {
            from_ms: now - 90 * DAY,
            to_ms: now + 1,
        };
        let (started, all_started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        thread::scope(|scope| {
            scope.spawn(|| {
                open(first)
                    .sliced_in(range, DAY, &Zone::fixed(0), |_, slice| {
                        let _ = started.send(());
                        let _ = released.lock().expect("lock").recv();
                        Ok(slice)
                    })
                    .expect("sliced")
            });
            for _ in 0..LONG_SLICES {
                all_started
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the holder took every scan thread of its budget");
            }
            let (done, finished) = mpsc::channel();
            scope.spawn(move || {
                let parts =
                    open(second).sliced_in(range, DAY, &Zone::fixed(0), |_, slice| Ok(slice));
                let _ = done.send(parts.map(|parts| parts.len()));
            });
            let ran = finished.recv_timeout(Duration::from_secs(5));
            for _ in 0..LONG_SLICES {
                let _ = release.send(());
            }
            assert!(
                matches!(ran, Ok(Ok(LONG_SLICES))),
                "a reader on its own budget waited for another budget's threads: {ran:?}"
            );
        });
    }

    #[test]
    fn p14_a_file_at_an_older_schema_is_brought_up_to_date_and_read_in_slices() {
        let home = TempHome::new();
        let path = home.root().join("scratch/history/huddle.db");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let now: u64 = 1_800_000_000_000;
        let older: i64 = 1;
        {
            let raw = rusqlite::Connection::open(&path).expect("raw");
            for step in &crate::schema::STEPS[..usize::try_from(older).expect("steps")] {
                raw.execute_batch(step).expect("step");
            }
            raw.pragma_update(None, "user_version", older)
                .expect("version");
            let mut insert = raw
                .prepare(
                    "INSERT INTO requests (at_ms, model, lane, status, dur_ms, tokens_in, \
                     tokens_out) VALUES (?1, 'glm-5.3', 'zai', 200, 1, 10, 2)",
                )
                .expect("prepare");
            for h in 0..90 * 24 {
                let at = i64::try_from(now - 90 * DAY + h * 3_600_000).expect("at");
                insert.execute([at]).expect("insert");
            }
        }
        let history = History::open_scanning(&path, &ScanBudget::new())
            .expect("open an older file")
            .slicing_from(1);
        let month = Range {
            from_ms: now - 30 * DAY,
            to_ms: now + 1,
        };
        let totals = history.totals(month, crate::GroupBy::Lane).expect("totals");
        let zai = totals.iter().find(|t| t.key == "zai").expect("zai");
        assert_eq!(
            (zai.n, zai.tok_in, zai.tok_out),
            (30 * 24, 300 * 24, 60 * 24)
        );
        let threads: HashSet<_> = threads_for(&history, now, 90).into_iter().collect();
        assert_eq!(threads.len(), LONG_SLICES, "90 days read on {threads:?}");
        let raw = rusqlite::Connection::open(&path).expect("raw");
        let version: i64 = raw
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, crate::schema::VERSION);
    }

    #[test]
    fn x257_digits_match_the_decimal_text_of_every_integer() {
        for n in [0, 7, -7, 10, 200, 429, -86_400_000, i64::MAX, i64::MIN] {
            let mut out = b"key|".to_vec();
            push_digits(n, &mut out);
            assert_eq!(out, format!("key|{n}").into_bytes(), "{n}");
        }
    }

    #[test]
    fn s43_slice_edges_are_bucket_starts_of_the_zone() {
        // Berlin: +60 until 2026-03-29 01:00 UTC, then +120.
        let spring = 1_774_746_000_000;
        let zone = Zone::changes(&[(0, 60), (spring, 120)]).expect("zone");
        let range = Range {
            from_ms: spring - 45 * DAY,
            to_ms: spring + 45 * DAY,
        };
        let slices = super::cut(range, range.from_ms, range.to_ms, DAY, &zone, 4);
        assert_eq!(slices.len(), 4);
        for slice in &slices[1..] {
            assert_eq!(
                zone.bucket_start(slice.from_ms, DAY),
                slice.from_ms,
                "{slice:?}"
            );
        }
        assert_eq!(slices[0].from_ms, range.from_ms);
        assert_eq!(slices[3].to_ms, range.to_ms);
    }
}
