//! `huddle_usage`: tokens, requests, errors and API-price cost from the request history.

use huddle_config::clock::now_ms;

use huddle_catalog::prices::{TokenCounts, cost_usd, price_of};
use huddle_history::{GroupBy, Range, Total};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::{self, JsonSchema};
use rmcp::{ErrorData, Json, tool, tool_router};
use serde::{Deserialize, Serialize};

use crate::server::HuddleServer;
use crate::sources::Sources;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// What a group is keyed by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UsageGroupBy {
    #[default]
    Provider,
    Model,
    Session,
    Project,
}

impl UsageGroupBy {
    fn history(self) -> GroupBy {
        match self {
            UsageGroupBy::Provider => GroupBy::Lane,
            UsageGroupBy::Model => GroupBy::Model,
            UsageGroupBy::Session => GroupBy::Session,
            UsageGroupBy::Project => GroupBy::Project,
        }
    }
}

/// What `huddle_usage` takes.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UsageArgs {
    /// A preset window ending now: 15m, 1h, 24h, 7d, 30d or 90d. Default 24h. Ignored when
    /// `from_ms` is given.
    pub range: Option<String>,
    /// Start of a custom window, epoch milliseconds, inclusive.
    pub from_ms: Option<u64>,
    /// End of a custom window, epoch milliseconds, exclusive. Default now.
    pub to_ms: Option<u64>,
    /// What to group by: provider, model, session or project. Default provider.
    pub group_by: Option<UsageGroupBy>,
}

/// The window the answer covers.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RangeInfo {
    pub from_ms: u64,
    pub to_ms: u64,
}

/// Token sums. `fresh` is input that did not come from the cache.
#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Tokens {
    pub fresh: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// One group's sums.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UsageGroup {
    /// The provider, model, session or project; `unknown` when the row has none.
    pub key: String,
    pub requests: u64,
    pub errors: u64,
    pub tokens: Tokens,
    /// Cost at API list price. Plans bill flat, so this is what the traffic would cost on the API.
    pub cost_usd: f64,
}

/// The requests of the window whose model has no price row, counted like the dashboard's
/// totals, so a total that misses them never reads as complete.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Unpriced {
    /// The requests whose model has no price row.
    pub requests: u64,
    /// Their input and output tokens.
    pub tokens: u64,
    /// The dashboard's wording for them, such as `+ 1 unpriced`.
    pub text: String,
}

/// What `huddle_usage` answers.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UsageAnswer {
    pub range: RangeInfo,
    pub group_by: UsageGroupBy,
    pub groups: Vec<UsageGroup>,
    pub total: UsageGroup,
    /// The requests with no price row and their tokens; absent while every request is priced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unpriced: Option<Unpriced>,
}

fn preset_ms(text: &str) -> Option<u64> {
    Some(match text {
        "15m" => 15 * MINUTE,
        "1h" => HOUR,
        "24h" => DAY,
        "7d" => 7 * DAY,
        "30d" => 30 * DAY,
        "90d" => 90 * DAY,
        _ => return None,
    })
}

/// The window the arguments name, at time `now_ms`.
pub fn range_of(args: &UsageArgs, now_ms: u64) -> Result<Range, String> {
    if let Some(from_ms) = args.from_ms {
        let to_ms = args.to_ms.unwrap_or(now_ms + 1);
        if to_ms <= from_ms {
            return Err("to_ms must be after from_ms".to_string());
        }
        return Ok(Range { from_ms, to_ms });
    }
    let length = match args.range.as_deref() {
        None => DAY,
        Some(text) => preset_ms(text)
            .ok_or_else(|| "range must be 15m, 1h, 24h, 7d, 30d or 90d".to_string())?,
    };
    Ok(Range {
        from_ms: now_ms.saturating_sub(length),
        to_ms: args.to_ms.unwrap_or(now_ms + 1),
    })
}

