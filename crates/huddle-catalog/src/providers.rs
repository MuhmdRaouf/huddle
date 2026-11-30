//! The five providers' fixed data: what the router and setup read, as one static table.
//!
//! Covers id, display, slash command, env prefix, endpoint, key env names, key
//! file, billing and keys URLs, the strip list, the lane's model prefixes, the built-in model
//! list, the check model and the model list URL. The job engine's fields (branch prefix,
//! harness, tier names, agents, auth) are not catalog data.

/// One catalog model: its id, the id Claude Code uses when it differs, its display label, the
/// Claude model it behaves as and its default reasoning effort. `None` where the provider
/// publishes no figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelRef {
    pub id: &'static str,
    /// The id Claude Code writes when it differs from `id`.
    pub claude_id: Option<&'static str>,
    pub label: &'static str,
    pub behaves_as: Option<&'static str>,
    pub default_effort: Option<&'static str>,
}

/// One provider as the router and setup read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    pub id: &'static str,
    pub display: &'static str,
    /// The family word that starts each model's label, cased as the provider writes it
    /// (`GLM`, `DeepSeek`); matched against the start of a model id without regard to case.
    pub model_family: &'static str,
    pub slash: &'static str,
    pub env_prefix: &'static str,
    pub base_url: &'static str,
    /// API key environment variables in priority order (qwen also accepts DASHSCOPE_API_KEY).
    pub key_env: &'static [&'static str],
    /// The billing or top-up page, named when the provider refuses for lack of balance.
    pub billing_url: &'static str,
    /// The page where the user creates an API key.
    pub keys_url: &'static str,
    /// Request fields this provider rejects; the router strips them from provider-bound requests.
    pub strip: &'static [&'static str],
    /// The model id prefixes the provider's lane claims in huddle-router.
    pub model_prefixes: &'static [&'static str],
    /// The models huddle knows by name, newest first; never empty. A model list shows a live id
    /// only when it is here (`models::is_known`).
    pub builtin: &'static [ModelRef],
    /// The model a key check asks for.
    pub ping: &'static str,
    /// The provider's model list endpoint, or `None` when it has none.
    pub models_url: Option<&'static str>,
    /// Where the provider reports quota or balance; always on the provider's own API host.
    pub quota: Quota,
}

