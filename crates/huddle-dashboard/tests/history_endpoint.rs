use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use huddle_catalog::prices::{TokenCounts, cost_usd};
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_history::{History, Row};
use huddle_router::live::LiveState;
use huddle_router::server::{
    EntryCtx, Handler, ServerLimits, anthropic_error, bind, entry_handler, serve,
};
use huddle_testkit::temp_home::TempHome;
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const HOST: &str = "hub.raouf.me";
const MIN: u64 = 60_000;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct Rig {
    port: u16,
    opened: Arc<AtomicUsize>,
    _home: TempHome,
}

fn row(at_ms: u64, model: &str, lane: &str, status: u16) -> Row {
    Row {
        at_ms,
        model: model.into(),
        lane: lane.into(),
        status,
        dur_ms: 50,
        ..Row::default()
    }
}

/// A claude row (2M in, 1M of it cache read, 100k out) and a glm row (1M in, 1M out) in
/// the last minutes, plus an old and an unknown-usage row.
fn seed(db: &Path) {
    let t = now();
    let mut claude = row(t - 2 * MIN, "claude-opus-5-5", "anthropic", 200);
    claude.session = Some("s1".into());
    claude.project = Some("/work/a b".into());
    claude.tokens_in = Some(2_000_000);
    claude.cache_read = Some(1_000_000);
    claude.cache_write = Some(0);
    claude.tokens_out = Some(100_000);
    claude.ttft_ms = Some(300);
    let mut glm = row(t - MIN, "glm-5.3", "zai", 200);
    glm.session = Some("s2".into());
    glm.tokens_in = Some(1_000_000);
    glm.cache_read = Some(0);
    glm.cache_write = Some(0);
    glm.tokens_out = Some(1_000_000);
    let failed = row(t - 3 * MIN, "glm-5.3", "zai", 500);
    let old = row(t - 3 * 86_400_000, "glm-5.3", "zai", 200);
    History::open(db)
        .expect("open")
        .insert(&[claude, glm, failed, old])
        .expect("insert");
}

async fn rig(with_db: bool) -> Rig {
    rig_seeded(|db| {
        if with_db {
            seed(db);
        }
    })
    .await
}

async fn rig_seeded(fill: impl FnOnce(&Path)) -> Rig {
    let home = TempHome::new();
    let db = home.root().join("huddle.db");
    fill(&db);
    let opened = Arc::new(AtomicUsize::new(0));
    let inputs = DashboardInputs {
        history: {
            let (db, opened) = (db.clone(), opened.clone());
            Arc::new(move || {
                opened.fetch_add(1, Ordering::SeqCst);
                db.exists().then(|| History::open(&db).ok()).flatten()
            })
        },
        ..DashboardInputs::default()
    };
    let listener = bind(0).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let providers: Arc<dyn Fn() -> Vec<String> + Send + Sync> = Arc::new(Vec::new);
    let dashboard = Dashboard::new(Arc::new(LiveState::new(0)), inputs, providers.clone());
    let refuse: Handler = Arc::new(|_req: Request<Incoming>| {
        Box::pin(async move { anthropic_error(StatusCode::IM_A_TEAPOT, "x", "forwarded") })
    });
    let handler = entry_handler(Arc::new(EntryCtx {
        port: Some(port),
        connect: refuse.clone(),
        forward: refuse,
        providers,
        fds: Arc::default(),
        history: None,
        admin: Some(Arc::new(dashboard).handler()),
        dashboard_hosts: Arc::new(|| vec![HOST.to_string()]),
        config_faults: Arc::new(Vec::new),
    }));
    let (_tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        serve(listener, handler, ServerLimits::default(), rx)
            .await
            .expect("serve")
    });
    Rig {
        port,
        opened,
        _home: home,
    }
}

async fn get(port: u16, path: &str, host: &str) -> (String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let host = if host == "127.0.0.1" {
        format!("127.0.0.1:{port}")
    } else {
        host.to_string()
    };
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.expect("write");
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text.lines().next().unwrap_or("").to_string();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

async fn json(rig: &Rig, query: &str) -> Value {
    let (status, body) = get(
        rig.port,
        &format!("/huddle-router/history?{query}"),
        "127.0.0.1",
    )
    .await;
    assert!(status.contains("200"), "{query}: {status} {body}");
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{query}: {e}: {body}"))
}

fn opus_cost() -> f64 {
    cost_usd(
        "claude-opus-5-5",
        &TokenCounts {
            input: 1_000_000,
            output: 100_000,
            cache_read: 1_000_000,
            cache_write: 0,
            cache_write_1h: 0,
        },
    )
}

#[tokio::test]
async fn t6_buckets_carry_cost_and_the_price_dates() {
    let rig = rig(true).await;
    let v = json(&rig, "view=buckets&range=15m").await;
    assert_eq!(v["width_ms"], 30_000);
    assert!(v["prices_retrieved"].is_string() && v["claude_prices_retrieved"].is_string());
    let buckets = v["buckets"].as_array().expect("buckets");
    assert_eq!(buckets.len(), 3);
    let glm = buckets
        .iter()
        .find(|b| b["model"] == "glm-5.3" && b["err"] == 0)
        .expect("glm");
    assert!((glm["cost_usd"].as_f64().unwrap_or(0.0) - 5.8).abs() < 1e-9);
    let claude = buckets
        .iter()
        .find(|b| b["model"] == "claude-opus-5-5")
        .expect("claude");
    assert!((claude["cost_usd"].as_f64().unwrap_or(0.0) - opus_cost()).abs() < 1e-9);
    assert_eq!(claude["ttft_p50"], 300);
}

#[tokio::test]
async fn j1_totals_carry_row_level_ttft_per_key_and_for_all_rows() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&by=model&range=15m").await;
    let totals = v["totals"].as_array().expect("totals");
    let claude = totals
        .iter()
        .find(|t| t["key"] == "claude-opus-5-5")
        .expect("claude");
    assert_eq!(
        (&claude["ttft_p50"], &claude["ttft_p95"]),
        (&Value::from(300), &Value::from(300))
    );
    let glm = totals.iter().find(|t| t["key"] == "glm-5.3").expect("glm");
    assert!(glm["ttft_p50"].is_null() && glm["ttft_p95"].is_null());
    assert_eq!(
        (&v["ttft_p50"], &v["ttft_p95"]),
        (&Value::from(300), &Value::from(300))
    );
    let lanes = json(&rig, "view=totals&by=lane&range=15m").await;
    assert_eq!(lanes["ttft_p95"], 300);
}

