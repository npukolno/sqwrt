//! Well-known providers: where their API lives, which protocol it speaks and
//! where to get a key. Still data, not code: picking one only fills in the
//! URL and protocol that discovery would otherwise have to find.
//!
//! Subscriptions are here only where a sign-in is possible: ChatGPT plans
//! through Sign in with ChatGPT, Google accounts through the Gemini CLI's
//! OAuth client, Kiro and the coding subscriptions of [`crate::oauth`] the
//! way their own clients sign in, and coding plans that hand out keys for
//! third-party tools.

use crate::Protocol;
use crate::oauth::SERVICES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    /// Default provider id, as in `openai/gpt-5`.
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub protocol: Protocol,
    /// Where to create an API key; None for local servers that need none.
    pub key_url: Option<&'static str>,
    /// Accounts are added by signing in, not with keys.
    pub sign_in: bool,
}

impl Preset {
    pub fn local(&self) -> bool {
        self.key_url.is_none() && !self.sign_in
    }
}

const fn cloud(id: &'static str, name: &'static str, url: &'static str, key_url: &'static str) -> Preset {
    Preset { id, name, url, protocol: Protocol::OpenAi, key_url: Some(key_url), sign_in: false }
}

/// The line of the subscription `id` in [`SERVICES`]. An id that is not
/// there does not build.
const fn signed_in(id: &str) -> Preset {
    let mut i = 0;
    while i < SERVICES.len() {
        let s = &SERVICES[i];
        if same(s.id, id) {
            return Preset { id: s.id, name: s.title, url: s.base, protocol: s.protocol, key_url: None, sign_in: true };
        }
        i += 1;
    }
    panic!("a sign-in in the catalog is not in oauth::SERVICES");
}

/// `a == b`, which a `const fn` cannot say of strings.
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Most used first.
pub const CATALOG: &[Preset] = &[
    Preset {
        id: "chatgpt",
        name: "ChatGPT plan",
        url: crate::chatgpt::RESOURCE,
        protocol: Protocol::Responses,
        key_url: None,
        sign_in: true,
    },
    // A Google account through Cloud Code Assist: the Gemini CLI's own OAuth
    // client against the same backend Antigravity uses.
    Preset {
        id: "antigravity",
        name: "Google Antigravity",
        url: crate::google::BASE,
        protocol: Protocol::Google,
        key_url: None,
        sign_in: true,
    },
    // A Kiro subscription through the same runtime the Kiro IDE and
    // kiro-cli talk to, signed in the way they sign in.
    Preset {
        id: "kiro",
        name: "Kiro subscription",
        url: crate::kiro::BASE,
        protocol: Protocol::Kiro,
        key_url: None,
        sign_in: true,
    },
    signed_in("claude"),
    signed_in("copilot"),
    signed_in("devin"),
    cloud("openai", "OpenAI", "https://api.openai.com/v1", "https://platform.openai.com/api-keys"),
    Preset {
        id: "anthropic",
        name: "Anthropic",
        url: "https://api.anthropic.com/v1",
        protocol: Protocol::Anthropic,
        key_url: Some("https://console.anthropic.com/settings/keys"),
        sign_in: false,
    },
    // Gemini's own API: its thinking, thought signatures and pictures as
    // Gemini has them, which its OpenAI-compatible endpoint loses.
    Preset {
        id: "google",
        name: "Google Gemini",
        url: "https://generativelanguage.googleapis.com/v1beta",
        protocol: Protocol::Gemini,
        key_url: Some("https://aistudio.google.com/apikey"),
        sign_in: false,
    },
    cloud("xai", "xAI Grok", "https://api.x.ai/v1", "https://console.x.ai"),
    cloud("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", "https://openrouter.ai/keys"),
    cloud("deepseek", "DeepSeek", "https://api.deepseek.com/v1", "https://platform.deepseek.com/api_keys"),
    cloud("mistral", "Mistral", "https://api.mistral.ai/v1", "https://console.mistral.ai/api-keys"),
    cloud("groq", "Groq", "https://api.groq.com/openai/v1", "https://console.groq.com/keys"),
    cloud("moonshot", "Moonshot Kimi", "https://api.moonshot.ai/v1", "https://platform.moonshot.ai/console/api-keys"),
    cloud("zai", "Z.ai GLM", "https://api.z.ai/api/paas/v4", "https://z.ai/manage-apikey/apikey-list"),
    // Coding plans: a subscription whose keys are meant for coding tools.
    cloud("zai-coding", "Z.ai GLM Coding Plan", "https://api.z.ai/api/coding/paas/v4", "https://z.ai/manage-apikey/apikey-list"),
    // Subscriptions signed in the way their vendors' own CLIs sign in.
    signed_in("kimi"),
    signed_in("grok"),
    signed_in("xai-plan"),
    signed_in("cline"),
    signed_in("kilo"),
    signed_in("megabrain"),
    signed_in("muse"),
    signed_in("codebuddy"),
    signed_in("codebuddy-cn"),
    cloud("kimi-code", "Kimi Code membership", "https://api.kimi.ai/coding/v1", "the Kimi Code console, see https://www.kimi.com/code/docs/en/"),
    cloud(
        "qwen",
        "Qwen (Alibaba Cloud)",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        "https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key",
    ),
    cloud("minimax", "MiniMax · key or M Plan", "https://api.minimax.io/v1", "https://platform.minimax.io/user-center/basic-information/interface-key"),
    cloud("cerebras", "Cerebras", "https://api.cerebras.ai/v1", "https://cloud.cerebras.ai/platform"),
    cloud("together", "Together AI", "https://api.together.xyz/v1", "https://api.together.ai/settings/api-keys"),
    cloud("fireworks", "Fireworks", "https://api.fireworks.ai/inference/v1", "https://fireworks.ai/account/api-keys"),
    Preset { id: "ollama", name: "Ollama", url: "http://localhost:11434/v1", protocol: Protocol::OpenAi, key_url: None, sign_in: false },
    Preset { id: "lmstudio", name: "LM Studio", url: "http://localhost:1234/v1", protocol: Protocol::OpenAi, key_url: None, sign_in: false },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_usable() {
        let mut ids: Vec<_> = CATALOG.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
        // Only the Devin CLI answers somewhere other than a web address.
        assert!(CATALOG.iter().all(|p| !p.id.contains('/') && (p.url.starts_with("http") || p.protocol == Protocol::Acp)));
        assert!(!CATALOG.iter().find(|p| p.id == "openai").unwrap().local());
        let chatgpt = CATALOG.iter().find(|p| p.sign_in).unwrap();
        assert!(!chatgpt.local() && chatgpt.protocol == Protocol::Responses);
        for s in SERVICES {
            assert!(CATALOG.iter().any(|p| p.id == s.id && p.sign_in), "{} is in the catalog", s.id);
        }
    }
}
