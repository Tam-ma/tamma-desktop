//! Connector identity: provider kinds, normalized origins and account identifiers.
//!
//! Account identity is `kind + normalized host + stable authenticated principal (+ installation)`.
//! Display names, logins and issue keys are aliases; they never identify an account.

use serde::{Deserialize, Serialize};

use crate::error::{ConnectorError, Result};

/// The provider family an account talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorKind {
    Github,
    Gitlab,
    Gitea,
    Linear,
    Jira,
}

impl ConnectorKind {
    pub const ALL: [ConnectorKind; 5] = [
        ConnectorKind::Github,
        ConnectorKind::Gitlab,
        ConnectorKind::Gitea,
        ConnectorKind::Linear,
        ConnectorKind::Jira,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ConnectorKind::Github => "github",
            ConnectorKind::Gitlab => "gitlab",
            ConnectorKind::Gitea => "gitea",
            ConnectorKind::Linear => "linear",
            ConnectorKind::Jira => "jira",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == raw)
            .ok_or_else(|| ConnectorError::invalid(format!("unknown connector kind `{raw}`")))
    }

    /// Forges host repositories and pull requests.
    pub fn is_forge(self) -> bool {
        matches!(
            self,
            ConnectorKind::Github | ConnectorKind::Gitlab | ConnectorKind::Gitea
        )
    }

    /// The provider's well-known SaaS host, if it has one.
    pub fn default_host(self) -> Option<&'static str> {
        match self {
            ConnectorKind::Github => Some("github.com"),
            ConnectorKind::Gitlab => Some("gitlab.com"),
            ConnectorKind::Linear => Some("linear.app"),
            ConnectorKind::Gitea | ConnectorKind::Jira => None,
        }
    }

    /// The API base URL for `host` (no trailing slash).
    pub fn api_base(self, host: &str) -> String {
        match (self, host) {
            (ConnectorKind::Github, "github.com") => "https://api.github.com".into(),
            (ConnectorKind::Github, h) => format!("https://{h}/api/v3"),
            (ConnectorKind::Gitlab, h) => format!("https://{h}/api/v4"),
            (ConnectorKind::Gitea, h) => format!("https://{h}/api/v1"),
            (ConnectorKind::Linear, _) => LINEAR_GRAPHQL_URL.into(),
            (ConnectorKind::Jira, h) => format!("https://{h}"),
        }
    }

    /// The GraphQL endpoint used by tracker features (GitHub Projects v2, Linear).
    pub fn graphql_url(self, host: &str) -> Option<String> {
        match self {
            ConnectorKind::Github => Some(github_graphql_url(host)),
            ConnectorKind::Linear => Some(LINEAR_GRAPHQL_URL.into()),
            _ => None,
        }
    }
}

/// Linear's GraphQL endpoint. Linear is SaaS-only, so it is the same for every host.
pub const LINEAR_GRAPHQL_URL: &str = "https://api.linear.app/graphql";

/// GitHub's GraphQL endpoint for a host: `api.github.com` for github.com, `/api/graphql` on
/// GitHub Enterprise Server.
pub fn github_graphql_url(host: &str) -> String {
    match host {
        "github.com" => "https://api.github.com/graphql".into(),
        h => format!("https://{h}/api/graphql"),
    }
}

impl std::fmt::Display for ConnectorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Normalizes a user-supplied host or origin to a lowercase DNS host (optionally `:port`).
///
/// Accepts `github.com`, `https://GitHub.com/`, `ghe.example.com:8443`; refuses paths, user
/// info, queries, whitespace and non-HTTPS schemes so a binding can never point at a
/// credential-harvesting URL disguised as a host.
pub fn normalize_host(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if trimmed.contains("://") {
        return Err(ConnectorError::invalid(
            "connector hosts must use https (or be a bare host name)",
        ));
    } else {
        trimmed
    };
    let host = without_scheme.trim_end_matches('/').to_ascii_lowercase();
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b':')
        && !host.starts_with(['.', '-', ':'])
        && host.matches(':').count() <= 1
        && host
            .split_once(':')
            .is_none_or(|(_, port)| !port.is_empty() && port.parse::<u16>().is_ok());
    if valid {
        Ok(host)
    } else {
        Err(ConnectorError::invalid(format!(
            "`{}` is not a valid connector host",
            raw.chars().take(80).collect::<String>()
        )))
    }
}

