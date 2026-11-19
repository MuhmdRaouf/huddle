//! X78: the 15 minute counts cover the whole window, however many requests it holds: they are
//! counted from the per-model samples, not from the 200-row ring.

use http_body_util::BodyExt;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_router::live::{Finish, LiveState, RequestStart};
use serde_json::Value;
use std::sync::Arc;

const MINUTE: u64 = 60 * 1000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn json_of(body: huddle_router::server::RespBody) -> Value {
    let body = body.collect().await.expect("body").to_bytes();
    serde_json::from_slice(&body).expect("json")
}

/// `(status, how many, minutes before now they started)` groups, finished through the live state.
fn dashboard_with(groups: &[(u16, usize, u64)]) -> Dashboard {
    let live = Arc::new(LiveState::new(0));
    let now = now_ms();
    for (status, count, minutes_ago) in groups {
        for i in 0..*count {
            let at = now - minutes_ago * MINUTE + i as u64;
            let id = live.start(RequestStart {
                session: Some("s1".to_owned()),
                model: "glm-5.3".into(),
                lane: "zai".into(),
                now_ms: at,
            });
            live.finish(
                id,
                Finish {
                    status: *status,
                    now_ms: at + 1,
                    ..Finish::default()
                },
            );
        }
    }
    let enabled: Arc<dyn Fn() -> Vec<String> + Send + Sync> = Arc::new(|| vec!["zai".to_owned()]);
    Dashboard::new(live, DashboardInputs::default(), enabled)
}

async fn counts(dashboard: &Dashboard) -> Value {
    json_of(dashboard.state_answer().into_body()).await["recent_counts"].clone()
}

#[tokio::test]
async fn x78_by_session_counts_past_the_ring() {
    let counts = counts(&dashboard_with(&[(200, 250, 5)])).await;
    assert_eq!(counts["by_session"]["s1"]["requests"], 250);
}

#[tokio::test]
async fn x78_failed_and_cancelled_count_past_the_ring() {
    let counts = counts(&dashboard_with(&[
        (529, 100, 8),
        (200, 150, 6),
        (499, 5, 4),
    ]))
    .await;
    assert_eq!(counts["failed_15m"], 100, "the 529 rows left the ring");
    assert_eq!(counts["cancelled_15m"], 5);
    assert_eq!(counts["by_session"]["s1"]["errors"], 100);
}

#[tokio::test]
async fn x78_a_request_older_than_the_window_is_not_counted() {
    let counts = counts(&dashboard_with(&[(200, 1, 20), (200, 1, 1)])).await;
    assert_eq!(counts["by_session"]["s1"]["requests"], 1);
}

#[test]
fn x78_a_request_just_inside_the_window_is_counted() {
    // A moment 1 s into a 30 s bucket: the chart window starts 29 s after `now - 15 min`.
    let now = 1_000_000_020_000u64 + 1000;
    let live = LiveState::new(0);
    let at = now - 14 * MINUTE - 59_000;
    let id = live.start(RequestStart {
        session: Some("s1".to_owned()),
        model: "glm-5.3".into(),
        lane: "zai".into(),
        now_ms: at,
    });
    live.finish(
        id,
        Finish {
            status: 200,
            now_ms: at + 1,
            ..Finish::default()
        },
    );
    let copy = live.copy(now, &[]);
    assert_eq!(copy.recent_counts.by_session["s1"].requests, 1);
}
