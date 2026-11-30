//! Q3: huddle knows every model its five providers serve, by the provider's own name, and the
//! price table is the one 0.0.11 shipped: naming a model prices nothing.

use huddle_catalog::models::{info_of, is_known, newest};
use huddle_catalog::prices::{TokenCounts, cost_usd, price_of};
use huddle_catalog::providers::{Provider, provider_by_id, providers};

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("catalog provider")
}

/// Every model each provider serves, as `(provider, id, label)`, in the catalog's order: newest
/// first, so setup picks the first.
const KNOWN: [(&str, &str, &str); 46] = [
    ("zai", "glm-5.4", "GLM 5.4"),
    ("zai", "glm-5.3", "GLM 5.3"),
    ("zai", "glm-5.3-flash", "GLM 5.3 Flash"),
    ("zai", "glm-5.3-flashx", "GLM 5.3 FlashX"),
    ("zai", "glm-5.3-flashx-legal", "GLM 5.3 FlashX Legal"),
    ("zai", "glm-5.2", "GLM 5.2"),
    ("zai", "glm-5.1", "GLM 5.1"),
    ("zai", "glm-5-turbo", "GLM 5 Turbo"),
    ("zai", "glm-5", "GLM 5"),
    ("zai", "glm-4.7", "GLM 4.7"),
    ("zai", "glm-4.6", "GLM 4.6"),
    ("zai", "glm-4.5", "GLM 4.5"),
    ("zai", "glm-4.5-air", "GLM 4.5 Air"),
    ("kimi", "kimi-k3.1-pro", "Kimi K3.1 Pro"),
    ("kimi", "kimi-k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed"),
    ("kimi", "kimi-k3", "Kimi K3"),
    ("kimi", "kimi-k2.7-code", "Kimi K2.7 Code"),
    (
        "kimi",
        "kimi-k2.7-code-highspeed",
        "Kimi K2.7 Code Highspeed",
    ),
    ("kimi", "kimi-k2.6", "Kimi K2.6"),
    ("deepseek", "deepseek-v4-pro", "DeepSeek V4 Pro"),
    ("deepseek", "deepseek-flash", "DeepSeek Flash"),
    ("minimax", "MiniMax-M3.1-Flash", "MiniMax M3.1 Flash"),
    ("minimax", "MiniMax-M3", "MiniMax M3"),
    (
        "minimax",
        "MiniMax-M2.7-highspeed",
        "MiniMax M2.7 Highspeed",
    ),
    ("qwen", "qwen4-max", "Qwen 4 Max"),
    ("qwen", "qwen3.8-max", "Qwen 3.8 Max"),
    ("qwen", "qwen3.8-flash", "Qwen 3.8 Flash"),
    ("qwen", "qwen3.8-2.4t-a95b", "Qwen 3.8 2.4T A95B"),
    ("qwen", "qwen3.8-27b", "Qwen 3.8 27B"),
    ("qwen", "qwen3.7-max", "Qwen 3.7 Max"),
    ("qwen", "qwen3.7-plus", "Qwen 3.7 Plus"),
    ("qwen", "qwen3.7-flash", "Qwen 3.7 Flash"),
    ("qwen", "qwen3.6-plus", "Qwen 3.6 Plus"),
    ("qwen", "qwen3.6-flash", "Qwen 3.6 Flash"),
    ("qwen", "qwen3.6-27b", "Qwen 3.6 27B"),
    ("qwen", "qwen3.5-plus", "Qwen 3.5 Plus"),
    ("qwen", "qwen3.5-flash", "Qwen 3.5 Flash"),
    ("qwen", "qwen3.5-397b-a17b", "Qwen 3.5 397B A17B"),
    ("qwen", "qwen3.5-122b-a10b", "Qwen 3.5 122B A10B"),
    ("qwen", "qwen3.5-27b", "Qwen 3.5 27B"),
    ("qwen", "qwen3.5-35b-a3b", "Qwen 3.5 35B A3B"),
    ("qwen", "qwen3-vl-plus", "Qwen 3 VL Plus"),
    ("qwen", "qwen3-coder-flash", "Qwen 3 Coder Flash"),
    ("qwen", "qwen-plus", "Qwen Plus"),
    ("qwen", "qwen-plus-latest", "Qwen Plus Latest"),
    ("qwen", "qwen-flash", "Qwen Flash"),
];

