//! `RemoteRunDriver`: drives one Brain run from `start` through the `next-step` loop until
//! `Complete` / `Escalate` / `Halt` / cancellation / error, recursing into child
//! sub-workflows.
//!
//! **Human waits (protocol v2).** An `await_human` decision pauses the run: its question or
//! approval goes into [`HumanWaits`] (memory only) where the Desktop, the daemon IPC or the
//! CLI read it and answer it. The answer is sent with `POST /v1/workflows/respond` and the run
//! carries on with the decision that comes back. While it waits, the driver reads the run's
//! events (`POST /v1/workflows/events`) so a wait the cell closed on its own (its timer
//! expired, or the run finished) stops the local wait too. The answer text is sent to
//! `respond` only: it is never stored, logged or put in a receipt.
//!
//! **Volatile-only directives.** A `StepDirective` lives in exactly one place: it is *moved*
//! into the blocking task that executes its `ExactCall`s, and dropped there as soon as the
//! compact [`StepReceipt`] is built — before the next `next-step` request is even sent. Only
//! opaque metadata (`run_id`, stage, step sequence, the AEAD `run_token`, status codes) is
//! written to [`BrainStore`]. Nothing here logs directive content.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::oneshot;

use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use tamma_core::roles::CanonicalRole;

use crate::client::RemoteWorkflowBrain;
use crate::device::sha256_hex;
use crate::error::{BrainClientError, BrainResult};
use crate::fill::{
    extract_fill_string, extract_questions_from, fill_json_params, fill_question,
    render_fill_template, LocalStageOutput, MAX_FILLED_BRIEF_CHARS, MAX_FILLED_PARAM_CHARS,
};
use crate::protocol::{
    event_kind, is_delivery_action, limits, ActionOutcome, AfterCallStatus, AnsweredBy,
    AwaitHumanDirective, CallResult, ChildOutcome, ChildRunSummary, Decision, DocumentKind,
    DocumentSummary, ErrorCode, ExactCall, ForEachOnError, ForEachSpec, HaltCode, HaltReason,
    HumanWaitKind, ItemOutcome, ItemStatus, NextFlowOffer, NextStepRequest, NextStepResponse,
    ReceiptStatus, ReportValue, RespondRequest, ReviewVotes, Role, RunEventsRequest,
    SpawnSubWorkflows, StagePromptPart, StartRunRequest, StartRunResponse, StepDirective,
    StepReceipt, SubWorkflowSpawn, TriageReceipt, WaitOption, MAX_SEATS, PROMPT_TEMPLATE_INVALID,
};
use crate::store::{status, BrainStore, NewRun, RunUpdate};
use crate::triage::{
    build_desktop_triage_receipt, is_desktop_triage_stage, DESKTOP_TRIAGE_WORKFLOW_ID,
};

mod engine8;
use engine8::{append_to_brief, Engine8};

/// Everything an executor may read while running one step. Borrowed: it cannot outlive the
/// step, so directive content cannot be retained by an executor through this view.
#[derive(Debug)]
pub struct StepContext<'a> {
    pub run_id: &'a str,
    pub depth: u8,
    pub directive: &'a StepDirective,
    pub cancel: &'a CancellationToken,
}

/// Engine 8: one saved step output: the stage and step whose turn saved it, and the role the
/// turn ran as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedRow {
    pub stage_id: String,
    pub step_seq: u32,
    pub role: String,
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

/// The note of a call that did not run because Tamma is stopping: the step runs again after
/// the restart, so the driver sends no receipt for it and the run stops as at any shutdown.
pub const STOPPING: &str = "daemon.stopping";

/// What one executed call reports back.
#[derive(Debug, Default)]
pub struct CallOutcome {
    pub status: CallStatus,
    pub artifacts: Vec<Artifact>,
    pub tests_passed: Option<bool>,
    pub lint_passed: Option<bool>,
    pub review_approved: Option<bool>,
    /// Sync stage: `Some(true)` when syncing moved the branch head or the base the run is checked
    /// against, `Some(false)` otherwise.
    pub changed: Option<bool>,
    /// Short machine reason (e.g. `git_action.requires_approval`), never content.
    pub note: Option<String>,
    /// Local-only diagnostic detail (e.g. which unknown allowlist entry or unavailable matrix
    /// action blocked the step). Never serialized into a [`StepReceipt`] sent to the Brain.
    pub local_detail: Option<String>,
    /// Closed-vocabulary triage report for `desktop-triage` steps.
    pub triage: Option<TriageReceipt>,
    /// Delivery actions (`push`, `open_pull_request`, `merge`): what happened to the action.
    /// When unset, the driver derives it from `status` and `note` (see
    /// [`derive_action_outcome`]).
    pub action_outcome: Option<ActionOutcome>,
    /// `file_issue`: the issue filed or reused.
    pub filed_issue: Option<crate::protocol::FiledIssue>,
    /// A provider turn: the role the hub admitted it as (see
    /// [`crate::protocol::StepReceipt::executed_role`]). `None` for every other call, and for
    /// a turn no account ran: refused before admission, or every ranked account failed or ran
    /// out, so no role was admitted.
    pub executed_role: Option<crate::protocol::CanonicalRole>,
    /// Closed-vocabulary step outcome key for declarative `routes`.
    pub result: Option<String>,
    /// Engine 8: closed structured step report (`{name: value}`, never free text).
    pub report: std::collections::BTreeMap<String, crate::protocol::ReportValue>,
}

impl CallOutcome {
    pub fn blocked(note: impl Into<String>) -> Self {
        CallOutcome {
            status: CallStatus::Blocked,
            note: Some(note.into()),
            ..Default::default()
        }
    }

    pub fn blocked_with_detail(note: impl Into<String>, detail: impl Into<String>) -> Self {
        CallOutcome {
            status: CallStatus::Blocked,
            note: Some(note.into()),
            local_detail: Some(detail.into()),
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

/// Local-only plan or proposal evidence attached to a [`PendingHuman`] wait so the person can
/// review the exact plan/targets/commands before approving. Never sent to the Brain server.
#[derive(Clone, PartialEq, Eq)]
pub struct WaitPlanEvidence {
    pub stage_id: String,
    /// Full plan/proposal text (secrets redacted; never truncated by `PendingHuman`).
    pub body: String,
    /// Lowercase 64-hex SHA-256 digest of the local step output shown to the person.
    pub sha256: String,
    /// True if the stored local step output was truncated when persisted.
    pub truncated: bool,
    /// True when local step output existed but failed integrity verification (e.g., stored
    /// digest disagreed with the untruncated text). Distinct from genuinely absent evidence so
    /// approvals fail closed instead of downgrading to an unbound grant.
    pub invalid: bool,
}

impl std::fmt::Debug for WaitPlanEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaitPlanEvidence")
            .field("stage_id", &self.stage_id)
            .field("body_len", &self.body.len())
            .field("sha256", &self.sha256)
            .field("truncated", &self.truncated)
            .field("invalid", &self.invalid)
            .finish()
    }
}

/// Exact approval binding captured when the person explicitly approves a human wait
/// (`answered_by == AnsweredBy::User`, and [`PendingHuman::records_approval`] of the choice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedWaitBinding {
    pub action_key: Option<String>,
    pub binds: Option<String>,
    pub plan_stage_id: Option<String>,
    pub plan_sha256: Option<String>,
    pub plan_truncated: bool,
    pub plan_invalid: bool,
}

/// One local target supplied to [`ExactCallExecutor::execute_for_target`] during an Engine 7
/// `for_each` step. Local only: target text and prior outcomes never leave the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForEachTarget<'a> {
    /// Wire target identifier (`target-0..N`).
    pub id: &'a str,
    /// Zero-based index in the original target list.
    pub index: usize,
    /// Total number of targets in the original list.
    pub total: usize,
    /// Local target text extracted from `from_stage`'s local output.
    pub value: &'a str,
    /// Recorded outcomes for this target from earlier `for_each` stages in the same run
    /// (`(stage_id, item_outcome)`), so a later stage (including an undo stage) knows what
    /// happened to each target without inferring undo from stage names.
    pub prior_outcomes: &'a [(String, ItemOutcome)],
}

/// Result of looking up the local target list for a `for_each` step (`from_stage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForEachTargetSource {
    /// Untruncated, verified target list (may be empty, in which case `"items": []` is reported).
    Targets(Vec<String>),
    /// Earlier stage output was not found for this run.
    Missing,
    /// Earlier stage output was truncated or failed local integrity verification.
    Truncated,
}

/// Extracts an ordered list of local target items from a completed earlier stage's output text.
///
/// Supports:
/// - JSON object with `"targets"` or `"items"` array (raw or inside a fenced ```` ```json ```` block)
/// - Top-level JSON array (raw or inside a fenced ```` ```json ```` block)
/// - Markdown bullet (`- `, `* `) or numbered (`1. `) list lines
///
/// Returns an empty `Vec` when no targets are present (which Engine 7 reports as `"items": []`).
pub fn parse_for_each_targets(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let json_candidate = extract_fenced_json(trimmed).unwrap_or(trimmed);
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_candidate) {
        let arr = val
            .as_array()
            .or_else(|| val.get("targets").and_then(serde_json::Value::as_array))
            .or_else(|| val.get("items").and_then(serde_json::Value::as_array));
        if let Some(arr) = arr {
            return arr
                .iter()
                .filter_map(|item| match item {
                    serde_json::Value::String(s) => {
                        let s = s.trim();
                        (!s.is_empty()).then(|| s.to_owned())
                    }
                    serde_json::Value::Null => None,
                    other => Some(other.to_string()),
                })
                .collect();
        }
    }
    let mut out = Vec::new();
    for line in trimmed.lines() {
        let l = line.trim();
        let body = l
            .strip_prefix("- ")
            .or_else(|| l.strip_prefix("* "))
            .or_else(|| {
                let digits = l.bytes().take_while(|b| b.is_ascii_digit()).count();
                (digits > 0)
                    .then(|| {
                        l[digits..]
                            .strip_prefix(". ")
                            .or_else(|| l[digits..].strip_prefix(") "))
                    })
                    .flatten()
            });
        if let Some(item) = body.map(str::trim).filter(|s| !s.is_empty()) {
            out.push(item.to_owned());
        }
    }
    out
}

fn extract_fenced_json(text: &str) -> Option<&str> {
    for marker in ["```json", "```JSON", "```"] {
        if let Some(start) = text.find(marker) {
            let rest = &text[start + marker.len()..];
            let rest = rest.strip_prefix('\r').unwrap_or(rest);
            let rest = rest.strip_prefix('\n').unwrap_or(rest);
            if let Some(end) = rest.find("```") {
                let body = rest[..end].trim();
                if body.starts_with('[') || body.starts_with('{') {
                    return Some(body);
                }
            }
        }
    }
    None
}

/// Outcome of executing one seat in an Engine 10 multi-seat review step (`StepDirective.seats`).
#[derive(Debug)]
pub enum SeatReviewOutcome {
    /// Seat ran on an independent (non-author) provider and cast a clear verdict.
    Voted {
        approved: bool,
        outcome: CallOutcome,
    },
    /// Seat could not be filled by a non-author provider, failed/suspended without a verdict,
    /// or returned a missing/malformed verdict: counts as `undecided`.
    Undecided { outcome: CallOutcome },
    /// Fatal local error that must abort the step instead of counting as `undecided` (e.g.,
    /// `provider_turn.restrictions_unenforced`, `provider_turn.no_workspace`, `STOPPING`,
    /// governance denial, or invalid `reads_stages`).
    Aborted(CallOutcome),
}

