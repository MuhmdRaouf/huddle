//! Keeping `huddle.db` current: pruning old rows by `[history] keep_days` and filling rows whose
//! usage the router could not read from the session logs.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use huddle_history::{Credit, History, HistoryError, ScanBudget, UnknownCounts};
use huddle_sessions::UsageReader;

/// Rows are kept this many days when `config.toml` does not say.
pub const DEFAULT_KEEP_DAYS: u64 = 90;

/// How far back a wide fill looks up rows with unknown usage in the session logs.
pub const WIDE_FILL_WINDOW_MS: u64 = 30 * 86_400_000;

/// How often a wide fill runs. The fills between it look one day back, so a wide fill is what
/// re-reads the logs that named a missing id and re-asks ids past their give-up time.
pub const WIDE_FILL_EVERY_MS: u64 = 6 * 3_600_000;

/// How far back the fills between wide fills look. A log changes right after its request, so a
/// day is enough, and rows no log will ever credit (other providers') stay cheap to skip.
pub const FILL_WINDOW_MS: u64 = 86_400_000;

/// How long a fill keeps asking the logs for one id. A row no log credits (another provider's,
/// a request the client dropped) is left alone after this.
pub const GIVE_UP_MS: u64 = huddle_history::CREDIT_WAIT_MS;

/// Which window the next fill uses, and whether it starts from a fresh [`FillState`].
pub struct FillPlan {
    pub window_ms: u64,
    pub wide: bool,
}

/// Wide when no wide fill has run yet or the last one is `WIDE_FILL_EVERY_MS` old; the wide
/// fill reads the `WIDE_FILL_WINDOW_MS` window, the rest read one day back.
pub fn plan_fill(last_wide_ms: Option<u64>, now_ms: u64) -> FillPlan {
    let wide = match last_wide_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= WIDE_FILL_EVERY_MS,
    };
    FillPlan {
        window_ms: if wide {
            WIDE_FILL_WINDOW_MS
        } else {
            FILL_WINDOW_MS
        },
        wide,
    }
}

/// What a fill thread carries from one tick to the next: how far each log was read, and when
/// each id was first asked for. A restart starts it empty; a wide fill keeps the logs' places
/// and forgets the asks.
#[derive(Default)]
pub struct FillState {
    reader: UsageReader,
    first_asked: HashMap<String, u64>,
    /// Set by `widen`: the next fill re-reads, from their start, only the logs that named an id
    /// it asks for.
    rewind: bool,
}

impl FillState {
    /// Readies the state for a wide fill: every missing id is asked for again, and the logs that
    /// named one are read again from their start. Logs that named none keep their place.
    pub fn widen(&mut self) {
        self.first_asked.clear();
        self.rewind = true;
    }

    /// Bytes read from session logs so far.
    pub fn bytes_read(&self) -> u64 {
        self.reader.bytes_read()
    }

    /// The ids still worth asking for at `now_ms`: each is recorded on first sight and left out
    /// once `GIVE_UP_MS` has passed. An id no longer missing is forgotten.
    fn askable(&mut self, missing: Vec<String>, now_ms: u64) -> Vec<String> {
        let current: HashSet<&str> = missing.iter().map(String::as_str).collect();
        self.first_asked
            .retain(|id, _| current.contains(id.as_str()));
        let mut askable = Vec::new();
        for id in &missing {
            let first = *self.first_asked.entry(id.clone()).or_insert(now_ms);
            if now_ms.saturating_sub(first) < GIVE_UP_MS {
                askable.push(id.clone());
            }
        }
        askable
    }
}

/// `[history] keep_days` of the config file, for the dashboard; the default when the file, the
/// table or the key is missing, the key is not a positive whole number, or the file does not
/// parse. A prune reads it through [`prune`], which skips on the last two.
pub fn keep_days(config_path: &Path) -> u64 {
    std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| keep_days_in(&table).ok())
        .unwrap_or(DEFAULT_KEEP_DAYS)
}

/// Why a prune deleted nothing: the config cannot say how long rows are kept, and guessing the
/// default would delete rows the user meant to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneSkip {
    /// `config.toml` is there but cannot be read or does not parse.
    ConfigUnreadable,
    /// `history` is there but is not a table (`history = 5`, `[[history]]`).
    HistoryInvalid,
    /// `[history] keep_days` is there but is not a positive whole number.
    KeepDaysInvalid,
}