/// How a provider reports what is left of the plan or the balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quota {
    /// No quota or balance API; the dashboard links to the provider's console.
    None,
    /// Z.ai's plan limits: usage windows with reset times.
    Zai(&'static str),
    /// A money balance with no reset (DeepSeek, Kimi).
    Balance(&'static str),
    /// MiniMax's plan remains: a usage window with a reset. Its answer shape is not yet
    /// confirmed against a live key.
    MiniMax(&'static str),
}

impl Quota {
    /// The URL to ask, or `None` when the provider has no quota API.
    pub fn url(self) -> Option<&'static str> {
        match self {
            Quota::None => None,
            Quota::Zai(url) | Quota::Balance(url) | Quota::MiniMax(url) => Some(url),
        }
    }
}

// GLM 5.4's behaves-as hint and effort are not verified.
// GLM 5.4 is written with its plain id: Claude Code drops a `[1m]` row whose behaves-as model
// needs a 1M entitlement the account lacks.
const GLM_5_4: ModelRef = ModelRef {
    id: "glm-5.4",
    claude_id: None,
    label: "GLM 5.4",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const GLM_5_3: ModelRef = ModelRef {
    id: "glm-5.3",
    claude_id: None,
    label: "GLM 5.3",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const GLM_5_3_FLASH: ModelRef = ModelRef {
    id: "glm-5.3-flash",
    claude_id: None,
    label: "GLM 5.3 Flash",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const KIMI_K3: ModelRef = ModelRef {
    id: "kimi-k3",
    claude_id: None,
    label: "Kimi K3",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

// Moonshot publishes no effort control for kimi-k2.6, and its 262,144-token window is far below
// the 1M a behaves-as hint would name, so those stay unset.
const KIMI_K2_6: ModelRef = ModelRef {
    id: "kimi-k2.6",
    claude_id: None,
    label: "Kimi K2.6",
    behaves_as: None,
    default_effort: None,
};

const DEEPSEEK_V4_PRO: ModelRef = ModelRef {
    id: "deepseek-v4-pro",
    claude_id: None,
    label: "DeepSeek V4 Pro",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const DEEPSEEK_FLASH: ModelRef = ModelRef {
    id: "deepseek-flash",
    claude_id: None,
    label: "DeepSeek Flash",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const MINIMAX_M3: ModelRef = ModelRef {
    id: "MiniMax-M3",
    claude_id: None,
    label: "MiniMax M3",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

// MiniMax-M2.7-highspeed runs a 204,800-token window, far below the 1M a behaves-as hint would
// name.
const MINIMAX_M2_7_HIGHSPEED: ModelRef = ModelRef {
    id: "MiniMax-M2.7-highspeed",
    claude_id: None,
    label: "MiniMax M2.7 Highspeed",
    behaves_as: None,
    default_effort: Some("xhigh"),
};

const QWEN_3_8_MAX: ModelRef = ModelRef {
    id: "qwen3.8-max",
    claude_id: None,
    label: "Qwen 3.8 Max",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

const QWEN_3_8_FLASH: ModelRef = ModelRef {
    id: "qwen3.8-flash",
    claude_id: None,
    label: "Qwen 3.8 Flash",
    behaves_as: Some("claude-opus-5-5"),
    default_effort: Some("xhigh"),
};

/// The five providers in compiled order; lanes and lists use this order.
static PROVIDERS: [Provider; 5] = [
    Provider {
        id: "zai",
        display: "Z.ai GLM",
        model_family: "GLM",
        slash: "/huddle:zai:",
        env_prefix: "ZAI",
        base_url: "https://api.z.ai/api/anthropic",
        key_env: &["ZAI_API_KEY"],
        billing_url: "https://z.ai/manage-apikey/billing",
        keys_url: "https://z.ai/manage-apikey/apikey-list",
        quota: Quota::Zai("https://api.z.ai/api/monitor/usage/quota/limit"),
        strip: &[],
        model_prefixes: &["glm-"],
        builtin: &[GLM_5_4, GLM_5_3, GLM_5_3_FLASH],
        ping: "glm-5.4",
        // Z.ai documents no list endpoint; unverified: not tried with a live key.
        models_url: Some("https://api.z.ai/api/paas/v4/models"),
    },
    Provider {
        id: "kimi",
        display: "Moonshot Kimi",
        model_family: "Kimi",
        slash: "/huddle:kimi:",
        env_prefix: "KIMI",
        base_url: "https://api.moonshot.ai/anthropic",
        key_env: &["KIMI_API_KEY"],
        billing_url: "https://platform.kimi.ai/console",
        keys_url: "https://platform.kimi.ai/console/api-keys",
        quota: Quota::Balance("https://api.moonshot.ai/v1/users/me/balance"),
        strip: &[],
        model_prefixes: &["kimi-"],
        builtin: &[KIMI_K3, KIMI_K2_6],
        ping: "kimi-k2.6",
        // unverified: not tried with a live key.
        models_url: Some("https://api.moonshot.ai/v1/models"),
    },
    Provider {
        id: "deepseek",
        display: "DeepSeek",
        model_family: "DeepSeek",
        slash: "/huddle:deepseek:",
        env_prefix: "DEEPSEEK",
        base_url: "https://api.deepseek.com/anthropic",
        key_env: &["DEEPSEEK_API_KEY"],
        billing_url: "https://platform.deepseek.com/top_up",
        keys_url: "https://platform.deepseek.com/api_keys",
        quota: Quota::Balance("https://api.deepseek.com/user/balance"),
        strip: &[],
        model_prefixes: &["deepseek-"],
        builtin: &[DEEPSEEK_V4_PRO, DEEPSEEK_FLASH],
        ping: "deepseek-flash",
        // DeepSeek documents no list endpoint; unverified: not tried with a live key.
        models_url: Some("https://api.deepseek.com/models"),
    },
    Provider {
        id: "minimax",
        display: "MiniMax",
        model_family: "MiniMax",
        slash: "/huddle:minimax:",
        env_prefix: "MINIMAX",
        base_url: "https://api.minimax.io/anthropic",
        key_env: &["MINIMAX_API_KEY"],
        billing_url: "https://platform.minimax.io/user-center/payment/balance",
        keys_url: "https://platform.minimax.io/console/access",
        quota: Quota::MiniMax("https://api.minimax.io/v1/token_plan/remains"),
        strip: &[],
        model_prefixes: &["MiniMax-"],
        builtin: &[MINIMAX_M3, MINIMAX_M2_7_HIGHSPEED],
        ping: "MiniMax-M3",
        // unverified: not tried with a live key.
        models_url: Some("https://api.minimax.io/v1/models"),
    },
    Provider {
        id: "qwen",
        display: "Alibaba Qwen",
        model_family: "Qwen",
        slash: "/huddle:qwen:",
        env_prefix: "QWEN",
        base_url: "https://dashscope-intl.aliyuncs.com/apps/anthropic",
        key_env: &["QWEN_API_KEY", "DASHSCOPE_API_KEY"],
        billing_url: "https://usercenter2-intl.aliyun.com/billing",
        keys_url: "https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key",
        quota: Quota::None,
        // Qwen rejects context_management.
        strip: &["context_management"],
        // "qwen" without a dash: it also claims qwen3.8-max and qwen3.8-flash.
        model_prefixes: &["qwen"],
        builtin: &[QWEN_3_8_MAX, QWEN_3_8_FLASH],
        ping: "qwen3.8-flash",
        // unverified: not tried with a live key.
        models_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/models"),
    },
];

/// The five providers, zai, kimi, deepseek, minimax, qwen, in that order.
pub fn providers() -> &'static [Provider] {
    &PROVIDERS
}

/// The provider with this id, or None.
pub fn provider_by_id(id: &str) -> Option<&'static Provider> {
    providers().iter().find(|p| p.id == id)
}

/// The five provider ids, in compiled order.
pub fn provider_ids() -> [&'static str; 5] {
    ["zai", "kimi", "deepseek", "minimax", "qwen"]
}

#[cfg(test)]
mod quota_tests {
    use super::*;

    fn host(url: &str) -> &str {
        url.split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or("")
    }

    #[test]
    fn d5_every_quota_url_is_on_the_providers_own_host() {
        for provider in providers() {
            if let Some(url) = provider.quota.url() {
                assert!(url.starts_with("https://"), "{}", provider.id);
                assert_eq!(host(url), host(provider.base_url), "{}", provider.id);
            }
        }
    }

    #[test]
    fn d5_qwen_has_no_quota_api_and_the_rest_do() {
        assert_eq!(provider_by_id("qwen").map(|p| p.quota), Some(Quota::None));
        for id in ["zai", "kimi", "deepseek", "minimax"] {
            assert!(
                provider_by_id(id).and_then(|p| p.quota.url()).is_some(),
                "{id}"
            );
        }
    }
}