/// Executes governed `ExactCall`s locally. Implementations are synchronous and run on a
/// blocking thread; they must honour `ctx.cancel` cooperatively and must never persist or
/// log `ctx.directive` content.
pub trait ExactCallExecutor: Send + Sync + 'static {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome;

    /// Runs `call` (a provider turn that already ran for this step) once more, only to correct
    /// `previous_reply`: `ctx`'s brief says what was wrong with it. The step's work is done, so
    /// the turn must be unable to repeat it: it gets no tool that can change anything. `None`
    /// when this executor cannot correct the call's reply without repeating its work.
    ///
    /// By default the turn runs with no tools at all.
    fn correct_reply(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        _previous_reply: &str,
    ) -> Option<CallOutcome> {
        let mut call = call.clone();
        let ExactCall::ProviderTurn {
            allowed_tools,
            skill,
            ..
        } = &mut call
        else {
            return None;
        };
        allowed_tools.clear();
        *skill = None;
        Some(self.execute(ctx, &call))
    }

    /// The hash of a saved output as a receipt of `run_id` may carry it. `sha256` is the output's
    /// own hash, which never leaves this computer: this one is of it under a random key that is
    /// kept here with the run. Equal for equal `sha256` within a run, also after a restart. `None`
    /// when there is no such key: a step that needs the hash fails then.
    fn sent_hash(&self, _run_id: &str, _sha256: &str) -> Option<String> {
        None
    }

    /// Whether `held`, a hash the cell sent back in `run_id`, is of the output whose own hash is
    /// `own`. Besides [`Self::sent_hash`] that is `own` itself: a run from before that hash sent it.
    fn is_held_hash(&self, run_id: &str, own: &str, held: &str) -> bool {
        held == own || self.sent_hash(run_id, own).as_deref() == Some(held)
    }

    /// The step at `stage_id` does not run, because its flow declares an output that cannot work.
    /// The person is told that the flow is at fault, not their project.
    fn on_output_refused(
        &self,
        _run_id: &str,
        _stage_id: &str,
        _why: &crate::step_output::Refused,
    ) {
    }

    /// Drops the output saved as `row` in `run_id`, and every copy of it: it did not fit what its
    /// step declares, so no later step may read it.
    fn drop_step_output(&self, _run_id: &str, _row: &SavedRow) {}

    /// Executes one seat of an Engine 10 multi-seat review step (`StepDirective.seats`) with
    /// strict cross-provider author exclusion: no seat may use a provider that produced the
    /// work in this run; a seat that cannot be filled that way returns
    /// [`SeatReviewOutcome::Undecided`].
    fn execute_seat_review(
        &self,
        ctx: &StepContext<'_>,
        _seat_role: CanonicalRole,
        _seat_index: usize,
        call: &ExactCall,
    ) -> SeatReviewOutcome {
        let o = self.execute(ctx, call);
        let note = o.note.as_deref();
        if note == Some(STOPPING)
            || matches!(
                note.and_then(crate::protocol::receipt_reason),
                Some(
                    "provider_turn.restrictions_unenforced"
                        | "provider_turn.no_workspace"
                        | "governance.denied"
                        | "inputs.invalid_reads_stages"
                        | "inputs.stage_missing"
                        | "inputs.stage_truncated"
                )
            )
        {
            return SeatReviewOutcome::Aborted(o);
        }
        if o.status == CallStatus::Succeeded {
            if let Some(approved) = o.review_approved {
                return SeatReviewOutcome::Voted {
                    approved,
                    outcome: o,
                };
            }
        }
        SeatReviewOutcome::Undecided { outcome: o }
    }

    /// Finalizes local review state after every seat in a multi-seat review panel has finished
    /// and the panel pass rule has determined `passed`. Returning `Err(reason)` fails closed so
    /// a panel whose local output could not be saved never approves delivery.
    fn finish_seat_review(
        &self,
        _ctx: &StepContext<'_>,
        _passed: bool,
        _votes: ReviewVotes,
    ) -> Result<(), &'static str> {
        Ok(())
    }

    /// Executes one call for a specific target during an Engine 7 `for_each` step.
    /// Defaults to [`ExactCallExecutor::execute`] for simple/mock executors.
    fn execute_for_target(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        _target: &ForEachTarget<'_>,
    ) -> CallOutcome {
        self.execute(ctx, call)
    }

    /// Loads the local target list for a `for_each` step from `from_stage`'s completed output.
    /// Defaults to [`ForEachTargetSource::Missing`] (fail closed).
    fn for_each_targets(&self, _run_id: &str, _from_stage: &str) -> ForEachTargetSource {
        ForEachTargetSource::Missing
    }

    /// Validates that every call in a `for_each` step supports per-target execution BEFORE
    /// running `target-0`. Return `Some(closed_reason_code)` to fail closed with zero side effects.
    fn preflight_for_each_calls(
        &self,
        _ctx: &StepContext<'_>,
        _calls: &[ExactCall],
    ) -> Option<&'static str> {
        None
    }

    /// Loads an earlier completed stage's local untruncated output for Engine 9 `calls_and_fill`
    /// (`brief_fill`, `question_fill`, `questions_from`, `reads_stages` on waits, and
    /// `tracker_action.params`). Defaults to [`LocalStageOutput::Missing`] (fail closed).
    fn local_stage_output(&self, _run_id: &str, _stage_id: &str) -> LocalStageOutput {
        LocalStageOutput::Missing
    }

    /// Engine 8: the output a step's turn saved in `run_id`, exactly that row (not the newest
    /// output of its stage). Defaults to [`LocalStageOutput::Missing`] (fail closed).
    fn saved_step_output(&self, _run_id: &str, _row: &SavedRow) -> LocalStageOutput {
        LocalStageOutput::Missing
    }

    /// Engine 8: keeps, with the run's saved outputs, that hash `name` in `run_id` is of the
    /// output saved as `row`, so a later `match` step or a gate's `binds` finds it after a
    /// restart. A later lock of the same name replaces the earlier one. It is kept right after
    /// the turn, before the step's later calls; [`Self::settle_hash_lock`] says how the step
    /// ended. Fails closed by default (the step then stops with `hash_missing`).
    fn keep_hash_lock(&self, _run_id: &str, _name: &str, _row: &SavedRow) -> BrainResult<()> {
        Err(BrainClientError::Local(
            "cannot keep a hash lock without an attached workflow store".into(),
        ))
    }

    /// The step that locked `name` ended. When it did not succeed, the name is again of what it
    /// was of before that step: a failed step locks nothing.
    fn settle_hash_lock(&self, _run_id: &str, _name: &str, _succeeded: bool) -> BrainResult<()> {
        Ok(())
    }

    /// Run `run_id` ended: its hash locks are of no more use.
    fn drop_hash_locks(&self, _run_id: &str) {}

    /// The saved output hash `name` in `run_id` is of (see [`Self::keep_hash_lock`]).
    /// Defaults to `None` (fail closed: `hash_missing`).
    fn hash_lock(&self, _run_id: &str, _name: &str) -> Option<SavedRow> {
        None
    }

    /// Persists the person's free-text answer locally when a wait declares
    /// `answer_stays_local: true`, so later stages can read it on-device without the text ever
    /// crossing `/v1/workflows/respond`. Fails closed by default unless overridden by an
    /// executor backed by local persistence (such as `DaemonExecutor`).
    fn on_local_wait_answer(
        &self,
        _run_id: &str,
        _stage_id: &str,
        _wait_id: &str,
        _choice: &str,
        _answer: &str,
    ) -> BrainResult<()> {
        Err(BrainClientError::Local(
            "answer_stays_local requires a local workflow store to persist the answer".into(),
        ))
    }

    /// Whether this executor drives a whole child run of `workflow_id` itself
    /// (`desktop-coding` under an issue cycle: Desktop measures what the flow trusts).
    fn takes_child(&self, _workflow_id: &str) -> bool {
        false
    }

    /// Text this computer shows under the Brain's question when the run waits for the person
    /// (for example which done checks a delivery failed). Local only: never sent to the Brain.
    fn wait_note(&self, _wait: &AwaitHumanDirective) -> Option<String> {
        None
    }

    /// Local-only plan/proposal evidence to display in the approval card for `wait` and bind its
    /// approval to via SHA-256. Never sent to the Brain server.
    fn wait_plan_evidence(
        &self,
        _run_id: &str,
        _wait: &AwaitHumanDirective,
    ) -> Option<WaitPlanEvidence> {
        None
    }

    /// Called once when the person explicitly approves an `action_approval` human wait in this
    /// run (see [`Self::on_wait_approved`]). Implementations may grant
    /// a single-use approval for that exact action so the person is not asked twice.
    fn on_action_approved(&self, _run_id: &str, _action_key: &str) {}

    /// Called once when the person explicitly approves an `action_approval` or `plan_decision`
    /// human wait (`answered_by == AnsweredBy::User`, and an option marked `approves`, or
    /// `approve` where none is: [`PendingHuman::records_approval`]), carrying the exact
    /// plan hash that was shown so a later changed target or command re-asks.
    fn on_wait_approved(&self, run_id: &str, binding: &ApprovedWaitBinding) {
        if let Some(action_key) = binding.action_key.as_deref() {
            self.on_action_approved(run_id, action_key);
        }
    }

    /// Drives a child run it takes to its end (blocking) and returns how it ended with its
    /// final token as the completion proof. The directive is moved in and dropped there.
    fn run_child(
        &self,
        _parent_run_id: &str,
        _child: SubWorkflowSpawn,
        _cancel: &CancellationToken,
    ) -> BrainResult<ChildRun> {
        Err(BrainClientError::Protocol(
            "child runs are driven here".into(),
        ))
    }

    /// Copies requested parent stage outputs (`reads_stages`) and parent fixed inputs into a
    /// child run's local storage before the child's first step executes.
    fn prepare_child_inputs(
        &self,
        _parent_run_id: &str,
        _child_run_id: &str,
        _reads_stages: &[String],
        _parent_inputs: &BTreeMap<String, ReportValue>,
    ) {
    }

    /// Reads the final local step result (including `status`, `summary`, and `open_questions`)
    /// recorded by a finished child run.
    fn child_final_result(&self, _child_run_id: &str) -> Option<ChildStepResult> {
        None
    }

    /// Records the child sub-workflow's final step result(s) as the parent calling stage's local
    /// output so later parent steps listing `stage_id` in `reads_stages` receive the child's
    /// `status`, `summary`, `data` (including `open_questions`), and `files`.
    fn record_child_fan_in(
        &self,
        _parent_run_id: &str,
        _stage_id: &str,
        _step_seq: u32,
        _results: &[ChildStepResult],
    ) {
    }
}

/// Local-only final step result of a completed child sub-workflow, propagated back to the
/// parent run's calling stage for `reads_stages` without crossing the Brain wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildStepResult {
    pub child_run_id: String,
    /// Final step status (`"done"`, `"needs_revision"`, `"blocked"`, `"failed"`), if structured.
    pub status: Option<String>,
    /// Short local summary of how the child ended (never sent to Brain).
    pub summary: Option<String>,
    /// Full local JSON (or text) output of the child's final step.
    pub raw_output: String,
    /// Any `data.open_questions` emitted by the child to carry forward to the parent's next step.
    pub open_questions: Vec<String>,
}

/// How a child run an executor drove ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildRun {
    pub outcome: ChildOutcome,
    pub completion_proof: String,
    /// True when the child stopped because the person chose to cancel it (`status::CANCELLED`),
    /// while still reporting `ChildOutcome::Halted` on the Brain wire so the parent cell can
    /// propagate `HaltCode::Cancelled`.
    pub cancelled: bool,
}

/// The call executed when a directive carries no `exact_calls`: one role turn.
pub fn default_turn(d: &StepDirective) -> ExactCall {
    ExactCall::ProviderTurn {
        role: d.role,
        tier: d.recommended_tier,
        allowed_tools: Vec::new(),
        max_turns: None,
        timeout_ms: None,
        skill: None,
    }
}

