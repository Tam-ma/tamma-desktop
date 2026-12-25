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

/// What an account's entry in a stopped turn's per-account list (`accounts`) says, in English:
/// "out until Dec 5 04:59", "payment past due", "needs sign-in".
pub fn account_state_words(entry: &serde_json::Value) -> String {
    if let Some(detail) = entry["detail"].as_str() {
        return detail.to_owned();
    }
    let until = entry["resets_at_ms"]
        .as_i64()
        .map(crate::limits::local_time_label);
    match (
        entry["state"].as_str().unwrap_or_default(),
        entry["code"].as_str(),
    ) {
        ("out", _) => until.map_or_else(|| "out of usage".to_owned(), |t| format!("out until {t}")),
        ("cannot_run", Some("billing_past_due")) => "payment past due".to_owned(),
        ("cannot_run", Some("subscription_unusable")) => "subscription can't be used".to_owned(),
        ("cannot_run", Some("claude_code_outdated")) => "update Claude Code".to_owned(),
        ("cannot_run", Some("claude_code_managed")) => {
            "a setting on this computer keeps Tamma from being asked first".to_owned()
        }
        ("cannot_run", Some("claude_code_no_answer")) => "update Claude Code".to_owned(),
        ("cannot_run", Some("claude_code_did_not_ask")) => {
            "used a tool without asking Tamma".to_owned()
        }
        ("cannot_run", _) => "can't run".to_owned(),
        ("sign_in", _) => "needs sign-in".to_owned(),
        ("unreachable", _) => "not responding".to_owned(),
        ("model_unavailable", _) => "can't use this model".to_owned(),
        ("budget", _) => "over its budget".to_owned(),
        ("off", _) => "turned off".to_owned(),
        ("near", _) => "nearly used up".to_owned(),
        _ => "not available".to_owned(),
    }
}

/// A stopped turn's per-account list, one line per provider in ranking order:
/// "Claude: claude (payment past due), claude Max (out until Dec 5 04:59)".
pub fn accounts_lines(accounts: &[serde_json::Value]) -> String {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for a in accounts {
        let provider = a["provider"].as_str().unwrap_or_default().to_owned();
        let name = a["name"]
            .as_str()
            .or_else(|| a["account_id"].as_str())
            .unwrap_or_default();
        let item = format!("{name} ({})", account_state_words(a));
        match groups.iter_mut().find(|(p, _)| *p == provider) {
            Some((_, items)) => items.push(item),
            None => groups.push((provider, vec![item])),
        }
    }
    groups
        .into_iter()
        .map(|(p, items)| format!("{p}: {}", items.join(", ")))
        .collect::<Vec<_>>()
        .join("\n")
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
    /// Why a [`HealthIssue::CannotRun`] account can't run, when known (e.g.
    /// `billing_past_due`: its tool refused the turn because a payment is past due).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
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
