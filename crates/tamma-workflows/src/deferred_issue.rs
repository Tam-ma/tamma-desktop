//! Filing review findings a stuck review deferred as a known issue or tech debt (Tam-ma/tamma
//! #745, `wiki/desktop/File-Issue-Directive.md`). Tamma AI's `file_issue` step and the local
//! engine's own deferral both come here.
//!
//! * Every text is untrusted. Title and body are scrubbed of credentials, personal details and
//!   local paths ([`DeferredIssue::scrubbed`]) where the call reaches this computer, so the
//!   approval question shows exactly what is posted.
//! * Reuse: the body ends with a hidden marker naming the project and the title
//!   ([`marker`]). Only an open issue with the kind label that carries the marker and was filed
//!   by the project's own tracker account is reused, so nobody else's issue (same title or a
//!   copied marker) ever stands in for the filing.
//! * Filing is a tracker write: the caller asks the `file_issue` action first. The dial decides
//!   (the action's level is 65, so at or above it filing runs by itself, by design); when it
//!   asks, only the person's card approves.
//! * A project whose tracker cannot file issues (no GitHub repository, or a Linear tracker this
//!   computer cannot file in yet) gets [`Filing::Unsupported`]: the deferral stands and is
//!   recorded loudly as not filed. The record is never written into the run's worktree: the
//!   change there is the one its checks and review passed, and delivery refuses any other.

use serde::{Deserialize, Serialize};

use crate::issues::{NewIssue, Tracker};
use crate::service::Workflows;

pub const KNOWN_ISSUE: &str = "known-issue";
pub const TECH_DEBT: &str = "tech-debt";
pub const BACKLOG: &str = "backlog";
pub const FIX_NEXT: &str = "fix_next";
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_BODY_CHARS: usize = 8_000;
/// Maximum body length accepted by Engine 12 `tracker_action` `file_issue`.
pub const TRACKER_FILE_ISSUE_MAX_BODY_CHARS: usize = 4_000;
/// Closed label allowlist for Engine 12 `tracker_action` `file_issue`.
pub const TRACKER_FILE_ISSUE_LABELS: [&str; 6] = [
    TECH_DEBT,
    KNOWN_ISSUE,
    "tamma:p0",
    "tamma:p1",
    "tamma:p2",
    "tamma:p3",
];

/// What to file for an Engine 12 `tracker_action` `file_issue` call: required title (<= 200 chars)
/// and body (<= 4,000 chars), plus optional labels from [`TRACKER_FILE_ISSUE_LABELS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerFileIssue {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub labels: Vec<String>,
}

impl TrackerFileIssue {
    /// Scrubs title and body of credentials, personal details, and local paths for posting.
    pub fn scrubbed(&self) -> Self {
        Self {
            title: tamma_core::redact::scrub_for_posting(self.title.trim()),
            body: tamma_core::redact::scrub_for_posting(&self.body),
            labels: self.labels.clone(),
        }
    }

    /// True iff title, body, and optional labels all satisfy the Engine 12 closed bounds.
    pub fn is_valid(&self) -> bool {
        let title = self.title.trim();
        let body = self.body.trim();
        if title.is_empty()
            || title.chars().count() > MAX_TITLE_CHARS
            || title.chars().any(char::is_control)
        {
            return false;
        }
        if body.is_empty()
            || self.body.chars().count() > TRACKER_FILE_ISSUE_MAX_BODY_CHARS
            || self
                .body
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return false;
        }
        let mut seen = std::collections::BTreeSet::new();
        self.labels.iter().all(|label| {
            TRACKER_FILE_ISSUE_LABELS.contains(&label.as_str()) && seen.insert(label.as_str())
        })
    }

    /// The body as posted: the scrubbed body, then the hidden [`marker`] on its own line.
    pub fn posted_body(&self, project_id: &str) -> String {
        let body = self.body.trim_end();
        let m = marker(project_id, &self.title);
        if body.is_empty() {
            m
        } else {
            format!("{body}\n\n{m}")
        }
    }

    /// Human-readable approval prompt built from the scrubbed call on this computer.
    pub fn approval_question(&self) -> String {
        const PREVIEW_CHARS: usize = 300;
        let body: String = self.body.trim().chars().take(PREVIEW_CHARS).collect();
        let more = if self.body.trim().chars().count() > PREVIEW_CHARS {
            "…"
        } else {
            ""
        };
        if self.labels.is_empty() {
            format!(
                "File the issue \"{}\"? It says: \"{body}{more}\"",
                self.title.trim()
            )
        } else {
            format!(
                "File the issue \"{}\" ({})? It says: \"{body}{more}\"",
                self.title.trim(),
                self.labels.join(", ")
            )
        }
    }
}