/// The window's requests with no price row and their tokens: the models a `price_of` lookup
/// misses, the rule the dashboard's totals count by. None while every request is priced.
fn unpriced_of(totals: &[Total]) -> Option<Unpriced> {
    let mut requests = 0;
    let mut tokens = 0;
    for total in totals {
        for usage in &total.models {
            if price_of(&usage.model).is_none() {
                requests += usage.n;
                tokens += usage.tok_in + usage.tok_out;
            }
        }
    }
    (requests > 0).then(|| Unpriced {
        requests,
        tokens,
        text: format!("+ {requests} unpriced"),
    })
}

fn group_of(total: &Total) -> UsageGroup {
    let cost = total
        .models
        .iter()
        .map(|usage| {
            let counts = TokenCounts::from_stored(
                usage.tok_in,
                usage.tok_out,
                usage.cache_read,
                usage.cache_write,
                usage.cache_write_1h,
            );
            cost_usd(&usage.model, &counts)
        })
        .fold(0.0, |sum, cost| sum + cost);
    UsageGroup {
        key: if total.key.is_empty() {
            "unknown".to_string()
        } else {
            total.key.clone()
        },
        requests: total.n,
        errors: total.err,
        tokens: Tokens {
            fresh: TokenCounts::from_stored(
                total.tok_in,
                total.tok_out,
                total.cache_read,
                total.cache_write,
                total.cache_write_1h,
            )
            .input,
            cache_read: total.cache_read,
            cache_write: total.cache_write,
            output: total.tok_out,
        },
        cost_usd: cost,
    }
}

/// Usage for the window and grouping the arguments name; an empty answer without a database.
pub fn usage(args: &UsageArgs, now_ms: u64, sources: &dyn Sources) -> Result<UsageAnswer, String> {
    let range = range_of(args, now_ms)?;
    let group_by = args.group_by.unwrap_or_default();
    let _permit = sources.history_permit();
    let totals = match sources.open_history() {
        None => Vec::new(),
        Some(history) => history
            .totals(range, group_by.history())
            .map_err(|err| format!("cannot read the history: {err}"))?,
    };
    let mut groups: Vec<UsageGroup> = totals.iter().map(group_of).collect();
    groups.sort_by(|a, b| b.requests.cmp(&a.requests).then(a.key.cmp(&b.key)));
    let mut total = UsageGroup {
        key: "total".to_string(),
        requests: 0,
        errors: 0,
        tokens: Tokens::default(),
        cost_usd: 0.0,
    };
    for group in &groups {
        total.requests += group.requests;
        total.errors += group.errors;
        total.tokens.fresh += group.tokens.fresh;
        total.tokens.cache_read += group.tokens.cache_read;
        total.tokens.cache_write += group.tokens.cache_write;
        total.tokens.output += group.tokens.output;
        total.cost_usd += group.cost_usd;
    }
    Ok(UsageAnswer {
        range: RangeInfo {
            from_ms: range.from_ms,
            to_ms: range.to_ms,
        },
        group_by,
        groups,
        total,
        unpriced: unpriced_of(&totals),
    })
}

