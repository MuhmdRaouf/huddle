//! huddle-router: what a dashboard snapshot reads from the live state. The live state takes plain
//! copies under its mutex; this file derives the lane rows, buckets, model rows and window counts
//! from them after the mutex is released.

use std::collections::HashMap;

use crate::answer_facts::PlanUsage;
use crate::live::{LaneMeta, LaneStats};
use crate::recent_counts::{self, RecentCounts};
use crate::router_events::{EventRow, PathView};
use crate::rows::{InFlightRow, LaneRow, LastError, RecentRow, lane_row};
use crate::stats::{self, Buckets, ModelRow, ModelSeries};

/// Everything a snapshot reads from the live state, copied by `LiveState::copy`.
pub struct LiveCopy {
    pub started_ms: u64,
    pub per_second: Vec<u32>,
    pub in_flight: Vec<InFlightRow>,
    pub recent: Vec<RecentRow>,
    pub lanes: Vec<LaneRow>,
    pub plan: Option<PlanUsage>,
    pub buckets: Buckets,
    pub models: Vec<ModelRow>,
    pub recent_counts: RecentCounts,
    pub recent_rev: u64,
    pub errors_5m: u32,
    pub last_error: Option<LastError>,
    pub read_seq: u64,
    pub events: Vec<EventRow>,
    pub path: PathView,
}

/// What one `copy` took from the live state under the mutex: plain copies only. A sample's
/// session and upstream id are shared strings, so copying the samples allocates nothing per
/// sample.
pub(crate) struct Taken {
    pub(crate) read_seq: u64,
    pub(crate) per_second: Vec<u32>,
    pub(crate) in_flight: Vec<InFlightRow>,
    pub(crate) recent: Vec<RecentRow>,
    pub(crate) lanes: HashMap<String, LaneStats>,
    pub(crate) models: HashMap<String, ModelSeries>,
    pub(crate) plan: Option<PlanUsage>,
    pub(crate) recent_rev: u64,
    pub(crate) errors_5m: u32,
    pub(crate) last_error: Option<LastError>,
}

impl Taken {
    /// Derives the lane rows, buckets, model rows and window counts, with no lock held.
    pub(crate) fn into_copy(
        self,
        started_ms: u64,
        now_ms: u64,
        lane_metas: &[LaneMeta],
        events: Vec<EventRow>,
        path: PathView,
    ) -> LiveCopy {
        let lanes = lane_metas
            .iter()
            .map(|meta| lane_row(meta, self.lanes.get(&meta.id)))
            .collect();
        LiveCopy {
            started_ms,
            read_seq: self.read_seq,
            per_second: self.per_second,
            in_flight: self.in_flight,
            recent: self.recent,
            lanes,
            plan: self.plan,
            buckets: stats::buckets(&self.models, now_ms),
            models: stats::model_rows(&self.models, now_ms),
            recent_counts: recent_counts::count(&self.models, now_ms),
            recent_rev: self.recent_rev,
            errors_5m: self.errors_5m,
            last_error: self.last_error,
            events,
            path,
        }
    }
}
