//! Debugging and test-first coding runs: `desktop-debug` and `desktop-coding`.
//!
//! **Debug** investigates a bug whose cause is not known the way a senior engineer does:
//! gather the evidence, reproduce it where it happens, test one hypothesis at a time until one
//! cause is confirmed with evidence, write the cause down, have it reviewed, fix it at the cause
//! and verify the fix in the target runtime (a fix that masks the symptom is rejected).
//! Requirements and triage route a bug with an unknown cause here.
//!
//! **Coding** turns one code task into one tested change: design notes, failing tests (counted
//! from the real run), the smallest change that passes them, a refactor, running the change for
//! real, and a self-review. After the third failure at green it pauses with `needs_debug`;
//! Desktop runs a debug hunt for the failing task and answers with the confirmed root cause.
//!
//! **One policy, two places.** With a Tamma AI seat the server holds the policy
//! (`desktop-debug`, `desktop-coding`); without one the same policies run here
//! ([`debug`], [`coding`]) as `adl.debug` and `adl.coding`. Either way every stage runs on this
//! computer ([`stages`]), the run is recorded in the same local store and shown by the same UI.
//!
//! **What stays here.** The bug report, the task, the evidence, the hypotheses and every
//! document stay on this computer; the server and the events see closed values, opaque ids,
//! counts and document hashes. The counts and hashes the coding flow trusts (tests written and
//! failed, the red tests' hash, tests passing) come from the real test run and the files on
//! disk ([`trusted`]), never from the model's reply.

mod authority;
pub mod coding;
pub mod debug;
pub(crate) mod driver;
pub mod file_issue;
pub mod flow_backend;
pub mod missing_tool;
pub mod receipt;
pub mod refusal_check;
pub mod regression_proof;
pub mod review_loop;
pub mod runner_report;
pub mod shell;
pub mod stages;
pub(crate) mod store;
pub mod test_report;
pub(crate) mod tracked_guard;
pub mod trusted;
pub mod worktree_floors;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use driver::{
    labels_of, route_for, DebugRoute, DevChild, DevRunsConfig, DevStart, ANSWER_IS_THE_PERSONS,
    CAUSE_UNKNOWN_LABEL, MAX_INTERRUPTED_TURNS,
};
pub use receipt::{DocKind, DocSummary, StepReceipt};

/// The error a new debug or coding run gets when the flow store turned its local flow off
/// (an explicit `"enabled": false` on `adl.debug` or `adl.coding`). No built-in run takes its
/// place: off means off. No store entry, or a broken one, still runs the built-in path.
pub const FLOW_TURNED_OFF: &str = "DEVRUN.FLOW.TURNED_OFF";
/// The gate a work run waits on while the flow its next debug or coding run needs is turned
/// off: its request is kept, and it goes on by itself once the flow is on again.
pub const FLOW_OFF_GATE: &str = "flow_off";
/// Why work already waiting on [`FLOW_OFF_GATE`] stays waiting: a flow store is in use but no
/// index of it could be read (none saved, a damaged one, one signed by a key this app no longer
/// trusts, an address it cannot use), so whether the flow is on again is not known. It fails
/// closed: the work goes on once an index loads, which Tamma keeps trying on its own.
pub const FLOW_STORE_UNREADABLE: &str = "flow_store_unreadable";
/// Why work already waiting on [`FLOW_OFF_GATE`] stays waiting: the flow store address this
/// Tamma was started with cannot be used, so the store is never asked. Nothing retries: the
/// work goes on once Tamma starts with a usable address, or the person cancels it.
pub const FLOW_STORE_ADDRESS_UNUSABLE: &str = "flow_store_address_unusable";
/// Why work already waiting on [`FLOW_OFF_GATE`] stays waiting: Tamma could not set up its
/// connection to the flow store in this session, so the store is never asked. The work goes on
/// once a restart sets it up, or the person cancels it.
pub const FLOW_STORE_CLIENT_UNUSABLE: &str = "flow_store_client_unusable";

/// What keeps a new run of a kind from starting ([`flow_off`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FlowOff {
    /// The flow of its tree that is off, or whose switch cannot be read.
    pub flow_id: String,
    /// [`crate::shared_flows::TURNED_OFF`], or [`crate::shared_flows::SWITCH_UNREADABLE`].
    pub reason: &'static str,
}