#[tool_router(router = usage_router, vis = "pub(crate)")]
impl HuddleServer {
    /// Tokens, requests, errors and cost at API price from the request history, grouped by
    /// provider, model, session or project, for a preset or custom window.
    #[tool(name = "huddle_usage")]
    async fn huddle_usage(
        &self,
        Parameters(args): Parameters<UsageArgs>,
    ) -> Result<Json<UsageAnswer>, ErrorData> {
        let answer = self
            .with_sources(move |sources| usage(&args, now_ms(), sources))
            .await?;
        answer
            .map(Json)
            .map_err(|message| ErrorData::invalid_params(message, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(range: Option<&str>, from: Option<u64>, to: Option<u64>) -> UsageArgs {
        UsageArgs {
            range: range.map(str::to_string),
            from_ms: from,
            to_ms: to,
            group_by: None,
        }
    }

    #[test]
    fn presets_end_now_and_default_to_a_day() {
        let now = 10 * DAY;
        let day = range_of(&args(None, None, None), now).unwrap();
        assert_eq!((day.from_ms, day.to_ms), (9 * DAY, now + 1));
        let quarter_hour = range_of(&args(Some("15m"), None, None), now).unwrap();
        assert_eq!(quarter_hour.from_ms, now - 15 * MINUTE);
    }

    #[test]
    fn a_custom_window_wins_over_a_preset() {
        let range = range_of(&args(Some("7d"), Some(5), Some(9)), 1_000).unwrap();
        assert_eq!((range.from_ms, range.to_ms), (5, 9));
    }

    #[test]
    fn bad_windows_are_refused() {
        assert!(range_of(&args(Some("2w"), None, None), 1_000).is_err());
        assert!(range_of(&args(None, Some(9), Some(5)), 1_000).is_err());
    }

    #[test]
    fn x130_a_one_hour_split_costs_the_split_price() {
        let usage = huddle_history::ModelUsage {
            model: "claude-fable-5-2".into(),
            n: 1,
            tok_in: 300,
            cache_read: 0,
            cache_write: 300,
            cache_write_1h: 200,
            unsplit_n: 0,
            tok_out: 0,
        };
        let total = Total {
            key: "claude-fable-5-2".into(),
            n: 1,
            err: 0,
            tok_in: 300,
            cache_read: 0,
            cache_write: 300,
            cache_write_1h: 200,
            unsplit_n: 0,
            tok_out: 0,
            n_unknown: 0,
            first_ms: 0,
            last_ms: 0,
            ttft_p50: None,
            ttft_p95: None,
            models: vec![usage],
        };
        let want = (100.0 * 10.0 + 200.0 * 16.0) / 1e6;
        assert!((group_of(&total).cost_usd - want).abs() < 1e-12);
    }

    /// One `claude-fable-5-2` row: a 1M prompt, 600k read from the cache, 300k written (200k of
    /// it for one hour).
    fn cached_total() -> Total {
        let usage = huddle_history::ModelUsage {
            model: "claude-fable-5-2".into(),
            n: 1,
            tok_in: 1_000_000,
            cache_read: 600_000,
            cache_write: 300_000,
            cache_write_1h: 200_000,
            unsplit_n: 0,
            tok_out: 0,
        };
        Total {
            key: "claude-fable-5-2".into(),
            n: 1,
            err: 0,
            tok_in: 1_000_000,
            cache_read: 600_000,
            cache_write: 300_000,
            cache_write_1h: 200_000,
            unsplit_n: 0,
            tok_out: 0,
            n_unknown: 0,
            first_ms: 0,
            last_ms: 0,
            ttft_p50: None,
            ttft_p95: None,
            models: vec![usage],
        }
    }

    #[test]
    fn x142_the_usage_tool_prices_cache_tokens_once() {
        let cost = group_of(&cached_total()).cost_usd;
        assert!((cost - 5.12).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn x142_fresh_leaves_cache_tokens_out() {
        assert_eq!(group_of(&cached_total()).tokens.fresh, 100_000);
    }
    /// Sources whose history permit waits at a gate and counts the asks.
    struct Gated {
        asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl Sources for Gated {
        fn router_up(&self) -> bool {
            true
        }
        fn history_permit(&self) -> Box<dyn Send> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (open, changed) = &*self.gate;
            let mut open = open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !*open {
                let left = until.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                open = changed
                    .wait_timeout(open, left)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            Box::new(())
        }
        fn binary_path(&self) -> std::path::PathBuf {
            std::path::PathBuf::new()
        }
        fn open_history(&self) -> Option<huddle_history::History> {
            None
        }
        fn router_state(&self) -> Option<serde_json::Value> {
            None
        }
        fn provider_setups(&self) -> Vec<crate::machine::ProviderSetup> {
            Vec::new()
        }
        fn state_dir(&self) -> std::path::PathBuf {
            std::path::PathBuf::new()
        }
    }

    #[test]
    fn x177_usage_and_errors_take_a_history_permit() {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = std::sync::Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new()));
        let sources = Gated {
            asked: std::sync::Arc::clone(&asked),
            gate,
        };
        usage(&UsageArgs::default(), 1_000_000, &sources).unwrap();
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        crate::tools::router::errors(
            &crate::tools::router::ErrorsArgs::default(),
            1_000_000,
            &sources,
        )
        .unwrap();
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// A temp home that removes itself when the test ends, so the suite's TMPDIR stays empty.
    struct TempHome(std::path::PathBuf);

    impl std::ops::Deref for TempHome {
        type Target = std::path::Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Sources over a temp state dir whose history holds `rows`.
    fn seeded_sources(
        home: &std::path::Path,
        rows: &[huddle_history::Row],
    ) -> crate::sources::DiskSources {
        let machine = crate::machine::fixtures::machine(home, 1);
        std::fs::create_dir_all(&machine.paths.state_dir).unwrap();
        let mut history =
            huddle_history::History::open(&machine.paths.state_dir.join("huddle.db")).unwrap();
        history.insert(rows).unwrap();
        drop(history);
        crate::sources::DiskSources { machine }
    }

    fn row(
        at_ago_ms: u64,
        model: &str,
        lane: &str,
        tokens_in: u64,
        tokens_out: u64,
    ) -> huddle_history::Row {
        huddle_history::Row {
            at_ms: now_ms() - at_ago_ms,
            model: model.to_string(),
            lane: lane.to_string(),
            status: 200,
            dur_ms: 10,
            tokens_in: Some(tokens_in),
            tokens_out: Some(tokens_out),
            ..huddle_history::Row::default()
        }
    }

    #[test]
    fn x192_usage_counts_the_requests_it_cannot_price() {
        let home = TempHome(std::env::temp_dir().join("huddle-mcp-x192-unpriced"));
        let sources = seeded_sources(
            &home,
            &[
                row(60_000, "claude-fable-5-2", "anthropic", 1_000, 500),
                row(50_000, "claude-fable-5-2", "anthropic", 2_000, 1_000),
                row(30_000, "made-up-model-1", "zai", 100, 50),
            ],
        );
        let answer = usage(&args(Some("24h"), None, None), now_ms(), &sources).unwrap();
        assert_eq!(answer.total.requests, 3);
        let unpriced = answer
            .unpriced
            .as_ref()
            .expect("the answer names the requests it cannot price");
        assert_eq!(unpriced.requests, 1);
        assert_eq!(unpriced.tokens, 150);
        assert_eq!(unpriced.text, "+ 1 unpriced");
        let text = serde_json::to_string(&answer).unwrap();
        assert!(text.contains("\"text\":\"+ 1 unpriced\""), "{text}");
    }

    #[test]
    fn x192_usage_with_every_request_priced_reads_as_before() {
        let home = TempHome(std::env::temp_dir().join("huddle-mcp-x192-priced"));
        let sources = seeded_sources(
            &home,
            &[
                row(60_000, "claude-fable-5-2", "anthropic", 1_000, 500),
                row(50_000, "claude-fable-5-2", "anthropic", 2_000, 1_000),
            ],
        );
        let answer = usage(&args(Some("24h"), None, None), now_ms(), &sources).unwrap();
        assert!(answer.unpriced.is_none());
        let text = serde_json::to_string(&answer).unwrap();
        assert!(!text.contains("unpriced"), "{text}");
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let keys = value
            .as_object()
            .expect("the answer is an object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(keys, vec!["range", "group_by", "groups", "total"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn x177_an_mcp_history_call_waits_off_the_runtime() {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let factory: crate::server::SourcesFactory = {
            let (asked, gate) = (std::sync::Arc::clone(&asked), std::sync::Arc::clone(&gate));
            std::sync::Arc::new(move || {
                Box::new(Gated {
                    asked: std::sync::Arc::clone(&asked),
                    gate: std::sync::Arc::clone(&gate),
                })
            })
        };
        let server = HuddleServer::new("test".into(), factory);
        let call = server.huddle_usage(Parameters(UsageArgs::default()));
        tokio::pin!(call);
        // The only runtime thread stays free while the call waits for its permit.
        tokio::select! {
            _ = &mut call => panic!("the call answered before it got a permit"),
            () = tokio::time::sleep(std::time::Duration::from_millis(300)) => {}
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(10), call)
            .await
            .expect("the call answers once it has a permit");
        assert!(answer.is_ok());
    }
}
