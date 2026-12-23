//! The `file_issue` stage of a debug or coding run (Tam-ma/tamma #745). Tamma AI sends it after
//! a stuck review's findings were deferred as a known issue or tech debt; this computer files
//! the issue (or reuses the open one with the same title) and reports `filed_issue`.
//!
//! * The dial decides; when it asks, only the person's card approves. The `file_issue` action
//!   is level 65: at a dial of 65 or more filing runs by itself, with no card, by design.
//!   Denied by policy: `denied`, not filed. When the person is needed, the step reports
//!   `needs_approval` and the server asks them at the run's card. Their `approve` is recorded
//!   on this computer, and only that record files the step the server sends again: a resent
//!   step alone, or the Orchestrator's answer, is never an approval.
//! * The call's title and body were scrubbed of credentials, personal details and local paths
//!   when the step arrived, so the card shows exactly what is posted.
//! * A failed filing says why (`file_issue.no_permission`, `file_issue.no_token`,
//!   `file_issue.failed`) in the receipt's notes and on the run's card; the tracker's message,
//!   which may name the account, stays in this computer's log.
//! * A tracker that cannot file issues from here: `blocked` with `unsupported`. The deferral
//!   stands; the server records it loudly as not filed.
//! * Nothing is written into the run's worktree.

use super::receipt::{ActionOutcome, FiledIssue, Status, StepReceipt};
use super::store::{self, DevRunRow};
use crate::deferred_issue::{command_id, Filing};
use crate::error::Result;
use crate::governance::Decision;
use crate::requirements::{ReqWait, WaitChoice};
use crate::service::{lock, Workflows};

/// The stage the server names the step.
pub const STAGE: &str = "file_issue";
/// The action whose level and the dial decide whether filing runs by itself.
pub const ACTION_KEY: &str = "file_issue";

/// The person's answers at the server's approval wait for a filing.
pub const CHOICE_APPROVE: &str = "approve";
pub const CHOICE_SKIP: &str = "skip";

/// The choices the server's approval wait offers (Tam-ma/tamma #745's `ApprovalWait`).
pub fn approval_choices() -> [WaitChoice; 2] {
    [
        WaitChoice::new(CHOICE_APPROVE, "File the issue"),
        WaitChoice::new(
            CHOICE_SKIP,
            "Don't file it (the deferral stands, not filed)",
        ),
    ]
}

/// Whether a wait is the server asking the person to approve a filing: an action approval that
/// offers exactly [`approval_choices`] AND targets the legacy `file_issue` stage, carries
/// `action_key == Some("file_issue")`, or belongs to a step persisted as `is_file_issue`.
pub fn is_approval_wait_for(w: &ReqWait, step_is_file_issue: bool) -> bool {
    let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
    let targets_file_issue =
        w.stage_id == STAGE || w.action_key.as_deref() == Some(ACTION_KEY) || step_is_file_issue;
    w.kind == "action_approval"
        && targets_file_issue
        && ids.len() == 2
        && approval_choices()
            .iter()
            .all(|c| ids.contains(&c.id.as_str()))
}

/// Whether a wait is the server asking the person to approve a filing on the default `file_issue`
/// stage or carrying `action_key == Some("file_issue")`.
pub fn is_approval_wait(w: &ReqWait) -> bool {
    is_approval_wait_for(w, false)
}

fn with_notes(status: Status, notes: &str) -> StepReceipt {
    StepReceipt {
        notes: Some(notes.to_owned()),
        ..StepReceipt::with_status(status)
    }
}

/// The receipt of a filing.
pub fn receipt_of(filing: Filing) -> StepReceipt {
    match filing {
        Filing::Done {
            number,
            url,
            reused,
            doc_location,
        } => StepReceipt {
            action_outcome: Some(ActionOutcome::Done),
            filed_issue: Some(FiledIssue {
                number,
                url,
                reused,
                doc_location: doc_location.to_owned(),
            }),
            ..StepReceipt::with_status(Status::Succeeded)
        },
        Filing::Unsupported => with_notes(Status::Blocked, "unsupported"),
        Filing::Failed { reason, message } => {
            // The tracker's message stays on this computer.
            let message = tamma_core::redact::scrub_for_posting(&message);
            tracing::warn!(error = %message, reason, "could not file the deferred review findings");
            with_notes(Status::Failed, &format!("file_issue.{reason}"))
        }
    }
}

/// A filing that names where it went: a positive issue number or a document location.
pub fn is_filed(f: &FiledIssue) -> bool {
    f.number > 0 || f.doc_location != "none"
}

/// The result a filing keeps for later steps, as the issue cycle keeps it:
/// `{status, summary, data: {filed_issue}}`. Never `done` without a number or a document
/// location.
pub fn stage_result(r: &StepReceipt) -> serde_json::Value {
    match r.filed_issue.as_ref() {
        Some(f) if is_filed(f) => serde_json::json!({
            "status": "done",
            "summary": if f.reused {
                format!("Reused existing issue #{}.", f.number)
            } else {
                format!("Filed issue #{}.", f.number)
            },
            "data": {"filed_issue": f},
            "files": [],
        }),
        Some(_) => serde_json::json!({
            "status": "failed",
            "summary": "Issue filing returned neither an issue number nor a document location.",
            "data": {},
            "files": [],
        }),
        None => serde_json::json!({
            "status": match r.action_outcome {
                Some(ActionOutcome::NeedsApproval) => "needs_approval",
                _ => match r.status {
                    Status::Succeeded => "succeeded",
                    Status::Blocked => "blocked",
                    _ => "failed",
                },
            },
            "summary": r.notes.clone().unwrap_or_default(),
            "data": {},
            "files": [],
        }),
    }
}

