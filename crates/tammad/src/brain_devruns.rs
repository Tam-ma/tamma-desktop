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
/// `turn_stopped` and the coding receipt's `already_passing`, which are cleared first (neither is
/// serialized when cleared), so the conversion cannot fail. `every_receipt_field_fits_the_cell`
/// fills every field to keep it so.
pub(crate) fn wire_receipt(r: &StepReceipt) -> WireReceipt {
    // Whether the turn was stopped is the local policy's business, not the cell's; the names of
    // the new tests that already pass are the project's, and stay on this computer.
    let r = StepReceipt {
        turn_stopped: false,
        coding: r
            .coding
            .clone()
            .map(|c| tamma_workflows::devruns::receipt::CodingReceipt {
                already_passing: None,
                head_red_tests_sha256: None,
                ..c
            }),
        ..r.clone()
    };
    serde_json::to_value(&r)
        .and_then(serde_json::from_value)
        .expect("the runtime's StepReceipt has the Brain client's StepReceipt shape")
}

/// The server's decision in the runtime's terms. A directive's brief goes to the runtime,
/// which keeps it in memory only. A step this computer cannot run as asked halts the run
/// here as `unsupported_step`, on every step of a debug or coding run (an issue cycle's
/// coding child included): a step with a v3 limit or policy, or with an exact call that
/// carries a v3 call field (see `brain_exec::carries_unhonoured_v3_fields`). The runtime only
/// takes the brief, so the step would otherwise run without them.
pub(crate) fn decision(d: Decision) -> DevDecision {
    match d {
        Decision::Execute(step)
            if tamma_brain_client::driver::step_has_unhonoured_v3_fields(&step.v3)
                || step
                    .exact_calls
                    .iter()
                    .any(crate::brain_exec::carries_unhonoured_v3_fields) =>
        {
            DevDecision::Halt {
                code: "unsupported_step".into(),
                message: "Tamma AI asked for a step this version of Tamma Desktop can't run yet."
                    .into(),
            }
        }
        Decision::Execute(step) => DevDecision::Execute {
            stage_id: step.stage_id.clone(),
            step_seq: step.step_seq,
            brief: step.compiled_brief.clone(),
            round: 0,
            brain_role: Some(step.role.as_str().to_owned()),
            // The `file_issue` step's exact call: what to file, kept in memory like the brief.
            file_issue: step.exact_calls.iter().find_map(|c| match c {
                ExactCall::FileIssue(f) => Some(crate::brain_exec::deferred_issue(f)),
                _ => None,
            }),
        },
        Decision::AwaitHuman(a) => DevDecision::Await(wait(&a)),
        Decision::Complete(s) => DevDecision::Complete {
            body: serde_json::to_value(&s).unwrap_or_default(),
        },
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

fn advance(r: NextStepResponse) -> DevAdvance {
    DevAdvance {
        token: r.run_token,
        decision: decision(r.decision),
        remote_run_id: None,
        stale: false,
    }
}

/// A step or answer Tamma AI refuses for good. The response to an earlier delivery was lost
/// (the server moved on: `stale_step`, `replay_detected`), or the run token no longer works.
/// The protocol cannot fetch the current directive again, so resending would fail forever:
/// the run halts and the person sees why.
fn refused(token: &str, e: BrainClientError) -> Result<DevAdvance> {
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
        // A dev-run start is v2 (it does not negotiate v3 yet): the service refuses one that
        // does not open on a step.
        let (started, first) = self
            .block(
                self.service
                    .devrun_start(self.workflow_id(), ctx, &spec.labels, run_id),
            )
            .map_err(remote_error)?;
        Ok(DevAdvance {
            token: started.run_token,
            decision: decision(Decision::Execute(first)),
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
        _: i64,
    ) -> Result<DevAdvance> {
        let req = NextStepRequest {
            run_token: token.to_owned(),
            step_seq,
            stage_id: stage_id.to_owned(),
            receipt: wire_receipt(receipt),
        };
        match self.block(self.service.devrun_next_step(&req)) {
            Ok(r) => Ok(advance(r)),
            Err(e) => refused(token, e),
        }
    }

    fn respond(
        &self,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        _: i64,
    ) -> Result<DevAdvance> {
        match self.block(self.service.devrun_respond(
            token,
            wait_id,
            choice,
            answer,
            answer.is_some(),
        )) {
            Ok(r) => Ok(advance(r)),
            Err(e) => refused(token, e),
        }
    }

    fn cancel(&self, token: &str) -> Result<DevAdvance> {
        match self.block(self.service.devrun_cancel(token)) {
            // The run's end: `halt` for this cancel, or how it had already ended (a repeat
            // cancel, or a run that finished first). Either way nothing is left to end there.
            // Any other answer is an error: the token stays for the next resume.
            Ok(mut r) => {
                r.decision = cancel_answer(r.decision)?;
                Ok(advance(r))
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
            // A `file_issue` step's issue and its `unsupported` note reach the cell.
            assert_eq!(wire.filed_issue.as_ref().map(|f| f.number), Some(812));
            assert_eq!(wire.notes.as_deref(), Some("unsupported"));
            // The self-review's findings reach the cell as sent.
            assert_eq!(
                serde_json::to_value(&wire).unwrap()["review_issues"],
                json!([{"id": "nan-sort", "severity": "major", "category": "edge_case"}])
            );
        }
    }

    #[test]
    fn decisions_map_to_the_runtime_and_keep_the_brief_for_memory_only() {
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w1", "step_seq": 4, "stage_id": "green", "kind": "escalation",
            "reason_code": "needs_debug", "question": "Q",
            "options": [{"id": "retry", "label": "Retry"}, {"id": "abort", "label": "Abort"}],
            "expires_at_ms": 9}}))
        .unwrap();
        let DevDecision::Await(w) = decision(d) else {
            panic!("await")
        };
        assert_eq!(w.reason_code.as_deref(), Some("needs_debug"));
        assert_eq!(w.options.len(), 2);
        let d: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "r", "steps_executed": 9, "receipt_chain_hash": "c", "stage_id": "complete",
            "document": {"kind": "other", "sha256": "a".repeat(64), "byte_len": 3},
            "fix": {"kind": "patch", "sha256": "b".repeat(64), "byte_len": 4}}}))
        .unwrap();
        let DevDecision::Complete { body } = decision(d) else {
            panic!("complete")
        };
        assert_eq!(body["fix"]["byte_len"], 4);
    }

    /// A step the runtime would run without a v3 limit, policy or call field halts as
    /// `unsupported_step`: the runtime takes only the brief. A plain step still runs.
    #[test]
    fn a_step_with_v3_fields_the_runtime_would_drop_halts_as_unsupported() {
        use tamma_brain_client::protocol::{ModelTier, Role, StepDirective};
        let step = |calls: Vec<ExactCall>| StepDirective {
            step_id: "implement-1".into(),
            step_seq: 1,
            stage_id: "implement".into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role: Role::Implementer,
            recommended_tier: ModelTier::Balanced,
            compiled_brief: "Implement.".into(),
            acceptance_checks: vec![],
            exact_calls: calls,
            max_retries: 0,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            v3: Default::default(),
        };
        let push = |base_ref: Option<&str>| ExactCall::GitAction {
            action_key: "push".into(),
            allow_detached: None,
            base_ref: base_ref.map(str::to_owned),
        };
        let mut limited = step(vec![]);
        limited.v3.timeout_ms = Some(60_000);
        assert_eq!(
            named(&decision(Decision::Execute(limited))),
            "halt:unsupported_step"
        );
        assert_eq!(
            named(&decision(Decision::Execute(step(vec![push(Some(
                "origin/release"
            ))])))),
            "halt:unsupported_step"
        );
        assert!(matches!(
            decision(Decision::Execute(step(vec![push(None)]))),
            DevDecision::Execute { .. }
        ));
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
                let mut receipt = StepReceipt::with_status(Status::Succeeded);
                receipt.coding = Some(CodingReceipt {
                    checks: Some(vec![CodingCheck {
                        id: "conventions".into(),
                        status: "done".into(),
                        evidence: format!("sha256:{}", "a".repeat(64)),
                    }]),
                    ..CodingReceipt::default()
                });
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
            })
        }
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

    /// A design receipt finishes the mock run unless the stage requested an approval.
    #[derive(Debug)]
    struct ChildPolicy;

    impl tamma_brain_client::mock::DevPolicy for ChildPolicy {
        fn start(&self, _: &str, _: &[String], _: u64) -> (String, serde_json::Value) {
            (
                "design".into(),
                json!({"kind": "execute", "stage_id": "design", "step_seq": 1, "brief": "Design."}),
            )
        }
        fn next_step(
            &self,
            _: &str,
            _: &str,
            _: u32,
            _: &str,
            receipt: &serde_json::Value,
            now_ms: u64,
        ) -> Option<(String, serde_json::Value)> {
            if receipt["action_outcome"] == "needs_approval" {
                return Some((
                    "approval".into(),
                    json!({"kind":"await_human","body":{
                    "wait_id":"design-review","step_seq":1,"stage_id":"design","kind":"action_approval",
                    "question":"Continue with the design?","options":[{"id":"approve","label":"Continue"},{"id":"deny","label":"Stop"}],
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
            assert_eq!((state, wait), ("approval", "design-review"));
            match choice {
                "approve" => (
                    "implement".into(),
                    json!({"kind":"execute","stage_id":"implement","step_seq":2,"brief":"Implement the reviewed design."}),
                ),
                "deny" => (
                    "stopped".into(),
                    json!({"kind":"halt","body":{"code":"cancelled","message":"The person declined the design."}}),
                ),
                _ => panic!("unoffered approval choice"),
            }
        }
        fn active(&self, _: &str, state: &str) -> serde_json::Value {
            json!({"stage_id": state, "round": 0})
        }
    }

    /// A coding cell whose second step carries a v3 step time limit.
    #[derive(Debug)]
    struct SecondStepLimited;

    impl tamma_brain_client::mock::DevPolicy for SecondStepLimited {
        fn start(&self, _: &str, _: &[String], _: u64) -> (String, serde_json::Value) {
            (
                "design".into(),
                json!({"kind": "execute", "stage_id": "design", "step_seq": 1, "brief": "Design."}),
            )
        }
        fn next_step(
            &self,
            _: &str,
            _: &str,
            _: u32,
            _: &str,
            _: &serde_json::Value,
            _: u64,
        ) -> Option<(String, serde_json::Value)> {
            Some((
                "implement".into(),
                json!({"kind": "execute", "stage_id": "implement", "step_seq": 2,
                       "brief": "Implement.", "timeout_ms": 60_000}),
            ))
        }
        fn respond(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: u64,
        ) -> (String, serde_json::Value) {
            unreachable!("the cell asks no question")
        }
        fn active(&self, _: &str, state: &str) -> serde_json::Value {
            json!({"stage_id": state, "round": 0})
        }
    }

    /// Every step of a coding run (a coding child's included) is checked, not only the first:
    /// a second step with a v3 time limit halts the run here as `unsupported_step` instead of
    /// running without its limit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_coding_runs_second_step_with_a_v3_time_limit_halts_as_unsupported() {
        let (_dir, exec, service) = connected(End::Cancel).await;
        exec.mock.set_dev_policy(Arc::new(SecondStepLimited));
        let backend = BrainDev {
            kind: Kind::Coding,
            service,
            runtime: tokio::runtime::Handle::current(),
        };
        let ctx = RunContext {
            device_id: String::new(),
            thread_id: "thread-limited".into(),
            project_id: Some("billing".into()),
            request_id: None,
            origin: "chat".into(),
        };
        let run = backend
            .start("run-limited", &ctx, &StartSpec::default(), 0)
            .unwrap();
        assert!(
            matches!(run.decision, DevDecision::Execute { .. }),
            "{:?}",
            run.decision
        );
        let next = backend
            .next_step(
                &run.token,
                1,
                "design",
                &StepReceipt::with_status(Status::Succeeded),
                0,
            )
            .unwrap();
        assert_eq!(named(&next.decision), "halt:unsupported_step");
    }

    /// A coding cell whose start opens on a question instead of a step.
    #[derive(Debug)]
    struct AskFirst;

    impl tamma_brain_client::mock::DevPolicy for AskFirst {
        fn start(&self, _: &str, _: &[String], now_ms: u64) -> (String, serde_json::Value) {
            (
                "preflight".into(),
                json!({"kind": "await_human", "body": {
                    "wait_id": "preflight-1", "step_seq": 0, "stage_id": "preflight",
                    "kind": "question", "question": "Which part first?",
                    "options": [{"id": "api", "label": "The API"}, {"id": "ui", "label": "The UI"}],
                    "expires_at_ms": now_ms + 60_000}}),
            )
        }
        fn next_step(
            &self,
            _: &str,
            _: &str,
            _: u32,
            _: &str,
            _: &serde_json::Value,
            _: u64,
        ) -> Option<(String, serde_json::Value)> {
            None
        }
        fn respond(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: u64,
        ) -> (String, serde_json::Value) {
            (
                "done".into(),
                json!({"kind": "halt", "body": {"code": "cancelled", "message": "stopped"}}),
            )
        }
        fn active(&self, _: &str, state: &str) -> serde_json::Value {
            json!({"stage_id": state, "round": 0})
        }
    }

    /// A dev-run start is v2 (it does not negotiate v3 yet), so it must open on a step: one that
    /// opens on a question is refused, and nothing is run or sent after it.
    /// A dev-run start stays v2 (it does not negotiate v3 yet), so the service's
    /// `check_v2_start` refuses a start answered with a well-formed question `decision`
    /// instead of a step: nothing runs and no step is reported.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check_v2_start_refuses_a_dev_start_answered_with_a_question() {
        let (_dir, exec, service) = connected(End::Cancel).await;
        exec.mock.set_dev_policy(Arc::new(AskFirst));
        exec.mock.send_v2_start_decisions();
        let backend = BrainDev {
            kind: Kind::Coding,
            service,
            runtime: tokio::runtime::Handle::current(),
        };
        let ctx = RunContext {
            device_id: String::new(),
            thread_id: "thread-ask".into(),
            project_id: Some("billing".into()),
            request_id: None,
            origin: "chat".into(),
        };
        let refused = backend
            .start("run-ask", &ctx, &StartSpec::default(), 0)
            .expect_err("a v2 start must open on a step");
        assert_eq!(
            refused.stable_code(),
            Some("TAMMA_AI.PROTOCOL"),
            "{refused}"
        );
        // The person sees a general message; the refusal under it is `check_v2_start`'s.
        let under = backend
            .service
            .devrun_start(
                backend.workflow_id(),
                backend.wire_context(&ctx).unwrap(),
                &[],
                "run-ask-again",
            )
            .await
            .err();
        assert!(
            matches!(&under, Some(BrainClientError::Protocol(m)) if m.contains("must open on a step")),
            "{under:?}"
        );
        assert!(exec.mock.count("/v1/workflows/start") >= 2);
        assert_eq!(exec.mock.count("/v1/workflows/next-step"), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_coding_cell_reads_the_persons_choice_at_the_same_open_wait() {
        use tamma_workflows::devruns::receipt::ActionOutcome;
        let (_dir, _exec, service) = connected(End::Cancel).await;
        let backend = BrainDev {
            kind: Kind::Coding,
            service,
            runtime: tokio::runtime::Handle::current(),
        };
        for choice in ["approve", "deny"] {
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
            let mut receipt = StepReceipt::succeeded();
            receipt.action_outcome = Some(ActionOutcome::NeedsApproval);
            let next = backend
                .next_step(&run.token, 1, "design", &receipt, 0)
                .unwrap();
            let DevDecision::Await(wait) = next.decision else {
                panic!("expected design approval")
            };
            let offered = wait
                .options
                .iter()
                .find(|option| option.id == choice)
                .unwrap();
            let result = backend
                .respond(&next.token, &wait.wait_id, &offered.id, None, 0)
                .unwrap();
            let active = backend.active(Some(&ctx.thread_id)).unwrap().unwrap();
            if choice == "approve" {
                assert!(
                    matches!(result.decision, DevDecision::Execute {ref stage_id,..} if stage_id=="implement")
                );
                assert_eq!(active[0].stage_id, "implement");
            } else {
                assert!(
                    matches!(result.decision, DevDecision::Halt {ref code,..} if code=="cancelled")
                );
                assert!(active.is_empty());
            }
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
}