/// What keeps a new `kind` run on this computer from starting: the first flow of its tree the
/// flow store turned off, as a shared flow's start walks `requires.flows`, or whose switch is
/// there but not a boolean (it cannot be read: held as off, fail closed). A coding run hands
/// off to debug, so debug is in coding's tree. A tree nested too deep to start
/// ([`crate::shared_flows::Refusal::TooDeep`]) is held as off too, named by the flow whose
/// start it refuses: no new run starts on a tree that could not run. `None` when the whole
/// tree is on.
pub(crate) fn flow_off(flows: &crate::shared_flows::Loaded, kind: Kind) -> Option<FlowOff> {
    let tree: &[Kind] = match kind {
        Kind::Coding => &[Kind::Coding, Kind::Debug],
        Kind::Debug => &[Kind::Debug],
    };
    tree.iter().find_map(|k| {
        let id = k.local_workflow_id();
        if flows.switch_unreadable.contains(id) {
            return Some(FlowOff {
                flow_id: id.to_owned(),
                reason: crate::shared_flows::SWITCH_UNREADABLE,
            });
        }
        flows.start_refused(id).map(|refused| FlowOff {
            flow_id: match refused {
                crate::shared_flows::Refusal::TurnedOff(off) => off,
                crate::shared_flows::Refusal::TooDeep => id.to_owned(),
            },
            reason: crate::shared_flows::TURNED_OFF,
        })
    })
}

/// [`FLOW_TURNED_OFF`] for a new `kind` run held back by `off` (named in the error's data as
/// `flow_id`, which the work run's wait records, with the kind as `run` and why as `reason`).
pub(crate) fn flow_turned_off(kind: Kind, off: &FlowOff) -> crate::WorkflowError {
    let unreadable = off.reason == crate::shared_flows::SWITCH_UNREADABLE;
    crate::WorkflowError::new(
        tamma_core::ErrorCode::Conflict,
        match (kind, unreadable) {
            (Kind::Debug, false) => {
                "Debugging is switched off in Tamma's flow store at the moment."
            }
            (Kind::Coding, false) => "Coding is switched off in Tamma's flow store at the moment.",
            (Kind::Debug, true) => {
                "Tamma can't read whether debugging is switched on in its flow store at the moment."
            }
            (Kind::Coding, true) => {
                "Tamma can't read whether coding is switched on in its flow store at the moment."
            }
        },
    )
    .with_data(
        serde_json::json!({"code": FLOW_TURNED_OFF, "flow_id": off.flow_id,
                                  "run": kind.as_str(), "reason": off.reason}),
    )
}

/// The refusal a [`flow_turned_off`] error carries: the kind of run it held back, and what held
/// it, as it was when the start was refused (never looked up again).
pub(crate) fn refusal_of(e: &crate::WorkflowError) -> Option<(Kind, FlowOff)> {
    if e.stable_code() != Some(FLOW_TURNED_OFF) {
        return None;
    }
    let data = e.data.as_ref()?;
    let kind = Kind::parse(data["run"].as_str()?)?;
    let flow_id = data["flow_id"].as_str()?.to_owned();
    let reason = match data["reason"].as_str() {
        Some(crate::shared_flows::SWITCH_UNREADABLE) => crate::shared_flows::SWITCH_UNREADABLE,
        _ => crate::shared_flows::TURNED_OFF,
    };
    Some((kind, FlowOff { flow_id, reason }))
}

/// Every choice a debug or coding run's wait offers (`devruns.respond`). Desktop's shell checks
/// the same list, and `tests/shell_contract.rs` keeps both equal to the waits' own choices.
pub const RESPOND_CHOICES: &[&str] = &[
    debug::CHOICE_ANSWER,
    debug::CHOICE_PROCEED,
    debug::CHOICE_MORE_INFO,
    debug::CHOICE_NO_REPRO,
    debug::CHOICE_ESCALATE,
    coding::CHOICE_RETRY,
    coding::CHOICE_ABORT,
    coding::CHOICE_KNOWN_ISSUE,
    coding::CHOICE_KNOWN_ISSUE_FIX_NEXT,
    coding::CHOICE_TECH_DEBT,
    coding::CHOICE_TECH_DEBT_FIX_NEXT,
    coding::CHOICE_RESTORE_RED_TESTS,
    coding::CHOICE_APPROVE_RED_EDIT,
    debug::CHOICE_BACK_TO_CODING,
    file_issue::CHOICE_APPROVE,
    file_issue::CHOICE_SKIP,
    coding::CHOICE_ACCEPT,
    coding::CHOICE_REVISE,
];
pub use store::DevRunRow;