/// Validates a client- or daemon-chosen account id: 1-64 of `[A-Za-z0-9_.@-]`.
pub fn validate_account_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'));
    if ok {
        Ok(())
    } else {
        Err(ConnectorError::invalid(format!(
            "invalid account id `{}`: expected 1-64 of [A-Za-z0-9_.@-], not starting with `.` or containing `..`",
            id.chars().take(80).collect::<String>()
        )))
    }
}

/// A short, stable identifier fragment (`[A-Za-z0-9_.:/#-]`, 1-256 bytes) for remote IDs,
/// repository slugs and cache keys.
pub fn validate_remote_id(field: &str, id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 256
        && !id.contains("..")
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/' | b'#' | b'@')
        });
    if ok {
        Ok(())
    } else {
        Err(ConnectorError::invalid(format!(
            "invalid `{field}`: expected 1-256 of [A-Za-z0-9_.:/#@-]"
        )))
    }
}

/// `owner/name` repository slug (GitLab allows nested groups: `group/sub/name`).
pub fn validate_repo(repo: &str) -> Result<()> {
    validate_remote_id("repo", repo)?;
    if repo.split('/').count() < 2
        || repo.split('/').any(str::is_empty)
        || repo.contains(['#', ':', '@'])
    {
        return Err(ConnectorError::invalid(format!(
            "invalid `repo` `{repo}`: expected owner/name"
        )));
    }
    Ok(())
}

/// The identity of an authenticated principal on one provider host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    /// Stable provider-native ID (numeric user id, UUID, Atlassian accountId).
    pub id: String,
    /// Display alias (login, name).
    pub login: String,
}

/// `kind + host + principal (+ installation)` — the deduplication key for accounts.
pub fn account_identity(
    kind: ConnectorKind,
    host: &str,
    principal_id: &str,
    installation: Option<&str>,
) -> String {
    format!(
        "{kind}|{host}|{principal_id}|{}",
        installation.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_ids_cannot_traverse() {
        for bad in [".", "..", "../x", ".hidden", "a..b", "a/b", ""] {
            assert!(validate_account_id(bad).is_err(), "{bad}");
        }
        assert!(validate_account_id("gh-work.alice@corp").is_ok());
    }

    #[test]
    fn hosts_normalize_and_reject_tricks() {
        assert_eq!(normalize_host("https://GitHub.com/").unwrap(), "github.com");
        assert_eq!(
            normalize_host("ghe.example.com:8443").unwrap(),
            "ghe.example.com:8443"
        );
        for bad in [
            "http://github.com",
            "github.com/evil",
            "user@github.com",
            "a b",
            "",
            "host:notaport",
            "-x.com",
        ] {
            assert!(normalize_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn api_bases() {
        assert_eq!(
            ConnectorKind::Github.api_base("github.com"),
            "https://api.github.com"
        );
        assert_eq!(
            ConnectorKind::Github.api_base("ghe.corp"),
            "https://ghe.corp/api/v3"
        );
        assert_eq!(
            ConnectorKind::Gitea.api_base("codeberg.org"),
            "https://codeberg.org/api/v1"
        );
    }

    #[test]
    fn repos() {
        assert!(validate_repo("acme/web").is_ok());
        assert!(validate_repo("group/sub/proj").is_ok());
        for bad in ["acme", "acme/", "/web", "acme/../x", "a/b#1"] {
            assert!(validate_repo(bad).is_err(), "{bad}");
        }
    }
}