#[tokio::test]
async fn x82_the_totals_row_has_row_level_percentiles() {
    let rig = rig_seeded(|db| {
        let t30 = now() / 30_000 * 30_000;
        let mut rows = Vec::new();
        // The 20 rows of bucket b (b+1 buckets back, so every row sits in the past) hold
        // the ttft values 1000+100b..1019+100b: each bucket's own p95 is 1018+100b, so the
        // worst bucket shows 1418, while the p95 of all 100 rows is 1414.
        for b in 0..5u64 {
            for j in 0..20u64 {
                let mut r = row(t30 - (b + 1) * 30_000 + 100 * j, "glm-5.3", "zai", 200);
                r.ttft_ms = Some(1_000 + 100 * b + j);
                rows.push(r);
            }
        }
        History::open(db)
            .expect("open")
            .insert(&rows)
            .expect("insert");
    })
    .await;
    let v = json(&rig, "view=totals&by=lane&range=15m").await;
    let totals = v["totals"].as_array().expect("totals");
    let zai = totals.iter().find(|t| t["key"] == "zai").expect("zai");
    assert_eq!(zai["ttft_p95"], 1_414);
    assert_eq!(zai["ttft_p50"], 1_209);
    let b = json(&rig, "view=buckets&range=15m").await;
    let worst = b["buckets"]
        .as_array()
        .expect("buckets")
        .iter()
        .filter_map(|x| x["ttft_p95"].as_u64())
        .max()
        .expect("bucket p95");
    assert_eq!(worst, 1_418);
    assert_ne!(zai["ttft_p95"], worst);
}

#[tokio::test]
async fn t6_range_widths_follow_the_range() {
    let rig = rig(true).await;
    for (range, width) in [
        ("15m", 30_000u64),
        ("1h", 60_000),
        ("24h", 900_000),
        ("7d", 7_200_000),
        ("30d", 43_200_000),
        ("90d", 86_400_000),
    ] {
        let v = json(&rig, &format!("view=buckets&range={range}")).await;
        assert_eq!(v["width_ms"], width, "{range}");
        assert_eq!(v["range"], range);
    }
    for (range, requests) in [("24h", 3), ("7d", 4)] {
        let v = json(&rig, &format!("view=buckets&range={range}")).await;
        let n: u64 = v["buckets"]
            .as_array()
            .map(|all| all.iter().filter_map(|b| b["n"].as_u64()).sum())
            .unwrap_or(0);
        assert_eq!(n, requests, "{range}");
    }
}

#[tokio::test]
async fn t6_totals_price_each_group_and_flag_api_equivalent() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&range=24h&by=lane").await;
    let rows = v["totals"].as_array().expect("totals");
    let anthropic = rows
        .iter()
        .find(|r| r["key"] == "anthropic")
        .expect("anthropic");
    assert_eq!(anthropic["api_equivalent"], true);
    assert!((anthropic["cost_usd"].as_f64().unwrap_or(0.0) - opus_cost()).abs() < 1e-9);
    let zai = rows.iter().find(|r| r["key"] == "zai").expect("zai");
    assert_eq!(zai["api_equivalent"], false);
    assert!((zai["cost_usd"].as_f64().unwrap_or(0.0) - 5.8).abs() < 1e-9);
    assert_eq!(zai["n"], 2);
    assert_eq!(zai["err"], 1);
    assert_eq!(zai["models"][0]["model"], "glm-5.3");
    for by in ["session", "project", "model", "day"] {
        let v = json(&rig, &format!("view=totals&by={by}")).await;
        assert_eq!(v["by"], by);
    }
}

#[tokio::test]
async fn t6_search_filters_pages_and_prices_rows() {
    let rig = rig(true).await;
    let all = json(&rig, "view=search&range=24h").await;
    assert_eq!(all["total"], 3);
    let rows = all["rows"].as_array().expect("rows");
    assert_eq!(rows[0]["model"], "glm-5.3", "newest first");
    assert!((rows[0]["cost_usd"].as_f64().unwrap_or(0.0) - 5.8).abs() < 1e-9);
    assert_eq!(rows[1]["model"], "claude-opus-5-5");
    assert!((rows[1]["cost_usd"].as_f64().unwrap_or(0.0) - opus_cost()).abs() < 1e-9);
    assert!(rows[2]["cost_usd"].is_null(), "unknown usage has no cost");
    assert!(rows[2]["session"].is_null());

    let errors = json(&rig, "view=search&status=error").await;
    assert_eq!(errors["total"], 1);
    let ok = json(&rig, "view=search&status=ok&lane=zai").await;
    assert_eq!(ok["total"], 1);
    let by_project = json(&rig, "view=search&project=%2Fwork%2Fa%20b").await;
    assert_eq!(by_project["total"], 1);
    let by_session = json(&rig, "view=search&session=s2&model=glm-5.3").await;
    assert_eq!(by_session["total"], 1);
    let week = json(&rig, "view=search&range=7d").await;
    assert_eq!(week["total"], 4);

    let page = json(&rig, "view=search&limit=1&offset=1").await;
    assert_eq!(page["rows"].as_array().map(Vec::len), Some(1));
    assert_eq!(page["rows"][0]["model"], "claude-opus-5-5");
    assert_eq!(page["total"], 3);
    let capped = json(&rig, "view=search&limit=9999").await;
    assert_eq!(capped["limit"], 500);
}

