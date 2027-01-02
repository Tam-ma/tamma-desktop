//! Debugging (`desktop-debug`) and test-first coding (`desktop-coding`) on Tamma AI: the server
//! holds each flow's policy, every stage runs on this computer (see
//! `tamma_workflows::devruns`). This backend turns the runtime's calls into Brain calls. Only
//! closed values, opaque ids, counts and document digests cross: the request, the bug report,
//! the hypotheses, the evidence and the code stay here. The step brief a directive carries is
//! kept in memory by the runtime and never stored.

use std::future::Future;
use std::sync::Arc;

use tamma_brain_client::devruns::{DESKTOP_CODING_WORKFLOW_ID, DESKTOP_DEBUG_WORKFLOW_ID};
use tamma_brain_client::protocol::{
    ActiveRunsRequest, Decision, ErrorCode, ExactCall, NextStepRequest, NextStepResponse,
    RunContext as Wire, RunOrigin, StepReceipt as WireReceipt,
};
use tamma_brain_client::{BrainClientError, BrainService};
use tamma_workflows::devruns::{DevAdvance, DevBackend, DevDecision, Kind, StartSpec, StepReceipt};
use tamma_workflows::requirements::{ActiveRun, RunContext};
use tamma_workflows::{Result, WorkflowError};

use crate::brain_requirements::{active, cancel_answer, remote_error, wait};

/// `desktop-debug` or `desktop-coding` through the signed-in seat.
pub(crate) struct BrainDev {
    pub kind: Kind,
    pub service: Arc<BrainService>,
    pub runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for BrainDev {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrainDev")
            .field("kind", &self.kind)
            .finish()
    }
}

impl BrainDev {
    /// Runs one Brain call from the runtime's (synchronous) threads; inside a runtime context
    /// it runs on a scoped thread of its own so it never re-enters that runtime.
    fn block<F>(&self, f: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| {
                let runtime = self.runtime.clone();
                s.spawn(move || runtime.block_on(f))
                    .join()
                    .unwrap_or_else(|p| std::panic::resume_unwind(p))
            })
        } else {
            self.runtime.block_on(f)
        }
    }

    fn wire_context(&self, ctx: &RunContext) -> Result<Wire> {
        let origin = match ctx.origin.as_str() {
            "chat" => RunOrigin::Chat,
            "issue" => RunOrigin::Issue,
            "connector" => RunOrigin::Connector,
            _ => return Err(WorkflowError::invalid("unknown run origin")),
        };
        Ok(Wire {
            device_id: self
                .service
                .device()
                .map_err(remote_error)?
                .device_id()
                .to_owned(),
            thread_id: ctx.thread_id.clone(),
            project_id: ctx.project_id.clone(),
            request_id: ctx.request_id.clone(),
            origin,
        })
    }
}

/// A stage's receipt on the wire. The runtime's receipt already has the cells' shape (closed
/// values, hashes, Desktop's own counts); the Brain client refuses anything outside it.
///
/// Both types are in this build: every field and enum variant of `tamma_workflows`'
/// `StepReceipt` has a field or variant of the same name and type in the Brain client's, except
/// `turn_stopped`, `tests_measured` and the coding receipt's `already_passing`,
/// `head_red_tests_sha256`, `na_refused`, `red_edit_unconfirmed` and `passes_on_reviewed`, which are cleared first (none
/// is serialized when cleared), so the conversion cannot fail. `every_receipt_field_fits_the_cell` fills every field to keep it so.
/// A `false` `tests_passed` goes only when Tamma measured it (ran the test command itself): the
/// agent's word that its tests fail is no result for the cell to count. A `true` goes as it is:
/// with no test command the agent's word is all there is, and the cell requires `true` at green,
/// refactor and verify (as the local policy accepts it).
///
/// An `n/a` Tamma did not accept (`na_refused`) is kept locally as a failed item; it goes as
/// `n/a` with no evidence, which the cell reads as an evidence gap: a refusal, never a measured
/// failure. An item that really failed (a build Tamma ran included) goes as `failed`.
#[cfg(test)]
pub(crate) fn wire_receipt(r: &StepReceipt) -> WireReceipt {
    let store = tamma_brain_client::BrainStore::open_in_memory().expect("in-memory brain store");
    wire_receipt_for_run(r, "local", &store).expect("in-memory finding mapping")
}

pub(crate) fn wire_receipt_for_run(
    r: &StepReceipt,
    run_id: &str,
    store: &tamma_brain_client::BrainStore,
) -> Result<WireReceipt> {
    // Whether the turn was stopped is the local policy's business, not the cell's; the names of
    // the new tests that already pass are the project's, and stay on this computer.
    let mut r = StepReceipt {
        turn_stopped: false,
        tests_measured: false,
        tests_passed: r.tests_passed.filter(|passed| *passed || r.tests_measured),
        coding: r.coding.clone().map(|mut c| {
            let refused = c.na_refused.take().unwrap_or_default();
            for x in c.checks.iter_mut().flatten() {
                if refused.contains(&x.id) {
                    x.status = "n/a".into();
                    x.evidence = String::new();
                }
            }
            // Normalize any legacy persisted `fail_reason: "other"` into the contract-accepted
            // `"test_error"` so already-saved pending receipts can be delivered once without
            // re-running the turn or double-counting.
            if c.fail_reason.as_deref() == Some("other") {
                c.fail_reason = Some("test_error".into());
            }
            tamma_workflows::devruns::receipt::CodingReceipt {
                already_passing: None,
                head_red_tests_sha256: None,
                // The local policy's fact; Tamma AI gets the step's own hash as it is.
                red_edit_unconfirmed: None,
                // The names of the project's tests stay on this computer.
                passes_on_reviewed: None,
                ..c
            }
        }),
        ..r.clone()
    };
    // Tracker URL never leaves this computer; only number, reused, and doc_location cross.
    if let Some(filed) = r.filed_issue.as_mut() {
        filed.url = None;
    }
    // Map model-written finding ids to opaque per-run wire ids (`f-<8 hex>-<n>`) and normalize
    // severity/category to closed allowlists before sending to the server. Fail closed on
    // storage failure rather than substituting unstable positional fallback ids.
    if let Some(issues) = r.review_issues.as_mut() {
        for issue in issues.iter_mut() {
            let norm_sev = tamma_brain_client::protocol::normalize_review_severity(&issue.severity);
            let norm_cat = tamma_brain_client::protocol::normalize_review_category(&issue.category);
            let wire_id = store
                .map_finding_id(run_id, &issue.id, norm_sev, norm_cat)
                .map_err(remote_error)?;
            issue.id = wire_id;
            issue.severity = norm_sev.to_owned();
            issue.category = norm_cat.to_owned();
            issue.assessment = None;
        }
    }
    Ok(serde_json::to_value(&r)
        .and_then(serde_json::from_value)
        .expect("the runtime's StepReceipt has the Brain client's StepReceipt shape"))
}

/// Parses Engine 12 `tracker_action` (`action: "file_issue"`) parameters for devrun steps.
fn parse_devrun_tracker_file_issue(
    params: Option<&serde_json::Value>,
) -> std::result::Result<tamma_workflows::deferred_issue::DeferredIssue, &'static str> {
    let Some(map) = params.and_then(serde_json::Value::as_object) else {
        return Err("file_issue.invalid_call");
    };
    if map.keys().any(|k| {
        !matches!(
            k.as_str(),
            "title" | "body" | "labels" | "kind" | "when" | "finding_ids"
        )
    }) {
        return Err("file_issue.invalid_call");
    }
    let Some(title) = map.get("title").and_then(serde_json::Value::as_str) else {
        return Err("file_issue.invalid_call");
    };
    let Some(body) = map.get("body").and_then(serde_json::Value::as_str) else {
        return Err("file_issue.invalid_call");
    };
    let trimmed_title = title.trim();
    let trimmed_body = body.trim();
    if trimmed_title.is_empty()
        || trimmed_title.chars().count() > 200
        || trimmed_body.is_empty()
        || trimmed_body.chars().count() > 4_000
    {
        return Err("file_issue.invalid_call");
    }
    let labels = match map.get("labels") {
        None => Vec::new(),
        Some(serde_json::Value::Array(arr)) => {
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
    let kind = map
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if labels.iter().any(|l| l == "known-issue") {
                "known-issue".into()
            } else {
                "tech-debt".into()
            }
        });
    let when = map
        .get("when")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("fix_next")
        .to_owned();
    let finding_ids = map
        .get("finding_ids")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let issue = tamma_workflows::deferred_issue::DeferredIssue {
        kind,
        title: title.to_owned(),
        body: body.to_owned(),
        labels,
        when,
        finding_ids,
    }
    .scrubbed();
    if issue.title.trim().is_empty() || issue.body.trim().is_empty() {
        return Err("file_issue.invalid_call");
    }
    Ok(issue)
}