/// The models whose provider page states a 1M-token window: they behave as claude-opus-5-5 at
/// xhigh, like every 1M entry before them. The rest carry no hint, like kimi-k2.6, except
/// MiniMax-M2.7-highspeed, which keeps its xhigh effort.
const ONE_MILLION: [&str; 24] = [
    "glm-5.4",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.3-flashx",
    "glm-5.3-flashx-legal",
    "glm-5.2",
    "kimi-k3",
    "kimi-k3.1-pro",
    "kimi-k3.1-pro-highspeed",
    "deepseek-v4-pro",
    "deepseek-flash",
    "MiniMax-M3",
    "MiniMax-M3.1-Flash",
    "qwen3.8-max",
    "qwen4-max",
    "qwen3.8-flash",
    "qwen3.7-max",
    "qwen3.7-plus",
    "qwen3.7-flash",
    "qwen3.6-plus",
    "qwen3.6-flash",
    "qwen3.5-plus",
    "qwen3.5-flash",
    "qwen3-coder-flash",
];

#[test]
fn q3_every_served_model_is_known_by_its_name_in_order() {
    for p in providers() {
        let want: Vec<(&str, &str)> = KNOWN
            .iter()
            .filter(|(owner, _, _)| *owner == p.id)
            .map(|(_, id, label)| (*id, *label))
            .collect();
        let got: Vec<(&str, &str)> = p.builtin.iter().map(|m| (m.id, m.label)).collect();
        assert_eq!(got, want, "{}", p.id);
    }
    for (p, id, label) in KNOWN {
        assert!(is_known(provider(p), id), "{id}");
        assert_eq!(info_of(provider(p), id).label, label, "{id}");
    }
}

#[test]
fn q3_hints_follow_the_window_rule() {
    for (p, id, _) in KNOWN {
        let info = info_of(provider(p), id);
        let (behaves, effort) = if ONE_MILLION.contains(&id) {
            (Some("claude-opus-5-5"), Some("xhigh"))
        } else if id == "MiniMax-M2.7-highspeed" {
            (None, Some("xhigh"))
        } else {
            (None, None)
        };
        assert_eq!(
            (info.behaves_as, info.default_effort),
            (behaves, effort),
            "{id}"
        );
        assert_eq!(info.claude_id, id, "{id}");
    }
}

#[test]
fn q5_setup_picks_the_newest_model() {
    let picks: Vec<&str> = providers()
        .iter()
        .filter_map(|p| newest(p).map(|m| m.id))
        .collect();
    assert_eq!(
        picks,
        [
            "glm-5.4",
            "kimi-k3.1-pro",
            "deepseek-v4-pro",
            "MiniMax-M3.1-Flash",
            "qwen4-max"
        ]
    );
}

/// The price table as 0.0.11 shipped it: id, then input, output, cache read, cache write and
/// one-hour cache write, then whether it was read on the provider's page.
const PRICED: [(&str, [f64; 5], bool); 33] = [
    ("glm-5.3", [1.4, 4.4, 0.26, 0.0, 0.0], true),
    ("glm-5.3-flash", [0.15, 0.5, 0.03, 0.0, 0.0], true),
    ("glm-5.3-flashx", [0.37, 1.25, 0.075, 0.0, 0.0], true),
    ("kimi-k3", [3.0, 15.0, 0.3, 3.0, 3.0], true),
    ("kimi-k2.6", [0.95, 4.0, 0.16, 0.0, 0.0], true),
    ("deepseek-flash", [0.3, 1.2, 0.006, 0.0, 0.0], true),
    ("deepseek-v4-pro", [1.32, 3.96, 0.044, 0.0, 0.0], true),
    ("MiniMax-M3", [0.3, 1.2, 0.06, 0.0, 0.0], true),
    ("MiniMax-M2.7", [0.3, 1.2, 0.06, 0.375, 0.375], true),
    (
        "MiniMax-M2.7-highspeed",
        [0.6, 2.4, 0.06, 0.375, 0.375],
        true,
    ),
    ("qwen3.8-max", [2.0, 6.0, 0.2, 2.5, 2.5], false),
    ("qwen3.8-flash", [0.15, 0.47, 0.015, 0.19, 0.19], false),
    ("claude-fable-5-2", [8.0, 40.0, 0.2, 10.0, 16.0], true),
    ("claude-fable-5-1", [10.0, 50.0, 0.25, 12.5, 20.0], true),
    ("claude-opus-5-5", [4.0, 20.0, 0.2, 5.0, 8.0], true),
    ("claude-sonnet-5-5", [2.0, 10.0, 0.1, 2.5, 4.0], true),
    ("claude-haiku-5-5", [0.1, 0.5, 0.01, 0.125, 0.2], true),
    ("claude-haiku-4-5", [1.0, 5.0, 0.1, 1.25, 2.0], true),
    ("claude-mythos-5-2", [8.0, 40.0, 0.2, 10.0, 16.0], true),
    ("claude-mythos-5-1", [10.0, 50.0, 0.25, 12.5, 20.0], true),
    ("claude-fable-5", [10.0, 50.0, 1.0, 12.5, 20.0], true),
    ("claude-mythos-5", [10.0, 50.0, 1.0, 12.5, 20.0], true),
    ("claude-opus-5", [5.0, 25.0, 0.5, 6.25, 10.0], true),
    ("claude-opus-4-8", [5.0, 25.0, 0.5, 6.25, 10.0], true),
    ("claude-opus-4-7", [5.0, 25.0, 0.5, 6.25, 10.0], true),
    ("claude-opus-4-6", [5.0, 25.0, 0.5, 6.25, 10.0], true),
    ("claude-opus-4-5", [5.0, 25.0, 0.5, 6.25, 10.0], true),
    ("claude-opus-4-1", [15.0, 75.0, 1.5, 18.75, 30.0], true),
    ("claude-opus-4", [15.0, 75.0, 1.5, 18.75, 30.0], true),
    ("claude-sonnet-5", [2.0, 10.0, 0.2, 2.5, 4.0], true),
    ("claude-sonnet-4-6", [3.0, 15.0, 0.3, 3.75, 6.0], true),
    ("claude-sonnet-4-5", [3.0, 15.0, 0.3, 3.75, 6.0], true),
    ("claude-sonnet-4", [3.0, 15.0, 0.3, 3.75, 6.0], true),
];

