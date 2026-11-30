use huddle_catalog::providers::{provider_by_id, provider_ids, providers};

/// One row of the keys table: provider, key env names, billing and keys URLs, strip
/// list, model prefixes.
type KeyRow = (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);

#[test]
fn there_are_five_providers_in_the_compiled_order() {
    let ids: Vec<_> = providers().iter().map(|p| p.id).collect();
    assert_eq!(ids, ["zai", "kimi", "deepseek", "minimax", "qwen"]);
    assert_eq!(
        provider_ids(),
        ["zai", "kimi", "deepseek", "minimax", "qwen"]
    );
    assert!(provider_by_id("madeup").is_none());
}

#[test]
fn display_slash_prefix_and_endpoint_are_the_table_values() {
    let want = [
        (
            "zai",
            "Z.ai GLM",
            "/huddle:zai:",
            "ZAI",
            "https://api.z.ai/api/anthropic",
        ),
        (
            "kimi",
            "Moonshot Kimi",
            "/huddle:kimi:",
            "KIMI",
            "https://api.moonshot.ai/anthropic",
        ),
        (
            "deepseek",
            "DeepSeek",
            "/huddle:deepseek:",
            "DEEPSEEK",
            "https://api.deepseek.com/anthropic",
        ),
        (
            "minimax",
            "MiniMax",
            "/huddle:minimax:",
            "MINIMAX",
            "https://api.minimax.io/anthropic",
        ),
        (
            "qwen",
            "Alibaba Qwen",
            "/huddle:qwen:",
            "QWEN",
            "https://dashscope-intl.aliyuncs.com/apps/anthropic",
        ),
    ];
    for (id, display, slash, prefix, url) in want {
        let p = provider_by_id(id).expect("provider");
        assert_eq!(
            (p.display, p.slash, p.env_prefix, p.base_url),
            (display, slash, prefix, url),
            "{id}"
        );
    }
}

#[test]
fn keys_billing_strip_and_prefixes_are_the_table_values() {
    let want: [KeyRow; 5] = [
        (
            "zai",
            &["ZAI_API_KEY"],
            "https://z.ai/manage-apikey/billing",
            "https://z.ai/manage-apikey/apikey-list",
            &[],
            &["glm-"],
        ),
        (
            "kimi",
            &["KIMI_API_KEY"],
            "https://platform.kimi.ai/console",
            "https://platform.kimi.ai/console/api-keys",
            &[],
            &["kimi-"],
        ),
        (
            "deepseek",
            &["DEEPSEEK_API_KEY"],
            "https://platform.deepseek.com/top_up",
            "https://platform.deepseek.com/api_keys",
            &[],
            &["deepseek-"],
        ),
        (
            "minimax",
            &["MINIMAX_API_KEY"],
            "https://platform.minimax.io/user-center/payment/balance",
            "https://platform.minimax.io/console/access",
            &[],
            &["MiniMax-"],
        ),
        (
            "qwen",
            &["QWEN_API_KEY", "DASHSCOPE_API_KEY"],
            "https://usercenter2-intl.aliyun.com/billing",
            "https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key",
            &["context_management"],
            &["qwen"],
        ),
    ];
    for (id, key_env, billing, keys, strip, prefixes) in want {
        let p = provider_by_id(id).expect("provider");
        assert_eq!(p.key_env, key_env, "{id}");
        assert_eq!(p.billing_url, billing, "{id}");
        assert_eq!(p.keys_url, keys, "{id}");
        assert_eq!(p.strip, strip, "{id}");
        assert_eq!(p.model_prefixes, prefixes, "{id}");
    }
}

#[test]
fn nothing_is_shared_between_providers() {
    let all = providers();
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a.id, b.id);
            assert_ne!(a.display, b.display);
            assert_ne!(a.env_prefix, b.env_prefix);
            assert!(
                a.key_env.iter().all(|k| !b.key_env.contains(k)),
                "{} {}",
                a.id,
                b.id
            );
            for m in a.builtin {
                assert!(
                    b.builtin.iter().all(|o| o.id != m.id),
                    "{} {} {}",
                    a.id,
                    b.id,
                    m.id
                );
            }
        }
    }
}

#[test]
fn each_model_is_claimed_by_its_own_prefixes_and_no_prefix_claims_claude() {
    for p in providers() {
        for prefix in p.model_prefixes {
            assert!(
                !"claude-opus-5-5".starts_with(prefix),
                "{} prefix {prefix}",
                p.id
            );
        }
        for id in p.builtin.iter().map(|m| m.id) {
            assert!(
                p.model_prefixes.iter().any(|x| id.starts_with(x)),
                "{} model {id}",
                p.id
            );
            for other in providers().iter().filter(|o| o.id != p.id) {
                assert!(
                    !other.model_prefixes.iter().any(|x| id.starts_with(x)),
                    "{id} also claimed by {}",
                    other.id
                );
            }
        }
    }
}
