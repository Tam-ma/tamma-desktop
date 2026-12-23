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

/// Whether an answer not given by the person (the Orchestrator, the dial, the late `change`)
/// may pick `choice` on `wait` of a requirements, debug or coding run.
///
/// - A wait whose options Tamma AI marked for the Orchestrator takes such an answer only for a
///   marked option. A deadline never widens this: when it passes, the run takes the wait's own
///   expiry path (or keeps waiting), it never has a non-person pick an option.
/// - [`ENDS_RUN`] is never such an answer (a safety floor: the wire marks no option as the one
///   that ends the run, and Desktop stops a run on it as "stopped by the person").
/// - Neither is going on past a cap ([`goes_past_a_cap`]) nor accepting a stuck or capped
///   review's work as done ([`accepts_as_done`]), safety floors too.
/// - Otherwise the run's own gates decide (the dial's level, the person-only waits).
///
/// These runs are never catalog flows: Tamma AI starts them only as `desktop-requirements`,
/// `desktop-debug` or `desktop-coding` (the starts refuse any other flow). A catalog flow's
/// wait takes the full answer rule on the run path instead (`HumanWaits::answer`).
pub(crate) fn auto_answer_allowed(wait: &ReqWait, choice: &str) -> bool {
    choice != ENDS_RUN
        && !goes_past_a_cap(wait, choice)
        && !accepts_as_done(wait, choice)
        && (!wait.options.iter().any(|o| o.orchestrator)
            || wait
                .options
                .iter()
                .any(|o| o.id == choice && o.orchestrator))
}

