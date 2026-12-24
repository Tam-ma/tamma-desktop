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
    /// Marked for the Orchestrator (`orchestrator: true` on the wire): by the cell, a flow, or
    /// this computer's wait builder. Unmarked, the choice is the person's.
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

    /// A choice this computer's wait builder marks for the Orchestrator.
    pub fn for_orc(id: &str, label: &str) -> Self {
        Self::new(id, label).for_orchestrator(true)
    }

    /// This choice, marked (or not) for the Orchestrator as the cell sent it.
    #[must_use]
    pub fn for_orchestrator(mut self, marked: bool) -> Self {
        self.orchestrator = marked;
        self
    }
}

/// Whether an answer not given by the person (the Orchestrator, the dial, the late `change`)
/// may pick `choice` on `wait` of a requirements, debug or coding run.
///
/// One rule: such an answer picks only an option the wait marked `orchestrator`. An unmarked
/// option is the person's, on every wait. Who marks: this computer's own wait builders (for
/// the options the Orchestrator may pick), a declarative flow's `waits` (read by its
/// backend), and Tamma AI's cell on the waits it sends. A deadline never widens this: when it
/// passes, the run takes the wait's own expiry path (or keeps waiting).
///
/// Some options are never marked, by anyone: ending a run ([`ENDS_RUN`], a code floor for
/// good: the wire marks no option as the one that ends the run, and Desktop stops a run on it
/// as "stopped by the person"), going past or resetting a cap ([`goes_past_a_cap`]), and
/// finishing the work with a known issue or as tech debt ([`accepts_as_done`]). The last two
/// stay floors here, refusing a mark that says otherwise, until the flows repository's own
/// check of its marks exists next to this crate's check of its builders.
///
/// These runs are never catalog flows: Tamma AI starts them only as `desktop-requirements`,
/// `desktop-debug` or `desktop-coding` (the starts refuse any other flow). A catalog flow's
/// wait takes the full answer rule on the run path instead (`HumanWaits::answer`).
pub(crate) fn auto_answer_allowed(wait: &ReqWait, choice: &str) -> bool {
    !never_marked(wait, choice)
        && wait
            .options
            .iter()
            .any(|o| o.id == choice && o.orchestrator)
}

/// The options of `wait` only the person may pick ([`auto_answer_allowed`] refuses them), and
/// whether that is all of them (the Orchestrator has nothing to try: the wait goes to the
/// person at once, never held for it).
pub(crate) fn person_only(wait: &ReqWait) -> (Vec<String>, bool) {
    let ids: Vec<String> = wait
        .options
        .iter()
        .filter(|o| !auto_answer_allowed(wait, &o.id))
        .map(|o| o.id.clone())
        .collect();
    let all = ids.len() == wait.options.len();
    (ids, all)
}

/// Whether `choice` on `wait` is one no wait may mark for the Orchestrator: it ends the run,
/// goes past or resets a cap, or finishes the work as done.
pub(crate) fn never_marked(wait: &ReqWait, choice: &str) -> bool {
    choice == ENDS_RUN || goes_past_a_cap(wait, choice) || accepts_as_done(wait, choice)
}

/// Whether `choice` goes on past a cap the wait says the run reached, which only the person
/// may do: another self-review round (`retry`, or a re-design, `replan`) at the round cap
/// (`coding::ROUND_CAP_REACHED`, the runaway guard), going on (`more_info`) at the step
/// limit (`debug::STEP_LIMIT_REACHED`), the fix-round limit (`debug::FIX_ROUNDS_REACHED`),
/// the reproduction-try limit (`debug::NOT_REPRODUCED`) or the hypothesis-round limit
/// (`debug::NO_ROOT_CAUSE`), and going on (`retry`, which extends the bound) at a declarative
/// flow's `max_steps`, `max_rounds` or `max_review_rounds`. The wire marks no option as the
/// one that goes past a cap, so the reason codes are the floor.
fn goes_past_a_cap(wait: &ReqWait, choice: &str) -> bool {
    use crate::devruns::{coding, debug, flow_backend};
    match wait.reason_code.as_deref() {
        Some(coding::ROUND_CAP_REACHED) => {
            choice == coding::CHOICE_RETRY || choice == coding::CHOICE_REPLAN
        }
        Some(
            debug::STEP_LIMIT_REACHED
            | debug::FIX_ROUNDS_REACHED
            | debug::NOT_REPRODUCED
            | debug::NO_ROOT_CAUSE,
        ) => choice == coding::CHOICE_MORE_INFO,
        Some(
            flow_backend::REASON_MAX_STEPS
            | flow_backend::REASON_MAX_ROUNDS
            | flow_backend::REASON_MAX_REVIEW_ROUNDS,
        ) => choice == coding::CHOICE_RETRY,
        _ => false,
    }
}