/// The server's decision in the runtime's terms. A directive's brief goes to the runtime,
/// which keeps it in memory only.
pub(crate) fn decision(kind: Kind, d: Decision) -> DevDecision {
    match d {
        // The stages the step reads are checked here; their results are read on this computer
        // when the step runs (an editing step stops without them).
        Decision::Execute(step)
            if tamma_workflows::cloud_inputs::validate_reads_stages(
                &step.stage_id,
                &step.reads_stages,
            )
            .is_err() =>
        {
            DevDecision::Halt {
                code: "inputs.invalid_reads_stages".into(),
                message: "Tamma AI named stages this step cannot read.".into(),
            }
        }
        Decision::Execute(step) => {
            let is_review_vote = step.is_review_vote();
            let verify_checks = step.exact_calls.iter().find_map(|c| match c {
                ExactCall::VerifyGate {
                    required_checks, ..
                } => Some(required_checks.clone()),
                _ => None,
            });
            let mut git_action: Option<String> = None;
            let mut file_issue: Option<tamma_workflows::deferred_issue::DeferredIssue> = None;
            let mut has_provider_turn = false;
            let mut provider_turn_allows_write = true;
            for call in &step.exact_calls {
                match call {
                    ExactCall::ProviderTurn {
                        role,
                        allowed_tools,
                        ..
                    } => {
                        has_provider_turn = true;
                        match crate::brain_exec::TurnPermissions::for_call(*role, allowed_tools) {
                            Ok(perms) => {
                                provider_turn_allows_write &= perms.write;
                            }
                            Err(err) => {
                                return DevDecision::Halt {
                                    code: err.receipt_reason().to_owned(),
                                    message: err.to_string(),
                                };
                            }
                        }
                    }
                    ExactCall::GitAction { action_key, .. } => {
                        if matches!(action_key.as_str(), "commit" | "commit_work_in_progress") {
                            git_action = Some(action_key.clone());
                        } else {
                            return DevDecision::Halt {
                                code: "git_action.unsupported".into(),
                                message: format!(
                                    "Unsupported git_action `{action_key}` in debug or coding run."
                                ),
                            };
                        }
                    }
                    ExactCall::FileIssue(f) => {
                        file_issue = Some(crate::brain_exec::deferred_issue(f));
                    }
                    ExactCall::TrackerAction { action, params } => {
                        if action.trim() == "file_issue" {
                            match parse_devrun_tracker_file_issue(params.as_ref()) {
                                Ok(issue) => file_issue = Some(issue),
                                Err(code) => {
                                    return DevDecision::Halt {
                                        code: code.to_owned(),
                                        message: "Invalid tracker_action file_issue parameters."
                                            .into(),
                                    };
                                }
                            }
                        } else {
                            return DevDecision::Halt {
                                code: "tracker_action.unsupported".into(),
                                message: format!(
                                    "Unsupported tracker_action `{action}` in debug or coding run."
                                ),
                            };
                        }
                    }
                    _ => {}
                }
            }
            let is_file_issue = file_issue.is_some();
            // A stage of these flows' own has its own reply format and receipt. Any other stage
            // runs as a general step, and so does one that edits here while the server's step
            // only reads.
            let own_stage = kind.knows_stage(&step.stage_id)
                && (!has_provider_turn
                    || provider_turn_allows_write
                    || !tamma_workflows::devruns::stages::edits(kind, &step.stage_id));
            if !own_stage {
                tracing::info!(
                    stage = %step.stage_id,
                    flow = %step.workflow_version,
                    "a debug or coding step outside the known stages runs as a general step"
                );
            }
            let read_only = is_review_vote
                || verify_checks.is_some()
                || is_file_issue
                || (has_provider_turn && !provider_turn_allows_write);
            DevDecision::Execute {
                stage_id: step.stage_id.clone(),
                step_seq: step.step_seq,
                brief: step.compiled_brief.clone(),
                round: 0,
                brain_role: Some(step.role.as_str().to_owned()),
                // The `file_issue` step's exact call (either `file_issue` or `tracker_action`
                // `file_issue`): what to file, kept in memory like the brief.
                file_issue,
                reads_stages: step.reads_stages.clone(),
                step_meta: (!own_stage).then(|| tamma_workflows::devruns::StepMeta {
                    role: Some(step.role.canonical().as_str().to_owned()),
                    prompt_role: None,
                    prompt_action: None,
                    reads_stages: step.reads_stages.clone(),
                    is_review: is_review_vote,
                    read_only,
                    reuse_session: !is_review_vote && verify_checks.is_none() && !is_file_issue,
                    verify_checks,
                    git_action,
                    is_file_issue,
                }),
            }
        }
        Decision::AwaitHuman(a) => DevDecision::Await(wait(&a)),
        Decision::Complete(s) => DevDecision::Complete {
            body: serde_json::to_value(&s).unwrap_or_default(),
        },
        Decision::NotDelivered(body) => {
            let reason = body.as_ref().and_then(|b| b.reason_code.as_deref());
            match reason {
                Some(code) => DevDecision::Halt {
                    code: code.to_owned(),
                    message: tamma_brain_client::driver::format_escalation_message(code, ""),
                },
                None => DevDecision::Complete {
                    body: serde_json::json!({"outcome": "not_delivered"}),
                },
            }
        }
        Decision::Escalate(e) => DevDecision::Escalate {
            stage_id: e.stage_id,
            reason_code: e.reason_code,
            message: e.message,
        },
        Decision::Halt(h) => DevDecision::Halt {
            code: h.code.as_str().to_owned(),
            message: h.message,
        },
        Decision::SpawnSubWorkflows(_) => DevDecision::Halt {
            code: "unsupported_decision".into(),
            message: "Tamma AI asked for sub-workflows in a debug or coding run.".into(),
        },
    }
}

/// Appends a local legend (`f-<8 hex>-<n> = <reviewer's local id>`) to any server brief that
/// mentions opaque wire finding ids belonging to `run_id` so repair/review turns know which
/// local finding is meant without ever disclosing another run's findings.
fn append_local_finding_legend(
    brief: &mut String,
    run_id: &str,
    store: &tamma_brain_client::BrainStore,
) {
    let mut seen = Vec::new();
    let mut rest = brief.as_str();
    while let Some(pos) = rest.find("f-") {
        let candidate_slice = &rest[pos..];
        let end = candidate_slice
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(candidate_slice.len());
        let token = &candidate_slice[..end];
        if tamma_brain_client::protocol::is_opaque_finding_id(token)
            && !seen.iter().any(|s: &String| s == token)
        {
            seen.push(token.to_owned());
        }
        rest = &candidate_slice[end.max(2)..];
    }
    let mut legend = Vec::new();
    for wire_id in seen {
        if let Ok(Some(found)) = store.lookup_finding_by_wire_id(run_id, &wire_id) {
            legend.push(format!("- {wire_id} = {}", found.model_id));
        }
    }
    if !legend.is_empty() {
        brief.push_str("\n\nLocal finding IDs (wire id = reviewer finding id):\n");
        brief.push_str(&legend.join("\n"));
    }
}

fn advance(
    kind: Kind,
    r: NextStepResponse,
    run_id: Option<&str>,
    store: &tamma_brain_client::BrainStore,
) -> DevAdvance {
    let mut dec = decision(kind, r.decision);
    if let (Some(rid), DevDecision::Execute { ref mut brief, .. }) = (run_id, &mut dec) {
        append_local_finding_legend(brief, rid, store);
    }
    DevAdvance {
        token: r.run_token,
        decision: dec,
        remote_run_id: None,
        stale: false,
    }
}

