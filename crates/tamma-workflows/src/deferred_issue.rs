//! Filing review findings a stuck review deferred as a known issue or tech debt (Tam-ma/tamma
//! #745, `wiki/desktop/File-Issue-Directive.md`). Tamma AI's `file_issue` step and the local
//! engine's own deferral both come here.
//!
//! * The title is the dedupe key: an open issue in the project's tracker with the kind label
//!   and exactly this title is reused, never filed twice.
//! * Every text is untrusted and posted as given: nothing is added to the title or the body.
//! * Filing is a tracker write: the caller asks the `file_issue` action first (its level and the
//!   dial decide; see the action matrix).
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
    /// The tracker refused or failed; the message stays on this computer.
    Failed(String),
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

/// The number after `#` in a reference such as `acme/app#812`.
fn number_of(reference: &str) -> Option<u64> {
    reference
        .rsplit_once('#')?
        .1
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

impl Workflows {
    /// Files `issue` in the project's tracker, or reuses the open issue with its exact title.
    /// `command_id` makes a retry replay the first filing; `confirmed` says a person approved
    /// this filing at Tamma Desktop. The caller has already asked the `file_issue` action.
    pub fn file_deferred_issue(
        &self,
        project_id: &str,
        issue: &DeferredIssue,
        command_id: &str,
        confirmed: bool,
    ) -> Filing {
        if !issue.is_valid() {
            return Filing::Failed("the file_issue call is outside its closed values".into());
        }
        let ctx = match self.triage_ctx(project_id) {
            Ok(ctx) => ctx,
            Err(e) => return Filing::Failed(e.to_string()),
        };
        let sources = self.issue_sources();
        let title = issue.title.trim();
        match sources.find_open_titled(&ctx, &issue.kind, title) {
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
            Err(e) => return Filing::Failed(e.message),
        }
        let new = NewIssue {
            title: title.to_owned(),
            body: issue.body.clone(),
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
                None => Filing::Failed("the tracker did not say which issue it filed".into()),
            },
            Err(e) if is_unsupported(&e) => Filing::Unsupported,
            Err(e) => Filing::Failed(e.message),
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
    fn the_number_is_read_from_the_reference() {
        assert_eq!(number_of("acme/app#812"), Some(812));
        assert_eq!(number_of("acme/app#0"), None);
        assert_eq!(number_of("ENG-12"), None);
    }
}