/// What to file: the `file_issue` call's own fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredIssue {
    /// `known-issue` | `tech-debt` (also the issue's kind label).
    pub kind: String,
    pub title: String,
    pub body: String,
    /// The kind label and `tamma:p0`..`tamma:p3`.
    pub labels: Vec<String>,
    /// `backlog` | `fix_next`.
    pub when: String,
    #[serde(default)]
    pub finding_ids: Vec<String>,
}

impl DeferredIssue {
    /// The call with its title and body scrubbed for posting
    /// ([`tamma_core::redact::scrub_for_posting`]). Scrubbing again changes nothing.
    pub fn scrubbed(&self) -> DeferredIssue {
        DeferredIssue {
            title: tamma_core::redact::scrub_for_posting(self.title.trim()),
            body: tamma_core::redact::scrub_for_posting(&self.body),
            ..self.clone()
        }
    }

    /// The body as posted: the call's body, then the hidden [`marker`] on its own line.
    pub fn posted_body(&self, project_id: &str) -> String {
        let body = self.body.trim_end();
        let marker = marker(project_id, &self.title);
        if body.is_empty() {
            marker
        } else {
            format!("{body}\n\n{marker}")
        }
    }

    /// What a person's approval is bound to: the filing's command id and a digest of the whole
    /// call (kind, title, body, labels, when, finding ids). A call sent again with any of them
    /// changed is a different filing, and the approval does not cover it.
    pub fn approval_key(&self, command_id: &str) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        let digest = hex::encode(Sha256::digest(&bytes));
        format!("{command_id}:{}", &digest[..32])
    }

    /// The approval question this computer shows, built from the call it holds (never from the
    /// server's wait text): the title, the labels and the start of the body.
    pub fn approval_question(&self) -> String {
        const PREVIEW_CHARS: usize = 300;
        let body: String = self.body.trim().chars().take(PREVIEW_CHARS).collect();
        let more = if self.body.trim().chars().count() > PREVIEW_CHARS {
            "…"
        } else {
            ""
        };
        format!(
            "File the issue \"{}\" ({}) for the deferred review findings? It says: \"{body}{more}\"",
            self.title.trim(),
            self.labels.join(", ")
        )
    }

    /// Only the values the cell sends: a known kind, its label plus one priority label, a known
    /// `when`, a one-line title and a body within the limits.
    pub fn is_valid(&self) -> bool {
        let title = self.title.trim();
        matches!(self.kind.as_str(), KNOWN_ISSUE | TECH_DEBT)
            && !title.is_empty()
            && title.chars().count() <= MAX_TITLE_CHARS
            && !title.chars().any(char::is_control)
            && self.body.chars().count() <= MAX_BODY_CHARS
            && matches!(self.when.as_str(), BACKLOG | FIX_NEXT)
            && self.labels.len() == 2
            && self.labels.contains(&self.kind)
            && self.labels.iter().all(|l| {
                *l == self.kind
                    || matches!(
                        l.as_str(),
                        "tamma:p0" | "tamma:p1" | "tamma:p2" | "tamma:p3"
                    )
            })
    }
}

/// The hidden line that marks an issue as this project's filing of this title:
/// `<!-- tamma:deferred:<project>:<first 16 hex of sha256(title)> -->`. A project id outside
/// `[A-Za-z0-9._-]` (or longer than 64) is written as `h` and a hash of it, so the marker stays
/// one closed HTML comment.
pub fn marker(project_id: &str, title: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));
    let plain = !project_id.is_empty()
        && project_id.len() <= 64
        && project_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !project_id.contains("--");
    let project = if plain {
        project_id.to_owned()
    } else {
        format!("h{}", &hash(project_id)[..16])
    };
    format!(
        "<!-- tamma:deferred:{project}:{} -->",
        &hash(title.trim())[..16]
    )
}