#[tokio::test]
async fn t6_bad_parameters_are_400_and_an_unknown_view_404() {
    let rig = rig(true).await;
    for query in [
        "view=totals&by=colour",
        "view=buckets&range=5y",
        "view=search&status=maybe",
        "view=search&limit=abc",
        "view=search&offset=-1",
        "range=24h",
    ] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert_eq!(body.trim().lines().count(), 1, "{query}: one-line reason");
    }
    let (status, _) = get(rig.port, "/huddle-router/history?view=nope", "127.0.0.1").await;
    assert!(status.contains("404"), "{status}");
}

#[tokio::test]
async fn x213_an_unknown_key_is_a_400_on_every_view() {
    let rig = rig(true).await;
    for view in ["buckets", "totals", "search", "meta"] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?view={view}&zzcanary=1"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{view}: {status}");
        assert!(!body.contains("zzcanary"), "{view}: {body}");
        assert_eq!(body.trim(), "unknown key", "{view}");
    }
}

#[tokio::test]
async fn x213_a_repeated_single_key_is_a_400() {
    let rig = rig(true).await;
    for (query, key) in [
        ("view=buckets&range=1h&range=24h", "range"),
        ("view=buckets&session=s1&session=s2", "session"),
        ("view=totals&by=model&by=lane", "by"),
        ("view=meta&tz_offset_min=0&tz_offset_min=0", "tz_offset_min"),
        ("view=search&limit=1&limit=2", "limit"),
        ("view=search&sort=at&sort=-at", "sort"),
        ("view=search&dur=1..2&dur=5..6", "dur"),
        ("view=search&q=&q=", "q"),
        ("view=search&from=1&from=2&to=3", "from"),
        ("view=search&view=search", "view"),
    ] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert_eq!(body.trim(), format!("{key} must be given once"), "{query}");
    }
}

#[tokio::test]
async fn x213_the_multi_valued_filters_still_repeat() {
    let rig = rig(true).await;
    json(
        &rig,
        "view=search&model=a&model=b&-lane=c&status=ok&status=error",
    )
    .await;
    json(
        &rig,
        "view=search&session=a&session=b&agent=c&agent=d&project=e&project=f&reason=g&reason=h&-model=i&-model=j",
    )
    .await;
}

