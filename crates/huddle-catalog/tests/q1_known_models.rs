//! Q1: a model list shows only the models huddle knows, out of the provider's live list, plus
//! every picked or written id; a failed listing shows the built-in list.

use huddle_catalog::models::{is_known, shown_ids};
use huddle_catalog::prices::price_of;
use huddle_catalog::providers::{Provider, provider_by_id};

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("catalog provider")
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn shown(p: &str, live: Option<&[&str]>, picked: &[&str], written: &[&str]) -> Vec<String> {
    let live = live.map(strings);
    shown_ids(
        provider(p),
        live.as_deref(),
        &strings(picked),
        &strings(written),
    )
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
fn q1_todays_zai_list_shows_only_the_named_models() {
    assert_eq!(
        shown("zai", Some(&ZAI_LIVE), &[], &[]),
        ["glm-5.3", "glm-5.3-flash", "glm-5.4"]
    );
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
fn q1_live_and_known_only() {
    for (p, live, unknown) in SHAPES {
        let got = shown(p, Some(&live), &[], &[]);
        assert_eq!(got, [live[0], live[2]], "{p}");
        assert!(!got.iter().any(|id| id == unknown), "{p}");
    }
}

#[test]
fn q1_a_picked_or_written_unknown_id_shows() {
    for (p, live, unknown) in SHAPES {
        let picked = shown(p, Some(&live), &[unknown], &[]);
        assert_eq!(picked, [live[0], unknown, live[2]], "{p} picked");
        let written = shown(p, Some(&live), &[], &[unknown]);
        assert_eq!(written, [live[0], unknown, live[2]], "{p} written");
        let off_list = format!("{unknown}-gone");
        let both = shown(p, Some(&live), &[&off_list], &[&format!("{off_list}[1m]")]);
        assert_eq!(
            both,
            [live[0], live[2], off_list.as_str()],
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
fn q1_the_known_lists_are_the_named_models_only() {
    let want: [(&str, &[&str]); 5] = [
        ("zai", &["glm-5.4", "glm-5.3", "glm-5.3-flash"]),
        ("kimi", &["kimi-k3", "kimi-k2.6"]),
        ("deepseek", &["deepseek-v4-pro", "deepseek-flash"]),
        ("minimax", &["MiniMax-M3", "MiniMax-M2.7-highspeed"]),
        ("qwen", &["qwen3.8-max", "qwen3.8-flash"]),
    ];
    for (p, known) in want {
        let got: Vec<&str> = provider(p).builtin.iter().map(|m| m.id).collect();
        assert_eq!(got, known, "{p}");
    }
}

#[test]
fn q1_a_price_alone_does_not_make_a_model_known() {
    for (p, id) in [("zai", "glm-5.3-flashx"), ("minimax", "MiniMax-M2.7")] {
        assert!(price_of(id).is_some(), "{id}");
        assert!(!is_known(provider(p), id), "{id}");
        assert!(shown(p, Some(&[id]), &[], &[]).is_empty(), "{id}");
        assert_eq!(shown(p, Some(&[id]), &[id], &[]), [id], "{id} picked");
    }
}
