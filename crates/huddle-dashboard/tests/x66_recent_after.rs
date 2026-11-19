//! X66: `/state?recent_after=<rev>` and `/live?recent_after=<rev>` send only the recent rows
//! created or changed after `rev`.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_dashboard::live_view::SessionsReading;
use huddle_router::live::{Finish, LiveState, RequestStart};
use huddle_router::server::RespBody;
use hyper::StatusCode;
use serde_json::Value;

/// Runs a test body under an overall deadline of 10 s.
async fn within<T>(body: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), body)
        .await
        .expect("the test finishes within 10 s")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn request(live: &LiveState, upstream: Option<&str>) {
    let id = live.start(RequestStart {
        session: Some("s1".into()),
        model: "claude-opus-5-5".into(),
        lane: "anthropic".into(),
        now_ms: now_ms(),
    });
    live.finish(
        id,
        Finish {
            status: 200,
            now_ms: now_ms(),
            upstream_id: upstream.map(str::to_owned),
            ..Finish::default()
        },
    );
}

fn logged(request: &str) -> huddle_sessions::Session {
    huddle_sessions::Session {
        id: "s1".into(),
        title: String::new(),
        project: None,
        repo: None,
        worktree: None,
        cwd: None,
        branch: None,
        model: None,
        state: huddle_sessions::SessionState::YourTurn,
        started_ms: None,
        last_ms: None,
        state_since_ms: None,
        open_tasks: 0,
        question_tool: None,
        context_tokens: None,
        context_limit: 200_000,
        cache_ttl_ms: 300_000,
        last_request_ms: None,
        agents: Vec::new(),
        request_ids: vec![huddle_sessions::RequestTag {
            request_id: request.into(),
            agent_id: "a1".into(),
            usage: huddle_sessions::Usage {
                input: 10,
                cache_read: 20,
                cache_write: 30,
                output: 70,
            },
            stop: Some("end_turn".into()),
        }],
    }
}

fn rig() -> (Arc<Dashboard>, Arc<LiveState>) {
    rig_started(now_ms())
}

fn rig_started(started_ms: u64) -> (Arc<Dashboard>, Arc<LiveState>) {
    let live = Arc::new(LiveState::new(started_ms));
    let machine = Arc::new(SessionsReading {
        sessions: Vec::new(),
        worktrees: Vec::new(),
    });
    let inputs = DashboardInputs {
        sessions: Arc::new(move || Arc::clone(&machine)),
        ..DashboardInputs::default()
    };
    let dashboard = Dashboard::new(Arc::clone(&live), inputs, Arc::new(Vec::new));
    (Arc::new(dashboard), live)
}

async fn state(dashboard: &Dashboard, query: &str) -> (StatusCode, Value, usize) {
    let response = dashboard.state_for_query(Some(query)).await;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json, bytes.len())
}

fn ids(json: &Value) -> Vec<u64> {
    json["recent"]
        .as_array()
        .map(|rows| rows.iter().filter_map(|r| r["id"].as_u64()).collect())
        .unwrap_or_default()
}

/// Every frame the feed sends until it has been quiet for `quiet`, or for 10 s in all.
async fn frames(body: &mut RespBody, quiet: Duration) -> Vec<String> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline
        && let Ok(Some(Ok(frame))) = tokio::time::timeout(quiet, body.frame()).await
    {
        if let Ok(data) = frame.into_data() {
            out.push(String::from_utf8_lossy(&data).into_owned());
        }
    }
    out
}

fn data_of(frame: &str) -> Value {
    let data = frame.lines().find_map(|l| l.strip_prefix("data: "));
    serde_json::from_str(data.unwrap_or("null")).unwrap_or_default()
}

#[tokio::test]
async fn x66_recent_after_returns_only_newer_rows() {
    within(async {
        let (dashboard, live) = rig();
        for _ in 0..3 {
            request(&live, None);
        }
        let (_, full, full_bytes) = state(&dashboard, "").await;
        let rev = full["recent_rev"].as_u64().expect("recent_rev");
        assert_eq!(ids(&full).len(), 3);
        request(&live, None);
        let (status, next, next_bytes) = state(&dashboard, &format!("recent_after={rev}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&next), vec![4]);
        assert_eq!(next["recent_rev"].as_u64(), Some(rev + 1));
        assert!(next.get("recent_reset").is_none());
        assert!(next_bytes < full_bytes, "{next_bytes} against {full_bytes}");
        let (_, none, _) = state(&dashboard, &format!("recent_after={}", rev + 1)).await;
        assert!(ids(&none).is_empty());
    })
    .await
}

#[tokio::test]
async fn x66_a_credited_row_comes_back_with_a_new_rev() {
    within(async {
        let (dashboard, live) = rig();
        request(&live, Some("req_A"));
        request(&live, None);
        let (_, before, _) = state(&dashboard, "").await;
        let rev = before["recent_rev"].as_u64().expect("recent_rev");
        live.credit(&[logged("req_A")]);
        let (_, after, _) = state(&dashboard, &format!("recent_after={rev}")).await;
        assert_eq!(ids(&after), vec![1], "only the credited row");
        let row = &after["recent"][0];
        assert_eq!(row["agent"], "s1:a1");
        assert_eq!(row["tokens_out"], 70);
        assert!(after["recent_rev"].as_u64() > Some(rev));
        // Reading the sessions again changes nothing, so nothing is sent again.
        let newest = after["recent_rev"].as_u64().expect("recent_rev");
        live.credit(&[logged("req_A")]);
        let (_, again, _) = state(&dashboard, &format!("recent_after={newest}")).await;
        assert!(ids(&again).is_empty());
    })
    .await
}

#[tokio::test]
async fn x66_a_rev_above_the_current_one_resets() {
    within(async {
        let (dashboard, live) = rig();
        for _ in 0..3 {
            request(&live, None);
        }
        let (status, json, _) = state(&dashboard, "recent_after=9999").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&json).len(), 3, "the whole ring");
        assert_eq!(json["recent_reset"], true);
        assert_eq!(json["recent_rev"], 3);
    })
    .await
}