/// A step or answer Tamma AI refuses for good. The response to an earlier delivery was lost
/// (the server moved on: `stale_step`, `replay_detected`), or the run token no longer works.
/// The protocol cannot fetch the current directive again, so resending would fail forever:
/// the run halts and the person sees why.
fn refused(token: &str, e: BrainClientError) -> Result<DevAdvance> {
    if e.is_update_required() {
        return Err(remote_error(e));
    }
    let (code, message) = match e.code() {
        Some(ErrorCode::UnknownInstance) => (
            "unknown_instance",
            "The remote run expired past retention; restarting from local state.",
        ),
        Some(ErrorCode::StaleStep | ErrorCode::ReplayDetected) => (
            "step_lost",
            "Tamma AI moved past this step and its answer was lost. Start the run again.",
        ),
        Some(ErrorCode::InvalidRunToken | ErrorCode::RunTokenExpired) => (
            "run_token_rejected",
            "Tamma AI no longer accepts this run. Start the run again.",
        ),
        _ => return Err(remote_error(e)),
    };
    Ok(DevAdvance {
        token: token.to_owned(),
        decision: DevDecision::Halt {
            code: code.into(),
            message: message.into(),
        },
        remote_run_id: None,
        stale: false,
    })
}

/// A cancel Tamma AI did not take. A run that already finished there has nothing left to end.
/// A gateway that cannot cancel a child yet answers `not_a_root`: the child is left to expire
/// there, as before, and the cancel counts as done (no retry, nothing shown to the person).
fn cancel_refused(token: &str, e: BrainClientError) -> Result<DevAdvance> {
    if e.is_update_required() {
        return Err(remote_error(e));
    }
    let (code, message) = match e.code() {
        Some(ErrorCode::InstanceFinished) => {
            ("cancelled", "The run had already finished on Tamma AI.")
        }
        // Pruned past retention: nothing is left to end there, and how it ended is unknown. A
        // run that still waits here restarts from what is stored here, as on any other call
        // (`devruns.resume`); for a run cancelled here it is the same as an end.
        Some(ErrorCode::UnknownInstance) => {
            ("unknown_instance", "Tamma AI no longer holds this run.")
        }
        Some(ErrorCode::NotARoot) => {
            tracing::info!("Tamma AI cannot cancel a child run yet; it expires there");
            ("cancelled", "Tamma AI ends this run when it expires.")
        }
        _ => return Err(remote_error(e)),
    };
    Ok(DevAdvance {
        token: token.to_owned(),
        decision: DevDecision::Halt {
            code: code.into(),
            message: message.into(),
        },
        remote_run_id: None,
        stale: false,
    })
}

impl DevBackend for BrainDev {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn workflow_id(&self) -> &'static str {
        match self.kind {
            Kind::Debug => DESKTOP_DEBUG_WORKFLOW_ID,
            Kind::Coding => DESKTOP_CODING_WORKFLOW_ID,
        }
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn available(&self) -> bool {
        self.service.devruns_available()
    }

    fn start(
        &self,
        run_id: &str,
        ctx: &RunContext,
        spec: &StartSpec,
        _: i64,
    ) -> Result<DevAdvance> {
        let ctx = self.wire_context(ctx)?;
        let started = self
            .block(
                self.service
                    .devrun_start(self.workflow_id(), ctx, &spec.labels, run_id),
            )
            .map_err(remote_error)?;
        Ok(DevAdvance {
            token: started.run_token,
            decision: decision(self.kind, Decision::Execute(started.directive)),
            remote_run_id: Some(started.run_id),
            stale: false,
        })
    }

    fn next_step(
        &self,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        now: i64,
    ) -> Result<DevAdvance> {
        self.next_step_for_run("devrun", token, step_seq, stage_id, receipt, now)
    }

    fn next_step_for_run(
        &self,
        run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        _: i64,
    ) -> Result<DevAdvance> {
        let req = NextStepRequest {
            run_token: token.to_owned(),
            step_seq,
            stage_id: stage_id.to_owned(),
            receipt: wire_receipt_for_run(receipt, run_id, self.service.store())?,
        };
        match self.block(self.service.devrun_next_step(&req)) {
            Ok(r) => Ok(advance(self.kind, r, Some(run_id), self.service.store())),
            Err(e) => refused(token, e),
        }
    }

    fn respond(
        &self,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: Option<&str>,
        now: i64,
    ) -> Result<DevAdvance> {
        self.respond_for_run("devrun", token, wait_id, choice, answer, answered_by, now)
    }

    fn respond_for_run(
        &self,
        run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: Option<&str>,
        _: i64,
    ) -> Result<DevAdvance> {
        let by = crate::brain_requirements::wire_answered_by(answered_by);
        match self.block(
            self.service
                .devrun_respond(token, wait_id, choice, answer, by),
        ) {
            Ok(r) => Ok(advance(self.kind, r, Some(run_id), self.service.store())),
            Err(e) => answer_refused(token, answered_by, e),
        }
    }

    fn cancel(&self, token: &str) -> Result<DevAdvance> {
        match self.block(self.service.devrun_cancel(token)) {
            // The run's end: `halt` for this cancel, or how it had already ended (a repeat
            // cancel, or a run that finished first). Either way nothing is left to end there.
            // Any other answer is an error: the token stays for the next resume.
            Ok(mut r) => {
                r.decision = cancel_answer(r.decision)?;
                Ok(advance(self.kind, r, None, self.service.store()))
            }
            Err(e) => cancel_refused(token, e),
        }
    }

    fn active(&self, thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        let req = ActiveRunsRequest {
            device_id: Some(
                self.service
                    .device()
                    .map_err(remote_error)?
                    .device_id()
                    .to_owned(),
            ),
            thread_id: thread_id.map(str::to_owned),
            project_id: None,
        };
        match self.block(self.service.devrun_active(&req)) {
            Ok(r) => Ok(Some(
                r.runs
                    .iter()
                    .filter(|r| r.workflow_id == self.workflow_id())
                    .map(active)
                    .collect(),
            )),
            Err(
                BrainClientError::NotSignedIn
                | BrainClientError::TammaAiDisabled
                | BrainClientError::ConsentRequired
                | BrainClientError::DeviceNotRegistered,
            ) => Ok(None),
            Err(e) => Err(remote_error(e)),
        }
    }
}