/// Formats an escalation message for the person, giving plain-language headlines for undo
/// outcomes (`failed_and_undone` and `undo_failed`) while preserving bounded state details.
pub fn format_escalation_message(reason_code: &str, raw_message: &str) -> String {
    let detail = clip(raw_message.trim(), 500);
    let headline = match reason_code {
        "failed_and_undone" => Some("It failed and was undone."),
        "undo_failed" => Some("It failed, and the undo failed too."),
        _ => None,
    };
    match headline {
        Some(head) if detail.is_empty() || detail.eq_ignore_ascii_case(head) => head.to_owned(),
        Some(head)
            if detail
                .to_ascii_lowercase()
                .starts_with(&head.trim_end_matches('.').to_ascii_lowercase()) =>
        {
            detail
        }
        Some(head) => clip(&format!("{head} {detail}"), 500),
        None => detail,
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

/// The note of a `commit` that found nothing to commit.
const NOTHING_TO_COMMIT: &str = "git_action.nothing_to_commit";

/// Whether `outcome` of `call` is [`ActionOutcome::NothingToDo`] for this step: Tamma's own commit
/// found nothing to commit, and the step takes that outcome. A model's reply has no say in it.
pub fn is_nothing_to_do(
    directive: &StepDirective,
    call: &ExactCall,
    outcome: &CallOutcome,
) -> bool {
    matches!(call, ExactCall::GitAction { action_key, .. } if action_key == "commit")
        && outcome.note.as_deref() == Some(NOTHING_TO_COMMIT)
        && directive.accepts_action_outcome(ActionOutcome::NothingToDo)
}

/// The outcome a delivery action reports when its executor did not set one: ran → `done`,
/// waiting for approval → `needs_approval`, refused → `denied`. A failed or unfinished action
/// reports none (the receipt status says it failed).
pub fn derive_action_outcome(o: &CallOutcome) -> Option<ActionOutcome> {
    if let Some(a) = o.action_outcome {
        return Some(a);
    }
    match o.status {
        CallStatus::Succeeded => Some(ActionOutcome::Done),
        CallStatus::Blocked
            if o.note.as_deref().and_then(crate::protocol::receipt_reason)
                == Some("git_action.requires_approval") =>
        {
            Some(ActionOutcome::NeedsApproval)
        }
        CallStatus::Blocked => Some(ActionOutcome::Denied),
        CallStatus::NeedsRevision | CallStatus::Failed => None,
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
    let mut filed_issue = None;
    // The last AI turn's admitted role: a step's calls run in order, so a later turn (a
    // retry, or the turn after a check) is the one whose role the step ends on.
    let mut executed_role = None;
    let mut result = None;
    let mut report = std::collections::BTreeMap::new();
    for o in outcomes {
        executed_role = o.executed_role.or(executed_role);
        if o.result.is_some() {
            result = o.result;
        }
        for (k, v) in o.report {
            if report.len() >= crate::protocol::MAX_REPORT_FIELDS && !report.contains_key(&k) {
                break;
            }
            if crate::protocol::is_valid_report_key(&k) && v.is_valid() {
                report.insert(k, v);
            }
        }
        if o.status == CallStatus::Succeeded {
            filed_issue = o.filed_issue.clone().or(filed_issue);
        }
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
        action_outcome: None,
        action_key: None,
        requirements: None,
        debug: None,
        coding: None,
        review_issues: None,
        filed_issue,
        executed_role,
        acceptance: None,
        result,
        report,
        hashes: std::collections::BTreeMap::new(),
        items: None,
        calls: None,
        reason_code: None,
        votes: None,
        targets: None,
    }
}

/// Per-stage execution history kept in memory for the duration of a single driven run so
/// later `for_each` stages (whether another forward stage or an undo stage whose `from_stage`
/// is the listing stage or an earlier `for_each` stage itself) preserve original target order,
/// detect `plan_changed` target-list mutations, and pass each target's prior recorded outcomes
/// locally to the agent without inferring undo from stage names.
#[derive(Debug, Default, Clone)]
struct ForEachStageHistory {
    original_count: usize,
    /// Length-prefixed SHA-256 of the exact ordered original target list.
    targets_digest: String,
    /// Listing stage that originally produced `original_targets`.
    source_listing_stage: String,
    /// True when this history entry is keyed by an earlier `for_each` stage's own `stage_id`
    /// (rather than the listing stage). `DaemonExecutor` persists each provider turn's output
    /// under the `for_each` stage id, so referencing that stage as `from_stage` reads and
    /// validates `source_listing_stage` directly rather than parsing the earlier `for_each`
    /// stage's provider response as a target list.
    is_for_each_stage_alias: bool,
    /// Per-target prior outcomes recorded by earlier `for_each` stages (`index -> [(stage_id, ItemOutcome)]`).
    prior_outcomes_by_index: Vec<Vec<(String, ItemOutcome)>>,
}

fn hash_target_list(targets: &[String]) -> String {
    let mut buf = format!("targets:{}:", targets.len());
    for t in targets {
        buf.push_str(&format!("{}:{t};", t.len()));
    }
    sha256_hex(buf.as_bytes())
}

/// The one automatic answer a plain approval with a deadline takes: the cell's decline
/// (`CatalogFlowPolicy.ChoiceDecline`), exactly as the option is named.
const DECLINE_CHOICE: &str = "decline";

/// Choices that reject, cancel, defer, or request edits to a bound plan, by name. Only for a wait
/// with no option marked `approves` (a server or a flow from before the mark): these stay
/// permitted when local bound-plan evidence is missing, truncated, or mismatched.
fn is_plan_rejection_choice(choice: &str) -> bool {
    matches!(
        choice.to_ascii_lowercase().as_str(),
        "reject"
            | "no"
            | "cancel"
            | "abort"
            | "stop"
            | "edit"
            | "change"
            | "deny"
            | "ask-later"
            | "ask_later"
    )
}

/// Fills `directive.brief_fill` and every `ExactCall::TrackerAction { params: Some(_) }` in
/// `calls` locally on-device before any call executes. Shared by `execute_step`,
/// `execute_seats_step`, and `execute_for_each_step`.
///
/// Engine 13 (`stage_prompts`): validates `directive.prompt` against the wire
/// `directive.compiled_brief` byte-for-byte BEFORE applying `brief_fill`; if `brief_fill` runs,
/// updates ONLY the `step` part inside `directive.prompt` so `role`/`action` parts stay intact.
///
/// `snapshot` is a stage's saved output already read (an engine 8 `match` step's locked output,
/// exactly as it was hashed): the fill uses those bytes and never reads that stage again.
fn fill_step_brief_and_params(
    exec: &dyn ExactCallExecutor,
    run_id: &str,
    run_inputs: &BTreeMap<String, ReportValue>,
    directive: &mut StepDirective,
    calls: &mut [ExactCall],
    snapshot: Option<(String, LocalStageOutput)>,
) -> Result<(), &'static str> {
    if let Some(prompt) = directive.prompt.as_ref() {
        if prompt.validate(&directive.compiled_brief).is_err() {
            return Err(PROMPT_TEMPLATE_INVALID);
        }
    }
    let mut stage_cache: HashMap<String, LocalStageOutput> = snapshot.into_iter().collect();
    let mut lookup_stage = |stage: &str| -> LocalStageOutput {
        stage_cache
            .entry(stage.to_owned())
            .or_insert_with(|| exec.local_stage_output(run_id, stage))
            .clone()
    };
    if let Some(bf) = directive.brief_fill.as_ref() {
        let Some(tmpl) = extract_fill_string(bf) else {
            return Err("missing_stage_output");
        };
        let filled =
            render_fill_template(tmpl, run_inputs, &mut lookup_stage, MAX_FILLED_BRIEF_CHARS)
                .map_err(crate::fill::FillError::reason_code)?;
        directive.compiled_brief = filled.clone();
        if let Some(prompt) = directive.prompt.as_mut() {
            for part in &mut prompt.parts {
                if let StagePromptPart::Step { text } = part {
                    *text = filled.clone();
                }
            }
        }
    }
    for call in calls {
        if let ExactCall::TrackerAction {
            params: Some(p), ..
        } = call
        {
            let filled = fill_json_params(p, run_inputs, &mut lookup_stage, MAX_FILLED_PARAM_CHARS)
                .map_err(crate::fill::FillError::reason_code)?;
            *p = filled;
        }
    }
    Ok(())
}

fn classify_after_call(o: &CallOutcome) -> AfterCallStatus {
    let note = o.note.as_deref().unwrap_or("");
    if note == "cancelled"
        || note == "interrupted"
        || note == STOPPING
        || note == "timed_out"
        || note.contains("timeout")
        || note == "unreachable"
        || note == "unknown_state"
    {
        return AfterCallStatus::Unknown;
    }
    if o.action_outcome == Some(ActionOutcome::NeedsApproval)
        || note.ends_with(".requires_approval")
    {
        return AfterCallStatus::NeedsApproval;
    }
    if o.action_outcome == Some(ActionOutcome::Denied)
        || note == "governance.denied"
        || note == "approval_denied"
        || note.ends_with(".denied")
    {
        return AfterCallStatus::Denied;
    }
    match o.status {
        CallStatus::Succeeded => AfterCallStatus::Done,
        CallStatus::Blocked => AfterCallStatus::Denied,
        CallStatus::Failed | CallStatus::NeedsRevision => AfterCallStatus::Failed,
    }
}

fn empty_failed_receipt(
    reason_code: Option<String>,
    calls: Option<Vec<CallResult>>,
) -> StepReceipt {
    StepReceipt {
        status: ReceiptStatus::Failed,
        documents: Vec::new(),
        tests_passed: None,
        lint_passed: None,
        review_approved: None,
        changed: None,
        notes: None,
        child_summaries: Vec::new(),
        triage: None,
        action_outcome: None,
        action_key: None,
        requirements: None,
        debug: None,
        coding: None,
        review_issues: None,
        filed_issue: None,
        executed_role: None,
        acceptance: None,
        result: None,
        report: BTreeMap::new(),
        hashes: BTreeMap::new(),
        items: None,
        calls,
        reason_code,
        votes: None,
        targets: None,
    }
}

fn classify_for_each_failure(outcomes: &[CallOutcome]) -> (ItemStatus, &'static str) {
    for o in outcomes.iter().rev() {
        let note = o.note.as_deref().unwrap_or("");
        if note == "cancelled" || note.ends_with(".cancelled") {
            return (ItemStatus::Unknown, "cancelled");
        }
        if note == "interrupted" || note == STOPPING || note.ends_with(".interrupted") {
            return (ItemStatus::Unknown, "interrupted");
        }
        if note == "timed_out" || note.contains("timeout") || note.ends_with(".timed_out") {
            return (ItemStatus::Unknown, "timed_out");
        }
        if note == "unreachable" || note.ends_with(".unreachable") {
            return (ItemStatus::Unknown, "unreachable");
        }
        if note == "unknown_state" {
            return (ItemStatus::Unknown, "unknown_state");
        }
        if note == "plan_changed" {
            return (ItemStatus::Failed, "plan_changed");
        }
        if note == "approval_denied" || o.action_outcome == Some(ActionOutcome::Denied) {
            return (ItemStatus::Failed, "approval_denied");
        }
        if note == "governance.denied"
            || note.ends_with(".requires_approval")
            || o.status == CallStatus::Blocked
        {
            return (ItemStatus::Failed, "governance_denied");
        }
    }
    (ItemStatus::Failed, "failed")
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
    /// A step did not run because Tamma is stopping: left as at a hard stop.
    Interrupted,
    Failed {
        code: String,
    },
}

impl RunOutcome {
    pub fn status(&self) -> &'static str {
        match self {
            RunOutcome::Completed { .. } => status::COMPLETED,
            RunOutcome::Escalated { .. } => status::ESCALATED,
            RunOutcome::Halted { code, .. } if code == HaltCode::Cancelled.as_str() => {
                status::CANCELLED
            }
            RunOutcome::Halted { .. } => status::HALTED,
            RunOutcome::Cancelled => status::CANCELLED,
            RunOutcome::Interrupted => status::INTERRUPTED,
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
        (BrainClientError::Stopping, _) => status::INTERRUPTED,
        (_, Some(ErrorCode::EntitlementTammaAiRequired)) => status::ENTITLEMENT_REQUIRED,
        (_, Some(ErrorCode::WorkflowVersionRetired)) => status::RETIRED,
        (_, Some(ErrorCode::CellUnavailable)) => status::SUSPENDED,
        _ => status::FAILED,
    }
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How often a paused run reads its events by default.
pub const DEFAULT_EVENT_POLL: Duration = Duration::from_secs(15);

/// Wire ids (`wait_id`, option ids, stage ids, codes): 1-128 of `A-Z a-z 0-9 - _ . :`.
pub(crate) fn is_wire_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= limits::MAX_ID_CHARS
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn clip_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect()
}

/// Bound for the text this computer adds under a wait's question ([`ExactCallExecutor::wait_note`]).
const MAX_LOCAL_NOTE_CHARS: usize = 4_000;

fn is_false(v: &bool) -> bool {
    !*v
}

/// Strips non-newline/tab control characters from a local plan body without truncating it, and
/// redacts known credential tokens so secrets never appear in an approval card.
fn sanitize_plan_body(s: &str) -> String {
    let redacted = tamma_core::redact::redact_known_tokens(s);
    redacted
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// A question or approval a paused run waits on, as shown to the person. Held in memory only.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PendingHuman {
    pub run_id: String,
    /// Root run id when this wait belongs to a child sub-workflow, so the thread note posted
    /// for the root run can surface and answer the child's wait inline too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_run_id: Option<String>,
    pub wait_id: String,
    pub step_seq: u32,
    pub stage_id: String,
    pub kind: HumanWaitKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub question: String,
    pub options: Vec<WaitOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    pub expires_at_ms: u64,
    /// True when the wait has no deadline (`expires_at_ms` 0): it waits until the person
    /// answers or cancels, and an automatic answer may pick only an option marked
    /// `orchestrator`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub requires_user_answer: bool,
    /// Optional local binding key from `AwaitHumanDirective.binds` (e.g. `"plan"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binds: Option<String>,
    /// Local stage id that produced `plan_body` (local only; never sent to Brain).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_stage_id: Option<String>,
    /// Full local plan/proposal text with secrets redacted (never truncated; local only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_body: Option<String>,
    /// Exact lowercase 64-hex SHA-256 of the local step output shown to the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_sha256: Option<String>,
    /// True when the stored local step output was truncated before display.
    #[serde(skip_serializing_if = "is_false")]
    pub plan_truncated: bool,
    /// True when local step output existed but failed integrity verification.
    #[serde(skip_serializing_if = "is_false")]
    pub plan_invalid: bool,
    /// True when `AwaitHumanDirective.binds` carried a structured `{name, sha256}` binding from
    /// the cell; approval choices are refused locally before `/respond` if local evidence is
    /// missing, truncated, or mismatched. Local only.
    #[serde(skip)]
    pub has_structured_bind: bool,
}

impl std::fmt::Debug for PendingHuman {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingHuman")
            .field("run_id", &self.run_id)
            .field("wait_id", &self.wait_id)
            .field("stage_id", &self.stage_id)
            .field("kind", &self.kind)
            .field("options", &self.options.len())
            .field("binds", &self.binds)
            .field("plan_stage_id", &self.plan_stage_id)
            .field("has_plan_body", &self.plan_body.is_some())
            .field("plan_sha256", &self.plan_sha256)
            .field("plan_truncated", &self.plan_truncated)
            .field("plan_invalid", &self.plan_invalid)
            .finish_non_exhaustive()
    }
}

impl PendingHuman {
    /// Bounds every field: ids must look like ids, text is clipped, only delivery action keys
    /// or valid wire ids are kept.
    pub fn from_directive(run_id: &str, d: AwaitHumanDirective) -> Self {
        let no_timeout = d.has_no_timeout();
        let has_structured_bind =
            matches!(d.binds, Some(crate::protocol::WaitBinds::Structured { .. }));
        PendingHuman {
            run_id: run_id.to_owned(),
            root_run_id: None,
            wait_id: d.wait_id,
            step_seq: d.step_seq,
            stage_id: clip(&d.stage_id, limits::MAX_ID_CHARS),
            kind: d.kind,
            reason_code: d.reason_code.filter(|r| is_wire_id(r)),
            question: clip_text(&d.question, limits::MAX_QUESTION_CHARS),
            options: d
                .options
                .into_iter()
                .filter(|o| is_wire_id(&o.id))
                .take(limits::MAX_WAIT_OPTIONS)
                .map(|o| WaitOption {
                    label: clip(&o.label, limits::MAX_WAIT_OPTION_LABEL_CHARS),
                    id: o.id,
                    orchestrator: o.orchestrator,
                    approves: o.approves,
                })
                .collect(),
            action_key: d
                .action_key
                .filter(|k| is_delivery_action(k) || is_wire_id(k)),
            expires_at_ms: d.expires_at_ms,
            requires_user_answer: no_timeout,
            binds: d
                .binds
                .as_ref()
                .filter(|b| b.is_valid())
                .map(|b| b.name().to_owned()),
            plan_stage_id: None,
            plan_body: None,
            plan_sha256: None,
            plan_truncated: false,
            plan_invalid: false,
            has_structured_bind,
        }
    }

    /// True when an automatic answer (`answered_by: auto`) may pick `choice`: one of the
    /// wait's options, and either marked `orchestrator` or the `decline` option of an
    /// approval that has a deadline (names compared exactly, as the cell names them). Any
    /// other automatic answer needs a person instead, so a wait with no deadline takes only
    /// marked options.
    pub fn takes_auto(&self, choice: &str) -> bool {
        let Some(option) = self.options.iter().find(|o| o.id == choice) else {
            return false;
        };
        option.orchestrator
            || (!self.requires_user_answer
                && matches!(
                    self.kind,
                    HumanWaitKind::ActionApproval | HumanWaitKind::PlanDecision
                )
                && option.id == DECLINE_CHOICE)
    }

    /// Whether `choice` is an option marked `approves`, or `None` when no option of this wait is:
    /// then the server or the flow may be from before the mark, and it says nothing.
    fn marked_approval(&self, choice: &str) -> Option<bool> {
        self.options
            .iter()
            .any(|o| o.approves)
            .then(|| self.options.iter().any(|o| o.approves && o.id == choice))
    }

    /// True when `choice` must be refused because it may approve a bound plan that cannot be
    /// verified here. The mark decides; without one, every choice but a known refusal is one.
    fn approves_unverified_plan(&self, choice: &str) -> bool {
        self.is_structured_bind_unapprovable()
            && self
                .marked_approval(choice)
                .unwrap_or_else(|| !is_plan_rejection_choice(choice))
    }

    /// True when the person's `choice` approves the action or plan this wait asks about, so the
    /// approved action does not ask again. The mark decides; without one, only `approve` does.
    pub fn records_approval(&self, choice: &str) -> bool {
        matches!(
            self.kind,
            HumanWaitKind::ActionApproval | HumanWaitKind::PlanDecision
        ) && self.marked_approval(choice).unwrap_or(choice == "approve")
    }

    /// True when this wait carries a structured `{name, sha256}` cell binding whose local plan
    /// evidence cannot be verified (missing, truncated, or SHA-256 mismatch), so approval choices
    /// must be rejected before `/respond` reaches the Brain.
    pub fn is_structured_bind_unapprovable(&self) -> bool {
        self.has_structured_bind
            && (self.plan_invalid
                || self.plan_truncated
                || self.plan_body.is_none()
                || self.plan_sha256.is_none())
    }

    /// Attaches local-only plan/proposal evidence to this wait without truncating the plan body.
    pub fn with_plan_evidence(mut self, evidence: Option<WaitPlanEvidence>) -> Self {
        if let Some(ev) = evidence {
            if ev.invalid {
                self.plan_invalid = true;
                return self;
            }
            let body = sanitize_plan_body(&ev.body);
            if !body.trim().is_empty()
                && is_wire_id(&ev.stage_id)
                && crate::protocol::is_valid_sha256_hex(&ev.sha256)
            {
                self.plan_stage_id = Some(ev.stage_id);
                self.plan_body = Some(body);
                self.plan_sha256 = Some(ev.sha256);
                self.plan_truncated = ev.truncated;
            } else {
                self.plan_invalid = true;
            }
        }
        self
    }

    /// Sets the root run id when this wait belongs to a child sub-workflow.
    pub fn with_root_run_id(mut self, root_run_id: Option<String>) -> Self {
        self.root_run_id = root_run_id.filter(|r| r != &self.run_id);
        self
    }

    /// The question with this computer's note under it (bounded, no control characters).
    pub fn with_local_note(mut self, note: Option<&str>) -> Self {
        let note = note
            .map(|n| clip_text(n.trim(), MAX_LOCAL_NOTE_CHARS))
            .filter(|n| !n.trim().is_empty());
        if let Some(note) = note {
            self.question = format!("{}\n\n{note}", self.question);
        }
        self
    }
}

/// The person's (or the benchmark kit's) answer to one wait. `Debug` never prints the text.
pub struct HumanAnswer {
    pub wait_id: String,
    pub choice: String,
    pub answer: Option<Zeroizing<String>>,
    pub answered_by: AnsweredBy,
}

impl std::fmt::Debug for HumanAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HumanAnswer")
            .field("wait_id", &self.wait_id)
            .field("choice", &self.choice)
            .field("has_answer", &self.answer.is_some())
            .field("answered_by", &self.answered_by)
            .finish()
    }
}

type Delivered = oneshot::Sender<BrainResult<()>>;

struct WaitSlot {
    pending: PendingHuman,
    tx: oneshot::Sender<(HumanAnswer, Delivered)>,
}

/// Every wait paused runs hold right now, keyed by run id (memory only; a restart marks the
/// run `interrupted`).
#[derive(Clone, Default)]
pub struct HumanWaits(Arc<Mutex<HashMap<String, WaitSlot>>>);

impl std::fmt::Debug for HumanWaits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.0.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("HumanWaits").field("pending", &n).finish()
    }
}

impl HumanWaits {
    /// The waits of the given runs.
    pub fn pending(&self, run_ids: &[&str]) -> Vec<PendingHuman> {
        let Ok(g) = self.0.lock() else {
            return Vec::new();
        };
        run_ids
            .iter()
            .filter_map(|id| g.get(*id).map(|s| s.pending.clone()))
            .collect()
    }

    /// Every open wait, oldest deadline first.
    pub fn all(&self) -> Vec<PendingHuman> {
        let Ok(g) = self.0.lock() else {
            return Vec::new();
        };
        let mut v: Vec<PendingHuman> = g.values().map(|s| s.pending.clone()).collect();
        v.sort_by(|a, b| {
            (a.expires_at_ms == 0, a.expires_at_ms, &a.run_id).cmp(&(
                b.expires_at_ms == 0,
                b.expires_at_ms,
                &b.run_id,
            ))
        });
        v
    }

    /// Hands the answer to the paused run and waits until `respond` was sent (or failed).
    pub async fn answer(&self, run_id: &str, answer: HumanAnswer) -> BrainResult<()> {
        if answer
            .answer
            .as_ref()
            .is_some_and(|a| a.chars().count() > limits::MAX_ANSWER_CHARS)
        {
            return Err(BrainClientError::Invalid(format!(
                "the answer must be at most {} characters",
                limits::MAX_ANSWER_CHARS
            )));
        }
        let slot = {
            let mut g = self
                .0
                .lock()
                .map_err(|_| BrainClientError::Local("human waits lock poisoned".into()))?;
            let Some(slot) = g.get(run_id) else {
                return Err(BrainClientError::NotFound(format!(
                    "no question is waiting on run `{run_id}`"
                )));
            };
            if slot.pending.wait_id != answer.wait_id {
                return Err(BrainClientError::NotFound(format!(
                    "wait `{}` is not open on run `{run_id}`",
                    answer.wait_id
                )));
            }
            if !slot.pending.options.is_empty()
                && !slot.pending.options.iter().any(|o| o.id == answer.choice)
            {
                return Err(BrainClientError::Invalid(format!(
                    "`{}` is not one of this wait's options",
                    answer.choice
                )));
            }
            if answer.answered_by != AnsweredBy::User && !slot.pending.takes_auto(&answer.choice) {
                return Err(BrainClientError::Invalid(
                    "only a person may give this answer".into(),
                ));
            }
            if slot.pending.approves_unverified_plan(&answer.choice) {
                return Err(BrainClientError::Invalid(
                    "cannot approve a bound plan while local evidence is missing, truncated, or mismatched"
                        .into(),
                ));
            }
            g.remove(run_id)
        };
        let Some(slot) = slot else {
            return Err(BrainClientError::NotFound(format!(
                "no question is waiting on run `{run_id}`"
            )));
        };
        let (done_tx, done_rx) = oneshot::channel();
        slot.tx
            .send((answer, done_tx))
            .map_err(|_| BrainClientError::Local("the run stopped waiting".into()))?;
        done_rx
            .await
            .unwrap_or_else(|_| Err(BrainClientError::Local("the run stopped waiting".into())))
    }

    pub(crate) fn register(
        &self,
        pending: PendingHuman,
    ) -> oneshot::Receiver<(HumanAnswer, Delivered)> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut g) = self.0.lock() {
            g.insert(pending.run_id.clone(), WaitSlot { pending, tx });
        }
        rx
    }

    fn close(&self, run_id: &str, wait_id: &str) {
        if let Ok(mut g) = self.0.lock() {
            if g.get(run_id).is_some_and(|s| s.pending.wait_id == wait_id) {
                g.remove(run_id);
            }
        }
    }
}