#[tokio::test]
async fn x66_a_bad_value_is_a_400() {
    within(async {
        let (dashboard, _live) = rig();
        for query in [
            "recent_after=",
            "recent_after=abc",
            "recent_after=-1",
            "recent_after=1.5",
            "recent_after=99999999999999999999999",
            "recent_after=1&boot=",
            "recent_after=1&boot=abc",
            "recent_after=1&boot=-5",
        ] {
            let (status, _, _) = state(&dashboard, query).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
            let response = dashboard.live_for_query(Some(query));
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        }
        let (status, json, _) = state(&dashboard, "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            json.get("recent").is_some(),
            "no param keeps the full answer"
        );
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x66_the_stream_sends_a_rows_event_after_the_snapshot() {
    within(async {
        let (dashboard, live) = rig();
        for _ in 0..3 {
            request(&live, None);
        }
        let mut feed = dashboard.live_for_query(Some("recent_after=1")).into_body();
        let seen = frames(&mut feed, Duration::from_millis(400)).await;
        let snapshot_at = seen
            .iter()
            .position(|f| f.starts_with("event: snapshot"))
            .expect("a snapshot event");
        let rows_at = seen
            .iter()
            .position(|f| f.starts_with("event: rows"))
            .expect("a rows event");
        assert!(rows_at > snapshot_at, "rows follow the snapshot");
        assert!(data_of(&seen[snapshot_at]).get("recent").is_none());
        let rows = data_of(&seen[rows_at]);
        assert_eq!(rows["rev"], 3);
        assert_eq!(rows["reset"], false);
        let sent: Vec<u64> = rows["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .filter_map(|r| r["id"].as_u64())
            .collect();
        assert_eq!(
            sent,
            vec![3, 2],
            "the rows with a rev above 1, newest first"
        );
        request(&live, None);
        let later = frames(&mut feed, Duration::from_millis(1500)).await;
        let more = later
            .iter()
            .find(|f| f.starts_with("event: rows"))
            .expect("a later rows event");
        assert_eq!(data_of(more)["rows"].as_array().map(Vec::len), Some(1));
        assert!(
            rows["rows"][0].get("rev").is_some(),
            "each row carries its rev"
        );
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x66_the_slim_event_is_still_written_once() {
    within(async {
        let (dashboard, live) = rig();
        request(&live, None);
        let mut first = dashboard.live_for_query(Some("recent_after=0")).into_body();
        let mut second = dashboard.live_for_query(Some("recent_after=0")).into_body();
        let a = frames(&mut first, Duration::from_millis(400)).await;
        let b = frames(&mut second, Duration::from_millis(400)).await;
        let snap = |seen: &[String]| {
            seen.iter()
                .find(|f| f.starts_with("event: snapshot"))
                .cloned()
                .expect("a snapshot event")
        };
        let (sa, _) = (snap(&a), snap(&b));
        assert!(data_of(&sa).get("recent").is_none());
        assert!(data_of(&sa).get("recent_rev").is_some());
        assert!(sa.len() < 12_000, "{} bytes", sa.len());
        // A feed that did not ask for rows sends none.
        let mut plain = dashboard.live_for_query(Some("recent=0")).into_body();
        let seen = frames(&mut plain, Duration::from_millis(400)).await;
        assert!(!seen.iter().any(|f| f.starts_with("event: rows")));
        // A change reaches both feeds as the one event the hub wrote.
        request(&live, None);
        let a = frames(&mut first, Duration::from_millis(1500)).await;
        let b = frames(&mut second, Duration::from_millis(1500)).await;
        let shared = a
            .iter()
            .filter(|f| f.starts_with("event: snapshot"))
            .any(|f| b.contains(f));
        assert!(shared, "both feeds read the same snapshot bytes");
    })
    .await
}

#[tokio::test]
async fn x66_another_router_start_resets_even_below_the_current_rev() {
    within(async {
        // A new router that has already passed the client's rev: only the start time tells.
        let (dashboard, live) = rig_started(5_000);
        for _ in 0..5 {
            request(&live, None);
        }
        let (_, other, _) = state(&dashboard, "recent_after=2&boot=999").await;
        assert_eq!(other["recent_reset"], true);
        assert_eq!(ids(&other).len(), 5, "the whole ring");
        let (_, same, _) = state(&dashboard, "recent_after=2&boot=5000").await;
        assert!(same.get("recent_reset").is_none());
        assert_eq!(ids(&same).len(), 3, "the same router sends the delta");
        let mut feed = dashboard
            .live_for_query(Some("recent_after=2&boot=999"))
            .into_body();
        let seen = frames(&mut feed, Duration::from_millis(400)).await;
        let rows = seen
            .iter()
            .find(|f| f.starts_with("event: rows"))
            .map(|f| data_of(f))
            .expect("a rows event");
        assert_eq!(rows["reset"], true);
        assert_eq!(rows["rows"].as_array().map(Vec::len), Some(5));
    })
    .await
}
