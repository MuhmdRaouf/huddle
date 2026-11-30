//! huddle-router: health.

use std::sync::atomic::{AtomicU64, Ordering};

use hyper::{Response, StatusCode};
use serde::Serialize;

use crate::server::{ROUTER_NAME, RespBody, json_answer};

pub const HEALTH_PATH: &str = "/huddle-router/health";

/// The open-file limit and the open-file count the daemon last sampled. Health reads the last
/// sample, so the answer never makes a syscall.
pub struct FdGauge {
    limit: AtomicU64,
    open: AtomicU64,
}

/// A value no sample takes: the gauge has not been set.
const UNSET: u64 = u64::MAX;

impl Default for FdGauge {
    fn default() -> Self {
        Self {
            limit: AtomicU64::new(UNSET),
            open: AtomicU64::new(UNSET),
        }
    }
}

impl FdGauge {
    pub fn set(&self, limit: u64, open: u64) {
        self.limit.store(limit, Ordering::Relaxed);
        self.open.store(open, Ordering::Relaxed);
    }

    /// The last sample as (limit, open); `None` before the first one.
    pub fn get(&self) -> (Option<u64>, Option<u64>) {
        let sampled =
            |value: &AtomicU64| Some(value.load(Ordering::Relaxed)).filter(|v| *v != UNSET);
        (sampled(&self.limit), sampled(&self.open))
    }
}

/// A settings file the router holds as broken, and how it took it: `reduced` (broken at start)
/// or `last_good` (broke while it ran). The health answer stays healthy with one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthFault {
    pub file: &'static str,
    pub mode: &'static str,
}

#[derive(Serialize)]
struct HealthBody<'a> {
    ok: bool,
    name: &'a str,
    providers: &'a [String],
    components: Vec<serde_json::Value>,
    open_files_limit: Option<u64>,
    open_files: Option<u64>,
    history_dropped: Option<u64>,
    #[serde(skip_serializing_if = "<[HealthFault]>::is_empty")]
    config_faults: &'a [HealthFault],
}

/// `history_dropped` is the rows the history sink lost; `None` when nothing records history.
pub fn health_answer(
    providers: &[String],
    fds: &FdGauge,
    history_dropped: Option<u64>,
    config_faults: &[HealthFault],
) -> Response<RespBody> {
    let (open_files_limit, open_files) = fds.get();
    let body = HealthBody {
        ok: true,
        name: ROUTER_NAME,
        providers,
        components: vec![],
        open_files_limit,
        open_files,
        history_dropped,
        config_faults,
    };
    // Serializing this fixed shape cannot fail; an empty body keeps the answer well-formed.
    let json = serde_json::to_string(&body).unwrap_or_default();
    json_answer(StatusCode::OK, json)
}
