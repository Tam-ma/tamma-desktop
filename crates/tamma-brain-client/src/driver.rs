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

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::oneshot;

use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::client::RemoteWorkflowBrain;
use crate::device::sha256_hex;
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{
    event_kind, is_delivery_action, limits, ActionOutcome, AnsweredBy, AwaitHumanDirective,
    ChildOutcome, ChildRunSummary, Decision, DocumentKind, DocumentSummary, ErrorCode, ExactCall,
    HaltCode, HaltReason, HumanWaitKind, NextStepRequest, NextStepResponse, ReceiptStatus,
    RespondRequest, RunEventsRequest, SpawnSubWorkflows, StartRunRequest, StartRunResponse,
    StepDirective, StepReceipt, SubWorkflowSpawn, TriageReceipt, WaitOption,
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

    /// A whole step was refused as `unsupported` before any of its calls ran (it carries a
    /// v3 limit or policy). The run ends here; an executor that holds an approval for the
    /// change withdraws it, as it does for a call that does not succeed.
    fn step_refused(&self) {}

    /// Whether a child this executor takes ([`Self::takes_child`]) carries a first step it
    /// cannot run as asked (calls it would drop). Every child of a fan-out is checked, with
    /// the step-level v3 fields, before any child starts.
    fn refuses_child(&self, _child: &SubWorkflowSpawn) -> bool {
        false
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
}

/// Why the run ends here once a step's receipt is sent (see `execute_step`).
#[derive(Debug)]
struct StepStops {
    /// A turn's allowed tools or turn limit could not be enforced.
    restrictions_unenforced: bool,
    /// The step needs a project folder and has none.
    no_workspace: bool,
    /// The step was refused as `unsupported`: it carries a v3 step limit or policy (whatever
    /// its calls), or it asks for a delivery action and was refused.
    unsupported: bool,
}

/// How a child run an executor drove ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildRun {
    pub outcome: ChildOutcome,
    pub completion_proof: String,
}

/// A start response the driver can run for the start `req` that was sent: a first decision,
/// and a resolved workflow id (never `auto`, never blank, bounded, no control character)
/// whenever one is sent, and always when `req` asked for `auto` or for v3. Returns that first
/// decision (v1/v2: the directive; v3: any decision, a preflight wait included). The server's
/// text is never echoed into the error.
pub fn check_start_response(
    req: &StartRunRequest,
    resp: &StartRunResponse,
) -> BrainResult<Decision> {
    let Some(first) = resp.first_decision() else {
        return Err(BrainClientError::Protocol(
            "start response carries no directive or decision".into(),
        ));
    };
    let needs_resolved = req.workflow_id == "auto"
        || req.protocol_version.as_deref() == Some(crate::protocol::PROTOCOL_VERSION_V3);
    if needs_resolved && resp.workflow_id.is_none() {
        return Err(BrainClientError::Protocol(
            "start response carries no resolved workflow_id".into(),
        ));
    }
    if let Some(id) = resp.workflow_id.as_deref() {
        let ok = !id.is_empty()
            && id != "auto"
            && id.len() <= crate::protocol::limits::MAX_ID_CHARS
            && !id.chars().any(char::is_control);
        if !ok {
            return Err(BrainClientError::Protocol(
                "start response carries an unresolved workflow_id".into(),
            ));
        }
    }
    Ok(first)
}

/// A v1/v2 start, as every dev-run and requirements start is (they do not negotiate v3 yet):
/// [`check_start_response`], and it must open on a step. Returns that step's directive; a
/// start that opens on any other decision is refused.
pub fn check_v2_start(
    req: &StartRunRequest,
    resp: &StartRunResponse,
) -> BrainResult<StepDirective> {
    match check_start_response(req, resp)? {
        Decision::Execute(first) => Ok(first),
        _ => Err(BrainClientError::Protocol(
            "a v1/v2 start must open on a step".into(),
        )),
    }
}

