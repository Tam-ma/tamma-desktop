//! `RemoteRunDriver`: drives one Brain run from `start` through the `next-step` loop until
//! `Complete` / `Escalate` / `Halt` / cancellation / error, recursing into child
//! sub-workflows.
//!
//! **Volatile-only directives.** A `StepDirective` lives in exactly one place: it is *moved*
//! into the blocking task that executes its `ExactCall`s, and dropped there as soon as the
//! compact [`StepReceipt`] is built — before the next `next-step` request is even sent. Only
//! opaque metadata (`run_id`, stage, step sequence, the AEAD `run_token`, status codes) is
//! written to [`BrainStore`]. Nothing here logs directive content.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::client::RemoteWorkflowBrain;
use crate::device::sha256_hex;
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{
    limits, ChildOutcome, ChildRunSummary, Decision, DocumentKind, DocumentSummary, ErrorCode,
    ExactCall, NextStepRequest, ReceiptStatus, SpawnSubWorkflows, StartRunRequest,
    StartRunResponse, StepDirective, StepReceipt, TriageReceipt,
};
use crate::store::{status, BrainStore, NewRun, RunUpdate};
use crate::triage::{
    build_desktop_triage_receipt, is_desktop_triage_stage, DESKTOP_TRIAGE_WORKFLOW_ID,
};

/// Everything an executor may read while running one step. Borrowed: it cannot outlive the
/// step, so directive content cannot be retained by an executor through this view.
#[derive(Debug)]
pub struct StepContext<'a> {
    pub run_id: &'a str,
    pub depth: u8,
    pub directive: &'a StepDirective,
    pub cancel: &'a CancellationToken,
}

/// Result of one `ExactCall`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallStatus {
    #[default]
    Succeeded,
    /// The work ran but did not meet its checks (e.g. a failed verify gate).
    NeedsRevision,
    Failed,
    /// Refused by local governance (fail-closed), never executed.
    Blocked,
}

/// A step artifact. Only its SHA-256 digest and length leave the machine; the bytes are
/// zeroized when the outcome is dropped.
pub struct Artifact {
    pub kind: DocumentKind,
    pub bytes: Zeroizing<Vec<u8>>,
    /// Short natural-language label (no source code).
    pub summary: String,
}

impl std::fmt::Debug for Artifact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Artifact")
            .field("kind", &self.kind)
            .field("byte_len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// What one executed call reports back.
#[derive(Debug, Default)]
pub struct CallOutcome {
    pub status: CallStatus,
    pub artifacts: Vec<Artifact>,
    pub tests_passed: Option<bool>,
    pub lint_passed: Option<bool>,
    pub review_approved: Option<bool>,
    /// Sync stage: `Some(true)` when syncing moved the branch head, `Some(false)` otherwise.
    pub changed: Option<bool>,
    /// Short machine reason (e.g. `git_action.requires_approval`), never content.
    pub note: Option<String>,
    /// Closed-vocabulary triage report for `desktop-triage` steps.
    pub triage: Option<TriageReceipt>,
}

impl CallOutcome {
    pub fn blocked(note: impl Into<String>) -> Self {
        CallOutcome {
            status: CallStatus::Blocked,
            note: Some(note.into()),
            ..Default::default()
        }
    }

    pub fn failed(note: impl Into<String>) -> Self {
        CallOutcome {
            status: CallStatus::Failed,
            note: Some(note.into()),
            ..Default::default()
        }
    }
}

/// Executes governed `ExactCall`s locally. Implementations are synchronous and run on a
/// blocking thread; they must honour `ctx.cancel` cooperatively and must never persist or
/// log `ctx.directive` content.
pub trait ExactCallExecutor: Send + Sync + 'static {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome;
}

/// The call executed when a directive carries no `exact_calls`: one role turn.
pub fn default_turn(d: &StepDirective) -> ExactCall {
    ExactCall::ProviderTurn {
        role: d.role,
        tier: d.recommended_tier,
        allowed_tools: Vec::new(),
        max_turns: 1,
    }
}

fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn and_flag(acc: Option<bool>, next: Option<bool>) -> Option<bool> {
    match (acc, next) {
        (None, n) => n,
        (a, None) => a,
        (Some(a), Some(b)) => Some(a && b),
    }
}