#[tokio::test]
async fn t6_a_missing_database_answers_empty_results() {
    let rig = rig(false).await;
    let b = json(&rig, "view=buckets").await;
    assert_eq!(b["buckets"].as_array().map(Vec::len), Some(0));
    let t = json(&rig, "view=totals&by=model").await;
    assert_eq!(t["totals"].as_array().map(Vec::len), Some(0));
    let s = json(&rig, "view=search").await;
    assert_eq!(s["total"], 0);
    assert_eq!(s["rows"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn t6_a_dashboard_host_may_read_it_and_another_host_is_refused() {
    let rig = rig(true).await;
    let path = "/huddle-router/history?view=search";
    let (status, _) = get(rig.port, path, HOST).await;
    assert!(status.contains("200"), "{status}");
    let (status, _) = get(rig.port, path, "evil.example").await;
    assert!(status.contains("421"), "{status}");
    assert_eq!(
        rig.opened.load(Ordering::SeqCst),
        1,
        "the refused host opened nothing"
    );
}

#[tokio::test]
async fn t6_the_database_is_not_opened_until_a_history_request_comes() {
    let rig = rig(true).await;
    for path in ["/", "/huddle-router/state", "/huddle-router/health"] {
        let _ = get(rig.port, path, "127.0.0.1").await;
    }
    assert_eq!(rig.opened.load(Ordering::SeqCst), 0);
    let _ = json(&rig, "view=search").await;
    assert_eq!(rig.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn t6_the_answer_holds_no_prompt_key_or_header_value() {
    let rig = rig(true).await;
    let (_, body) = get(rig.port, "/huddle-router/history?view=search", "127.0.0.1").await;
    let v: Value = serde_json::from_str(&body).expect("json");
    let keys: Vec<&String> = v["rows"][0].as_object().expect("row").keys().collect();
    for key in keys {
        assert!(
            !["prompt", "key", "authorization", "header", "body"]
                .iter()
                .any(|bad| key.contains(bad)),
            "{key}"
        );
    }
}

#[tokio::test]
async fn t9_buckets_narrow_to_a_session_or_a_project() {
    let rig = rig(true).await;
    let n = |v: &Value| -> u64 {
        v["buckets"]
            .as_array()
            .map(|all| all.iter().filter_map(|b| b["n"].as_u64()).sum())
            .unwrap_or(0)
    };
    let all = json(&rig, "view=buckets&range=30d").await;
    let s1 = json(&rig, "view=buckets&range=30d&session=s1").await;
    let proj = json(&rig, "view=buckets&range=30d&project=%2Fwork%2Fa%20b").await;
    let none = json(&rig, "view=buckets&range=30d&session=zzz").await;
    assert_eq!((n(&all), n(&s1), n(&proj), n(&none)), (4, 1, 1, 0));
    assert_eq!(s1["buckets"][0]["model"], "claude-opus-5-5");
}

#[tokio::test]
async fn d11_totals_flag_unpriced_models_and_price_cache_savings() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&range=24h&by=day").await;
    let day = v["totals"][0].as_object().expect("a day");
    let saved = huddle_catalog::prices::price_of("claude-opus-5-5")
        .map(|p| p.input - p.cache_read)
        .unwrap_or(0.0);
    assert!((day["cache_saved_usd"].as_f64().unwrap_or(-1.0) - saved).abs() < 1e-9);
    let models = day["models"].as_array().expect("models");
    let opus = models
        .iter()
        .find(|m| m["model"] == "claude-opus-5-5")
        .expect("opus");
    assert_eq!(opus["priced"], true);
    assert!((opus["cache_saved_usd"].as_f64().unwrap_or(-1.0) - saved).abs() < 1e-9);
    let glm = models
        .iter()
        .find(|m| m["model"] == "glm-5.3")
        .expect("glm");
    assert_eq!(glm["cache_saved_usd"], 0.0);
    assert_eq!(day["priced"], true);
}

#[tokio::test]
async fn x73_totals_count_the_requests_and_tokens_they_could_not_price() {
    let rig = rig_seeded(|db| {
        let t = now();
        let mut opus = row(t - MIN, "claude-opus-5-5", "anthropic", 200);
        opus.session = Some("s1".into());
        opus.project = Some("/work/a".into());
        opus.tokens_in = Some(1_000_000);
        opus.cache_read = Some(0);
        opus.cache_write = Some(0);
        opus.tokens_out = Some(100_000);
        let mut unlisted = row(t - MIN, "claude-unlisted-9-9", "anthropic", 200);
        unlisted.session = Some("s1".into());
        unlisted.project = Some("/work/a".into());
        unlisted.tokens_in = Some(1_000);
        unlisted.cache_read = Some(0);
        unlisted.cache_write = Some(0);
        unlisted.tokens_out = Some(500);
        History::open(db)
            .expect("open")
            .insert(&[opus, unlisted])
            .expect("insert");
    })
    .await;
    let project = json(&rig, "view=totals&range=24h&by=project").await;
    let proj = project["totals"][0].as_object().expect("a project row");
    assert_eq!(proj["n"], 2);
    assert_eq!(proj["unpriced_n"], 1);
    assert_eq!(proj["unpriced_tokens"], 1500);
    assert_eq!(proj["priced"], false);
    let models = json(&rig, "view=totals&range=24h&by=model").await;
    let rows = models["totals"].as_array().expect("model rows");
    let opus = rows
        .iter()
        .find(|t| t["key"] == "claude-opus-5-5")
        .expect("opus row");
    assert_eq!(opus["unpriced_n"], 0);
    assert_eq!(opus["unpriced_tokens"], 0);
}

#[tokio::test]
async fn x73_a_fully_priced_row_says_zero() {
    let rig = rig(true).await;
    let models = json(&rig, "view=totals&range=24h&by=model").await;
    let glm = models["totals"]
        .as_array()
        .expect("model rows")
        .iter()
        .find(|t| t["key"] == "glm-5.3")
        .expect("glm row");
    assert_eq!(glm["unpriced_n"], 0);
    assert_eq!(glm["unpriced_tokens"], 0);
}

#[tokio::test]
async fn c1_totals_by_reason_count_each_provider_and_cause() {
    let rig = rig(true).await;
    let t = now();
    let mut quota = row(t - MIN, "glm-5.3", "zai", 429);
    quota.reason = Some("quota".into());
    let busy = row(t - MIN, "claude-opus-5-5", "anthropic", 529);
    let left = row(t - MIN, "glm-5.3", "zai", 499);
    History::open(&rig._home.root().join("huddle.db"))
        .expect("open")
        .insert(&[quota.clone(), quota, busy, left])
        .expect("insert");
    let v = json(&rig, "view=totals&by=reason&range=1h").await;
    assert_eq!(v["by"], "reason");
    let rows = v["totals"].as_array().expect("totals");
    let find = |lane: &str, status: u64| {
        rows.iter()
            .find(|r| r["lane"] == lane && r["status"] == status)
            .unwrap_or_else(|| panic!("no {lane} {status} in {v}"))
    };
    let quota = find("zai", 429);
    assert_eq!(quota["reason"], "quota");
    assert_eq!(quota["n"], 2);
    assert_eq!(find("anthropic", 529)["n"], 1);
    assert!(find("anthropic", 529)["reason"].is_null());
    assert_eq!(find("zai", 500)["n"], 1);
    assert!(
        rows.iter()
            .all(|r| r["status"] != 200 && r["status"] != 499),
        "only errors: {v}"
    );
}

#[tokio::test]
async fn k3_session_totals_slim_has_no_models() {
    let rig = rig(true).await;
    let full = json(&rig, "view=totals&by=session&range=30d").await;
    let slim = json(&rig, "view=totals&by=session&range=30d&models=0").await;
    let (full, slim) = (
        full["totals"].as_array().expect("full"),
        slim["totals"].as_array().expect("slim"),
    );
    assert_eq!(full.len(), slim.len());
    for (f, s) in full.iter().zip(slim) {
        let mut f = f.as_object().expect("row").clone();
        assert!(f.remove("models").is_some(), "the full row has models");
        assert_eq!(&serde_json::Value::Object(f), s, "same numbers, no models");
    }
}

#[tokio::test]
async fn k3_session_totals_default_is_unchanged() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&by=session&range=30d").await;
    let row = v["totals"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["key"] == "s1"))
        .expect("s1");
    assert_eq!(row["models"][0]["model"], "claude-opus-5-5");
    let explicit = json(&rig, "view=totals&by=session&range=30d&models=1").await;
    assert_eq!(explicit["totals"], v["totals"]);
}

#[tokio::test]
async fn k3_one_session_answers_with_its_models() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&by=session&range=30d&session=s1").await;
    let rows = v["totals"].as_array().expect("totals");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "s1");
    assert_eq!(rows[0]["models"][0]["model"], "claude-opus-5-5");
}

#[tokio::test]
async fn l27_the_sessions_list_keeps_only_the_named_ids() {
    let rig = rig(true).await;
    let v = json(&rig, "view=totals&by=session&range=30d&sessions=s2,gone").await;
    let keys: Vec<&str> = v["totals"]
        .as_array()
        .expect("totals")
        .iter()
        .filter_map(|r| r["key"].as_str())
        .collect();
    assert_eq!(keys, vec!["s2"]);
}

#[tokio::test]
async fn l27_one_project_totals_answer_only_that_project() {
    let rig = rig(true).await;
    let v = json(
        &rig,
        "view=totals&by=project&range=30d&project=%2Fwork%2Fa%20b",
    )
    .await;
    let rows = v["totals"].as_array().expect("totals");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0]["key"].as_str(), rows[0]["n"].as_u64()),
        (Some("/work/a b"), Some(1))
    );
}

const DAY: u64 = 86_400_000;