#[test]
fn q3_the_price_table_is_unchanged() {
    for (id, [input, output, cache_read, cache_write, cache_write_1h], verified) in PRICED {
        let price = price_of(id).unwrap_or_else(|| panic!("{id} lost its price"));
        assert_eq!(
            (
                price.input,
                price.output,
                price.cache_read,
                price.cache_write,
                price.cache_write_1h,
                price.verified
            ),
            (
                input,
                output,
                cache_read,
                cache_write,
                cache_write_1h,
                verified
            ),
            "{id}"
        );
    }
    for p in providers() {
        for m in p.builtin {
            let priced = PRICED.iter().any(|(id, _, _)| *id == m.id);
            assert_eq!(price_of(m.id).is_some(), priced, "{}", m.id);
        }
    }
}

#[test]
fn q3_a_past_requests_cost_is_unchanged() {
    let tokens = TokenCounts {
        input: 120_000,
        output: 8_000,
        cache_read: 900_000,
        cache_write: 40_000,
        cache_write_1h: 10_000,
    };
    for (id, [input, output, cache_read, cache_write, cache_write_1h], _) in PRICED {
        let before = 0.12 * input
            + 0.008 * output
            + 0.9 * cache_read
            + 0.03 * cache_write
            + 0.01 * cache_write_1h;
        assert!((cost_usd(id, &tokens) - before).abs() < 1e-9, "{id}");
    }
    for (_, id, _) in KNOWN {
        if !PRICED.iter().any(|(priced, _, _)| *priced == id) {
            assert_eq!(cost_usd(id, &tokens), 0.0, "{id}");
        }
    }
}

#[test]
fn c01_a_past_requests_cost_from_a_stored_row_is_unchanged() {
    // A stored row's `tok_in` counts the cache tokens; `cache_write` counts the 1 hour writes.
    let (tok_in, tok_out, cache_read, cache_write, cache_write_1h) = (
        1_060_000_u64,
        8_000_u64,
        900_000_u64,
        40_000_u64,
        10_000_u64,
    );
    let tokens = TokenCounts::from_stored(tok_in, tok_out, cache_read, cache_write, cache_write_1h);
    let input = (tok_in - cache_read - cache_write) as f64 / 1e6;
    let (output, read, write, write_1h) = (
        tok_out as f64 / 1e6,
        cache_read as f64 / 1e6,
        (cache_write - cache_write_1h) as f64 / 1e6,
        cache_write_1h as f64 / 1e6,
    );
    for (id, [p_in, p_out, p_read, p_write, p_write_1h], _) in PRICED {
        let before =
            p_in * input + p_out * output + p_read * read + p_write * write + p_write_1h * write_1h;
        let cost = cost_usd(id, &tokens);
        assert!((cost - before).abs() < 1e-9, "{id}: {cost} != {before}");
    }
}
