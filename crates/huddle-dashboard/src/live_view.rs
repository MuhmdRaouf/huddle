//! huddle-dashboard: the dashboard snapshot. The view types the page reads and the function that
//! shapes them from a copy of the live state and what the daemon knows about the machine.

use std::collections::BTreeMap;
use std::sync::Arc;

use huddle_catalog::providers::provider_by_id;
use huddle_sessions::{Session, SessionState, Worktree};

use huddle_router::answer_facts::PlanUsage;
use huddle_router::live::{LaneMeta, LiveCopy, LiveState};
use huddle_router::recent_counts::{self, RecentCounts};
use huddle_router::router_events::{EventRow, PathView};
use huddle_router::rows::{InFlightRow, LaneRow, LastError, RecentRow};
use huddle_router::stats::{Buckets, ModelRow};

use crate::quota::QuotaView;

/// Whether Claude Code points at this router.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Wiring {
    pub proxy: bool,
    pub ca: bool,
}

/// One delegated job, as the dashboard lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct JobRow {
    pub id: String,
    pub harness: String,
    pub repo: String,
    pub title: String,
    pub state: String,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub files: Option<u32>,
    pub add: Option<u64>,
    pub del: Option<u64>,
    pub why: Option<String>,
}

/// The wiring card's state: `Checking` until the first read lands, then `Ok` when Claude Code
/// points at the router with a CA that exists, else `Bad`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WiringState {
    #[default]
    Checking,
    Ok,
    Bad,
}

/// The wiring card as the page reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct WiringCard {
    pub state: WiringState,
    pub proxy: bool,
    pub ca: bool,
}

/// The router process's own load, as `ps` reports it; `None` before the first sample.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessUsage {
    pub cpu_pct: Option<f64>,
    pub rss_bytes: Option<u64>,
}

/// The parent and worker the router runs as, as the Router page shows them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Supervision {
    pub parent_pid: u32,
    pub worker_pid: u32,
    pub restarts: u32,
    /// How the last restarted worker ended, such as `signal 9`; empty before the first restart.
    pub last_restart: String,
}

/// What the session logs and git say about the machine.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct SessionsReading {
    pub sessions: Vec<Session>,
    pub worktrees: Vec<Worktree>,
}

/// What the live state cannot know: the process, its wiring, the lane list, the jobs and what
/// the daemon read from the machine. The plugin and harness pages arrive as built JSON: the
/// daemon owns their shape and the router only carries them.
#[derive(Debug, Clone, Default)]
pub struct SnapshotInputs {
    pub version: String,
    pub pid: u32,
    pub wiring: Wiring,
    pub wiring_state: WiringState,
    pub lanes: Vec<LaneMeta>,
    pub jobs: Vec<JobRow>,
    /// Open connections to the router.
    pub connections: usize,
    pub process: ProcessUsage,
    /// `None` for a router with no supervising parent.
    pub supervision: Option<Supervision>,
    /// The sessions and worktrees reading, shared with every snapshot built from it.
    pub machine: Arc<SessionsReading>,
    pub plugins: serde_json::Value,
    pub harnesses: serde_json::Value,
    pub hosts: Vec<String>,
    /// Each set-up provider's quota, as the quota fetcher last answered.
    pub quota: BTreeMap<String, QuotaView>,
    /// The settings files that do not parse now, config.toml first.
    pub config_faults: Vec<ConfigFaultView>,
}

/// A settings file that does not parse, as the dashboard shows it: typed fields and the one
/// sentence every surface shows. Never a byte of the file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfigFaultView {
    pub file: &'static str,
    pub line: Option<usize>,
    pub column: Option<usize>,
    /// `reduced` or `last_good`.
    pub mode: &'static str,
    pub sentence: String,
}

impl ConfigFaultView {
    pub fn of(fault: &huddle_config::fault::Fault, mode: huddle_config::fault::FaultMode) -> Self {
        ConfigFaultView {
            file: fault.file,
            line: fault.position.map(|position| position.line),
            column: fault.position.map(|position| position.column),
            mode: mode.name(),
            sentence: fault.sentence(Some(mode)),
        }
    }
}

