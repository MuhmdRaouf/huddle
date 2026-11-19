//! X81: the live first-token percentiles rank every request of the window together, and the
//! Overview reads them from the state instead of averaging the per-model rows.

use http_body_util::BodyExt;
use huddle_dashboard::PAGE;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_router::live::{Finish, LiveState, RequestStart};
use serde_json::Value;
use std::sync::Arc;

const OVERVIEW_JS: &str = include_str!("../../huddle-dashboard/src/dashboard/pages/overview.js");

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

fn request(live: &LiveState, at: u64, model: &str, lane: &str, ttft: Option<u64>) {
    let id = live.start(RequestStart {
        session: Some("s1".to_owned()),
        model: model.into(),
        lane: lane.into(),
        now_ms: at,
    });
    if let Some(ttft) = ttft {
        live.first_byte(id, at + ttft);
    }
    live.finish(
        id,
        Finish {
            status: 200,
            now_ms: at + ttft.unwrap_or(0) + 100,
            ..Finish::default()
        },
    );
}

fn dashboard_with(live: Arc<LiveState>) -> Dashboard {
    let enabled: Arc<dyn Fn() -> Vec<String> + Send + Sync> =
        Arc::new(|| vec!["zai".to_owned(), "anthropic".to_owned()]);
    Dashboard::new(live, DashboardInputs::default(), enabled)
}

#[tokio::test]
async fn x81_percentiles_are_over_every_request() {
    let now = now_ms();
    let live = Arc::new(LiveState::new(0));
    for n in 0..9u64 {
        request(&live, now - 60_000 + n, "glm-5.3", "zai", Some(100));
    }
    request(
        &live,
        now - 1000,
        "claude-opus-5-5",
        "anthropic",
        Some(5000),
    );
    let full = json_of(dashboard_with(live).state_answer().into_body()).await;
    assert_eq!(
        full["recent_counts"]["ttft_p50"], 100,
        "the p50 ranks the ten requests of both models together"
    );
    assert_eq!(
        full["recent_counts"]["ttft_p95"], 5000,
        "the p95 is the one slow request, not the count-weighted 590"
    );
}

#[tokio::test]
async fn x81_no_first_token_time_is_null() {
    let now = now_ms();
    let live = Arc::new(LiveState::new(0));
    request(&live, now - 1000, "glm-5.3", "zai", None);
    let full = json_of(dashboard_with(live).state_answer().into_body()).await;
    assert!(
        full["recent_counts"]["ttft_p50"].is_null() && full["recent_counts"]["ttft_p95"].is_null(),
        "a request without a first token leaves both percentiles unset"
    );
}

#[test]
fn x81_overview_reads_the_window_percentiles() {
    assert!(
        OVERVIEW_JS.contains("RCNT().ttft_p50"),
        "the live p50 reads the state's window percentile"
    );
    assert!(
        !OVERVIEW_JS.contains("wp=f=>"),
        "the weighted average of per-model rows is gone"
    );
    assert!(
        !OVERVIEW_JS.contains("b.p50||0"),
        "a bucket without a first-token time never draws as 0"
    );
    assert!(
        PAGE.contains("RCNT().ttft_p50"),
        "the joined page carries the read"
    );
}