impl PruneSkip {
    /// The one log line a skipped prune writes. It names the file or the key, never their text.
    pub fn log_line(self) -> &'static str {
        match self {
            PruneSkip::ConfigUnreadable => {
                "huddle-router: history prune skipped: config.toml cannot be read or does not parse"
            }
            PruneSkip::HistoryInvalid => {
                "huddle-router: history prune skipped: [history] in config.toml is not a table"
            }
            PruneSkip::KeepDaysInvalid => {
                "huddle-router: history prune skipped: [history] keep_days in config.toml is not a positive whole number"
            }
        }
    }
}

/// What one prune did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruneOutcome {
    /// This many rows past the keep time went.
    Pruned(usize),
    Skipped(PruneSkip),
}

/// The keep time a prune may use: the default when the file, `[history]` or the key is missing;
/// a skip when the file cannot be read or does not parse, `history` is not a table, or the key
/// is not a positive whole number.
fn prune_keep_days(config_path: &Path) -> Result<u64, PruneSkip> {
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DEFAULT_KEEP_DAYS);
        }
        Err(_) => return Err(PruneSkip::ConfigUnreadable),
    };
    let table = text
        .parse::<toml::Table>()
        .map_err(|_| PruneSkip::ConfigUnreadable)?;
    keep_days_in(&table)
}

/// `[history] keep_days` of a parsed config: the default when `history` is absent or is a table
/// without `keep_days`; a skip when `history` is there but is not a table, or `keep_days` is there
/// but is not a positive whole number.
fn keep_days_in(table: &toml::Table) -> Result<u64, PruneSkip> {
    let Some(history) = table.get("history") else {
        return Ok(DEFAULT_KEEP_DAYS);
    };
    let history = history.as_table().ok_or(PruneSkip::HistoryInvalid)?;
    let Some(value) = history.get("keep_days") else {
        return Ok(DEFAULT_KEEP_DAYS);
    };
    value
        .as_integer()
        .and_then(|days| u64::try_from(days).ok())
        .filter(|days| *days > 0)
        .ok_or(PruneSkip::KeepDaysInvalid)
}

/// Deletes the rows older than the configured keep time, until `stopping` says the daemon is
/// stopping (asked between steps), or skips when the config cannot say what that time is.
pub fn prune(
    db_path: &Path,
    config_path: &Path,
    now_ms: u64,
    stopping: impl Fn() -> bool,
) -> Result<PruneOutcome, HistoryError> {
    match prune_keep_days(config_path) {
        Ok(days) => History::open(db_path)?
            .prune(days, now_ms, &mut || !stopping())
            .map(PruneOutcome::Pruned),
        Err(skip) => Ok(PruneOutcome::Skipped(skip)),
    }
}

/// Fills the rows of the last `window_ms` whose usage is unknown from the session logs under
/// `claude_dir`, and marks error answers as having no tokens. Returns how many rows changed.
pub fn fill_missing(
    history: &mut History,
    state: &mut FillState,
    claude_dir: &Path,
    now_ms: u64,
    window_ms: u64,
) -> Result<usize, HistoryError> {
    let since = now_ms.saturating_sub(window_ms);
    // No fill reads a log older than the wide window again; its place would only cost memory.
    state
        .reader
        .forget_before(now_ms.saturating_sub(WIDE_FILL_WINDOW_MS));
    let settled = history.settle_failed(since)?;
    let ids = state.askable(history.missing_usage(since)?, now_ms);
    if std::mem::take(&mut state.rewind) {
        state.reader.rewind(&ids);
    }
    let credits: Vec<Credit> = state
        .reader
        .read(claude_dir, &ids, since)
        .into_iter()
        .map(|found| Credit {
            agent: Some(format!("{}:{}", found.session, found.agent_id)),
            project: found.project,
            usage: (
                found.usage.input + found.usage.cache_read + found.usage.cache_write,
                found.usage.cache_read,
                found.usage.cache_write,
                found.usage.output,
            ),
            stop: found.stop,
            upstream_id: found.request_id,
        })
        .collect();
    if credits.is_empty() {
        return Ok(settled);
    }
    Ok(settled + history.fill(&credits)?)
}

/// One fill of an existing database: none when there is no database (a fill never creates one).
/// Runs off the request path, on its own write connection.
pub fn fill(
    db_path: &Path,
    claude_dir: &Path,
    now_ms: u64,
    window_ms: u64,
) -> Result<usize, HistoryError> {
    fill_with(
        &mut FillState::default(),
        db_path,
        claude_dir,
        now_ms,
        window_ms,
    )
}