/// The router card's counters.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RouterStats {
    /// Dashboard live feeds open now.
    pub viewers: usize,
    pub connections: usize,
    pub cpu_pct: Option<f64>,
    pub rss_bytes: Option<u64>,
    /// The parent and worker pids, restarts and last restart reason.
    pub supervision: Option<Supervision>,
    /// The last event lines, oldest first.
    pub events: Vec<EventRow>,
    /// The Anthropic path: ok, or failing since when and where.
    pub path: PathView,
}

/// The recent rows of a snapshot. A withheld list leaves the `recent` field out of the JSON,
/// as the slim form does; the counts derived from the rows stay.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
#[serde(transparent)]
pub struct Recent {
    rows: Vec<RecentRow>,
    #[serde(skip)]
    withheld: bool,
}

impl Recent {
    pub fn withhold(&mut self) {
        self.rows = Vec::new();
        self.withheld = true;
    }

    fn is_withheld(&self) -> bool {
        self.withheld
    }

    /// Keeps the rows created or changed after `rev`, in ring order. A `rev` above `current`, or
    /// a `rev` from another router (`other_boot`), is no position in this ring: the whole ring
    /// stays and the answer is true (a reset).
    pub fn keep_after(&mut self, rev: u64, current: u64, other_boot: bool) -> bool {
        if other_boot || rev > current {
            return true;
        }
        self.rows.retain(|row| row.rev > rev);
        false
    }
}

impl From<Vec<RecentRow>> for Recent {
    fn from(rows: Vec<RecentRow>) -> Self {
        Recent {
            rows,
            withheld: false,
        }
    }
}

impl std::ops::Deref for Recent {
    type Target = Vec<RecentRow>;

    fn deref(&self) -> &Vec<RecentRow> {
        &self.rows
    }
}

/// The dashboard's JSON: `GET /huddle-router/state` and each `snapshot` event.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Snapshot {
    /// Which live-state read built this snapshot; not part of the JSON.
    #[serde(skip)]
    pub read_seq: u64,
    pub version: String,
    pub pid: u32,
    pub started_ms: u64,
    pub now_ms: u64,
    pub wiring: WiringCard,
    pub router: RouterStats,
    /// Plan usage from the latest Anthropic answer that carried it.
    pub plan: Option<PlanUsage>,
    pub buckets: Buckets,
    /// Per-model rows over the last 15 minutes.
    pub models: Vec<ModelRow>,
    /// Requests started in each of the last 60 whole seconds, oldest first.
    pub per_second: Vec<u32>,
    pub errors_5m: u32,
    pub last_error: Option<LastError>,
    pub lanes: Vec<LaneRow>,
    #[serde(skip_serializing_if = "Recent::is_withheld")]
    pub recent: Recent,
    /// What pages derive from `recent`, present with or without the rows.
    pub recent_counts: RecentCounts,
    /// The newest `rev` in the ring; 0 while the ring is empty.
    pub recent_rev: u64,
    /// The asked-for `rev` is above `recent_rev`, so `recent` holds the whole ring.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recent_reset: bool,
    pub in_flight: Vec<InFlightRow>,
    pub jobs: Vec<JobRow>,
    /// `sessions` and `worktrees`, held by reference to the reading they came from.
    #[serde(flatten)]
    pub machine: MachineView,
    pub plugins: serde_json::Value,
    pub harnesses: serde_json::Value,
    pub hosts: Vec<String>,
    /// What each provider says is left of its plan or balance, by provider id.
    pub providers: BTreeMap<String, ProviderView>,
    /// The settings files that do not parse now; the page shows each sentence in its banner.
    pub config_faults: Vec<ConfigFaultView>,
}

/// The machine's part of a snapshot: the shared reading plus the ids of the sessions that
/// have a request in flight. The reading is never copied; a busy session is copied only
/// while the snapshot is written to JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineView {
    pub reading: Arc<SessionsReading>,
    pub working: Vec<String>,
    /// A live feed sends the reading in a `machine` event; a withheld view writes no fields.
    withheld: bool,
}