/// A rig whose only row is one request at 23:30 UTC on a day three days back; also the
/// start of that day.
async fn late_evening_rig() -> (Rig, u64) {
    let day0 = (now() / DAY - 3) * DAY;
    let rig = rig_seeded(|db| {
        History::open(db)
            .expect("open")
            .insert(&[row(day0 + 23 * 60 * MIN + 30 * MIN, "glm-5.3", "zai", 200)])
            .expect("insert");
    })
    .await;
    (rig, day0)
}

fn day_keys(v: &Value) -> Vec<String> {
    v["totals"]
        .as_array()
        .expect("totals")
        .iter()
        .map(|t| t["key"].as_str().unwrap_or("").to_string())
        .collect()
}

/// `YYYY-MM-DD` of a day start, by the civil-from-days rule.
fn day_name(day_ms: u64) -> String {
    let z = (day_ms / DAY) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[tokio::test]
async fn k1_day_buckets_follow_the_offset() {
    let (rig, day0) = late_evening_rig().await;
    let window = format!("from={}&to={}", day0 - DAY, now());
    let totals = |offset: &str| {
        let query = format!("view=totals&by=day&{window}{offset}");
        let rig = &rig;
        async move { day_keys(&json(rig, &query).await) }
    };
    let utc = totals("&tz_offset_min=0").await;
    assert_eq!(utc, vec![day_name(day0)]);
    assert_eq!(totals("").await, utc, "no parameter is UTC");
    assert_eq!(
        totals("&tz_offset_min=120").await,
        vec![day_name(day0 + DAY)]
    );
    assert_eq!(totals("&tz_offset_min=-300").await, vec![day_name(day0)]);

    let at = day0 + 23 * 60 * MIN + 30 * MIN;
    let buckets = json(&rig, &format!("view=buckets&{window}&tz_offset_min=120")).await;
    let width = buckets["width_ms"].as_u64().expect("width");
    let start = buckets["buckets"][0]["start_ms"].as_u64().expect("start");
    assert_eq!(
        (start + 120 * MIN) % width,
        0,
        "starts sit on the zone's grid"
    );
    assert!(start <= at && at < start + width);
}

#[tokio::test]
async fn s43_tz_keys_each_row_by_the_offset_in_force_at_its_own_time() {
    let (rig, day0) = late_evening_rig().await;
    let window = format!("from={}&to={}", day0 - DAY, now());
    let totals = |zone: String| {
        let query = format!("view=totals&by=day&{window}&{zone}");
        let rig = &rig;
        async move { day_keys(&json(rig, &query).await) }
    };
    // The row is at 23:30 UTC on day0; the zone moves from +0 to +120 a day later.
    let changing = format!("tz={}:0,{}:120", day0 - DAY, day0 + DAY);
    assert_eq!(totals(changing.clone()).await, vec![day_name(day0)]);
    assert_eq!(
        totals("tz_offset_min=120".into()).await,
        vec![day_name(day0 + DAY)],
        "today's offset alone moves it to the next day"
    );
    assert_eq!(
        totals(format!("tz={}:120", day0 - DAY)).await,
        totals("tz_offset_min=120".into()).await,
        "one change is the fixed offset"
    );
    let buckets = json(&rig, &format!("view=buckets&{window}&{changing}")).await;
    let width = buckets["width_ms"].as_u64().expect("width");
    let start = buckets["buckets"][0]["start_ms"].as_u64().expect("start");
    assert_eq!(start % width, 0, "the row's bucket sits on the +0 grid");
}

#[tokio::test]
async fn s43_a_malformed_tz_is_refused() {
    let rig = rig(true).await;
    let nine: Vec<String> = (0..9).map(|i| format!("{}:60", i * 1_000)).collect();
    for tz in [
        "tz=1000".to_string(),
        "tz=abc:60".to_string(),
        "tz=1000:60.5".to_string(),
        "tz=1000:841".to_string(),
        "tz=1000:-841".to_string(),
        "tz=2000:60,1000:120".to_string(),
        "tz=1000:60,1000:120".to_string(),
        "tz=1000:60,".to_string(),
        "tz=-5:60".to_string(),
        format!("tz={}", nine.join(",")),
        "tz=1000:60&tz_offset_min=60".to_string(),
        "tz=1000:60&tz=2000:60".to_string(),
    ] {
        let query = format!("view=totals&by=day&range=7d&{tz}");
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert_eq!(body.trim().lines().count(), 1, "{query}: one-line reason");
    }
    let eight: Vec<String> = (0..8)
        .map(|i| format!("{}:{}", i * 1_000, i * 60))
        .collect();
    for tz in [
        "tz=0:840".to_string(),
        "tz=1000:-840,2000:0".to_string(),
        format!("tz={}", eight.join(",")),
    ] {
        let _ = json(&rig, &format!("view=buckets&range=7d&{tz}")).await;
    }
}

#[tokio::test]
async fn k1_offset_out_of_range_is_refused() {
    let rig = rig(true).await;
    for query in [
        "view=totals&by=day&range=7d&tz_offset_min=900",
        "view=totals&by=day&range=7d&tz_offset_min=-841",
        "view=totals&by=day&range=7d&tz_offset_min=abc",
        "view=buckets&range=24h&tz_offset_min=1.5",
    ] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert_eq!(body.trim().lines().count(), 1, "{query}: one-line reason");
        assert!(body.contains("tz_offset_min"), "{query}: {body}");
    }
    for query in [
        "view=totals&by=day&range=7d&tz_offset_min=840",
        "view=totals&by=day&range=7d&tz_offset_min=-840",
    ] {
        let _ = json(&rig, query).await;
    }
}

#[tokio::test]
async fn k1_history_without_offset_is_unchanged() {
    let rig = rig(true).await;
    for query in [
        "view=buckets&range=24h",
        "view=totals&by=day&range=7d",
        "view=totals&by=model&range=24h",
    ] {
        let plain = json(&rig, query).await;
        let zero = json(&rig, &format!("{query}&tz_offset_min=0")).await;
        assert_eq!(plain["buckets"], zero["buckets"], "{query}");
        assert_eq!(plain["totals"], zero["totals"], "{query}");
        assert!(
            plain.get("tz_offset_min").is_none(),
            "{query}: no new field"
        );
    }
}

