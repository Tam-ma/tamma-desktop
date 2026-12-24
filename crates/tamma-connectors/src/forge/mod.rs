//! The unified forge port and its normalized types.
//!
//! [`ForgeConnector`] is implemented by the REST adapters in [`github`], [`gitlab`] and
//! [`gitea`] (Gitea and Forgejo share an API). Adapters are stateless request builders /
//! response mappers over an account-scoped [`Api`]; the service layer owns caching,
//! governance, idempotency and events. Each adapter reports its negotiated
//! [`ForgeCapabilities`] so unsupported operations fail with a typed reason instead of being
//! approximated (for example, managed merge is refused when the provider cannot enforce the
//! expected head SHA).

pub mod gitea;
pub mod github;
pub mod gitlab;

use serde::{Deserialize, Serialize};

use crate::error::{codes, ConnectorError, Result};
use crate::http::{Api, Auth};
use crate::ids::{ConnectorKind, Principal};

/// Normalized pull / merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: String,
    /// `open`, `closed` or `merged`.
    pub state: String,
    pub draft: bool,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_sha: Option<String>,
    /// `clean`, `conflicting`, `blocked` or `unknown`.
    pub mergeable: String,
    pub url: String,
    pub updated_at: String,
    /// The login that opened it, when the provider said (not cached locally).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPr {
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub head: String,
    pub base: String,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewEvent {
    Approve,
    RequestChanges,
    Comment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    #[default]
    Right,
}

/// An inline comment bound to a reviewed head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineComment {
    pub path: String,
    pub line: u32,
    #[serde(default)]
    pub side: Side,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSubmission {
    pub event: ReviewEvent,
    pub body: String,
    /// The head the reviewer looked at; providers refuse anchors on any other head.
    pub commit_sha: String,
    /// The base the reviewer looked at (GitLab position anchors need it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    pub comments: Vec<InlineComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub id: String,
    pub state: String,
    pub commit_sha: String,
    /// Native IDs of the inline comments / discussions created.
    pub comment_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// Native comment (GitHub) or discussion (GitLab) id.
    pub thread_id: String,
    pub body: String,
    #[serde(default)]
    pub resolve: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyResult {
    pub id: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    #[default]
    Merge,
    Squash,
    Rebase,
}

impl MergeStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeStrategy::Merge => "merge",
            MergeStrategy::Squash => "squash",
            MergeStrategy::Rebase => "rebase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// Normalized CI check / job / status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// Provider check-run / job / status id (a rerun gets a new id).
    pub check_id: String,
    pub name: String,
    /// `queued`, `in_progress` or `completed`.
    pub status: String,
    /// `success`, `failure`, `neutral`, `cancelled`, `skipped`, `timed_out`, ... when completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    pub head_sha: String,
    /// Producing system (`github-actions`, `gitlab-ci`, an external app slug).
    pub provider: String,
    /// Whether this adapter can rerun exactly this job.
    pub rerunnable: bool,
}

impl CheckRun {
    pub fn passed(&self) -> bool {
        self.status == "completed"
            && matches!(
                self.conclusion.as_deref(),
                Some("success" | "neutral" | "skipped")
            )
    }

    pub fn failed(&self) -> bool {
        self.status == "completed" && !self.passed()
    }
}

/// What one adapter can do on its provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ForgeCapabilities {
    pub pr_read: bool,
    pub pr_write: bool,
    pub review_inline: bool,
    pub review_reply: bool,
    pub review_resolve: bool,
    pub ci_checks: bool,
    pub ci_logs: bool,
    pub ci_rerun_job: bool,
    /// The provider enforces `expected_head_sha` server-side (required for managed merge).
    pub merge_head_guard: bool,
}

