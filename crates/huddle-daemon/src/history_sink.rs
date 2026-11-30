//! The router's history sink: finished requests go to the history writer thread and applied
//! credits to a second thread that fills the database. Neither call blocks the caller.

use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

use huddle_history::{Credit, LazyHistory, Row, Writer};
use huddle_router::live::HistorySink;

use crate::output::redact;
use crate::serve::Logger;

/// How many credit batches wait for the filler before `credited` drops one. A dropped batch is
/// credited again by the next snapshot or by `fill_missing`.
const CREDIT_QUEUE: usize = 64;

pub struct HistoryBridge {
    writer: Writer,
    credits: Option<SyncSender<Vec<Credit>>>,
    filler: Option<JoinHandle<()>>,
    log: Box<dyn Fn(String) + Send + Sync>,
}

impl HistoryBridge {
    /// Starts both threads on the database at `path`; each opens its own connection, logs a
    /// failed open to `log` and tries again on its next batch.
    pub fn start(path: &Path, log: &Logger) -> HistoryBridge {
        let (credits, queue) = sync_channel(CREDIT_QUEUE);
        let mut store = LazyHistory::new(path.to_path_buf(), "history fill", routed(log));
        let fill_log = routed(log);
        let filler = thread::Builder::new()
            .name("history-fill".into())
            .spawn(move || fill_loop(&mut store, &queue, &fill_log))
            .ok();
        HistoryBridge {
            writer: Writer::spawn(path, routed(log)),
            credits: Some(credits),
            filler,
            log: Box::new(routed(log)),
        }
    }
}

impl HistorySink for HistoryBridge {
    fn finished(&self, row: Row) {
        self.writer.send(row);
    }

    fn credited(&self, credits: Vec<Credit>) {
        let Some(queue) = &self.credits else {
            return;
        };
        if queue.try_send(credits).is_err() {
            (self.log)(redact("history: credits dropped"));
        }
    }

    fn dropped(&self) -> u64 {
        self.writer.dropped()
    }
}

impl Drop for HistoryBridge {
    fn drop(&mut self) {
        self.credits = None;
        if let Some(filler) = self.filler.take() {
            let _ = filler.join();
        }
    }
}

/// The daemon's logger, with its line prefix.
fn routed(log: &Logger) -> impl Fn(String) + Send + Sync + 'static {
    let log = std::sync::Arc::clone(log);
    move |line| log(format!("huddle-router: {line}"))
}

fn fill_loop(store: &mut LazyHistory, queue: &Receiver<Vec<Credit>>, log: &dyn Fn(String)) {
    store.get();
    for credits in queue {
        let Some(history) = store.get() else {
            continue;
        };
        if let Err(error) = history.fill(&credits) {
            log(redact(&format!("history: fill: {error}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_history::{Filter, History, Page, Range};
    use huddle_testkit::temp_home::TempHome;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn row(upstream: &str) -> Row {
        Row {
            at_ms: 1_000,
            model: "glm-5.3".into(),
            lane: "zai".into(),
            status: 200,
            dur_ms: 5,
            upstream_id: Some(upstream.into()),
            ..Row::default()
        }
    }

    fn no_log() -> Logger {
        Arc::new(|_| {})
    }

    #[test]
    fn s40_both_threads_log_a_database_they_cannot_open() {
        let home = TempHome::new();
        let blocked = home.root().join("state");
        std::fs::write(&blocked, b"not a folder").expect("block");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let log: Logger = {
            let lines = Arc::clone(&lines);
            Arc::new(move |line| lines.lock().expect("lines").push(line))
        };
        let bridge = HistoryBridge::start(&blocked.join("huddle.db"), &log);
        drop(bridge);
        let mut lines = lines.lock().expect("lines").clone();
        lines.sort();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("huddle-router: history fill: rows dropped until it opens: "),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with("huddle-router: history writer: rows dropped until it opens: "),
            "{lines:?}"
        );
    }

    #[test]
    fn c05_a_failed_fill_is_a_router_log_line() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        drop(History::open(&db).expect("open"));
        // The schema version stays, so the filler's open succeeds and its fill fails.
        rusqlite::Connection::open(&db)
            .expect("open raw")
            .execute_batch("DROP TABLE requests;")
            .expect("drop");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let log: Logger = {
            let lines = Arc::clone(&lines);
            Arc::new(move |line| lines.lock().expect("lines").push(line))
        };
        let bridge = HistoryBridge::start(&db, &log);
        bridge.credited(vec![Credit {
            upstream_id: "req_1".into(),
            agent: None,
            project: None,
            usage: (1, 2, 3, 4),
            stop: None,
        }]);
        drop(bridge);
        let lines = lines.lock().expect("lines").clone();
        let fills: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("history: fill:"))
            .collect();
        assert_eq!(fills.len(), 1, "{lines:?}");
        assert!(
            fills[0].starts_with("huddle-router: history: fill: "),
            "{lines:?}"
        );
    }

    #[test]
    fn s44_the_bridge_reports_the_rows_its_writer_dropped() {
        let home = TempHome::new();
        let blocked = home.root().join("state");
        std::fs::write(&blocked, b"not a folder").expect("block");
        let bridge = HistoryBridge::start(&blocked.join("huddle.db"), &no_log());
        bridge.finished(row("req_1"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while bridge.dropped() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(HistorySink::dropped(&bridge), 1);
    }

    fn all(history: &History) -> Vec<Row> {
        let filter = Filter::new(Range {
            from_ms: 0,
            to_ms: u64::MAX / 2,
        });
        history
            .search(
                filter,
                Page {
                    limit: 500,
                    offset: 0,
                },
            )
            .expect("search")
            .rows
    }

    #[test]
    fn t5_finished_rows_and_credits_reach_the_database() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let reader = History::open(&db).expect("open");
        {
            let bridge = HistoryBridge::start(&db, &no_log());
            bridge.finished(row("req_1"));
            // Dropping flushes the writer, so the credit lands on a row that exists.
            drop(bridge);
        }
        {
            let bridge = HistoryBridge::start(&db, &no_log());
            bridge.credited(vec![Credit {
                upstream_id: "req_1".into(),
                agent: Some("s1:main".into()),
                project: Some("huddle".into()),
                usage: (1, 2, 3, 4),
                stop: Some("end_turn".into()),
            }]);
            drop(bridge);
        }
        let rows = all(&reader);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tokens_out, Some(4));
        assert_eq!(rows[0].agent.as_deref(), Some("s1:main"));
        assert_eq!(rows[0].project.as_deref(), Some("huddle"));
    }

    #[test]
    fn t5_a_stalled_database_never_delays_a_thousand_finished_requests() {
        let home = TempHome::new();
        let db = home.root().join("huddle.db");
        let blocker = rusqlite::Connection::open(&db).expect("open");
        blocker
            .execute_batch("PRAGMA journal_mode=WAL; BEGIN EXCLUSIVE;")
            .expect("lock");
        let bridge = HistoryBridge::start(&db, &no_log());

        let started = Instant::now();
        for n in 0..1000 {
            bridge.finished(row(&format!("req_{n}")));
        }
        bridge.credited(Vec::new());
        let took = started.elapsed();

        assert!(took < Duration::from_millis(250), "{took:?}");
        drop(blocker);
        drop(bridge);
    }
}
