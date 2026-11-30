//! Q1: a model list shows the models huddle knows out of the provider's live list first, then the
//! live ones it does not know (Q4), then every picked or written id; a failed listing shows the
//! built-in list.

use huddle_catalog::models::is_known;
use huddle_catalog::prices::price_of;
use huddle_catalog::providers::{Provider, provider_by_id};
use huddle_catalog::shown::shown_list;

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("catalog provider")
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn shown(p: &str, live: Option<&[&str]>, picked: &[&str], written: &[&str]) -> Vec<String> {
    let live = live.map(strings);
    shown_list(
        provider(p),
        live.as_deref(),
        &strings(picked),
        &strings(written),
    )
    .rows
    .into_iter()
    .map(|row| row.id)
    .collect()
}

const ZAI_LIVE: [&str; 13] = [
    "glm-4.5",
    "glm-4.5-air",
    "glm-4.6",
    "glm-4.7",
    "glm-5",
    "glm-5-turbo",
    "glm-5.1",
    "glm-5.2",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.3-flashx",
    "glm-5.3-flashx-legal",
    "glm-5.4",
];

#[test]
fn q1_todays_zai_list_shows_every_model_huddle_names() {
    assert_eq!(shown("zai", Some(&ZAI_LIVE), &[], &[]), ZAI_LIVE);
}

/// One live list per provider shape: two known ids around an unknown one.
const SHAPES: [(&str, [&str; 3], &str); 5] = [
    (
        "zai",
        ["glm-5.4", "glm-9-mystery", "glm-5.3"],
        "glm-9-mystery",
    ),
    ("kimi", ["kimi-k3", "kimi-k9", "kimi-k2.6"], "kimi-k9"),
    (
        "deepseek",
        ["deepseek-v4-pro", "deepseek-v9", "deepseek-flash"],
        "deepseek-v9",
    ),
    (
        "minimax",
        ["MiniMax-M3", "MiniMax-M9", "MiniMax-M2.7-highspeed"],
        "MiniMax-M9",
    ),
    (
        "qwen",
        ["qwen3.8-max", "qwen9-turbo", "qwen3.8-flash"],
        "qwen9-turbo",
    ),
];

#[test]
fn q1_live_known_first_then_the_unknown_ones() {
    for (p, live, unknown) in SHAPES {
        let got = shown(p, Some(&live), &[], &[]);
        assert_eq!(got, [live[0], live[2], unknown], "{p}");
    }
}

#[test]
fn q1_a_picked_or_written_unknown_id_shows() {
    for (p, live, unknown) in SHAPES {
        let picked = shown(p, Some(&live), &[unknown], &[]);
        assert_eq!(picked, [live[0], live[2], unknown], "{p} picked");
        let written = shown(p, Some(&live), &[], &[unknown]);
        assert_eq!(written, [live[0], live[2], unknown], "{p} written");
        let off_list = format!("{unknown}-gone");
        let both = shown(p, Some(&live), &[&off_list], &[&format!("{off_list}[1m]")]);
        assert_eq!(
            both,
            [live[0], live[2], unknown, off_list.as_str()],
            "{p} off the list"
        );
    }
}

#[test]
fn q1_a_failed_listing_shows_the_built_in_list_and_the_picks() {
    for (p, _, unknown) in SHAPES {
        let built_in: Vec<&str> = provider(p).builtin.iter().map(|m| m.id).collect();
        assert_eq!(shown(p, None, &[], &[]), built_in, "{p}");
        let mut with_pick = built_in.clone();
        with_pick.push(unknown);
        assert_eq!(shown(p, None, &[unknown], &[]), with_pick, "{p} picked");
        assert_eq!(shown(p, None, &[], &[unknown]), with_pick, "{p} written");
    }
}

#[test]
fn q1_written_ids_of_another_provider_never_show() {
    assert_eq!(
        shown(
            "kimi",
            Some(&["kimi-k3"]),
            &[],
            &["glm-5.4", "claude-opus-5-5"]
        ),
        ["kimi-k3"]
    );
}

#[test]
fn q1_the_known_lists_keep_the_named_models() {
    let want: [(&str, &[&str]); 5] = [
        ("zai", &["glm-5.4", "glm-5.3", "glm-5.3-flash"]),
        ("kimi", &["kimi-k3", "kimi-k2.6"]),
        ("deepseek", &["deepseek-v4-pro", "deepseek-flash"]),
        ("minimax", &["MiniMax-M3", "MiniMax-M2.7-highspeed"]),
        ("qwen", &["qwen3.8-max", "qwen3.8-flash"]),
    ];
    for (p, known) in want {
        assert!(known.iter().all(|id| is_known(provider(p), id)), "{p}");
    }
}

#[test]
fn q1_a_price_alone_does_not_make_a_model_known() {
    let (p, id) = ("minimax", "MiniMax-M2.7");
    assert!(price_of(id).is_some());
    assert!(!is_known(provider(p), id));
    assert_eq!(
        shown(p, None, &[], &[]).iter().filter(|s| *s == id).count(),
        0
    );
    assert_eq!(shown(p, Some(&[id]), &[], &[]), [id], "live: shown as new");
}