impl Workflows {
    pub(super) fn devrun_file_issue(&self, row: &DevRunRow) -> Result<StepReceipt> {
        let Some(issue) = lock(&self.dev_file_issues).get(&row.run_id).cloned() else {
            // The call is kept in memory only: after a restart the server sends it again.
            return Ok(with_notes(Status::Failed, "file_issue.failed"));
        };
        if !issue.is_valid() {
            return Ok(with_notes(Status::Failed, "file_issue.invalid_call"));
        }
        let project_id = row.project_id.clone();
        let cmd = command_id(&row.run_id, &issue.title);
        let mut data = self.read(|c| store::data(c, &row.run_id))?;
        let decision = self.action_decision(ACTION_KEY)?;
        if decision == Decision::Denied {
            return Ok(StepReceipt {
                action_outcome: Some(ActionOutcome::Denied),
                ..with_notes(Status::Blocked, "governance.denied")
            });
        }
        // Only the person's answer at the card on this computer approves (`devruns_answer`).
        // Bound to the whole call: a resent call with any field changed is not approved.
        let key = issue.approval_key(&cmd);
        let approved = data.facts.file_issue_approved.as_deref() == Some(key.as_str());
        let automated = decision == Decision::Automated;
        if !approved && !automated && data.facts.file_issue_asked.as_deref() == Some(key.as_str()) {
            // Sent again, but nobody approved it here: not filed.
            return Ok(StepReceipt {
                action_outcome: Some(ActionOutcome::Denied),
                ..with_notes(Status::Blocked, "governance.denied")
            });
        }
        if !approved && !automated {
            data.facts.file_issue_asked = Some(key);
            let facts = data.facts;
            self.tx(|tx| store::save_facts(tx, &row.run_id, &facts))?;
            return Ok(StepReceipt {
                action_outcome: Some(ActionOutcome::NeedsApproval),
                ..StepReceipt::with_status(Status::Succeeded)
            });
        }
        let filing = self.file_deferred_issue(&project_id, &issue, &cmd, approved);
        let failure = match &filing {
            Filing::Failed { reason, .. } => Some((*reason).to_owned()),
            _ => None,
        };
        let mut data = self.read(|c| store::data(c, &row.run_id))?;
        if data.facts.file_issue_failure != failure {
            data.facts.file_issue_failure = failure;
            let facts = data.facts;
            self.tx(|tx| store::save_facts(tx, &row.run_id, &facts))?;
        }
        Ok(receipt_of(filing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_filing_approval_wait_is_one() {
        let wait = |kind: &str, stage: &str, ids: &[&str]| ReqWait {
            wait_id: "w".into(),
            stage_id: stage.into(),
            kind: kind.into(),
            reason_code: None,
            question: "q".into(),
            options: ids.iter().map(|i| WaitChoice::new(i, "x")).collect(),
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: None,
        };
        assert!(is_approval_wait(&wait(
            "action_approval",
            STAGE,
            &["approve", "skip"]
        )));
        assert!(!is_approval_wait(&wait(
            "question",
            STAGE,
            &["approve", "skip"]
        )));
        assert!(!is_approval_wait(&wait(
            "action_approval",
            "verify",
            &["approve", "skip"]
        )));
        assert!(!is_approval_wait(&wait(
            "action_approval",
            STAGE,
            &["approve", "retry"]
        )));
        // Custom tracker stage names (e.g. `file_debt`) match via `action_key == "file_issue"`
        // or persisted `step_is_file_issue = true`.
        let mut custom_stage = wait("action_approval", "file_debt", &["approve", "skip"]);
        assert!(is_approval_wait_for(&custom_stage, true));
        custom_stage.action_key = Some(ACTION_KEY.into());
        assert!(is_approval_wait(&custom_stage));
    }

    #[test]
    fn each_filing_has_the_cells_receipt() {
        let v = serde_json::to_value(receipt_of(Filing::Done {
            number: 812,
            url: Some("https://github.com/acme/app/issues/812".into()),
            reused: false,
            doc_location: "none",
        }))
        .unwrap();
        assert_eq!(v["status"], "succeeded");
        assert_eq!(v["action_outcome"], "done");
        assert_eq!(v["filed_issue"]["number"], 812);
        assert_eq!(v["filed_issue"]["doc_location"], "none");
        let v = serde_json::to_value(receipt_of(Filing::Unsupported)).unwrap();
        assert_eq!(v["status"], "blocked");
        assert_eq!(v["notes"], "unsupported");
        for (reason, notes) in [
            (crate::deferred_issue::failure::FAILED, "file_issue.failed"),
            (
                crate::deferred_issue::failure::NO_TOKEN,
                "file_issue.no_token",
            ),
            (
                crate::deferred_issue::failure::NO_PERMISSION,
                "file_issue.no_permission",
            ),
        ] {
            let v = serde_json::to_value(receipt_of(Filing::Failed {
                reason,
                message: "token for /Users/me".into(),
            }))
            .unwrap();
            assert_eq!(v["notes"], notes);
            assert!(!v.to_string().contains("/Users/me"));
        }
    }
}