/// `fill` that keeps its read positions and asked ids in `state` between ticks.
pub fn fill_with(
    state: &mut FillState,
    db_path: &Path,
    claude_dir: &Path,
    now_ms: u64,
    window_ms: u64,
) -> Result<usize, HistoryError> {
    let mut history = match History::open_existing(db_path) {
        Ok(history) => history,
        Err(_) if !db_path.exists() => return Ok(0),
        Err(error) => return Err(error),
    };
    fill_missing(&mut history, state, claude_dir, now_ms, window_ms)
}

/// What a wide fill did: the rows it changed and the rows of its window still without tokens.
#[derive(Debug, Default)]
pub struct FillReport {
    pub credited: usize,
    pub unknown: UnknownCounts,
}

impl FillReport {
    /// The router log line for this report: counts only, no id, path or session name.
    pub fn log_line(&self) -> String {
        format!(
            "huddle-router: history fill: credited {}, still without tokens: with id {} (older than a day {}), without id {}",
            self.credited,
            self.unknown.with_id,
            self.unknown.older_than_day,
            self.unknown.without_id,
        )
    }
}

/// `fill_with` that also counts the rows of the window that stay without tokens. Only the
/// wide fill asks for it; the 60 s fills stay on `fill_with`.
pub fn fill_report(
    state: &mut FillState,
    db_path: &Path,
    claude_dir: &Path,
    now_ms: u64,
    window_ms: u64,
) -> Result<FillReport, HistoryError> {
    let mut history = match History::open_existing(db_path) {
        Ok(history) => history,
        Err(_) if !db_path.exists() => return Ok(FillReport::default()),
        Err(error) => return Err(error),
    };
    let credited = fill_missing(&mut history, state, claude_dir, now_ms, window_ms)?;
    let unknown = history.unknown_usage_counts(now_ms, window_ms)?;
    Ok(FillReport { credited, unknown })
}

/// Opens an existing database for a history request, read-only. None when there is no database
/// (a read never creates one) or it cannot be opened. A request reads what the rows hold and
/// never scans the session logs: the background fill credits usage. A long range takes its scan
/// threads from `scan`.
pub fn open_for_read(db_path: &Path, scan: &ScanBudget) -> Option<History> {
    if !db_path.exists() {
        return None;
    }
    History::open_read(db_path, scan).ok()
}

/// Runs fills on a thread of their own, one at a time. A caller never waits for a fill, so the
/// serve loop keeps answering stop, handover and reload while one reads 30 days of logs; the
/// thread is not joined, so ending the process does not wait for it either.
#[derive(Clone, Default)]
pub struct FillGate {
    running: Arc<AtomicBool>,
    state: Arc<Mutex<FillState>>,
}

impl FillGate {
    /// Starts `work` on its own thread, with the state every fill shares. False, with nothing
    /// started, while a fill still runs.
    pub fn start(&self, work: impl FnOnce(&mut FillState) + Send + 'static) -> bool {
        if self.running.swap(true, Ordering::AcqRel) {
            return false;
        }
        let running = Arc::clone(&self.running);
        let state = Arc::clone(&self.state);
        let started = thread::Builder::new()
            .name("huddle-history-fill".into())
            .spawn(move || {
                let _release = Release(running);
                work(&mut state.lock().unwrap_or_else(PoisonError::into_inner));
            });
        if started.is_err() {
            self.running.store(false, Ordering::Release);
        }
        started.is_ok()
    }
}