fn or_flag(acc: Option<bool>, next: Option<bool>) -> Option<bool> {
    match (acc, next) {
        (None, n) => n,
        (a, None) => a,
        (Some(a), Some(b)) => Some(a || b),
    }
}

/// Builds the compact receipt: digests + lengths + pass/fail flags, never artifact bytes.
pub fn build_receipt(outcomes: Vec<CallOutcome>) -> StepReceipt {
    let mut status = ReceiptStatus::Succeeded;
    let rank = |s: ReceiptStatus| match s {
        ReceiptStatus::Succeeded => 0,
        ReceiptStatus::NeedsRevision => 1,
        ReceiptStatus::Failed => 2,
        ReceiptStatus::Blocked => 3,
    };
    let mut documents = Vec::new();
    let (mut tests, mut lint, mut review, mut changed) = (None, None, None, None);
    let mut notes: Vec<String> = Vec::new();
    for o in outcomes {
        let s = match o.status {
            CallStatus::Succeeded => ReceiptStatus::Succeeded,
            CallStatus::NeedsRevision => ReceiptStatus::NeedsRevision,
            CallStatus::Failed => ReceiptStatus::Failed,
            CallStatus::Blocked => ReceiptStatus::Blocked,
        };
        if rank(s) > rank(status) {
            status = s;
        }
        tests = and_flag(tests, o.tests_passed);
        lint = and_flag(lint, o.lint_passed);
        review = and_flag(review, o.review_approved);
        changed = or_flag(changed, o.changed);
        if let Some(n) = o.note {
            let reason = crate::protocol::receipt_reason(&n).unwrap_or("step.failed");
            notes.push(reason.to_owned());
        }
        for a in o.artifacts {
            if documents.len() >= limits::MAX_DOCUMENTS {
                break;
            }
            documents.push(DocumentSummary {
                kind: a.kind,
                sha256: sha256_hex(&a.bytes),
                byte_len: a.bytes.len() as u64,
                summary: match a.kind {
                    DocumentKind::Plan => "planning result",
                    DocumentKind::Patch => "implementation result",
                    DocumentKind::Review => "review result",
                    DocumentKind::TestReport => "verification result",
                    DocumentKind::Summary | DocumentKind::Other => "step result",
                }
                .into(),
            });
        }
    }
    let notes = (!notes.is_empty()).then(|| clip(&notes.join("; "), limits::MAX_NOTES_CHARS));
    StepReceipt {
        status,
        documents,
        tests_passed: tests,
        lint_passed: lint,
        review_approved: review,
        changed,
        notes,
        child_summaries: Vec::new(),
        triage: None,
    }
}

/// Terminal result of one driven run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Completed {
        run_token: String,
        receipt_chain_hash: String,
    },
    Escalated {
        run_token: String,
        reason_code: String,
    },
    Halted {
        run_token: String,
        code: String,
    },
    Cancelled,
    Failed {
        code: String,
    },
}

impl RunOutcome {
    pub fn status(&self) -> &'static str {
        match self {
            RunOutcome::Completed { .. } => status::COMPLETED,
            RunOutcome::Escalated { .. } => status::ESCALATED,
            RunOutcome::Halted { .. } => status::HALTED,
            RunOutcome::Cancelled => status::CANCELLED,
            RunOutcome::Failed { .. } => status::FAILED,
        }
    }
}

/// Retry policy for transient Brain failures (`CELL.UNAVAILABLE`, 429, transport).
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub base: Duration,
    pub max: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            attempts: 3,
            base: Duration::from_millis(250),
            max: Duration::from_secs(5),
        }
    }
}

/// Maps a terminal client error onto the run status it leaves behind.
pub fn status_for_error(e: &BrainClientError) -> &'static str {
    match (e, e.code()) {
        (BrainClientError::Cancelled, _) => status::CANCELLED,
        (_, Some(ErrorCode::EntitlementTammaAiRequired)) => status::ENTITLEMENT_REQUIRED,
        (_, Some(ErrorCode::WorkflowVersionRetired)) => status::RETIRED,
        (_, Some(ErrorCode::CellUnavailable)) => status::SUSPENDED,
        _ => status::FAILED,
    }
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone)]
pub struct RemoteRunDriver {
    brain: RemoteWorkflowBrain,
    store: Arc<BrainStore>,
    exec: Arc<dyn ExactCallExecutor>,
    cancel: CancellationToken,
    retry: RetryPolicy,
}

