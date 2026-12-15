//! The `file_issue` step (Tam-ma/tamma #745): review findings a stuck review deferred as a known
//! issue or tech debt, filed (or an open issue with the same title reused) in the project's
//! tracker. The call's text is untrusted and posted as given.
//!
//! * The `file_issue` action decides first, at its level and the dial (the person is asked
//!   here when it needs them). Refused: `denied`, and the deferral stands, not filed.
//! * A project whose tracker cannot file issues from this computer: `blocked` with the note
//!   `unsupported`, which the cell records loudly as "deferred, not filed (unsupported)".
//! * Filing never touches the worktree, so the reviewed change is still the one delivered.

use tamma_brain_client::protocol::{file_issue, ActionOutcome, FileIssueCall, FiledIssue};
use tamma_brain_client::{CallOutcome, StepContext};
use tamma_workflows::deferred_issue::{command_id, DeferredIssue, Filing};

use super::DaemonExecutor;

/// The deferral the call carries, in the filing module's terms.
pub(crate) fn deferred_issue(call: &FileIssueCall) -> DeferredIssue {
    DeferredIssue {
        kind: call.kind.clone(),
        title: call.title.clone(),
        body: call.body.clone(),
        labels: call.labels.clone(),
        when: call.when.clone(),
        finding_ids: call.finding_ids.clone(),
    }
}

/// The receipt part of a filing.
pub(crate) fn outcome_of(filing: Filing) -> CallOutcome {
    match filing {
        Filing::Done {
            number,
            url,
            reused,
            doc_location,
        } => CallOutcome {
            action_outcome: Some(ActionOutcome::Done),
            filed_issue: Some(FiledIssue {
                number,
                url,
                reused,
                doc_location: doc_location.to_owned(),
            }),
            ..CallOutcome::default()
        },
        Filing::Unsupported => CallOutcome::blocked(file_issue::UNSUPPORTED),
        Filing::Failed(why) => {
            // The tracker's message stays on this computer; the cell hears the code only.
            tracing::warn!(error = %why, "could not file the deferred review findings");
            CallOutcome::failed("file_issue.failed")
        }
    }
}

impl DaemonExecutor {
    pub(super) fn file_issue(&self, ctx: &StepContext<'_>, call: &FileIssueCall) -> CallOutcome {
        if !call.is_valid() {
            return CallOutcome::failed("file_issue.invalid_call");
        }
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return CallOutcome::blocked(file_issue::UNSUPPORTED);
        };
        let question = format!(
            "File the issue \"{}\" ({}) for the deferred review findings?",
            call.title.trim(),
            call.labels.join(", ")
        );
        if !self.allowed(ctx, file_issue::ACTION_KEY, &question) {
            return CallOutcome {
                action_outcome: Some(ActionOutcome::Denied),
                ..CallOutcome::blocked("governance.denied")
            };
        }
        let issue = deferred_issue(call);
        outcome_of(w.file_deferred_issue(
            &wf.project_id,
            &issue,
            &command_id(ctx.run_id, &issue.title),
            true,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_filing_maps_to_the_cells_receipt() {
        let done = outcome_of(Filing::Done {
            number: 812,
            url: Some("https://github.com/acme/app/issues/812".into()),
            reused: true,
            doc_location: "none",
        });
        assert_eq!(done.action_outcome, Some(ActionOutcome::Done));
        let filed = done.filed_issue.unwrap();
        assert!(filed.is_valid());
        assert!(filed.reused);
        let r = tamma_brain_client::build_receipt(vec![outcome_of(Filing::Unsupported)]);
        assert_eq!(r.notes.as_deref(), Some("unsupported"));
        assert_eq!(r.action_outcome, None);
        let r = tamma_brain_client::build_receipt(vec![outcome_of(Filing::Failed(
            "token /Users/me/secret".into(),
        ))]);
        assert_eq!(r.notes.as_deref(), Some("file_issue.failed"));
    }
}