/// Why a filing failed, as the person and the cell see it (closed values; the tracker's own
/// message stays in this computer's log).
pub mod failure {
    /// The tracker account may not file issues in the repository.
    pub const NO_PERMISSION: &str = "no_permission";
    /// No tracker account (or its sign-in expired) for the project.
    pub const NO_TOKEN: &str = "no_token";
    /// Anything else.
    pub const FAILED: &str = "failed";
}

/// How filing went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filing {
    /// Filed, or an open issue with the same title reused.
    Done {
        number: u64,
        url: Option<String>,
        reused: bool,
        /// Where it is documented besides the tracker: `none` (nothing is written into the
        /// verified change).
        doc_location: &'static str,
    },
    /// The project's tracker cannot file issues from this computer.
    Unsupported,
    /// The tracker refused or failed: `reason` is one of [`failure`]; the message stays on this
    /// computer.
    Failed {
        reason: &'static str,
        message: String,
    },
}

impl Filing {
    fn failed(message: impl Into<String>) -> Self {
        Filing::Failed {
            reason: failure::FAILED,
            message: message.into(),
        }
    }

    /// A tracker error, with the reason a person can act on.
    fn from_port(e: crate::ports::PortError) -> Self {
        let reason = match e.reason.as_deref() {
            Some("CONNECTOR.SCOPE.DENIED" | "GOVERNANCE.DENIED") => failure::NO_PERMISSION,
            Some("CONNECTOR.ACCOUNT.NOT_FOUND" | "CONNECTOR.AUTH.EXPIRED") => failure::NO_TOKEN,
            _ => failure::FAILED,
        };
        Filing::Failed {
            reason,
            message: e.message,
        }
    }
}

/// The command id of a run's filing of one title: a retry (or the step sent again after the
/// person approved it) replays the first filing.
pub fn command_id(run_id: &str, title: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(title.trim().as_bytes()));
    format!("file-issue:{run_id}:{}", &digest[..16])
}

fn is_unsupported(e: &crate::ports::PortError) -> bool {
    e.reason.as_deref() == Some("unsupported")
}

/// The issue number from a GitHub (`acme/app#812`) or Linear (`ENG-42`) reference.
fn number_of_tracker_ref(reference: &str) -> Option<u64> {
    reference
        .rsplit_once('#')
        .or_else(|| reference.rsplit_once('-'))?
        .1
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i32::MAX as u64)
}

/// The number after `#` in a reference such as `acme/app#812`.
fn number_of(reference: &str) -> Option<u64> {
    reference
        .rsplit_once('#')?
        .1
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

/// Only a person answers the card asking to file deferred findings (the action gate the
/// daemon's `file_issue` step opens): never the Orchestrator, an agent, a schedule or Tamma.
pub(crate) fn check_person_answer(
    conn: &rusqlite::Connection,
    bookmark_id: &str,
    principal: &str,
) -> crate::error::Result<()> {
    let Some(bm) = crate::tasks::get_bookmark(conn, bookmark_id)? else {
        return Ok(());
    };
    if bm.gate == "action"
        && bm.request["action_key"].as_str() == Some(crate::devruns::file_issue::ACTION_KEY)
        && !crate::done_gates::by_person(principal)
    {
        return Err(crate::error::WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "FILE_ISSUE.PERSON_REQUIRED",
            "Only the person can approve filing this issue: give it to them with workflow.ask_person.",
        ));
    }
    Ok(())
}

