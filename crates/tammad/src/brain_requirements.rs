//! The requirements stage on Tamma AI (`desktop-requirements`): the server holds the policy,
//! every stage runs on this computer. This backend turns the workflow runtime's requirements
//! calls into Brain calls. Only opaque ids, question fingerprints, choices and the document's
//! digest cross: the request, the answers and the document stay here (see
//! `tamma_workflows::requirements`).

use std::future::Future;
use std::sync::Arc;

use tamma_brain_client::driver::is_wire_id;
use tamma_brain_client::protocol::{
    ActiveRun as WireActiveRun, ActiveRunsRequest, ActiveWait, AnsweredBy, AwaitHumanDirective,
    Decision, DocumentKind, DocumentSummary, ErrorCode, HumanWaitKind, NextStepRequest,
    NextStepResponse, ReceiptStatus as WireStatus, RequirementsReceipt, RequirementsVerdict,
    RunContext as WireContext, RunOrigin, SettledBy, StepReceipt, WaitQuestion, WaitingFor,
    CAPABILITY_REQUIREMENTS_SETTLED_BY,
};
use tamma_brain_client::requirements::DESKTOP_REQUIREMENTS_WORKFLOW_ID;
use tamma_brain_client::{BrainClientError, BrainService};
use tamma_workflows::requirements::{
    stages, ActiveRun, Advance, DocRef, ReceiptStatus, ReqDecision, ReqQuestion, ReqReceipt,
    ReqWait, RequirementsBackend, RunContext, Verdict, WaitChoice, OTHER_RECEIPT_TAKEN,
    SETTLED_BY_REFUSED,
};
use tamma_workflows::{Result, WorkflowError};

/// A Brain failure in the runtime's terms: its stable code and a fixed message. The server's
/// own text never reaches the run, the thread or the logs (it could hold anything, an email
/// included).
pub(crate) fn remote_error(e: BrainClientError) -> WorkflowError {
    let code = e.stable_code().replacen("BRAIN.", "TAMMA_AI.", 1);
    let message = match e {
        BrainClientError::NotSignedIn => "Sign in to Tamma AI to continue.",
        BrainClientError::TammaAiDisabled => "Tamma AI is off. Turn it on to continue.",
        BrainClientError::ConsentRequired => "Accept the Tamma AI notice to continue.",
        BrainClientError::DeviceNotRegistered => {
            "Register this computer with Tamma AI to continue."
        }
        BrainClientError::KeychainUnavailable => {
            "Unlock the keychain: Tamma AI keeps its sign-in and device key there."
        }
        BrainClientError::Api {
            code: Some(ErrorCode::WorkflowNotAvailable),
            ..
        } => tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE,
        ref err if err.is_update_required() => {
            tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE
        }
        _ => "Tamma AI could not take this step. Tamma tries again.",
    };
    WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, &code, message)
}

/// The gateway's words for a step it already took another receipt for. They are contract.
const OTHER_RECEIPT: &str = "conflict: a different receipt was already submitted for this step";

/// A step's failure, telling apart the two the runtime acts on (see
/// [`tamma_workflows::requirements::SETTLED_BY_REFUSED`]).
fn step_error(e: BrainClientError, receipt: &ReqReceipt) -> WorkflowError {
    let code = match &e {
        BrainClientError::Api {
            status: 400,
            code: Some(ErrorCode::BadRequest),
            message,
            ..
        } if receipt.settled_by.is_some() && message.contains("unknown field `settled_by`") => {
            SETTLED_BY_REFUSED
        }
        BrainClientError::Api {
            status: 409,
            code: Some(ErrorCode::Conflict),
            message,
            ..
        } if message == OTHER_RECEIPT => OTHER_RECEIPT_TAKEN,
        _ => return remote_error(e),
    };
    let message = remote_error(e).message;
    WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, code, message)
}

/// A cancel's answer that is an end: `complete`, `escalate` or `halt` (this cancel's own, or
/// how the run had already ended). Any other answer leaves the run going on Tamma AI: it is an
/// error, so the runtime keeps the token and sends the cancel again on resume.
pub(crate) fn cancel_answer(d: Decision) -> Result<Decision> {
    match d {
        Decision::Complete(_)
        | Decision::NotDelivered(_)
        | Decision::Escalate(_)
        | Decision::Halt(_) => Ok(d),
        Decision::Execute(_) | Decision::AwaitHuman(_) | Decision::SpawnSubWorkflows(_) => {
            Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "TAMMA_AI.CANCEL.NOT_ENDED",
                "Tamma AI did not end the run. Tamma tries again.",
            ))
        }
    }
}

