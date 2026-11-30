//! P1: every model huddle writes to `/model` has a neat label without dashes, and GLM 5.4 is
//! written with its plain id.

use huddle_catalog::models::{info_of, models_for, neat_label};
use huddle_catalog::providers::{Provider, provider_by_id};

fn provider(id: &str) -> &'static Provider {
    provider_by_id(id).expect("provider")
}

#[test]
fn p1_glm_5_4_is_written_with_its_plain_id() {
    let zai = provider("zai");
    for id in ["glm-5.4", "glm-5.4[1m]"] {
        let info = info_of(zai, id);
        assert_eq!(info.id, "glm-5.4", "{id}");
        assert_eq!(info.claude_id, "glm-5.4", "{id}");
        assert_eq!(info.label, "GLM 5.4", "{id}");
    }
    assert!(zai.builtin.iter().all(|m| m.claude_id.is_none()));
}

#[test]
fn p1_zai_names_every_model_the_owner_uses_newest_first() {
    let zai = provider("zai");
    let named: Vec<(&str, &str)> = zai.builtin.iter().map(|m| (m.id, m.label)).collect();
    assert_eq!(
        named[..3],
        [
            ("glm-5.4", "GLM 5.4"),
            ("glm-5.3", "GLM 5.3"),
            ("glm-5.3-flash", "GLM 5.3 Flash"),
        ]
    );
    let chosen = ["glm-5.3-flash".to_string()];
    let flash = models_for(zai, Some(&chosen));
    assert_eq!(flash[0].label, "GLM 5.3 Flash");
}

#[test]
fn p1_neat_label_names_each_providers_id_shape() {
    let cases = [
        ("zai", "glm-5.3-flashx", "GLM 5.3 Flashx"),
        ("zai", "glm-5.5[1m]", "GLM 5.5"),
        ("kimi", "kimi-k9", "Kimi K9"),
        ("kimi", "kimi-k2.6-turbo", "Kimi K2.6 Turbo"),
        ("deepseek", "deepseek-v5-lite", "DeepSeek V5 Lite"),
        ("minimax", "MiniMax-M4-highspeed", "MiniMax M4 Highspeed"),
        ("qwen", "qwen3.9-plus", "Qwen 3.9 Plus"),
        ("qwen", "qwen-coder_plus", "Qwen Coder Plus"),
    ];
    for (p, id, want) in cases {
        let label = neat_label(provider(p), id);
        assert_eq!(label, want, "{p} {id}");
        assert!(!label.contains('-'), "{label}");
    }
}

#[test]
fn p1_an_id_only_the_live_list_has_gets_a_neat_label() {
    let info = info_of(provider("zai"), "glm-9.9-new");
    assert_eq!(info.claude_id, "glm-9.9-new");
    assert_eq!(info.label, "GLM 9.9 New");
    assert_eq!(info.behaves_as, None);
    assert_eq!(info.default_effort, None);
}

#[test]
fn p1_every_built_in_label_is_neat() {
    for p in huddle_catalog::providers::providers() {
        for model in p.builtin {
            assert!(!model.label.contains('-'), "{}", model.label);
            assert_ne!(model.label, model.id);
        }
    }
}