/// The forge port.
pub trait ForgeConnector: Send + Sync + std::fmt::Debug {
    fn kind(&self) -> ConnectorKind;
    fn capabilities(&self) -> ForgeCapabilities;
    fn auth(&self, username: Option<&str>) -> Auth;
    fn whoami(&self, api: &Api<'_>) -> Result<Principal>;
    fn create_pr(&self, api: &Api<'_>, repo: &str, pr: &NewPr) -> Result<PullRequest>;
    fn get_pr(&self, api: &Api<'_>, repo: &str, number: u64) -> Result<PullRequest>;
    fn list_prs(&self, api: &Api<'_>, repo: &str) -> Result<Vec<PullRequest>>;
    fn update_pr(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        update: &PrUpdate,
    ) -> Result<PullRequest>;
    fn review(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        review: &ReviewSubmission,
    ) -> Result<ReviewResult>;
    fn reply(&self, api: &Api<'_>, repo: &str, number: u64, reply: &Reply) -> Result<ReplyResult>;
    fn merge(
        &self,
        api: &Api<'_>,
        repo: &str,
        number: u64,
        expected_head_sha: &str,
        strategy: MergeStrategy,
    ) -> Result<MergeOutcome>;
    fn checks(&self, api: &Api<'_>, repo: &str, sha: &str) -> Result<Vec<CheckRun>>;
    fn job_log(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<String>;
    fn rerun_job(&self, api: &Api<'_>, repo: &str, job_id: &str) -> Result<()>;
    /// The labels on a pull request.
    fn pr_labels(&self, _api: &Api<'_>, _repo: &str, _number: u64) -> Result<Vec<String>> {
        Err(unsupported(self.kind(), "pull request labels"))
    }
    /// Whether the repository has a label named `name` (a label is never created here).
    fn repo_label_exists(&self, _api: &Api<'_>, _repo: &str, _name: &str) -> Result<bool> {
        Err(unsupported(self.kind(), "pull request labels"))
    }
    /// Puts existing labels on a pull request, keeping its others; returns its labels after.
    fn add_pr_labels(
        &self,
        _api: &Api<'_>,
        _repo: &str,
        _number: u64,
        _labels: &[String],
    ) -> Result<Vec<String>> {
        Err(unsupported(self.kind(), "pull request labels"))
    }
    /// Takes one label off a pull request, keeping its others; returns its labels after.
    fn remove_pr_label(
        &self,
        _api: &Api<'_>,
        _repo: &str,
        _number: u64,
        _name: &str,
    ) -> Result<Vec<String>> {
        Err(unsupported(self.kind(), "pull request labels"))
    }
}

/// The adapter for a forge kind.
pub fn adapter(kind: ConnectorKind) -> Option<&'static dyn ForgeConnector> {
    match kind {
        ConnectorKind::Github => Some(&github::GitHub),
        ConnectorKind::Gitlab => Some(&gitlab::GitLab),
        ConnectorKind::Gitea => Some(&gitea::Gitea),
        ConnectorKind::Linear | ConnectorKind::Jira => None,
    }
}

pub(crate) fn unsupported(kind: ConnectorKind, what: &str) -> ConnectorError {
    ConnectorError::unsupported(format!("{kind} does not support {what}"))
}

/// Maps a provider merge refusal: a moved head is a typed head mismatch.
pub(crate) fn merge_refusal(e: ConnectorError, expected: &str) -> ConnectorError {
    let status = e
        .data
        .as_ref()
        .and_then(|d| d["status"].as_u64())
        .unwrap_or(0);
    match status {
        409 => ConnectorError::conflict(
            codes::HEAD_MISMATCH,
            "the provider refused the merge: the head moved since it was reviewed",
        )
        .with_detail(serde_json::json!({"expected_head_sha": expected})),
        405 | 406 | 422 => ConnectorError::conflict(
            codes::NOT_MERGEABLE,
            "the provider reports the pull request is not mergeable",
        ),
        _ => e,
    }
}

/// Readiness for a guarded merge: the blockers, empty when ready.
pub fn readiness(pr: &PullRequest, checks: &[CheckRun], expected_head_sha: &str) -> Vec<String> {
    let mut blockers = Vec::new();
    if pr.merged {
        blockers.push("already_merged".to_owned());
        return blockers;
    }
    if pr.state != "open" {
        blockers.push("closed".to_owned());
    }
    if pr.draft {
        blockers.push("draft".to_owned());
    }
    if pr.mergeable == "conflicting" {
        blockers.push("conflicts".to_owned());
    }
    if pr.mergeable == "blocked" {
        blockers.push("review_policy".to_owned());
    }
    if pr.head_sha != expected_head_sha {
        blockers.push("head_mismatch".to_owned());
    }
    for c in latest_attempts(checks) {
        if c.head_sha != pr.head_sha {
            continue;
        }
        if c.failed() {
            blockers.push(format!("check_failed:{}", c.name));
        } else if !c.passed() {
            blockers.push(format!("check_pending:{}", c.name));
        }
    }
    blockers
}

/// The newest attempt per check name (providers append reruns with new ids).
pub fn latest_attempts(checks: &[CheckRun]) -> Vec<&CheckRun> {
    let mut by_name: std::collections::BTreeMap<&str, &CheckRun> =
        std::collections::BTreeMap::new();
    for c in checks {
        let newer = by_name
            .get(c.name.as_str())
            .is_none_or(|prev| id_order(&c.check_id) >= id_order(&prev.check_id));
        if newer {
            by_name.insert(&c.name, c);
        }
    }
    by_name.into_values().collect()
}

fn id_order(id: &str) -> (usize, String) {
    (id.len(), id.to_owned())
}

/// `str` field or empty.
pub(crate) fn s(v: &serde_json::Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}

/// Numeric or string id as a string.
pub(crate) fn id_str(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr() -> PullRequest {
        PullRequest {
            number: 1,
            title: "t".into(),
            body: String::new(),
            state: "open".into(),
            draft: false,
            head_ref: "a".into(),
            head_sha: "h1".into(),
            base_ref: "main".into(),
            merged: false,
            merge_sha: None,
            mergeable: "clean".into(),
            url: String::new(),
            updated_at: String::new(),
            author: String::new(),
        }
    }

    fn check(id: &str, name: &str, conclusion: Option<&str>) -> CheckRun {
        CheckRun {
            check_id: id.into(),
            name: name.into(),
            status: if conclusion.is_some() {
                "completed"
            } else {
                "queued"
            }
            .into(),
            conclusion: conclusion.map(str::to_owned),
            head_sha: "h1".into(),
            provider: "github-actions".into(),
            rerunnable: true,
        }
    }

    #[test]
    fn readiness_uses_latest_attempt_and_head_guard() {
        let checks = vec![
            check("7", "test", Some("failure")),
            check("12", "test", Some("success")),
        ];
        assert!(readiness(&pr(), &checks, "h1").is_empty());
        assert_eq!(readiness(&pr(), &checks, "h0"), vec!["head_mismatch"]);
        let mut draft = pr();
        draft.draft = true;
        draft.mergeable = "conflicting".into();
        let b = readiness(&draft, &[check("3", "lint", None)], "h1");
        assert_eq!(b, vec!["draft", "conflicts", "check_pending:lint"]);
    }
}
