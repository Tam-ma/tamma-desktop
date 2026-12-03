//! Provider identity vocabulary: immutable account slugs decoupled from driver kinds.
//!
//! A [`ProviderInstanceId`] names one configured account (`claude-work`, `codex-personal`). It
//! is path-safe, immutable, and compared case-insensitively so `Claude-Work` can never alias
//! `claude-work`. A [`DriverKind`] is the integration key (`claudeAgent`, `codex`,
//! `acpRegistry:kimi`, `anthropicApi`, …). Many instances may share one driver.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::HubError;

const MAX_ID_LEN: usize = 64;

/// Immutable, path-safe account slug.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProviderInstanceId(String);

impl ProviderInstanceId {
    /// Validates `[A-Za-z0-9][A-Za-z0-9_-]{0,63}`.
    pub fn parse(raw: &str) -> Result<Self, HubError> {
        let ok = !raw.is_empty()
            && raw.len() <= MAX_ID_LEN
            && raw.as_bytes()[0].is_ascii_alphanumeric()
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if ok {
            Ok(ProviderInstanceId(raw.to_owned()))
        } else {
            Err(HubError::invalid(format!(
                "provider instance id `{raw}` must be 1-{MAX_ID_LEN} ASCII letters, digits, `-` or `_`, starting with a letter or digit"
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Case-folded registry key used for uniqueness.
    pub fn fold_key(&self) -> String {
        self.0.to_ascii_lowercase()
    }
}

impl fmt::Display for ProviderInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ProviderInstanceId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        ProviderInstanceId::parse(&raw).map_err(|e| serde::de::Error::custom(e.message))
    }
}

/// How an account is paid for. Only `Api` spends cash and is subject to hard budget caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// Flat-rate consumer/pro subscription through an official harness.
    Subscription,
    /// Metered API key (BYOK, OpenRouter, org keys).
    Api,
    /// Local inference (Ollama, LM Studio): no cash cost.
    Local,
}

/// Broad integration family, used for capability defaults and isolation contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverFamily {
    /// Official vendor CLI / SDK / app-server (Claude Code, Codex, Antigravity).
    SubscriptionCli,
    /// Agent Client Protocol registry adapters (Kimi Code, GLM Agent, …).
    AcpRegistry,
    /// Additional local CLIs with structured modes (OpenCode, Cursor, Gemini CLI, Pi).
    LocalCli,
    /// Direct API keys and OpenAI/Anthropic-compatible endpoints.
    ApiKey,
    /// Local inference endpoints.
    LocalInference,
    /// A driver this build does not know; configuration round-trips disabled.
    Unknown,
}

/// Stable driver integration key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DriverKind {
    ClaudeAgent,
    Codex,
    Antigravity,
    OpenCode,
    Cursor,
    Gemini,
    Pi,
    /// Namespaced registry adapter, wire form `acpRegistry:<slug>`.
    AcpRegistry(String),
    AnthropicApi,
    OpenAiApi,
    OpenRouter,
    Ollama,
    LmStudio,
    /// Unrecognized but well-formed driver key (kept disabled).
    Unknown(String),
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl DriverKind {
    /// Parses the wire form. `claude` is accepted as an alias of `claudeAgent`.
    pub fn parse(raw: &str) -> Result<Self, HubError> {
        let kind = match raw {
            "claudeAgent" | "claude" => DriverKind::ClaudeAgent,
            "codex" => DriverKind::Codex,
            "antigravity" => DriverKind::Antigravity,
            "opencode" => DriverKind::OpenCode,
            "cursor" => DriverKind::Cursor,
            "gemini" => DriverKind::Gemini,
            "pi" => DriverKind::Pi,
            "anthropicApi" => DriverKind::AnthropicApi,
            "openaiApi" => DriverKind::OpenAiApi,
            "openrouter" => DriverKind::OpenRouter,
            "ollama" => DriverKind::Ollama,
            "lmstudio" => DriverKind::LmStudio,
            other => {
                if let Some(slug) = other.strip_prefix("acpRegistry:") {
                    if !valid_slug(slug) {
                        return Err(HubError::invalid(format!(
                            "ACP registry slug `{slug}` must be 1-48 lowercase letters, digits or `-`"
                        )));
                    }
                    DriverKind::AcpRegistry(slug.to_owned())
                } else if !other.is_empty()
                    && other.len() <= 64
                    && other.as_bytes()[0].is_ascii_alphabetic()
                    && other
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':')
                {
                    DriverKind::Unknown(other.to_owned())
                } else {
                    return Err(HubError::invalid(format!("invalid driver kind `{other}`")));
                }
            }
        };
        Ok(kind)
    }

