use huddle_catalog::prices::{is_api_equivalent, price_of};

/// Every Claude model on platform.claude.com/docs/en/about-claude/pricing, read 2026-11-20:
/// (id, input, output, 5 minute cache write, 1 hour cache write, cache read) in USD per million.
const PUBLISHED: [(&str, f64, f64, f64, f64, f64); 21] = [
    ("claude-fable-5-2", 8.0, 40.0, 10.0, 16.0, 0.2),
    ("claude-mythos-5-2", 8.0, 40.0, 10.0, 16.0, 0.2),
    ("claude-fable-5-1", 10.0, 50.0, 12.5, 20.0, 0.25),
    ("claude-mythos-5-1", 10.0, 50.0, 12.5, 20.0, 0.25),
    ("claude-fable-5", 10.0, 50.0, 12.5, 20.0, 1.0),
    ("claude-mythos-5", 10.0, 50.0, 12.5, 20.0, 1.0),
    ("claude-opus-5-5", 4.0, 20.0, 5.0, 8.0, 0.2),
    ("claude-opus-5", 5.0, 25.0, 6.25, 10.0, 0.5),
    ("claude-opus-4-8", 5.0, 25.0, 6.25, 10.0, 0.5),
    ("claude-opus-4-7", 5.0, 25.0, 6.25, 10.0, 0.5),
    ("claude-opus-4-6", 5.0, 25.0, 6.25, 10.0, 0.5),
    ("claude-opus-4-5", 5.0, 25.0, 6.25, 10.0, 0.5),
    ("claude-opus-4-1", 15.0, 75.0, 18.75, 30.0, 1.5),
    ("claude-opus-4", 15.0, 75.0, 18.75, 30.0, 1.5),
    ("claude-sonnet-5-5", 2.0, 10.0, 2.5, 4.0, 0.1),
    ("claude-sonnet-5", 2.0, 10.0, 2.5, 4.0, 0.2),
    ("claude-sonnet-4-6", 3.0, 15.0, 3.75, 6.0, 0.3),
    ("claude-sonnet-4-5", 3.0, 15.0, 3.75, 6.0, 0.3),
    ("claude-sonnet-4", 3.0, 15.0, 3.75, 6.0, 0.3),
    ("claude-haiku-5-5", 0.1, 0.5, 0.125, 0.2, 0.01),
    ("claude-haiku-4-5", 1.0, 5.0, 1.25, 2.0, 0.1),
];

#[test]
fn x190_every_published_claude_model_is_priced() {
    for (id, input, output, write_5m, write_1h, read) in PUBLISHED {
        let price = price_of(id).unwrap_or_else(|| panic!("{id} has no price"));
        assert_eq!(price.input, input, "{id} input");
        assert_eq!(price.output, output, "{id} output");
        assert_eq!(price.cache_write, write_5m, "{id} 5 minute cache write");
        assert_eq!(price.cache_write_1h, write_1h, "{id} 1 hour cache write");
        assert_eq!(price.cache_read, read, "{id} cache read");
        assert!(price.verified, "{id}");
        assert!(is_api_equivalent(id), "{id}");
    }
}

#[test]
fn x190_dated_and_aliased_ids_find_their_row() {
    let dated = [
        ("claude-fable-5-20261001", "claude-fable-5"),
        ("claude-opus-5-20261001[1m]", "claude-opus-5"),
        ("claude-opus-5-5-20261101", "claude-opus-5-5"),
        ("claude-sonnet-5-20261001", "claude-sonnet-5"),
        ("claude-opus-4-1-20250805", "claude-opus-4-1"),
        ("claude-opus-4-20250514", "claude-opus-4"),
        ("claude-sonnet-4-20250514", "claude-sonnet-4"),
        ("claude-mythos-5-1-20261001", "claude-mythos-5-1"),
    ];
    for (id, row) in dated {
        assert_eq!(price_of(id), price_of(row), "{id} finds the {row} row");
        assert!(price_of(id).is_some(), "{id}");
    }
    // A longer id never takes a shorter model's row.
    for id in [
        "claude-opus-5-6",
        "claude-sonnet-5-6",
        "claude-fable-5-3",
        "claude-opus-4-9",
    ] {
        assert_eq!(price_of(id), None, "{id} is not a published model");
    }
    let same_row = |a: &str, b: &str| match (price_of(a), price_of(b)) {
        (Some(a), Some(b)) => std::ptr::eq(a, b),
        _ => false,
    };
    assert!(!same_row("claude-opus-5-5", "claude-opus-5"));
    assert!(!same_row("claude-opus-4-1", "claude-opus-4"));
    assert!(!same_row("claude-fable-5-1", "claude-fable-5"));
    assert!(same_row("claude-opus-4-1-20250805", "claude-opus-4-1"));
}

#[test]
fn x201_a_dated_opus_4_id_takes_the_opus_4_row() {
    let same_row = |a: &str, b: &str| match (price_of(a), price_of(b)) {
        (Some(a), Some(b)) => std::ptr::eq(a, b),
        _ => false,
    };
    assert!(same_row("claude-opus-4-20250514", "claude-opus-4"));
    assert!(!same_row("claude-opus-4-20250514", "claude-opus-4-1"));
    assert!(same_row("claude-sonnet-4-20250514", "claude-sonnet-4"));
}