impl MachineView {
    /// Leaves `sessions` and `worktrees` out of the JSON and returns the reading they came from.
    pub fn withhold(&mut self) -> Arc<SessionsReading> {
        self.withheld = true;
        Arc::clone(&self.reading)
    }
}

/// One session a snapshot writes: the reading's session as it is, or a copy of it marked
/// working while one of its requests is in flight.
enum SessionView<'a> {
    Reading(&'a Session),
    WorkingCopy(Box<Session>),
}

impl serde::Serialize for SessionView<'_> {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Reading(session) => serde::Serialize::serialize(session, out),
            Self::WorkingCopy(session) => serde::Serialize::serialize(session, out),
        }
    }
}

impl serde::Serialize for MachineView {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        if self.withheld {
            return out.serialize_map(Some(0))?.end();
        }
        let sessions: Vec<SessionView> = self
            .reading
            .sessions
            .iter()
            .map(|session| {
                if self.working.iter().any(|id| id == &session.id) {
                    let mut copy = session.clone();
                    copy.state = SessionState::Working;
                    copy.state_since_ms = None;
                    SessionView::WorkingCopy(Box::new(copy))
                } else {
                    SessionView::Reading(session)
                }
            })
            .collect();
        let mut map = out.serialize_map(Some(2))?;
        map.serialize_entry("sessions", &sessions)?;
        map.serialize_entry("worktrees", &self.reading.worktrees)?;
        map.end()
    }
}

/// One provider as the Providers page reads it beyond its lane row.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ProviderView {
    pub quota: QuotaView,
    /// The provider's billing page, for a provider with no quota API to read.
    pub console_url: Option<&'static str>,
}

/// The live part is copied under the mutex; the rows derived from it and the inputs are
/// put together after it is released.
pub fn snapshot(live: &LiveState, now_ms: u64, inputs: &SnapshotInputs) -> Snapshot {
    let LiveCopy {
        started_ms,
        per_second,
        mut in_flight,
        recent,
        mut lanes,
        plan,
        buckets,
        models,
        recent_counts,
        recent_rev,
        errors_5m,
        last_error,
        read_seq,
        events,
        path,
    } = live.copy(now_ms, &inputs.lanes);
    in_flight.sort_by_key(|row| row.id);
    recent_counts::mark_lanes(&mut lanes, &recent, now_ms);
    Snapshot {
        read_seq,
        version: inputs.version.clone(),
        pid: inputs.pid,
        started_ms,
        now_ms,
        wiring: WiringCard {
            state: inputs.wiring_state,
            proxy: inputs.wiring.proxy,
            ca: inputs.wiring.ca,
        },
        router: RouterStats {
            viewers: live.viewers(),
            connections: inputs.connections,
            cpu_pct: inputs.process.cpu_pct,
            rss_bytes: inputs.process.rss_bytes,
            supervision: inputs.supervision.clone(),
            events,
            path,
        },
        plan,
        buckets,
        models,
        per_second,
        errors_5m,
        last_error,
        lanes,
        recent: Recent::from(recent),
        recent_counts,
        recent_rev,
        recent_reset: false,
        in_flight,
        jobs: inputs.jobs.clone(),
        machine: MachineView {
            reading: Arc::clone(&inputs.machine),
            working: Vec::new(),
            withheld: false,
        },
        plugins: inputs.plugins.clone(),
        harnesses: inputs.harnesses.clone(),
        hosts: inputs.hosts.clone(),
        providers: provider_views(&inputs.quota, plan),
        config_faults: inputs.config_faults.clone(),
    }
}