/// Whether `choice` finishes a stuck or capped self-review's work as done, with its findings
/// recorded as a known issue or deferred as tech debt (`known_issue*`, `tech_debt*`): only the
/// person accepts work as done.
fn accepts_as_done(wait: &ReqWait, choice: &str) -> bool {
    use crate::devruns::coding;
    coding::is_review_decision(wait.reason_code.as_deref())
        && [
            coding::CHOICE_KNOWN_ISSUE,
            coding::CHOICE_KNOWN_ISSUE_FIX_NEXT,
            coding::CHOICE_TECH_DEBT,
            coding::CHOICE_TECH_DEBT_FIX_NEXT,
        ]
        .contains(&choice)
}

/// The choice that stops a coding or debugging run (`coding::CHOICE_ABORT`, which
/// `debug::CHOICE_ABORT` re-exports): only the person ends a run.
pub(crate) const ENDS_RUN: &str = crate::devruns::coding::CHOICE_ABORT;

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
    use super::{auto_answer_allowed, never_marked, person_only, ReqWait, WaitChoice, ENDS_RUN};
    use crate::devruns::{coding, debug, flow_backend, missing_tool};

    const SOON: i64 = 1_900_000_000_000;
    const PAST: i64 = 1;

    fn wait(reason: &str, deadline: Option<i64>, options: &[(&str, bool)]) -> ReqWait {
        ReqWait {
            wait_id: "w".into(),
            stage_id: "s".into(),
            kind: "question".into(),
            reason_code: Some(reason.into()),
            question: "Go on?".into(),
            options: options
                .iter()
                .map(|(id, marked)| WaitChoice::new(id, id).for_orchestrator(*marked))
                .collect(),
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: deadline,
        }
    }

    /// One rule: a non-person picks only a marked option. An unmarked one is the person's on
    /// every wait, whatever the wait is and whether anything else is marked; a deadline, ahead
    /// or passed, changes nothing.
    #[test]
    fn a_non_person_picks_only_a_marked_option_deadline_or_not() {
        let waits = [
            (debug::REPEATING, coding::CHOICE_MORE_INFO),
            (missing_tool::MISSING_TOOL, missing_tool::CHOICE_PROCEED),
            (coding::REVIEW_STUCK, coding::CHOICE_RETRY),
            (coding::RED_TESTS_EDITED, coding::CHOICE_RESTORE_RED_TESTS),
            ("requirements_review", super::policy::CHOICE_APPROVE),
            ("file_issue", "skip"),
            (flow_backend::REASON_FLOW_ESCALATED, coding::CHOICE_RETRY),
        ];
        for (reason, choice) in waits {
            for deadline in [None, Some(SOON), Some(PAST)] {
                let alone = wait(reason, deadline, &[(choice, false)]);
                assert!(!auto_answer_allowed(&alone, choice), "{reason} {deadline:?}");
                let beside = wait(reason, deadline, &[(choice, false), ("other", true)]);
                assert!(!auto_answer_allowed(&beside, choice), "{reason} {deadline:?}");
                assert!(auto_answer_allowed(&beside, "other"), "{reason} {deadline:?}");
                let marked = wait(reason, deadline, &[(choice, true)]);
                assert!(auto_answer_allowed(&marked, choice), "{reason} {deadline:?}");
            }
        }
    }

    /// Ending a run, going past a cap and accepting the work as done are never a non-person's
    /// answer, even marked: the floors refuse a mark that says otherwise.
    #[test]
    fn no_mark_makes_ending_a_run_going_past_a_cap_or_accepting_as_done_a_non_persons() {
        let done = [
            coding::CHOICE_KNOWN_ISSUE,
            coding::CHOICE_KNOWN_ISSUE_FIX_NEXT,
            coding::CHOICE_TECH_DEBT,
            coding::CHOICE_TECH_DEBT_FIX_NEXT,
        ];
        let mut floored: Vec<(&str, &str)> = vec![
            (coding::ROUND_CAP_REACHED, coding::CHOICE_RETRY),
            (coding::ROUND_CAP_REACHED, coding::CHOICE_REPLAN),
            (debug::STEP_LIMIT_REACHED, coding::CHOICE_MORE_INFO),
            (debug::FIX_ROUNDS_REACHED, coding::CHOICE_MORE_INFO),
            (debug::NOT_REPRODUCED, coding::CHOICE_MORE_INFO),
            (debug::NO_ROOT_CAUSE, coding::CHOICE_MORE_INFO),
            (flow_backend::REASON_MAX_STEPS, coding::CHOICE_RETRY),
            (flow_backend::REASON_MAX_ROUNDS, coding::CHOICE_RETRY),
            (flow_backend::REASON_MAX_REVIEW_ROUNDS, coding::CHOICE_RETRY),
            (debug::REPEATING, ENDS_RUN),
            (coding::NEEDS_DEBUG, ENDS_RUN),
            (flow_backend::REASON_FLOW_ESCALATED, ENDS_RUN),
        ];
        for reason in [coding::REVIEW_STUCK, coding::ROUND_CAP_REACHED] {
            floored.extend(done.iter().map(|d| (reason, *d)));
        }
        for (reason, choice) in floored {
            for deadline in [None, Some(SOON), Some(PAST)] {
                let w = wait(reason, deadline, &[(choice, true)]);
                assert!(never_marked(&w, choice), "{reason} {choice}");
                assert!(!auto_answer_allowed(&w, choice), "{reason} {choice} {deadline:?}");
            }
        }
        // The same options elsewhere are no floor: a direction at a real repeat, a stuck
        // review's direction, a flow step's own escalation.
        for (reason, choice) in [
            (debug::REPEATING, coding::CHOICE_MORE_INFO),
            (coding::REVIEW_STUCK, coding::CHOICE_RETRY),
            (flow_backend::REASON_FLOW_ESCALATED, coding::CHOICE_RETRY),
        ] {
            assert!(!never_marked(&wait(reason, None, &[(choice, true)]), choice), "{reason}");
        }
        assert_eq!(ENDS_RUN, debug::CHOICE_ABORT);
    }

    /// Every wait this computer builds marks exactly the options the Orchestrator could pick
    /// on 0.1.71, less the ones no one may mark (ending the run, going past or resetting a
    /// cap, accepting the work as done), and never marks one of those. (A declarative flow's
    /// waits are marked by the flow: its own test, through the driver.)
    #[test]
    fn every_wait_builder_marks_what_the_orchestrator_may_pick_and_never_a_floor() {
        let waits = [
            coding::every_wait_for_tests(),
            debug::every_wait_for_tests(),
            super::policy::every_wait_for_tests(),
        ]
        .concat();
        for w in &waits {
            for o in &w.options {
                assert!(
                    !(o.orchestrator && never_marked(w, &o.id)),
                    "{:?} marks {}",
                    w.reason_code,
                    o.id
                );
            }
        }
        let marked: Vec<(String, Vec<String>)> = waits
            .iter()
            .map(|w| {
                let mut ids: Vec<String> = w
                    .options
                    .iter()
                    .filter(|o| o.orchestrator)
                    .map(|o| o.id.clone())
                    .collect();
                ids.sort();
                (w.reason_code.clone().unwrap_or_default(), ids)
            })
            .collect();
        let row = |reason: &str, ids: &[&str]| {
            (
                reason.to_owned(),
                ids.iter().map(|i| (*i).to_owned()).collect::<Vec<_>>(),
            )
        };
        let debug_waits = |back: &[&str]| {
            let with = |ids: &[&str]| {
                let mut v: Vec<&str> = ids.iter().copied().chain(back.iter().copied()).collect();
                v.sort_unstable();
                v
            };
            vec![
                row("clarifying_questions", &with(&["answer", "escalate", "proceed"])),
                row(debug::NOT_REPRODUCED, &with(&["escalate", "no_repro"])),
                row(debug::NO_ROOT_CAUSE, &with(&["escalate"])),
                row(missing_tool::MISSING_TOOL, &with(&["more_info", "proceed"])),
                row(debug::REPEATING, &with(&["more_info"])),
                row(debug::STEP_LIMIT_REACHED, &with(&[])),
                row(debug::FIX_ROUNDS_REACHED, &with(&[])),
            ]
        };
        let mut expected = vec![
            row(coding::REVIEW_STUCK, &["retry"]),
            row(coding::ROUND_CAP_REACHED, &[]),
            row(coding::NEEDS_DEBUG, &[]),
            row(coding::RED_TESTS_EDITED, &["approve_red_edit", "restore_red_tests"]),
            row(debug::REPEATING, &["more_info"]),
            row(debug::STEP_LIMIT_REACHED, &[]),
            row(missing_tool::MISSING_TOOL, &["more_info", "proceed"]),
        ];
        expected.extend(debug_waits(&[]));
        expected.extend(debug_waits(&["back_to_coding"]));
        expected.push(row("clarifying_questions", &["answer", "escalate"]));
        expected.push(row("requirements_review", &["approve", "change"]));
        assert_eq!(marked, expected);
    }

    /// A wait whose options are all the person's goes to the person at once.
    #[test]
    fn a_wait_with_only_the_persons_options_says_so() {
        let w = wait(
            debug::STEP_LIMIT_REACHED,
            None,
            &[(coding::CHOICE_MORE_INFO, true), (ENDS_RUN, false)],
        );
        assert_eq!(person_only(&w), (vec!["more_info".into(), "abort".into()], true));
        let w = wait(
            debug::REPEATING,
            None,
            &[(coding::CHOICE_MORE_INFO, true), (ENDS_RUN, false)],
        );
        assert_eq!(person_only(&w), (vec!["abort".into()], false));
    }
}