use crate::error::Result;
use crate::requirements::{ActiveRun, ReqWait, RunContext};

/// Which flow a run follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Debug,
    Coding,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Debug => "debug",
            Kind::Coding => "coding",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "debug" => Some(Kind::Debug),
            "coding" => Some(Kind::Coding),
            _ => None,
        }
    }

    /// The local engine's workflow (no seat).
    pub fn local_workflow_id(self) -> &'static str {
        match self {
            Kind::Debug => debug::LOCAL_WORKFLOW_ID,
            Kind::Coding => coding::LOCAL_WORKFLOW_ID,
        }
    }

    /// The server workflow (signed in, Desktop pool).
    pub fn brain_workflow_id(self) -> &'static str {
        match self {
            Kind::Debug => debug::WORKFLOW_ID,
            Kind::Coding => coding::WORKFLOW_ID,
        }
    }

    /// Run ids start with this (the host's kicker drives them like workflows).
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Debug => "dbg-",
            Kind::Coding => "cod-",
        }
    }

    /// Whether `stage` is one of this kind's own stages, with a reply format and receipt of
    /// its own.
    pub fn knows_stage(self, stage: &str) -> bool {
        match self {
            Kind::Debug => debug::stage_prompt(stage).is_some(),
            Kind::Coding => coding::stage_prompt(stage, false).is_some(),
        }
    }

    pub fn stage_label(self, stage: &str, waiting_for_human: bool) -> &'static str {
        match self {
            Kind::Debug => debug::stage_label(stage, waiting_for_human),
            Kind::Coding => coding::stage_label(stage, waiting_for_human),
        }
    }

    /// The name shown for the flow.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Debug => "Debugging",
            Kind::Coding => "Test-first coding",
        }
    }
}

/// Who wrote a run's turns and its debug hand-offs' turns. An author stored before the kinds
/// of model were named keeps its account, with its models unknown.
pub(crate) fn authors(
    conn: &rusqlite::Connection,
    run_id: &str,
) -> Result<Vec<crate::ports::TurnAuthor>> {
    let mut out: Vec<crate::ports::TurnAuthor> = Vec::new();
    let runs = std::iter::once(run_id.to_owned())
        .chain(store::children(conn, run_id)?.into_iter().map(|c| c.run_id));
    for run in runs {
        for a in facts_authors(store::data(conn, &run)?.facts) {
            if !out.iter().any(|o| o.same(&a)) {
                out.push(a);
            }
        }
    }
    Ok(out)
}

/// One run's authors: those stored before the kinds of model were named (their models
/// unknown), then the rest.
fn facts_authors(facts: store::Facts) -> impl Iterator<Item = crate::ports::TurnAuthor> {
    let legacy = facts
        .authors
        .into_iter()
        .map(|(id, _)| crate::ports::TurnAuthor {
            provider_instance_id: id,
            models: Default::default(),
        });
    legacy.chain(facts.turn_authors)
}

/// Whether a run id belongs to a debug or coding run.
pub(crate) fn is_run_id(id: &str) -> bool {
    id.starts_with(Kind::Debug.prefix()) || id.starts_with(Kind::Coding.prefix())
}

/// Metadata carried by a declarative local (engine >=3) or Brain 2.0.0 step so the driver runs
/// any stage ID without hardcoding stage names or deriving permissions from role names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_action: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_stages: Vec<String>,
    /// True when the step is a review (`review_vote` from Brain, or `review: true` in local flow).
    #[serde(default)]
    pub is_review: bool,
    /// True when the step must not modify the worktree (`review_vote` from Brain, or
    /// `tools: "read_only"` / `review: true` in local flow).
    #[serde(default)]
    pub read_only: bool,
    /// True when the step may continue an active coding-round session of the same role & model.
    #[serde(default)]
    pub reuse_session: bool,
    /// When `Some`, this step is a `verify_gate` call (Tamma runs checks directly, zero model turns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_checks: Option<Vec<String>>,
    /// When `Some`, this step is a `git_action` call (e.g. `"commit"` / `"commit_work_in_progress"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_action: Option<String>,
    /// True when this step is a `file_issue` / `tracker_action("file_issue")` call (persisted so
    /// a restart on a custom stage name like `file_debt` never falls through to model execution
    /// and approval waits remain bound to the filing).
    #[serde(default)]
    pub is_file_issue: bool,
}