/// `desktop-requirements` through the signed-in seat.
pub(crate) struct BrainRequirements {
    pub service: Arc<BrainService>,
    pub runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for BrainRequirements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrainRequirements")
    }
}

impl BrainRequirements {
    /// Runs one Brain call to completion from the workflow runtime's (synchronous) threads.
    /// The runtime calls its backends only from blocking threads (`spawn_blocking`, the
    /// kicker, recovery), never from an async task; inside a runtime context the call still
    /// runs on a scoped thread of its own so it never re-enters that runtime.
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

    /// This computer's device id (its key is read from the keychain on first use).
    fn device_id(&self) -> Result<String> {
        self.service
            .device()
            .map(|d| d.device_id().to_owned())
            .map_err(remote_error)
    }

    fn wire_context(&self, ctx: &RunContext) -> Result<WireContext> {
        let origin = match ctx.origin.as_str() {
            "chat" => RunOrigin::Chat,
            "issue" => RunOrigin::Issue,
            "connector" => RunOrigin::Connector,
            _ => return Err(WorkflowError::invalid("unknown requirements origin")),
        };
        Ok(WireContext {
            device_id: self.device_id()?,
            thread_id: ctx.thread_id.clone(),
            project_id: ctx.project_id.clone(),
            request_id: ctx.request_id.clone(),
            origin,
        })
    }
}

/// The context a server run starts with, for the work it hands off to (`desktop-issue-cycle`).
pub(crate) fn handoff_context(service: &BrainService, ctx: &RunContext) -> Option<WireContext> {
    let origin = match ctx.origin.as_str() {
        "chat" => RunOrigin::Chat,
        "issue" => RunOrigin::Issue,
        "connector" => RunOrigin::Connector,
        _ => return None,
    };
    Some(WireContext {
        device_id: service.device().ok()?.device_id().to_owned(),
        thread_id: ctx.thread_id.clone(),
        project_id: ctx.project_id.clone(),
        request_id: ctx.request_id.clone(),
        origin,
    })
}

/// A stage's receipt on the wire: the fixed fields only (the questions are fingerprints by now).
pub(crate) fn wire_receipt(r: &ReqReceipt) -> StepReceipt {
    StepReceipt {
        filed_issue: None,
        // A requirements stage's turn is admitted by the local workflow, not a Brain dispatch.
        executed_role: None,
        status: match r.status {
            ReceiptStatus::Succeeded => WireStatus::Succeeded,
            ReceiptStatus::Failed => WireStatus::Failed,
            ReceiptStatus::NeedsRevision => WireStatus::NeedsRevision,
            ReceiptStatus::Blocked => WireStatus::Blocked,
        },
        documents: r
            .document
            .iter()
            .map(|d| DocumentSummary {
                kind: DocumentKind::Other,
                sha256: d.sha256.clone(),
                byte_len: d.byte_len,
                summary: String::new(),
            })
            .collect(),
        tests_passed: None,
        lint_passed: None,
        review_approved: None,
        changed: None,
        notes: None,
        child_summaries: Vec::new(),
        triage: None,
        action_outcome: None,
        action_key: None,
        requirements: Some(RequirementsReceipt {
            verdict: r.verdict.map(|v| match v {
                Verdict::Proceed => RequirementsVerdict::Proceed,
                Verdict::Clarify => RequirementsVerdict::Clarify,
                Verdict::Escalate => RequirementsVerdict::Escalate,
            }),
            questions: (!r.questions.is_empty()).then(|| {
                r.questions
                    .iter()
                    .map(|q| WaitQuestion {
                        id: (!q.id.is_empty()).then(|| q.id.clone()),
                        text: q.text.clone(),
                        options: q.options.clone(),
                    })
                    .collect()
            }),
            // Incorporate's report only: the server has no rule yet for an assessment's (#1232).
            new_questions: r.new_questions.filter(|_| r.verdict.is_none()),
            cause_unknown: r.cause_unknown,
            // Decided when the receipt was built (`settles_ask`); a word of neither kind is not
            // sent.
            settled_by: match r.settled_by.as_deref() {
                Some(stages::SETTLED_BY_ANSWERS) => Some(SettledBy::Answers),
                Some(stages::SETTLED_LEFT_TO_TAMMA) => Some(SettledBy::LeftToTamma),
                _ => None,
            },
        }),
        debug: None,
        coding: None,
        review_issues: None,
        acceptance: None,
        result: None,
        report: std::collections::BTreeMap::new(),
        hashes: std::collections::BTreeMap::new(),
        items: None,
        calls: None,
        reason_code: None,
        votes: None,
        targets: None,
    }
}

