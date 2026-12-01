//! Wire types and calls for the "Tamma Desktop" GitHub App (gateway routes `/v2/github/*` and
//! `/v2/events`).
//!
//! These mirror `tamma_brain_protocol::github` on the gateway. The gateway keeps only
//! identifiers from GitHub's notifications; Desktop reads any content itself from GitHub with
//! the user's own sign-in. Everything Desktop sends here is a number or a one-time ticket:
//! never a project name, folder or repository name.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::client::{RemoteWorkflowBrain, SeatRequest};
use crate::error::{BrainClientError, BrainResult};

/// Starts the install flow (seat-authenticated).
pub const PATH_INSTALL: &str = "/v2/github/install";
/// Installations linked to the caller's tenant; `POST` confirms an install with its ticket.
pub const PATH_INSTALLATIONS: &str = "/v2/github/installations";
/// Repo → seat bindings.
pub const PATH_BINDINGS: &str = "/v2/github/bindings";
/// The per-seat event queue (long-poll).
pub const PATH_EVENTS: &str = "/v2/events";
/// Path on Desktop's loopback listener that receives the confirmation ticket.
pub const LOOPBACK_PATH: &str = "/github/linked";
/// Longest hold of `GET /v2/events` (seconds).
pub const MAX_WAIT_S: u64 = 55;
/// The only page an install link may open.
pub const INSTALL_URL_PREFIX: &str = "https://github.com/apps/";

/// One GitHub notification, reduced to identifiers by the gateway. Unknown future fields are
/// ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubEvent {
    #[serde(default)]
    pub seq: String,
    pub delivery_id: String,
    pub installation_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<u64>,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_pull_request: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_repo_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_repo_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_repo_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_repo_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_suite_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_numbers: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos_removed: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<u64>,
    pub received_at_ms: u64,
}

impl GitHubEvent {
    /// Every repository this event is about: `repo_id`, plus the two sides of a sub-issue or
    /// dependency link (which may live in other repositories).
    pub fn repo_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = [
            self.repo_id,
            self.parent_repo_id,
            self.sub_repo_id,
            self.blocked_repo_id,
            self.blocking_repo_id,
        ]
        .into_iter()
        .flatten()
        .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// `GET /v2/events` answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsResponse {
    pub events: Vec<GitHubEvent>,
    pub cursor: String,
    #[serde(default)]
    pub gap: bool,
}

/// `POST` / `DELETE /v2/github/bindings` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingResponse {
    pub installation_id: u64,
    pub repo_id: u64,
    pub bound: bool,
}

/// `GET /v2/github/install` answer (with `Accept: application/json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallResponse {
    pub install_url: String,
    pub expires_at_ms: u64,
}

/// `GET /v2/github/installations` answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallationsResponse {
    pub installation_ids: Vec<u64>,
}

/// `POST /v2/github/installations` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmInstallationResponse {
    pub installation_id: u64,
    pub repo_ids: Vec<u64>,
}

/// The gateway's ticket alphabet (Crockford base32: no `I`, `L`, `O` or `U`).
pub const TICKET_ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Normalizes a confirmation ticket exactly as the gateway does: case, dashes and spaces are
/// ignored and `O`, `I`, `L` read as `0`, `1`, `1`; the result must be 10 characters of the
/// alphabet. Anything else is refused before it is sent.
pub fn normalize_ticket(raw: &str) -> Option<String> {
    if raw.len() > 64 {
        return None;
    }
    let s: String = raw
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    if s.len() != 10 || !s.chars().all(|c| TICKET_ALPHABET.contains(c)) {
        return None;
    }
    Some(format!("{}-{}", &s[..5], &s[5..]))
}