fn minute() -> u64 {
    now() / MIN
}

#[tokio::test]
async fn l25_the_same_query_in_a_minute_gets_the_same_answer_and_a_new_row_a_new_one() {
    let rig = rig(true).await;
    let db = rig._home.root().join("huddle.db");
    let query = "view=totals&by=model&range=24h";
    // Two asks inside one minute return the answer read once: its window end is the first ask's.
    let (first, second) = loop {
        let started = minute();
        let (a, b) = (json(&rig, query).await, json(&rig, query).await);
        if minute() == started {
            break (a, b);
        }
    };
    assert_eq!(first, second);
    // A row that arrives in the same minute is in the next answer.
    let before = first["totals"][0]["n"].as_u64().unwrap_or(0)
        + first["totals"][1]["n"].as_u64().unwrap_or(0);
    History::open(&db)
        .expect("open")
        .insert(&[row(now(), "glm-5.3", "zai", 200)])
        .expect("insert");
    let third = json(&rig, query).await;
    let after: u64 = third["totals"]
        .as_array()
        .expect("totals")
        .iter()
        .map(|t| t["n"].as_u64().unwrap_or(0))
        .sum();
    assert_eq!(after, before + 1);
}

#[tokio::test]
async fn x56_repeated_keys_include_and_dash_keys_exclude() {
    let rig = rig(true).await;
    let both = json(
        &rig,
        "view=search&range=24h&model=claude-opus-5-5&model=glm-5.3",
    )
    .await;
    assert_eq!(both["total"], 3);
    let one = json(&rig, "view=search&range=24h&model=claude-opus-5-5").await;
    assert_eq!(one["total"], 1);
    let not_glm = json(&rig, "view=search&range=24h&-model=glm-5.3").await;
    assert_eq!(not_glm["total"], 1);
    assert_eq!(not_glm["rows"][0]["model"], "claude-opus-5-5");
    let sessions = json(&rig, "view=search&range=24h&-session=s1").await;
    assert_eq!(sessions["total"], 2, "rows with no session stay");
    let lanes = json(&rig, "view=search&range=24h&lane=zai&lane=anthropic").await;
    assert_eq!(lanes["total"], 3);
    let statuses = json(&rig, "view=search&range=24h&status=ok&status=error").await;
    assert_eq!(statuses["total"], 3);
    let not_error = json(&rig, "view=search&range=24h&-status=error").await;
    assert_eq!(not_error["total"], 2);
    let any = json(&rig, "view=search&range=24h&status=any").await;
    assert_eq!(any["total"], 3);
}

#[tokio::test]
async fn x56_more_than_50_values_is_a_400() {
    let rig = rig(true).await;
    for key in ["model", "-model", "status"] {
        // The status case repeats one valid value, so the 400 names the count, not a bad value.
        let values: Vec<String> = (0..51)
            .map(|i| {
                format!(
                    "{key}={}",
                    if key == "status" {
                        "ok".to_owned()
                    } else {
                        format!("m{i}")
                    }
                )
            })
            .collect();
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{}", values.join("&")),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{key}: {status}");
        assert_eq!(body.trim().lines().count(), 1, "{key}: one-line reason");
    }
    let fifty: Vec<String> = (0..50).map(|i| format!("model=m{i}")).collect();
    let ok = json(&rig, &format!("view=search&{}", fifty.join("&"))).await;
    assert_eq!(ok["total"], 0);
}

#[tokio::test]
async fn x57_bad_range_is_a_400() {
    let rig = rig(true).await;
    for query in [
        "dur=5",
        "dur=a..b",
        "ttft=9..3",
        "tok_in=1..2..3",
        "tok_out=-1..5",
        "dur=..",
    ] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        let key = query.split('=').next().unwrap_or_default();
        assert!(body.contains(key), "{query}: names the key: {body}");
    }
    let ok = json(
        &rig,
        "view=search&dur=0..&ttft=..99999&tok_in=0..9&tok_out=0..9",
    )
    .await;
    assert!(ok["total"].is_u64());
}

#[tokio::test]
async fn x57_long_q_is_a_400() {
    let rig = rig(true).await;
    let long = "a".repeat(101);
    let (status, _) = get(
        rig.port,
        &format!("/huddle-router/history?view=search&q={long}"),
        "127.0.0.1",
    )
    .await;
    assert!(status.contains("400"), "{status}");
    let fine = "a".repeat(100);
    let ok = json(&rig, &format!("view=search&q={fine}")).await;
    assert_eq!(ok["total"], 0);
}

#[tokio::test]
async fn x57_an_unknown_filter_key_is_a_400() {
    let rig = rig(true).await;
    for query in ["-modle=x", "modle=x"] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert!(
            !body.contains("modle"),
            "{query}: never echoes the key: {body}"
        );
    }
    let known = json(
        &rig,
        "view=search&range=24h&tz_offset_min=0&limit=5&offset=0&-reason=x&reason=y&q=g&dur=1..2",
    )
    .await;
    assert!(known["total"].is_u64());
}

#[tokio::test]
async fn x58_unknown_sort_is_a_400() {
    let rig = rig(true).await;
    for query in ["sort=bogus", "sort=-model", "before=1:2:3", "before=x:1"] {
        let (status, _) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
    }
    for query in [
        "sort=dur",
        "sort=-dur",
        "sort=at",
        "sort=-at",
        "sort=ttft",
        "sort=-tok_in",
        "sort=tok_out",
    ] {
        let ok = json(&rig, &format!("view=search&range=24h&{query}")).await;
        assert!(ok["total"].is_u64(), "{query}");
    }
}

#[tokio::test]
async fn x58_before_with_offset_is_a_400() {
    let rig = rig(true).await;
    for query in [
        "before=5:1&offset=10",
        "before=5:1&sort=dur",
        "before=5:1&sort=at",
    ] {
        let (status, _) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
    }
    let ok = json(
        &rig,
        "view=search&range=24h&before=99999999999999:99&sort=-at",
    )
    .await;
    assert!(ok["total"].is_u64());
}

