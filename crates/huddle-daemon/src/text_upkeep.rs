//! Keeping `text.db` bounded: an hourly prune by the age and size `[capture]` allows.

use std::path::Path;
use std::time::Duration;

use huddle_config::capture::CaptureSettings;
use huddle_history::{HistoryError, TextStore};

/// How often the store is pruned.
pub const EVERY: Duration = Duration::from_secs(3600);

const DAY_MS: u64 = 86_400_000;
const MB: u64 = 1024 * 1024;

/// One prune of the store at `path` under `settings`, at `now_ms`. None when the file does not
/// exist: a prune never creates it. Otherwise the log line to write, which holds counts only.
pub fn prune_once(
    path: &Path,
    settings: CaptureSettings,
    now_ms: u64,
) -> Result<Option<String>, HistoryError> {
    if !path.exists() {
        return Ok(None);
    }
    let cutoff = now_ms.saturating_sub(settings.keep_days.saturating_mul(DAY_MS));
    let max_bytes = settings.max_mb.saturating_mul(MB);
    let report =
        TextStore::open(path)?.prune(i64::try_from(cutoff).unwrap_or(i64::MAX), max_bytes)?;
    Ok(Some(format!(
        "huddle-router: text prune: texts {}, parts {}, bytes freed {}",
        report.texts, report.parts, report.bytes_freed
    )))
}