    /// Canonical wire form.
    pub fn wire(&self) -> String {
        match self {
            DriverKind::ClaudeAgent => "claudeAgent".into(),
            DriverKind::Codex => "codex".into(),
            DriverKind::Antigravity => "antigravity".into(),
            DriverKind::OpenCode => "opencode".into(),
            DriverKind::Cursor => "cursor".into(),
            DriverKind::Gemini => "gemini".into(),
            DriverKind::Pi => "pi".into(),
            DriverKind::AcpRegistry(slug) => format!("acpRegistry:{slug}"),
            DriverKind::AnthropicApi => "anthropicApi".into(),
            DriverKind::OpenAiApi => "openaiApi".into(),
            DriverKind::OpenRouter => "openrouter".into(),
            DriverKind::Ollama => "ollama".into(),
            DriverKind::LmStudio => "lmstudio".into(),
            DriverKind::Unknown(raw) => raw.clone(),
        }
    }

    /// The product's name in a sentence ("Claude is out of weekly usage …").
    pub fn product_name(&self) -> String {
        match self {
            DriverKind::ClaudeAgent | DriverKind::AnthropicApi => "Claude".into(),
            DriverKind::Codex | DriverKind::OpenAiApi => "Codex".into(),
            DriverKind::Antigravity => "Antigravity".into(),
            DriverKind::Gemini => "Gemini".into(),
            DriverKind::Cursor => "Cursor".into(),
            DriverKind::OpenCode => "OpenCode".into(),
            DriverKind::OpenRouter => "OpenRouter".into(),
            DriverKind::Ollama => "Ollama".into(),
            DriverKind::LmStudio => "LM Studio".into(),
            DriverKind::Pi => "Pi".into(),
            DriverKind::AcpRegistry(slug) => match slug.as_str() {
                "claude-acp" => "Claude".into(),
                "codex-acp" => "Codex".into(),
                "antigravity-acp" => "Antigravity".into(),
                "gemini" => "Gemini".into(),
                other => other.into(),
            },
            DriverKind::Unknown(raw) => raw.clone(),
        }
    }

    /// Short provider label shown in the Desktop Providers & Quotas dashboard.
    pub fn display_provider(&self) -> String {
        match self {
            DriverKind::ClaudeAgent => "claude".into(),
            DriverKind::AcpRegistry(slug) => slug.clone(),
            DriverKind::AnthropicApi => "anthropic-api".into(),
            DriverKind::OpenAiApi => "openai-api".into(),
            other => other.wire(),
        }
    }

    pub fn family(&self) -> DriverFamily {
        match self {
            DriverKind::ClaudeAgent | DriverKind::Codex | DriverKind::Antigravity => {
                DriverFamily::SubscriptionCli
            }
            DriverKind::AcpRegistry(_) => DriverFamily::AcpRegistry,
            DriverKind::OpenCode | DriverKind::Cursor | DriverKind::Gemini | DriverKind::Pi => {
                DriverFamily::LocalCli
            }
            DriverKind::AnthropicApi | DriverKind::OpenAiApi | DriverKind::OpenRouter => {
                DriverFamily::ApiKey
            }
            DriverKind::Ollama | DriverKind::LmStudio => DriverFamily::LocalInference,
            DriverKind::Unknown(_) => DriverFamily::Unknown,
        }
    }

    /// Billing model implied by the driver when the account does not override it.
    pub fn default_billing(&self) -> Billing {
        match self.family() {
            DriverFamily::ApiKey => Billing::Api,
            DriverFamily::LocalInference => Billing::Local,
            _ => Billing::Subscription,
        }
    }

    /// The commercial company behind the driver, shared by its subscription and API drivers.
    pub fn vendor(&self) -> String {
        match self {
            DriverKind::ClaudeAgent | DriverKind::AnthropicApi => "anthropic".into(),
            DriverKind::Codex | DriverKind::OpenAiApi => "openai".into(),
            DriverKind::Antigravity | DriverKind::Gemini => "google".into(),
            DriverKind::Ollama | DriverKind::LmStudio => "local".into(),
            DriverKind::AcpRegistry(slug) => match slug.as_str() {
                "kimi" | "kimi-code" => "moonshot".into(),
                "glm-acp-agent" => "zhipu".into(),
                "qwen-code" => "alibaba".into(),
                "claude-acp" => "anthropic".into(),
                "codex-acp" => "openai".into(),
                "gemini" | "antigravity-acp" => "google".into(),
                "opencode-v2" => "opencode".into(),
                other => other.into(),
            },
            other => other.wire(),
        }
    }