/// Removes a run's wait when the driver stops waiting, however it stops.
struct WaitGuard<'a> {
    waits: &'a HumanWaits,
    run_id: &'a str,
    wait_id: String,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        self.waits.close(self.run_id, &self.wait_id);
    }
}

#[derive(Clone)]
pub struct RemoteRunDriver {
    brain: RemoteWorkflowBrain,
    store: Arc<BrainStore>,
    exec: Arc<dyn ExactCallExecutor>,
    cancel: CancellationToken,
    retry: RetryPolicy,
    waits: HumanWaits,
    event_poll: Duration,
    /// Cancelled when Tamma itself stops: a run cancelled by that did not end.
    shutdown: Option<CancellationToken>,
    /// Per-run start inputs kept in RAM for Engine 9 local `{input.<name>}` template filling.
    run_inputs: Arc<Mutex<HashMap<String, BTreeMap<String, ReportValue>>>>,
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
            waits: HumanWaits::default(),
            event_poll: DEFAULT_EVENT_POLL,
            shutdown: None,
            run_inputs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Supplies closed start inputs for `run_id` when driving a run directly without calling
    /// [`Self::start`] first.
    pub fn set_run_inputs(&self, run_id: &str, inputs: BTreeMap<String, ReportValue>) {
        if let Ok(mut g) = self.run_inputs.lock() {
            if inputs.is_empty() {
                g.remove(run_id);
            } else {
                g.insert(run_id.to_owned(), inputs);
            }
        }
    }

    fn inputs_for(&self, run_id: &str) -> BTreeMap<String, ReportValue> {
        self.run_inputs
            .lock()
            .ok()
            .and_then(|g| g.get(run_id).cloned())
            .unwrap_or_default()
    }

    /// Shares the registry the daemon reads pending questions from and answers them through.
    pub fn with_human_waits(mut self, waits: HumanWaits) -> Self {
        self.waits = waits;
        self
    }

    /// How often a paused run reads its events.
    pub fn with_event_poll(mut self, every: Duration) -> Self {
        self.event_poll = every.max(Duration::from_millis(1));
        self
    }

    /// The token that is cancelled when Tamma itself stops.
    pub fn with_shutdown(mut self, shutdown: CancellationToken) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// `POST /v1/workflows/start` and the root metadata row. The returned directive is the
    /// caller's to hand straight to [`RemoteRunDriver::drive`].
    pub async fn start(&self, req: &StartRunRequest) -> BrainResult<(StartRunResponse, bool)> {
        self.start_routed(req)
            .await
            .map(|(resp, inserted, _)| (resp, inserted))
    }

    /// [`Self::start`], also naming the route the start took (decided once, so every retry
    /// goes to the same path and carries the same signed choice).
    pub async fn start_routed(
        &self,
        req: &StartRunRequest,
    ) -> BrainResult<(StartRunResponse, bool, crate::engine::Route)> {
        let route = self.brain.route().await?;
        self.start_on(route, req)
            .await
            .map(|(resp, inserted)| (resp, inserted, route))
    }