/// What the client does next.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DevDecision {
    /// Run `stage_id` here and send its receipt. `brief` is the step's instructions (it names
    /// the prompt cell); `round` is the hypothesis round (debug) or debug round (coding).
    Execute {
        stage_id: String,
        step_seq: u32,
        brief: String,
        #[serde(default)]
        round: u32,
        /// The Brain step's original raw role (for debugging), when a Brain step drove this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brain_role: Option<String>,
        /// `file_issue` steps: what to file (the cell's exact call, or the local deferral).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_issue: Option<crate::deferred_issue::DeferredIssue>,
        /// The earlier stages whose newest saved result this step reads (`StepDirective.reads_stages`
        /// on Tamma AI; the stage that sent the work back on the local engine). An editing step
        /// stops when one of them has no saved result.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads_stages: Vec<String>,
        /// Metadata for declarative local (engine >=3) and Brain 2.0.0 steps.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_meta: Option<StepMeta>,
    },
    Await(ReqWait),
    /// `body` is the server's `complete` body (document hashes, the coding result).
    Complete {
        body: Value,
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

impl DevDecision {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            DevDecision::Complete { .. } | DevDecision::Escalate { .. } | DevDecision::Halt { .. }
        )
    }
}

/// A backend's answer: the run token to send next time and what to do.
#[derive(Debug, Clone, PartialEq)]
pub struct DevAdvance {
    pub token: String,
    pub decision: DevDecision,
    /// The server's run id (`start` only).
    pub remote_run_id: Option<String>,
    /// The receipt or answer reached a run that had already moved on: the decision is the
    /// run's current one, and the delivery was not accepted.
    pub stale: bool,
}

/// What a run starts with (closed values only; the task's text stays here).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSpec {
    /// The task's labels (`tamma:<kind>` and the like).
    #[serde(default)]
    pub labels: Vec<String>,
    /// What the person already answered about missing programs (a debug hand-off starts with
    /// its coding run's). Local only: the server's policy keeps its own.
    #[serde(default, skip_serializing)]
    pub answered_tools: missing_tool::Answered,
    /// A debug run a coding run handed its failure to (Tamma's own, not a person's bug
    /// report): its intake never asks the person. Local only.
    #[serde(default, skip_serializing)]
    pub handoff: bool,
    /// Start a coding run in one-session mode (`SESSION = "tdd"`). Local only: never sent to
    /// the server.
    #[serde(default, skip_serializing)]
    pub single_session: bool,
    /// When set, this coding run is a reviewer or person-revision send-back that starts
    /// directly at `green` (or `SESSION` when `single_session` is set), skipping `design` and
    /// `red`. Closed code: `"diff_review"` or `"person_revision"`. Local only.
    #[serde(default, skip_serializing)]
    pub direct_fix_reason: Option<String>,
}