fn questions(list: &[WaitQuestion]) -> Vec<ReqQuestion> {
    list.iter()
        .map(|q| ReqQuestion {
            id: q.id.clone().unwrap_or_default(),
            text: q.text.clone(),
            options: q.options.clone(),
        })
        .collect()
}

/// The wire name of a wait's kind (its `snake_case` serde name).
fn wait_kind_str(kind: HumanWaitKind) -> String {
    match kind {
        HumanWaitKind::Question => "question",
        HumanWaitKind::PlanDecision => "plan_decision",
        HumanWaitKind::ActionApproval => "action_approval",
        HumanWaitKind::Escalation => "escalation",
    }
    .to_owned()
}

/// The wire name of what a run waits for (its `snake_case` serde name).
fn waiting_for_str(waiting_for: WaitingFor) -> String {
    match waiting_for {
        WaitingFor::Human => "human",
        WaitingFor::Step => "step",
        WaitingFor::Children => "children",
    }
    .to_owned()
}

pub(crate) fn wait(a: &AwaitHumanDirective) -> ReqWait {
    ReqWait {
        wait_id: a.wait_id.clone(),
        stage_id: a.stage_id.clone(),
        kind: wait_kind_str(a.kind),
        reason_code: a.reason_code.clone(),
        question: a.question.clone(),
        options: a
            .options
            .iter()
            .map(|o| WaitChoice::new(&o.id, &o.label).for_orchestrator(o.orchestrator))
            .collect(),
        questions: questions(&a.questions),
        action_key: a.action_key.clone(),
        assumed: a.assumed == Some(true),
        assumption_reason: a.assumption_reason.clone(),
        person_only: false,
        expires_at_ms: (a.expires_at_ms > 0)
            .then(|| i64::try_from(a.expires_at_ms).ok())
            .flatten(),
    }
}

fn active_wait(a: &ActiveWait) -> ReqWait {
    ReqWait {
        wait_id: a.wait_id.clone(),
        stage_id: a.stage_id.clone(),
        kind: wait_kind_str(a.kind),
        reason_code: a.reason_code.clone(),
        question: a.question.clone(),
        options: a
            .options
            .iter()
            .map(|o| WaitChoice::new(&o.id, &o.label).for_orchestrator(o.orchestrator))
            .collect(),
        questions: questions(&a.questions),
        action_key: a.action_key.clone(),
        assumed: a.assumed == Some(true),
        assumption_reason: a.assumption_reason.clone(),
        person_only: false,
        expires_at_ms: a
            .expires_at_ms
            .filter(|v| *v > 0)
            .and_then(|v| i64::try_from(v).ok()),
    }
}

/// The server's decision in the runtime's terms.
pub(crate) fn decision(d: Decision) -> ReqDecision {
    match d {
        Decision::Execute(step) => {
            let own_stages = step
                .reads_stages
                .iter()
                .all(|s| tamma_workflows::requirements::policy::STAGES.contains(&s.as_str()));
            if !own_stages
                || tamma_workflows::cloud_inputs::validate_reads_stages(
                    &step.stage_id,
                    &step.reads_stages,
                )
                .is_err()
            {
                return ReqDecision::Halt {
                    code: "inputs.invalid_reads_stages".into(),
                    message: "Tamma AI asked a requirements step to read a stage that is not an earlier stage of this run.".into(),
                };
            }
            ReqDecision::Execute {
                stage_id: step.stage_id.clone(),
                step_seq: step.step_seq,
                brain_role: Some(step.role.as_str().to_owned()),
                reads_stages: step.reads_stages.clone(),
            }
        }
        Decision::AwaitHuman(a) => ReqDecision::Await(wait(&a)),
        Decision::Complete(s) => ReqDecision::Complete {
            document: s.document.map(|d| DocRef {
                sha256: d.sha256,
                byte_len: d.byte_len,
            }),
            assumed: s.assumed.unwrap_or(false),
            next_workflow_id: s.next_workflow_id,
        },
        Decision::NotDelivered(body) => {
            let code = body
                .as_ref()
                .and_then(|b| b.reason_code.as_deref())
                .unwrap_or("not_delivered");
            ReqDecision::Halt {
                code: code.to_owned(),
                message: tamma_brain_client::driver::format_escalation_message(code, ""),
            }
        }
        Decision::Escalate(e) => ReqDecision::Escalate {
            stage_id: e.stage_id,
            reason_code: e.reason_code,
            message: e.message,
        },
        Decision::Halt(h) => ReqDecision::Halt {
            code: h.code.as_str().to_owned(),
            message: h.message,
        },
        Decision::SpawnSubWorkflows(_) => ReqDecision::Halt {
            code: "unsupported_decision".into(),
            message: "Tamma AI asked for sub-workflows in the requirements stage.".into(),
        },
    }
}