    /// [`Self::start`] on `route` whatever the seat's choice (a hand-off from a full-Brain
    /// run stays on the full Brain).
    pub async fn start_on(
        &self,
        route: crate::engine::Route,
        req: &StartRunRequest,
    ) -> BrainResult<(StartRunResponse, bool)> {
        let resp = self
            .with_retries(|| self.brain.start_run_on(route, req))
            .await?;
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
            delivers_changes: resp.delivers_changes,
        })?;
        if !req.inputs.is_empty() {
            self.set_run_inputs(&resp.run_id, req.inputs.clone());
        }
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
            if let Ok(mut g) = self.run_inputs.lock() {
                g.remove(&run_id);
            }
            // Stopped with Tamma, the run did not end: taking it up again needs its locks.
            let left = matches!(result, Err(BrainClientError::Stopping))
                || (result.is_err() && self.shutdown.as_ref().is_some_and(|s| s.is_cancelled()));
            if !left {
                self.exec.drop_hash_locks(&run_id);
            }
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
                    match e {
                        BrainClientError::Cancelled => RunOutcome::Cancelled,
                        BrainClientError::Stopping => RunOutcome::Interrupted,
                        _ => RunOutcome::Failed { code },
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
        let workflow_id = self
            .store
            .run(run_id)?
            .map(|r| r.workflow_id)
            .unwrap_or_default();
        let is_triage = workflow_id == DESKTOP_TRIAGE_WORKFLOW_ID;
        let mut for_each_history: HashMap<String, ForEachStageHistory> = HashMap::new();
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
                    // A receipt kept for this step: it ran, and Tamma stopped before the cell
                    // took its second report (see `report_step`). It is only reported.
                    let (receipt, unsupported, no_workspace) =
                        match self.store.kept_resend(run_id, seq)? {
                            Some(kept) => (kept, false, false),
                            // `directive` is moved in and dropped inside; only the receipt
                            // returns.
                            None => {
                                self.execute_step(
                                    run_id,
                                    &workflow_id,
                                    depth,
                                    is_triage,
                                    directive,
                                    &mut for_each_history,
                                )
                                .await?
                            }
                        };
                    let resp = self
                        .report_step(
                            run_id,
                            NextStepRequest {
                                run_token: run_token.clone(),
                                step_seq: seq,
                                stage_id: stage,
                                receipt,
                            },
                        )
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
                Decision::AwaitHuman(wait) => {
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::AWAITING_HUMAN),
                            stage_id: Some(&wait.stage_id),
                            step_seq: Some(wait.step_seq),
                            run_token: Some(&run_token),
                            ..Default::default()
                        },
                    )?;
                    match self.await_human(run_id, &run_token, wait).await? {
                        Some(resp) => {
                            run_token = resp.run_token;
                            resp.decision
                        }
                        // A child needs a server-signed final token as its completion proof;
                        // the paused token is not one, so the child fails instead.
                        None if depth > 0 => return Err(BrainClientError::WaitExpired),
                        None => Decision::Halt(HaltReason {
                            code: HaltCode::WaitExpired,
                            message: "Nobody answered before the wait expired.".into(),
                        }),
                    }
                }
                Decision::Complete(summary) => {
                    let not_delivered_reason = (summary.outcome
                        == Some(crate::protocol::RunOutcome::NotDelivered))
                    .then_some(summary.reason_code.as_deref())
                    .flatten()
                    .filter(|code| is_wire_id(code));
                    let not_delivered_message =
                        not_delivered_reason.map(|code| format_escalation_message(code, ""));
                    let escalation = not_delivered_reason.zip(not_delivered_message.as_deref());
                    // Engine 10: persist a valid `next_flow` offer so the UI can present it to
                    // the person, and NEVER start it automatically.
                    let next_flow = summary.next_flow.filter(NextFlowOffer::is_valid);
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::COMPLETED),
                            run_token: Some(&run_token),
                            receipt_chain_hash: Some(&summary.receipt_chain_hash),
                            escalation,
                            last_error_code: not_delivered_reason,
                            next_flow: next_flow.as_ref(),
                            ..Default::default()
                        },
                    )?;
                    return Ok(RunOutcome::Completed {
                        run_token,
                        receipt_chain_hash: summary.receipt_chain_hash,
                    });
                }
                Decision::NotDelivered(body) => {
                    let reason_code = body
                        .as_ref()
                        .and_then(|b| b.reason_code.as_deref())
                        .filter(|code| is_wire_id(code));
                    let message = reason_code.map(|code| format_escalation_message(code, ""));
                    let escalation = reason_code.zip(message.as_deref());
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(status::COMPLETED),
                            run_token: Some(&run_token),
                            escalation,
                            last_error_code: reason_code,
                            ..Default::default()
                        },
                    )?;
                    return Ok(RunOutcome::Completed {
                        run_token,
                        receipt_chain_hash: String::new(),
                    });
                }
                Decision::Escalate(e) => {
                    let message = format_escalation_message(&e.reason_code, &e.message);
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
                    let is_cancelled = h.code == HaltCode::Cancelled;
                    let trimmed = h.message.trim();
                    let message = if is_cancelled && trimmed.is_empty() {
                        "Stopped by you.".to_owned()
                    } else {
                        clip(&h.message, 500)
                    };
                    let run_status = if is_cancelled {
                        status::CANCELLED
                    } else {
                        status::HALTED
                    };
                    self.store.update_run(
                        run_id,
                        &RunUpdate {
                            status: Some(run_status),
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
        let parent_stage_id = spawn.stage_id.clone();
        let parent_step_seq = spawn.step_seq;
        let parent_inputs = self.inputs_for(parent_id);
        let mut summaries = Vec::with_capacity(spawn.children.len());
        let mut child_results = Vec::with_capacity(spawn.children.len());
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
                delivers_changes: None,
            })?;
            let child_id = child.child_run_id.clone();
            // Collect requested parent stages from the spawn and the child's initial directive.
            let mut requested_stages = child.reads_stages.clone();
            for st in &child.directive.reads_stages {
                if !requested_stages.contains(st) {
                    requested_stages.push(st.clone());
                }
            }
            if !requested_stages.is_empty() || !parent_inputs.is_empty() {
                self.exec.prepare_child_inputs(
                    parent_id,
                    &child_id,
                    &requested_stages,
                    &parent_inputs,
                );
            }
            if self.exec.takes_child(&child.workflow_id) {
                let exec = self.exec.clone();
                let cancel = self.cancel.clone();
                let parent = parent_id.to_owned();
                let ran =
                    tokio::task::spawn_blocking(move || exec.run_child(&parent, child, &cancel))
                        .await
                        .map_err(|_| BrainClientError::Protocol("the child run stopped".into()))?;
                // The child ended with the cancel token (it may have stopped before it had a
                // row of its own): its record says cancelled, never still running.
                let ran = match ran {
                    Err(BrainClientError::Cancelled) => {
                        let _ = self.store.update_run(
                            &child_id,
                            &RunUpdate {
                                status: Some(status::CANCELLED),
                                ..Default::default()
                            },
                        );
                        return Err(BrainClientError::Cancelled);
                    }
                    other => other?,
                };
                let st = if ran.cancelled {
                    status::CANCELLED
                } else {
                    match ran.outcome {
                        ChildOutcome::Completed => status::COMPLETED,
                        ChildOutcome::Escalated => status::ESCALATED,
                        ChildOutcome::Halted => status::HALTED,
                    }
                };
                self.store.update_run(
                    &child_id,
                    &RunUpdate {
                        status: Some(st),
                        run_token: Some(&ran.completion_proof),
                        ..Default::default()
                    },
                )?;
                if let Some(res) = self.exec.child_final_result(&child_id) {
                    child_results.push(res);
                }
                summaries.push(ChildRunSummary {
                    child_run_id: child_id,
                    outcome: ran.outcome,
                    completion_proof: ran.completion_proof,
                    summary_id: None,
                });
                continue;
            }
            // Propagate parent fixed inputs into the child, with explicit child inputs overriding.
            let mut merged_inputs = parent_inputs.clone();
            if let Some(child_inputs) = child.inputs.as_ref() {
                for (k, v) in child_inputs {
                    if let Ok(rv) = serde_json::from_value::<ReportValue>(v.clone()) {
                        if rv.is_valid() {
                            merged_inputs.insert(k.clone(), rv);
                        }
                    }
                }
            }
            if !merged_inputs.is_empty() {
                self.set_run_inputs(&child_id, merged_inputs);
            }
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
                RunOutcome::Interrupted => return Err(BrainClientError::Stopping),
                RunOutcome::Failed { code } => {
                    if code == BrainClientError::RestrictionsUnenforced.stable_code() {
                        return Err(BrainClientError::RestrictionsUnenforced);
                    }
                    if code == BrainClientError::NoWorkspace.stable_code() {
                        return Err(BrainClientError::NoWorkspace);
                    }
                    if code == BrainClientError::WaitExpired.stable_code() {
                        return Err(BrainClientError::WaitExpired);
                    }
                    return Err(BrainClientError::Protocol(format!(
                        "child run failed ({code})"
                    )));
                }
            };
            if let Some(res) = self.exec.child_final_result(&child_id) {
                child_results.push(res);
            }
            summaries.push(ChildRunSummary {
                child_run_id: child_id,
                outcome,
                completion_proof: proof,
                summary_id: None,
            });
        }
        if !child_results.is_empty() {
            self.exec.record_child_fan_in(
                parent_id,
                &parent_stage_id,
                parent_step_seq,
                &child_results,
            );
        }
        let any_child_failed = child_results
            .iter()
            .any(|r| r.status.as_deref() == Some("failed"));
        let any_child_blocked = child_results
            .iter()
            .any(|r| r.status.as_deref() == Some("blocked"));
        let (status, result) = if any_child_failed {
            (ReceiptStatus::Failed, Some("failed".to_owned()))
        } else if any_child_blocked {
            (ReceiptStatus::Blocked, Some("blocked".to_owned()))
        } else if summaries
            .iter()
            .all(|s| s.outcome == ChildOutcome::Completed)
        {
            (ReceiptStatus::Succeeded, None)
        } else {
            (ReceiptStatus::NeedsRevision, None)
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
            action_outcome: None,
            action_key: None,
            requirements: None,
            debug: None,
            coding: None,
            review_issues: None,
            filed_issue: None,
            executed_role: None,
            acceptance: None,
            result,
            report: std::collections::BTreeMap::new(),
            hashes: std::collections::BTreeMap::new(),
            items: None,
            calls: None,
            reason_code: None,
            votes: None,
            targets: None,
        })
    }

    /// Executes one directive's calls on a blocking thread. The directive is moved into that
    /// task and dropped there; the returned receipt carries digests only (and for
    /// `desktop-triage`, only closed stage/label fields).
    async fn execute_step(
        &self,
        run_id: &str,
        workflow_id: &str,
        depth: u8,
        is_triage: bool,
        directive: StepDirective,
        for_each_history: &mut HashMap<String, ForEachStageHistory>,
    ) -> BrainResult<(StepReceipt, bool, bool)> {
        if let Some(refused) = Engine8::unsupported(&directive) {
            return Ok((refused, false, false));
        }
        if !directive.seats.is_empty() || directive.pass.is_some() {
            return self
                .execute_seats_step(run_id, depth, is_triage, directive)
                .await;
        }
        if let Some(spec) = directive.for_each.clone() {
            return self
                .execute_for_each_step(run_id, depth, is_triage, directive, spec, for_each_history)
                .await;
        }
        let exec = self.exec.clone();
        let cancel = self.cancel.clone();
        let run_id = run_id.to_owned();
        let workflow_id = workflow_id.to_owned();
        let run_inputs = self.inputs_for(&run_id);
        let task = tokio::task::spawn_blocking(move || {
            let mut directive = directive;
            let stage_id = directive.stage_id.clone();
            let raw_after_calls = directive.after_calls.unwrap_or(0) as usize;
            // Reject `after_calls` on triage stages (whose sanitizer strips `calls`), oversized
            // call lists (where truncating at `MAX_EXACT_CALLS` would shift the trailing boundary),
            // or `after_calls > exact_calls.len()` before running any call.
            if raw_after_calls > 0
                && (is_triage
                    || is_desktop_triage_stage(&stage_id)
                    || directive.exact_calls.len() > limits::MAX_EXACT_CALLS
                    || raw_after_calls > directive.exact_calls.len())
            {
                return (
                    empty_failed_receipt(Some("calls_incomplete".into()), None),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                );
            }
            let mut calls: Vec<ExactCall> = if directive.exact_calls.is_empty() {
                vec![default_turn(&directive)]
            } else {
                directive
                    .exact_calls
                    .iter()
                    .take(limits::MAX_EXACT_CALLS)
                    .cloned()
                    .collect()
            };

            // Engine 8: the step's report contract and hash rule, from the directive. A `match`
            // reads and hashes its locked output once, here, before anything fills from it.
            let mut engine8 = match Engine8::before(exec.as_ref(), &run_id, &directive) {
                Ok(e) => e,
                Err(receipt) => return (*receipt, false, false, cancel.is_cancelled(), false),
            };

            // Engine 9: fill `brief_fill` and any `tracker_action.params` `{"fill": ...}`
            // templates locally BEFORE executing any call. Filled text stays in RAM and never
            // crosses back to Brain. A `match` step fills from the exact bytes it hashed.
            if let Err(reason) = fill_step_brief_and_params(
                exec.as_ref(),
                &run_id,
                &run_inputs,
                &mut directive,
                &mut calls,
                engine8.take_snapshot(),
            ) {
                return (
                    empty_failed_receipt(Some(reason.into()), None),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                );
            }

            if let Some(format) = engine8.reply_format() {
                append_to_brief(&mut directive, &format);
            }

            let main_end = calls.len() - raw_after_calls;
            let ctx = StepContext {
                run_id: &run_id,
                depth,
                directive: &directive,
                cancel: &cancel,
            };
            let mut outcomes = Vec::with_capacity(calls.len());
            let mut action: Option<(String, ActionOutcome)> = None;
            // Of a call that is not a delivery action: sent without an `action_key`.
            let mut keyless_outcome: Option<ActionOutcome> = None;
            let mut main_failed = false;
            // Calls of the step that did not run because of what engine 8 found in a reply.
            let mut calls_skipped = false;
            for (i, call) in calls[..main_end].iter().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                let o = exec.execute(&ctx, call);
                let o = match call {
                    ExactCall::ProviderTurn { .. } => {
                        engine8.report_from_reply(exec.as_ref(), &ctx, call, o)
                    }
                    _ => o,
                };
                // One delivery action per stage: a `git_action` naming it, `file_issue`, or an
                // executor that reported an outcome on a stage named after a delivery action.
                // `tracker_action` is matched BEFORE the delivery-stage fallback so a tracker
                // denial on a stage named `push`/`merge`/`open_pull_request` is never attributed
                // to a delivery `action_key`, and takes precedence over an earlier delivery call
                // in a mixed-call step.
                let mut said = false;
                let key = match call {
                    // `tracker_action` never returns `needs_approval` (the cell ends the run on
                    // that); carry `denied` / `done` when reported while keeping `action_key`
                    // restricted to delivery keys.
                    ExactCall::TrackerAction { .. } => {
                        if matches!(
                            o.action_outcome,
                            Some(ActionOutcome::Done | ActionOutcome::Denied)
                        ) {
                            keyless_outcome = o.action_outcome;
                            action = None;
                            said = true;
                        }
                        None
                    }
                    ExactCall::GitAction { action_key, .. } if is_delivery_action(action_key) => {
                        Some(action_key.as_str())
                    }
                    // Any other git action (a `commit`): the cell counts it as done only when
                    // the receipt says so. Its executor says what git holds; a call that only
                    // ran without an error has no outcome. Like a tracker action it has no
                    // `action_key`, so none is ever named after its stage.
                    ExactCall::GitAction { .. } => {
                        if o.action_outcome.is_some() {
                            keyless_outcome = o.action_outcome;
                            action = None;
                            said = true;
                        } else if is_nothing_to_do(&directive, call, &o) {
                            // The status and the note stay as for a cell that does not know it.
                            keyless_outcome = Some(ActionOutcome::NothingToDo);
                            action = None;
                            said = true;
                        }
                        None
                    }
                    // `file_issue` reports its own outcome (done, needs_approval, denied); a
                    // client that cannot file says `blocked` with the note `unsupported`.
                    ExactCall::FileIssue(_) if o.action_outcome.is_some() => {
                        Some(crate::protocol::file_issue::ACTION_KEY)
                    }
                    _ if o.action_outcome.is_some() && is_delivery_action(&stage_id) => {
                        Some(stage_id.as_str())
                    }
                    _ => None,
                };
                if let Some(key) = key {
                    // An earlier call's outcome is not this one's: a commit that was done says
                    // nothing of the push after it that failed.
                    keyless_outcome = None;
                    if let Some(out) = derive_action_outcome(&o) {
                        action = Some((key.to_owned(), out));
                        said = true;
                    }
                }
                // A reply that never gave the step's declared values, or output that cannot be
                // hashed for them or for the lock: what comes after it would act on a step that
                // cannot count.
                calls_skipped = engine8.stops_calls() && i + 1 < main_end;
                let stop = o.status != CallStatus::Succeeded
                    || o.review_approved == Some(false)
                    || engine8.stops_calls();
                outcomes.push(o);
                if stop {
                    // The call that ended the step says how it ended. An earlier one's `done` would
                    // read as the outcome of a step that did not get there.
                    if !said {
                        keyless_outcome = None;
                        action = None;
                    }
                    main_failed = true;
                    break;
                }
            }

            // Engine 9: execute trailing `after_calls` sequentially and report each one in
            // `StepReceipt.calls` (`call-0..N`), skipping remaining calls after any failure or
            // refusal. Non-`after_calls` steps keep `calls: None` (omitted on wire).
            let mut after_call_results: Option<Vec<CallResult>> = None;
            let mut after_calls_failed = false;
            if raw_after_calls > 0 && !cancel.is_cancelled() {
                let mut results = Vec::with_capacity(raw_after_calls);
                if main_failed {
                    for j in 0..raw_after_calls {
                        results.push(CallResult {
                            id: format!("call-{j}"),
                            status: AfterCallStatus::Skipped,
                        });
                    }
                    after_calls_failed = true;
                } else {
                    for (j, call) in calls[main_end..].iter().enumerate() {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let o = exec.execute(&ctx, call);
                        // A `commit` here is not named on the receipt's `action_outcome`: the cell
                        // takes `after_calls` from `calls` only, and reads that field for a
                        // stage's own `call`.
                        if matches!(call, ExactCall::TrackerAction { .. })
                            && matches!(
                                o.action_outcome,
                                Some(ActionOutcome::Done | ActionOutcome::Denied)
                            )
                        {
                            keyless_outcome = o.action_outcome;
                            action = None;
                        }
                        let call_status = classify_after_call(&o);
                        results.push(CallResult {
                            id: format!("call-{j}"),
                            status: call_status,
                        });
                        outcomes.push(o);
                        if call_status != AfterCallStatus::Done {
                            after_calls_failed = true;
                            for rem in (j + 1)..raw_after_calls {
                                results.push(CallResult {
                                    id: format!("call-{rem}"),
                                    status: AfterCallStatus::Skipped,
                                });
                            }
                            break;
                        }
                    }
                }
                after_call_results = Some(results);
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
            // A call that did not run because Tamma is stopping: no receipt, as at a cancel.
            let stopping = outcomes.iter().any(|o| o.note.as_deref() == Some(STOPPING));
            let no_workspace = has_outcome_note("provider_turn.no_workspace")
                || has_outcome_note("verify_gate.no_workspace")
                || has_outcome_note("git_action.no_workspace");
            let mut receipt = if is_triage || is_desktop_triage_stage(&stage_id) {
                let mut r = build_desktop_triage_receipt(&stage_id, outcomes);
                if let Some(out) = keyless_outcome {
                    r.action_key = None;
                    r.action_outcome = Some(out);
                }
                r
            } else {
                let mut r = build_receipt(outcomes);
                if let Some(out) = keyless_outcome {
                    r.action_key = None;
                    r.action_outcome = Some(out);
                } else if let Some((key, out)) = action {
                    r.action_key = Some(key);
                    r.action_outcome = Some(out);
                }
                if let Some(call_results) = after_call_results {
                    r.calls = Some(call_results);
                    if after_calls_failed {
                        r.status = ReceiptStatus::Failed;
                    }
                }
                r
            };
            // The step did not do all of its work, as with skipped `after_calls`.
            if calls_skipped && receipt.status == ReceiptStatus::Succeeded {
                receipt.status = ReceiptStatus::Failed;
            }
            if is_sync && receipt.changed.is_none() {
                receipt.changed = Some(false);
            }
            let is_git_commit_push_push = (workflow_id == "git-commit-push" && stage_id == "push")
                || stage_id == "git-commit-push.push";
            if is_git_commit_push_push
                && receipt.action_outcome == Some(ActionOutcome::Done)
                && receipt.notes.as_deref() == Some("git_action.no_remote")
            {
                receipt.report.insert(
                    "outcome".to_owned(),
                    crate::protocol::ReportValue::Text("no-remote".to_owned()),
                );
            }
            engine8.after(&mut receipt, exec.as_ref(), &run_id, &stage_id);
            (
                receipt,
                unsupported,
                no_workspace,
                cancel.is_cancelled(),
                stopping,
            )
        });
        let (receipt, unsupported, no_workspace, cancelled, stopping) = task
            .await
            .map_err(|_| BrainClientError::Local("step executor task failed".into()))?;
        if cancelled {
            return Err(BrainClientError::Cancelled);
        }
        // No receipt, as at a cancel; but the run is left as a hard stop leaves it.
        if stopping {
            return Err(BrainClientError::Stopping);
        }
        Ok((receipt, unsupported, no_workspace))
    }

    /// Executes an Engine 10 multi-seat review step (`StepDirective.seats` + `pass`), running
    /// each distinct canonical seat role independently with strict cross-provider author
    /// exclusion and reporting `result` (`approved` | `rejected`) + `votes` summing to
    /// `directive.seats.len()`.
    async fn execute_seats_step(
        &self,
        run_id: &str,
        depth: u8,
        is_triage: bool,
        directive: StepDirective,
    ) -> BrainResult<(StepReceipt, bool, bool)> {
        let exec = self.exec.clone();
        let cancel = self.cancel.clone();
        let run_id = run_id.to_owned();
        let run_inputs = self.inputs_for(&run_id);
        let task = tokio::task::spawn_blocking(move || {
            let mut directive = directive;
            let stage_id = directive.stage_id.clone();

            // Validate multi-seat directive upfront BEFORE running any seat so invalid or
            // unsupported combinations never execute partial turns or emit invalid votes.
            let mut seen_roles = std::collections::BTreeSet::new();
            let distinct_seats = directive.seats.iter().all(|r| seen_roles.insert(*r));
            let single_provider_template = match directive.exact_calls.as_slice() {
                [] => Some(default_turn(&directive)),
                [call @ ExactCall::ProviderTurn { .. }] => Some(call.clone()),
                _ => None,
            };
            let pass_rule = directive.pass;
            if directive.seats.is_empty()
                || directive.seats.len() > MAX_SEATS
                || !distinct_seats
                || pass_rule.is_none()
                || directive.for_each.is_some()
                || directive.after_calls.unwrap_or(0) > 0
                || is_triage
                || is_desktop_triage_stage(&stage_id)
                || stage_id == "sync"
                || single_provider_template.is_none()
            {
                let mut receipt = empty_failed_receipt(None, None);
                receipt.notes = Some("seats.invalid_directive".into());
                return (receipt, false, false, cancel.is_cancelled(), false);
            }
            let pass_rule = pass_rule.expect("checked Some above");
            let mut template_calls = vec![single_provider_template.expect("checked Some above")];
            if let Err(reason) = fill_step_brief_and_params(
                exec.as_ref(),
                &run_id,
                &run_inputs,
                &mut directive,
                &mut template_calls,
                None,
            ) {
                return (
                    empty_failed_receipt(Some(reason.into()), None),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                );
            }
            let template_call = template_calls.remove(0);

            let ctx = StepContext {
                run_id: &run_id,
                depth,
                directive: &directive,
                cancel: &cancel,
            };
            let mut votes = ReviewVotes::default();
            let mut outcomes = Vec::with_capacity(directive.seats.len());
            let mut aborted: Option<CallOutcome> = None;

            for (seat_index, seat_role) in directive.seats.iter().copied().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                let seat_call = match &template_call {
                    ExactCall::ProviderTurn {
                        tier,
                        allowed_tools,
                        max_turns,
                        timeout_ms,
                        skill,
                        ..
                    } => ExactCall::ProviderTurn {
                        role: Role::from(seat_role),
                        tier: *tier,
                        allowed_tools: allowed_tools.clone(),
                        max_turns: *max_turns,
                        timeout_ms: *timeout_ms,
                        skill: skill.clone(),
                    },
                    _ => unreachable!("validated ProviderTurn template above"),
                };
                match exec.execute_seat_review(&ctx, seat_role, seat_index, &seat_call) {
                    SeatReviewOutcome::Voted { approved, outcome } => {
                        if approved {
                            votes.approved += 1;
                        } else {
                            votes.rejected += 1;
                        }
                        outcomes.push(outcome);
                    }
                    SeatReviewOutcome::Undecided { outcome } => {
                        votes.undecided += 1;
                        outcomes.push(outcome);
                    }
                    SeatReviewOutcome::Aborted(outcome) => {
                        aborted = Some(outcome);
                        break;
                    }
                }
            }

            if cancel.is_cancelled() {
                let mut receipt = empty_failed_receipt(None, None);
                receipt.notes = Some("cancelled".into());
                return (receipt, false, false, true, false);
            }

            if let Some(outcome) = aborted {
                let note = outcome.note.as_deref();
                let stopping = note == Some(STOPPING);
                let reason = note.and_then(crate::protocol::receipt_reason);
                let unsupported = reason == Some("provider_turn.restrictions_unenforced");
                let no_workspace = reason == Some("provider_turn.no_workspace");
                let mut receipt = build_receipt(vec![outcome]);
                receipt.votes = None;
                receipt.result = None;
                return (receipt, unsupported, no_workspace, false, stopping);
            }

            let passed = pass_rule.passes(votes, directive.seats.len());
            if let Err(reason) = exec.finish_seat_review(&ctx, passed, votes) {
                let mut receipt = empty_failed_receipt(None, None);
                receipt.notes = Some(reason.into());
                receipt.review_approved = Some(false);
                return (receipt, false, false, false, false);
            }

            let mut documents = Vec::new();
            for outcome in &outcomes {
                for artifact in &outcome.artifacts {
                    if documents.len() >= limits::MAX_DOCUMENTS {
                        break;
                    }
                    documents.push(DocumentSummary {
                        kind: artifact.kind,
                        sha256: sha256_hex(&artifact.bytes),
                        byte_len: artifact.bytes.len() as u64,
                        summary: clip(&artifact.summary, limits::MAX_DOCUMENT_SUMMARY_CHARS),
                    });
                }
            }
            drop(directive);
            let receipt = StepReceipt {
                status: ReceiptStatus::Succeeded,
                documents,
                tests_passed: None,
                lint_passed: None,
                review_approved: Some(passed),
                changed: None,
                notes: None,
                child_summaries: Vec::new(),
                triage: None,
                action_outcome: None,
                action_key: None,
                requirements: None,
                debug: None,
                coding: None,
                review_issues: None,
                filed_issue: None,
                executed_role: None,
                acceptance: None,
                result: Some(if passed { "approved" } else { "rejected" }.to_owned()),
                report: BTreeMap::new(),
                hashes: BTreeMap::new(),
                items: None,
                calls: None,
                reason_code: None,
                votes: Some(votes),
                targets: None,
            };
            (receipt, false, false, false, false)
        });
        let (receipt, unsupported, no_workspace, cancelled, stopping) = task
            .await
            .map_err(|_| BrainClientError::Local("seat step executor task failed".into()))?;
        if cancelled {
            return Err(BrainClientError::Cancelled);
        }
        if stopping {
            return Err(BrainClientError::Stopping);
        }
        Ok((receipt, unsupported, no_workspace))
    }

    /// Executes an Engine 7 `for_each` step sequentially across targets read locally from
    /// `spec.from_stage`, preserving original `target-0..N` indices (including in undo stages),
    /// reporting an empty list explicitly as `"items": []`, and treating any refusal after a
    /// target changed as `ReceiptStatus::Failed` so the cell runs undo.
    async fn execute_for_each_step(
        &self,
        run_id: &str,
        depth: u8,
        is_triage: bool,
        directive: StepDirective,
        spec: ForEachSpec,
        for_each_history: &mut HashMap<String, ForEachStageHistory>,
    ) -> BrainResult<(StepReceipt, bool, bool)> {
        let exec = self.exec.clone();
        let cancel = self.cancel.clone();
        let run_id = run_id.to_owned();
        let run_inputs = self.inputs_for(&run_id);
        let from_stage_key = spec.from_stage.clone();
        let stage_id_key = directive.stage_id.clone();
        let prior_history = for_each_history.get(&from_stage_key).cloned();
        let task = tokio::task::spawn_blocking(move || {
            let mut directive = directive;
            let stage_id = directive.stage_id.clone();
            // Reject unsupported `for_each` + `after_calls` or oversized call lists before
            // running any target so trailing calls are never repeated without a `calls` receipt.
            if directive.after_calls.unwrap_or(0) > 0
                || directive.exact_calls.len() > limits::MAX_EXACT_CALLS
            {
                return (
                    empty_failed_receipt(Some("calls_incomplete".into()), None),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                    None,
                );
            }
            let mut calls: Vec<ExactCall> = if directive.exact_calls.is_empty() {
                vec![default_turn(&directive)]
            } else {
                directive
                    .exact_calls
                    .iter()
                    .take(limits::MAX_EXACT_CALLS)
                    .cloned()
                    .collect()
            };
            if let Err(reason) = fill_step_brief_and_params(
                exec.as_ref(),
                &run_id,
                &run_inputs,
                &mut directive,
                &mut calls,
                None,
            ) {
                return (
                    empty_failed_receipt(Some(reason.into()), None),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                    None,
                );
            }
            let source = if !is_wire_id(&spec.from_stage) {
                ForEachTargetSource::Missing
            } else if let Some(prev) = prior_history.as_ref().filter(|h| h.is_for_each_stage_alias)
            {
                // Referencing an earlier `for_each` stage itself: read and verify the originating
                // listing stage directly (ignoring any provider-turn text persisted under the
                // `for_each` stage's own id).
                exec.for_each_targets(&run_id, &prev.source_listing_stage)
            } else {
                exec.for_each_targets(&run_id, &spec.from_stage)
            };

            let empty_receipt = |status: ReceiptStatus, items: Vec<ItemOutcome>| StepReceipt {
                status,
                documents: Vec::new(),
                tests_passed: None,
                lint_passed: None,
                review_approved: None,
                changed: None,
                notes: None,
                child_summaries: Vec::new(),
                triage: None,
                action_outcome: None,
                action_key: None,
                requirements: None,
                debug: None,
                coding: None,
                review_issues: None,
                filed_issue: None,
                executed_role: None,
                acceptance: None,
                result: None,
                report: std::collections::BTreeMap::new(),
                hashes: std::collections::BTreeMap::new(),
                items: Some(items),
                calls: None,
                reason_code: None,
                votes: None,
                targets: None,
            };

            let targets = match source {
                ForEachTargetSource::Missing => {
                    let items = match &prior_history {
                        Some(h) if h.original_count > 0 => (0..h.original_count)
                            .map(|i| {
                                ItemOutcome::with_reason(
                                    i,
                                    ItemStatus::Skipped,
                                    "missing_stage_output",
                                )
                            })
                            .collect(),
                        _ => vec![ItemOutcome::with_reason(
                            0,
                            ItemStatus::Failed,
                            "missing_stage_output",
                        )],
                    };
                    return (
                        empty_receipt(ReceiptStatus::Failed, items),
                        false,
                        false,
                        cancel.is_cancelled(),
                        false,
                        None,
                    );
                }
                ForEachTargetSource::Truncated => {
                    let items = match &prior_history {
                        Some(h) if h.original_count > 0 => (0..h.original_count)
                            .map(|i| {
                                ItemOutcome::with_reason(
                                    i,
                                    ItemStatus::Unknown,
                                    "truncated_stage_output",
                                )
                            })
                            .collect(),
                        _ => vec![ItemOutcome::with_reason(
                            0,
                            ItemStatus::Unknown,
                            "truncated_stage_output",
                        )],
                    };
                    return (
                        empty_receipt(ReceiptStatus::Failed, items),
                        false,
                        false,
                        cancel.is_cancelled(),
                        false,
                        None,
                    );
                }
                ForEachTargetSource::Targets(targets) => targets,
            };

            let current_digest = hash_target_list(&targets);
            if let Some(prev) = &prior_history {
                // Check ordered target identity BEFORE empty-list or `max` checks so a target
                // list that changed to empty, oversized, reordered, or replaced items ALWAYS
                // fails closed with `plan_changed` instead of operating on the wrong targets.
                if targets.len() != prev.original_count || current_digest != prev.targets_digest {
                    let items = (0..prev.original_count)
                        .map(|i| ItemOutcome::with_reason(i, ItemStatus::Failed, "plan_changed"))
                        .collect();
                    return (
                        empty_receipt(ReceiptStatus::Failed, items),
                        false,
                        false,
                        cancel.is_cancelled(),
                        false,
                        None,
                    );
                }
            }

            if targets.is_empty() {
                // Empty target list MUST be sent as `"items": []` (never omitted) and is not a success.
                return (
                    empty_receipt(ReceiptStatus::Failed, Vec::new()),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                    None,
                );
            }

            if targets.len() > spec.max as usize {
                return (
                    empty_receipt(
                        ReceiptStatus::Failed,
                        vec![ItemOutcome::with_reason(
                            0,
                            ItemStatus::Failed,
                            "too_many_items",
                        )],
                    ),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                    None,
                );
            }

            let total = targets.len();
            let ctx = StepContext {
                run_id: &run_id,
                depth,
                directive: &directive,
                cancel: &cancel,
            };

            if let Some(reason) = exec.preflight_for_each_calls(&ctx, &calls) {
                let mut items = Vec::with_capacity(total);
                items.push(ItemOutcome::with_reason(0, ItemStatus::Failed, reason));
                for rem in 1..total {
                    items.push(ItemOutcome::with_reason(
                        rem,
                        ItemStatus::Skipped,
                        "skipped_after_failure",
                    ));
                }
                return (
                    empty_receipt(ReceiptStatus::Failed, items),
                    false,
                    false,
                    cancel.is_cancelled(),
                    false,
                    None,
                );
            }

            let mut next_history = prior_history.unwrap_or_else(|| ForEachStageHistory {
                original_count: total,
                targets_digest: current_digest,
                source_listing_stage: spec.from_stage.clone(),
                is_for_each_stage_alias: false,
                prior_outcomes_by_index: vec![Vec::new(); total],
            });
            if next_history.prior_outcomes_by_index.len() < total {
                next_history
                    .prior_outcomes_by_index
                    .resize_with(total, Vec::new);
            }

            let mut items = Vec::with_capacity(total);
            let mut all_outcomes = Vec::new();
            let mut any_failed = false;

            for (idx, target_value) in targets.iter().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }

                let target_id = format!("target-{idx}");
                let target_view = ForEachTarget {
                    id: &target_id,
                    index: idx,
                    total,
                    value: target_value,
                    prior_outcomes: &next_history.prior_outcomes_by_index[idx],
                };
                let mut target_outcomes = Vec::with_capacity(calls.len());
                for call in &calls {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let o = exec.execute_for_target(&ctx, call, &target_view);
                    let stop =
                        o.status != CallStatus::Succeeded || o.review_approved == Some(false);
                    target_outcomes.push(o);
                    if stop {
                        break;
                    }
                }
                if cancel.is_cancelled() {
                    all_outcomes.extend(target_outcomes);
                    break;
                }
                let target_ok = !target_outcomes.is_empty()
                    && target_outcomes.iter().all(|o| {
                        o.status == CallStatus::Succeeded && o.review_approved != Some(false)
                    });
                if target_ok {
                    items.push(ItemOutcome::succeeded(idx));
                    all_outcomes.extend(target_outcomes);
                } else {
                    any_failed = true;
                    let (item_status, reason) = classify_for_each_failure(&target_outcomes);
                    items.push(ItemOutcome::with_reason(idx, item_status, reason));
                    all_outcomes.extend(target_outcomes);
                    if spec.on_error == ForEachOnError::Stop {
                        for rem in (idx + 1)..total {
                            items.push(ItemOutcome::with_reason(
                                rem,
                                ItemStatus::Skipped,
                                "skipped_after_failure",
                            ));
                        }
                        break;
                    }
                }
            }

            // Record every target's outcome from this stage into the run's local history so
            // subsequent `for_each` stages (including undos referencing either the listing stage
            // or this stage itself) see what happened to each target.
            for (idx, item) in items.iter().enumerate() {
                if let Some(slot) = next_history.prior_outcomes_by_index.get_mut(idx) {
                    slot.push((stage_id.clone(), item.clone()));
                }
            }

            drop(calls);
            drop(directive);

            let has_outcome_note = |code: &str| {
                all_outcomes.iter().any(|o| {
                    o.note.as_deref().and_then(crate::protocol::receipt_reason) == Some(code)
                })
            };
            let unsupported = has_outcome_note("provider_turn.restrictions_unenforced");
            let stopping = all_outcomes
                .iter()
                .any(|o| o.note.as_deref() == Some(STOPPING));
            let no_workspace = has_outcome_note("provider_turn.no_workspace")
                || has_outcome_note("verify_gate.no_workspace")
                || has_outcome_note("git_action.no_workspace");

            let mut receipt = if is_triage || is_desktop_triage_stage(&stage_id) {
                build_desktop_triage_receipt(&stage_id, all_outcomes)
            } else {
                build_receipt(all_outcomes)
            };
            // Always attach `items` on a `for_each` step. Any refusal or failure — especially a
            // missing approval after some targets already changed — reports `Failed` so undo runs.
            receipt.items = Some(items);
            receipt.status = if !any_failed {
                ReceiptStatus::Succeeded
            } else {
                ReceiptStatus::Failed
            };
            (
                receipt,
                unsupported,
                no_workspace,
                cancel.is_cancelled(),
                stopping,
                Some(next_history),
            )
        });
        let (receipt, unsupported, no_workspace, cancelled, stopping, updated_history) = task
            .await
            .map_err(|_| BrainClientError::Local("for_each step executor task failed".into()))?;
        if let Some(h) = updated_history {
            let listing_key = h.source_listing_stage.clone();
            let mut listing_entry = h.clone();
            listing_entry.is_for_each_stage_alias = false;
            for_each_history.insert(listing_key.clone(), listing_entry);
            // Also index under this `for_each` stage's own id (marked as an alias) so a later
            // stage whose `from_stage` names this `for_each` stage validates the original listing
            // stage rather than parsing this stage's persisted provider-turn output.
            if stage_id_key != listing_key {
                let mut alias_entry = h;
                alias_entry.is_for_each_stage_alias = true;
                for_each_history.insert(stage_id_key, alias_entry);
            }
            if from_stage_key != listing_key {
                if let Some(existing) = for_each_history.get(&listing_key).cloned() {
                    let mut prev_alias = existing;
                    prev_alias.is_for_each_stage_alias = true;
                    for_each_history.insert(from_stage_key, prev_alias);
                }
            }
        }
        if cancelled {
            return Err(BrainClientError::Cancelled);
        }
        if stopping {
            return Err(BrainClientError::Stopping);
        }
        Ok((receipt, unsupported, no_workspace))
    }

    /// Reports a step's receipt. A gateway that was rolled back in the middle of a run refuses
    /// `nothing_to_do` with a 400 `bad_request`, its code for a value it does not know (it has no
    /// code for this one alone): the same receipt then goes once more without it (`failed` and
    /// its note). Any other error, and any error of that second receipt, is the caller's.
    ///
    /// The second receipt is kept before it is sent, so a driver that takes the run up after a
    /// stop sends that one, and neither the refused value nor the step's calls again.
    ///
    /// By the contract (Tam-ma/tamma#893) that 400 records nothing and leaves the step open: the
    /// same run token and step number take the different receipt.
    async fn report_step(
        &self,
        run_id: &str,
        mut req: NextStepRequest,
    ) -> BrainResult<NextStepResponse> {
        match self.next(req.clone()).await {
            Err(e)
                if e.http_status() == Some(400)
                    && e.code() == Some(ErrorCode::BadRequest)
                    && req.receipt.action_outcome == Some(ActionOutcome::NothingToDo) =>
            {
                tracing::warn!(
                    run_id = %run_id,
                    step_seq = req.step_seq,
                    "the gateway refused `nothing_to_do`; reporting the step as failed"
                );
                req.receipt.action_outcome = None;
                self.store.keep_resend(run_id, req.step_seq, &req.receipt)?;
                self.next(req).await
            }
            other => other,
        }
    }

    async fn next(&self, req: NextStepRequest) -> BrainResult<NextStepResponse> {
        self.with_retries(|| self.brain.next_step(&req)).await
    }

    /// Holds the run on its wait until it is answered (`Some(next decision)`), expires or is
    /// closed by the cell (`None`), or the run is cancelled.
    async fn await_human(
        &self,
        run_id: &str,
        run_token: &str,
        mut wait: AwaitHumanDirective,
    ) -> BrainResult<Option<NextStepResponse>> {
        if !is_wire_id(&wait.wait_id) {
            return Err(BrainClientError::Protocol(
                "await_human carries an invalid wait_id".into(),
            ));
        }
        let no_timeout = wait.has_no_timeout();
        let answer_stays_local = wait.answer_stays_local == Some(true);
        let wait_stage_id = wait.stage_id.clone();
        if wait.binds.as_ref().is_some_and(|b| !b.is_valid()) {
            return Err(BrainClientError::Protocol(
                "await_human carries an invalid binds key".into(),
            ));
        }

        // Engine 9: verify `reads_stages`, fill `question_fill`, and extract `questions_from`
        // strictly on-device before showing the wait. If any required stage output is missing,
        // truncated, or too long, send `answer_not_shown` (`reason_code` + `answered_by: auto`)
        // instead of displaying an unfilled wait.
        let mut local_questions_note: Option<String> = None;
        if !wait.reads_stages.is_empty()
            || wait.question_fill.is_some()
            || wait.questions_from.is_some()
        {
            let run_inputs = self.inputs_for(run_id);
            let mut stage_cache: HashMap<String, LocalStageOutput> = HashMap::new();
            let mut lookup_stage = |stage: &str| -> LocalStageOutput {
                stage_cache
                    .entry(stage.to_owned())
                    .or_insert_with(|| self.exec.local_stage_output(run_id, stage))
                    .clone()
            };
            for req_stage in &wait.reads_stages {
                if !is_wire_id(req_stage) {
                    return self
                        .send_answer_not_shown(
                            run_id,
                            run_token,
                            &wait.wait_id,
                            "missing_stage_output",
                        )
                        .await
                        .map(Some);
                }
                match lookup_stage(req_stage) {
                    LocalStageOutput::Present(_) => {}
                    LocalStageOutput::Missing => {
                        return self
                            .send_answer_not_shown(
                                run_id,
                                run_token,
                                &wait.wait_id,
                                "missing_stage_output",
                            )
                            .await
                            .map(Some);
                    }
                    LocalStageOutput::Truncated => {
                        return self
                            .send_answer_not_shown(
                                run_id,
                                run_token,
                                &wait.wait_id,
                                "truncated_stage_output",
                            )
                            .await
                            .map(Some);
                    }
                }
            }
            if let Some(qf) = wait.question_fill.as_ref() {
                let Some(tmpl) = extract_fill_string(qf) else {
                    return self
                        .send_answer_not_shown(
                            run_id,
                            run_token,
                            &wait.wait_id,
                            "missing_stage_output",
                        )
                        .await
                        .map(Some);
                };
                match fill_question(tmpl, &run_inputs, &mut lookup_stage) {
                    Ok(filled) => {
                        let redacted = tamma_core::redact::redact_known_tokens(&filled);
                        if redacted.chars().count() > limits::MAX_QUESTION_CHARS {
                            return self
                                .send_answer_not_shown(
                                    run_id,
                                    run_token,
                                    &wait.wait_id,
                                    "fill_too_long",
                                )
                                .await
                                .map(Some);
                        }
                        wait.question = redacted;
                    }
                    Err(e) => {
                        return self
                            .send_answer_not_shown(
                                run_id,
                                run_token,
                                &wait.wait_id,
                                e.reason_code(),
                            )
                            .await
                            .map(Some);
                    }
                }
            }
            if let Some(qspec) = wait.questions_from.as_ref() {
                match extract_questions_from(qspec, &mut lookup_stage) {
                    Ok(qs) => {
                        let rendered = qs
                            .into_iter()
                            .map(|q| format!("- {}", tamma_core::redact::redact_known_tokens(&q)))
                            .collect::<Vec<_>>()
                            .join("\n");
                        local_questions_note = Some(rendered);
                    }
                    Err(e) => {
                        return self
                            .send_answer_not_shown(
                                run_id,
                                run_token,
                                &wait.wait_id,
                                e.reason_code(),
                            )
                            .await
                            .map(Some);
                    }
                }
            }
        }

        let note = match (self.exec.wait_note(&wait), local_questions_note) {
            (Some(a), Some(b)) => {
                let merged = format!("{a}\n\n{b}");
                if merged.chars().count() > MAX_LOCAL_NOTE_CHARS {
                    return self
                        .send_answer_not_shown(run_id, run_token, &wait.wait_id, "fill_too_long")
                        .await
                        .map(Some);
                }
                Some(merged)
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => {
                if b.chars().count() > MAX_LOCAL_NOTE_CHARS {
                    return self
                        .send_answer_not_shown(run_id, run_token, &wait.wait_id, "fill_too_long")
                        .await
                        .map(Some);
                }
                Some(b)
            }
            (None, None) => None,
        };
        let evidence = self.exec.wait_plan_evidence(run_id, &wait);
        let pending = PendingHuman::from_directive(run_id, wait)
            .with_local_note(note.as_deref())
            .with_plan_evidence(evidence);
        let wait_id = pending.wait_id.clone();
        let wait_binding = ApprovedWaitBinding {
            action_key: pending.action_key.clone(),
            binds: pending.binds.clone(),
            plan_stage_id: pending.plan_stage_id.clone(),
            plan_sha256: pending.plan_sha256.clone(),
            plan_truncated: pending.plan_truncated,
            plan_invalid: pending.plan_invalid,
        };
        let mut rx = self.waits.register(pending.clone());
        let _guard = WaitGuard {
            waits: &self.waits,
            run_id,
            wait_id: wait_id.clone(),
        };
        tracing::debug!(run_id = %run_id, wait_id = %wait_id, "brain run waiting for an answer");
        let mut after_seq = 0u32;
        loop {
            let tick = self.event_poll;
            tokio::select! {
                _ = self.cancel.cancelled() => return Err(BrainClientError::Cancelled),
                got = &mut rx => {
                    let Ok((mut answer, delivered)) = got else {
                        return Err(BrainClientError::Local("the wait was closed".into()));
                    };
                    if pending.approves_unverified_plan(&answer.choice) {
                        let err = BrainClientError::Invalid(
                            "cannot approve a bound plan while local evidence is missing, truncated, or mismatched"
                                .into(),
                        );
                        let _ = delivered.send(Err(err.clone()));
                        return Err(err);
                    }
                    if answer_stays_local {
                        if let Some(local_text) = answer.answer.take() {
                            if !local_text.trim().is_empty() {
                                if let Err(err) = self.exec.on_local_wait_answer(
                                    run_id,
                                    &wait_stage_id,
                                    &wait_id,
                                    &answer.choice,
                                    local_text.as_str(),
                                ) {
                                    let _ = delivered.send(Err(err.clone()));
                                    return Err(err);
                                }
                            }
                        }
                    }
                    let record_approval = answer.answered_by == AnsweredBy::User
                        && pending.records_approval(&answer.choice);
                    let res = self.send_answer(run_id, run_token, answer).await;
                    if res.is_ok() && record_approval {
                        self.exec.on_wait_approved(run_id, &wait_binding);
                    }
                    let _ = delivered.send(res.as_ref().map(|_| ()).map_err(Clone::clone));
                    return res.map(Some);
                }
                _ = tokio::time::sleep(tick) => {
                    if self.wait_closed_by_cell(run_token, &wait_id, no_timeout, &mut after_seq).await? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// Sends an Engine 9 `answer_not_shown` response (`reason_code` + `answered_by: "auto"`, no
    /// `choice` or free text) when a wait could not be filled from local stage outputs.
    async fn send_answer_not_shown(
        &self,
        run_id: &str,
        run_token: &str,
        wait_id: &str,
        reason_code: &str,
    ) -> BrainResult<NextStepResponse> {
        let cid = sha256_hex(format!("respond-not-shown\0{run_id}\0{wait_id}").as_bytes());
        let req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: Some(wait_id.to_owned()),
            choice: None,
            answer: None,
            answered_by: Some(AnsweredBy::Auto),
            reason_code: Some(reason_code.to_owned()),
            resume_state: None,
            client_request_id: Some(format!("respond-{}", &cid[..32])),
        };
        self.with_retries(|| self.brain.respond(&req)).await
    }

    /// `POST /v1/workflows/respond` with the answer; its text is wiped from memory afterwards.
    async fn send_answer(
        &self,
        run_id: &str,
        run_token: &str,
        answer: HumanAnswer,
    ) -> BrainResult<NextStepResponse> {
        // Retries of the same answer replay instead of answering twice.
        let cid = sha256_hex(format!("respond\0{run_id}\0{}", answer.wait_id).as_bytes());
        let mut req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: Some(answer.wait_id.clone()),
            choice: Some(answer.choice.clone()),
            answer: answer.answer.as_ref().map(|a| a.as_str().to_owned()),
            answered_by: Some(answer.answered_by),
            reason_code: None,
            resume_state: None,
            client_request_id: Some(format!("respond-{}", &cid[..32])),
        };
        drop(answer);
        let res = self.with_retries(|| self.brain.respond(&req)).await;
        if let Some(a) = req.answer.as_mut() {
            zeroize::Zeroize::zeroize(a);
        }
        res
    }

    /// Reads the run's new events; `Ok(true)` once the cell closed this wait itself (its timer
    /// expired it, or the run finished). Propagates `unknown_instance` (HTTP 404 retention
    /// pruning) so callers can restart cleanly from local state; transient read failures wait
    /// for the next tick.
    async fn wait_closed_by_cell(
        &self,
        run_token: &str,
        wait_id: &str,
        no_timeout: bool,
        after_seq: &mut u32,
    ) -> BrainResult<bool> {
        let req = RunEventsRequest {
            run_token: run_token.to_owned(),
            after_seq: *after_seq,
        };
        let resp = match self.cancellable(self.brain.run_events(&req)).await {
            Ok(resp) => resp,
            Err(err) if err.code() == Some(ErrorCode::UnknownInstance) => return Err(err),
            Err(_) => return Ok(false),
        };
        let mut closed = false;
        for e in resp.events.iter().take(limits::MAX_RUN_EVENTS) {
            *after_seq = (*after_seq).max(e.seq);
            let this_wait = e.wait_id.as_deref().is_none_or(|w| w == wait_id);
            if (!no_timeout && e.kind == event_kind::RUN_HUMAN_WAIT_EXPIRED && this_wait)
                || e.kind == event_kind::RUN_FINISHED
            {
                closed = true;
            }
        }
        Ok(closed)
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
#[path = "../tests/unit/driver_recovery.rs"]
mod driver_recovery;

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
    fn delivery_outcomes_derive_from_status_and_reason() {
        assert_eq!(
            derive_action_outcome(&CallOutcome::default()),
            Some(ActionOutcome::Done)
        );
        assert_eq!(
            derive_action_outcome(&CallOutcome::blocked("git_action.requires_approval")),
            Some(ActionOutcome::NeedsApproval)
        );
        assert_eq!(
            derive_action_outcome(&CallOutcome::blocked("governance.denied")),
            Some(ActionOutcome::Denied)
        );
        assert_eq!(
            derive_action_outcome(&CallOutcome::failed("git_action.failed")),
            None
        );
        let explicit = CallOutcome {
            action_outcome: Some(ActionOutcome::Denied),
            ..Default::default()
        };
        assert_eq!(
            derive_action_outcome(&explicit),
            Some(ActionOutcome::Denied)
        );
    }

    /// What this computer adds under the Brain's question (for example which done checks
    /// failed) is shown with it, bounded and without control characters.
    #[test]
    fn a_local_note_is_shown_under_the_question() {
        let wait = || AwaitHumanDirective {
            wait_id: "w1".into(),
            step_seq: 2,
            stage_id: "merge_local".into(),
            kind: HumanWaitKind::Escalation,
            reason_code: Some("done_checks_failed".into()),
            question: "Allow one more repair round?".into(),
            options: vec![],
            action_key: None,
            assumed: None,
            assumption_reason: None,
            expires_at_ms: 0,
            questions: Vec::new(),
            binds: None,
            question_fill: None,
            questions_from: None,
            reads_stages: Vec::new(),
            answer_stays_local: None,
        };
        let pending = PendingHuman::from_directive("run-1", wait())
            .with_local_note(Some("Failed checks:\n- acceptance\u{7}"));
        assert_eq!(
            pending.question,
            "Allow one more repair round?\n\nFailed checks:\n- acceptance"
        );
        let long = "y".repeat(10 * MAX_LOCAL_NOTE_CHARS);
        let pending = PendingHuman::from_directive("run-1", wait()).with_local_note(Some(&long));
        assert!(
            pending.question.chars().count()
                <= limits::MAX_QUESTION_CHARS + 2 + MAX_LOCAL_NOTE_CHARS
        );
        let plain = PendingHuman::from_directive("run-1", wait()).with_local_note(None);
        assert_eq!(plain.question, "Allow one more repair round?");
        // A note with nothing to show adds nothing, not even the blank line.
        for blank in ["", " \n\t ", "\u{7}\u{1b}"] {
            let pending =
                PendingHuman::from_directive("run-1", wait()).with_local_note(Some(blank));
            assert_eq!(
                pending.question, "Allow one more repair round?",
                "{blank:?}"
            );
        }
    }

    #[tokio::test]
    async fn answers_are_checked_against_the_open_wait() {
        let waits = HumanWaits::default();
        let pending = PendingHuman::from_directive(
            "run-1",
            AwaitHumanDirective {
                wait_id: "w1".into(),
                step_seq: 2,
                stage_id: "merge".into(),
                kind: HumanWaitKind::ActionApproval,
                reason_code: Some("/home/alice".into()),
                question: "Merge?\u{7}".into(),
                options: vec![
                    WaitOption {
                        id: "approve".into(),
                        label: "Approve".into(),
                        orchestrator: false,
                        approves: false,
                    },
                    WaitOption {
                        id: "not an id".into(),
                        label: "x".into(),
                        orchestrator: false,
                        approves: false,
                    },
                ],
                action_key: Some("merge".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 1,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        assert_eq!(pending.question, "Merge?");
        assert!(pending.reason_code.is_none());
        assert_eq!(pending.options.len(), 1);
        let rx = waits.register(pending);
        let answer = |wait: &str, choice: &str, text: Option<&str>| HumanAnswer {
            wait_id: wait.into(),
            choice: choice.into(),
            answer: text.map(|t| Zeroizing::new(t.to_owned())),
            answered_by: AnsweredBy::User,
        };
        assert!(matches!(
            waits.answer("run-2", answer("w1", "approve", None)).await,
            Err(BrainClientError::NotFound(_))
        ));
        assert!(matches!(
            waits.answer("run-1", answer("w2", "approve", None)).await,
            Err(BrainClientError::NotFound(_))
        ));
        assert!(matches!(
            waits.answer("run-1", answer("w1", "nope", None)).await,
            Err(BrainClientError::Invalid(_))
        ));
        let long = "x".repeat(limits::MAX_ANSWER_CHARS + 1);
        assert!(matches!(
            waits
                .answer("run-1", answer("w1", "approve", Some(&long)))
                .await,
            Err(BrainClientError::Invalid(_))
        ));
        assert_eq!(waits.all().len(), 1);
        let shown = format!("{:?}", answer("w1", "approve", Some("SECRET-NOTE")));
        assert!(!shown.contains("SECRET-NOTE"));
        // The run side answers once it sent `respond`.
        let run = tokio::spawn(async move {
            let (got, delivered) = rx.await.unwrap();
            assert_eq!(got.answer.as_deref().map(|a| a.as_str()), Some("ok"));
            delivered.send(Ok(())).unwrap();
        });
        waits
            .answer("run-1", answer("w1", "approve", Some("ok")))
            .await
            .unwrap();
        run.await.unwrap();
        assert!(waits.all().is_empty());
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

    #[test]
    fn zero_expires_at_ms_means_no_deadline_and_sorts_after_timed_waits() {
        let waits = HumanWaits::default();
        let no_deadline = PendingHuman::from_directive(
            "run-no-deadline",
            AwaitHumanDirective {
                wait_id: "w-zero".into(),
                step_seq: 1,
                stage_id: "implement".into(),
                kind: HumanWaitKind::Escalation,
                reason_code: Some("retries_exhausted".into()),
                question: "How should we proceed?".into(),
                options: vec![
                    WaitOption {
                        id: "retry".into(),
                        label: "Continue with my answer".into(),
                        orchestrator: false,
                        approves: false,
                    },
                    WaitOption {
                        id: "abort".into(),
                        label: "Stop this work".into(),
                        orchestrator: false,
                        approves: false,
                    },
                ],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        let timed = PendingHuman::from_directive(
            "run-timed",
            AwaitHumanDirective {
                wait_id: "w-timed".into(),
                step_seq: 1,
                stage_id: "merge".into(),
                kind: HumanWaitKind::ActionApproval,
                reason_code: None,
                question: "Merge?".into(),
                options: vec![WaitOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    orchestrator: false,
                    approves: false,
                }],
                action_key: Some("merge".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 1_900_000_000_000,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        assert_eq!(no_deadline.expires_at_ms, 0);
        assert_eq!(
            no_deadline.reason_code.as_deref(),
            Some("retries_exhausted")
        );
        let _rx1 = waits.register(no_deadline);
        let _rx2 = waits.register(timed);
        let ordered = waits.all();
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].wait_id, "w-timed");
        assert_eq!(ordered[1].wait_id, "w-zero");
        assert_eq!(ordered[1].expires_at_ms, 0);
    }

    #[test]
    fn format_escalation_message_renders_undone_and_undo_failed_plainly() {
        assert_eq!(
            format_escalation_message("failed_and_undone", ""),
            "It failed and was undone."
        );
        assert_eq!(
            format_escalation_message("failed_and_undone", "change reverted cleanly"),
            "It failed and was undone. change reverted cleanly"
        );
        assert_eq!(
            format_escalation_message("undo_failed", ""),
            "It failed, and the undo failed too."
        );
        assert_eq!(
            format_escalation_message("undo_failed", "apply failed; rollback failed"),
            "It failed, and the undo failed too. apply failed; rollback failed"
        );
        assert_eq!(
            format_escalation_message("other_reason", "raw details"),
            "raw details"
        );
    }

    #[test]
    fn pending_human_preserves_matrix_action_keys_and_drops_unsafe_ones() {
        let valid = PendingHuman::from_directive(
            "run-tracker",
            AwaitHumanDirective {
                wait_id: "w-1".into(),
                step_seq: 2,
                stage_id: "bookkeep".into(),
                kind: HumanWaitKind::ActionApproval,
                reason_code: None,
                question: "Allow tracker action?".into(),
                options: vec![WaitOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    orchestrator: false,
                    approves: false,
                }],
                action_key: Some("tracker.issue.label".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        assert_eq!(valid.action_key.as_deref(), Some("tracker.issue.label"));

        let unsafe_key = PendingHuman::from_directive(
            "run-tracker",
            AwaitHumanDirective {
                wait_id: "w-2".into(),
                step_seq: 2,
                stage_id: "bookkeep".into(),
                kind: HumanWaitKind::ActionApproval,
                reason_code: None,
                question: "Allow?".into(),
                options: vec![],
                action_key: Some("../not/a/valid/action_key".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        assert_eq!(unsafe_key.action_key, None);
    }

    #[tokio::test]
    async fn a_wait_with_no_deadline_refuses_auto_and_keeps_the_wait_for_the_person() {
        let waits = HumanWaits::default();
        let pending = PendingHuman::from_directive(
            "run-no-timeout",
            AwaitHumanDirective {
                wait_id: "w-inf".into(),
                step_seq: 3,
                stage_id: "confirm".into(),
                kind: HumanWaitKind::PlanDecision,
                reason_code: None,
                question: "Confirm indefinitely?".into(),
                options: vec![WaitOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    orchestrator: false,
                    approves: false,
                }],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        );
        assert_eq!(pending.expires_at_ms, 0);
        assert!(pending.requires_user_answer);
        let rx = waits.register(pending);

        // `AnsweredBy::Auto` is refused atomically without closing the wait.
        let auto_err = waits
            .answer(
                "run-no-timeout",
                HumanAnswer {
                    wait_id: "w-inf".into(),
                    choice: "approve".into(),
                    answer: None,
                    answered_by: AnsweredBy::Auto,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(auto_err, BrainClientError::Invalid(_)),
            "{auto_err:?}"
        );
        assert_eq!(
            waits.all().len(),
            1,
            "wait must stay open after Auto refusal"
        );

        // `AnsweredBy::User` delivers the answer and ends the wait.
        let answer_task = tokio::spawn({
            let waits = waits.clone();
            async move {
                waits
                    .answer(
                        "run-no-timeout",
                        HumanAnswer {
                            wait_id: "w-inf".into(),
                            choice: "approve".into(),
                            answer: None,
                            answered_by: AnsweredBy::User,
                        },
                    )
                    .await
            }
        });
        let (got, delivered) = rx.await.expect("user answer delivered");
        assert_eq!(got.answered_by, AnsweredBy::User);
        assert_eq!(got.choice, "approve");
        delivered.send(Ok(())).unwrap();
        answer_task.await.unwrap().unwrap();
        assert!(waits.all().is_empty());
    }

    #[test]
    fn pending_human_shows_full_untruncated_redacted_plan_and_hides_body_from_debug() {
        // Construct a synthetic credential token at runtime (never a literal secret).
        let token_prefix = ["gh", "p_"].concat();
        let fake_token = format!("{token_prefix}{}", "a1B2c3D4e5F6".repeat(3));
        let long_section = "plan step detail line\n".repeat(600);
        let full_plan = format!(
            "## Plan\n1. Inspect targets\nToken: {fake_token}\n{long_section}END_SENTINEL_12345\x07\tkept"
        );
        assert!(
            full_plan.len() > 12_000,
            "plan must exceed MAX_LOCAL_NOTE_CHARS to prove it is never truncated"
        );
        let expected_sha = sha256_hex(full_plan.as_bytes());
        let pending = PendingHuman::from_directive(
            "run-plan-1",
            AwaitHumanDirective {
                wait_id: "w-plan".into(),
                step_seq: 3,
                stage_id: "plan".into(),
                kind: HumanWaitKind::PlanDecision,
                reason_code: Some("plan.confirm".into()),
                question: "Approve this plan?".into(),
                options: vec![WaitOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    orchestrator: false,
                    approves: false,
                }],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: Some(crate::protocol::WaitBinds::Legacy("plan".into())),
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        )
        .with_plan_evidence(Some(WaitPlanEvidence {
            stage_id: "plan".into(),
            body: full_plan.clone(),
            sha256: expected_sha.clone(),
            truncated: false,
            invalid: false,
        }));

        assert_eq!(pending.binds.as_deref(), Some("plan"));
        assert_eq!(pending.plan_stage_id.as_deref(), Some("plan"));
        assert_eq!(pending.plan_sha256.as_deref(), Some(expected_sha.as_str()));
        assert!(!pending.plan_truncated);
        let body = pending.plan_body.as_deref().expect("plan_body attached");
        assert!(
            body.contains("END_SENTINEL_12345"),
            "full plan body must never be truncated"
        );
        assert!(
            body.contains("\tkept") && !body.contains('\x07'),
            "tabs/newlines preserved; other control chars stripped"
        );
        assert!(
            !body.contains(&fake_token),
            "known token patterns must be redacted from plan_body"
        );
        assert!(
            body.len() > 12_000,
            "redacted plan must remain untruncated (len={})",
            body.len()
        );
        let dbg = format!("{pending:?}");
        assert!(
            !dbg.contains("END_SENTINEL_12345") && !dbg.contains(&fake_token),
            "Debug must never leak plan_body: {dbg}"
        );
        assert!(dbg.contains("has_plan_body: true"), "{dbg}");

        // Invalid sha256 or stage_id is refused.
        let rejected = PendingHuman::from_directive(
            "run-plan-2",
            AwaitHumanDirective {
                wait_id: "w-plan-2".into(),
                step_seq: 3,
                stage_id: "plan".into(),
                kind: HumanWaitKind::PlanDecision,
                reason_code: None,
                question: "Approve?".into(),
                options: vec![],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                binds: Some(crate::protocol::WaitBinds::Legacy("bad\nbinds".into())),
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            },
        )
        .with_plan_evidence(Some(WaitPlanEvidence {
            stage_id: "plan".into(),
            body: "plan text".into(),
            sha256: "not-a-sha".into(),
            truncated: false,
            invalid: false,
        }));
        assert_eq!(rejected.binds, None);
        assert_eq!(rejected.plan_body, None);
        assert_eq!(rejected.plan_sha256, None);
        assert!(rejected.plan_invalid);
    }

    fn answer_rule_wait(
        kind: HumanWaitKind,
        expires_at_ms: u64,
        options: &[(&str, bool)],
    ) -> AwaitHumanDirective {
        AwaitHumanDirective {
            wait_id: "w-rule".into(),
            step_seq: 4,
            stage_id: "gate".into(),
            kind,
            reason_code: None,
            question: "Go on?".into(),
            options: options
                .iter()
                .map(|(id, orchestrator)| WaitOption {
                    id: (*id).into(),
                    label: (*id).into(),
                    orchestrator: *orchestrator,
                    approves: false,
                })
                .collect(),
            action_key: None,
            assumed: None,
            assumption_reason: None,
            expires_at_ms,
            questions: Vec::new(),
            binds: None,
            question_fill: None,
            questions_from: None,
            reads_stages: Vec::new(),
            answer_stays_local: None,
        }
    }

    /// Answers `choice` as `by`; `Ok(true)` when the answer reached the run, and the wait is
    /// then closed. A refused answer leaves the wait open.
    async fn answer_as(d: AwaitHumanDirective, choice: &str, by: AnsweredBy) -> BrainResult<bool> {
        answer_pending(PendingHuman::from_directive("run-rule", d), choice, by).await
    }

    async fn answer_pending(
        pending: PendingHuman,
        choice: &str,
        by: AnsweredBy,
    ) -> BrainResult<bool> {
        let waits = HumanWaits::default();
        let mut rx = waits.register(pending);
        let mut answering = tokio::spawn({
            let waits = waits.clone();
            let choice = choice.to_owned();
            async move {
                waits
                    .answer(
                        "run-rule",
                        HumanAnswer {
                            wait_id: "w-rule".into(),
                            choice,
                            answer: None,
                            answered_by: by,
                        },
                    )
                    .await
            }
        });
        tokio::select! {
            got = &mut rx => {
                let (_, delivered) = got.expect("answer handed to the run");
                delivered.send(Ok(())).unwrap();
                answering.await.unwrap().map(|()| true)
            }
            res = &mut answering => {
                // Only a refusal finishes before the run receives the answer.
                let err = res.unwrap().unwrap_err();
                assert_eq!(waits.all().len(), 1, "a refused answer leaves the wait open");
                Err(err)
            }
        }
    }

    /// A wait bound to a plan, with `options` as `(id, approves)`. Without `verified` this
    /// computer holds no text for it.
    fn bound_wait(options: &[(&str, bool)], verified: bool) -> PendingHuman {
        let mut d = answer_rule_wait(HumanWaitKind::ActionApproval, 0, &[]);
        d.options = options
            .iter()
            .map(|(id, approves)| WaitOption {
                id: (*id).into(),
                label: (*id).into(),
                orchestrator: false,
                approves: *approves,
            })
            .collect();
        d.binds = Some(crate::protocol::WaitBinds::Structured {
            name: "sample_text".into(),
            sha256: "a".repeat(64),
        });
        PendingHuman::from_directive("run-rule", d).with_plan_evidence(verified.then(|| {
            WaitPlanEvidence {
                stage_id: "draft".into(),
                body: "sample text".into(),
                sha256: "a".repeat(64),
                truncated: false,
                invalid: false,
            }
        }))
    }

    async fn person_may_pick(wait: PendingHuman, choice: &str) -> bool {
        match answer_pending(wait, choice, AnsweredBy::User).await {
            Ok(taken) => taken,
            Err(BrainClientError::Invalid(_)) => false,
            Err(e) => panic!("{choice}: {e:?}"),
        }
    }

    #[tokio::test]
    async fn an_unverified_plan_refuses_exactly_the_marked_options_whatever_their_name() {
        let options = [("edit", true), ("yes", false), ("skip", false)];
        for (choice, unverified) in [("edit", false), ("yes", true), ("skip", true)] {
            let wait = bound_wait(&options, false);
            assert_eq!(person_may_pick(wait, choice).await, unverified, "{choice}");
            let wait = bound_wait(&options, true);
            assert!(person_may_pick(wait, choice).await, "{choice}, verified");
        }
    }

    #[tokio::test]
    async fn an_unverified_plan_without_a_marked_option_takes_only_known_refusals() {
        let options = [("approve", false), ("skip", false), ("reject", false)];
        for (choice, taken) in [("approve", false), ("skip", false), ("reject", true)] {
            let wait = bound_wait(&options, false);
            assert_eq!(person_may_pick(wait, choice).await, taken, "{choice}");
        }
    }

    #[test]
    fn the_mark_says_which_answer_is_an_approval_and_not_the_name() {
        let marked = bound_wait(&[("post", true), ("approve", false)], true);
        assert!(marked.records_approval("post"));
        assert!(!marked.records_approval("approve"));
        // A server from before the mark: only its own `approve` counts.
        let unmarked = bound_wait(&[("post", false), ("approve", false)], true);
        assert!(!unmarked.records_approval("post"));
        assert!(unmarked.records_approval("approve"));
        // An escalation or a question approves nothing.
        let mut question = marked;
        question.kind = HumanWaitKind::Question;
        assert!(!question.records_approval("post"));
    }

    #[test]
    fn an_approving_option_is_not_an_automatic_one() {
        assert!(!bound_wait(&[("post", true)], true).takes_auto("post"));
    }

    #[tokio::test]
    async fn a_wait_with_no_deadline_and_no_marked_option_refuses_every_automatic_answer() {
        for kind in [
            HumanWaitKind::ActionApproval,
            HumanWaitKind::PlanDecision,
            HumanWaitKind::Question,
        ] {
            for choice in ["approve", "decline"] {
                let d = answer_rule_wait(kind, 0, &[("approve", false), ("decline", false)]);
                assert!(d.has_no_timeout(), "expires_at_ms 0 is no deadline");
                let pending = PendingHuman::from_directive("run-rule", d.clone());
                assert!(pending.requires_user_answer);
                assert_eq!(pending.expires_at_ms, 0);
                let e = answer_as(d.clone(), choice, AnsweredBy::Auto)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(e, BrainClientError::Invalid(_)),
                    "{kind:?} {choice}: {e:?}"
                );
                assert!(answer_as(d, choice, AnsweredBy::User).await.unwrap());
            }
        }
    }

    #[tokio::test]
    async fn a_wait_that_leaves_out_its_deadline_waits_for_a_person() {
        for kind in ["action_approval", "plan_decision", "question"] {
            let d: AwaitHumanDirective = serde_json::from_value(serde_json::json!({
                "wait_id": "w-rule", "step_seq": 4, "stage_id": "gate", "kind": kind,
                "question": "Go on?",
                "options": [{"id": "approve", "label": "Approve"},
                            {"id": "decline", "label": "Decline"}]
            }))
            .expect("a wait without expires_at_ms parses");
            assert_eq!(d.expires_at_ms, 0, "{kind}");
            assert!(d.has_no_timeout(), "{kind}");
            assert!(
                PendingHuman::from_directive("run-rule", d.clone()).requires_user_answer,
                "{kind}"
            );
            for choice in ["approve", "decline"] {
                let e = answer_as(d.clone(), choice, AnsweredBy::Auto)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(e, BrainClientError::Invalid(_)),
                    "{kind} {choice}: {e:?}"
                );
            }
        }
    }

    /// In 0.1.70 a wait with options marked for the Orchestrator still goes to the person:
    /// it is listed with every option, marked or not, and a person may pick any of them.
    #[tokio::test]
    async fn a_wait_with_marked_options_shows_every_option_to_the_person_who_may_pick_any() {
        for expires in [0, 1_900_000_000_000] {
            for kind in [HumanWaitKind::ActionApproval, HumanWaitKind::Question] {
                let options = [("approve", true), ("decline", false), ("later", true)];
                let d = answer_rule_wait(kind, expires, &options);
                let waits = HumanWaits::default();
                let _rx = waits.register(PendingHuman::from_directive("run-rule", d.clone()));
                let listed = waits.all();
                assert_eq!(listed.len(), 1, "{kind:?} {expires}");
                let shown: Vec<(&str, bool)> = listed[0]
                    .options
                    .iter()
                    .map(|o| (o.id.as_str(), o.orchestrator))
                    .collect();
                assert_eq!(shown, options, "{kind:?} {expires}");
                for (choice, _) in options {
                    assert!(
                        answer_as(d.clone(), choice, AnsweredBy::User)
                            .await
                            .unwrap(),
                        "{kind:?} {expires} {choice}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn a_wait_with_no_deadline_takes_an_automatic_answer_only_for_its_marked_option() {
        let d = answer_rule_wait(
            HumanWaitKind::Question,
            0,
            &[("retry", true), ("abort", false)],
        );
        assert!(answer_as(d.clone(), "retry", AnsweredBy::Auto)
            .await
            .unwrap());
        let e = answer_as(d.clone(), "abort", AnsweredBy::Auto)
            .await
            .unwrap_err();
        assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
        assert!(answer_as(d, "abort", AnsweredBy::User).await.unwrap());
        // The flag reaches the card as the cell sent it, and is left out when false.
        let shown = serde_json::to_value(PendingHuman::from_directive(
            "run-rule",
            answer_rule_wait(
                HumanWaitKind::Question,
                0,
                &[("retry", true), ("abort", false)],
            ),
        ))
        .unwrap();
        assert_eq!(shown["options"][0]["orchestrator"], true);
        assert!(shown["options"][1].get("orchestrator").is_none());
    }

    #[tokio::test]
    async fn an_approval_with_a_deadline_takes_only_an_automatic_decline() {
        let soon = 1_900_000_000_000;
        // A deadline already past is still a deadline: the cell, not Desktop, closes the wait.
        for (kind, expires) in [
            (HumanWaitKind::ActionApproval, soon),
            (HumanWaitKind::PlanDecision, soon),
            (HumanWaitKind::ActionApproval, 1),
        ] {
            let d = answer_rule_wait(kind, expires, &[("approve", false), ("decline", false)]);
            assert!(!d.has_no_timeout());
            assert!(answer_as(d.clone(), "decline", AnsweredBy::Auto)
                .await
                .unwrap());
            let e = answer_as(d.clone(), "approve", AnsweredBy::Auto)
                .await
                .unwrap_err();
            assert!(matches!(e, BrainClientError::Invalid(_)), "{kind:?}: {e:?}");
            assert!(answer_as(d, "approve", AnsweredBy::User).await.unwrap());
        }
    }

    #[tokio::test]
    async fn an_automatic_answer_is_refused_unless_it_is_the_cells_own_decline_option() {
        let soon = 1_900_000_000_000;
        type Case<'a> = (HumanWaitKind, &'a [(&'a str, bool)], &'a str);
        let cases: [Case; 9] = [
            // Other ways of saying no are not the cell's decline.
            (
                HumanWaitKind::ActionApproval,
                &[("approve", false), ("reject", false)],
                "reject",
            ),
            (
                HumanWaitKind::ActionApproval,
                &[("approve", false), ("abort", false)],
                "abort",
            ),
            // Names are compared exactly.
            (
                HumanWaitKind::ActionApproval,
                &[("approve", false), ("decline", false)],
                "DECLINE",
            ),
            (
                HumanWaitKind::ActionApproval,
                &[("APPROVE", false), ("DECLINE", false)],
                "DECLINE",
            ),
            (
                HumanWaitKind::PlanDecision,
                &[("approve", false), ("decline", false)],
                "REJECT",
            ),
            // A decline the wait does not offer.
            (HumanWaitKind::ActionApproval, &[], "decline"),
            (
                HumanWaitKind::ActionApproval,
                &[("approve", false), ("reject", false)],
                "decline",
            ),
            // A deadline does not open a question or an escalation to automation.
            (
                HumanWaitKind::Question,
                &[("yes", false), ("decline", false)],
                "decline",
            ),
            (
                HumanWaitKind::Escalation,
                &[("retry", false), ("decline", false)],
                "decline",
            ),
        ];
        for (kind, options, choice) in cases {
            let d = answer_rule_wait(kind, soon, options);
            // The rule itself, apart from the options check `answer` makes first.
            assert!(
                !PendingHuman::from_directive("run-1", d.clone()).takes_auto(choice),
                "{kind:?} {options:?} {choice}"
            );
            let e = answer_as(d, choice, AnsweredBy::Auto).await.unwrap_err();
            assert!(
                matches!(e, BrainClientError::Invalid(_)),
                "{kind:?} {options:?} {choice}: {e:?}"
            );
        }
        // A marked option is matched exactly too.
        let d = answer_rule_wait(HumanWaitKind::Question, 0, &[("Yes", true), ("no", false)]);
        assert!(answer_as(d.clone(), "yes", AnsweredBy::Auto).await.is_err());
        assert!(answer_as(d, "Yes", AnsweredBy::Auto).await.unwrap());
    }
}
