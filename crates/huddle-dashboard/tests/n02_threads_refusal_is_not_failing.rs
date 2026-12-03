//! N02: a message-threads refusal is a request on the dashboard, never an error: no error count,
//! no failure cause and no failed request in the Requests badge, so its provider never fails.

use http_body_util::BodyExt;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_router::live::{Finish, LiveState, RequestStart};
use huddle_router::refusal::{REFUSAL_STATUS, THREADS_BETA_ERROR};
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

fn dashboard_with(finished: &[(u64, u16, Option<&str>)]) -> Dashboard {
    let live = Arc::new(LiveState::new(0));
    for (at, status, error) in finished {
        let id = live.start(RequestStart {
            session: Some("s1".to_owned()),
            model: "glm-5.3-flash".into(),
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

/// Every number under a key named `err` or `errors`, wherever it sits in the answer.
fn error_counts(value: &Value, out: &mut Vec<(String, u64)>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if (key == "err" || key == "errors")
                    && let Some(n) = inner.as_u64()
                {
                    out.push((key.clone(), n));
                }
                error_counts(inner, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| error_counts(item, out)),
        _ => {}
    }
}

#[tokio::test]
async fn n02_a_threads_refusal_never_makes_a_provider_fail() {
    let now = now_ms();
    let dashboard = dashboard_with(&[
        (now - 2000, REFUSAL_STATUS, Some(THREADS_BETA_ERROR)),
        (now - 1000, 200, None),
    ]);
    let full = json_of(dashboard.state_answer().into_body()).await;
    assert_eq!(full["recent_counts"]["failed_15m"], 0, "the Requests badge");
    assert_eq!(full["recent_counts"]["by_session"]["s1"]["requests"], 2);
    assert_eq!(full["recent_counts"]["by_session"]["s1"]["errors"], 0);
    assert_eq!(full["errors_5m"], 0);
    let lane = full["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .find(|lane| lane["id"] == "zai")
        .expect("zai lane");
    assert_eq!(lane["requests"], 2);
    assert_eq!(lane["errors"], 0);
    assert_eq!(lane["causes"], serde_json::json!([]));
    let mut counts = Vec::new();
    error_counts(&full, &mut counts);
    assert!(!counts.is_empty(), "the answer carries error counts");
    assert!(counts.iter().all(|(_, n)| *n == 0), "{counts:?}");
}

#[tokio::test]
async fn n02_another_400_still_fails_the_provider() {
    let now = now_ms();
    let dashboard = dashboard_with(&[(now - 1000, REFUSAL_STATUS, Some("no key"))]);
    let full = json_of(dashboard.state_answer().into_body()).await;
    assert_eq!(full["recent_counts"]["failed_15m"], 1);
    assert_eq!(full["errors_5m"], 1);
}