/// Whether `choice` goes on past a cap the wait says the run reached, which only the person
/// may do: another self-review round (`retry`, or a re-design, `replan`) at the round cap
/// (`coding::ROUND_CAP_REACHED`, the runaway guard), or going on (`more_info`) at the step
/// limit (`debug::STEP_LIMIT_REACHED`), the fix-round limit (`debug::FIX_ROUNDS_REACHED`),
/// the reproduction-try limit (`debug::NOT_REPRODUCED`) or the hypothesis-round limit
/// (`debug::NO_ROOT_CAUSE`). The wire marks no option as the one that goes past a
/// cap, so the reason codes are the floor.
fn goes_past_a_cap(wait: &ReqWait, choice: &str) -> bool {
    use crate::devruns::{coding, debug};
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
    use super::{auto_answer_allowed, ReqWait, WaitChoice, ENDS_RUN};
    use crate::devruns::{coding, debug, missing_tool};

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

    /// The waits only a person may answer, as these runs ask them: each with the option a
    /// non-person may not pick, and one the wait marked for the Orchestrator.
    fn person_only() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            // Ending a run.
            (debug::REPEATING, ENDS_RUN, coding::CHOICE_MORE_INFO),
            (
                missing_tool::MISSING_TOOL,
                ENDS_RUN,
                coding::CHOICE_MORE_INFO,
            ),
            // Going past the step limit (the round cap has no option left for a non-person:
            // its own test below).
            (
                debug::STEP_LIMIT_REACHED,
                coding::CHOICE_MORE_INFO,
                coding::CHOICE_TECH_DEBT,
            ),
            // Accepting a stuck review's work as done.
            (
                coding::REVIEW_STUCK,
                coding::CHOICE_KNOWN_ISSUE,
                coding::CHOICE_RETRY,
            ),
            (
                coding::REVIEW_STUCK,
                coding::CHOICE_TECH_DEBT_FIX_NEXT,
                coding::CHOICE_REPLAN,
            ),
            // Undoing the red tests' edit.
            (
                coding::RED_TESTS_EDITED,
                coding::CHOICE_RESTORE_RED_TESTS,
                coding::CHOICE_RETRY,
            ),
            // An approval.
            (
                "approve",
                super::policy::CHOICE_APPROVE,
                super::policy::CHOICE_CHANGE,
            ),
            // An outside effect that cannot be checked first (filing an issue).
            ("file_issue", "approve", "skip"),
        ]
    }

    /// A deadline never widens who may answer: on a wait with marked options a non-person
    /// picks only a marked one, with the deadline ahead and after it has passed.
    #[test]
    fn a_deadline_never_lets_a_non_person_pick_an_unmarked_option() {
        for (reason, person_only, marked) in person_only() {
            for deadline in [None, Some(SOON), Some(PAST)] {
                let w = wait(reason, deadline, &[(person_only, false), (marked, true)]);
                assert!(
                    !auto_answer_allowed(&w, person_only),
                    "{reason} {deadline:?} {person_only}"
                );
                assert!(
                    auto_answer_allowed(&w, marked),
                    "{reason} {deadline:?} {marked}"
                );
            }
        }
    }

    /// Ending a run is never a non-person's answer, even marked, even with no marks at all.
    #[test]
    fn a_non_person_never_ends_a_run() {
        for deadline in [None, Some(SOON), Some(PAST)] {
            for marked in [false, true] {
                let w = wait(
                    debug::REPEATING,
                    deadline,
                    &[(ENDS_RUN, marked), (coding::CHOICE_MORE_INFO, false)],
                );
                assert!(!auto_answer_allowed(&w, ENDS_RUN), "{deadline:?} {marked}");
            }
        }
    }

    /// At the round cap a non-person has no choice at all: another round goes past the cap,
    /// and accepting the work as done is the person's, even marked, with or without a
    /// deadline. A stuck (not capped) review keeps the Orchestrator's one direction only.
    #[test]
    fn a_non_person_never_goes_past_the_round_cap_or_the_step_limit() {
        let done = [
            coding::CHOICE_KNOWN_ISSUE,
            coding::CHOICE_KNOWN_ISSUE_FIX_NEXT,
            coding::CHOICE_TECH_DEBT,
            coding::CHOICE_TECH_DEBT_FIX_NEXT,
        ];
        for deadline in [None, Some(SOON), Some(PAST)] {
            for marked in [false, true] {
                let mut options = vec![
                    (coding::CHOICE_RETRY, marked),
                    (coding::CHOICE_REPLAN, marked),
                ];
                options.extend(done.iter().map(|d| (*d, marked)));
                let capped = wait(coding::ROUND_CAP_REACHED, deadline, &options);
                for (choice, _) in &options {
                    assert!(
                        !auto_answer_allowed(&capped, choice),
                        "{deadline:?} {marked} {choice}"
                    );
                }
                let stuck = wait(coding::REVIEW_STUCK, deadline, &options);
                assert!(
                    auto_answer_allowed(&stuck, coding::CHOICE_RETRY),
                    "{deadline:?} {marked}"
                );
                for d in done {
                    assert!(!auto_answer_allowed(&stuck, d), "{deadline:?} {marked} {d}");
                }
                // The step limit: going on with a direction is the person's; a real repeat's
                // direction stays the Orchestrator's.
                let go_on = [(coding::CHOICE_MORE_INFO, marked)];
                for cap in [
                    debug::STEP_LIMIT_REACHED,
                    debug::FIX_ROUNDS_REACHED,
                    debug::NOT_REPRODUCED,
                    debug::NO_ROOT_CAUSE,
                ] {
                    let limit = wait(cap, deadline, &go_on);
                    assert!(
                        !auto_answer_allowed(&limit, coding::CHOICE_MORE_INFO),
                        "{cap} {deadline:?} {marked}"
                    );
                }
                let repeat = wait(debug::REPEATING, deadline, &go_on);
                assert!(
                    auto_answer_allowed(&repeat, coding::CHOICE_MORE_INFO),
                    "{deadline:?} {marked}"
                );
            }
        }
    }

    /// Every wait builder that offers to end the run offers it as [`ENDS_RUN`], so a new wait
    /// with another id for "stop" cannot get past the floor. Reads every source file of this
    /// crate (outside its test modules): each `WaitChoice::new(id, "label")` whose label stops,
    /// cancels or ends the run must name `CHOICE_ABORT` (one constant, `coding`'s), and every
    /// label must be a literal this check can read (or a `const` of the same file holding one).
    #[test]
    fn every_wait_option_that_ends_a_run_is_the_floors_constant() {
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    rust_files(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        /// The call's arguments, up to its closing parenthesis.
        fn args(rest: &str) -> &str {
            let (mut depth, mut in_str, mut esc) = (0_i32, false, false);
            for (i, c) in rest.char_indices() {
                match c {
                    _ if esc => esc = false,
                    '\\' if in_str => esc = true,
                    '"' => in_str = !in_str,
                    '(' if !in_str => depth += 1,
                    ')' if !in_str && depth == 0 => return &rest[..i],
                    ')' if !in_str => depth -= 1,
                    _ => {}
                }
            }
            panic!("an unclosed WaitChoice::new(");
        }
        let mut files = Vec::new();
        rust_files(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let (mut builders, mut end_run) = (0, 0);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            // Up to the file's test module: test-only waits end no real run.
            let code = text
                .lines()
                .take_while(|l| !(l.starts_with("mod ") && l.trim_end().ends_with("tests {")))
                .collect::<Vec<_>>()
                .join("\n");
            for (at, _) in code.match_indices("WaitChoice::new(") {
                let call = args(&code[at + "WaitChoice::new(".len()..]);
                let (id, label) = call.split_once(',').expect("WaitChoice::new(id, label)");
                // A literal, or a `const` of this file holding one.
                let named = label.trim().trim_end_matches(',').trim();
                let decl = format!("const {named}: &str = \"");
                let label = match label.split('"').nth(1) {
                    Some(l) => l,
                    None => code
                        .find(&decl)
                        .and_then(|at| code[at + decl.len()..].split('"').next())
                        .unwrap_or_else(|| {
                            panic!("{}: a label this check cannot read: {call}", file.display())
                        }),
                };
                builders += 1;
                let l = label.to_lowercase();
                if ["stop", "cancel", "abort", "end the run"]
                    .iter()
                    .any(|w| l.contains(w))
                {
                    end_run += 1;
                    assert!(
                        id.trim().ends_with("CHOICE_ABORT"),
                        "{}: `{label}` ends the run but its id is `{}`, not CHOICE_ABORT",
                        file.display(),
                        id.trim()
                    );
                }
            }
        }
        assert!(builders > 30, "the scan found the builders: {builders}");
        assert!(
            end_run >= 9,
            "the scan found the end-run options: {end_run}"
        );
        assert_eq!(ENDS_RUN, debug::CHOICE_ABORT);
    }

    /// A wait that marks nothing (the cell's own requirements, debug and coding flows, and
    /// this computer's waits) keeps the run's own gates: the dial, the Orchestrator's limits.
    #[test]
    fn a_wait_that_marks_nothing_leaves_the_answer_to_the_runs_own_gates() {
        for deadline in [None, Some(SOON), Some(PAST)] {
            let w = wait(
                "approve",
                deadline,
                &[
                    (super::policy::CHOICE_APPROVE, false),
                    (super::policy::CHOICE_CHANGE, false),
                ],
            );
            assert!(auto_answer_allowed(&w, super::policy::CHOICE_APPROVE));
            assert!(auto_answer_allowed(&w, super::policy::CHOICE_CHANGE));
        }
    }
}