#[tokio::test]
async fn x58_next_walks_the_pages() {
    let rig = rig_seeded(|db| {
        let t = now();
        let rows: Vec<Row> = (0..7u64)
            .map(|i| row(t - 10 * MIN + i / 2, "glm-5.3", "zai", 200))
            .collect();
        History::open(db)
            .expect("open")
            .insert(&rows)
            .expect("insert");
    })
    .await;
    let mut seen = 0;
    let mut query = "view=search&range=24h&limit=3".to_string();
    let mut pages = 0;
    loop {
        let answer = json(&rig, &query).await;
        assert_eq!(answer["total"], 7);
        seen += answer["rows"].as_array().expect("rows").len();
        pages += 1;
        match answer["next"].as_str() {
            Some(next) => query = format!("view=search&range=24h&limit=3&before={next}"),
            None => {
                assert!(answer["next"].is_null());
                break;
            }
        }
    }
    assert_eq!((pages, seen), (3, 7));
    let empty = rig_seeded(|_| {}).await;
    let none = json(&empty, "view=search&range=24h").await;
    assert!(none["next"].is_null());
}

#[tokio::test]
async fn x58_the_query_the_list_builds_gets_a_200() {
    let rig = rig(true).await;
    // The shape of `lserver` in list.js: one pair per value, `-` excludes, ranges, q and sort.
    let ok = json(
        &rig,
        "view=search&range=24h&model=glm-5.3&model=claude-opus-5-5&-lane=anthropic&dur=0..&tok_out=..5000000&q=glm&sort=-dur",
    )
    .await;
    assert!(ok["total"].is_u64());
}

fn facet_rows(db: &Path) {
    let t = now();
    let mut rows = vec![
        row(t - 5 * MIN, "glm-5.3", "zai", 200),
        row(t - 4 * MIN, "glm-5.3", "zai", 500),
        row(t - 3 * MIN, "kimi-k2", "kimi", 200),
    ];
    rows[0].agent = Some("claude".into());
    History::open(db)
        .expect("open")
        .insert(&rows)
        .expect("insert");
}

#[tokio::test]
async fn x59_facets_ride_on_the_search_answer() {
    let rig = rig_seeded(facet_rows).await;
    let answer = json(
        &rig,
        "view=search&range=24h&model=glm-5.3&facets=model,lane,status",
    )
    .await;
    assert_eq!(answer["total"], 2);
    let facets = &answer["facets"];
    assert_eq!(
        facets["model"],
        json!([{"v": "glm-5.3", "n": 2}, {"v": "kimi-k2", "n": 1}])
    );
    assert_eq!(facets["lane"], json!([{"v": "zai", "n": 2}]));
    assert_eq!(
        facets["status"],
        json!([{"v": "error", "n": 1}, {"v": "ok", "n": 1}])
    );
    assert!(facets.get("agent").is_none());
    assert_eq!(answer["facets_cut"], json!([]));
    let empty = rig_seeded(|_| {}).await;
    let none = json(&empty, "view=search&range=24h&facets=model,agent").await;
    assert_eq!(none["facets"], json!({"model": [], "agent": []}));
    assert_eq!(none["facets_cut"], json!([]));
}

/// Sets `stop` when the test scope ends, a failed assert included: the writer thread must not
/// keep inserting into a home the test no longer holds.
struct StopWriter(Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopWriter {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn x133_the_endpoint_answers_from_one_snapshot() {
    let mut db = None;
    let rig = rig_seeded(|path| {
        db = Some(path.to_path_buf());
        let t = now();
        let rows: Vec<Row> = (0..3_000u64)
            .map(|i| row(t - 20 * MIN + i, "glm-5.3", "zai", 200))
            .collect();
        History::open(path)
            .expect("open")
            .insert(&rows)
            .expect("insert");
    })
    .await;
    let db = db.expect("db path");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut history = History::open(&db).expect("open writer");
            let mut at = now() - 10 * MIN;
            while !stop.load(Ordering::SeqCst) {
                at += 1;
                history
                    .insert(&[row(at, "glm-5.3", "zai", 200)])
                    .expect("insert while answering");
            }
        })
    };
    let _stop_writing = StopWriter(stop.clone());
    for _ in 0..40 {
        let answer = json(&rig, "view=search&range=24h&limit=1&facets=lane,model").await;
        let total = answer["total"].as_u64().expect("total");
        for facet in ["lane", "model"] {
            let sum: u64 = answer["facets"][facet]
                .as_array()
                .expect("facet")
                .iter()
                .filter_map(|v| v["n"].as_u64())
                .sum();
            assert_eq!(sum, total, "{facet} facet disagrees with the total");
        }
    }
    // The guard stops the writer before the join waits for it.
    drop(_stop_writing);
    writer.join().expect("writer");
}

#[tokio::test]
async fn x59_a_cut_facet_is_named_in_facets_cut() {
    let rig = rig_seeded(|db| {
        let t = now();
        let rows: Vec<Row> = (0..21u64)
            .map(|i| row(t - MIN + i, &format!("m{i:02}"), "zai", 200))
            .collect();
        History::open(db)
            .expect("open")
            .insert(&rows)
            .expect("insert");
    })
    .await;
    let answer = json(&rig, "view=search&range=24h&facets=model,lane").await;
    assert_eq!(answer["facets_cut"], json!(["model"]));
    assert_eq!(answer["facets"]["model"].as_array().map(Vec::len), Some(20));
}

#[tokio::test]
async fn x59_unknown_facet_is_a_400() {
    let rig = rig(true).await;
    for query in [
        "facets=model,bogus",
        "facets=session",
        "facets=model,lane,project,status,reason,agent,model",
    ] {
        let (status, body) = get(
            rig.port,
            &format!("/huddle-router/history?view=search&{query}"),
            "127.0.0.1",
        )
        .await;
        assert!(status.contains("400"), "{query}: {status}");
        assert!(body.contains("facets"), "{query}: {body}");
    }
    let ok = json(
        &rig,
        "view=search&range=24h&facets=model,lane,project,status,reason,agent",
    )
    .await;
    assert!(ok["facets"].is_object());
}

