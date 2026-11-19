// X142: a stored row's `tok_in` is the prompt total; the plain input is the total minus the cache tokens.
use huddle_catalog::prices::TokenCounts;

#[test]
fn x142_the_input_is_the_total_minus_the_cache_tokens() {
    let counts = TokenCounts::from_stored(1_000_000, 7, 600_000, 300_000, 200_000);
    assert_eq!(
        counts,
        TokenCounts {
            input: 100_000,
            output: 7,
            cache_read: 600_000,
            cache_write: 300_000,
            cache_write_1h: 200_000,
        }
    );
    assert_eq!(TokenCounts::from_stored(500, 0, 400, 300, 0).input, 0);
}