/// A cursor is a decimal string; compare as integers.
pub fn parse_cursor(raw: &str) -> Option<u64> {
    if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// The install link must open GitHub's install page for an app, nothing else:
/// `https://github.com/apps/<slug>/installations/new[?query]`, no port, credentials,
/// fragment or dot segments.
pub fn valid_install_url(raw: &str) -> bool {
    if raw.len() > 2048
        || !raw.starts_with(INSTALL_URL_PREFIX)
        || raw.contains(['\\', ' ', '\n', '\r', '@'])
    {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let raw_path = raw[INSTALL_URL_PREFIX.len() - "/apps/".len()..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    if raw_path
        .split('/')
        .any(|seg| seg == ".." || seg == "." || seg.contains('%'))
    {
        return false;
    }
    let segs: Vec<&str> = url.path().trim_start_matches('/').split('/').collect();
    matches!(
        segs.as_slice(),
        ["apps", slug, "installations", "new"]
            if !slug.is_empty()
                && slug.len() <= 100
                && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    )
}

impl RemoteWorkflowBrain {
    /// `GET /v2/github/install?port=` (JSON answer, never a followed redirect).
    pub async fn github_install(&self, port: Option<u16>) -> BrainResult<InstallResponse> {
        let query = port.map(|p| format!("port={p}")).unwrap_or_default();
        let resp: InstallResponse = self
            .seat_json(
                SeatRequest {
                    method: "GET",
                    path: PATH_INSTALL,
                    query: &query,
                    timeout: None,
                },
                None,
            )
            .await?;
        if !valid_install_url(&resp.install_url) {
            return Err(BrainClientError::Protocol(
                "install link does not point to GitHub".into(),
            ));
        }
        Ok(resp)
    }

    /// `POST /v2/github/installations {"ticket"}`.
    pub async fn github_confirm(&self, ticket: &str) -> BrainResult<ConfirmInstallationResponse> {
        let ticket = normalize_ticket(ticket)
            .ok_or_else(|| BrainClientError::Invalid("ticket must look like XXXXX-XXXXX".into()))?;
        self.seat_json(
            SeatRequest {
                method: "POST",
                path: PATH_INSTALLATIONS,
                query: "",
                timeout: None,
            },
            Some(&json!({ "ticket": ticket })),
        )
        .await
    }

    /// `GET /v2/github/installations`.
    pub async fn github_installations(&self) -> BrainResult<InstallationsResponse> {
        self.seat_json(
            SeatRequest {
                method: "GET",
                path: PATH_INSTALLATIONS,
                query: "",
                timeout: None,
            },
            None,
        )
        .await
    }

    /// `POST /v2/github/bindings {installation_id, repo_id}`.
    pub async fn github_bind(
        &self,
        installation_id: u64,
        repo_id: u64,
    ) -> BrainResult<BindingResponse> {
        self.seat_json(
            SeatRequest {
                method: "POST",
                path: PATH_BINDINGS,
                query: "",
                timeout: None,
            },
            Some(&json!({ "installation_id": installation_id, "repo_id": repo_id })),
        )
        .await
    }

    /// `DELETE /v2/github/bindings?installation_id=&repo_id=`.
    pub async fn github_unbind(
        &self,
        installation_id: u64,
        repo_id: u64,
    ) -> BrainResult<BindingResponse> {
        let query = format!("installation_id={installation_id}&repo_id={repo_id}");
        self.seat_json(
            SeatRequest {
                method: "DELETE",
                path: PATH_BINDINGS,
                query: &query,
                timeout: None,
            },
            None,
        )
        .await
    }

    /// `GET /v2/events?cursor=&wait=&limit=`: acknowledges everything up to `cursor`, then
    /// returns queued events (held up to `wait_s` seconds when there are none).
    pub async fn github_events(&self, cursor: &str, wait_s: u64) -> BrainResult<EventsResponse> {
        let wait_s = wait_s.min(MAX_WAIT_S);
        let cursor = parse_cursor(cursor).unwrap_or(0);
        let query = format!("cursor={cursor}&wait={wait_s}&limit=100");
        let resp: EventsResponse = self
            .seat_json(
                SeatRequest {
                    method: "GET",
                    path: PATH_EVENTS,
                    query: &query,
                    timeout: Some(Duration::from_secs(wait_s + 20)),
                },
                None,
            )
            .await?;
        if parse_cursor(&resp.cursor).is_none() {
            return Err(BrainClientError::Protocol(
                "event cursor is not a number".into(),
            ));
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_are_normalized_or_refused() {
        assert_eq!(
            normalize_ticket("abcde-12345").as_deref(),
            Some("ABCDE-12345")
        );
        assert_eq!(
            normalize_ticket(" ABCDE 12345 ").as_deref(),
            Some("ABCDE-12345")
        );
        assert_eq!(
            normalize_ticket("abcde12345").as_deref(),
            Some("ABCDE-12345")
        );
        // Read like the gateway: O, I and L are 0, 1 and 1.
        assert_eq!(
            normalize_ticket("abcde-fghjo").as_deref(),
            Some("ABCDE-FGHJ0")
        );
        assert_eq!(
            normalize_ticket("IL000-00000").as_deref(),
            Some("11000-00000")
        );
        for bad in [
            "",
            "ABCDE-1234",
            "ABCDE-123456",
            "ABCDE-1234!",
            "ÄBCDE-12345",
            // U is not in the alphabet; tabs are not ignored by the gateway.
            "ABCDE-FGHJU",
            "ABCDE\t12345",
        ] {
            assert!(normalize_ticket(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cursors_are_decimal_strings() {
        assert_eq!(parse_cursor("0"), Some(0));
        assert_eq!(parse_cursor("42"), Some(42));
        assert!(parse_cursor("").is_none());
        assert!(parse_cursor("-1").is_none());
        assert!(parse_cursor("1e3").is_none());
        assert!(parse_cursor("99999999999999999999999").is_none());
    }

    #[test]
    fn install_links_must_open_github() {
        assert!(valid_install_url(
            "https://github.com/apps/tamma-desktop-worker/installations/new?state=abc"
        ));
        for bad in [
            "http://github.com/apps/x",
            "https://github.com.evil.example/apps/x",
            "https://evil.example/https://github.com/apps/x",
            "https://github.com/apps/x@evil.example",
            "https://github.com/login",
            "https://github.com/apps/x",
            "https://github.com/apps/x/installations/new/extra",
            "https://github.com/apps/../login/installations/new",
            "https://github.com/apps/x/../y/installations/new",
            "https://github.com/apps/x/installations/new#frag",
            "https://github.com:8443/apps/x/installations/new",
            "https://github.com/apps/X%2F/installations/new",
            "https://github.com/apps/Upper/installations/new",
        ] {
            assert!(!valid_install_url(bad), "{bad}");
        }
    }

    #[test]
    fn events_tolerate_unknown_fields_and_list_their_repos() {
        let e: GitHubEvent = serde_json::from_value(serde_json::json!({
            "seq": "7", "delivery_id": "d", "installation_id": 1, "event": "sub_issues",
            "parent_repo_id": 5, "sub_repo_id": 9, "received_at_ms": 1, "future_field": true
        }))
        .unwrap_or_default();
        assert_eq!(e.repo_ids(), vec![5, 9]);
    }
}