    /// Registry adapters for a native CLI can share the same on-disk system sign-in.
    pub(crate) fn system_tool(&self) -> String {
        match self {
            DriverKind::AcpRegistry(id) => match id.as_str() {
                "claude-acp" => "claudeAgent",
                "codex-acp" => "codex",
                "antigravity-acp" => "antigravity",
                "pi-acp" => "pi",
                "opencode-v2" => "opencode",
                other => other,
            }
            .to_owned(),
            other => other.wire(),
        }
    }

    /// Official per-account configuration directory variable honored by the vendor harness.
    pub fn profile_env_var(&self) -> Option<&'static str> {
        match self {
            DriverKind::AcpRegistry(id) => match id.as_str() {
                "codex-acp" => Some("CODEX_HOME"),
                "gemini" => Some("GEMINI_HOME"),
                "glm-acp-agent" => Some("XDG_CONFIG_HOME"),
                "goose" => Some("GOOSE_PATH_ROOT"),
                "kimi-code" => Some("KIMI_CODE_HOME"),
                "kimi" => Some("KIMI_SHARE_DIR"),
                "qwen-code" => Some("QWEN_HOME"),
                _ => None,
            },
            DriverKind::ClaudeAgent => Some("CLAUDE_CONFIG_DIR"),
            DriverKind::Codex => Some("CODEX_HOME"),
            DriverKind::Cursor => Some("CURSOR_CONFIG_DIR"),
            DriverKind::Pi => Some("PI_CODING_AGENT_DIR"),
            DriverKind::Antigravity | DriverKind::Gemini => Some("GEMINI_HOME"),
            _ => None,
        }
    }

    /// The variable an explicitly bound API credential is delivered through.
    pub fn api_key_env_var(&self) -> Option<&'static str> {
        match self {
            DriverKind::AnthropicApi => Some("ANTHROPIC_API_KEY"),
            DriverKind::OpenAiApi => Some("OPENAI_API_KEY"),
            DriverKind::OpenRouter => Some("OPENROUTER_API_KEY"),
            _ => None,
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, DriverKind::Unknown(_))
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.wire())
    }
}

impl Serialize for DriverKind {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.wire())
    }
}

impl<'de> Deserialize<'de> for DriverKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        DriverKind::parse(&raw).map_err(|e| serde::de::Error::custom(e.message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_ids_are_path_safe_and_fold() {
        assert!(ProviderInstanceId::parse("claude-work").is_ok());
        assert!(ProviderInstanceId::parse("Codex_Personal2").is_ok());
        for bad in ["", "-lead", "../x", "a/b", "a.b", "a b", &"x".repeat(65)] {
            assert!(ProviderInstanceId::parse(bad).is_err(), "{bad}");
        }
        let a = ProviderInstanceId::parse("Claude-Work").unwrap();
        let b = ProviderInstanceId::parse("claude-work").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.fold_key(), b.fold_key());
    }

    #[test]
    fn driver_wire_forms_round_trip() {
        for raw in [
            "claudeAgent",
            "codex",
            "antigravity",
            "acpRegistry:kimi-code",
            "anthropicApi",
            "openrouter",
            "ollama",
        ] {
            assert_eq!(DriverKind::parse(raw).unwrap().wire(), raw);
        }
        assert_eq!(
            DriverKind::parse("claude").unwrap(),
            DriverKind::ClaudeAgent
        );
        assert!(DriverKind::parse("acpRegistry:Bad Slug").is_err());
        let unknown = DriverKind::parse("futureDriver").unwrap();
        assert!(!unknown.is_known());
        assert_eq!(unknown.family(), DriverFamily::Unknown);
    }

    #[test]
    fn vendor_and_billing_defaults() {
        assert_eq!(
            DriverKind::ClaudeAgent.vendor(),
            DriverKind::AnthropicApi.vendor()
        );
        assert_ne!(DriverKind::ClaudeAgent.vendor(), DriverKind::Codex.vendor());
        assert_eq!(DriverKind::AnthropicApi.default_billing(), Billing::Api);
        assert_eq!(DriverKind::Codex.default_billing(), Billing::Subscription);
        assert_eq!(DriverKind::Ollama.default_billing(), Billing::Local);
    }
}