/// Whether a step's directive carries a v3 step field this client does not honour yet
/// (D14-6): a step `timeout_ms`, a `poll_interval_ms`, a `retry_policy`, an `approval_policy`
/// or an `output_schema`. Such a step is not run, not even its default turn: it reports
/// `blocked` with the note `unsupported` rather than run without its limit or policy.
/// `step_kind` and `narration` only describe the step, so they never refuse it. A child run
/// the executor takes itself is checked in `fan_out` instead: with such a first step it is
/// never handed over, and the parent fails with `BRAIN.UNSUPPORTED_STEP`.
pub fn step_has_unhonoured_v3_fields(v3: &crate::protocol::DirectiveV3) -> bool {
    v3.timeout_ms.is_some()
        || v3.poll_interval_ms.is_some()
        || v3.retry_policy.is_some()
        || v3.approval_policy.is_some()
        || v3.output_schema.is_some()
}

/// The call executed when a directive carries no `exact_calls`: one role turn.
pub fn default_turn(d: &StepDirective) -> ExactCall {
    ExactCall::ProviderTurn {
        role: d.role,
        tier: d.recommended_tier,
        allowed_tools: Vec::new(),
        max_turns: None,
        timeout_ms: None,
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

/// The outcome a delivery action reports when its executor did not set one: ran → `done`,
/// waiting for approval → `needs_approval`, refused → `denied`. A failed or unfinished action
/// reports none (the receipt status says it failed), and so does an action this client cannot
/// run as asked (`unsupported`, e.g. a v3 `base_ref` it does not honour): that fails closed,
/// never `denied`, which would let the run's local-merge fallback deliver it another way.
pub fn derive_action_outcome(o: &CallOutcome) -> Option<ActionOutcome> {
    if let Some(a) = o.action_outcome {
        return Some(a);
    }
    match o.status {
        CallStatus::Succeeded => Some(ActionOutcome::Done),
        CallStatus::Blocked if o.note.as_deref() == Some("unsupported") => None,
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
    for o in outcomes {
        executed_role = o.executed_role.or(executed_role);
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
        v3: Default::default(),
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
}

impl std::fmt::Debug for PendingHuman {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingHuman")
            .field("run_id", &self.run_id)
            .field("wait_id", &self.wait_id)
            .field("stage_id", &self.stage_id)
            .field("kind", &self.kind)
            .field("options", &self.options.len())
            .finish_non_exhaustive()
    }
}

impl PendingHuman {
    /// Bounds every field: ids must look like ids, text is clipped, only delivery action keys
    /// are kept.
    pub fn from_directive(run_id: &str, d: AwaitHumanDirective) -> Self {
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
                })
                .collect(),
            action_key: d.action_key.filter(|k| is_delivery_action(k)),
            expires_at_ms: d.expires_at_ms,
        }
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
    /// Rollout gate of protocol v3 (`full_v3`): off by default, so every start stays on v2.
    full_v3: bool,
}

/// The environment switch of the v3 rollout gate (`1` turns it on). Off by default: v3 starts
/// wait until both the Desktop executor and the Elsa policies are ready (D14-7).
pub const FULL_V3_ROLLOUT_ENV: &str = "TAMMA_BRAIN_FULL_V3";

/// Whether the v3 rollout gate is on in this process ([`FULL_V3_ROLLOUT_ENV`] is `1`).
pub fn full_v3_rollout_enabled() -> bool {
    std::env::var(FULL_V3_ROLLOUT_ENV).is_ok_and(|v| v == "1")
}

/// The start body to send on `route`: a v2 start on the full Brain is upgraded to v3 with the
/// `full_v3` capability when the rollout gate is on. Lite routes, v1 starts and a closed gate
/// keep the request unchanged (Lite never speaks v3).
pub fn negotiate_start(
    route: crate::engine::Route,
    full_v3: bool,
    req: &StartRunRequest,
) -> std::borrow::Cow<'_, StartRunRequest> {
    if !full_v3
        || route != crate::engine::Route::Full
        || req.protocol_version.as_deref() != Some(crate::protocol::PROTOCOL_VERSION_V2)
    {
        return std::borrow::Cow::Borrowed(req);
    }
    let v3 = crate::protocol::PROTOCOL_VERSION_V3;
    std::borrow::Cow::Owned(StartRunRequest {
        protocol_version: Some(v3.to_owned()),
        capabilities: crate::protocol::capabilities_for(Some(v3)),
        ..req.clone()
    })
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
            full_v3: false,
        }
    }

    /// Turns the v3 rollout gate on or off for this driver's starts.
    pub fn with_full_v3(mut self, on: bool) -> Self {
        self.full_v3 = on;
        self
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

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// `POST /v1/workflows/start` and the root metadata row. The returned first decision is
    /// the caller's to hand straight to [`RemoteRunDriver::drive_from`].
    pub async fn start(
        &self,
        req: &StartRunRequest,
    ) -> BrainResult<(StartRunResponse, Decision, bool)> {
        self.start_routed(req)
            .await
            .map(|(resp, first, inserted, _)| (resp, first, inserted))
    }

    /// [`Self::start`], also naming the route the start took (decided once, so every retry
    /// goes to the same path and carries the same signed choice).
    pub async fn start_routed(
        &self,
        req: &StartRunRequest,
    ) -> BrainResult<(StartRunResponse, Decision, bool, crate::engine::Route)> {
        let route = self.brain.route().await?;
        self.start_on(route, req)
            .await
            .map(|(resp, first, inserted)| (resp, first, inserted, route))
    }

    /// [`Self::start`] on `route` whatever the seat's choice (a hand-off from a full-Brain
    /// run stays on the full Brain).
    pub async fn start_on(
        &self,
        route: crate::engine::Route,
        req: &StartRunRequest,
    ) -> BrainResult<(StartRunResponse, Decision, bool)> {
        let req = negotiate_start(route, self.full_v3, req);
        let resp = self
            .with_retries(|| self.brain.start_run_on(route, &req))
            .await?;
        let first = check_start_response(&req, &resp)?;
        let (stage_id, step_seq) = resp.first_position();
        let inserted = self.store.insert_run(&NewRun {
            run_id: &resp.run_id,
            parent_run_id: None,
            depth: 0,
            // v3: the workflow Brain resolved (`auto` never reaches the store).
            workflow_id: resp.resolved_workflow_id(&req.workflow_id),
            pack_version: &resp.pack_version,
            workflow_version: &resp.workflow_version,
            stage_id,
            step_seq,
            run_token: &resp.run_token,
        })?;
        Ok((resp, first, inserted))
    }

    /// Drives a run (root or child) to a terminal outcome and records it.
    pub fn drive(
        &self,
        run_id: String,
        run_token: String,
        directive: StepDirective,
        depth: u8,
    ) -> BoxFut<'_, RunOutcome> {
        self.drive_from(run_id, run_token, Decision::Execute(directive), depth)
    }

    /// [`Self::drive`] from any first decision: a v3 start may open on a preflight
    /// `await_human` (the run waits at once, with no dummy step), a `halt` or a `complete`.
    pub fn drive_from(
        &self,
        run_id: String,
        run_token: String,
        first: Decision,
        depth: u8,
    ) -> BoxFut<'_, RunOutcome> {
        Box::pin(async move {
            let result = self.drive_inner(&run_id, run_token, first, depth).await;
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
        first: Decision,
        depth: u8,
    ) -> BrainResult<RunOutcome> {
        let is_triage = self
            .store
            .run(run_id)?
            .is_some_and(|r| r.workflow_id == DESKTOP_TRIAGE_WORKFLOW_ID);
        let mut decision = first;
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
                    let (receipt, stops) = self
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
                    if stops.restrictions_unenforced {
                        return Err(BrainClientError::RestrictionsUnenforced);
                    }
                    // Fail closed: whatever the Brain answers, the run does not go on past a
                    // step this client refused as unsupported (the remote run is not
                    // cancelled, as with `RestrictionsUnenforced`).
                    if stops.unsupported {
                        return Err(BrainClientError::UnsupportedStep);
                    }
                    if stops.no_workspace {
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
                            remaining_stages: Vec::new(),
                        }),
                    }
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
        // Which children the executor runs itself, asked once per child.
        let taken: Vec<bool> = spawn
            .children
            .iter()
            .map(|c| self.exec.takes_child(&c.workflow_id))
            .collect();
        // A child the executor runs itself never passes through `execute_step`, so its first
        // step's v3 limits, and any call the executor would drop, are refused here, before any
        // child starts. As for a step refused whole, the executor withdraws its approval.
        if spawn.children.iter().zip(&taken).any(|(c, &own)| {
            own && (step_has_unhonoured_v3_fields(&c.directive.v3) || self.exec.refuses_child(c))
        }) {
            self.exec.step_refused();
            return Err(BrainClientError::UnsupportedStep);
        }
        let mut summaries = Vec::with_capacity(spawn.children.len());
        for (child, taken) in spawn.children.into_iter().zip(taken) {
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
            let child_id = child.child_run_id.clone();
            if taken {
                let exec = self.exec.clone();
                let cancel = self.cancel.clone();
                let parent = parent_id.to_owned();
                let ran =
                    tokio::task::spawn_blocking(move || exec.run_child(&parent, child, &cancel))
                        .await
                        .map_err(|_| {
                            BrainClientError::Protocol("the child run stopped".into())
                        })??;
                let st = match ran.outcome {
                    ChildOutcome::Completed => status::COMPLETED,
                    ChildOutcome::Escalated => status::ESCALATED,
                    ChildOutcome::Halted => status::HALTED,
                };
                self.store.update_run(
                    &child_id,
                    &RunUpdate {
                        status: Some(st),
                        run_token: Some(&ran.completion_proof),
                        ..Default::default()
                    },
                )?;
                summaries.push(ChildRunSummary {
                    child_run_id: child_id,
                    outcome: ran.outcome,
                    completion_proof: ran.completion_proof,
                });
                continue;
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
                    if code == BrainClientError::UnsupportedStep.stable_code() {
                        return Err(BrainClientError::UnsupportedStep);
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
            action_outcome: None,
            action_key: None,
            requirements: None,
            debug: None,
            coding: None,
            review_issues: None,
            filed_issue: None,
            executed_role: None,
            v3: Default::default(),
        })
    }

    /// Executes one directive's calls on a blocking thread. The directive is moved into that
    /// task and dropped there; the returned receipt carries digests only (and for
    /// `desktop-triage`, only closed stage/label fields), with the reasons, if any, the run
    /// ends here once that receipt is sent.
    async fn execute_step(
        &self,
        run_id: &str,
        depth: u8,
        is_triage: bool,
        directive: StepDirective,
    ) -> BrainResult<(StepReceipt, StepStops)> {
        let exec = self.exec.clone();
        let cancel = self.cancel.clone();
        let run_id = run_id.to_owned();
        let task = tokio::task::spawn_blocking(move || {
            let directive = directive;
            let stage_id = directive.stage_id.clone();
            let unhonoured_step = step_has_unhonoured_v3_fields(&directive.v3);
            let asks_delivery = directive.exact_calls.iter().any(|c| {
                matches!(c, ExactCall::GitAction { action_key, .. } if is_delivery_action(action_key))
            });
            let calls: Vec<ExactCall> = if unhonoured_step {
                Vec::new()
            } else if directive.exact_calls.is_empty() {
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
            let mut outcomes = Vec::with_capacity(calls.len().max(1));
            if unhonoured_step {
                // None of the step's calls run (see `step_has_unhonoured_v3_fields`).
                exec.step_refused();
                outcomes.push(CallOutcome::blocked("unsupported"));
            }
            let mut action: Option<(String, ActionOutcome)> = None;
            for call in &calls {
                if cancel.is_cancelled() {
                    break;
                }
                let o = exec.execute(&ctx, call);
                // One delivery action per stage: a `git_action` naming it, or an executor that
                // reported an outcome on a stage named after it.
                let key = match call {
                    ExactCall::GitAction { action_key, .. } if is_delivery_action(action_key) => {
                        Some(action_key.as_str())
                    }
                    _ if o.action_outcome.is_some() && is_delivery_action(&stage_id) => {
                        Some(stage_id.as_str())
                    }
                    // `file_issue` reports its own outcome (done, needs_approval, denied); a
                    // client that cannot file says `blocked` with the note `unsupported`.
                    ExactCall::FileIssue(_) if o.action_outcome.is_some() => {
                        Some(crate::protocol::file_issue::ACTION_KEY)
                    }
                    _ => None,
                };
                if let Some(key) = key {
                    if let Some(out) = derive_action_outcome(&o) {
                        action = Some((key.to_owned(), out));
                    }
                }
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
            let stops = StepStops {
                restrictions_unenforced: has_outcome_note("provider_turn.restrictions_unenforced"),
                no_workspace: has_outcome_note("provider_turn.no_workspace")
                    || has_outcome_note("verify_gate.no_workspace")
                    || has_outcome_note("git_action.no_workspace"),
                unsupported: unhonoured_step
                    || (asks_delivery
                        && outcomes
                            .iter()
                            .any(|o| o.note.as_deref() == Some("unsupported"))),
            };
            let mut receipt = if is_triage || is_desktop_triage_stage(&stage_id) {
                build_desktop_triage_receipt(&stage_id, outcomes)
            } else {
                let mut r = build_receipt(outcomes);
                if let Some((key, out)) = action {
                    r.action_key = Some(key);
                    r.action_outcome = Some(out);
                }
                r
            };
            if is_sync && receipt.changed.is_none() {
                receipt.changed = Some(false);
            }
            (receipt, stops, cancel.is_cancelled())
        });
        let (receipt, stops, cancelled) = task
            .await
            .map_err(|_| BrainClientError::Local("step executor task failed".into()))?;
        if cancelled {
            return Err(BrainClientError::Cancelled);
        }
        Ok((receipt, stops))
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
        wait: AwaitHumanDirective,
    ) -> BrainResult<Option<NextStepResponse>> {
        if !is_wire_id(&wait.wait_id) {
            return Err(BrainClientError::Protocol(
                "await_human carries an invalid wait_id".into(),
            ));
        }
        let note = self.exec.wait_note(&wait);
        // v3: the person's free text stays on this machine; only the choice is sent.
        let answer_stays_local = wait.v3.answer_stays_local;
        let pending = PendingHuman::from_directive(run_id, wait).with_local_note(note.as_deref());
        let wait_id = pending.wait_id.clone();
        // `expires_at_ms == 0` means no deadline; human waits never expire locally.
        let _has_deadline = pending.expires_at_ms > 0;
        let mut rx = self.waits.register(pending);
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
                    let Ok((answer, delivered)) = got else {
                        return Err(BrainClientError::Local("the wait was closed".into()));
                    };
                    let res = self.send_answer(run_id, run_token, answer, answer_stays_local).await;
                    let _ = delivered.send(res.as_ref().map(|_| ()).map_err(Clone::clone));
                    return res.map(Some);
                }
                _ = tokio::time::sleep(tick) => {
                    if self.wait_closed_by_cell(run_token, &wait_id, &mut after_seq).await? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// `POST /v1/workflows/respond` with the answer; its text is wiped from memory afterwards.
    /// When the wait says `answer_stays_local`, the free text is never put on the wire.
    async fn send_answer(
        &self,
        run_id: &str,
        run_token: &str,
        answer: HumanAnswer,
        answer_stays_local: bool,
    ) -> BrainResult<NextStepResponse> {
        // Retries of the same answer replay instead of answering twice.
        let cid = sha256_hex(format!("respond\0{run_id}\0{}", answer.wait_id).as_bytes());
        let mut req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: Some(answer.wait_id.clone()),
            choice: Some(answer.choice.clone()),
            answer: if answer_stays_local {
                None
            } else {
                answer.answer.as_ref().map(|a| a.as_str().to_owned())
            },
            answered_by: Some(answer.answered_by),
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
            if (e.kind == event_kind::RUN_HUMAN_WAIT_EXPIRED && this_wait)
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
        // Unsupported fails closed: no `denied`, so no fallback delivery.
        assert_eq!(
            derive_action_outcome(&CallOutcome::blocked("unsupported")),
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
            v3: Default::default(),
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
                    },
                    WaitOption {
                        id: "not an id".into(),
                        label: "x".into(),
                    },
                ],
                action_key: Some("merge".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 1,
                questions: Vec::new(),
                v3: Default::default(),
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
                    },
                    WaitOption {
                        id: "abort".into(),
                        label: "Stop this work".into(),
                    },
                ],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 0,
                questions: Vec::new(),
                v3: Default::default(),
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
                }],
                action_key: Some("merge".into()),
                assumed: None,
                assumption_reason: None,
                expires_at_ms: 1_900_000_000_000,
                questions: Vec::new(),
                v3: Default::default(),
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
}
