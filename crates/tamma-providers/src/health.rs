//! One account's health as the person hears it from the Orchestrator: what is wrong with it,
//! if anything, when it comes back, and the account that takes its work meanwhile
//! ([`crate::hub::ProviderHub::account_health`]). Metadata only: account ids, the account's
//! own label and provider name, never credentials or paths.

use serde::Serialize;

/// What keeps an account from running work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthIssue {
    /// Out of usage until its limit resets.
    Out,
    /// It must sign in again (a verified sign-in failure).
    SignIn,
    /// Its service is not answering: Tamma rests it for a while after repeated errors.
    Unreachable,
    /// Its setup cannot run with the installed tool (not a sign-in problem).
    CannotRun,
    /// It runs, but its harness's own plugin or config hides Tamma's tools from the model
    /// ([`crate::mcp_visibility`]). Tamma keeps using it and never changes that config.
    ToolsHidden,
}

impl HealthIssue {
    /// Whether it keeps the account from taking work. [`HealthIssue::ToolsHidden`] does not:
    /// Tamma keeps routing work to that account, so it may still be named as the account
    /// that takes another's work, and moves away from it are still told.
    pub fn blocks_work(self) -> bool {
        self != HealthIssue::ToolsHidden
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HealthIssue::Out => "out",
            HealthIssue::SignIn => "sign_in",
            HealthIssue::Unreachable => "unreachable",
            HealthIssue::CannotRun => "cannot_run",
            HealthIssue::ToolsHidden => "tools_hidden",
        }
    }
}

/// An account named for the person: its id, provider and label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedAccount {
    pub account_id: String,
    pub provider: String,
    pub account: String,
}

impl NamedAccount {
    /// `kimi-code`, `claude Max`: the label alone when it already starts with the provider
    /// name (the Desktop's `formatAccountDisplayName`).
    pub fn display_name(&self) -> String {
        let p = self.provider.trim();
        let a = self.account.trim();
        if p.is_empty() {
            return a.to_owned();
        }
        if a.is_empty() {
            return p.to_owned();
        }
        let (pl, al) = (p.to_lowercase(), a.to_lowercase());
        if al == pl {
            return a.to_owned();
        }
        if let Some(rest) = al.strip_prefix(&pl) {
            if rest.starts_with(['-', '_', ' ', ':', '/', '(']) {
                return a.to_owned();
            }
        }
        format!("{p} {a}")
    }
}

/// [`crate::hub::ProviderHub::account_health`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountHealth {
    #[serde(flatten)]
    pub account: NamedAccount,
    /// The person turned the account off: Tamma neither uses it nor talks about it.
    pub enabled: bool,
    pub issue: Option<HealthIssue>,
    /// When an `out` account comes back, when known.
    pub resets_at_ms: Option<i64>,
    /// The first ready account ranked after it, which takes its work meanwhile (only when
    /// there is an issue; `None` when no ranked account is ready).
    pub fallback: Option<NamedAccount>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(provider: &str, account: &str) -> NamedAccount {
        NamedAccount {
            account_id: "x".into(),
            provider: provider.into(),
            account: account.into(),
        }
    }

    #[test]
    fn display_name_does_not_repeat_the_provider() {
        assert_eq!(named("kimi", "kimi-code").display_name(), "kimi-code");
        assert_eq!(named("claude", "Max").display_name(), "claude Max");
        assert_eq!(named("codex", "Codex").display_name(), "Codex");
        assert_eq!(named("", "Work").display_name(), "Work");
        assert_eq!(named("glm", "").display_name(), "glm");
        assert_eq!(
            named("claude", "claudette").display_name(),
            "claude claudette"
        );
    }

    #[test]
    fn issues_have_stable_wire_names() {
        for (issue, wire) in [
            (HealthIssue::Out, "out"),
            (HealthIssue::SignIn, "sign_in"),
            (HealthIssue::Unreachable, "unreachable"),
            (HealthIssue::CannotRun, "cannot_run"),
            (HealthIssue::ToolsHidden, "tools_hidden"),
        ] {
            assert_eq!(issue.as_str(), wire);
            assert_eq!(serde_json::to_value(issue).unwrap(), wire);
        }
    }
}