impl Workflows {
    /// Files `issue` in the project's tracker, or reuses this project's open filing of the same
    /// title (see [`marker`]). `command_id` makes a retry replay the first filing; `confirmed`
    /// says a person approved this filing at Tamma Desktop. The caller has already asked the
    /// `file_issue` action.
    pub fn file_deferred_issue(
        &self,
        project_id: &str,
        issue: &DeferredIssue,
        command_id: &str,
        confirmed: bool,
    ) -> Filing {
        // Already scrubbed where the call arrived; scrubbing again changes nothing.
        let issue = issue.scrubbed();
        if !issue.is_valid() {
            return Filing::failed("the file_issue call is outside its closed values");
        }
        let ctx = match self.triage_ctx(project_id) {
            Ok(ctx) => ctx,
            Err(e) => return Filing::failed(e.to_string()),
        };
        let sources = self.issue_sources();
        let marker = marker(project_id, &issue.title);
        match sources.find_own_marked(&ctx, &issue.kind, &marker) {
            Ok((_, Some(found))) => {
                return Filing::Done {
                    number: found.number,
                    url: found.url,
                    reused: true,
                    doc_location: "none",
                }
            }
            Ok((Tracker::Github, None)) => {}
            Ok((_, None)) => return Filing::Unsupported,
            Err(e) if is_unsupported(&e) => return Filing::Unsupported,
            Err(e) => return Filing::from_port(e),
        }
        let new = NewIssue {
            title: issue.title.clone(),
            body: issue.posted_body(project_id),
            labels: issue.labels.clone(),
            parent: None,
            source_alert: None,
        };
        match sources.create(&ctx, &new, command_id, confirmed) {
            Ok(filed) => match number_of(&filed.reference) {
                Some(number) => Filing::Done {
                    number,
                    url: Some(filed.url).filter(|u| !u.is_empty()),
                    reused: false,
                    doc_location: "none",
                },
                None => Filing::failed("the tracker did not say which issue it filed"),
            },
            Err(e) if is_unsupported(&e) => Filing::Unsupported,
            Err(e) => Filing::from_port(e),
        }
    }

