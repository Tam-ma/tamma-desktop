//! The requirements stage every work request goes through before planning.
//!
//! A chat message to Tamma, an issue or a connector item that starts work first gathers its
//! requirements: Tamma asks the person plain questions (only what changes the work), folds the
//! answers in, asks again only when a real new question came up (with no limit on rounds),
//! then writes a requirements document (what is built, acceptance criteria, out of scope,
//! assumptions) for the person to approve. Planning reads the approved document and the final
//! review checks the result against it.
//!
//! **One policy, two places.** Signed in with a Tamma AI seat, the server workflow
//! `desktop-requirements` holds the policy ([`BRAIN_WORKFLOW_ID`]); without one, the same
//! [`policy`] runs here as `adl.requirements` ([`LOCAL_WORKFLOW_ID`]). Either way every stage
//! runs on this computer ([`stages`]), the run is recorded in the same local store and shown
//! by the same UI. The driver talks to a [`RequirementsBackend`]: [`LocalBackend`] or the
//! daemon's Brain backend.
//!
//! **What stays here.** The request text, the answers, the clarified requirement and the
//! document never leave this computer and never go into events. The server keeps only the
//! questions and the document's hash; events carry ids, stages and counts.

pub mod assumed;
pub mod policy;
pub mod stages;

pub(crate) mod driver;
#[cfg(feature = "test-fixtures")]
pub use driver::test_hooks;
mod routing;
pub(crate) mod store;

use serde::{Deserialize, Serialize};

pub use driver::{
    RequirementsConfig, RequirementsGate, RequirementsHandoff, RequirementsOrigin,
    RequirementsSource, ROUTES,
};
pub use routing::{classify_chat, route_chat, ChatRoute, ChatTarget};
pub use store::RequirementsRunRow;

use crate::error::Result;

/// The local engine's requirements workflow (no seat).
pub const LOCAL_WORKFLOW_ID: &str = "adl.requirements";
/// The server workflow (signed in, Desktop pool).
pub const BRAIN_WORKFLOW_ID: &str = "desktop-requirements";
/// What the server names as the next workflow; Desktop starts it itself.
pub const NEXT_WORKFLOW_ID: &str = "desktop-issue-cycle";

/// One question with its suggested answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReqQuestion {
    #[serde(default)]
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
}

/// One choice of a wait (`answer`, `proceed`, `escalate`, `approve`, `change`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitChoice {
    pub id: String,
    pub label: String,
    /// The cell marked this choice for the Orchestrator (`orchestrator: true` on the wire).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator: bool,
}

impl WaitChoice {
    pub fn new(id: &str, label: &str) -> Self {
        WaitChoice {
            id: id.into(),
            label: label.into(),
            orchestrator: false,
        }
    }

    /// This choice, marked (or not) for the Orchestrator as the cell sent it.
    #[must_use]
    pub fn for_orchestrator(mut self, marked: bool) -> Self {
        self.orchestrator = marked;
        self
    }
}

/// Whether an answer not given by the person may pick `choice` on `wait` of a requirements,
/// debug or coding run. These runs are never catalog flows: Tamma AI starts them only as
/// `desktop-requirements`, `desktop-debug` or `desktop-coding` (the starts refuse any other
/// flow), and those flows keep their automation. A catalog flow's wait takes the full answer
/// rule on the run path instead (`HumanWaits::answer`). What still holds here: a wait with no
/// deadline whose options Tamma AI marked for the Orchestrator takes an automatic answer only
/// for a marked option (this computer's own waits mark nothing).
///
/// A wait Tamma AI kept for the person after refusing an automatic answer
/// ([`ReqWait::person_only`]) takes no answer but the person's.
pub(crate) fn auto_answer_allowed(wait: &ReqWait, choice: &str) -> bool {
    if wait.person_only {
        return false;
    }
    !wait.options.iter().any(|o| o.orchestrator)
        || wait.expires_at_ms.is_some()
        || wait
            .options
            .iter()
            .any(|o| o.id == choice && o.orchestrator)
}

/// What a run waits on from the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReqWait {
    pub wait_id: String,
    pub stage_id: String,
    /// `question` (the questions) or `plan_decision` (approve the document).
    pub kind: String,
    #[serde(default)]
    pub reason_code: Option<String>,
    pub question: String,
    #[serde(default)]
    pub options: Vec<WaitChoice>,
    #[serde(default)]
    pub questions: Vec<ReqQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    /// Tamma AI refused an answer given on the person's behalf (`400 approval_requires_user`):
    /// the wait is the person's for good. Kept with the run's wait in the local store, so a
    /// restart never tries the automatic answer again. Never from the wire.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person_only: bool,
}

/// The document's digest: the only part of it that leaves this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocRef {
    pub sha256: String,
    pub byte_len: u64,
}

/// What the client does next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReqDecision {
    Execute {
        stage_id: String,
        step_seq: u32,
        /// The Brain step's original raw role (for debugging), when a Brain step drove this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brain_role: Option<String>,
        /// Earlier stages of this run whose saved results the step reads (`reads_stages`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads_stages: Vec<String>,
    },
    Await(ReqWait),
    Complete {
        document: Option<DocRef>,
        assumed: bool,
        next_workflow_id: Option<String>,
    },
    Escalate {
        stage_id: String,
        reason_code: String,
        message: String,
    },
    Halt {
        code: String,
        message: String,
    },
}