#[tokio::test]
async fn x59_no_facets_param_means_no_facets_key() {
    let rig = rig(true).await;
    let answer = json(&rig, "view=search&range=24h").await;
    assert!(answer.get("facets").is_none());
    let blank = json(&rig, "view=search&range=24h&facets=").await;
    assert!(blank.get("facets").is_none());
}

#[tokio::test]
async fn x60_by_agent_answers_and_narrows_by_sessions() {
    let rig = rig_seeded(|db| {
        let t = now();
        let mut main = row(t - MIN, "glm-5.3", "zai", 200);
        main.session = Some("s1".into());
        main.tokens_in = Some(5);
        let mut sub = main.clone();
        sub.agent = Some("s1:a7".into());
        let mut other = main.clone();
        other.session = Some("s2".into());
        History::open(db)
            .expect("open")
            .insert(&[main.clone(), main, sub, other])
            .expect("insert");
    })
    .await;
    let v = json(&rig, "view=totals&by=agent&range=24h").await;
    assert_eq!(v["by"], "agent");
    let rows = v["totals"].as_array().expect("totals");
    let n = |key: &str| {
        rows.iter()
            .find(|r| r["key"] == key)
            .unwrap_or_else(|| panic!("no {key} in {v}"))["n"]
            .clone()
    };
    assert_eq!(n("s1:main"), 2);
    assert_eq!(n("s1:a7"), 1);
    assert_eq!(n("s2:main"), 1);
    let one = json(&rig, "view=totals&by=agent&range=24h&sessions=s2").await;
    let keys: Vec<&str> = one["totals"]
        .as_array()
        .expect("totals")
        .iter()
        .filter_map(|r| r["key"].as_str())
        .collect();
    assert_eq!(keys, ["s2:main"]);
}

#[tokio::test]
async fn x60_bad_by_lists_every_valid_value() {
    let rig = rig(true).await;
    let (status, body) = get(
        rig.port,
        "/huddle-router/history?view=totals&by=colour",
        "127.0.0.1",
    )
    .await;
    assert!(status.contains("400"), "{status}");
    for value in [
        "session", "project", "model", "lane", "reason", "agent", "day",
    ] {
        assert!(body.contains(value), "{value} missing from {body}");
    }
}

#[tokio::test]
async fn x87_a_row_without_usage_is_flagged() {
    let rig = rig(true).await;
    let v = json(&rig, "view=search&range=15m").await;
    let rows = v["rows"].as_array().expect("rows");
    let known = rows
        .iter()
        .find(|r| r["model"] == "glm-5.3" && r["status"] == 200)
        .expect("the glm row");
    assert_eq!(known["usage_known"], true, "a row with tokens says so");
    let unknown = rows
        .iter()
        .find(|r| r["status"] == 500)
        .expect("the failed row");
    assert_eq!(
        unknown["usage_known"], false,
        "a row with no tokens is flagged"
    );
    assert!(unknown["tokens_in"].is_null());
    let totals = json(&rig, "view=totals&by=model&range=15m").await;
    let totals = totals["totals"].as_array().expect("totals");
    let glm = totals
        .iter()
        .find(|t| t["key"] == "glm-5.3")
        .expect("the glm total");
    assert_eq!(
        (&glm["n"], &glm["n_unknown"]),
        (&Value::from(2), &Value::from(1)),
        "the total counts its unknown rows, one of two here"
    );
    let claude = totals
        .iter()
        .find(|t| t["key"] == "claude-opus-5-5")
        .expect("the claude total");
    assert_eq!(claude["n_unknown"], 0, "a fully priced total says zero");
}

#[tokio::test]
async fn x99_search_rows_carry_tokens_note() {
    let rig = rig_seeded(|db| {
        let t = now();
        let mut known = row(t - MIN, "claude-opus-5-5", "anthropic", 200);
        known.tokens_in = Some(10);
        known.tokens_out = Some(5);
        let left = row(t - 2 * MIN, "claude-opus-5-5", "anthropic", 499);
        let mut young = row(t - 3 * MIN, "claude-opus-5-5", "anthropic", 200);
        young.upstream_id = Some("req_young_secret_id".into());
        let old_claude = row(t - 3 * 86_400_000, "claude-opus-5-5", "anthropic", 200);
        let old_glm = row(t - 3 * 86_400_000 - MIN, "glm-5.3", "zai", 200);
        History::open(db)
            .expect("open")
            .insert(&[known, left, young, old_claude, old_glm])
            .expect("insert");
    })
    .await;
    let v = json(&rig, "view=search&range=7d").await;
    let rows = v["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 5);
    let mut codes = Vec::new();
    for r in rows {
        let note = r.get("tokens_note").expect("every row has tokens_note");
        if note.is_null() {
            assert!(r["tokens_in"].is_number(), "{r}");
            continue;
        }
        let text = note["text"].as_str().expect("text");
        assert!(!text.contains("req_"), "{text}");
        println!(
            "{}",
            json!({"lane": r["lane"], "status": r["status"], "tokens_note": note})
        );
        codes.push(note["code"].as_str().expect("code").to_string());
    }
    codes.sort();
    assert_eq!(codes, ["client_left", "no_usage", "not_in_log", "waiting"]);
}

#[tokio::test]
async fn x142_the_history_endpoint_costs_a_cached_row_like_the_usage_tool() {
    let rig = rig_seeded(|db| {
        let mut cached = row(now() - MIN, "claude-fable-5-2", "anthropic", 200);
        cached.tokens_in = Some(1_000_000);
        cached.cache_read = Some(600_000);
        cached.cache_write = Some(300_000);
        cached.cache_write_1h = Some(200_000);
        cached.tokens_out = Some(0);
        History::open(db)
            .expect("open")
            .insert(&[cached])
            .expect("insert");
    })
    .await;
    let v = json(&rig, "view=totals&by=model&range=15m").await;
    let cost = v["totals"][0]["cost_usd"].as_f64().expect("cost");
    assert!((cost - 5.12).abs() < 1e-9, "{v}");
}
