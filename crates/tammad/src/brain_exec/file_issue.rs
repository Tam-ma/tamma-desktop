//! The `file_issue` step (Tam-ma/tamma #745): review findings a stuck review deferred as a known
//! issue or tech debt, filed in the project's tracker (or this project's open filing of the
//! same title reused; see [`tamma_workflows::deferred_issue::marker`]).
//!
//! * The call's title and body are untrusted: they are scrubbed of credentials, personal
//!   details and local paths first, so the card shows exactly what is posted.
//! * The dial decides; when it asks, only the person's card approves. The `file_issue` action
//!   is level 65: at a dial of 65 or more filing runs by itself, with no card, by design.
//!   Below it the person answers an action card, and only a person's answer counts there (the
//!   Orchestrator's is refused). Refused: `denied`, and the deferral stands, not filed.
//! * A project whose tracker cannot file issues from this computer: `blocked` with the note
//!   `unsupported`, which the cell records loudly as "deferred, not filed (unsupported)".
//! * A failed filing says why in closed words (`file_issue.no_permission`,
//!   `file_issue.no_token`, `file_issue.failed`); the tracker's message stays here.
//! * Filing never touches the worktree, so the reviewed change is still the one delivered.

use serde_json::Value;
use tamma_brain_client::protocol::{file_issue, ActionOutcome, FileIssueCall, FiledIssue};
use tamma_brain_client::{CallOutcome, StepContext};
use tamma_workflows::deferred_issue::{command_id, DeferredIssue, Filing, TrackerFileIssue};

use super::DaemonExecutor;

/// Validates and parses Engine 12 `tracker_action` (`action: "file_issue"`) parameters.
///
/// Requires an object with `title` (1..=200 chars), `body` (1..=4,000 chars), and optional
/// `labels` from `tech-debt`, `known-issue`, `tamma:p0`..`tamma:p3` (no unknown keys, no
/// duplicates). Returns the scrubbed [`TrackerFileIssue`] ready for approval display and filing.
pub(super) fn parse_tracker_file_issue_params(
    params: Option<&Value>,
) -> Result<TrackerFileIssue, &'static str> {
    let Some(map) = params.and_then(Value::as_object) else {
        return Err("file_issue.invalid_call");
    };
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "title" | "body" | "labels"))
    {
        return Err("file_issue.invalid_call");
    }
    let Some(title) = map.get("title").and_then(Value::as_str) else {
        return Err("file_issue.invalid_call");
    };
    let Some(body) = map.get("body").and_then(Value::as_str) else {
        return Err("file_issue.invalid_call");
    };
    let labels = match map.get("labels") {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("file_issue.invalid_call");
                };
                out.push(s.to_owned());
            }
            out
        }
        Some(_) => return Err("file_issue.invalid_call"),
    };
    let raw = TrackerFileIssue {
        title: title.to_owned(),
        body: body.to_owned(),
        labels,
    };
    if !raw.is_valid() {
        return Err("file_issue.invalid_call");
    }
    let scrubbed = raw.scrubbed();
    if !scrubbed.is_valid() {
        return Err("file_issue.invalid_call");
    }
    Ok(scrubbed)
}

/// The deferral the call carries, in the filing module's terms, scrubbed for posting.
pub(crate) fn deferred_issue(call: &FileIssueCall) -> DeferredIssue {
    DeferredIssue {
        kind: call.kind.clone(),
        title: call.title.clone(),
        body: call.body.clone(),
        labels: call.labels.clone(),
        when: call.when.clone(),
        finding_ids: call.finding_ids.clone(),
    }
    .scrubbed()
}

/// The receipt part of a filing.
pub(crate) fn outcome_of(filing: Filing) -> CallOutcome {
    match filing {
        Filing::Done {
            number,
            url: _,
            reused,
            doc_location,
        } => CallOutcome {
            action_outcome: Some(ActionOutcome::Done),
            filed_issue: Some(FiledIssue {
                number,
                // The tracker URL stays on this computer; `persist_local_filing` keeps it locally.
                url: None,
                reused,
                doc_location: doc_location.to_owned(),
            }),
            ..CallOutcome::default()
        },
        Filing::Unsupported => CallOutcome::blocked(file_issue::UNSUPPORTED),
        Filing::Failed { reason, message } => {
            // The tracker's message stays on this computer; the cell hears the reason only.
            let message = tamma_core::redact::scrub_for_posting(&message);
            tracing::warn!(error = %message, reason, "could not file the deferred review findings");
            CallOutcome::failed(format!("file_issue.{reason}"))
        }
    }
}

