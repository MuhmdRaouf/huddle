use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};

use crate::error::HistoryError;
use crate::row::{Credit, Row, Shape};
use crate::scan::{LONG_SLICES, SLICE_FROM_ROWS, ScanBudget};
use crate::schema;
use huddle_config::files::DIR_MODE;

const DAY_MS: u64 = 86_400_000;

/// The most rows one prune transaction deletes, so the write lock is held briefly and the
/// writer's 5 s busy wait is never reached.
const PRUNE_STEP: usize = 5_000;

/// The wait between two prune steps. SQLite's busy handler sleeps up to 100 ms between tries,
/// so a pause longer than that lets a waiting writer take the lock before the next step.
const PRUNE_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

/// The statement `missing_usage` runs: distinct upstream ids of rows since ?1 whose tokens are
/// still unknown. Pinned to the time index: left alone the planner takes the whole upstream_id
/// index to get the DISTINCT and the ORDER BY for free, so the 60 s fill reads every row of
/// history instead of only its window. Exposed as SQL so a test can hold the query plan to its
/// promise.
pub fn missing_usage_sql() -> String {
    format!(
        "SELECT DISTINCT upstream_id FROM requests INDEXED BY requests_at_ms
         WHERE upstream_id IS NOT NULL AND at_ms >= ?1 AND {UNKNOWN_USAGE}
         ORDER BY upstream_id"
    )
}

/// SQL for "no token count is known", the negation of `Row::usage_known`; a row in this state
/// waits for its credit.
pub(crate) const UNKNOWN_USAGE: &str =
    "tokens_in IS NULL AND cache_read IS NULL AND cache_write IS NULL AND tokens_out IS NULL";

/// The page cache of a read connection, in KiB: a scan streams its rows once, so a big cache only
/// adds resident memory per concurrent call.
const READ_CACHE_KIB: i64 = 512;

/// The request history in one SQLite file.
pub struct History {
    pub(crate) conn: Connection,
    /// The most connections a long range is read on, a slice each.
    pub(crate) slices: usize,
    /// The rows a long range holds at least before it is read in slices.
    pub(crate) slice_from_rows: u64,
    /// The scan threads a long range takes its slices' threads from; a handle with none reads
    /// every range on its own connection.
    pub(crate) budget: Option<ScanBudget>,
}