/// Clears the running flag when the fill ends, also by a panic.
struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_history::{Filter, Page, Range, Row};
    use huddle_testkit::temp_home::TempHome;
    use std::time::Instant;

    const NOW: u64 = 1_800_000_000_000;
    const DAY: u64 = 86_400_000;

    fn row(at_ms: u64, upstream: Option<&str>) -> Row {
        Row {
            at_ms,
            model: "claude-opus-5-5".into(),
            lane: "anthropic".into(),
            status: 200,
            dur_ms: 10,
            upstream_id: upstream.map(str::to_string),
            ..Row::default()
        }
    }

    fn everything() -> Filter {
        Filter::new(Range {
            from_ms: 0,
            to_ms: NOW + DAY,
        })
    }

    fn rows_of(history: &History) -> Vec<Row> {
        history
            .search(
                everything(),
                Page {
                    limit: 100,
                    offset: 0,
                },
            )
            .expect("search")
            .rows
    }

    #[test]
    fn t5_keep_days_reads_config_toml_and_falls_back_to_90() {
        let home = TempHome::new();
        let path = home.root().join("config.toml");
        assert_eq!(keep_days(&path), 90);
        std::fs::write(&path, "[history]\nkeep_days = 7\n").expect("write");
        assert_eq!(keep_days(&path), 7);
        std::fs::write(&path, "[history]\nkeep_days = \"x\"\n").expect("write");
        assert_eq!(keep_days(&path), 90);
        std::fs::write(&path, "not toml [").expect("write");
        assert_eq!(keep_days(&path), 90);
    }

    #[test]
    fn t5_prune_runs_with_keep_days_from_config_toml() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let config = home.root().join("config.toml");
        std::fs::write(&config, "[history]\nkeep_days = 7\n").expect("write");
        let mut history = History::open(&db).expect("open");
        history
            .insert(&[row(NOW - 8 * DAY, None), row(NOW - 6 * DAY, None)])
            .expect("insert");

        assert_eq!(
            prune(&db, &config, NOW, || false).expect("prune"),
            PruneOutcome::Pruned(1)
        );

        assert_eq!(rows_of(&history).len(), 1);
    }

    #[test]
    fn s78_a_keep_days_that_is_not_a_positive_whole_number_skips_the_prune() {
        for value in ["\"365\"", "365.0", "0", "-5"] {
            let home = TempHome::new();
            let db = home.root().join("huddle.db");
            let config = home.root().join("config.toml");
            std::fs::write(&config, format!("[history]\nkeep_days = {value}\n")).expect("write");
            let mut history = History::open(&db).expect("open");
            history
                .insert(&[row(NOW - 100 * DAY, None), row(NOW - 6 * DAY, None)])
                .expect("insert");

            assert_eq!(
                prune(&db, &config, NOW, || false).expect("prune"),
                PruneOutcome::Skipped(PruneSkip::KeepDaysInvalid),
                "{value}"
            );

            assert_eq!(rows_of(&history).len(), 2, "keep_days = {value} pruned");
        }
    }

    /// What one prune does to a 100-day row and a 6-day row under `config`, and how many rows
    /// are left.
    fn prune_under(config: &str) -> (PruneOutcome, usize) {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let path = home.root().join("config.toml");
        std::fs::write(&path, config).expect("write");
        let mut history = History::open(&db).expect("open");
        history
            .insert(&[row(NOW - 100 * DAY, None), row(NOW - 6 * DAY, None)])
            .expect("insert");
        let outcome = prune(&db, &path, NOW, || false).expect("prune");
        (outcome, rows_of(&history).len())
    }

    #[test]
    fn s78_a_history_that_is_not_a_table_skips_the_prune() {
        for config in [
            "history = 5\n",
            "history = \"365\"\n",
            "[[history]]\nkeep_days = 365\n",
        ] {
            let (outcome, left) = prune_under(config);
            assert_eq!(
                outcome,
                PruneOutcome::Skipped(PruneSkip::HistoryInvalid),
                "{config}"
            );
            assert_eq!(left, 2, "{config} pruned");
        }
        assert_eq!(prune_under("history = {}\n"), (PruneOutcome::Pruned(1), 1));
    }

    #[test]
    fn s16_a_config_that_does_not_parse_skips_the_prune() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let config = home.root().join("config.toml");
        std::fs::write(
            &config,
            "[history]\nkeep_days = 365\n[capture]\nenabled = true\nenabled = false\n",
        )
        .expect("write");
        let mut history = History::open(&db).expect("open");
        history
            .insert(&[row(NOW - 100 * DAY, None), row(NOW - 6 * DAY, None)])
            .expect("insert");

        assert_eq!(
            prune(&db, &config, NOW, || false).expect("prune"),
            PruneOutcome::Skipped(PruneSkip::ConfigUnreadable)
        );

        assert_eq!(rows_of(&history).len(), 2);
    }

    #[test]
    fn t5_fill_missing_fills_a_row_from_a_fixture_log() {
        let home = TempHome::new();
        let log = home.root().join("projects/-w-huddle/s1.jsonl");
        std::fs::create_dir_all(log.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &log,
            "{\"type\":\"assistant\",\"requestId\":\"req_1\",\"cwd\":\"/w/huddle\",\"message\":{\"model\":\"m\",\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":7,\"cache_creation_input_tokens\":3,\"output_tokens\":11}}}\n",
        )
        .expect("write log");
        std::fs::File::options()
            .write(true)
            .open(&log)
            .and_then(|file| {
                file.set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_millis(NOW - 3_600_000),
                )
            })
            .expect("set mtime");
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        history
            .insert(&[row(NOW - DAY, Some("req_1")), row(NOW - DAY, Some("req_2"))])
            .expect("insert");

        let changed = fill_missing(
            &mut history,
            &mut FillState::default(),
            home.root(),
            NOW,
            FILL_WINDOW_MS,
        )
        .expect("fill");

        assert_eq!(changed, 1);
        let rows = rows_of(&history);
        let filled = rows
            .iter()
            .find(|r| r.upstream_id.as_deref() == Some("req_1"))
            .expect("filled row");
        assert_eq!(filled.tokens_out, Some(11));
        assert_eq!(filled.tokens_in, Some(15));
        assert_eq!(filled.project.as_deref(), Some("huddle"));
        assert_eq!(filled.agent.as_deref(), Some("s1:main"));
        assert_eq!(filled.stop.as_deref(), Some("end_turn"));
        let other = rows
            .iter()
            .find(|r| r.upstream_id.as_deref() == Some("req_2"))
            .expect("other row");
        assert_eq!(other.tokens_out, None);
    }

    #[test]
    fn h5_old_error_answer_row_gets_usage() {
        let home = TempHome::new();
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        let failed = |status: u16| Row {
            status,
            ..row(NOW - DAY / 2, Some("req_err"))
        };
        history
            .insert(&[failed(429), failed(499), row(NOW - DAY / 2, Some("req_ok"))])
            .expect("insert");

        fill_missing(
            &mut history,
            &mut FillState::default(),
            home.root(),
            NOW,
            FILL_WINDOW_MS,
        )
        .expect("fill");

        let rows = rows_of(&history);
        let by = |status: u16| rows.iter().find(|r| r.status == status).expect("row");
        assert_eq!(
            by(429).tokens_out,
            Some(0),
            "an error answer carries no tokens"
        );
        assert_eq!(by(429).tokens_in, Some(0));
        assert_eq!(by(499).tokens_out, None, "a client that left stays unknown");
        assert_eq!(by(200).tokens_out, None, "a success waits for its log");
    }

    #[test]
    fn t6_open_for_read_answers_none_without_a_database_and_fill_credits_an_existing_one() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        assert!(open_for_read(&db, &ScanBudget::new()).is_none());
        assert_eq!(
            fill(&db, home.root(), NOW, FILL_WINDOW_MS).expect("fill"),
            0
        );
        assert!(
            !db.exists(),
            "neither a read nor a fill creates the database"
        );

        History::open(&db)
            .expect("open")
            .insert(&[row(NOW - DAY / 2, Some("req_9"))])
            .expect("insert");
        write_log(home.root());

        assert_eq!(
            fill(&db, home.root(), NOW, FILL_WINDOW_MS).expect("fill"),
            1
        );

        let read = open_for_read(&db, &ScanBudget::new()).expect("open");
        assert_eq!(rows_of(&read)[0].tokens_out, Some(2));
    }

    #[test]
    fn d1_a_history_read_never_scans_the_session_logs() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        History::open(&db)
            .expect("open")
            .insert(&[row(NOW - DAY / 2, Some("req_9"))])
            .expect("insert");
        write_log(home.root());

        let read = open_for_read(&db, &ScanBudget::new()).expect("open");

        assert_eq!(
            rows_of(&read)[0].tokens_out,
            None,
            "a read leaves the usage to the background fill"
        );
    }

    /// A session log, changed an hour ago, that credits `req_9`.
    fn write_log(root: &Path) {
        let log = root.join("projects/-w-huddle/s9.jsonl");
        std::fs::create_dir_all(log.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &log,
            "{\"type\":\"assistant\",\"requestId\":\"req_9\",\"cwd\":\"/w/huddle\",\"message\":{\"model\":\"m\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}}\n",
        )
        .expect("write log");
        std::fs::File::options()
            .write(true)
            .open(&log)
            .and_then(|file| {
                file.set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_millis(NOW - 3_600_000),
                )
            })
            .expect("set mtime");
    }

    #[test]
    fn l17_an_id_that_failed_for_an_hour_is_not_asked_again() {
        let home = TempHome::new();
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        history
            .insert(&[row(NOW - DAY / 2, Some("req_9"))])
            .expect("insert");
        let mut state = FillState::default();

        let first = fill_missing(&mut history, &mut state, home.root(), NOW, FILL_WINDOW_MS);
        assert_eq!(first.expect("fill"), 0, "no log credits the id yet");

        write_log(home.root());
        let late = NOW + GIVE_UP_MS;
        let second = fill_missing(&mut history, &mut state, home.root(), late, FILL_WINDOW_MS);

        assert_eq!(
            second.expect("fill"),
            0,
            "an hour on, the id is not asked for"
        );
        assert_eq!(state.bytes_read(), 0, "no log was read for it");
        assert_eq!(rows_of(&history)[0].tokens_out, None);
    }

    #[test]
    fn l17_an_id_inside_its_hour_is_still_asked_for() {
        let home = TempHome::new();
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        history
            .insert(&[row(NOW - DAY / 2, Some("req_9"))])
            .expect("insert");
        let mut state = FillState::default();
        fill_missing(&mut history, &mut state, home.root(), NOW, FILL_WINDOW_MS).expect("fill");

        write_log(home.root());
        let soon = NOW + GIVE_UP_MS - 1;
        let changed = fill_missing(&mut history, &mut state, home.root(), soon, FILL_WINDOW_MS);

        assert_eq!(changed.expect("fill"), 1);
        assert_eq!(rows_of(&history)[0].tokens_out, Some(2));
    }

    #[test]
    fn d1_a_slow_fill_never_delays_a_stop() {
        let gate = FillGate::default();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let begun = Instant::now();

        assert!(gate.start(move |_| {
            let _ = hold.recv_timeout(std::time::Duration::from_secs(10));
        }));
        assert!(
            begun.elapsed() < std::time::Duration::from_millis(500),
            "starting a fill returns at once"
        );
        assert!(!gate.start(|_| {}), "a second fill waits for the first");

        release.send(()).expect("release");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while !gate.start(|_| {}) {
            assert!(Instant::now() < deadline, "the gate reopens after the fill");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn x97_the_first_wide_fill_and_every_sixth_hour_are_wide() {
        let first = plan_fill(None, NOW);
        assert!(first.wide, "the fill after a start is wide");
        assert_eq!(first.window_ms, WIDE_FILL_WINDOW_MS);

        let recent = plan_fill(Some(NOW - WIDE_FILL_EVERY_MS + 1), NOW);
        assert!(
            !recent.wide,
            "a wide fill one ms short of six hours ago keeps the day window"
        );
        assert_eq!(recent.window_ms, FILL_WINDOW_MS);

        let due = plan_fill(Some(NOW - WIDE_FILL_EVERY_MS), NOW);
        assert!(due.wide, "six hours on, the fill is wide again");
        assert_eq!(due.window_ms, WIDE_FILL_WINDOW_MS);
    }

    #[test]
    fn x97_a_fresh_state_credits_a_row_three_days_old() {
        let home = TempHome::new();
        let log = home.root().join("projects/-w-huddle/s1.jsonl");
        std::fs::create_dir_all(log.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &log,
            "{\"type\":\"assistant\",\"requestId\":\"req_1\",\"cwd\":\"/w/huddle\",\"message\":{\"model\":\"m\",\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":7,\"cache_creation_input_tokens\":3,\"output_tokens\":11}}}\n",
        )
        .expect("write log");
        std::fs::File::options()
            .write(true)
            .open(&log)
            .and_then(|file| {
                file.set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_millis(NOW - 3_600_000),
                )
            })
            .expect("set mtime");
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        history
            .insert(&[
                row(NOW - 3 * DAY, Some("req_1")),
                row(NOW - DAY / 2, Some("req_2")),
            ])
            .expect("insert");
        let mut state = FillState::default();

        let narrow =
            fill_missing(&mut history, &mut state, home.root(), NOW, FILL_WINDOW_MS).expect("fill");
        assert_eq!(
            narrow, 0,
            "the day window does not reach the three-day-old row"
        );
        assert!(state.bytes_read() > 0, "the state has read the log once");

        let plan = plan_fill(None, NOW);
        assert!(plan.wide, "the fill that follows is wide");
        // A wide fill widens the state first, the way serve.rs's work closure does.
        state.widen();
        let wide =
            fill_missing(&mut history, &mut state, home.root(), NOW, plan.window_ms).expect("fill");

        assert_eq!(
            wide, 1,
            "the fresh state re-reads the log and credits the row"
        );
        let filled = rows_of(&history)
            .into_iter()
            .find(|r| r.upstream_id.as_deref() == Some("req_1"))
            .expect("filled row");
        assert_eq!(filled.tokens_out, Some(11));
        assert_eq!(filled.tokens_in, Some(15));
    }

    #[test]
    fn s80_a_log_older_than_the_wide_window_drops_its_cursor() {
        let home = TempHome::new();
        write_log(home.root());
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        history
            .insert(&[row(NOW - DAY / 2, Some("req_in_no_log"))])
            .expect("insert");
        let mut state = FillState::default();
        fill_missing(
            &mut history,
            &mut state,
            home.root(),
            NOW,
            WIDE_FILL_WINDOW_MS,
        )
        .expect("fill");
        assert_eq!(
            state.reader.logs_held(),
            1,
            "the fill holds the log's place"
        );

        // The log, last written an hour before NOW, is past the wide window 31 days later.
        let later = NOW + 31 * DAY;
        fill_missing(&mut history, &mut state, home.root(), later, FILL_WINDOW_MS)
            .expect("later fill");

        assert_eq!(
            state.reader.logs_held(),
            0,
            "the old log's place is still held"
        );
    }

    #[test]
    fn s21_a_wide_fill_does_not_re_read_logs_that_hold_no_missing_id() {
        let home = TempHome::new();
        write_log(home.root());
        let mut history = History::open(&home.root().join("huddle.db")).expect("open");
        // A row no log names: its usage stays unknown, so every wide fill asks for it.
        history
            .insert(&[row(NOW - DAY / 2, Some("req_in_no_log"))])
            .expect("insert");
        let mut state = FillState::default();
        state.widen();
        fill_missing(
            &mut history,
            &mut state,
            home.root(),
            NOW,
            WIDE_FILL_WINDOW_MS,
        )
        .expect("first wide fill");
        let first = state.bytes_read();
        assert!(first > 0, "the first wide fill reads the log");

        state.widen();
        let before = state.bytes_read();
        fill_missing(
            &mut history,
            &mut state,
            home.root(),
            NOW,
            WIDE_FILL_WINDOW_MS,
        )
        .expect("second wide fill");

        assert_eq!(
            state.bytes_read() - before,
            0,
            "the second wide fill re-read logs that hold no missing id"
        );
    }

    #[test]
    fn x98_a_wide_fill_reports_what_it_credited_and_what_stays_unknown() {
        let home = TempHome::new();
        write_log(home.root());
        let db = home.root().join("huddle.db");
        History::open(&db)
            .expect("open")
            .insert(&[
                row(NOW - DAY / 2, Some("req_9")),
                row(NOW - DAY / 2, Some("req_8")),
            ])
            .expect("insert");

        let report = fill_report(
            &mut FillState::default(),
            &db,
            home.root(),
            NOW,
            WIDE_FILL_WINDOW_MS,
        )
        .expect("report");

        assert_eq!(report.credited, 1);
        assert_eq!(report.unknown.with_id, 1);
        assert_eq!(report.unknown.older_than_day, 0);
        assert_eq!(report.unknown.without_id, 0);
    }

    #[test]
    fn s46_a_stopped_prune_ends_after_one_step() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let config = home.root().join("config.toml");
        let old = 5_000 * 2 + 7;
        let mut rows: Vec<Row> = (0..old).map(|i| row(NOW - 200 * DAY + i, None)).collect();
        rows.extend((0..3).map(|i| row(NOW - DAY + i, None)));
        History::open(&db)
            .expect("open")
            .insert(&rows)
            .expect("insert");
        let outcome = prune(&db, &config, NOW, || true).expect("prune");
        let PruneOutcome::Pruned(gone) = outcome else {
            panic!("the prune ran: {outcome:?}");
        };
        assert!(
            gone <= 5_000,
            "a stopping daemon prunes one step at most: {gone}"
        );
        let newer = History::open(&db)
            .expect("open")
            .search(
                Filter::new(Range {
                    from_ms: NOW - 2 * DAY,
                    to_ms: NOW,
                }),
                Page {
                    limit: 10,
                    offset: 0,
                },
            )
            .expect("search")
            .rows
            .len();
        assert_eq!(newer, 3, "the newer rows stay");
    }
}