impl ReqDecision {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ReqDecision::Complete { .. } | ReqDecision::Escalate { .. } | ReqDecision::Halt { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Proceed,
    Clarify,
    Escalate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Succeeded,
    Failed,
    NeedsRevision,
    Blocked,
}

/// One stage's result: the fixed fields the policy reads. No request text, answers or document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReqReceipt {
    pub status: ReceiptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<ReqQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_questions: Option<bool>,
    /// `assess`: a bug whose cause is not known (the debug workflow will route on it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause_unknown: Option<bool>,
    /// `ask` with no question: what settled the open points ([`stages::SETTLED_BY_ANSWERS`] or
    /// [`stages::SETTLED_LEFT_TO_TAMMA`]), only for a backend that takes it
    /// ([`RequirementsBackend::settles_ask`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<DocRef>,
}

impl ReqReceipt {
    pub fn succeeded() -> Self {
        ReqReceipt {
            status: ReceiptStatus::Succeeded,
            verdict: None,
            questions: Vec::new(),
            new_questions: None,
            cause_unknown: None,
            settled_by: None,
            document: None,
        }
    }

    pub fn with_status(status: ReceiptStatus) -> Self {
        ReqReceipt {
            status,
            ..ReqReceipt::succeeded()
        }
    }
}

/// Where a run comes from on this computer (`run_context`). Only opaque ids: the thread and
/// project ids sent to the server are salted hashes of the local ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunContext {
    pub device_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub origin: String,
}

/// A backend's answer: the run token to send next time and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advance {
    pub token: String,
    pub decision: ReqDecision,
    /// The server's run id (`start` only).
    pub remote_run_id: Option<String>,
}

/// A run the server still has open (`POST /v1/workflows/active`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRun {
    pub remote_run_id: String,
    pub workflow_id: String,
    pub stage_id: String,
    pub stage_label: String,
    /// `human`, `step` or `children`.
    pub waiting_for: String,
    #[serde(default)]
    pub wait: Option<ReqWait>,
    pub round: u32,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub updated_at_ms: i64,
}

/// The server refused a receipt because it does not know [`ReqReceipt::settled_by`]; it recorded
/// nothing.
pub const SETTLED_BY_REFUSED: &str = "TAMMA_AI.SETTLED_BY_REFUSED";
/// The server already took another receipt for this step.
pub const OTHER_RECEIPT_TAKEN: &str = "TAMMA_AI.OTHER_RECEIPT_TAKEN";

/// Where the policy runs: here ([`LocalBackend`]) or on the server (the daemon's Brain backend).
/// Every call is idempotent for the same arguments (retries replay).
pub trait RequirementsBackend: Send + Sync + std::fmt::Debug {
    /// `adl.requirements` or `desktop-requirements`.
    fn workflow_id(&self) -> &'static str;
    /// `local` or `brain`.
    fn engine(&self) -> &'static str;
    fn start(&self, run_id: &str, ctx: &RunContext, now_ms: i64) -> Result<Advance>;
    /// `run_id` names the run in the log only.
    fn next_step(
        &self,
        run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &ReqReceipt,
        now_ms: i64,
    ) -> Result<Advance>;
    fn respond(
        &self,
        run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<&str>,
        now_ms: i64,
    ) -> Result<Advance>;
    fn cancel(&self, token: &str) -> Result<Advance>;
    /// Whether new runs can start here now (the Brain backend: signed in with a seat).
    fn available(&self) -> bool {
        true
    }
    /// Where the run of a step whose answer was lost is now, by the step's own token (the Brain
    /// backend only). A run that has ended answers with its ending.
    fn resume(&self, _run_id: &str, _token: &str) -> Result<Advance> {
        Err(crate::WorkflowError::internal(
            "this engine keeps no answers to ask for again",
        ))
    }
    /// Whether the server takes [`ReqReceipt::settled_by`] now, and asks again when an `ask`
    /// step brings neither a question nor that word. Read once, when the step's receipt is
    /// built: the kept receipt is sent as it is, whatever this says by then.
    fn settles_ask(&self) -> bool {
        false
    }
    /// Unfinished runs the server holds for this device and thread (`None`: not supported).
    fn active(&self, _thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        Ok(None)
    }
}

/// The policy on this computer. The token is the policy state itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalBackend {
    pub wait_secs: u64,
}

impl LocalBackend {
    fn load(token: &str) -> Result<policy::State> {
        serde_json::from_str(token).map_err(|_| {
            crate::WorkflowError::internal("the local requirements state is unreadable")
        })
    }

    fn advance(state: policy::State) -> Result<Advance> {
        Ok(Advance {
            decision: state.decision(),
            token: serde_json::to_string(&state)?,
            remote_run_id: None,
        })
    }
}

impl RequirementsBackend for LocalBackend {
    fn workflow_id(&self) -> &'static str {
        LOCAL_WORKFLOW_ID
    }

    fn engine(&self) -> &'static str {
        "local"
    }

    fn start(&self, _: &str, _: &RunContext, _: i64) -> Result<Advance> {
        Self::advance(policy::State::initial(self.wait_secs))
    }

    fn next_step(
        &self,
        _run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &ReqReceipt,
        now_ms: i64,
    ) -> Result<Advance> {
        let state = Self::load(token)?;
        // A stale delivery (the step already advanced) replays the current state.
        if state.stage != stage_id || state.steps + 1 != step_seq || state.pending.is_some() {
            return Self::advance(state);
        }
        Self::advance(state.advance(receipt, now_ms))
    }

    fn respond(
        &self,
        _run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<&str>,
        _now_ms: i64,
    ) -> Result<Advance> {
        let state = Self::load(token)?;
        match &state.pending {
            Some(w) if w.wait_id == wait_id => {
                Self::advance(state.apply_human_by(Some(choice), answered_by))
            }
            _ => Self::advance(state),
        }
    }

    fn cancel(&self, token: &str) -> Result<Advance> {
        Self::advance(Self::load(token)?.cancel())
    }
}
