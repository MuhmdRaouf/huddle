use huddle_catalog::models::{ModelInfo, base_id, claimed_by, claims, info_of, models_for, newest};
use huddle_catalog::prices::price_of;
use huddle_catalog::providers::{Provider, provider_by_id, providers};
use huddle_catalog::routing::{Route, decide};

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("provider")
}

fn ids(list: &[ModelInfo]) -> Vec<&str> {
    list.iter().map(|m| m.id.as_str()).collect()
}

fn host(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
}

const ALL: [&str; 5] = ["zai", "kimi", "deepseek", "minimax", "qwen"];

#[test]
fn x224_zai_builds_in_glm_5_4_only() {
    let zai = provider("zai");
    let builtin: Vec<&str> = zai.builtin.iter().map(|m| m.id).collect();
    assert_eq!(builtin, ["glm-5.4"]);
    assert_eq!(zai.ping, "glm-5.4");
    let glm = newest(zai).expect("newest");
    assert_eq!(glm.label, "GLM 5.4");
    assert_eq!(glm.behaves_as, Some("claude-opus-5-5"));
    assert_eq!(glm.default_effort, Some("xhigh"));
}

#[test]
fn x224_every_builtin_is_non_empty_and_claimed_by_its_lane() {
    for p in providers() {
        assert!(!p.builtin.is_empty(), "{}", p.id);
        for m in p.builtin {
            assert!(claims(p, m.id), "{} {}", p.id, m.id);
            assert_eq!(claimed_by(m.id).map(|c| c.id), Some(p.id), "{}", m.id);
        }
        assert!(claims(p, p.ping), "{} ping {}", p.id, p.ping);
    }
    let expected = [
        ("zai", vec!["glm-5.4"]),
        ("kimi", vec!["kimi-k3", "kimi-k2.6"]),
        ("deepseek", vec!["deepseek-v4-pro", "deepseek-flash"]),
        ("minimax", vec!["MiniMax-M3", "MiniMax-M2.7-highspeed"]),
        ("qwen", vec!["qwen3.8-max", "qwen3.8-flash"]),
    ];
    for (id, list) in expected {
        let got: Vec<&str> = provider(id).builtin.iter().map(|m| m.id).collect();
        assert_eq!(got, list, "{id}");
    }
    let pings: Vec<&str> = providers().iter().map(|p| p.ping).collect();
    assert_eq!(
        pings,
        [
            "glm-5.4",
            "kimi-k2.6",
            "deepseek-flash",
            "MiniMax-M3",
            "qwen3.8-flash"
        ]
    );
}

#[test]
fn x224_models_for_none_is_the_newest() {
    for p in providers() {
        let list = models_for(p, None);
        assert_eq!(ids(&list), [p.builtin[0].id], "{}", p.id);
    }
    let kimi = models_for(provider("kimi"), None);
    assert_eq!(kimi[0].label, "Kimi K3");
}

#[test]
fn x224_models_for_keeps_order_drops_repeats_and_unclaimed() {
    let kimi = provider("kimi");
    let chosen: Vec<String> = ["kimi-k2.6", "glm-5.4", "kimi-k3", "kimi-k2.6", "kimi-new"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let list = models_for(kimi, Some(&chosen));
    assert_eq!(ids(&list), ["kimi-k2.6", "kimi-k3", "kimi-new"]);
    assert!(models_for(kimi, Some(&[])).is_empty());
}

#[test]
fn x224_an_unknown_id_has_its_id_as_label_and_no_hints() {
    let info = info_of(provider("zai"), "glm-9.9-new");
    assert_eq!(
        info,
        ModelInfo {
            id: "glm-9.9-new".to_string(),
            claude_id: "glm-9.9-new".to_string(),
            label: "glm-9.9-new".to_string(),
            behaves_as: None,
            default_effort: None,
        }
    );
    let known = info_of(provider("kimi"), "kimi-k2.6");
    assert_eq!(known.label, "Kimi K2.6");
    assert_eq!(known.claude_id, "kimi-k2.6");
}

#[test]
fn x224_glm_5_4_writes_its_1m_id() {
    let zai = provider("zai");
    assert_eq!(zai.builtin[0].claude_id, Some("glm-5.4[1m]"));
    for id in ["glm-5.4", "glm-5.4[1m]"] {
        let info = info_of(zai, id);
        assert_eq!(info.id, "glm-5.4", "{id}");
        assert_eq!(info.claude_id, "glm-5.4[1m]", "{id}");
        assert_eq!(info.label, "GLM 5.4", "{id}");
    }
    assert_eq!(base_id("glm-5.4[1m]"), "glm-5.4");
    assert_eq!(base_id("glm-5.4"), "glm-5.4");
    assert_eq!(base_id("glm-5.4[1m][1m]"), "glm-5.4[1m]");
}

#[test]
fn x224_claimed_by_takes_the_longest_prefix() {
    assert_eq!(claimed_by("glm-5.4[1m]").map(|p| p.id), Some("zai"));
    assert_eq!(claimed_by("qwen3.8-max").map(|p| p.id), Some("qwen"));
    assert_eq!(claimed_by("MiniMax-M9").map(|p| p.id), Some("minimax"));
    assert_eq!(claimed_by("claude-opus-5-5"), None);
    assert_eq!(claimed_by("gpt-9"), None);
    assert_eq!(claimed_by(""), None);
}

#[test]
fn x224_every_models_url_is_on_the_providers_own_host() {
    for p in providers() {
        let url = p.models_url.expect("models url");
        assert!(url.starts_with("https://"), "{}", p.id);
        assert_eq!(host(url), host(p.base_url), "{}", p.id);
    }
}

#[test]
fn x224_a_1m_id_routes_as_its_base() {
    assert_eq!(decide("glm-5.4[1m]", &ALL), decide("glm-5.4", &ALL));
    assert_eq!(decide("glm-5.4[1m]", &ALL), Route::Lane(provider("zai")));
    assert_eq!(decide("glm-5.3[1m]", &ALL), Route::Lane(provider("zai")));
    assert_eq!(decide("claude-opus-5-5[1m]", &ALL), Route::Anthropic);
}

#[test]
fn x224_a_1m_provider_id_prices_as_its_base() {
    let base = price_of("glm-5.3-flash").expect("price");
    assert_eq!(price_of("glm-5.3-flash[1m]"), Some(base));
}

#[test]
fn x224_glm_5_4_has_no_price() {
    assert_eq!(price_of("glm-5.4"), None);
    assert_eq!(price_of("glm-5.4[1m]"), None);
}
