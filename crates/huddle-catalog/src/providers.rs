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

/// A model whose provider states a 1M-token window: it behaves as claude-opus-5-5 at xhigh.
const fn wide(id: &'static str, label: &'static str) -> ModelRef {
    ModelRef {
        id,
        claude_id: None,
        label,
        behaves_as: Some("claude-opus-5-5"),
        default_effort: Some("xhigh"),
    }
}

/// A model with a smaller or unstated window: no behaves-as hint and no default effort.
const fn plain(id: &'static str, label: &'static str) -> ModelRef {
    ModelRef {
        id,
        claude_id: None,
        label,
        behaves_as: None,
        default_effort: None,
    }
}

// Each list names every model the provider's own model or pricing page offers on the endpoint
// the lane uses: the model setup picks first, then newest first. GLM 5.4's hints are not
// verified, and it is written with its plain id: Claude Code drops a `[1m]` row whose behaves-as
// model needs a 1M entitlement the account lacks.
const ZAI: [ModelRef; 13] = [
    wide("glm-5.4", "GLM 5.4"),
    wide("glm-5.3", "GLM 5.3"),
    wide("glm-5.3-flash", "GLM 5.3 Flash"),
    wide("glm-5.3-flashx", "GLM 5.3 FlashX"),
    wide("glm-5.3-flashx-legal", "GLM 5.3 FlashX Legal"),
    wide("glm-5.2", "GLM 5.2"),
    plain("glm-5.1", "GLM 5.1"),
    plain("glm-5-turbo", "GLM 5 Turbo"),
    plain("glm-5", "GLM 5"),
    plain("glm-4.7", "GLM 4.7"),
    plain("glm-4.6", "GLM 4.6"),
    plain("glm-4.5", "GLM 4.5"),
    plain("glm-4.5-air", "GLM 4.5 Air"),
];

// The K2 models run a 262,144-token window, far below the 1M a behaves-as hint would name.
const KIMI: [ModelRef; 6] = [
    wide("kimi-k3", "Kimi K3"),
    wide("kimi-k3.1-pro", "Kimi K3.1 Pro"),
    wide("kimi-k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed"),
    plain("kimi-k2.7-code", "Kimi K2.7 Code"),
    plain("kimi-k2.7-code-highspeed", "Kimi K2.7 Code Highspeed"),
    plain("kimi-k2.6", "Kimi K2.6"),
];

const DEEPSEEK: [ModelRef; 2] = [
    wide("deepseek-v4-pro", "DeepSeek V4 Pro"),
    wide("deepseek-flash", "DeepSeek Flash"),
];

// MiniMax-M2.7-highspeed runs a 204,800-token window, far below the 1M a behaves-as hint would
// name, and keeps its xhigh effort.
const MINIMAX: [ModelRef; 3] = [
    wide("MiniMax-M3", "MiniMax M3"),
    wide("MiniMax-M3.1-Flash", "MiniMax M3.1 Flash"),
    ModelRef {
        default_effort: Some("xhigh"),
        ..plain("MiniMax-M2.7-highspeed", "MiniMax M2.7 Highspeed")
    },
];

// Model Studio publishes ids only, so each label spells out its id.
const QWEN: [ModelRef; 22] = [
    wide("qwen3.8-max", "Qwen 3.8 Max"),
    wide("qwen4-max", "Qwen 4 Max"),
    wide("qwen3.8-flash", "Qwen 3.8 Flash"),
    plain("qwen3.8-2.4t-a95b", "Qwen 3.8 2.4T A95B"),
    plain("qwen3.8-27b", "Qwen 3.8 27B"),
    wide("qwen3.7-max", "Qwen 3.7 Max"),
    wide("qwen3.7-plus", "Qwen 3.7 Plus"),
    wide("qwen3.7-flash", "Qwen 3.7 Flash"),
    wide("qwen3.6-plus", "Qwen 3.6 Plus"),
    wide("qwen3.6-flash", "Qwen 3.6 Flash"),
    plain("qwen3.6-27b", "Qwen 3.6 27B"),
    wide("qwen3.5-plus", "Qwen 3.5 Plus"),
    wide("qwen3.5-flash", "Qwen 3.5 Flash"),
    plain("qwen3.5-397b-a17b", "Qwen 3.5 397B A17B"),
    plain("qwen3.5-122b-a10b", "Qwen 3.5 122B A10B"),
    plain("qwen3.5-27b", "Qwen 3.5 27B"),
    plain("qwen3.5-35b-a3b", "Qwen 3.5 35B A3B"),
    plain("qwen3-vl-plus", "Qwen 3 VL Plus"),
    wide("qwen3-coder-flash", "Qwen 3 Coder Flash"),
    plain("qwen-plus", "Qwen Plus"),
    plain("qwen-plus-latest", "Qwen Plus Latest"),
    plain("qwen-flash", "Qwen Flash"),
];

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
        builtin: &ZAI,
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
        builtin: &KIMI,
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
        builtin: &DEEPSEEK,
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
        builtin: &MINIMAX,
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
        builtin: &QWEN,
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