    /// Files an Engine 12 `tracker_action` `file_issue` call in the project's configured tracker,
    /// reusing an open own-marked filing when a kind label (`tech-debt` or `known-issue`) is
    /// present and returning the real tracker result (`Done` / `Unsupported` / `Failed`).
    pub fn file_tracker_issue(
        &self,
        project_id: &str,
        issue: &TrackerFileIssue,
        command_id: &str,
        confirmed: bool,
    ) -> Filing {
        if !issue.is_valid() {
            return Filing::failed("the file_issue call is outside its closed values");
        }
        let issue = issue.scrubbed();
        if !issue.is_valid() {
            return Filing::failed("the file_issue call is outside its closed values");
        }
        let ctx = match self.triage_ctx(project_id) {
            Ok(ctx) => ctx,
            Err(e) => return Filing::failed(e.to_string()),
        };
        let sources = self.issue_sources();
        let m = marker(project_id, &issue.title);
        if let Some(kind_label) = issue
            .labels
            .iter()
            .find(|l| matches!(l.as_str(), TECH_DEBT | KNOWN_ISSUE))
        {
            match sources.find_own_marked(&ctx, kind_label, &m) {
                Ok((_, Some(found))) => {
                    return Filing::Done {
                        number: found.number,
                        url: found.url,
                        reused: true,
                        doc_location: "none",
                    };
                }
                Ok((_, None)) => {}
                Err(e) if is_unsupported(&e) => {}
                Err(e) => return Filing::from_port(e),
            }
        }
        let new = NewIssue {
            title: issue.title.clone(),
            body: issue.posted_body(project_id),
            labels: issue.labels.clone(),
            parent: None,
            source_alert: None,
        };
        match sources.create(&ctx, &new, command_id, confirmed) {
            Ok(filed) => match number_of_tracker_ref(&filed.reference) {
                Some(number) => Filing::Done {
                    number,
                    url: Some(filed.url).filter(|u| !u.is_empty()),
                    reused: false,
                    doc_location: "none",
                },
                None => Filing::failed("the tracker did not say which issue it filed"),
            },
            Err(e) if is_unsupported(&e) => Filing::Unsupported,
            Err(e) => Filing::from_port(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_covers_only_the_exact_call() {
        let cmd = command_id("run-1", &issue().title);
        let key = issue().approval_key(&cmd);
        assert_eq!(key, issue().approval_key(&cmd));
        let mut body = issue();
        body.body.push_str("- more\n");
        let mut labels = issue();
        labels.labels[1] = "tamma:p3".into();
        let mut when = issue();
        when.when = BACKLOG.into();
        for changed in [body, labels, when] {
            // Same title, so the same command id: still a different filing to approve.
            assert_eq!(command_id("run-1", &changed.title), cmd);
            assert_ne!(changed.approval_key(&cmd), key);
        }
        assert!(issue()
            .approval_question()
            .contains("It says: \"## Findings\""));
    }

    fn issue() -> DeferredIssue {
        DeferredIssue {
            kind: TECH_DEBT.into(),
            title: "Tech debt: self-review findings sum_order".into(),
            body: "## Findings\n".into(),
            labels: vec![TECH_DEBT.into(), "tamma:p2".into()],
            when: FIX_NEXT.into(),
            finding_ids: vec!["sum_order".into()],
        }
    }

    #[test]
    fn only_closed_values_are_filed() {
        assert!(issue().is_valid());
        for bad in [
            DeferredIssue {
                kind: "bug".into(),
                ..issue()
            },
            DeferredIssue {
                when: "later".into(),
                ..issue()
            },
            DeferredIssue {
                title: " ".into(),
                ..issue()
            },
            DeferredIssue {
                title: "a\nb".into(),
                ..issue()
            },
            DeferredIssue {
                labels: vec![TECH_DEBT.into(), "urgent".into()],
                ..issue()
            },
            DeferredIssue {
                labels: vec![KNOWN_ISSUE.into(), "tamma:p2".into()],
                ..issue()
            },
            DeferredIssue {
                body: "x".repeat(MAX_BODY_CHARS + 1),
                ..issue()
            },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
    }

    #[test]
    fn the_question_shows_the_scrubbed_text_that_is_posted() {
        // Built at run time, so no secret scanner mistakes the test for a leak.
        let token = format!("ghp_{}", "x1".repeat(18));
        let home = format!("/Users/{}/app/.env", "pat-example");
        let raw = DeferredIssue {
            title: format!("Tech debt: retry with {token}"),
            body: format!("## Findings\nSeen in {home}\n"),
            ..issue()
        };
        let call = raw.scrubbed();
        assert_eq!(call.scrubbed(), call);
        let question = call.approval_question();
        let posted = call.posted_body("p1");
        for text in [&question, &call.title, &posted] {
            assert!(!text.contains(&token), "{text}");
            assert!(!text.contains("pat-example"), "{text}");
        }
        assert!(question.contains(&call.title));
        assert!(question.contains(call.body.trim()), "{question}");
        assert!(posted.starts_with(call.body.trim_end()));
        assert!(posted.ends_with(&marker("p1", &call.title)));
    }

    #[test]
    fn the_marker_names_the_project_and_the_title_in_one_closed_comment() {
        let m = marker("p1", " Tech debt: x ");
        assert_eq!(m, marker("p1", "Tech debt: x"));
        assert!(
            m.starts_with("<!-- tamma:deferred:p1:") && m.ends_with(" -->"),
            "{m}"
        );
        assert_ne!(m, marker("p2", "Tech debt: x"));
        assert_ne!(m, marker("p1", "Tech debt: y"));
        for odd in ["a b", "x-->y", "a--b", ""] {
            let m = marker(odd, "t");
            assert!(m.starts_with("<!-- tamma:deferred:h"), "{m}");
            assert_eq!(m.matches("--").count(), 2, "{m}");
        }
    }

    #[test]
    fn a_tracker_error_says_why_without_its_message() {
        let port = |reason: Option<&str>| crate::ports::PortError {
            reason: reason.map(str::to_owned),
            message: "token ghp_… refused".into(),
            retryable: false,
            outcome_unknown: false,
            data: None,
        };
        let reason = |f: Filing| match f {
            Filing::Failed { reason, .. } => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            reason(Filing::from_port(port(Some("CONNECTOR.SCOPE.DENIED")))),
            failure::NO_PERMISSION
        );
        assert_eq!(
            reason(Filing::from_port(port(Some("GOVERNANCE.DENIED")))),
            failure::NO_PERMISSION
        );
        assert_eq!(
            reason(Filing::from_port(port(Some("CONNECTOR.ACCOUNT.NOT_FOUND")))),
            failure::NO_TOKEN
        );
        assert_eq!(
            reason(Filing::from_port(port(Some("CONNECTOR.AUTH.EXPIRED")))),
            failure::NO_TOKEN
        );
        assert_eq!(
            reason(Filing::from_port(port(Some("CONNECTOR.REMOTE_ERROR")))),
            failure::FAILED
        );
        assert_eq!(reason(Filing::from_port(port(None))), failure::FAILED);
    }

    #[test]
    fn the_number_is_read_from_the_reference() {
        assert_eq!(number_of("acme/app#812"), Some(812));
        assert_eq!(number_of("acme/app#0"), None);
        assert_eq!(number_of("ENG-12"), None);
    }
}
