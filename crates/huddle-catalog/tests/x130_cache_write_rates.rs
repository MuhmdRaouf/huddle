// X130: a cache write is priced at the rate of the time it is kept for: five minutes or one hour.
use huddle_catalog::prices::{TokenCounts, cost_usd};

fn writes(cache_write: u64, cache_write_1h: u64) -> TokenCounts {
    TokenCounts {
        cache_write,
        cache_write_1h,
        ..TokenCounts::default()
    }
}

fn close(got: f64, want: f64) {
    assert!((got - want).abs() < 1e-12, "{got} != {want}");
}

#[test]
fn x130_both_parts_are_priced_at_their_own_rate() {
    // 100 tokens at 10 and 200 tokens at 16 USD per million.
    close(
        cost_usd("claude-fable-5-2", &writes(300, 200)),
        100.0 * 10.0 / 1e6 + 200.0 * 16.0 / 1e6,
    );
}

#[test]
fn x130_only_one_part_is_priced_at_its_rate() {
    close(
        cost_usd("claude-fable-5-2", &writes(300, 0)),
        300.0 * 10.0 / 1e6,
    );
    close(
        cost_usd("claude-fable-5-2", &writes(300, 300)),
        300.0 * 16.0 / 1e6,
    );
}

#[test]
fn x130_a_provider_model_still_bills_cache_writes_at_zero() {
    assert_eq!(cost_usd("glm-5.3", &writes(300, 200)), 0.0);
}

#[test]
fn x130_every_claude_model_has_its_one_hour_rate() {
    for (model, one_hour) in [
        ("claude-fable-5-2", 16.0),
        ("claude-fable-5-1", 20.0),
        ("claude-opus-5-5", 8.0),
        ("claude-sonnet-5-5", 4.0),
        ("claude-haiku-5-5", 0.2),
        ("claude-haiku-4-5", 2.0),
    ] {
        close(cost_usd(model, &writes(1_000_000, 1_000_000)), one_hour);
    }
}