impl std::fmt::Debug for RemoteRunDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRunDriver")
            .field("brain", &self.brain)
            .finish_non_exhaustive()
    }
}

impl RemoteRunDriver {
    pub fn new(
        brain: RemoteWorkflowBrain,
        store: Arc<BrainStore>,
        exec: Arc<dyn ExactCallExecutor>,
        cancel: CancellationToken,
    ) -> Self {
        RemoteRunDriver {
            brain,
            store,
            exec,
            cancel,
            retry: RetryPolicy::default(),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// `POST /v1/workflows/start` and the root metadata row. The returned directive is the
    /// caller's to hand straight to [`RemoteRunDriver::drive`].
    pub async fn start(&self, req: &StartRunRequest) -> BrainResult<(StartRunResponse, bool)> {
        let resp = self.with_retries(|| self.brain.start_run(req)).await?;
        let inserted = self.store.insert_run(&NewRun {
            run_id: &resp.run_id,
            parent_run_id: None,
            depth: 0,
            workflow_id: &req.workflow_id,
            pack_version: &resp.pack_version,
            workflow_version: &resp.workflow_version,
            stage_id: &resp.directive.stage_id,
            step_seq: resp.directive.step_seq,
            run_token: &resp.run_token,
        })?;
        Ok((resp, inserted))
    }

    /// Drives a run (root or child) to a terminal outcome and records it.
    pub fn drive(
        &self,
        run_id: String,
        run_token: String,
        directive: StepDirective,
        depth: u8,
    ) -> BoxFut<'_, RunOutcome> {
        Box::pin(async move {
            let result = self.drive_inner(&run_id, run_token, directive, depth).await;
            match result {
                Ok(outcome) => outcome,
                Err(e) => {
                    let code = e.stable_code();
                    let st = status_for_error(&e);
                    let _ = self.store.update_run(
                        &run_id,
                        &RunUpdate {
                            status: Some(st),
                            last_error_code: Some(&code),
                            ..Default::default()
                        },
                    );
                    tracing::debug!(run_id = %run_id, error_code = %code, "brain run stopped");
                    if matches!(e, BrainClientError::Cancelled) {
                        RunOutcome::Cancelled
                    } else {
                        RunOutcome::Failed { code }
                    }
                }
            }
        })
    }

    async fn drive_inner(
        &self,
        run_id: &str,
        mut run_token: String,
        first: StepDirective,
        depth: u8,
    ) -> BrainResult<RunOutcome> {
        let is_triage = self
            .store
            .run(run_id)?
            .is_some_and(|r| r.workflow_id == DESKTOP_TRIAGE_WORKFLOW_ID);
        let mut decision = Decision::Execute(first);
        loop {
            if self.cancel.is_cancelled() {
                return Err(BrainClientError::Cancelled);
            }
            decision = match decision {
                Decision::Execute(directive) => {
                    let (seq, stage) = (directive.step_seq, directive.stage_id.clone());
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::RUNNING),
                            stage_id: Some(&stage),
                            step_seq: Some(seq),
                            run_token: Some(&run_token),
                            ..Default::default()
                        },
                    )?;
                    // `directive` is moved in and dropped inside; only the receipt returns.
                    let (receipt, unsupported, no_workspace) = self
                        .execute_step(run_id, depth, is_triage, directive)
                        .await?;
                    let resp = self
                        .next(NextStepRequest {
                            run_token: run_token.clone(),
                            step_seq: seq,
                            stage_id: stage,
                            receipt,
                        })
                        .await?;
                    if unsupported {
                        return Err(BrainClientError::RestrictionsUnenforced);
                    }
                    if no_workspace {
                        return Err(BrainClientError::NoWorkspace);
                    }
                    run_token = resp.run_token;
                    resp.decision
                }
                Decision::SpawnSubWorkflows(spawn) => {
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::AWAITING_CHILDREN),
                            stage_id: Some(&spawn.stage_id),
                            step_seq: Some(spawn.step_seq),
                            run_token: Some(&run_token),
                            ..Default::default()
                        },
                    )?;
                    let (seq, stage) = (spawn.step_seq, spawn.stage_id.clone());
                    let receipt = self.fan_out(run_id, depth, spawn).await?;
                    let resp = self
                        .next(NextStepRequest {
                            run_token: run_token.clone(),
                            step_seq: seq,
                            stage_id: stage,
                            receipt,
                        })
                        .await?;
                    run_token = resp.run_token;
                    resp.decision
                }
                Decision::Complete(summary) => {
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::COMPLETED),
                            run_token: Some(&run_token),
                            receipt_chain_hash: Some(&summary.receipt_chain_hash),
                            ..Default::default()
                        },
                    )?;
                    return Ok(RunOutcome::Completed {
                        run_token,
                        receipt_chain_hash: summary.receipt_chain_hash,
                    });
                }
                Decision::Escalate(e) => {
                    let message = clip(&e.message, 500);
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::ESCALATED),
                            stage_id: Some(&e.stage_id),
                            run_token: Some(&run_token),
                            escalation: Some((&e.reason_code, &message)),
                            ..Default::default()
                        },
                    )?;
                    return Ok(RunOutcome::Escalated {
                        run_token,
                        reason_code: e.reason_code,
                    });
                }
                Decision::Halt(h) => {
                    let message = clip(&h.message, 500);
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::HALTED),
                            run_token: Some(&run_token),
                            escalation: Some((h.code.as_str(), &message)),
                            ..Default::default()
                        },
                    )?;
                    return Ok(RunOutcome::Halted {
                        run_token,
                        code: h.code.as_str().to_owned(),
                    });
                }
            };
        }
    }

    /// Runs every child to a terminal state and builds the fan-in receipt.
    async fn fan_out(
        &self,
        parent_id: &str,
        depth: u8,
        spawn: SpawnSubWorkflows,
    ) -> BrainResult<StepReceipt> {
        if spawn.children.is_empty() || spawn.children.len() > limits::MAX_CHILD_SUMMARIES {
            return Err(BrainClientError::Protocol(format!(
                "spawn_sub_workflows must carry 1-{} children",
                limits::MAX_CHILD_SUMMARIES
            )));
        }
        let mut summaries = Vec::with_capacity(spawn.children.len());
        for child in spawn.children {
            if child.depth > limits::MAX_WORKFLOW_DEPTH || child.depth != depth.saturating_add(1) {
                return Err(BrainClientError::Protocol(format!(
                    "child depth {} is not allowed under depth {depth} (max {})",
                    child.depth,
                    limits::MAX_WORKFLOW_DEPTH
                )));
            }
            self.store.insert_run(&NewRun {
                run_id: &child.child_run_id,
                parent_run_id: Some(parent_id),
                depth: child.depth,
                workflow_id: &child.workflow_id,
                pack_version: &child.directive.pack_version,
                workflow_version: &child.directive.workflow_version,
                stage_id: &child.directive.stage_id,
                step_seq: child.directive.step_seq,
                run_token: &child.child_run_token,
            })?;
            let child_id = child.child_run_id;
            let outcome = self
                .drive(
                    child_id.clone(),
                    child.child_run_token,
                    child.directive,
                    child.depth,
                )
                .await;
            let (outcome, proof) = match outcome {
                RunOutcome::Completed { run_token, .. } => (ChildOutcome::Completed, run_token),
                RunOutcome::Escalated { run_token, .. } => (ChildOutcome::Escalated, run_token),
                RunOutcome::Halted { run_token, .. } => (ChildOutcome::Halted, run_token),
                RunOutcome::Cancelled => return Err(BrainClientError::Cancelled),
                RunOutcome::Failed { code } => {
                    if code == BrainClientError::RestrictionsUnenforced.stable_code() {
                        return Err(BrainClientError::RestrictionsUnenforced);
                    }
                    if code == BrainClientError::NoWorkspace.stable_code() {
                        return Err(BrainClientError::NoWorkspace);
                    }
                    return Err(BrainClientError::Protocol(format!(
                        "child run failed ({code})"
                    )));
                }
            };
            summaries.push(ChildRunSummary {
                child_run_id: child_id,
                outcome,
                completion_proof: proof,
            });
        }
        let status = if summaries
            .iter()
            .all(|s| s.outcome == ChildOutcome::Completed)
        {
            ReceiptStatus::Succeeded
        } else {
            ReceiptStatus::NeedsRevision
        };
        Ok(StepReceipt {
            status,
            documents: Vec::new(),
            tests_passed: None,
            lint_passed: None,
            review_approved: None,
            changed: None,
            notes: None,
            child_summaries: summaries,
            triage: None,
        })
    }

    /// Executes one directive's calls on a blocking thread. The directive is moved into that
    /// task and dropped there; the returned receipt carries digests only (and for
    /// `desktop-triage`, only closed stage/label fields).
    async fn execute_step(
        &self,
        run_id: &str,
        depth: u8,
        is_triage: bool,
        directive: StepDirective,
    ) -> BrainResult<(StepReceipt, bool, bool)> {
        let exec = self.exec.clone();
        let cancel = self.cancel.clone();
        let run_id = run_id.to_owned();
        let task = tokio::task::spawn_blocking(move || {
            let directive = directive;
            let stage_id = directive.stage_id.clone();
            let calls: Vec<ExactCall> = if directive.exact_calls.is_empty() {
                vec![default_turn(&directive)]
            } else {
                directive
                    .exact_calls
                    .iter()
                    .take(limits::MAX_EXACT_CALLS)
                    .cloned()
                    .collect()
            };
            let ctx = StepContext {
                run_id: &run_id,
                depth,
                directive: &directive,
                cancel: &cancel,
            };
            let mut outcomes = Vec::with_capacity(calls.len());
            for call in &calls {
                if cancel.is_cancelled() {
                    break;
                }
                let o = exec.execute(&ctx, call);
                let stop = o.status != CallStatus::Succeeded || o.review_approved == Some(false);
                outcomes.push(o);
                if stop {
                    break;
                }
            }
            let is_sync = directive.stage_id == "sync";
            drop(calls);
            drop(directive);
            let has_outcome_note = |code: &str| {
                outcomes.iter().any(|o| {
                    o.note.as_deref().and_then(crate::protocol::receipt_reason) == Some(code)
                })
            };
            let unsupported = has_outcome_note("provider_turn.restrictions_unenforced");
            let no_workspace = has_outcome_note("provider_turn.no_workspace")
                || has_outcome_note("verify_gate.no_workspace")
                || has_outcome_note("git_action.no_workspace");
            let mut receipt = if is_triage || is_desktop_triage_stage(&stage_id) {
                build_desktop_triage_receipt(&stage_id, outcomes)
            } else {
                build_receipt(outcomes)
            };
            if is_sync && receipt.changed.is_none() {
                receipt.changed = Some(false);
            }
            (receipt, unsupported, no_workspace, cancel.is_cancelled())
        });
        let (receipt, unsupported, no_workspace, cancelled) = task
            .await
            .map_err(|_| BrainClientError::Local("step executor task failed".into()))?;
        if cancelled {
            return Err(BrainClientError::Cancelled);
        }
        Ok((receipt, unsupported, no_workspace))
    }

    async fn next(&self, req: NextStepRequest) -> BrainResult<crate::protocol::NextStepResponse> {
        self.with_retries(|| self.brain.next_step(&req)).await
    }

    async fn cancellable<T, F>(&self, fut: F) -> BrainResult<T>
    where
        F: Future<Output = BrainResult<T>>,
    {
        tokio::select! {
            _ = self.cancel.cancelled() => Err(BrainClientError::Cancelled),
            r = fut => r,
        }
    }

    async fn with_retries<T, F, Fut>(&self, mut op: F) -> BrainResult<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = BrainResult<T>>,
    {
        let mut attempt = 0u32;
        loop {
            match self.cancellable(op()).await {
                Ok(v) => return Ok(v),
                Err(e) if e.is_transient() && attempt + 1 < self.retry.attempts.max(1) => {
                    attempt += 1;
                    let backoff = self
                        .retry
                        .base
                        .saturating_mul(1u32 << attempt.min(8))
                        .min(self.retry.max);
                    let wait = e
                        .retry_after_ms()
                        .map(Duration::from_millis)
                        .unwrap_or(backoff)
                        .min(self.retry.max);
                    tokio::select! {
                        _ = self.cancel.cancelled() => return Err(BrainClientError::Cancelled),
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_carry_digests_and_worst_status() {
        let receipt = build_receipt(vec![
            CallOutcome {
                artifacts: vec![Artifact {
                    kind: DocumentKind::Patch,
                    bytes: Zeroizing::new(b"fn main() {}".to_vec()),
                    summary: "patch".into(),
                }],
                tests_passed: Some(true),
                ..Default::default()
            },
            CallOutcome {
                status: CallStatus::NeedsRevision,
                tests_passed: Some(false),
                lint_passed: Some(true),
                ..Default::default()
            },
        ]);
        assert_eq!(receipt.status, ReceiptStatus::NeedsRevision);
        assert_eq!(receipt.tests_passed, Some(false));
        assert_eq!(receipt.lint_passed, Some(true));
        assert_eq!(receipt.documents.len(), 1);
        assert_eq!(receipt.documents[0].byte_len, 12);
        assert_eq!(receipt.documents[0].sha256.len(), 64);
        let wire = serde_json::to_string(&receipt).unwrap();
        assert!(!wire.contains("fn main"), "source never shipped");

        let blocked = build_receipt(vec![
            CallOutcome::failed("x"),
            CallOutcome::blocked("mcp_tool.not_approved"),
        ]);
        assert_eq!(blocked.status, ReceiptStatus::Blocked);
        assert!(blocked
            .notes
            .as_deref()
            .is_some_and(|n| n.contains("mcp_tool.not_approved")));
    }

    #[test]
    fn sync_receipt_carries_changed_bool_and_strips_paths() {
        let moved = build_receipt(vec![CallOutcome {
            status: CallStatus::Succeeded,
            changed: Some(true),
            ..Default::default()
        }]);
        let moved_json = serde_json::to_value(&moved).unwrap();
        assert_eq!(moved_json["status"], "succeeded");
        assert_eq!(moved_json["changed"], true);

        let same = build_receipt(vec![CallOutcome {
            status: CallStatus::Succeeded,
            changed: Some(false),
            ..Default::default()
        }]);
        let same_json = serde_json::to_value(&same).unwrap();
        assert_eq!(same_json["status"], "succeeded");
        assert_eq!(same_json["changed"], false);

        let conflict = build_receipt(vec![CallOutcome {
            status: CallStatus::Blocked,
            changed: Some(false),
            note: Some("git_action.sync_conflict".into()),
            ..Default::default()
        }]);
        let conflict_json = serde_json::to_value(&conflict).unwrap();
        assert_eq!(conflict_json["status"], "blocked");
        assert_eq!(conflict_json["changed"], false);
        assert_eq!(conflict_json["notes"], "git_action.sync_conflict");

        let noisy = build_receipt(vec![CallOutcome {
            status: CallStatus::Failed,
            changed: Some(false),
            note: Some("/home/alice/repo refs/heads/main src/lib.rs".into()),
            ..Default::default()
        }]);
        let noisy_json = serde_json::to_value(&noisy).unwrap();
        assert_eq!(noisy_json["changed"], false);
        assert_eq!(noisy_json["notes"], "step.failed");
        assert!(!noisy_json.to_string().contains("/home/alice"));

        let non_sync = build_receipt(vec![CallOutcome::default()]);
        let non_sync_json = serde_json::to_value(&non_sync).unwrap();
        assert!(non_sync_json.get("changed").is_none());
    }

    #[test]
    fn errors_map_to_graceful_states() {
        let api = |code| BrainClientError::Api {
            status: 400,
            code: Some(code),
            message: String::new(),
            retry_after_ms: None,
        };
        assert_eq!(
            status_for_error(&api(ErrorCode::EntitlementTammaAiRequired)),
            status::ENTITLEMENT_REQUIRED
        );
        assert_eq!(
            status_for_error(&api(ErrorCode::WorkflowVersionRetired)),
            status::RETIRED
        );
        assert_eq!(
            status_for_error(&api(ErrorCode::CellUnavailable)),
            status::SUSPENDED
        );
        assert_eq!(
            status_for_error(&BrainClientError::Cancelled),
            status::CANCELLED
        );
        assert_eq!(
            status_for_error(&BrainClientError::Transport("x".into())),
            status::FAILED
        );
    }
}