/// Where a flow's policy runs: here ([`LocalBackend`]) or on the server (the daemon's Brain
/// backend). Every call is idempotent for the same arguments (retries replay).
pub trait DevBackend: Send + Sync + std::fmt::Debug {
    fn kind(&self) -> Kind;
    /// `adl.debug` / `adl.coding` or `desktop-debug` / `desktop-coding`.
    fn workflow_id(&self) -> &'static str;
    /// `local` or `brain`.
    fn engine(&self) -> &'static str;
    fn start(
        &self,
        run_id: &str,
        ctx: &RunContext,
        spec: &StartSpec,
        now_ms: i64,
    ) -> Result<DevAdvance>;
    fn next_step(
        &self,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        now_ms: i64,
    ) -> Result<DevAdvance>;
    /// The person's (or Desktop's debug hand-off) choice at a wait. `answer` is the
    /// `needs_debug` retry's root cause as the server may see it (a reference, never its text).
    fn respond(
        &self,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: Option<&str>,
        now_ms: i64,
    ) -> Result<DevAdvance>;
    fn cancel(&self, token: &str) -> Result<DevAdvance>;
    /// What the person answered about missing programs in the run `token` holds. The server's
    /// policy keeps its own and hands none over.
    fn answered_tools(&self, _token: &str) -> missing_tool::Answered {
        missing_tool::Answered::default()
    }
    /// `token` with `tools` added to what its run was answered (a debug hand-off's answers back
    /// in its coding run). The server's run is left as it is.
    fn add_answered_tools(&self, token: &str, _tools: &missing_tool::Answered) -> Result<String> {
        Ok(token.to_owned())
    }
    /// `token` with work counted against its run's budget: a step's measured `work_ms`, or a
    /// finished debug hand-off's `steps` and `work_ms` (its coding run's). The server's run
    /// keeps its own count.
    fn charge_work(&self, token: &str, _steps: u32, _work_ms: i64) -> Result<String> {
        Ok(token.to_owned())
    }
    /// Whether new runs can start here now (the Brain backend: signed in with a seat).
    fn available(&self) -> bool {
        true
    }
    /// Unfinished runs the server holds for this device and thread (`None`: not supported).
    fn active(&self, _thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        Ok(None)
    }

    /// Advances a run with its stable local `run_id` so remote backends can persist per-run
    /// opaque finding-id mappings across review rounds and restarts.
    fn next_step_for_run(
        &self,
        _run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        now: i64,
    ) -> Result<DevAdvance> {
        self.next_step(token, step_seq, stage_id, receipt, now)
    }

    /// Answers an open wait with the stable local `run_id` so remote backends can resolve
    /// per-run local finding legends on any execute directive returned directly after the wait.
    #[allow(clippy::too_many_arguments)]
    fn respond_for_run(
        &self,
        _run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: Option<&str>,
        now: i64,
    ) -> Result<DevAdvance> {
        self.respond(token, wait_id, choice, answer, answered_by, now)
    }
}

/// The policies on this computer. The token is the policy state itself.
#[derive(Debug, Clone, Copy)]
pub struct LocalBackend {
    pub kind: Kind,
    pub wait_secs: u64,
    /// Self-review rounds before the runaway guard ([`coding::DEFAULT_REVIEW_ROUND_CAP`]).
    pub review_round_cap: u32,
}

fn unreadable() -> crate::WorkflowError {
    crate::WorkflowError::internal("the local run state is unreadable")
}

impl LocalBackend {
    fn advance_debug(state: &debug::State) -> Result<DevAdvance> {
        Ok(DevAdvance {
            decision: state.decision(),
            token: serde_json::to_string(state)?,
            remote_run_id: None,
            stale: false,
        })
    }

    fn stale(advance: Result<DevAdvance>) -> Result<DevAdvance> {
        advance.map(|a| DevAdvance { stale: true, ..a })
    }

    fn advance_coding(state: &coding::State) -> Result<DevAdvance> {
        Ok(DevAdvance {
            decision: state.decision(),
            token: serde_json::to_string(state)?,
            remote_run_id: None,
            stale: false,
        })
    }
}

impl DevBackend for LocalBackend {
    fn kind(&self) -> Kind {
        self.kind
    }