/// Tamma AI refused an answer. One it never takes from the Orchestrator is the person's.
fn answer_refused(
    token: &str,
    answered_by: Option<&str>,
    e: BrainClientError,
) -> Result<DevAdvance> {
    if answered_by == Some("orchestrator") && matches!(e, BrainClientError::Api { status: 400, .. })
    {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            tamma_workflows::devruns::ANSWER_IS_THE_PERSONS,
            "Only you can answer this question.",
        ));
    }
    refused(token, e)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use tamma_workflows::devruns::receipt::{
        CodingCheck, CodingReceipt, DebugReceipt, DocKind, DocSummary, HypothesisRef, Status,
    };

    fn api(code: ErrorCode) -> BrainClientError {
        BrainClientError::Api {
            status: 409,
            code: Some(code),
            message: "/home/dev/shop".into(),
            retry_after_ms: None,
        }
    }

    #[test]
    fn a_refused_automatic_answer_is_the_persons_and_a_lost_one_is_not() {
        let kept = tamma_workflows::devruns::ANSWER_IS_THE_PERSONS;
        let refusal = |status: u16| BrainClientError::Api {
            status,
            code: Some(ErrorCode::BadRequest),
            message: "no".into(),
            retry_after_ms: None,
        };
        for (by, status, persons) in [
            ("orchestrator", 400, true),
            ("orchestrator", 503, false),
            ("person", 400, false),
        ] {
            let e = answer_refused("t", Some(by), refusal(status)).unwrap_err();
            assert_eq!(e.stable_code() == Some(kept), persons, "{by} {status}");
        }
    }

    /// An `n/a` Tamma did not accept goes to the cell as `n/a` with no evidence (an evidence gap
    /// there, a refusal), never as `failed`; a build Tamma ran that failed still goes as
    /// `failed`, and Tamma's measured `tests_passed` goes as it is.
    #[test]
    fn a_refused_na_goes_as_an_evidence_gap_and_a_real_failure_as_failed() {
        // Hex digits only: a digest reference is `sha256:<64 hex>`.
        let digest = |c: char| format!("sha256:{}", c.to_string().repeat(64));
        let mut r = StepReceipt::with_status(Status::Succeeded);
        r.tests_measured = true;
        r.tests_passed = Some(true);
        r.coding = Some(CodingReceipt {
            checks: Some(vec![
                CodingCheck {
                    id: "build".into(),
                    status: "failed".into(),
                    evidence: digest('b'),
                },
                CodingCheck {
                    id: "data".into(),
                    status: "failed".into(),
                    evidence: digest('d'),
                },
                CodingCheck {
                    id: "logs".into(),
                    status: "done".into(),
                    evidence: digest('e'),
                },
            ]),
            na_refused: Some(vec!["data".into()]),
            ..CodingReceipt::default()
        });
        let wire = wire_receipt(&r);
        let v = serde_json::to_value(&wire).unwrap();
        let check = |id: &str| {
            v["coding"]["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .cloned()
                .unwrap()
        };
        assert_eq!(
            check("data"),
            json!({"id": "data", "status": "n/a", "evidence": ""})
        );
        assert_eq!(check("build")["status"], "failed");
        assert_eq!(check("build")["evidence"], digest('b'));
        assert_eq!(check("logs")["status"], "done");
        assert_eq!(wire.tests_passed, Some(true));
        assert!(wire.coding.as_ref().unwrap().is_closed());
        assert!(!v.to_string().contains("na_refused"));
        // The local receipt keeps the item as Tamma recorded it.
        let local = r.coding.as_ref().unwrap().checks.as_ref().unwrap();
        assert_eq!(local[1].status, "failed");
    }

    #[test]
    fn a_step_tamma_ai_moved_past_halts_the_run_instead_of_resending_forever() {
        for (code, halt) in [
            (ErrorCode::StaleStep, "step_lost"),
            (ErrorCode::ReplayDetected, "step_lost"),
            (ErrorCode::InvalidRunToken, "run_token_rejected"),
            (ErrorCode::RunTokenExpired, "run_token_rejected"),
        ] {
            let a = refused("tok", api(code)).unwrap();
            assert_eq!(a.token, "tok");
            assert!(!a.stale);
            match a.decision {
                DevDecision::Halt { code, message } => {
                    assert_eq!(code, halt);
                    assert!(!message.contains("/home/"));
                }
                d => panic!("not a halt: {d:?}"),
            }
        }
        // Anything else is a call that failed this time: the runtime sends it again.
        for code in [
            ErrorCode::Unavailable,
            ErrorCode::RateLimited,
            ErrorCode::Conflict,
        ] {
            assert!(refused("tok", api(code)).is_err());
        }
        assert!(refused("tok", BrainClientError::Transport("down".into())).is_err());
        // Refused in the middle of a run: "update" only when the app version is the reason.
        let refusal = |status, code| {
            refused(
                "tok",
                BrainClientError::Api {
                    status,
                    code: Some(code),
                    message: "raw server detail".into(),
                    retry_after_ms: None,
                },
            )
        };
        for code in [
            ErrorCode::ProtocolUpdateRequired,
            ErrorCode::WorkflowVersionRetired,
            ErrorCode::UnknownInstance,
            ErrorCode::InvalidRunToken,
        ] {
            let e = refusal(426, code).unwrap_err();
            assert!(tamma_workflows::inputs::is_update_required_code(
                e.stable_code()
            ));
        }
        let e422 = refusal(422, ErrorCode::ClientUpdateRequired).unwrap_err();
        assert!(tamma_workflows::inputs::is_update_required_code(
            e422.stable_code()
        ));
        let halt = refusal(401, ErrorCode::InvalidRunToken).unwrap().decision;
        assert!(
            matches!(&halt, DevDecision::Halt { code, message }
                if code == "run_token_rejected" && message.ends_with("Start the run again.")),
            "{halt:?}"
        );
    }

    #[test]
    fn the_runtimes_receipts_fit_the_cells_shape() {
        let mut r = StepReceipt::with_status(Status::Succeeded);
        r.documents
            .push(DocSummary::of(DocKind::TestReport, "2 failed"));
        r.tests_passed = Some(false);
        r.debug = Some(DebugReceipt {
            hypotheses: Some(vec![HypothesisRef {
                id: "h1".into(),
                rank: 1,
            }]),
            evidence: Some("enough".into()),
            ..DebugReceipt::default()
        });
        r.coding = Some(CodingReceipt {
            tests_written: Some(2),
            tests_failed: Some(2),
            checks: Some(vec![CodingCheck {
                id: "acceptance".into(),
                status: "done".into(),
                evidence: format!("sha256:{}", "a".repeat(64)),
            }]),
            ..CodingReceipt::default()
        });
        let wire = wire_receipt(&r);
        assert!(wire.debug.as_ref().unwrap().is_closed());
        assert!(wire.coding.as_ref().unwrap().is_closed());
        let v = serde_json::to_value(&wire).unwrap();
        assert_eq!(v["documents"][0]["kind"], "test_report");
        assert!(v["documents"][0].get("summary").is_none());
        assert_eq!(v["coding"]["tests_failed"], 2);
        // The agent's word that its tests fail is no result: only Tamma's own run goes.
        assert_eq!(wire.tests_passed, None);
        r.tests_measured = true;
        assert_eq!(wire_receipt(&r).tests_passed, Some(false));
    }

    /// A green that passes with no test command: Tamma ran nothing, so it goes on the agent's
    /// word, as the local policy takes it. The cell requires `tests_passed: true` at green,
    /// refactor and verify, so it must go, or such a run could never pass green on Tamma AI.
    #[test]
    fn a_green_pass_with_no_test_command_goes_as_passed() {
        let mut r = StepReceipt::with_status(Status::Succeeded);
        r.tests_passed = Some(true);
        r.tests_measured = false;
        r.coding = Some(CodingReceipt {
            red_tests_sha256: Some("b".repeat(64)),
            ..CodingReceipt::default()
        });
        let wire = wire_receipt(&r);
        assert_eq!(wire.tests_passed, Some(true));
        assert!(wire.coding.as_ref().unwrap().is_closed());
        let json = serde_json::to_value(&wire).unwrap().to_string();
        assert!(!json.contains("tests_measured"), "{json}");
    }

    /// `wire_receipt`'s invariant: every field and every enum variant converts. The struct
    /// literals name every field (no `..Default`), so a field added to the runtime's receipt
    /// stops this test compiling until it is filled here too.
    #[test]
    fn every_receipt_field_fits_the_cell() {
        use tamma_workflows::devruns::receipt::{
            ActionOutcome, DebugCheck, ExperimentResult, WireQuestion,
        };
        let debug = DebugReceipt {
            verdict: Some("ready".into()),
            environment: Some("local".into()),
            questions: Some(vec![WireQuestion {
                id: Some("q1".into()),
                text: "q-ab12".into(),
                options: vec!["option 1".into()],
            }]),
            reproduced: Some(true),
            hypotheses: Some(vec![HypothesisRef {
                id: "h1".into(),
                rank: 1,
            }]),
            results: Some(vec![ExperimentResult {
                id: "h1".into(),
                result: "confirmed".into(),
                predicted: true,
                variables: 1,
            }]),
            repro_passed: Some(true),
            masking: Some(vec!["catch_all".into()]),
            matches_root_cause: Some(true),
            checks: Some(vec![DebugCheck {
                check: "logs".into(),
                status: "done".into(),
                commands: 2,
            }]),
            evidence: Some("enough".into()),
            instrumentation_added: Some(true),
            instrumentation: Some("removed".into()),
            sections: Some(vec!["cause".into()]),
        };
        let coding = CodingReceipt {
            checks: Some(vec![CodingCheck {
                id: "acceptance".into(),
                status: "done".into(),
                evidence: format!("sha256:{}", "a".repeat(64)),
            }]),
            tests_written: Some(2),
            tests_failed: Some(0),
            fail_reason: Some("none".into()),
            red_tests_sha256: Some("b".repeat(64)),
            head_red_tests_sha256: Some("c".repeat(64)),
            red_change_reason: Some("spec_changed".into()),
            already_passing: Some(vec!["test/sort.test.js > ac3 sorts".into()]),
            tests_total: Some(44),
            change_sha256: Some("d".repeat(64)),
            na_refused: Some(vec!["data".into()]),
            red_edit_unconfirmed: Some(tamma_workflows::devruns::receipt::UnconfirmedRedEdit {
                held_sha256: "e".repeat(64),
                files: vec!["data/rooms.json".into()],
            }),
            passes_on_reviewed: Some(vec!["test/sort.test.js > keeps order".into()]),
        };
        let kinds = [
            DocKind::Plan,
            DocKind::Patch,
            DocKind::Review,
            DocKind::TestReport,
            DocKind::Summary,
            DocKind::Other,
        ];
        let statuses = [
            Status::Succeeded,
            Status::Failed,
            Status::NeedsRevision,
            Status::Blocked,
        ];
        let actions = [
            ActionOutcome::Done,
            ActionOutcome::NeedsApproval,
            ActionOutcome::Denied,
        ];
        for (i, status) in statuses.into_iter().enumerate() {
            let r = StepReceipt {
                status,
                documents: kinds.iter().map(|k| DocSummary::of(*k, "text")).collect(),
                tests_passed: Some(true),
                lint_passed: Some(false),
                review_approved: Some(true),
                action_outcome: Some(actions[i % actions.len()]),
                debug: Some(debug.clone()),
                coding: Some(coding.clone()),
                review_issues: Some(vec![tamma_workflows::devruns::receipt::ReviewIssue {
                    id: "nan-sort".into(),
                    severity: "major".into(),
                    category: "edge_case".into(),
                    assessment: Some(tamma_workflows::devruns::review_loop::Assessment {
                        impact: "broken_feature".into(),
                        probability: "rare".into(),
                        severity: "major".into(),
                        workaround: None,
                        detectable: None,
                        reversible: None,
                        by_design: false,
                        impact_reason: "RISK_REASON_STAYS_HERE".into(),
                        probability_reason: String::new(),
                        severity_reason: String::new(),
                    }),
                }]),
                notes: Some("unsupported".into()),
                filed_issue: Some(tamma_workflows::devruns::receipt::FiledIssue {
                    number: 812,
                    url: Some("https://github.com/acme/app/issues/812".into()),
                    reused: false,
                    doc_location: "none".into(),
                }),
                turn_stopped: i % 2 == 0,
                // A missing program's name and reason stay on this computer.
                missing_tool: Some(tamma_workflows::devruns::receipt::MissingTool {
                    tool: "wrangler".into(),
                    why: "offline".into(),
                }),
                worktree_changed: true,
                ui_changed: true,
                tests_measured: true,
            };
            let wire = wire_receipt(&r);
            assert!(serde_json::to_value(&wire)
                .unwrap()
                .get("missing_tool")
                .is_none());
            // The names of new tests that already pass stay on this computer.
            let wire_json = serde_json::to_value(&wire).unwrap().to_string();
            assert!(!wire_json.contains("already_passing"), "{wire_json}");
            assert!(!wire_json.contains("head_red_tests_sha256"), "{wire_json}");
            assert!(!wire_json.contains("na_refused"));
            assert!(!wire_json.contains("red_edit_unconfirmed"));
            assert!(!wire_json.contains("passes_on_reviewed"), "{wire_json}");
            assert!(!wire_json.contains(&"e".repeat(64)));
            assert!(!wire_json.contains("worktree_changed"), "{wire_json}");
            assert!(!wire_json.contains("ui_changed"), "{wire_json}");
            assert!(!wire_json.contains("tests_measured"), "{wire_json}");
            assert_eq!(wire.tests_passed, Some(true));
            assert!(!wire_json.contains("ac3 sorts"), "{wire_json}");
            // The risk assessment stays on this computer; the progress measures go to the cell.
            assert!(!wire_json.contains("RISK_REASON_STAYS_HERE"), "{wire_json}");
            let wc = wire.coding.as_ref().unwrap();
            assert_eq!(wc.tests_total, coding.tests_total);
            assert_eq!(wc.change_sha256, coding.change_sha256);
            assert_eq!(wire.documents.len(), kinds.len());
            assert_eq!(wire.debug.as_ref().unwrap().sections, debug.sections);
            assert_eq!(
                wire.coding.as_ref().unwrap().red_change_reason,
                coding.red_change_reason
            );
            assert_eq!(
                serde_json::to_value(&r).unwrap()["status"],
                serde_json::to_value(&wire).unwrap()["status"]
            );
            // A `file_issue` step's issue reaches the cell without its tracker URL.
            assert_eq!(wire.filed_issue.as_ref().map(|f| f.number), Some(812));
            assert_eq!(
                wire.filed_issue.as_ref().and_then(|f| f.url.as_deref()),
                None
            );
            assert_eq!(wire.notes.as_deref(), Some("unsupported"));
            // Self-review findings reach the cell with opaque ids and closed severity/category.
            let wire_issues = wire.review_issues.as_ref().unwrap();
            assert_eq!(wire_issues.len(), 1);
            assert!(
                tamma_brain_client::protocol::is_opaque_finding_id(&wire_issues[0].id),
                "{:?}",
                wire_issues[0]
            );
            assert_eq!(wire_issues[0].severity, "major");
            assert_eq!(wire_issues[0].category, "other");
        }
        // Server briefs naming an opaque wire finding id get a local legend back to the
        // reviewer's original finding id.
        let store = tamma_brain_client::BrainStore::open_in_memory().unwrap();
        let wire_id = store
            .map_finding_id("run-legend", "nan-sort", "major", "other")
            .unwrap();
        let mut brief = format!("Open findings: {wire_id} (major, other). Please fix.");
        append_local_finding_legend(&mut brief, "run-legend", &store);
        assert!(
            brief.contains(&format!("- {wire_id} = nan-sort")),
            "expected local finding legend in brief: {brief}"
        );
        // A different run's brief referencing the same wire id must never disclose `run-legend`'s
        // private reviewer finding id.
        let mut other_brief = format!("Open findings: {wire_id} (major, other). Please fix.");
        append_local_finding_legend(&mut other_brief, "other-run", &store);
        assert!(
            !other_brief.contains("nan-sort"),
            "cross-run finding id must not be disclosed: {other_brief}"
        );
    }

    #[test]
    fn decisions_map_to_the_runtime_and_keep_the_brief_for_memory_only() {
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w1", "step_seq": 4, "stage_id": "green", "kind": "escalation",
            "reason_code": "needs_debug", "question": "Q",
            "options": [{"id": "retry", "label": "Retry"}, {"id": "abort", "label": "Abort"}],
            "expires_at_ms": 9}}))
        .unwrap();
        let DevDecision::Await(w) = decision(Kind::Coding, d) else {
            panic!("await")
        };
        assert_eq!(w.reason_code.as_deref(), Some("needs_debug"));
        assert_eq!(w.options.len(), 2);
        let d: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "r", "steps_executed": 9, "receipt_chain_hash": "c", "stage_id": "complete",
            "document": {"kind": "other", "sha256": "a".repeat(64), "byte_len": 3},
            "fix": {"kind": "patch", "sha256": "b".repeat(64), "byte_len": 4}}}))
        .unwrap();
        let DevDecision::Complete { body } = decision(Kind::Debug, d) else {
            panic!("complete")
        };
        assert_eq!(body["fix"]["byte_len"], 4);
    }

    #[test]
    fn a_cancel_of_a_finished_run_or_from_a_gateway_without_child_cancel_counts_as_done() {
        for code in [ErrorCode::InstanceFinished, ErrorCode::NotARoot] {
            let a = cancel_refused("tok", api(code)).unwrap();
            assert_eq!(a.token, "tok");
            let DevDecision::Halt { code, message } = a.decision else {
                panic!("not a halt");
            };
            assert_eq!(code, "cancelled");
            assert!(!message.contains("/home/"));
        }
        // Pruned past retention: an end, but not a cancel the run can be said to have had.
        let a = cancel_refused("tok", api(ErrorCode::UnknownInstance)).unwrap();
        assert!(a.decision.is_terminal());
        let DevDecision::Halt { code, .. } = a.decision else {
            panic!("not a halt");
        };
        assert_eq!(code, "unknown_instance");
        // Anything else did not reach an end: the runtime sends the cancel again on resume.
        for code in [ErrorCode::Unavailable, ErrorCode::Conflict] {
            assert!(cancel_refused("tok", api(code)).is_err());
        }
    }

    #[test]
    fn only_an_end_answers_a_cancel() {
        let ended = [
            json!({"kind": "halt", "body": {"code": "cancelled", "message": "m"}}),
            json!({"kind": "escalate", "body": {"stage_id": "s", "reason_code": "r", "message": "m"}}),
        ];
        for d in ended {
            let d: Decision = serde_json::from_value(d).unwrap();
            assert!(cancel_answer(d).is_ok());
        }
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w1", "step_seq": 4, "stage_id": "green", "kind": "escalation",
            "question": "Q", "options": [], "expires_at_ms": 9}}))
        .unwrap();
        let e = cancel_answer(d).unwrap_err();
        assert_eq!(e.stable_code(), Some("TAMMA_AI.CANCEL.NOT_ENDED"));
    }

    /// How the test executor ends the `desktop-coding` child it is handed, through Desktop's
    /// own backend.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum End {
        /// The cleanup cancels the child, and a resume sends the same cancel again.
        Cancel,
        /// The child completed before its cancel arrived.
        Finished,
        /// A gateway that cannot cancel a child yet.
        OldGateway,
    }

    struct Exec {
        service: std::sync::OnceLock<Arc<BrainService>>,
        mock: Arc<tamma_brain_client::mock::MockBrain>,
        end: End,
        seen: std::sync::Mutex<Vec<String>>,
    }

    fn named(d: &DevDecision) -> String {
        match d {
            DevDecision::Halt { code, .. } => format!("halt:{code}"),
            DevDecision::Complete { .. } => "complete".into(),
            other => format!("{other:?}"),
        }
    }

    impl tamma_brain_client::ExactCallExecutor for Exec {
        fn execute(
            &self,
            _: &tamma_brain_client::StepContext<'_>,
            _: &tamma_brain_client::protocol::ExactCall,
        ) -> tamma_brain_client::CallOutcome {
            tamma_brain_client::CallOutcome::default()
        }

        fn takes_child(&self, workflow_id: &str) -> bool {
            workflow_id == DESKTOP_CODING_WORKFLOW_ID
        }

        fn run_child(
            &self,
            _parent: &str,
            child: tamma_brain_client::protocol::SubWorkflowSpawn,
            _cancel: &tokio_util::sync::CancellationToken,
        ) -> tamma_brain_client::BrainResult<tamma_brain_client::ChildRun> {
            use tamma_brain_client::protocol::ChildOutcome;
            let service = self.service.get().unwrap().clone();
            let backend = BrainDev {
                kind: Kind::Coding,
                service: service.clone(),
                runtime: tokio::runtime::Handle::current(),
            };
            assert!(
                backend.active(None).unwrap().unwrap().is_empty(),
                "children are absent from the active roots"
            );
            let mut seen = self.seen.lock().unwrap();
            let mut token = child.child_run_token.clone();
            if self.end == End::Finished {
                let receipt = complete_report(&child.directive.stage_id);
                let done = backend
                    .next_step(
                        &token,
                        child.directive.step_seq,
                        &child.directive.stage_id,
                        &receipt,
                        0,
                    )
                    .unwrap();
                seen.push(named(&done.decision));
                token = done.token;
            }
            if self.end == End::OldGateway {
                self.mock
                    .inject("/v1/workflows/cancel", 409, ErrorCode::NotARoot);
            }
            let first = backend.cancel(&token).unwrap();
            seen.push(named(&first.decision));
            if self.end == End::Cancel {
                // A resume sends the cancel again before the first answer was recorded.
                let again = backend.cancel(&token).unwrap();
                seen.push(named(&again.decision));
            }
            let outcome = if self.end == End::Finished {
                ChildOutcome::Completed
            } else {
                ChildOutcome::Halted
            };
            Ok(tamma_brain_client::ChildRun {
                outcome,
                completion_proof: first.token,
                cancelled: matches!(first.decision, DevDecision::Halt { ref code, .. } if code == "cancelled"),
            })
        }
    }

    /// The complete report of a coding step, as the shared file has it.
    fn complete_report(stage: &str) -> StepReceipt {
        let step = tamma_brain_client::server_steps::server_step("desktop-coding", stage).unwrap();
        serde_json::from_value(step.report.clone()).unwrap()
    }

    async fn connected(end: End) -> (tempfile::TempDir, Arc<Exec>, Arc<BrainService>) {
        use tamma_brain_client::{BrainConfig, ConfigureParams, RegisterParams, RetryPolicy};
        const SEAT: &str = "h.e30.s";
        let mock = Arc::new(
            tamma_brain_client::mock::MockBrain::start(SEAT, "SENTINEL-child-cancel")
                .await
                .unwrap(),
        );
        mock.set_dev_policy(Arc::new(ChildPolicy));
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Exec {
            service: std::sync::OnceLock::new(),
            mock: mock.clone(),
            end,
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let mut cfg = BrainConfig::new(dir.path().join("brain"));
        cfg.retry = RetryPolicy {
            attempts: 2,
            base: std::time::Duration::from_millis(5),
            max: std::time::Duration::from_millis(10),
        };
        let svc = Arc::new(BrainService::open(cfg, exec.clone()).unwrap());
        svc.configure(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: Some(mock.url()),
            engine: None,
        })
        .unwrap();
        svc.accept_workflow_consent().unwrap();
        svc.set_session(serde_json::from_value(json!({"seat_jwt": SEAT})).unwrap())
            .await
            .unwrap();
        svc.register_device(RegisterParams { label: None })
            .await
            .unwrap();
        let _ = exec.service.set(svc.clone());
        (dir, exec, svc)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_lists_only_this_workflow_and_thread() {
        let (_dir, _exec, service) = connected(End::Cancel).await;
        let coding = BrainDev {
            kind: Kind::Coding,
            service: service.clone(),
            runtime: tokio::runtime::Handle::current(),
        };
        let debug = BrainDev {
            kind: Kind::Debug,
            service,
            runtime: coding.runtime.clone(),
        };
        let ctx = RunContext {
            device_id: String::new(),
            thread_id: "thread-a".into(),
            project_id: Some("project-a".into()),
            request_id: None,
            origin: "chat".into(),
        };
        let run = coding
            .start("coding-project", &ctx, &StartSpec::default(), 0)
            .unwrap();
        // The server's policy keeps its own answers about missing programs: none are handed
        // over, and the run's token is left as it is.
        let token = run.token.clone();
        assert_eq!(coding.answered_tools(&token), Default::default());
        let answered = tamma_workflows::devruns::missing_tool::Answered {
            asked: vec!["wrangler".into()],
            skipped: vec!["wrangler".into()],
        };
        assert_eq!(coding.add_answered_tools(&token, &answered).unwrap(), token);
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            coding.block(async { std::panic::panic_any(37_u32) })
        }))
        .unwrap_err();
        assert_eq!(interrupted.downcast_ref::<u32>(), Some(&37));
        let active = coding.active(Some("thread-a")).unwrap().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(Some(&active[0].remote_run_id), run.remote_run_id.as_ref());
        assert_eq!(active[0].waiting_for, "step");
        assert_eq!(active[0].stage_id, "design");
        assert!(debug.active(None).unwrap().unwrap().is_empty());
        assert!(coding
            .active(Some("another-thread"))
            .unwrap()
            .unwrap()
            .is_empty());
    }

    async fn cycle(end: End) -> (Vec<String>, Arc<tamma_brain_client::mock::MockBrain>) {
        let (_dir, exec, svc) = connected(end).await;
        let params = serde_json::from_value(json!({
            "workflow_id": "coding-child.v1",
            "issue": {"title": "Greet the admin", "labels": ["tamma:revision"]},
            "wait": true,
        }))
        .unwrap();
        let _ = svc.run_start(params).await;
        let seen = exec.seen.lock().unwrap().clone();
        (seen, exec.mock.clone())
    }

    /// The design finishes an issue cycle's child; any other run goes on to the red tests, and
    /// asks when an action there was refused.
    #[derive(Debug)]
    struct ChildPolicy;

    impl tamma_brain_client::mock::DevPolicy for ChildPolicy {
        fn start(&self, _: &str, labels: &[String], _: u64) -> (String, serde_json::Value) {
            let child = labels.iter().any(|l| l == "tamma:revision");
            (
                if child { "child" } else { "design" }.into(),
                json!({"kind": "execute", "stage_id": "design", "step_seq": 1, "brief": "Design."}),
            )
        }
        fn next_step(
            &self,
            _: &str,
            state: &str,
            _: u32,
            _: &str,
            receipt: &serde_json::Value,
            now_ms: u64,
        ) -> Option<(String, serde_json::Value)> {
            if state == "design" {
                return Some((
                    "red".into(),
                    json!({"kind": "execute", "stage_id": "red", "step_seq": 2, "brief": "Write the tests."}),
                ));
            }
            if receipt["action_outcome"] == "needs_approval" {
                return Some((
                    "approval".into(),
                    json!({"kind":"await_human","body":{
                    "wait_id":"red-action","step_seq":2,"stage_id":"red","kind":"action_approval","reason_code":"action_denied",
                    "question":"Allow it?","options":[{"id":"approve","label":"Allow"},{"id":"retry","label":"Again"},{"id":"abort","label":"Stop"}],
                    "expires_at_ms":now_ms+60000}}),
                ));
            }
            Some((
                "done".into(),
                json!({"kind": "complete", "body": {"stage_id": "complete", "assumed": false,
                    "coding": {"tests_written": 2, "red_tests_failed": 2}}}),
            ))
        }
        fn respond(
            &self,
            _: &str,
            state: &str,
            wait: &str,
            choice: &str,
            _: Option<&str>,
            _: u64,
        ) -> (String, serde_json::Value) {
            assert_eq!((state, wait), ("approval", "red-action"));
            match choice {
                "approve" => (
                    "green".into(),
                    json!({"kind":"execute","stage_id":"green","step_seq":3,"brief":"Make them pass."}),
                ),
                "abort" => (
                    "stopped".into(),
                    json!({"kind":"halt","body":{"code":"cancelled","message":"The person stopped it."}}),
                ),
                _ => panic!("unoffered approval choice"),
            }
        }
        fn active(&self, _: &str, state: &str) -> serde_json::Value {
            json!({"stage_id": state, "round": 0})
        }
    }

    /// A run whose red step was refused an action.
    fn refused_action(backend: &BrainDev, token: &str) -> DevAdvance {
        let red = backend
            .next_step(token, 1, "design", &complete_report("design"), 0)
            .unwrap();
        let mut receipt = complete_report("red");
        receipt.action_outcome =
            Some(tamma_workflows::devruns::receipt::ActionOutcome::NeedsApproval);
        backend
            .next_step(&red.token, 2, "red", &receipt, 0)
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_coding_cell_reads_the_persons_choice_at_the_same_open_wait() {
        let (_dir, _exec, service) = connected(End::Cancel).await;
        let backend = BrainDev {
            kind: Kind::Coding,
            service,
            runtime: tokio::runtime::Handle::current(),
        };
        for choice in ["approve", "abort"] {
            let ctx = RunContext {
                device_id: String::new(),
                thread_id: format!("thread-{choice}"),
                project_id: Some("billing".into()),
                request_id: None,
                origin: "chat".into(),
            };
            let run = backend
                .start(&format!("run-{choice}"), &ctx, &StartSpec::default(), 0)
                .unwrap();
            let next = refused_action(&backend, &run.token);
            let DevDecision::Await(wait) = next.decision else {
                panic!("expected the question")
            };
            let offered = wait
                .options
                .iter()
                .find(|option| option.id == choice)
                .unwrap();
            let result = backend
                .respond(
                    &next.token,
                    &wait.wait_id,
                    &offered.id,
                    None,
                    Some("person"),
                    0,
                )
                .unwrap();
            let active = backend.active(Some(&ctx.thread_id)).unwrap().unwrap();
            if choice == "approve" {
                assert!(
                    matches!(result.decision, DevDecision::Execute {ref stage_id,..} if stage_id=="green")
                );
                assert_eq!(active[0].stage_id, "green");
            } else {
                assert!(
                    matches!(result.decision, DevDecision::Halt {ref code,..} if code=="cancelled")
                );
                assert!(active.is_empty());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn devrun_respond_sends_auto_for_orchestrator_without_note_and_user_for_person() {
        let (_dir, exec, service) = connected(End::Cancel).await;
        let backend = BrainDev {
            kind: Kind::Coding,
            service,
            runtime: tokio::runtime::Handle::current(),
        };
        for (idx, (local_by, expected_wire)) in [
            (Some("orchestrator"), "auto"),
            (Some("debug_handoff"), "auto"),
            (None, "auto"),
            (Some("person"), "user"),
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = RunContext {
                device_id: String::new(),
                thread_id: format!("thread-by-{idx}"),
                project_id: Some("billing".into()),
                request_id: None,
                origin: "chat".into(),
            };
            let run = backend
                .start(&format!("run-by-{idx}"), &ctx, &StartSpec::default(), 0)
                .unwrap();
            let next = refused_action(&backend, &run.token);
            let DevDecision::Await(wait) = next.decision else {
                panic!("expected the question")
            };
            backend
                .respond(&next.token, &wait.wait_id, "approve", None, local_by, 0)
                .unwrap();
            let (_, body) = exec
                .mock
                .requests()
                .into_iter()
                .rfind(|(p, _)| p == "/v1/workflows/respond")
                .unwrap();
            assert!(body["answer"].is_null(), "{body}");
            // A person who picks what was tried automatically gives a new answer, not a repeat.
            assert_eq!(
                body["client_request_id"]
                    .as_str()
                    .unwrap()
                    .ends_with(":auto"),
                expected_wire == "auto"
            );
            assert_eq!(
                body["answered_by"], expected_wire,
                "local answered_by={local_by:?} must send wire answered_by={expected_wire}: {body}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_orphaned_coding_child_is_cancelled_and_a_repeat_cancel_is_done_too() {
        let (seen, mock) = cycle(End::Cancel).await;
        assert_eq!(seen, ["halt:cancelled", "halt:cancelled"]);
        assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("halted"));
        assert_eq!(mock.count("/v1/workflows/cancel"), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_of_a_child_that_already_finished_is_done() {
        let (seen, mock) = cycle(End::Finished).await;
        assert_eq!(seen, ["complete", "complete"]);
        assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("completed"));
        assert!(mock.fan_in_verified());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn not_a_root_from_the_gateway_leaves_the_child_to_expire_without_a_retry() {
        let (seen, mock) = cycle(End::OldGateway).await;
        // The cancel counts as done: the runtime forgets the token and sends nothing more.
        assert_eq!(seen, ["halt:cancelled"]);
        assert_eq!(mock.count("/v1/workflows/cancel"), 1);
        assert_eq!(mock.dev_runs()[0].3, None);
    }

    /// Every model step of the server's own debug and coding flows lists a `provider_turn`. It
    /// keeps its stage's reply format and receipt; an unknown stage runs as a general step.
    #[test]
    fn a_known_stage_with_a_provider_turn_keeps_its_own_reply_format() {
        use tamma_workflows::devruns::debug;
        let general = |kind: Kind, flow: &str, stage: &str, calls: serde_json::Value| {
            let step: Decision = serde_json::from_value(json!({"kind": "execute", "body": {
                "step_id": "s-1", "step_seq": 1, "stage_id": stage,
                "pack_version": "core@2026.12", "workflow_version": flow,
                "role": "developer", "recommended_tier": "balanced",
                "compiled_brief": "Do the step.", "acceptance_checks": [],
                "exact_calls": calls,
                "max_retries": 2, "directive_hash": "h",
                "expires_at_ms": 9_999_999_999_999u64, "watermark_id": "wm"}}))
            .unwrap();
            match decision(kind, step) {
                DevDecision::Execute { step_meta, .. } => step_meta.is_some(),
                other => panic!("{stage}: {other:?}"),
            }
        };
        let turn = |tools: &[&str]| json!({"type": "provider_turn", "role": "developer", "allowed_tools": tools});
        let read = turn(&["read", "grep", "glob"]);
        for (kind, flow) in [
            (Kind::Coding, "desktop-coding"),
            (Kind::Debug, "desktop-debug"),
        ] {
            let shared = &tamma_brain_client::server_steps::server_steps().flows;
            let steps = &shared.iter().find(|f| f.flow == flow).unwrap().steps;
            let mut own = 0;
            for s in steps {
                let at = format!("{flow} {}", s.stage);
                let calls = serde_json::to_value(&s.calls).unwrap();
                if s.stage == "file_issue" {
                    continue;
                }
                own += 1;
                assert!(!general(kind, flow, &s.stage, calls), "{at}");
                // Without write tools an editing stage never runs here as one that edits.
                assert_eq!(
                    general(kind, flow, &s.stage, json!([read])),
                    tamma_workflows::devruns::stages::edits(kind, &s.stage),
                    "{at}"
                );
            }
            assert!(own >= 7, "{flow}: {own}");
            for stage in ["settle_orchestrator", "polish_copy"] {
                assert!(general(kind, flow, stage, json!([read])), "{flow} {stage}");
            }
        }
        // Another flow's stage is not this one's.
        assert!(general(
            Kind::Coding,
            "desktop-coding@7",
            debug::INTAKE,
            json!([read])
        ));
    }

    #[test]
    fn a_general_step_keeps_its_read_only_and_call_facts() {
        let make_decision = |stage: &str, version: &str, calls: serde_json::Value| -> Decision {
            serde_json::from_value(json!({
                "kind": "execute",
                "body": {
                    "step_id": "s-1",
                    "step_seq": 1,
                    "stage_id": stage,
                    "pack_version": "core@2026.12",
                    "workflow_version": version,
                    "role": "developer",
                    "recommended_tier": "balanced",
                    "compiled_brief": "Do the step.",
                    "acceptance_checks": [],
                    "exact_calls": calls,
                    "max_retries": 2,
                    "directive_hash": "h",
                    "expires_at_ms": 9_999_999_999_999u64,
                    "watermark_id": "wm"
                }
            }))
            .unwrap()
        };

        // 1. ProviderTurn with allowed_tools: ["read"] MUST preserve read_only = true!
        let ro = decision(
            Kind::Coding,
            make_decision(
                "inspect",
                "desktop-coding@1",
                json!([{"type": "provider_turn", "role": "developer", "allowed_tools": ["read"], "max_turns": 3}]),
            ),
        );
        match ro {
            DevDecision::Execute {
                step_meta: Some(meta),
                ..
            } => {
                assert!(
                    meta.read_only,
                    "allowed_tools=[\"read\"] must keep read_only=true"
                );
                assert!(!meta.is_review);
            }
            other => panic!("expected Execute with read_only StepMeta, got {other:?}"),
        }

        // 2. ProviderTurn with allowed_tools: ["read", "edit"] allows edits.
        let rw = decision(
            Kind::Coding,
            make_decision(
                "polish_copy",
                "desktop-coding@1",
                json!([{"type": "provider_turn", "role": "developer", "allowed_tools": ["read", "edit"]}]),
            ),
        );
        match rw {
            DevDecision::Execute {
                step_meta: Some(meta),
                ..
            } => {
                assert!(!meta.read_only, "edit tool must allow worktree edits");
            }
            other => {
                panic!("expected Execute with StepMeta even on an unknown stage, got {other:?}")
            }
        }

        // 3. Invalid tool allowlist halts closed instead of dropping restrictions.
        let bad = decision(
            Kind::Coding,
            make_decision(
                "inspect",
                "desktop-coding@1",
                json!([{"type": "provider_turn", "role": "developer", "allowed_tools": ["not_a_real_tool_key"]}]),
            ),
        );
        assert!(
            matches!(bad, DevDecision::Halt { .. }),
            "invalid allowlist must fail closed: {bad:?}"
        );

        // 4. An unknown stage is a general step without any listed call too.
        let bare = decision(
            Kind::Coding,
            make_decision("polish_copy", "desktop-coding@1", json!([])),
        );
        assert!(
            matches!(
                bare,
                DevDecision::Execute {
                    step_meta: Some(_),
                    ..
                }
            ),
            "an unknown stage runs as a general step: {bare:?}"
        );

        // 5. git_action commit populates step_meta.git_action; unsupported git_action halts closed.
        let commit_step = decision(
            Kind::Coding,
            make_decision(
                "commit_change",
                "desktop-coding@1",
                json!([{"type": "git_action", "action_key": "commit"}]),
            ),
        );
        match commit_step {
            DevDecision::Execute {
                step_meta: Some(meta),
                ..
            } => assert_eq!(meta.git_action.as_deref(), Some("commit")),
            other => panic!("expected git_action commit StepMeta, got {other:?}"),
        }
        let bad_git = decision(
            Kind::Coding,
            make_decision(
                "push_step",
                "desktop-coding@1",
                json!([{"type": "git_action", "action_key": "push"}]),
            ),
        );
        assert!(
            matches!(bad_git, DevDecision::Halt { ref code, .. } if code == "git_action.unsupported"),
            "unsupported git_action in devrun must halt closed: {bad_git:?}"
        );

        // 6. tracker_action file_issue populates file_issue; invalid params or unknown key halts.
        let file_step = decision(
            Kind::Coding,
            make_decision(
                "file_debt",
                "desktop-coding@1",
                json!([{
                    "type": "tracker_action",
                    "action": "file_issue",
                    "params": {
                        "title": "Follow-up cleanup",
                        "body": "Track deferred cleanup item.",
                        "labels": ["tech-debt", "tamma:p2"]
                    }
                }]),
            ),
        );
        match file_step {
            DevDecision::Execute {
                file_issue: Some(issue),
                step_meta: Some(meta),
                ..
            } => {
                assert_eq!(issue.title, "Follow-up cleanup");
                assert_eq!(issue.kind, "tech-debt");
                assert!(
                    meta.is_file_issue,
                    "custom tracker_action file_issue stage must persist is_file_issue=true"
                );
            }
            other => panic!(
                "expected tracker_action file_issue with is_file_issue StepMeta, got {other:?}"
            ),
        }
        let bad_tracker = decision(
            Kind::Coding,
            make_decision(
                "other_tracker",
                "desktop-coding@1",
                json!([{"type": "tracker_action", "action": "tracker.issue.create"}]),
            ),
        );
        assert!(
            matches!(bad_tracker, DevDecision::Halt { ref code, .. } if code == "tracker_action.unsupported"),
            "unsupported tracker_action in devrun must halt closed: {bad_tracker:?}"
        );
    }

    #[test]
    fn every_app_fail_reason_and_legacy_other_passes_wire_validation() {
        // Every fail_reason the app can produce plus legacy persisted `"other"` must normalize
        // to a wire-valid fail_reason accepted by `tamma_brain_client::devruns`.
        for (raw, expected) in [
            ("assertion", "assertion"),
            ("missing_code", "missing_code"),
            ("test_error", "test_error"),
            ("environment", "environment"),
            ("other", "test_error"),
        ] {
            let mut r = StepReceipt::succeeded();
            r.coding = Some(tamma_workflows::devruns::receipt::CodingReceipt {
                fail_reason: Some(raw.into()),
                ..Default::default()
            });
            let wire = wire_receipt(&r);
            let actual = wire
                .coding
                .as_ref()
                .and_then(|c| c.fail_reason.as_deref())
                .unwrap();
            assert_eq!(actual, expected, "raw `{raw}`");
            assert!(
                ["assertion", "missing_code", "test_error", "environment"].contains(&actual),
                "wire fail_reason `{actual}` must be in the allowed wire set"
            );
        }
    }
}
