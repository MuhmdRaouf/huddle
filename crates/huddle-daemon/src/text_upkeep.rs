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
/// exist, when it goes away during the call (a prune never creates it), or when the prune
/// removed nothing. The line holds counts only.
pub fn prune_once(
    path: &Path,
    settings: CaptureSettings,
    now_ms: u64,
) -> Result<Option<String>, HistoryError> {
    let cutoff = now_ms.saturating_sub(settings.keep_days.saturating_mul(DAY_MS));
    let max_bytes = settings.max_mb.saturating_mul(MB);
    let mut store = match TextStore::open_existing(path) {
        Ok(store) => store,
        Err(_) if !path.exists() => return Ok(None),
        Err(error) => return Err(error),
    };
    let report = store.prune(i64::try_from(cutoff).unwrap_or(i64::MAX), max_bytes)?;
    let line = format!(
        "huddle-router: text prune: texts {}, parts {}, bytes freed {}",
        report.texts, report.parts, report.bytes_freed
    );
    let silent = report.texts == 0 && report.parts == 0 && report.bytes_freed == 0;
    Ok((!silent).then_some(line))
}

/// The one scan for unused parts at router start, whatever `[capture]` says. None when the file
/// does not exist (a scan never creates it) or when no part was unused. The line holds counts
/// only.
pub fn start_scan(path: &Path) -> Result<Option<String>, HistoryError> {
    let mut store = match TextStore::open_existing(path) {
        Ok(store) => store,
        Err(_) if !path.exists() => return Ok(None),
        Err(error) => return Err(error),
    };
    let parts = store.delete_unused_parts()?;
    Ok((parts > 0).then(|| format!("huddle-router: text start scan: parts {parts}")))
}