/// Each provider's quota, with Anthropic's read from the latest answer headers.
fn provider_views(
    quota: &BTreeMap<String, QuotaView>,
    plan: Option<PlanUsage>,
) -> BTreeMap<String, ProviderView> {
    let mut views: BTreeMap<String, ProviderView> = quota
        .iter()
        .map(|(id, quota)| {
            (
                id.clone(),
                ProviderView {
                    quota: quota.clone(),
                    console_url: provider_by_id(id).map(|p| p.billing_url),
                },
            )
        })
        .collect();
    let anthropic = match plan {
        Some(plan) => QuotaView::anthropic(
            (plan.five_hour_pct, plan.five_hour_reset_ms),
            (plan.week_pct, plan.week_reset_ms),
        ),
        None => QuotaView::anthropic((None, None), (None, None)),
    };
    views.insert(
        "anthropic".to_owned(),
        ProviderView {
            quota: anthropic,
            console_url: None,
        },
    );
    views
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_router::live::{Finish, RequestStart};

    const T0: u64 = 1_794_300_000_000;

    fn begin(live: &LiveState, lane: &str, model: &str, now_ms: u64) -> u64 {
        live.start(RequestStart {
            session: Some("cse_01JqXrugEVi7".into()),
            model: model.into(),
            lane: lane.into(),
            now_ms,
        })
    }

    fn end(status: u16, error: Option<&str>, now_ms: u64) -> Finish {
        Finish {
            status,
            error: error.map(str::to_string),
            now_ms,
            ..Finish::default()
        }
    }

    fn inputs(lanes: &[&str]) -> SnapshotInputs {
        SnapshotInputs {
            version: "0.0.2".into(),
            pid: 7,
            wiring: Wiring {
                proxy: true,
                ca: false,
            },
            wiring_state: WiringState::Bad,
            lanes: lanes
                .iter()
                .map(|id| LaneMeta {
                    id: (*id).into(),
                    name: (*id).into(),
                    enabled: true,
                    models: format!("{id}-*"),
                    setup: None,
                    key: None,
                })
                .collect(),
            jobs: Vec::new(),
            connections: 3,
            process: ProcessUsage {
                cpu_pct: Some(0.4),
                rss_bytes: Some(19_300_000),
            },
            ..SnapshotInputs::default()
        }
    }

    #[test]
    fn the_router_card_counts_open_feeds_and_connections() {
        let live = Arc::new(LiveState::new(T0));
        assert_eq!(snapshot(&live, T0, &inputs(&[])).router.viewers, 0);
        let first = live.viewer();
        let second = live.viewer();
        let router = snapshot(&live, T0, &inputs(&[])).router;
        assert_eq!((router.viewers, router.connections), (2, 3));
        assert_eq!(router.cpu_pct, Some(0.4));
        assert_eq!(router.rss_bytes, Some(19_300_000));
        drop(first);
        drop(second);
        assert_eq!(snapshot(&live, T0, &inputs(&[])).router.viewers, 0);
    }

    #[test]
    fn d5_anthropic_windows_say_not_reported_when_absent() {
        let live = LiveState::new(T0);
        let none = snapshot(&live, T0, &inputs(&[])).providers;
        let windows = &none["anthropic"].quota.windows;
        assert_eq!(windows.len(), 2);
        assert!(
            windows
                .iter()
                .all(|w| w.note.as_deref() == Some("not reported"))
        );
        assert!(
            windows
                .iter()
                .all(|w| w.used_pct.is_none() && w.resets_ms.is_none())
        );
    }

    #[test]
    fn d8_a_provider_without_a_quota_api_carries_its_console_link() {
        let live = LiveState::new(T0);
        let mut with = inputs(&[]);
        with.quota.insert(
            "qwen".to_owned(),
            QuotaView::anthropic((None, None), (None, None)),
        );
        let views = snapshot(&live, T0, &with).providers;
        assert_eq!(
            views["qwen"].console_url,
            huddle_catalog::providers::provider_by_id("qwen").map(|p| p.billing_url)
        );
        assert_eq!(views["anthropic"].console_url, None);
    }

    #[test]
    fn d5_anthropic_windows_carry_the_header_numbers() {
        let view = QuotaView::anthropic((Some(63), Some(1_794_303_600_000)), (None, None));
        assert_eq!(view.windows[0].name, "5 hours");
        assert_eq!(view.windows[0].used_pct, Some(63));
        assert_eq!(view.windows[0].note, None);
        assert_eq!(view.windows[1].note.as_deref(), Some("not reported"));
    }

    #[test]
    fn the_snapshot_serializes_to_the_contract() {
        let live = LiveState::new(T0);
        let id = begin(&live, "zai", "glm-5.3", T0 + 1000);
        live.finish(id, end(429, None, T0 + 1500));
        begin(&live, "anthropic", "claude-opus-5-5", T0 + 2000);
        let mut given = inputs(&["anthropic", "kimi"]);
        given.lanes[1].enabled = false;
        given.lanes[1].setup = Some("/huddle:kimi:setup".into());
        given.lanes[1].key = Some(false);
        given.jobs.push(JobRow {
            id: "j-7f3a".into(),
            harness: "opencode".into(),
            repo: "huddle".into(),
            title: "add lane tests".into(),
            state: "running".into(),
            started_ms: T0,
            ended_ms: None,
            files: None,
            add: None,
            del: None,
            why: None,
        });
        let json = serde_json::to_value(snapshot(&live, T0 + 3000, &given)).expect("serializes");

        let keys = |value: &serde_json::Value| -> Vec<String> {
            let mut keys: Vec<String> =
                value.as_object().expect("object").keys().cloned().collect();
            keys.sort();
            keys
        };
        let sorted = |names: &[&str]| -> Vec<String> {
            let mut names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
            names.sort();
            names
        };
        assert_eq!(
            keys(&json),
            sorted(&[
                "version",
                "pid",
                "started_ms",
                "now_ms",
                "wiring",
                "per_second",
                "errors_5m",
                "last_error",
                "lanes",
                "recent",
                "recent_counts",
                "recent_rev",
                "in_flight",
                "jobs",
                "router",
                "plan",
                "buckets",
                "models",
                "sessions",
                "worktrees",
                "plugins",
                "harnesses",
                "hosts",
                "providers",
                "config_faults"
            ])
        );
        assert_eq!(json["version"], "0.0.2");
        assert_eq!(json["pid"], 7);
        assert_eq!(json["started_ms"], T0);
        assert_eq!(json["now_ms"], T0 + 3000);
        assert_eq!(
            json["wiring"],
            serde_json::json!({"state": "bad", "proxy": true, "ca": false})
        );
        assert_eq!(
            keys(&json["last_error"]),
            sorted(&["at_ms", "lane", "model", "status", "reason"])
        );
        assert_eq!(json["last_error"]["reason"], "quota");
        assert_eq!(
            keys(&json["lanes"][0]),
            sorted(&[
                "id",
                "name",
                "enabled",
                "models",
                "setup",
                "key",
                "requests",
                "errors",
                "ttft_p50_ms",
                "ttft_p95_ms",
                "ttft_p50",
                "last",
                "tokens_in",
                "tokens_out",
                "quota_out",
                "causes"
            ])
        );
        assert!(json["lanes"][0]["key"].is_null());
        assert_eq!(json["lanes"][1]["key"], false);
        assert_eq!(json["lanes"][1]["setup"], "/huddle:kimi:setup");
        assert!(json["lanes"][1]["ttft_p50_ms"].is_null());
        assert_eq!(
            keys(&json["recent"][0]),
            sorted(&[
                "id",
                "rev",
                "at_ms",
                "session",
                "model",
                "lane",
                "status",
                "reason",
                "ttft_ms",
                "tokens_in",
                "tokens_out",
                "agent",
                "dur_ms",
                "router_ms",
                "conn",
                "dial_ms",
                "router_us",
                "cache_read",
                "cache_write",
                "stop",
                "upstream_id"
            ])
        );
        assert_eq!(json["recent"][0]["tokens_in"], 0);
        assert_eq!(
            keys(&json["in_flight"][0]),
            sorted(&[
                "id",
                "started_ms",
                "last_byte_ms",
                "session",
                "model",
                "lane",
                "agent"
            ])
        );
        assert_eq!(
            keys(&json["jobs"][0]),
            sorted(&[
                "id",
                "harness",
                "repo",
                "title",
                "state",
                "started_ms",
                "ended_ms",
                "files",
                "add",
                "del",
                "why"
            ])
        );
        assert_eq!(json["per_second"].as_array().expect("array").len(), 60);
    }
}