/// Maps the runtime's local `answered_by` marker onto Brain's wire enum so only an explicit
/// person answer (`"person"`) is sent as `user`; missing or non-person markers (including
/// `"orchestrator"`, `"automation"`, `"late_answer"`, `"debug_handoff"`) fail safe to `auto`.
pub(crate) fn wire_answered_by(by: Option<&str>) -> AnsweredBy {
    match by {
        Some("person") => AnsweredBy::User,
        _ => AnsweredBy::Auto,
    }
}

/// An id or code as the log may show it: anything that is not one is only said to be invalid.
fn logged(value: Option<&str>) -> &str {
    match value {
        None => "none",
        Some(v) if is_wire_id(v) => v,
        Some(_) => "invalid",
    }
}

/// Records what an `ask` step's receipt says as it is sent: ids and codes only.
fn log_ask(run_id: &str, req: &NextStepRequest) {
    let Some(r) = &req.receipt.requirements else {
        return;
    };
    let ids: Vec<&str> = r
        .questions
        .iter()
        .flatten()
        .map(|q| logged(q.id.as_deref()))
        .collect();
    tracing::info!(
        run_id = logged(Some(run_id)),
        step_seq = req.step_seq,
        question_ids = %ids.join(","),
        settled_by = match r.settled_by {
            Some(SettledBy::Answers) => stages::SETTLED_BY_ANSWERS,
            Some(SettledBy::LeftToTamma) => stages::SETTLED_LEFT_TO_TAMMA,
            None => "none",
        },
        "requirements ask receipt sent"
    );
}

/// Records the approval wait the server answered with: ids and codes only.
fn log_approval(run_id: &str, decision: &Decision) {
    let Decision::AwaitHuman(w) = decision else {
        return;
    };
    if w.kind != HumanWaitKind::PlanDecision {
        return;
    }
    tracing::info!(
        run_id = logged(Some(run_id)),
        wait_id = logged(Some(&w.wait_id)),
        assumed = match w.assumed {
            Some(true) => "true",
            Some(false) => "false",
            None => "none",
        },
        assumption_reason = logged(w.assumption_reason.as_deref()),
        "requirements approval wait received"
    );
}

/// [`advance`] for an answer that may bring the approval wait.
fn arrived(run_id: &str, r: NextStepResponse) -> Advance {
    log_approval(run_id, &r.decision);
    advance(r)
}

fn advance(r: NextStepResponse) -> Advance {
    Advance {
        token: r.run_token,
        decision: decision(r.decision),
        remote_run_id: None,
    }
}

pub(crate) fn active(r: &WireActiveRun) -> ActiveRun {
    ActiveRun {
        remote_run_id: r.run_id.clone(),
        workflow_id: r.workflow_id.clone(),
        stage_id: r.stage_id.clone(),
        stage_label: r.stage_label.clone(),
        waiting_for: waiting_for_str(r.waiting_for),
        wait: r.wait.as_ref().map(active_wait),
        round: r.round,
        thread_id: r.run_context.as_ref().map(|c| c.thread_id.clone()),
        updated_at_ms: i64::try_from(r.updated_at_ms).unwrap_or(i64::MAX),
    }
}

impl RequirementsBackend for BrainRequirements {
    fn workflow_id(&self) -> &'static str {
        DESKTOP_REQUIREMENTS_WORKFLOW_ID
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn available(&self) -> bool {
        self.service.requirements_available()
    }