/// Persists the local JSON stage output (`data.filed_issue` on success; real failure status
/// without `filed_issue` on failure) and appends successful filings to the run's `filed_issues`
/// list. Never writes `status: "done"` without a positive `number` or a non-`"none"` `doc_location`.
pub(super) fn persist_local_filing(
    w: &tamma_workflows::Workflows,
    wf: &tamma_workflows::engine::WorkflowRow,
    run_id: &str,
    stage_id: &str,
    step_seq: u32,
    filing: &Filing,
) {
    let payload = match filing {
        Filing::Done {
            number,
            url,
            reused,
            doc_location,
        } if *number > 0 || *doc_location != "none" => {
            let entry = serde_json::json!({
                "number": number,
                "url": url,
                "reused": reused,
                "doc_location": doc_location,
            });
            let _ = w.record_cloud_filed_issue(wf, run_id, entry.clone());
            let summary = if *reused {
                format!("Reused existing issue #{number}.")
            } else {
                format!("Filed issue #{number}.")
            };
            serde_json::json!({
                "status": "done",
                "summary": summary,
                "data": { "filed_issue": entry },
                "files": [],
            })
        }
        Filing::Done { .. } => serde_json::json!({
            "status": "failed",
            "summary": "Issue filing returned neither an issue number nor a document location.",
            "data": {},
            "files": [],
        }),
        Filing::Unsupported => serde_json::json!({
            "status": "blocked",
            "summary": "Issue filing is not supported for this project tracker.",
            "data": {},
            "files": [],
        }),
        Filing::Failed { reason, .. } => serde_json::json!({
            "status": "failed",
            "summary": format!("Issue filing failed ({reason})."),
            "data": {},
            "files": [],
        }),
    };
    let _ = w.keep_cloud_output(
        wf,
        run_id,
        "tracker",
        stage_id,
        step_seq,
        &payload.to_string(),
    );
}

impl DaemonExecutor {
    pub(super) fn file_issue(&self, ctx: &StepContext<'_>, call: &FileIssueCall) -> CallOutcome {
        if !call.is_valid() {
            return CallOutcome::failed("file_issue.invalid_call");
        }
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return CallOutcome::blocked(file_issue::UNSUPPORTED);
        };
        // The card shows the scrubbed call: what the person approves is what is posted.
        // Enrich title/body locally when the server only had `"-"` or opaque finding ids, and
        // include any local suggested fix the person wrote for this run.
        let mut issue = deferred_issue(call);
        let local_title = tamma_workflows::engine::work_request_text(&wf.params)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if !local_title.is_empty() && (issue.title.trim() == "-" || issue.title.contains(": -")) {
            let short_req: String = local_title.chars().take(120).collect();
            issue.title = if issue.title.trim() == "-" {
                format!("Deferred findings: {short_req}")
            } else {
                issue.title.replace(": -", &format!(": {short_req}"))
            };
        }
        if let Ok(kept) = w.cloud_outputs(&wf.workflow_id) {
            let user_notes: Vec<&str> = kept
                .iter()
                .rev()
                .filter(|s| s.role == "user" && s.run_id == ctx.run_id && !s.text.trim().is_empty())
                .map(|s| s.text.as_str())
                .collect();
            if !user_notes.is_empty() {
                issue.body.push_str("\n\n### Local notes / suggested fix\n");
                for note in user_notes {
                    issue.body.push_str(note);
                    issue.body.push('\n');
                }
            }
        }
        if issue.title.chars().count() > 200 {
            issue.title = issue.title.chars().take(200).collect();
        }
        if issue.body.chars().count() > 4000 {
            issue.body = issue.body.chars().take(4000).collect();
        }
        let issue = issue.scrubbed();
        if !self.allowed(ctx, file_issue::ACTION_KEY, &issue.approval_question()) {
            let denied = serde_json::json!({
                "status": "blocked",
                "summary": "Issue filing was denied.",
                "data": {},
                "files": [],
            });
            let _ = w.keep_cloud_output(
                wf,
                ctx.run_id,
                "tracker",
                &ctx.directive.stage_id,
                ctx.directive.step_seq,
                &denied.to_string(),
            );
            return CallOutcome {
                action_outcome: Some(ActionOutcome::Denied),
                ..CallOutcome::blocked("governance.denied")
            };
        }
        let filing = w.file_deferred_issue(
            &wf.project_id,
            &issue,
            &command_id(ctx.run_id, &issue.title),
            true,
        );
        persist_local_filing(
            &w,
            wf,
            ctx.run_id,
            &ctx.directive.stage_id,
            ctx.directive.step_seq,
            &filing,
        );
        outcome_of(filing)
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
        let r = tamma_brain_client::build_receipt(vec![outcome_of(Filing::Failed {
            reason: "failed",
            message: format!("token /{}/me/secret", "Users"),
        })]);
        assert_eq!(r.notes.as_deref(), Some("file_issue.failed"));
        let r = tamma_brain_client::build_receipt(vec![outcome_of(Filing::Failed {
            reason: "no_permission",
            message: format!("token /{}/me/secret", "Users"),
        })]);
        assert_eq!(r.notes.as_deref(), Some("file_issue.no_permission"));
    }
}
