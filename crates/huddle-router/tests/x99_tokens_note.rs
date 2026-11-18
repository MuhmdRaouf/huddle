//! X99: a history row without token counts says why.

use huddle_history::{CREDIT_WAIT_MS, Row};
use huddle_router::tokens_note::tokens_note;

const NOW: u64 = 10_000_000_000;

fn row(lane: &str, status: u16, age_ms: u64) -> Row {
    Row {
        at_ms: NOW - age_ms,
        model: "m".into(),
        lane: lane.into(),
        status,
        ..Row::default()
    }
}

#[test]
fn x99_known_tokens_have_no_note() {
    let mut r = row("anthropic", 200, 2 * CREDIT_WAIT_MS);
    r.tokens_in = Some(10);
    assert_eq!(tokens_note(&r, NOW), None);
    let mut only_out = row("zai", 200, 2 * CREDIT_WAIT_MS);
    only_out.tokens_out = Some(5);
    assert_eq!(tokens_note(&only_out, NOW), None);
}

#[test]
fn x99_a_cancelled_row_says_client_left() {
    let young = tokens_note(&row("anthropic", 499, 1_000), NOW).map(|n| n.0);
    let old = tokens_note(&row("zai", 499, 2 * CREDIT_WAIT_MS), NOW).map(|n| n.0);
    assert_eq!(young, Some("client_left"));
    assert_eq!(old, Some("client_left"));
}

#[test]
fn x99_a_young_row_without_tokens_says_waiting() {
    let r = row("anthropic", 200, CREDIT_WAIT_MS - 1);
    assert_eq!(tokens_note(&r, NOW).map(|n| n.0), Some("waiting"));
}

#[test]
fn x99_an_old_claude_row_without_tokens_says_not_in_log() {
    let r = row("anthropic", 200, CREDIT_WAIT_MS);
    assert_eq!(tokens_note(&r, NOW).map(|n| n.0), Some("not_in_log"));
}

#[test]
fn x99_an_old_provider_row_without_tokens_says_no_usage() {
    let r = row("zai", 200, CREDIT_WAIT_MS);
    assert_eq!(tokens_note(&r, NOW).map(|n| n.0), Some("no_usage"));
}

#[test]
fn x99_an_error_row_with_zero_tokens_has_no_note() {
    let mut r = row("zai", 500, 2 * CREDIT_WAIT_MS);
    r.tokens_in = Some(0);
    r.cache_read = Some(0);
    r.cache_write = Some(0);
    r.tokens_out = Some(0);
    assert_eq!(tokens_note(&r, NOW), None);
}

#[test]
fn x102_a_cache_only_row_has_known_usage_and_no_note() {
    let mut r = row("anthropic", 200, 2 * CREDIT_WAIT_MS);
    r.cache_read = Some(40);
    assert_eq!(tokens_note(&r, NOW), None);
}

#[test]
fn x102_a_provider_row_never_waits_for_the_session_log() {
    let r = row("zai", 200, 1_000);
    assert_eq!(tokens_note(&r, NOW).map(|n| n.0), Some("no_usage"));
}
