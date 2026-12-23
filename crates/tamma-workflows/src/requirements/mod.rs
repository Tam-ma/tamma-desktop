//! The requirements stage every work request goes through before planning.
//!
//! A chat message to Tamma, an issue or a connector item that starts work first gathers its
//! requirements: Tamma asks the person plain questions (only what changes the work), folds the
//! answers in, asks again only when a real new question came up (at most `max_rounds` rounds),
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
    /// A choice only the person may pick.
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
pub(crate) fn auto_answer_allowed(wait: &ReqWait, choice: &str) -> bool {
    !wait.options.iter().any(|o| o.orchestrator)
        || wait.expires_at_ms.is_some()
        || wait
            .options
            .iter()
            .any(|o| o.id == choice && o.orchestrator)
}

/// Whether Tamma itself (the Orchestrator, or a debug hand-off) may pick `choice` on `wait`.
/// When the flow flagged some options for the Orchestrator, only a flagged option, whatever
/// the deadline: the flags are the flow's decision of what Tamma may pick. Without flags the
/// wait is answered as before they existed. The deadline clause of [`auto_answer_allowed`] is
/// the automation dial's, never Tamma's own answer.
pub(crate) fn tamma_answer_allowed(wait: &ReqWait, choice: &str) -> bool {
    !wait.options.iter().any(|o| o.orchestrator)
        || wait
            .options
            .iter()
            .any(|o| o.id == choice && o.orchestrator)
}

/// The answer rule for `by` (`person`, `orchestrator`, Tamma's own hand-off, or the
/// automation dial) picking `choice` on `wait`.
pub(crate) fn answer_allowed(wait: &ReqWait, by: &str, choice: &str) -> bool {
    match by {
        crate::orc::asks::PERSON => true,
        crate::orc::asks::BY | crate::devruns::driver::HANDOFF => {
            tamma_answer_allowed(wait, choice)
        }
        _ => auto_answer_allowed(wait, choice),
    }
}

impl ReqWait {
    /// The choices the flow lets the Orchestrator pick, in order. Empty: the wait is answered
    /// as before this flag existed.
    pub fn orchestrator_options(&self) -> Vec<String> {
        self.options
            .iter()
            .filter(|o| o.orchestrator)
            .map(|o| o.id.clone())
            .collect()
    }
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

/// Where the policy runs: here ([`LocalBackend`]) or on the server (the daemon's Brain backend).
/// Every call is idempotent for the same arguments (retries replay).
pub trait RequirementsBackend: Send + Sync + std::fmt::Debug {
    /// `adl.requirements` or `desktop-requirements`.
    fn workflow_id(&self) -> &'static str;
    /// `local` or `brain`.
    fn engine(&self) -> &'static str;
    fn start(
        &self,
        run_id: &str,
        ctx: &RunContext,
        max_rounds: u32,
        now_ms: i64,
    ) -> Result<Advance>;
    fn next_step(
        &self,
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

    fn start(&self, _: &str, _: &RunContext, max_rounds: u32, _: i64) -> Result<Advance> {
        Self::advance(policy::State::initial(max_rounds, self.wait_secs))
    }

    fn next_step(
        &self,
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

#[cfg(test)]
mod answer_rule_tests {
    use super::*;

    fn wait(options: &[(&str, bool)], expires_at_ms: Option<i64>) -> ReqWait {
        ReqWait {
            wait_id: "w-1".into(),
            stage_id: "approve".into(),
            kind: "plan_decision".into(),
            reason_code: None,
            question: "Go on?".into(),
            options: options
                .iter()
                .map(|(id, marked)| WaitChoice::new(id, id).for_orchestrator(*marked))
                .collect(),
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms,
        }
    }

    const ORC: &str = crate::orc::asks::BY;
    const HANDOFF: &str = crate::devruns::driver::HANDOFF;
    const DIAL: &str = "automation";

    /// A wait the flow flagged takes only a flagged option from Tamma itself (the
    /// Orchestrator, or a debug hand-off), with a deadline or without one.
    #[test]
    fn a_flagged_wait_takes_only_a_flagged_option_from_tamma_whatever_its_deadline() {
        for expires in [None, Some(1_900_000_000_000)] {
            let w = wait(&[("repair", true), ("abort", false)], expires);
            for by in [ORC, HANDOFF] {
                assert!(answer_allowed(&w, by, "repair"), "{by} {expires:?}");
                assert!(!answer_allowed(&w, by, "abort"), "{by} {expires:?}");
            }
            assert!(answer_allowed(&w, crate::orc::asks::PERSON, "abort"));
        }
    }

    /// The dial's own answer keeps #1096's rule: on a flagged wait it is held to the flags
    /// only when the wait has no deadline.
    #[test]
    fn the_dial_keeps_the_deadline_rule() {
        let flagged = [("repair", true), ("abort", false)];
        assert!(!answer_allowed(&wait(&flagged, None), DIAL, "abort"));
        assert!(answer_allowed(
            &wait(&flagged, Some(1_900_000_000_000)),
            DIAL,
            "abort"
        ));
        assert!(answer_allowed(&wait(&flagged, None), DIAL, "repair"));
    }

    /// Without flags every answerer is answered as before the flags existed.
    #[test]
    fn a_wait_without_flags_is_answered_as_before() {
        let w = wait(&[("approve", false), ("change", false)], None);
        for by in [ORC, HANDOFF, DIAL, crate::orc::asks::PERSON] {
            assert!(answer_allowed(&w, by, "approve"), "{by}");
            assert!(answer_allowed(&w, by, "change"), "{by}");
        }
    }
}