pub(crate) fn to_db(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn from_db(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl History {
    /// Opens the file, creating its folder, the file (mode 0644) and the schema when missing. The
    /// handle reads every range on its own connection.
    pub fn open(path: &Path) -> Result<History, HistoryError> {
        if let Some(parent) = path.parent() {
            huddle_config::files::create_dir(parent, DIR_MODE)?;
        }
        let conn = Connection::open(path)?;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(huddle_config::files::FILE_MODE),
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        // The WAL shrinks back to this cap after a checkpoint instead of keeping its
        // high-water mark on disk.
        conn.pragma_update(None, "journal_size_limit", 4_194_304)?;
        schema::migrate(&conn)?;
        Ok(History {
            conn,
            slices: LONG_SLICES,
            slice_from_rows: SLICE_FROM_ROWS,
            budget: None,
        })
    }

    /// `open`, with a long range read in slices whose threads come from `budget`: for a reader
    /// that also brings an older file's schema up to date.
    pub fn open_scanning(path: &Path, budget: &ScanBudget) -> Result<History, HistoryError> {
        let mut history = History::open(path)?;
        history.budget = Some(budget.clone());
        Ok(history)
    }

    /// Opens the file for writing only when it exists: no folder, file or schema is created, and
    /// a missing file is an error.
    pub fn open_existing(path: &Path) -> Result<History, HistoryError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(History {
            conn,
            slices: LONG_SLICES,
            slice_from_rows: SLICE_FROM_ROWS,
            budget: None,
        })
    }

    /// Opens an existing file for reading only. Nothing is created, migrated or changed, and a
    /// read never waits for the writer: the file is in WAL mode, so readers and the writer run
    /// side by side. A long range takes its slices' threads from `budget`.
    pub fn open_read(path: &Path, budget: &ScanBudget) -> Result<History, HistoryError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "cache_size", -READ_CACHE_KIB)?;
        Ok(History {
            conn,
            slices: LONG_SLICES,
            slice_from_rows: SLICE_FROM_ROWS,
            budget: Some(budget.clone()),
        })
    }

    /// Inserts the rows in one transaction.
    pub fn insert(&mut self, rows: &[Row]) -> Result<(), HistoryError> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO requests (at_ms, session, project, agent, model, lane, status, reason,
                    ttft_ms, dur_ms, tokens_in, cache_read, cache_write, tokens_out, stop, upstream_id,
                    stream, router_us, req_bytes, resp_bytes, attempts, conn, dial_ms, capture,
                    cache_write_1h)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
            )?;
            for row in rows {
                stmt.execute(params![
                    to_db(row.at_ms),
                    row.session,
                    row.project,
                    row.agent,
                    row.model,
                    row.lane,
                    row.status,
                    row.reason,
                    row.ttft_ms.map(to_db),
                    to_db(row.dur_ms),
                    row.tokens_in.map(to_db),
                    row.cache_read.map(to_db),
                    row.cache_write.map(to_db),
                    row.tokens_out.map(to_db),
                    row.stop,
                    row.upstream_id,
                    row.stream,
                    row.router_us.map(to_db),
                    row.req_bytes.map(to_db),
                    row.resp_bytes.map(to_db),
                    row.attempts,
                    row.conn,
                    row.dial_ms.map(to_db),
                    row.capture.map(to_db),
                    row.cache_write_1h.map(to_db),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Sets tokens and stop on rows whose tokens are unknown, and agent and project where they
    /// are null. Rows with known tokens keep them. Returns how many rows changed.
    pub fn fill(&mut self, credits: &[Credit]) -> Result<usize, HistoryError> {
        let tx = self.conn.transaction()?;
        let mut changed = 0;
        {
            let mut stmt = tx.prepare(&format!(
                "UPDATE requests SET
                    tokens_in = CASE WHEN {UNKNOWN_USAGE} THEN ?1 ELSE tokens_in END,
                    cache_read = CASE WHEN {UNKNOWN_USAGE} THEN ?2 ELSE cache_read END,
                    cache_write = CASE WHEN {UNKNOWN_USAGE} THEN ?3 ELSE cache_write END,
                    tokens_out = CASE WHEN {UNKNOWN_USAGE} THEN ?4 ELSE tokens_out END,
                    stop = CASE WHEN {UNKNOWN_USAGE} THEN ?5 ELSE stop END,
                    agent = COALESCE(agent, ?6),
                    project = COALESCE(project, ?7)
                 WHERE upstream_id = ?8
                   AND ({UNKNOWN_USAGE}
                        OR (agent IS NULL AND ?6 IS NOT NULL)
                        OR (project IS NULL AND ?7 IS NOT NULL))"
            ))?;
            for credit in credits {
                let (input, cache_read, cache_write, output) = credit.usage;
                changed += stmt.execute(params![
                    to_db(input),
                    to_db(cache_read),
                    to_db(cache_write),
                    to_db(output),
                    credit.stop,
                    credit.agent,
                    credit.project,
                    credit.upstream_id,
                ])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Marks the rows since `since_ms` that ended in an error answer and have unknown tokens as
    /// having none: an error answer is not billed, so no log will ever credit it. A client that
    /// left (499) stays unknown, since its answer may have been billed. Returns how many changed.
    pub fn settle_failed(&self, since_ms: u64) -> Result<usize, HistoryError> {
        Ok(self.conn.execute(
            &format!(
                "UPDATE requests SET tokens_in = 0, cache_read = 0, cache_write = 0, tokens_out = 0
                 WHERE at_ms >= ?1 AND (status = 0 OR status >= 400) AND status != 499
                   AND {UNKNOWN_USAGE}"
            ),
            [to_db(since_ms)],
        )?)
    }

    /// Upstream ids of rows since `since_ms` whose tokens are still unknown.
    pub fn missing_usage(&self, since_ms: u64) -> Result<Vec<String>, HistoryError> {
        let mut stmt = self.conn.prepare(&missing_usage_sql())?;
        let ids = stmt
            .query_map([to_db(since_ms)], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Writes the shape numbers of the row that holds `capture`. Returns how many rows changed:
    /// 0 when the row is not in the file yet.
    pub fn set_shape(&mut self, capture: u64, shape: &Shape) -> Result<usize, HistoryError> {
        Ok(self.conn.execute(
            "UPDATE requests SET msgs = ?1, tools = ?2, tool_uses = ?3, tool_results = ?4,
                system_bytes = ?5, last_user_bytes = ?6, images = ?7, docs = ?8, max_tokens = ?9,
                thinking = ?10, thinking_budget = ?11, answer_tool_calls = ?12
             WHERE capture = ?13",
            params![
                shape.msgs,
                shape.tools,
                shape.tool_uses,
                shape.tool_results,
                shape.system_bytes,
                shape.last_user_bytes,
                shape.images,
                shape.docs,
                shape.max_tokens,
                shape.thinking,
                shape.thinking_budget,
                shape.answer_tool_calls,
                to_db(capture),
            ],
        )?)
    }

    /// The shape numbers of the row that holds `capture`; `None` when no row does.
    pub fn shape(&self, capture: u64) -> Result<Option<Shape>, HistoryError> {
        let mut stmt = self.conn.prepare(
            "SELECT msgs, tools, tool_uses, tool_results, system_bytes, last_user_bytes, images,
                    docs, max_tokens, thinking, thinking_budget, answer_tool_calls
             FROM requests WHERE capture = ?1",
        )?;
        let mut rows = stmt.query_map([to_db(capture)], |r| {
            Ok(Shape {
                msgs: r.get(0)?,
                tools: r.get(1)?,
                tool_uses: r.get(2)?,
                tool_results: r.get(3)?,
                system_bytes: r.get(4)?,
                last_user_bytes: r.get(5)?,
                images: r.get(6)?,
                docs: r.get(7)?,
                max_tokens: r.get(8)?,
                thinking: r.get(9)?,
                thinking_budget: r.get(10)?,
                answer_tool_calls: r.get(11)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    /// The highest capture id any row holds, `None` when no row has one.
    pub fn max_capture(&self) -> Result<Option<u64>, HistoryError> {
        let max: Option<i64> =
            self.conn
                .query_row("SELECT MAX(capture) FROM requests", [], |r| r.get(0))?;
        Ok(max.map(from_db))
    }

    /// Deletes rows older than `keep_days` before `now_ms`, in steps of at most `PRUNE_STEP`
    /// rows with a `PRUNE_PAUSE` after each full one. After each pause it asks `keep_going`,
    /// and ends on `false`; the next prune carries on from there. Returns how many went.
    pub fn prune(
        &self,
        keep_days: u64,
        now_ms: u64,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Result<usize, HistoryError> {
        self.prune_steps(keep_days, now_ms, &mut |_| {}, &mut || {
            std::thread::sleep(PRUNE_PAUSE);
            keep_going()
        })
    }

    /// `prune`, calling `step` with the rows each committed delete removed and `pause` between
    /// two steps; a `pause` that answers `false` ends it.
    fn prune_steps(
        &self,
        keep_days: u64,
        now_ms: u64,
        step: &mut dyn FnMut(usize),
        pause: &mut dyn FnMut() -> bool,
    ) -> Result<usize, HistoryError> {
        let cutoff = now_ms.saturating_sub(keep_days.saturating_mul(DAY_MS));
        let step_rows = i64::try_from(PRUNE_STEP).unwrap_or(i64::MAX);
        let mut delete = self.conn.prepare(
            "DELETE FROM requests WHERE id IN
                (SELECT id FROM requests WHERE at_ms < ?1 ORDER BY at_ms LIMIT ?2)",
        )?;
        let mut gone = 0;
        // Each execute is its own transaction; the pause after a full one lets a waiting writer
        // take the lock. A step short of `PRUNE_STEP` was the last, and a pause may end it early.
        loop {
            let removed = delete.execute(params![to_db(cutoff), step_rows])?;
            if removed > 0 {
                step(removed);
            }
            gone += removed;
            if removed < PRUNE_STEP {
                return Ok(gone);
            }
            if !pause() {
                return Ok(gone);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use huddle_testkit::temp_home::TempHome;

    const WAL_CAP: u64 = 4_194_304;

    /// Rows with fat session and project strings, so one transaction pushes the WAL
    /// past the 4 MiB cap and past the 1000-page auto-checkpoint.
    fn fat_rows(count: u64) -> Vec<Row> {
        (0..count)
            .map(|i| Row {
                at_ms: 1_000 + i,
                session: Some(format!("sess-{i:06}-{}", "x".repeat(150))),
                project: Some(format!("proj-{i:06}-{}", "y".repeat(120))),
                model: "glm-5.3".to_string(),
                lane: "zai".to_string(),
                status: 200,
                dur_ms: 100,
                ..Row::default()
            })
            .collect()
    }

    #[test]
    fn l22_the_pragma_reads_back_4194304() {
        let home = TempHome::new();
        let history = History::open(&home.root().join("history/huddle.db")).expect("open");
        let limit: i64 = history
            .conn
            .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
            .expect("pragma");
        assert_eq!(limit, WAL_CAP as i64);
    }

    #[test]
    fn l22_the_wal_file_shrinks_to_the_cap_after_a_checkpoint() {
        let home = TempHome::new();
        let path = home.root().join("history/huddle.db");
        let mut history = History::open(&path).expect("open");
        let wal = path.with_file_name("huddle.db-wal");

        history.insert(&fat_rows(50_000)).expect("big insert");
        let grown = fs::metadata(&wal).expect("wal").len();
        assert!(
            grown > WAL_CAP,
            "precondition: the WAL grew past the cap, was {grown}"
        );

        history
            .insert(&[Row {
                at_ms: 2_000,
                model: "glm-5.3".to_string(),
                lane: "zai".to_string(),
                status: 200,
                dur_ms: 100,
                ..Row::default()
            }])
            .expect("one more write");

        let shrunk = fs::metadata(&wal).expect("wal").len();
        assert!(
            shrunk <= WAL_CAP,
            "the WAL is at most 4 MiB after the checkpoint, was {shrunk}"
        );
    }

    #[test]
    fn s46_a_prune_pauses_between_full_steps_so_the_writer_gets_the_lock() {
        let home = TempHome::new();
        let mut history = History::open(&home.root().join("history/huddle.db")).expect("open");
        let old = PRUNE_STEP as u64 * 2 + 7;
        let rows: Vec<Row> = (0..old + 3)
            .map(|i| Row {
                at_ms: 1_000 + i,
                ..Row::default()
            })
            .collect();
        history.insert(&rows).expect("insert");
        let now = 1_000 + old + 30 * DAY_MS;
        let mut steps = Vec::new();
        let mut pauses = 0;
        let gone = history
            .prune_steps(30, now, &mut |n| steps.push(n), &mut || {
                pauses += 1;
                true
            })
            .expect("prune");
        assert_eq!(gone as u64, old);
        // Each step is its own short write, and the pause after a full one lets a waiting
        // writer take the lock before the next.
        assert_eq!(steps, [PRUNE_STEP, PRUNE_STEP, 7]);
        assert_eq!(
            pauses, 2,
            "one pause after each full step, none after the last"
        );
        let mut stmt = history
            .conn
            .prepare("SELECT at_ms FROM requests ORDER BY at_ms")
            .expect("left");
        let left: Vec<i64> = stmt
            .query_map([], |r| r.get(0))
            .expect("left")
            .collect::<Result<_, _>>()
            .expect("left");
        let newest = 1_000 + old as i64;
        assert_eq!(left, [newest, newest + 1, newest + 2]);
    }

    #[test]
    fn s46_a_prune_ends_when_the_pause_says_stop() {
        let home = TempHome::new();
        let mut history = History::open(&home.root().join("history/huddle.db")).expect("open");
        let old = PRUNE_STEP as u64 * 2 + 7;
        let rows: Vec<Row> = (0..old + 3)
            .map(|i| Row {
                at_ms: 1_000 + i,
                ..Row::default()
            })
            .collect();
        history.insert(&rows).expect("insert");
        let now = 1_000 + old + 30 * DAY_MS;
        let mut steps = Vec::new();
        let gone = history
            .prune_steps(30, now, &mut |n| steps.push(n), &mut || false)
            .expect("prune");
        assert_eq!(
            steps,
            [PRUNE_STEP],
            "a stopping daemon ends the prune at the first pause"
        );
        assert_eq!(gone, PRUNE_STEP);
        let left: i64 = history
            .conn
            .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
            .expect("count");
        assert_eq!(left as u64, old + 3 - PRUNE_STEP as u64);
    }
}