    fn settles_ask(&self) -> bool {
        self.service
            .gateway_supports(CAPABILITY_REQUIREMENTS_SETTLED_BY)
    }

    fn start(&self, run_id: &str, ctx: &RunContext, _: i64) -> Result<Advance> {
        // A server run's round limit is the server workflow's own setting.
        let ctx = self.wire_context(ctx)?;
        let started = self
            .block(self.service.requirements_start(ctx, run_id))
            .map_err(remote_error)?;
        Ok(Advance {
            token: started.run_token,
            decision: decision(Decision::Execute(started.directive)),
            remote_run_id: Some(started.run_id),
        })
    }

    fn next_step(
        &self,
        run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &ReqReceipt,
        _: i64,
    ) -> Result<Advance> {
        let req = NextStepRequest {
            run_token: token.to_owned(),
            step_seq,
            stage_id: stage_id.to_owned(),
            receipt: wire_receipt(receipt),
        };
        if stage_id == tamma_workflows::requirements::policy::ASK {
            log_ask(run_id, &req);
        }
        match self.block(self.service.requirements_next_step(&req)) {
            Ok(r) => Ok(arrived(run_id, r)),
            Err(e) if e.code() == Some(ErrorCode::UnknownInstance) => Ok(Advance {
                token: token.to_owned(),
                decision: ReqDecision::Halt {
                    code: "unknown_instance".into(),
                    message: "The remote requirements run expired; continuing from local state."
                        .into(),
                },
                remote_run_id: None,
            }),
            Err(e) => Err(step_error(e, receipt)),
        }
    }

    fn respond(
        &self,
        run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<&str>,
        _: i64,
    ) -> Result<Advance> {
        let by = Some(wire_answered_by(answered_by));
        match self.block(
            self.service
                .requirements_respond(run_id, token, wait_id, choice, by),
        ) {
            Ok(r) => Ok(arrived(run_id, r)),
            Err(e) if e.code() == Some(ErrorCode::UnknownInstance) => Ok(Advance {
                token: token.to_owned(),
                decision: ReqDecision::Halt {
                    code: "unknown_instance".into(),
                    message: "The remote requirements run expired; continuing from local state."
                        .into(),
                },
                remote_run_id: None,
            }),
            Err(e) => Err(remote_error(e)),
        }
    }

    fn resume(&self, run_id: &str, token: &str) -> Result<Advance> {
        self.block(self.service.requirements_resume(token))
            .map(|r| arrived(run_id, r))
            .map_err(remote_error)
    }

    fn cancel(&self, token: &str) -> Result<Advance> {
        match self.block(self.service.requirements_cancel(token)) {
            Ok(mut r) => {
                r.decision = cancel_answer(r.decision)?;
                Ok(advance(r))
            }
            // Already finished or retention-pruned on the server, or a child run its root ends:
            // nothing left to end from here.
            Err(e)
                if matches!(
                    e.code(),
                    Some(
                        ErrorCode::InstanceFinished
                            | ErrorCode::NotARoot
                            | ErrorCode::UnknownInstance
                    )
                ) =>
            {
                Ok(Advance {
                    token: token.to_owned(),
                    decision: ReqDecision::Halt {
                        code: "cancelled".into(),
                        message: "The run had already finished on Tamma AI.".into(),
                    },
                    remote_run_id: None,
                })
            }
            Err(e) => Err(remote_error(e)),
        }
    }