    fn workflow_id(&self) -> &'static str {
        self.kind.local_workflow_id()
    }

    fn engine(&self) -> &'static str {
        "local"
    }

    fn start(&self, _: &str, _: &RunContext, spec: &StartSpec, _: i64) -> Result<DevAdvance> {
        match self.kind {
            Kind::Debug => {
                let mut s = debug::State::initial(self.wait_secs);
                s.tools = spec.answered_tools.clone();
                s.handoff = spec.handoff;
                Self::advance_debug(&s)
            }
            Kind::Coding => {
                let mut s = match (spec.single_session, spec.direct_fix_reason.as_deref()) {
                    (true, Some(reason)) => coding::State::initial_session_direct_fix(
                        &spec.labels,
                        self.wait_secs,
                        reason,
                    ),
                    (true, None) => coding::State::initial_session(&spec.labels, self.wait_secs),
                    (false, Some(reason)) => {
                        coding::State::initial_direct_fix(&spec.labels, self.wait_secs, reason)
                    }
                    (false, None) => coding::State::initial(&spec.labels, self.wait_secs),
                };
                s.tools = spec.answered_tools.clone();
                s.max_review_rounds = review_loop::clamp_max_rounds(self.review_round_cap);
                Self::advance_coding(&s)
            }
        }
    }

    fn answered_tools(&self, token: &str) -> missing_tool::Answered {
        let tools = match self.kind {
            Kind::Debug => serde_json::from_str::<debug::State>(token).map(|s| s.tools),
            Kind::Coding => serde_json::from_str::<coding::State>(token).map(|s| s.tools),
        };
        tools.unwrap_or_default()
    }

    fn charge_work(&self, token: &str, steps: u32, work_ms: i64) -> Result<String> {
        if self.kind != Kind::Coding {
            return Ok(token.to_owned());
        }
        let mut s: coding::State = serde_json::from_str(token).map_err(|_| unreadable())?;
        s.charge_work(steps, work_ms);
        Ok(serde_json::to_string(&s)?)
    }

    fn add_answered_tools(&self, token: &str, tools: &missing_tool::Answered) -> Result<String> {
        Ok(match self.kind {
            Kind::Debug => {
                let mut s: debug::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                s.tools.merge(tools);
                serde_json::to_string(&s)?
            }
            Kind::Coding => {
                let mut s: coding::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                s.tools.merge(tools);
                serde_json::to_string(&s)?
            }
        })
    }

    fn next_step(
        &self,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &StepReceipt,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        match self.kind {
            Kind::Debug => {
                let s: debug::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                // A stale delivery (the step already advanced) replays the current state.
                if s.stage != stage_id || s.steps + 1 != step_seq || s.pending.is_some() {
                    return Self::stale(Self::advance_debug(&s));
                }
                // A receipt outside the cell's limits reads as unreadable (a failed step).
                let valid = debug::receipt_valid(receipt);
                Self::advance_debug(&s.advance(valid.then_some(receipt), now_ms))
            }
            Kind::Coding => {
                let s: coding::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                if s.stage != stage_id || s.steps + 1 != step_seq || s.pending.is_some() {
                    return Self::stale(Self::advance_coding(&s));
                }
                let valid = coding::receipt_valid(receipt);
                Self::advance_coding(&s.advance(valid.then_some(receipt), now_ms))
            }
        }
    }

    fn respond(
        &self,
        token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        _answered_by: Option<&str>,
        now_ms: i64,
    ) -> Result<DevAdvance> {
        match self.kind {
            Kind::Debug => {
                let s: debug::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                match &s.pending {
                    Some(w) if w.wait_id == wait_id => {
                        Self::advance_debug(&s.apply_human(Some(choice), answer))
                    }
                    _ => Self::advance_debug(&s),
                }
            }
            Kind::Coding => {
                let s: coding::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                match &s.pending {
                    Some(w) if w.wait_id == wait_id => {
                        Self::advance_coding(&s.apply_human(Some(choice), answer, now_ms))
                    }
                    _ => Self::advance_coding(&s),
                }
            }
        }
    }

    fn cancel(&self, token: &str) -> Result<DevAdvance> {
        match self.kind {
            Kind::Debug => {
                let s: debug::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                Self::advance_debug(&s.cancel())
            }
            Kind::Coding => {
                let s: coding::State = serde_json::from_str(token).map_err(|_| unreadable())?;
                Self::advance_coding(&s.cancel())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Facts stored before the kinds of model were named keep their authors' accounts, with
    /// the models unknown; new facts keep each kind.
    #[test]
    fn old_facts_authors_read_with_unknown_models() {
        let facts: store::Facts = serde_json::from_value(json!({
            "authors": [["acct-old", "m-old"]],
            "turn_authors": [{"provider_instance_id": "acct-new", "model_resolved": "m", "model_reported": "m-ran"}],
        }))
        .unwrap();
        let authors: Vec<_> = facts_authors(facts).collect();
        assert_eq!(authors[0].provider_instance_id, "acct-old");
        assert_eq!(authors[0].models, crate::ports::TurnModels::default());
        assert_eq!(authors[1].models.reported.as_deref(), Some("m-ran"));
        assert_eq!(authors.len(), 2);
    }
}
