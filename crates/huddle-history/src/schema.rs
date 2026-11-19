use rusqlite::Connection;

use crate::error::HistoryError;

/// The columns of the `requests` table, in order. Each is a field of `Row` plus the row id.
pub const COLUMNS: [&str; 38] = [
    "id",
    "at_ms",
    "session",
    "project",
    "agent",
    "model",
    "lane",
    "status",
    "reason",
    "ttft_ms",
    "dur_ms",
    "tokens_in",
    "cache_read",
    "cache_write",
    "tokens_out",
    "stop",
    "upstream_id",
    "stream",
    "router_us",
    "req_bytes",
    "resp_bytes",
    "attempts",
    "conn",
    "dial_ms",
    "capture",
    "cache_write_1h",
    "msgs",
    "tools",
    "tool_uses",
    "tool_results",
    "system_bytes",
    "last_user_bytes",
    "images",
    "docs",
    "max_tokens",
    "thinking",
    "thinking_budget",
    "answer_tool_calls",
];

const CREATE_V1: &str = "
CREATE TABLE requests (
    id INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    session TEXT,
    project TEXT,
    agent TEXT,
    model TEXT NOT NULL,
    lane TEXT NOT NULL,
    status INTEGER NOT NULL,
    reason TEXT,
    ttft_ms INTEGER,
    dur_ms INTEGER NOT NULL,
    tokens_in INTEGER,
    cache_read INTEGER,
    cache_write INTEGER,
    tokens_out INTEGER,
    stop TEXT,
    upstream_id TEXT
);
CREATE INDEX requests_at_ms ON requests (at_ms);
CREATE INDEX requests_upstream_id ON requests (upstream_id);
";

const UPGRADE_V2: &str = "
ALTER TABLE requests ADD COLUMN stream INTEGER;
ALTER TABLE requests ADD COLUMN router_us INTEGER;
CREATE INDEX requests_session_at_ms ON requests (session, at_ms);
";

const UPGRADE_V3: &str = "
ALTER TABLE requests ADD COLUMN req_bytes INTEGER;
ALTER TABLE requests ADD COLUMN resp_bytes INTEGER;
";

const UPGRADE_V4: &str = "
ALTER TABLE requests ADD COLUMN attempts INTEGER;
";

const UPGRADE_V5: &str = "
ALTER TABLE requests ADD COLUMN conn INTEGER;
ALTER TABLE requests ADD COLUMN dial_ms INTEGER;
";

const UPGRADE_V6: &str = "
ALTER TABLE requests ADD COLUMN capture INTEGER;
";

const UPGRADE_V7: &str = "
ALTER TABLE requests ADD COLUMN cache_write_1h INTEGER;
";

const UPGRADE_V8: &str = "
ALTER TABLE requests ADD COLUMN msgs INTEGER;
ALTER TABLE requests ADD COLUMN tools INTEGER;
ALTER TABLE requests ADD COLUMN tool_uses INTEGER;
ALTER TABLE requests ADD COLUMN tool_results INTEGER;
ALTER TABLE requests ADD COLUMN system_bytes INTEGER;
ALTER TABLE requests ADD COLUMN last_user_bytes INTEGER;
ALTER TABLE requests ADD COLUMN images INTEGER;
ALTER TABLE requests ADD COLUMN docs INTEGER;
ALTER TABLE requests ADD COLUMN max_tokens INTEGER;
ALTER TABLE requests ADD COLUMN thinking INTEGER;
ALTER TABLE requests ADD COLUMN thinking_budget INTEGER;
ALTER TABLE requests ADD COLUMN answer_tool_calls INTEGER;
CREATE INDEX requests_capture ON requests (capture);
";

/// The schema as an ordered list: step `n` takes a file from version `n` to `n + 1`. A merged
/// step is never edited; a new column is a new step at the end.
pub const STEPS: &[&str] = &[
    CREATE_V1, UPGRADE_V2, UPGRADE_V3, UPGRADE_V4, UPGRADE_V5, UPGRADE_V6, UPGRADE_V7, UPGRADE_V8,
];

pub const VERSION: i64 = STEPS.len() as i64;

/// Brings the file to the latest version in one transaction and refuses a file from a newer
/// version. The version is read again under the write lock, so two processes opening the same
/// file at once run each step once, and a step that fails leaves the file as it was.
pub fn migrate(conn: &Connection) -> Result<(), HistoryError> {
    if version(conn)? == VERSION {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    match run_steps(conn) {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(err);
        }
    }
    Ok(())
}

fn run_steps(conn: &Connection) -> Result<(), HistoryError> {
    let found = version(conn)?;
    if found > VERSION {
        return Err(HistoryError::SchemaTooNew {
            found,
            supported: VERSION,
        });
    }
    let from = usize::try_from(found).map_err(|_| HistoryError::NotHuddle)?;
    for step in &STEPS[from..] {
        conn.execute_batch(step)?;
    }
    conn.pragma_update(None, "user_version", VERSION)?;
    Ok(())
}

fn version(conn: &Connection) -> Result<i64, HistoryError> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}