    fn active(&self, thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        let req = ActiveRunsRequest {
            device_id: Some(self.device_id()?),
            thread_id: thread_id.map(str::to_owned),
            project_id: None,
        };
        match self.block(self.service.requirements_active(&req)) {
            Ok(r) => Ok(Some(
                r.runs
                    .iter()
                    .filter(|r| r.workflow_id == DESKTOP_REQUIREMENTS_WORKFLOW_ID)
                    .map(active)
                    .collect(),
            )),
            // Signed out or Tamma AI off: nothing to reconcile with now.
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn a_server_error_keeps_its_code_and_never_its_text() {
        for e in [
            BrainClientError::Api {
                status: 409,
                code: Some(ErrorCode::Conflict),
                message: "run of sam@example.com is busy".into(),
                retry_after_ms: None,
            },
            BrainClientError::Transport("sam@example.com refused".into()),
        ] {
            let code = e.stable_code();
            let w = remote_error(e);
            assert!(!w.to_string().contains("sam@example.com"), "{w}");
            assert!(!format!("{w:?}").contains("sam@example.com"), "{w:?}");
            assert_eq!(
                w.stable_code(),
                Some(code.replacen("BRAIN.", "TAMMA_AI.", 1).as_str())
            );
        }
    }

    #[test]
    fn a_receipt_carries_only_the_fixed_fields() {
        let r = ReqReceipt {
            status: ReceiptStatus::Succeeded,
            verdict: Some(Verdict::Clarify),
            questions: vec![ReqQuestion {
                id: "r1q1".into(),
                text: "q-0123".into(),
                options: vec!["option 1".into()],
            }],
            new_questions: None,
            cause_unknown: Some(true),
            settled_by: None,
            document: Some(DocRef {
                sha256: "a".repeat(64),
                byte_len: 9,
            }),
        };
        let v = serde_json::to_value(wire_receipt(&r)).unwrap();
        assert_eq!(
            v,
            json!({"status": "succeeded",
                "documents": [{"kind": "other", "sha256": "a".repeat(64), "byte_len": 9}],
                "requirements": {"verdict": "clarify", "cause_unknown": true,
                    "questions": [{"id": "r1q1", "text": "q-0123", "options": ["option 1"]}]}})
        );
        for (word, sent) in [
            (Some("answers"), json!({"settled_by": "answers"})),
            (
                Some("left_to_tamma"),
                json!({"settled_by": "left_to_tamma"}),
            ),
            (Some("export invoices"), json!({})),
            (None, json!({})),
        ] {
            let r = ReqReceipt {
                settled_by: word.map(str::to_owned),
                ..ReqReceipt::succeeded()
            };
            let v = serde_json::to_value(wire_receipt(&r)).unwrap();
            assert_eq!(v["requirements"], sent, "{word:?}");
        }
    }

    /// What a real run is checked by: the ids and codes sent and received, and no text. A
    /// value that is not an id (a question's words where its id belongs) is never shown.
    #[test]
    fn the_log_records_asks_and_approval_waits_without_their_text() {
        #[derive(Clone, Default)]
        struct Buf(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        // The app's own writer: what it redacts is as it is in the log file.
        let to = crate::logging::RedactingMakeWriter::new(
            buf.clone(),
            tamma_core::redact::DEFAULT_LOG_BUDGET,
        );
        const RUN: &str = "0192f0c1-7b6e-7c3a-9d1e-5a4b3c2d1e0f";
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::INFO)
            .with_writer(to)
            .finish();
        let question = |id: &str| ReqQuestion {
            id: id.into(),
            text: "Are past meetings excluded?".into(),
            options: vec!["Yes, hide them".into()],
        };
        let ask = |questions, word: Option<&str>| NextStepRequest {
            run_token: "secret-token".into(),
            step_seq: 5,
            stage_id: "ask".into(),
            receipt: wire_receipt(&ReqReceipt {
                questions,
                settled_by: word.map(str::to_owned),
                ..ReqReceipt::succeeded()
            }),
        };
        let wait = |id: &str, assumed: Value, reason: Value| -> Decision {
            serde_json::from_value(json!({"kind": "await_human", "body": {
                "wait_id": id, "step_seq": 6, "stage_id": "approve", "kind": "plan_decision",
                "question": "Approve hiding the past meetings?",
                "options": [{"id": "approve", "label": "Approve the list"}],
                "assumed": assumed, "assumption_reason": reason, "expires_at_ms": 0}}))
            .unwrap()
        };
        tracing::subscriber::with_default(subscriber, || {
            log_ask(RUN, &ask(vec![question("r1q1"), question("r1q2")], None));
            log_ask(RUN, &ask(vec![], Some("answers")));
            log_ask(
                RUN,
                &ask(vec![question("Are past meetings excluded?")], None),
            );
            log_approval(RUN, &wait("w1", json!(true), json!("left_to_tamma")));
            log_approval(
                RUN,
                &wait("w2", json!(null), json!("The past meetings stay")),
            );
        });
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        for private in ["past", "hide", "Approve", "secret-token"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["fields"].clone())
            .collect();
        let ask = |ids: &str, by: &str| {
            json!({"message": "requirements ask receipt sent", "run_id": RUN, "step_seq": 5,
                "question_ids": ids, "settled_by": by})
        };
        let wait = |id: &str, assumed: &str, reason: &str| {
            json!({"message": "requirements approval wait received", "run_id": RUN,
                "wait_id": id, "assumed": assumed, "assumption_reason": reason})
        };
        assert_eq!(
            lines,
            [
                ask("r1q1,r1q2", "none"),
                ask("", "answers"),
                ask("invalid", "none"),
                wait("w1", "true", "left_to_tamma"),
                wait("w2", "none", "invalid"),
            ]
        );
    }

    /// The backend follows the gateway's latest reply.
    #[tokio::test]
    async fn settled_by_is_on_only_while_the_gateway_lists_it() {
        let seat = "h.eyJzZWF0X3RpZXIiOiJwcm8iLCJ0aWQiOiJ0MSIsInN1YiI6InMxIn0.s";
        let mock = tamma_brain_client::mock::MockBrain::start(seat, "SENTINEL-settles")
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let service = BrainService::open(
            tamma_brain_client::BrainConfig::new(dir.path().into()),
            Arc::new(tamma_brain_client::service::RefusingExecutor),
        )
        .unwrap();
        service
            .configure(
                serde_json::from_value(
                    json!({"tamma_ai_enabled": true, "brain_url": mock.url(), "engine": "full"}),
                )
                .unwrap(),
            )
            .unwrap();
        service.accept_workflow_consent().unwrap();
        service
            .set_session(serde_json::from_value(json!({"seat_jwt": seat})).unwrap())
            .await
            .unwrap();
        let intake = BrainRequirements {
            service: Arc::new(service),
            runtime: tokio::runtime::Handle::current(),
        };
        assert!(!intake.settles_ask());
        for (header, on) in [(Some("requirements_settled_by"), true), (None, false)] {
            mock.set_gateway_capabilities(header);
            let _ = intake.service.requirements_cancel("t").await;
            assert_eq!(intake.settles_ask(), on, "{header:?}");
        }
    }

    /// The gateway's two answers about `settled_by` get codes of their own, by its exact words;
    /// anything near them stays an ordinary failure.
    #[test]
    fn the_answers_about_settled_by_are_told_apart() {
        let api = |status, code, message: &str| BrainClientError::Api {
            status,
            code: Some(code),
            message: message.into(),
            retry_after_ms: None,
        };
        let with = ReqReceipt {
            settled_by: Some("answers".into()),
            ..ReqReceipt::succeeded()
        };
        let without = ReqReceipt::succeeded();
        let unknown = "receipt: unknown field `settled_by`, expected one of `verdict`";
        let bad = ErrorCode::BadRequest;
        for (e, receipt, code) in [
            (api(400, bad, unknown), &with, SETTLED_BY_REFUSED),
            (api(400, bad, unknown), &without, "TAMMA_AI.BAD_REQUEST"),
            (
                api(400, bad, "unknown field `x`"),
                &with,
                "TAMMA_AI.BAD_REQUEST",
            ),
            (
                api(409, ErrorCode::Conflict, OTHER_RECEIPT),
                &without,
                OTHER_RECEIPT_TAKEN,
            ),
            (
                api(409, ErrorCode::Conflict, "conflict: run_unreadable"),
                &without,
                "TAMMA_AI.CONFLICT",
            ),
            (
                api(409, ErrorCode::StaleStep, "stale"),
                &without,
                "TAMMA_AI.STALE_STEP",
            ),
            (
                api(401, ErrorCode::Unauthorized, "expired"),
                &without,
                "TAMMA_AI.UNAUTHORIZED",
            ),
        ] {
            let w = step_error(e, receipt);
            assert_eq!(w.stable_code(), Some(code));
            assert!(!w.message.contains("settled_by"), "{w}");
        }
    }

    /// What is new reaches the server from `incorporate` alone: it has no rule for an
    /// assessment's.
    #[test]
    fn only_a_receipt_without_a_verdict_carries_new_questions() {
        for new in [None, Some(true), Some(false)] {
            for verdict in [
                None,
                Some(Verdict::Proceed),
                Some(Verdict::Clarify),
                Some(Verdict::Escalate),
            ] {
                let sent = wire_receipt(&ReqReceipt {
                    verdict,
                    new_questions: new,
                    ..ReqReceipt::succeeded()
                });
                assert_eq!(
                    sent.requirements.unwrap().new_questions,
                    new.filter(|_| verdict.is_none()),
                    "{verdict:?} {new:?}"
                );
            }
        }
    }

    #[test]
    fn decisions_map_to_the_runtime() {
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w1", "step_seq": 3, "stage_id": "ask", "kind": "question",
            "question": "Q", "options": [{"id": "answer", "label": "Answer"}],
            "expires_at_ms": 9, "questions": [{"id": "r1q1", "text": "q-1", "options": []}]}}))
        .unwrap();
        let ReqDecision::Await(w) = decision(d) else {
            panic!("await")
        };
        assert_eq!(w.kind, "question");
        assert_eq!(w.action_key, None);
        assert_eq!(w.questions[0].id, "r1q1");
        assert_eq!(w.expires_at_ms, Some(9));
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w2", "step_seq": 4, "stage_id": "approve", "kind": "plan_decision",
            "question": "Approve?",
            "options": [{"id": "approve", "label": "Approve", "orchestrator": true},
                        {"id": "change", "label": "Change"}],
            "action_key": "doc.accept.acceptance_criteria",
            "assumed": true, "assumption_reason": "round_cap",
            "expires_at_ms": 0}}))
        .unwrap();
        let ReqDecision::Await(w) = decision(d) else {
            panic!("await")
        };
        // The cell's Orchestrator marks are kept, so the answer rule can read them.
        let marks: Vec<(&str, bool)> = w
            .options
            .iter()
            .map(|o| (o.id.as_str(), o.orchestrator))
            .collect();
        assert_eq!(marks, [("approve", true), ("change", false)]);
        assert_eq!(w.expires_at_ms, None);
        assert_eq!(
            w.action_key.as_deref(),
            Some("doc.accept.acceptance_criteria")
        );
        assert!(w.assumed);
        assert_eq!(w.assumption_reason.as_deref(), Some("round_cap"));
        assert_eq!(wire_answered_by(Some("orchestrator")), AnsweredBy::Auto);
        assert_eq!(wire_answered_by(Some("late_answer")), AnsweredBy::Auto);
        assert_eq!(wire_answered_by(Some("debug_handoff")), AnsweredBy::Auto);
        assert_eq!(wire_answered_by(Some("agent")), AnsweredBy::Auto);
        assert_eq!(wire_answered_by(None), AnsweredBy::Auto);
        assert_eq!(wire_answered_by(Some("person")), AnsweredBy::User);
        let d: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "run-1", "steps_executed": 5, "receipt_chain_hash": "c",
            "document": {"kind": "other", "sha256": "b", "byte_len": 2}, "assumed": true,
            "next_workflow_id": "desktop-issue-cycle", "stage_id": "approve"}}))
        .unwrap();
        assert_eq!(
            decision(d),
            ReqDecision::Complete {
                document: Some(DocRef {
                    sha256: "b".into(),
                    byte_len: 2
                }),
                assumed: true,
                next_workflow_id: Some("desktop-issue-cycle".into()),
            }
        );
        let d: Decision = serde_json::from_value(
            json!({"kind": "halt", "body": {"code": "cancelled", "message": "m"}}),
        )
        .unwrap();
        assert!(matches!(decision(d), ReqDecision::Halt { code, .. } if code == "cancelled"));
    }

    #[test]
    fn remote_error_maps_workflow_not_available_to_plain_copy() {
        let err = remote_error(BrainClientError::Api {
            status: 409,
            code: Some(ErrorCode::WorkflowNotAvailable),
            message: "internal hold reason must not leak".into(),
            retry_after_ms: None,
        });
        assert_eq!(err.stable_code(), Some("WORKFLOW.NOT_AVAILABLE"));
        assert_eq!(err.message, "This flow is not available yet.");
    }
    #[tokio::test]
    async fn a_failed_backend_task_propagates_its_error_and_leaves_the_runtime_usable() {
        let dir = tempfile::tempdir().unwrap();
        let service = BrainService::open(
            tamma_brain_client::BrainConfig::new(dir.path().into()),
            Arc::new(tamma_brain_client::service::RefusingExecutor),
        )
        .unwrap();
        let intake = BrainRequirements {
            service: Arc::new(service),
            runtime: tokio::runtime::Handle::current(),
        };
        let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            intake.block(async { std::panic::panic_any(41_u32) })
        }))
        .unwrap_err();
        assert_eq!(error.downcast_ref::<u32>(), Some(&41));
        assert!(intake.active(None).unwrap().is_none());
    }
}
