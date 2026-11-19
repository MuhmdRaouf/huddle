//! X9: a cancelled request (499) is an error nowhere, and every per-session count uses the
//! same 15 minute window as the window counts.

use http_body_util::BodyExt;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_router::live::{Finish, LiveState, RequestStart};
use serde_json::Value;
use std::sync::Arc;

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

fn dashboard_with(started_at: &[u64], statuses: &[(u16, Option<&str>)]) -> Dashboard {
    let live = Arc::new(LiveState::new(0));
    for (at, (status, error)) in started_at.iter().zip(statuses) {
        let id = live.start(RequestStart {
            session: Some("s1".to_owned()),
            model: "glm-5.3".into(),
            lane: "zai".into(),
            now_ms: *at,
        });
        live.finish(
            id,
            Finish {
                status: *status,
                error: error.map(str::to_owned),
                now_ms: at + 5,
                ..Finish::default()
            },
        );
    }
    let enabled: Arc<dyn Fn() -> Vec<String> + Send + Sync> = Arc::new(|| vec!["zai".to_owned()]);
    Dashboard::new(live, DashboardInputs::default(), enabled)
}

#[tokio::test]
async fn x9_failed_15m_leaves_out_a_cancelled_request() {
    let now = now_ms();
    let started_at = [now - 3000, now - 2000, now - 1000];
    let statuses = [(200, None), (499, None), (529, Some("overloaded"))];
    let dashboard = dashboard_with(&started_at, &statuses);
    let full = json_of(dashboard.state_answer().into_body()).await;
    assert_eq!(full["recent_counts"]["failed_15m"], 1, "only the 529 fails");
    assert_eq!(full["recent_counts"]["cancelled_15m"], 1, "the 499 cancels");
}

#[tokio::test]
async fn x9_by_session_counts_only_the_window() {
    let now = now_ms();
    let minute: u64 = 60 * 1000;
    let started_at = [now - 20 * minute, now - minute];
    let statuses = [(200, None), (200, None)];
    let dashboard = dashboard_with(&started_at, &statuses);
    let full = json_of(dashboard.state_answer().into_body()).await;
    assert_eq!(
        full["recent_counts"]["by_session"]["s1"]["requests"], 1,
        "the row outside the 15 minute window adds nothing"
    );
}
