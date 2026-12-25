//! Shared local flows: small, mostly mechanical flows that behave the same on every tier.
//!
//! Each one is a declarative definition, one file per version
//! (`<id>/<major.minor.patch>.json`): its id and version, the engine it needs, the triggers
//! that start it (with their rules), and its steps. A step names one primitive action and the
//! parameters the flow gives it. Code provides only the primitives ([`PRIMITIVES`]); every
//! primitive enforces its own floors (caps, deadlines, path safety, locks), and a flow can ask
//! for less than a floor, never more. On Lite and Full, Tamma AI and the Lite pack call a
//! shared flow as one step by its id and read its facts back; they never re-implement it.
//! Every event a step records carries the flow's id and version.
//!
//! The app ships no definition. The host provides them ([`Workflows::set_shared_flows`],
//! from a folder [`load_dir`] reads); with none for a flow, a start says the flow is
//! unavailable and runs nothing.
//!
//! The first shared flow is `project.repos.discover`: find the project's repositories
//! (`repos.find`), record them (`repos.record`), and report what changed (`repos.report`).
//!
//! Loading: each definition goes through [`flow_tooling::read_definition`], the checks `tamma
//! flow check` runs: the format schema (`flows/shared-flow.schema.json`), an id that is never a
//! built-in workflow's, known primitives, the parameters and floors of each, and the triggers
//! and outcomes it names. One that fails is off by itself, with a reason that never quotes it;
//! the other flows still run.
//!
//! Privacy: repository paths, remote addresses and names (which come from folder names) stay
//! in local tables (`repos_found` here, the project's repository list on the host). Run
//! outputs and events carry counts, the bounds that applied and repository identities only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::flow_tooling;
use crate::Workflows;

/// The repository discovery flow.
pub const REPOS_DISCOVER: &str = "project.repos.discover";
/// Recorded by `repos.report`.
pub const REPOS_EVENT: &str = "PROJECT.REPOS.DISCOVERED";
/// Recorded by `repos.find`: counts and the bounds that applied.
pub const FOUND_EVENT: &str = "PROJECT.REPOS.FOUND";
/// Recorded when a start asks for a provided flow whose definition did not load.
/// About a definition, not a run or a project: a family the store keeps no read model of.
pub const DISABLED_EVENT: &str = "SHARED_FLOW.DEFINITION.DISABLED";

/// Recorded when the engine itself would start a flow the host provided no definition for: no
/// person sees that start's answer.
pub const UNAVAILABLE_EVENT: &str = "SHARED_FLOW.DEFINITION.UNAVAILABLE";
/// Why a start of a flow with no definition ran nothing.
pub const UNAVAILABLE: &str = "flow_unavailable";
/// The stable code of a start refused because its flow is off.
pub const FLOW_DISABLED: &str = "WORKFLOW.SHARED_FLOW.DISABLED";
/// Why a start ran nothing when no flow index has been fetched yet.
pub const NOT_FETCHED: &str = "flows_not_fetched";
/// Why a start ran nothing while the flow's chosen version is still downloading.
pub const DOWNLOADING: &str = "flow_downloading";

/// Why a start ran nothing: the flow store turned the flow off (its index entry says
/// `"enabled": false`), or a flow its steps start, at any depth of `requires.flows`. The
/// definition loaded: off is not broken. Runs already going go on.
pub const TURNED_OFF: &str = "flow_turned_off";
/// Why a new coding or debug run waits: the flow store's switch for it, or for a flow of its
/// tree, is there but not a boolean, so whether it is on cannot be read. Held as off (fail
/// closed); no one is said to have turned it off.
pub const SWITCH_UNREADABLE: &str = "flow_switch_unreadable";
/// Why a start ran nothing: the flows its steps start (`requires.flows`) nest deeper than
/// [`tamma_core::MAX_WORKFLOW_DEPTH`] levels.
pub const TOO_DEEP: &str = "flow_too_deep";
/// Why a step or a start cannot use a flow whose definition did not load.
pub const DISABLED: &str = "flow_disabled";
/// What a person reads of a flow the flow store turned off.
pub const TURNED_OFF_TEXT: &str = "turned off in the flow store";

/// Whether `reason` is one of [`Loaded::absent`]'s "no definition available yet" reasons.
pub(crate) fn is_absent_reason(reason: &str) -> bool {
    matches!(reason, UNAVAILABLE | NOT_FETCHED | DOWNLOADING)
}

/// Where a run's input keeps the flow version it started with.
pub const PINNED_VERSION: &str = "flow_version";
/// Where a run's input keeps the sha256 of that version's file.
pub const PINNED_SHA256: &str = "flow_sha256";

/// The input field that marks a run answering only its own start (`each_start_runs`): no other
/// start joins it, also when its flow is off by then. `shared_flow_run_in` reads it in SQL.
pub const OWN_RUN: &str = "own_run";

/// The engine API version: it rises whenever the engine adds or changes an action, a node
/// kind, an event shape or the definition schema. A definition names the lowest it needs
/// (`requires.engine`), and a newer one than this engine is refused.
/// 4 (0.1.71): structured requirements `assumptions`, a criterion's `source` and
/// `workflow.answer`'s `assumptions` (other 0.1.71 changes add theirs under the same number).
pub const ENGINE_API_VERSION: u32 = 4;

/// Prompt cell named by a `kind: "model"` stage in an engine >=3 local flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrompt {
    pub role: String,
    pub action: String,
}

/// Tool mode of a `kind: "model"` stage in an engine >=3 local flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTools {
    ReadOnly,
    Edit,
}

/// Flow-level step and round bounds for an engine >=3 local flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowBounds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_review_rounds: Option<u32>,
}

/// Code ceilings on flow-level bounds and per-stage attempt caps.
pub const FLOW_BOUNDS_CEILINGS: (u32, u32, u32, u32) = (40, 10, 6, 10); // max_steps, max_rounds, max_review_rounds, max_attempts

/// Parameters for the `verify_gate` action primitive (engine >=3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyGateParams {
    #[serde(default)]
    pub checks: Vec<String>,
}

/// How a shared flow runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runs {
    /// As its own run, started by `workflow.shared.run`.
    #[default]
    Workflow,
    /// Inside another step (a run's or a thread's checkout); never started by itself.
    Inline,
}

/// A flow's version, `major.minor.patch`: patch a fix, minor a compatible addition, major a
/// change to its contract (inputs, outputs, outcomes or step ids).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FlowVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl TryFrom<String> for FlowVersion {
    type Error = String;

    /// Strict: three numbers, no sign, no leading zero, nothing else.
    fn try_from(text: String) -> std::result::Result<Self, String> {
        let bad = || "version must be major.minor.patch, like 1.0.0".to_owned();
        let number = |part: &str| -> Option<u32> {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            let leading_zero = part.len() > 1 && part.starts_with('0');
            (digits && !leading_zero)
                .then(|| part.parse().ok())
                .flatten()
        };
        let parts: Vec<&str> = text.split('.').collect();
        match parts.as_slice() {
            [major, minor, patch] => match (number(major), number(minor), number(patch)) {
                (Some(major), Some(minor), Some(patch)) => Ok(FlowVersion {
                    major,
                    minor,
                    patch,
                }),
                _ => Err(bad()),
            },
            _ => Err(bad()),
        }
    }
}

impl From<FlowVersion> for String {
    fn from(v: FlowVersion) -> String {
        v.to_string()
    }
}

impl std::fmt::Display for FlowVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// What a definition needs to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// The lowest engine API version, written `>=N`.
    pub engine: EngineAtLeast,
    /// Every flow a step of this one starts (a step names it in its `flow` parameter), each
    /// with the caret range of versions it takes. A run resolves each range when it starts
    /// and keeps that version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flows: BTreeMap<String, FlowRange>,
}

/// `^major.minor` or `^major.minor.patch`: the versions from that one up to, not including,
/// the next major (the next minor while the major is 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FlowRange {
    pub from: FlowVersion,
    /// Whether the range was written with its patch number.
    pub with_patch: bool,
}

impl FlowRange {
    pub fn matches(&self, v: FlowVersion) -> bool {
        let below = if self.from.major == 0 {
            v.major == 0 && v.minor == self.from.minor
        } else {
            v.major == self.from.major
        };
        below && v >= self.from
    }
}

impl TryFrom<String> for FlowRange {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, String> {
        let bad = || "a flow range is ^major.minor or ^major.minor.patch".to_owned();
        let rest = text.strip_prefix('^').ok_or_else(bad)?;
        let with_patch = rest.split('.').count() == 3;
        let full = if with_patch {
            rest.to_owned()
        } else {
            format!("{rest}.0")
        };
        if rest.split('.').count() < 2 {
            return Err(bad());
        }
        let from = FlowVersion::try_from(full).map_err(|_| bad())?;
        Ok(FlowRange { from, with_patch })
    }
}

impl From<FlowRange> for String {
    fn from(r: FlowRange) -> String {
        let v = r.from;
        if r.with_patch {
            format!("^{v}")
        } else {
            format!("^{}.{}", v.major, v.minor)
        }
    }
}

/// `>=N`: the engine API version a definition needs at least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EngineAtLeast(pub u32);

impl TryFrom<String> for EngineAtLeast {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, String> {
        text.strip_prefix(">=")
            .filter(|n| {
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0')
            })
            .and_then(|n| n.parse().ok())
            .map(EngineAtLeast)
            .ok_or_else(|| "requires.engine must be >=N, like >=1".to_owned())
    }
}

impl From<EngineAtLeast> for String {
    fn from(e: EngineAtLeast) -> String {
        format!(">={}", e.0)
    }
}

/// What may start a shared flow, and the rule for each trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerRule {
    /// Skip the start when a run of this flow for the project completed this recently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if_completed_within_secs: Option<u64>,
    /// The outcomes of a completed run's last step that make it count for
    /// `skip_if_completed_within_secs`. Given exactly when the skip is, never empty, never
    /// naming one twice, and each one an outcome the last step's primitive can give: a
    /// definition otherwise is refused when it loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Vec<String>>,
    /// Every start is a run of its own, with its own `input` (a question is answered for
    /// itself): never answered with a run already going. Not with a skip.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub each_start_runs: bool,
    /// How long a start on this trigger may be kept while the flow downloads, in seconds; past
    /// it, the start ends without a run when the flow comes. Not given: no limit. The flow
    /// decides how long (at least 1 s); Tamma sets no most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_start_max_age_secs: Option<u64>,
}

fn yes() -> bool {
    true
}

/// One shared flow's definition (one version), as the host provides it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedFlow {
    pub id: String,
    pub version: FlowVersion,
    pub requires: Requires,
    #[serde(default)]
    pub runs: Runs,
    pub title: String,
    pub description: String,
    /// The step whose output the run delivers, given back by `workflow.shared.run`. A flow
    /// that delivers something says so here, and it must name one of its steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable: Option<String>,
    /// The flow reads the project's folder, and its run is given it. A flow that reads only
    /// Tamma's own records says `false`, and its run is not. Either way a start for a project
    /// the person does not have (unknown or removed) is skipped (`no_project`).
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub needs_project_folder: bool,
    /// Optional flow-level step/round bounds (engine >=3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<FlowBounds>,
    pub triggers: BTreeMap<String, TriggerRule>,
    pub stages: Vec<StageDef>,
    /// The sha256 of the file it was loaded from, kept with each run.
    #[serde(skip)]
    pub sha256: String,
}

impl SharedFlow {
    /// Whether this flow contains any `kind: "model"` stages (engine >=3).
    pub fn has_model_stages(&self) -> bool {
        self.stages
            .iter()
            .any(|s| matches!(s, StageDef::Model { .. }))
    }

    pub fn definition(&self) -> WorkflowDefinition {
        WorkflowDefinition {
            id: self.id.clone(),
            // A run's row keeps the major (the contract); the full version is pinned in the
            // run's input when it starts.
            version: self.version.major,
            title: self.title.clone(),
            description: self.description.clone(),
            stages: self.stages.clone(),
            deliverable_stage: self.deliverable.clone(),
        }
    }
}

/// Every `outcome` a primitive's step gives. The steps emit these, and [`Primitive::outcomes`]
/// lists them, so a trigger's `outcomes` are checked against what the steps really say.
pub mod outcome {
    pub const FOUND: &str = "found";
    pub const RECORDED: &str = "recorded";
    pub const SKIPPED: &str = "skipped";
    pub const CHANGED: &str = "changed";
    pub const UNCHANGED: &str = "unchanged";
    pub const LIMITED: &str = "limited";
    pub const FAILED: &str = "failed";
}

/// A trigger a shared flow can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trigger {
    pub id: &'static str,
    pub title: &'static str,
    /// The engine version that first fired it.
    pub since: u32,
}

macro_rules! triggers {
    ($($(#[$doc:meta])* $name:ident = $id:literal, $title:literal, since $since:literal;)*) => {
        /// The names that start a shared flow: a call site fires one by its constant.
        pub mod trigger {
            $($(#[$doc])* pub const $name: &str = $id;)*
        }

        /// Every trigger something fires: a definition and a start can name no other.
        pub const TRIGGERS: &[Trigger] = &[
            $(Trigger { id: trigger::$name, title: $title, since: $since },)*
        ];
    };
}

// One line each. The change that adds a call site adds its line here.
triggers! {
    /// The daemon, after `project.add`.
    PROJECT_ADDED = "project-added", "A project was added", since 1;
    /// Desktop, when a project opens.
    PROJECT_OPENED = "project-opened", "A project was opened", since 1;
    /// Desktop, when the person asks ("Scan again").
    PERSON_REQUEST = "person-request", "The person asked for it", since 1;
    /// A run's checkout step, for an inline flow ([`crate::worktree_flow`]). Nothing fires it
    /// until runs take the flow (#954b).
    WORKFLOW_CHECKOUT = "workflow-checkout", "A run's checkout is made", since 1;
    /// tamma-threads, when it makes a thread's checkout with an inline flow
    /// ([`crate::worktree_flow`]).
    THREAD_CHECKOUT = "thread-checkout", "A thread's checkout is made", since 1;
    /// A run ended, or had ended when Tamma started, leaving recorded processes open.
    RUN_ENDED = "run-ended", "A run ended", since 2;
    /// A status question in chat. The switch to `status.report` (#967b) fires it: listed
    /// before that because the definition is published first (engine 2).
    CHAT_REQUEST = "chat-request", "A status question was asked in chat", since 2;
    /// Desktop's Overview asks for the project's status. #967b fires it (engine 2).
    OVERVIEW_REQUEST = "overview-request", "The project overview asked for status", since 2;
    /// `load.leftovers`, or the gate holding a heavy step, starts the stop flow.
    LOAD_LEFTOVERS = "load-leftovers", "A machine load check found leftover processes", since 2;
    /// The gate holds a heavy step. Only in `load.leftovers`'s `stop_on`: the gate then starts
    /// the stop flow for the asking project's leftovers, once per hold.
    HEAVY_HOLD = "heavy-hold", "A heavy step was held by the load gate", since 2;
    /// A person asks how busy the computer is, in chat or from the status bar.
    STATUS_REQUEST = "status-request", "The person asked for machine status", since 2;
    /// A coding task started in the local engine (engine 3).
    CODING_TASK = "coding-task", "A coding task started", since 3;
}

impl Trigger {
    /// The trigger named `id`, if something fires it.
    pub fn named(id: &str) -> Option<&'static Trigger> {
        TRIGGERS.iter().find(|t| t.id == id)
    }
}

/// A primitive action a shared flow's step can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primitive {
    pub id: &'static str,
    /// The governed action key (a matrix alias).
    pub action_key: &'static str,
    /// Changes something (asks through its action's gate).
    pub mutating: bool,
    /// The level `action_key` has in the shipped matrix; a flow whose step's action is not
    /// there at this level does not load.
    pub level: u8,
    /// The question a gate shows.
    pub title: &'static str,
    /// What the step does, for someone building a flow.
    pub description: &'static str,
    /// Every `outcome` its step can give (a closed set).
    pub outcomes: &'static [&'static str],
    /// The primitives whose output this one reads: each must run in an earlier step, or the
    /// definition is refused when it loads.
    pub after: &'static [&'static str],
    /// A flow that calls it answers one start (a question): every trigger must say
    /// `each_start_runs`.
    pub needs_own_run: bool,
}

/// Every primitive a flow that runs as its own run can call. Each step goes through the gate
/// of its primitive's action (`action_key`, checked against the shipped matrix when a flow
/// loads). The worktree primitives are in [`WORKTREE_PRIMITIVES`]: they run only inside a
/// checkout ([`crate::worktree_flow`]), never as a step of a run.
pub const PRIMITIVES: &[Primitive] = &[
    FIND,
    RECORD,
    REPORT,
    crate::processes::LIST,
    crate::processes::STOP,
    crate::processes::REPORT,
    crate::status_answer::CLASSIFY,
    crate::status_answer::GATHER,
    crate::status_answer::RECONCILE,
    crate::status_answer::ANSWER,
    crate::status_answer::FIX_STALE,
    crate::machine::READ,
    crate::machine::JUDGE,
    crate::machine::LEFTOVERS,
    crate::machine::REPORT,
    VERIFY_GATE,
];

/// Runs the project's confirmed checks (`test`, `lint`, `build`) with zero model turns and
/// reuses passing results when the worktree fingerprint has not changed.
pub const VERIFY_GATE: Primitive = Primitive {
    id: "verify_gate",
    level: 30,
    action_key: "tool:test_run",
    mutating: true,
    title: "Run the project checks?",
    description: "Runs the project's confirmed checks (tests, lint, build) without a model turn and reuses cached passing results when the worktree has not changed.",
    outcomes: &["passed", "failed", "blocked"],
    after: &[],
    needs_own_run: false,
};

const FIND: Primitive = Primitive {
    id: "repos.find",
    level: 0,
    action_key: "platform-task:project.repos.find",
    mutating: false,
    title: "Look for the project's repositories",
    description: "Looks in the project's folder for Git repositories, within the limits given. It reads folder names, each repository's default branch and its remote, and opens none of the project's own files.",
    outcomes: &[outcome::FOUND, outcome::FAILED],
    after: &[],
    needs_own_run: false,
};

const RECORD: Primitive = Primitive {
    id: "repos.record",
    level: 0,
    action_key: "effect:project.repos.record",
    mutating: true,
    title: "Record the project's repositories?",
    description: "Updates Tamma's own list of the project's repositories with what the search found. It is skipped unless a repos.find step before it succeeded. No file or repository changes.",
    outcomes: &[outcome::RECORDED, outcome::SKIPPED, outcome::FAILED],
    after: &["repos.find"],
    needs_own_run: false,
};

const REPORT: Primitive = Primitive {
    id: "repos.report",
    level: 0,
    action_key: "platform-task:project.repos.find",
    mutating: false,
    title: "Report the project's repositories",
    description: "Says what the search found and what changed in Tamma's list. It fails unless a repos.record step before it succeeded. Changes nothing.",
    outcomes: &[
        outcome::CHANGED,
        outcome::UNCHANGED,
        outcome::LIMITED,
        outcome::FAILED,
    ],
    after: &["repos.find", "repos.record"],
    needs_own_run: false,
};

/// The steps of an inline (worktree) flow, in the order they run; it names every one. Each
/// names the matrix action it is governed by (`action_key`, checked against the shipped matrix
/// when a flow loads): finding a checkout is a read, reusing or making one makes a checkout
/// (`worktree.create`). The checkout step that runs them is admitted under that action
/// (`effect:worktree.create`), not each step on its own.
pub const WORKTREE_PRIMITIVES: [Primitive; 3] = [
    Primitive {
        id: "worktree.status",
        level: 0,
        action_key: "worktree.status",
        mutating: false,
        title: "Find the checkout already made for this work",
        description: "Looks up the checkout already registered for this run or thread, and says which of the project's repositories a child thread may work in. Changes nothing.",
        // Inline steps give no outcome a trigger could count.
        outcomes: &[],
        after: &[],
        needs_own_run: false,
    },
    Primitive {
        id: "worktree.reuse",
        level: 20,
        action_key: "effect:worktree.create",
        mutating: true,
        title: "Use the checkout already made for this work?",
        description: "Adopts the checkout already registered for the same run or thread, made by an earlier step or before a restart. It takes no parameter.",
        // Inline steps give no outcome a trigger could count.
        outcomes: &[],
        after: &[],
        needs_own_run: false,
    },
    Primitive {
        id: "worktree.create",
        level: 20,
        action_key: "effect:worktree.create",
        mutating: true,
        title: "Make a checkout for this work?",
        description: "Makes a new checkout on a tamma/ branch, from the base the flow names when the caller names none, and runs its setup command from where the flow says.",
        // Inline steps give no outcome a trigger could count.
        outcomes: &[],
        after: &[],
        needs_own_run: false,
    },
];

pub fn primitive(id: &str) -> Option<&'static Primitive> {
    PRIMITIVES
        .iter()
        .chain(&WORKTREE_PRIMITIVES)
        .find(|p| p.id == id)
}

/// Whether `p`'s action is in the shipped matrix at the level `p` expects, and changes
/// something exactly when `p` says it does (the matrix's `read_only` flag).
fn in_the_matrix(p: &Primitive) -> std::result::Result<(), String> {
    let matrix = tamma_decide::matrix::shipped_matrix();
    match matrix.effective_level(p.action_key) {
        Some((level, _)) if level != p.level => {
            return Err(format!(
                "{} goes through {}, which is level {level}, not {}",
                p.id, p.action_key, p.level
            ))
        }
        Some(_) => {}
        None => {
            return Err(format!(
                "{} goes through {}, which is not an action",
                p.id, p.action_key
            ))
        }
    }
    let read_only = matrix.resolve_action(p.action_key).is_some_and(|a| {
        a.traits
            .flags
            .contains(&tamma_decide::matrix::MatrixFlag::ReadOnly)
    });
    if read_only == p.mutating {
        return Err(format!(
            "{} goes through {}, which {}, but the step says it {}",
            p.id,
            p.action_key,
            if read_only {
                "only reads"
            } else {
                "changes something"
            },
            if p.mutating {
                "changes something"
            } else {
                "only reads"
            },
        ));
    }
    Ok(())
}

/// A definition that did not load, and why. Only that flow is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub id: String,
    /// The version the definition names, when it is one.
    pub version: Option<String>,
    pub reason: String,
}

/// The definitions a load produced.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub flows: Vec<SharedFlow>,
    pub broken: Vec<Broken>,
    /// Flows whose chosen version is not on this computer yet.
    pub downloading: std::collections::BTreeSet<String>,
    /// No flow index was ever taken on this computer: every flow is missing, not one.
    pub no_index: bool,
    /// With `no_index`: the store is never asked in this session, and why
    /// ([`crate::devruns::FLOW_STORE_ADDRESS_UNUSABLE`] or
    /// [`crate::devruns::FLOW_STORE_CLIENT_UNUSABLE`]). `None`: Tamma keeps asking it.
    pub never_asked: Option<&'static str>,
    /// Flows the flow store turned off (`"enabled": false`). Their definitions stay loaded, so
    /// runs already going finish and resume on them; no new run starts.
    pub turned_off: std::collections::BTreeSet<String>,
    /// Flows whose `enabled` the store wrote but is not a boolean: the switch cannot be read.
    /// Each is broken too (its entry is not usable), so off for a shared start; coding and debug,
    /// which take the built-in path for a broken flow, are held as off on it
    /// ([`crate::devruns::flow_off`]).
    pub switch_unreadable: std::collections::BTreeSet<String>,
    /// No flow store answers on this computer: a flow that is not here never comes.
    pub store_off: bool,
}

/// Why a new start of a flow whose definition loaded runs nothing ([`Loaded::start_refused`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The flow store turned this flow off: the start's own flow, or one its steps start.
    TurnedOff(String),
    /// The flows its steps start nest deeper than [`tamma_core::MAX_WORKFLOW_DEPTH`] levels.
    TooDeep,
}

impl Refusal {
    /// The reason code a start answers with.
    pub fn reason(&self) -> &'static str {
        match self {
            Refusal::TurnedOff(_) => TURNED_OFF,
            Refusal::TooDeep => TOO_DEEP,
        }
    }

    /// What a person reads of why `id` cannot start.
    pub fn text(&self, id: &str) -> String {
        match self {
            Refusal::TurnedOff(off) if off == id => TURNED_OFF_TEXT.to_owned(),
            // The flow is named in the answer's `turned_off`, never in what a person reads.
            Refusal::TurnedOff(_) => format!("a flow it starts is {TURNED_OFF_TEXT}"),
            Refusal::TooDeep => {
                format!(
                    "the flows it starts nest deeper than {} levels",
                    tamma_core::MAX_WORKFLOW_DEPTH
                )
            }
        }
    }
}

/// One flow a start cannot run, as the list of flows shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub id: String,
    pub version: Option<String>,
    /// [`DISABLED`] (its definition did not load), [`TURNED_OFF`] or [`TOO_DEEP`].
    pub reason: &'static str,
    /// What a person reads.
    pub text: String,
}

impl Loaded {
    /// The flow `id` new runs use: its highest version that loaded.
    pub fn flow(&self, id: &str) -> Option<&SharedFlow> {
        self.flows
            .iter()
            .filter(|f| f.id == id)
            .max_by_key(|f| f.version)
    }

    /// Why there is no flow `id`, as a start answers it.
    pub(crate) fn absent(&self, id: &str) -> &'static str {
        if self.downloading.contains(id) {
            DOWNLOADING
        } else if self.no_index {
            NOT_FETCHED
        } else {
            UNAVAILABLE
        }
    }

    pub fn broken(&self, id: &str) -> Option<&Broken> {
        self.broken.iter().find(|b| b.id == id)
    }

    /// The flow `id`, or why there is none: its definition did not load, or no such flow.
    pub fn get(&self, id: &str) -> std::result::Result<&SharedFlow, String> {
        // A version that did not load turns the flow off, as `workflow.shared.run` does:
        // nothing falls back to another version.
        match (self.broken(id), self.flow(id)) {
            (Some(off), _) => Err(off.reason.clone()),
            (None, Some(flow)) => Ok(flow),
            (None, None) => Err(format!("there is no shared flow {id}")),
        }
    }

    /// The flow a start of `id` runs: none when a version of it did not load (the flow is off),
    /// or when the flow store turned it, or a flow it starts, off ([`Self::start_refused`]).
    pub fn startable(&self, id: &str) -> Option<&SharedFlow> {
        if self.broken(id).is_some() || self.start_refused(id).is_some() {
            return None;
        }
        self.flow(id)
    }

    /// Whether the flow store turned `id` off.
    pub fn is_turned_off(&self, id: &str) -> bool {
        self.turned_off.contains(id)
    }

    /// Why a new start of `id` runs nothing before any step runs: the flow store turned it off,
    /// or a flow its steps start, at any depth of `requires.flows` (named), or they nest deeper
    /// than [`tamma_core::MAX_WORKFLOW_DEPTH`], the depth a run may start child runs to. Flows
    /// that start each other never load ([`refuse_cycles`], with one leftovers step a flow and
    /// every `requires.flows` entry started by one), and the depth limit ends the walk anyway.
    /// A flow that is not here is passed over: its step says why when it runs.
    pub fn start_refused(&self, id: &str) -> Option<Refusal> {
        // Breadth first, so a flow switched off nearer the start is the one named. Every way
        // down is walked, a flow reached by more than one once for each: the deepest way counts
        // for the depth limit, since a run may start the flow along any of them.
        let mut next = std::collections::VecDeque::from([(id.to_owned(), 0usize)]);
        while let Some((at, depth)) = next.pop_front() {
            if self.is_turned_off(&at) {
                return Some(Refusal::TurnedOff(at));
            }
            let Some(flow) = self.flow(&at) else {
                continue;
            };
            for child in flow.requires.flows.keys() {
                if depth >= usize::from(tamma_core::MAX_WORKFLOW_DEPTH) {
                    return Some(Refusal::TooDeep);
                }
                next.push_back((child.clone(), depth + 1));
            }
        }
        None
    }

    /// Every flow here a start cannot run, once per id, with why: its definition did not load,
    /// or [`Self::start_refused`]. The two are told apart: off is not broken.
    pub fn unavailable(&self) -> Vec<Unavailable> {
        let ids: std::collections::BTreeSet<&str> = self
            .flows
            .iter()
            .map(|f| f.id.as_str())
            .chain(self.broken.iter().map(|b| b.id.as_str()))
            .chain(self.turned_off.iter().map(String::as_str))
            .collect();
        ids.into_iter()
            .filter_map(|id| {
                if let Some(off) = self.broken(id) {
                    return Some(Unavailable {
                        id: id.to_owned(),
                        version: off.version.clone(),
                        reason: DISABLED,
                        text: off.reason.clone(),
                    });
                }
                let refused = self.start_refused(id)?;
                Some(Unavailable {
                    id: id.to_owned(),
                    version: self.flow(id).map(|f| f.version.to_string()),
                    reason: refused.reason(),
                    text: refused.text(id),
                })
            })
            .collect()
    }

    /// Every flow that can start, once per id, at the version a start runs.
    pub fn all_startable(&self) -> Vec<&SharedFlow> {
        let ids: std::collections::BTreeSet<&str> =
            self.flows.iter().map(|f| f.id.as_str()).collect();
        ids.into_iter()
            .filter_map(|id| self.startable(id))
            .collect()
    }

    /// Whether `id` names a flow here, loaded or not: only `workflow.shared.run` starts one.
    /// Never a built-in workflow's id, whatever a definition calls itself.
    pub fn knows(&self, id: &str) -> bool {
        !built_in(id) && (self.flow(id).is_some() || self.broken(id).is_some())
    }
}

/// Built-in devrun flows whose declarative definitions live in the Desktop flow store starting
/// at engine 3 (model-stage flows driven by `devruns/driver.rs`, never by `workflow.shared.run`).
pub(crate) fn is_store_owned_devrun(id: &str) -> bool {
    matches!(
        id,
        crate::devruns::coding::LOCAL_WORKFLOW_ID | crate::devruns::debug::LOCAL_WORKFLOW_ID
    )
}

/// Whether the engine itself defines `id`: no provided definition can take it (except engine >=3
/// model-stage definitions for [`is_store_owned_devrun`]).
pub(crate) fn built_in(id: &str) -> bool {
    crate::engine::definition(id).is_some()
}

/// Whether `id` is refused as a built-in workflow for a definition with `has_model_stages`.
pub(crate) fn built_in_for(id: &str, has_model_stages: bool) -> bool {
    built_in(id) && !(has_model_stages && is_store_owned_devrun(id))
}

/// Whether a parsed flow definition JSON declares any `kind: "model"` stage.
pub(crate) fn doc_has_model_stages(doc: &Value) -> bool {
    doc.get("stages")
        .and_then(Value::as_array)
        .is_some_and(|stages| {
            stages
                .iter()
                .any(|s| s.get("kind").and_then(Value::as_str) == Some("model"))
        })
}

/// Loads the definitions in `dir`, one file per version: `<dir>/<id>/<major.minor.patch>.json`.
/// Other entries are not definitions and are passed over; a folder that is not there holds
/// none. A file that cannot be read, or whose name is not the version it holds, is set aside
/// with its reason like any other bad definition.
pub fn load_dir(dir: &Path) -> Loaded {
    let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .flat_map(|entry| {
            let id = entry.file_name().to_string_lossy().into_owned();
            std::fs::read_dir(entry.path())
                .into_iter()
                .flatten()
                .flatten()
                .map(move |file| (id.clone(), file.path()))
        })
        .filter(|(_, path)| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut loaded = Loaded::default();
    for (id, path) in files {
        let named = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let Ok(text) = std::fs::read_to_string(&path) else {
            loaded.broken.push(Broken {
                id,
                version: Some(named),
                reason: "the definition cannot be read".into(),
            });
            continue;
        };
        let one = load(&[(&id, &text)]);
        loaded.broken.extend(one.broken);
        for flow in one.flows {
            let version = flow.version.to_string();
            if version == named {
                loaded.flows.push(flow);
            } else {
                loaded.broken.push(Broken {
                    id: id.clone(),
                    reason: format!("the file {named}.json holds version {version}"),
                    version: Some(version),
                });
            }
        }
    }
    refuse_cycles(&mut loaded);
    loaded
}

/// Sets aside each flow whose `load.leftovers` start leads, through other loaded flows, back
/// to itself: flows that start each other would never end. (A flow starting itself is refused
/// by its own check.)
pub(crate) fn refuse_cycles(loaded: &mut Loaded) {
    let starts: Vec<(String, String)> = loaded
        .flows
        .iter()
        .filter_map(|f| crate::machine::leftovers_flow(f).map(|to| (f.id.clone(), to)))
        .collect();
    let leads_back = |id: &str| {
        let mut seen = std::collections::BTreeSet::new();
        let mut next: Vec<&str> = vec![id];
        while let Some(at) = next.pop() {
            for (_, to) in starts.iter().filter(|(from, _)| from == at) {
                if to == id {
                    return true;
                }
                if seen.insert(to.as_str()) {
                    next.push(to);
                }
            }
        }
        false
    };
    for flow in std::mem::take(&mut loaded.flows) {
        match crate::machine::leftovers_flow(&flow) {
            Some(to) if leads_back(&flow.id) => loaded.broken.push(Broken {
                reason: format!(
                    "load.leftovers starts {to}, which leads back to {}: the flows start each \
                     other in a cycle",
                    flow.id
                ),
                version: Some(flow.version.to_string()),
                id: flow.id,
            }),
            _ => loaded.flows.push(flow),
        }
    }
}

/// Loads `files` (`(id, definition)`), checking each one; a bad one is set aside with its
/// reason and never stops the others.
pub fn load(files: &[(&str, &str)]) -> Loaded {
    load_for_engine(files, ENGINE_API_VERSION)
}

/// [`load`] as an engine of version `engine` would: a definition needing a newer engine is
/// refused by name.
pub fn load_for_engine(files: &[(&str, &str)], engine: u32) -> Loaded {
    let mut loaded = Loaded::default();
    for (id, text) in files {
        match check_for_engine(id, text, engine) {
            Ok(mut flow) => {
                flow.sha256 = flow_tooling::hex_sha256(text.as_bytes());
                loaded.flows.push(flow);
            }
            Err(reason) => loaded.broken.push(Broken {
                id: (*id).to_owned(),
                version: serde_json::from_str(text)
                    .ok()
                    .and_then(|doc| version_of(&doc)),
                reason,
            }),
        }
    }
    refuse_cycles(&mut loaded);
    loaded
}

/// Reads one definition with the same checks `tamma flow check` runs
/// ([`flow_tooling::read_definition_for_engine`]), then the step rules it does not run yet. A
/// reason quotes nothing from the definition but a step's id.
fn check_for_engine(
    id: &str,
    text: &str,
    this_engine: u32,
) -> std::result::Result<SharedFlow, String> {
    if built_in(id) && !is_store_owned_devrun(id) {
        return Err(format!("{id} is the id of a workflow built into Tamma"));
    }
    let doc = flow_tooling::parse_json(text.as_bytes())
        .map_err(|e| format!("the definition does not parse: {e}"))?;
    if built_in_for(id, doc_has_model_stages(&doc)) {
        return Err(format!("{id} is the id of a workflow built into Tamma"));
    }
    let reading =
        flow_tooling::read_definition_for_engine(&doc, &flow_tooling::features(), this_engine);
    // Once every other read check passed (or only trigger-outcome errors remain), the step rules
    // come first: a step out of place is the cause, and a trigger counting what the wrong last
    // step never gives follows.
    let only_outcomes = reading.problems.iter().all(|p| p.code == "outcome");
    if let Some(flow) = reading.flow.as_ref().filter(|_| only_outcomes) {
        steps_fit(flow, &doc)?;
    }
    match (reading.flow, reading.problems.as_slice()) {
        (Some(flow), []) if flow.id == id => Ok(flow),
        (Some(_), []) => Err("the definition names another id".into()),
        (_, [p]) if p.code == "engine_too_new" => Err(format!(
            "{id}{} needs engine {}; this engine is {this_engine}",
            version_of(&doc)
                .map(|v| format!(" {v}"))
                .unwrap_or_default(),
            p.needs.as_deref().unwrap_or_default(),
        )),
        (_, problems) => {
            let said: Vec<String> = problems.iter().map(ToString::to_string).collect();
            Err(said.join("; "))
        }
    }
}

/// The version `doc` names, when it is one: anything else is not repeated.
fn version_of(doc: &Value) -> Option<String> {
    let version = FlowVersion::try_from(doc["version"].as_str()?.to_owned());
    version.ok().map(String::from)
}

/// Whether `params` are what the primitive `action` takes, in a flow of either kind.
pub(crate) fn takes(action: &str, params: &Value) -> bool {
    [Runs::Workflow, Runs::Inline]
        .into_iter()
        .any(|runs| check_params(runs, action, params).is_ok())
}

/// The rules [`flow_tooling::read_definition`] does not check, on a definition it read with
/// every step's action and parameters: each step's primitive is one a flow that runs as `runs`
/// can call, at its level in the shipped matrix; no primitive is a step twice; the steps run in
/// their primitives' order; and an inline flow names every worktree step.
fn steps_fit(flow: &SharedFlow, doc: &Value) -> std::result::Result<(), String> {
    let runs = flow.runs;
    // The format schema requires each of these, so a missing one is a bug here, not a bad flow.
    let read = "read_definition read every step's stage_id and action";
    let stages = doc["stages"].as_array().expect(read);
    let has_model = flow.has_model_stages();
    let stage_ids: std::collections::BTreeSet<&str> =
        flow.stages.iter().map(StageDef::id).collect();
    let mut named = std::collections::BTreeSet::new();
    let mut last: Option<(usize, &Primitive)> = None;
    for stage in stages {
        let stage_id = stage["stage_id"].as_str().expect(read);
        let kind = stage["kind"].as_str().unwrap_or("action");
        if let Some(on) = stage.get("on").and_then(Value::as_object) {
            for (outcome_key, target) in on {
                let target_str = target.as_str().unwrap_or_default();
                if !matches!(target_str, "complete" | "escalate" | "next")
                    && !stage_ids.contains(target_str)
                {
                    return Err(format!(
                        "step {stage_id}: on.{outcome_key} routes to unknown step `{target_str}`"
                    ));
                }
            }
        }
        if kind == "model" {
            if runs != Runs::Workflow {
                return Err(format!(
                    "step {stage_id}: model steps can only run in a workflow flow"
                ));
            }
            if let Some(reads) = stage.get("reads_stages").and_then(Value::as_array) {
                for r in reads {
                    let r_id = r.as_str().unwrap_or_default();
                    if r_id == stage_id || !stage_ids.contains(r_id) {
                        return Err(format!(
                            "step {stage_id}: reads_stages names unknown or self step `{r_id}`"
                        ));
                    }
                }
            }
            continue;
        }
        let action = stage["action"].as_str().expect(read);
        let (at, p) = check_params(flow.runs, action, &stage["params"])
            .map_err(|e| format!("step {stage_id}: {e}"))?;
        in_the_matrix(p).map_err(|e| format!("step {stage_id}: {e}"))?;
        if !has_model {
            if !named.insert(p.id) {
                return Err(format!(
                    "step {stage_id}: {action} is already a step of this flow"
                ));
            }
            if let Some(missing) = p.after.iter().find(|r| !named.contains(*r)) {
                return Err(format!(
                    "step {stage_id} ({action}) reads a {missing} step, which must come before it"
                ));
            }
            if let Some((before, previous)) = last {
                if at < before {
                    return Err(format!(
                        "step {stage_id}: {action} runs before {}, so it must come first",
                        previous.id
                    ));
                }
            }
            last = Some((at, p));
        } else {
            named.insert(p.id);
        }
    }
    // A flow that answers a question gives each start its own run, on every trigger: one
    // person's question is never answered with another's run.
    if let Some(asks) = PRIMITIVES
        .iter()
        .find(|p| p.needs_own_run && named.contains(p.id))
    {
        if let Some((trigger, _)) = flow
            .triggers
            .iter()
            .find(|(t, r)| Trigger::named(t).is_some() && !r.each_start_runs)
        {
            return Err(format!(
                "trigger {trigger} must run on each start: the flow answers a question ({})",
                asks.id
            ));
        }
    }
    crate::machine::check_leftovers(flow)?;
    if runs == Runs::Inline {
        if let Some(missing) = WORKTREE_PRIMITIVES.iter().find(|p| !named.contains(p.id)) {
            return Err(format!("the flow has no {} step", missing.id));
        }
    }
    Ok(())
}

/// Whether `params` are what the primitive `action` takes, in a flow that runs as `runs`. A
/// worktree primitive runs only inside a checkout (an inline flow); the others only in a run.
/// Gives the primitive and the step's place in its flow: a flow's steps run in this order
/// (find, record, report; list, stop, report; classify, gather, reconcile, answer, fix_stale; read, judge or leftovers, report; status, reuse, create).
fn check_params(runs: Runs, action: &str, params: &Value) -> Result<(usize, &'static Primitive)> {
    use crate::status_answer as st;
    use crate::worktree_flow as wt;
    match (runs, action) {
        (Runs::Workflow, "repos.find") => {
            params_of::<tamma_git::repos::FindParams>(action, params).map(|_| (0, &FIND))
        }
        (Runs::Workflow, "repos.record") => {
            params_of::<RecordParams>(action, params).map(|_| (1, &RECORD))
        }
        (Runs::Workflow, "repos.report") => {
            params_of::<ReportParams>(action, params).map(|_| (2, &REPORT))
        }
        (Runs::Workflow, "processes.list") => {
            params_of::<crate::processes::ListParams>(action, params)
                .map(|_| (0, &crate::processes::LIST))
        }
        (Runs::Workflow, "processes.stop") => {
            params_of::<crate::processes::StopParams>(action, params)
                .map(|_| (1, &crate::processes::STOP))
        }
        (Runs::Workflow, "processes.report") => {
            params_of::<crate::processes::ReportParams>(action, params)
                .map(|_| (2, &crate::processes::REPORT))
        }
        (Runs::Workflow, "status.classify") => {
            params_of::<st::NoParams>(action, params).map(|_| (0, &st::CLASSIFY))
        }
        (Runs::Workflow, "status.gather") => params_of::<st::GatherParams>(action, params)
            .and_then(|p| p.check().map_err(WorkflowError::invalid))
            .map(|()| (1, &st::GATHER)),
        (Runs::Workflow, "status.reconcile") => {
            params_of::<st::NoParams>(action, params).map(|_| (2, &st::RECONCILE))
        }
        (Runs::Workflow, "status.answer") => params_of::<st::AnswerParams>(action, params)
            .and_then(|p| p.check().map_err(WorkflowError::invalid))
            .map(|()| (3, &st::ANSWER)),
        (Runs::Workflow, "status.fix_stale") => {
            params_of::<st::NoParams>(action, params).map(|_| (4, &st::FIX_STALE))
        }
        (Runs::Workflow, "load.read") => params_of::<crate::machine::ReadParams>(action, params)
            .map(|_| (0, &crate::machine::READ)),
        // A judgement and a stop of leftovers both read the reading: either may come first.
        (Runs::Workflow, "load.judge") => params_of::<crate::machine::JudgeParams>(action, params)
            .map(|_| (1, &crate::machine::JUDGE)),
        (Runs::Workflow, "load.leftovers") => {
            params_of::<crate::machine::LeftoverParams>(action, params)
                .map(|_| (1, &crate::machine::LEFTOVERS))
        }
        (Runs::Workflow, "load.report") => {
            params_of::<crate::machine::ReportParams>(action, params)
                .map(|_| (2, &crate::machine::REPORT))
        }
        (Runs::Workflow, "verify_gate") => {
            let p = params_of::<VerifyGateParams>(action, params)?;
            if p.checks.len() > 16
                || p.checks
                    .iter()
                    .any(|c| !matches!(c.as_str(), "test" | "tests" | "lint" | "build"))
            {
                return Err(WorkflowError::invalid(
                    "verify_gate checks must be at most 16 of test, tests, lint, build",
                ));
            }
            Ok((0, &VERIFY_GATE))
        }
        (Runs::Inline, "worktree.status") => {
            params_of::<wt::StatusParams>(action, params).map(|_| (0, &WORKTREE_PRIMITIVES[0]))
        }
        (Runs::Inline, "worktree.reuse") => {
            params_of::<wt::ReuseParams>(action, params).map(|_| (1, &WORKTREE_PRIMITIVES[1]))
        }
        (Runs::Inline, "worktree.create") => {
            params_of::<wt::CreateParams>(action, params).map(|_| (2, &WORKTREE_PRIMITIVES[2]))
        }
        (runs, other) => Err(WorkflowError::invalid(format!(
            "no primitive action named {other} in a flow that runs {}",
            match runs {
                Runs::Workflow => "as its own run",
                Runs::Inline => "inline",
            }
        ))),
    }
}

/// How `repos.record` treats a recorded repository a search no longer finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnGone {
    /// Keep it, marked missing: runs refuse it and say which one.
    MarkMissing,
    /// Drop it from the list.
    Forget,
}

/// `repos.record`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordParams {
    pub on_gone: OnGone,
}

/// `repos.report` takes no parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportParams {}

/// The flow and version a step ran in, carried by every event it records (`flowId`,
/// `flowVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStamp {
    pub flow_id: String,
    /// The full version the run pinned when it started (`None` only for a run whose row
    /// lost it).
    pub flow_version: Option<String>,
    pub workflow_id: String,
    /// The trigger `workflow.shared.run` checked against the flow's list.
    pub trigger: Option<String>,
}

impl FlowStamp {
    /// Adds `flowId` and `flowVersion` to an event's payload. A run that pinned no version (one
    /// of a built-in flow) leaves the field out, never null.
    pub(crate) fn add_to(&self, payload: &mut serde_json::Map<String, Value>) {
        payload.insert("flowId".into(), json!(self.flow_id));
        if let Some(version) = &self.flow_version {
            payload.insert("flowVersion".into(), json!(version));
        }
    }
}

/// What `repos.record` changed in a project's repository list. Counts and names only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSummary {
    /// Repositories now in use.
    pub active: u32,
    pub added: u32,
    /// A default branch or remote that changed.
    pub changed: u32,
    /// Recorded repositories the search no longer found, now marked missing.
    pub missing: u32,
    /// Recorded repositories the search no longer found, dropped.
    pub forgotten: u32,
    /// Found repositories the person took out of the list: they stay out.
    pub excluded: u32,
    /// The identities of the repositories in use (never a name: names come from folders).
    pub repo_ids: Vec<String>,
}

/// The host's project repository list (the thread runtime keeps it).
pub trait RepoRegistry: Send + Sync + std::fmt::Debug {
    /// Records what a search found for `project_id`.
    fn record_found(
        &self,
        project_id: &str,
        found: &[tamma_git::repos::FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> Result<RecordSummary>;
}

fn params_of<T: serde::de::DeserializeOwned>(action: &str, params: &Value) -> Result<T> {
    serde_json::from_value(params.clone()).map_err(|e| {
        WorkflowError::invalid(format!(
            "the flow's parameters for {action} are not valid: {e}"
        ))
    })
}

fn done(output: Value) -> Step {
    Step::Done {
        capture: None,
        document_id: None,
        output: Some(output),
    }
}

/// The output of the step that ran `action` (a flow names its own steps).
fn output_of(wf: &WorkflowRow, action: &str) -> Value {
    wf.graph
        .iter()
        .find_map(|s| match s {
            StageDef::Action {
                stage_id,
                action: a,
                ..
            } if a == action => wf.outputs.get(stage_id).cloned(),
            _ => None,
        })
        .unwrap_or_default()
}

/// Whether a completed run of `flow`, with these step outputs, counts as a recent run under
/// `rule`: its last step's outcome is one the rule lists. Outputs that do not read as steps
/// never count, so the flow runs again.
fn counts_as_recent(flow: &SharedFlow, rule: &TriggerRule, outputs: &str) -> bool {
    let steps: serde_json::Map<String, Value> = serde_json::from_str(outputs).unwrap_or_default();
    flow.stages
        .last()
        .and_then(|last| steps.get(last.id()))
        .and_then(|step| step["outcome"].as_str())
        // A rule asked this always lists its outcomes: only a trigger with a skip asks, and
        // the loader refuses a skip without them.
        .is_some_and(|o| rule.outcomes.iter().flatten().any(|listed| listed == o))
}

/// The kind of a search error, without its text (which can name a folder).
fn find_error(e: &tamma_git::GitError) -> &'static str {
    match e {
        tamma_git::GitError::UnsafePath(_) => "refused",
        tamma_git::GitError::Io(_) => "io",
        _ => "git",
    }
}

fn stamp(wf: &WorkflowRow) -> FlowStamp {
    FlowStamp {
        flow_id: wf.definition_id.clone(),
        flow_version: wf.params["input"][PINNED_VERSION]
            .as_str()
            .map(str::to_owned),
        workflow_id: wf.workflow_id.clone(),
        trigger: wf.params["input"]["trigger"].as_str().map(str::to_owned),
    }
}

impl Workflows {
    /// Installs the project repository list the `repos.record` step writes to.
    pub fn set_repo_registry(&self, registry: Arc<dyn RepoRegistry>) {
        *crate::service::lock(&self.repo_registry) = Some(registry);
    }

    /// The gate of a shared flow's step: a mutating primitive asks through its action's gate;
    /// a read runs. An unknown primitive is refused when it runs.
    pub(crate) fn shared_flow_gate(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        action: &str,
    ) -> Result<Option<Step>> {
        match primitive(action) {
            Some(p) if p.mutating => self.action_gate(wf, stage_id, p.action_key, p.title),
            _ => Ok(None),
        }
    }

    /// Runs one step of a shared flow.
    pub(crate) fn run_shared_action(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        action: &str,
        params: &Value,
    ) -> Result<Step> {
        check_params(Runs::Workflow, action, params)?;
        match action {
            "repos.find" => self.repos_find(wf, params_of(action, params)?),
            "repos.record" => self.repos_record(wf, &params_of::<RecordParams>(action, params)?),
            "processes.list" => self.processes_list(wf, &params_of(action, params)?),
            "processes.stop" => self.processes_stop(
                wf,
                stage_id,
                &stamp(wf),
                &output_of(wf, "processes.list"),
                &params_of(action, params)?,
            ),
            "processes.report" => self.processes_report(
                wf,
                stage_id,
                &stamp(wf),
                &output_of(wf, "processes.list"),
                &output_of(wf, "processes.stop"),
            ),
            "load.read" => self.load_read(wf, &params_of(action, params)?),
            "load.judge" => {
                self.load_judge(&output_of(wf, "load.read"), &params_of(action, params)?)
            }
            "load.leftovers" => self.load_leftovers(wf, &stamp(wf), &params_of(action, params)?),
            "load.report" => self.load_report(
                wf,
                stage_id,
                &stamp(wf),
                &output_of(wf, "load.read"),
                &output_of(wf, "load.judge"),
                &output_of(wf, "load.leftovers"),
            ),
            "repos.report" => self.repos_report(wf, stage_id),
            "status.classify" => self.status_classify(wf, stage_id),
            "status.gather" => self.status_gather(wf, params_of(action, params)?),
            "status.reconcile" => self.status_reconcile(wf),
            "status.answer" => self.status_answer_step(wf, &stamp(wf), params_of(action, params)?),
            "status.fix_stale" => self.status_fix_stale(wf, stage_id, &stamp(wf)),
            other => Err(WorkflowError::invalid(format!(
                "unknown shared action {other}"
            ))),
        }
    }

    fn repos_find(&self, wf: &WorkflowRow, ask: tamma_git::repos::FindParams) -> Result<Step> {
        let failed = |reason: &str| Ok(done(json!({"outcome": outcome::FAILED, "reason": reason})));
        // The project's own folder, looked up by its id: never a folder a caller passed in.
        let Some(project) = self.hygiene_folder(&wf.project_id)? else {
            return failed("no_folder");
        };
        // The host's Git; without its workspace (Git did not open at start) there is none.
        let Some(git) = self.cfg.ports.workspace.as_ref().map(|ws| ws.git().clone()) else {
            return failed("git_missing");
        };
        let found = match tamma_git::repos::find(&git, &project, &ask) {
            Ok(found) => found,
            // The error can name a folder: only its kind is kept.
            Err(e) => return failed(find_error(&e)),
        };
        let facts = json!({
            "outcome": outcome::FOUND,
            "found": found.repos.len(),
            "limited": found.limited,
            "entries": found.entries,
            "applied": {
                "roots": found.applied.roots.len(),
                "max_depth": found.applied.max_depth,
                "skip": found.applied.skip.len(),
                "max_entries": found.applied.max_entries,
                "deadline_ms": found.applied.deadline_ms,
            },
        });
        let s = stamp(wf);
        self.tx(|tx| {
            tx.execute(
                "DELETE FROM repos_found WHERE workflow_id = ?1",
                [&wf.workflow_id],
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT INTO repos_found
                   (workflow_id, rel, path, repo_id, default_branch, remote_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for r in &found.repos {
                ins.execute(params![
                    wf.workflow_id,
                    r.rel,
                    r.path.to_string_lossy(),
                    r.repo_id,
                    r.default_branch,
                    r.remote_url
                ])?;
            }
            let mut payload = facts.clone();
            // `project_id` is the store's key for a PROJECT event.
            payload["project_id"] = json!(wf.project_id);
            payload["projectId"] = json!(wf.project_id);
            payload["workflowId"] = json!(wf.workflow_id);
            payload["flowId"] = json!(s.flow_id);
            payload["flowVersion"] = json!(s.flow_version);
            payload["trigger"] = json!(s.trigger);
            ev(FOUND_EVENT, payload)
                .tag("projectId", &wf.project_id)
                .tag("workflowId", &wf.workflow_id)
                .emit(tx)
        })?;
        Ok(done(facts))
    }

    fn repos_found(&self, workflow_id: &str) -> Result<Vec<tamma_git::repos::FoundRepo>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT rel, path, repo_id, default_branch, remote_url FROM repos_found
                 WHERE workflow_id = ?1 ORDER BY rel",
            )?;
            let rows = stmt
                .query_map([workflow_id], |r| {
                    Ok(tamma_git::repos::FoundRepo {
                        rel: r.get(0)?,
                        path: PathBuf::from(r.get::<_, String>(1)?),
                        repo_id: r.get(2)?,
                        default_branch: r.get(3)?,
                        remote_url: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    fn repos_record(&self, wf: &WorkflowRow, ask: &RecordParams) -> Result<Step> {
        if output_of(wf, "repos.find")["outcome"] != outcome::FOUND {
            return Ok(done(
                json!({"outcome": outcome::SKIPPED, "reason": "nothing_found"}),
            ));
        }
        let registry = crate::service::lock(&self.repo_registry).clone();
        let Some(registry) = registry else {
            return Ok(done(
                json!({"outcome": outcome::FAILED, "reason": "no_registry"}),
            ));
        };
        let found = self.repos_found(&wf.workflow_id)?;
        let summary = registry.record_found(&wf.project_id, &found, ask.on_gone, &stamp(wf))?;
        let mut out = serde_json::to_value(&summary)?;
        out["outcome"] = json!(outcome::RECORDED);
        Ok(done(out))
    }

    fn repos_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let find = output_of(wf, "repos.find");
        let record = output_of(wf, "repos.record");
        let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
        // Why nothing was recorded: the search's reason when it failed, else the record's.
        let reason = if find["outcome"] == outcome::FAILED {
            &find["reason"]
        } else {
            &record["reason"]
        };
        let outcome = if record["outcome"] != outcome::RECORDED {
            outcome::FAILED
        } else if !find["limited"].is_null() {
            outcome::LIMITED
        } else if n(&record, "added")
            + n(&record, "changed")
            + n(&record, "missing")
            + n(&record, "forgotten")
            == 0
        {
            outcome::UNCHANGED
        } else {
            outcome::CHANGED
        };
        let s = stamp(wf);
        self.tx(|tx| {
            ev(
                REPOS_EVENT,
                json!({
                    "project_id": wf.project_id,
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flowId": s.flow_id,
                    "flowVersion": s.flow_version,
                    "trigger": s.trigger,
                    "outcome": outcome,
                    "reason": reason,
                    "limited": find["limited"],
                    "found": n(&find, "found"),
                    "active": n(&record, "active"),
                    "added": n(&record, "added"),
                    "changed": n(&record, "changed"),
                    "missing": n(&record, "missing"),
                    "forgotten": n(&record, "forgotten"),
                    "excluded": n(&record, "excluded"),
                    "repoIds": record["repo_ids"],
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({"outcome": outcome, "reason": reason})))
    }

    /// `workflow.shared.run {flow_id, project_id, trigger, wait?}`: starts a shared flow for a
    /// project when the flow declares the trigger and its rule allows it. Never silent: a run
    /// already going (it may wait on the person) is answered with its status, also when its
    /// flow is off or no longer provided, and a skipped start says why. Two triggers at once
    /// start one run. An unknown or removed project starts nothing.
    pub fn shared_flow_run(&self, raw: Value, principal: &str) -> Result<Value> {
        let flows = self.shared_flows();
        self.shared_flow_run_in(&flows, raw, principal)
    }

    /// [`Self::shared_flow_run`] for a start the person or the Orchestrator asked for: when the
    /// flow is not here yet and the store may still bring it, the start is kept (`held`, with its
    /// `held_id`, and `held_ids`: every start of the flow kept for the project, which a cancel
    /// of each stops) and made when the flow comes, instead of being refused. Tamma's own starts
    /// (a stop of leftover processes) do not wait like this.
    pub fn shared_flow_start(&self, raw: Value, principal: &str) -> Result<Value> {
        let flows = self.shared_flows();
        let flow_id = raw["flow_id"].as_str().unwrap_or_default().to_owned();
        let project_id = raw["project_id"].as_str().unwrap_or_default().to_owned();
        let mut answer = self.shared_flow_run_holding(&flows, raw, principal, true)?;
        if answer["held"] == true {
            // The flow may have come while this start was kept: what came then saw no kept
            // start, so it is made now.
            if !crate::prompt_wait::still_coming(&self.shared_flows(), &flow_id) {
                self.start_held_shared_flows();
            }
            let held_id = answer["held_id"].as_str().unwrap_or_default().to_owned();
            let kept = self.held_starts_of(&flow_id, &project_id)?;
            // Made just now: the answer is the run it made, from its start's receipt. One that
            // ended without a run said why in the project's chat, and stays skipped here.
            if !kept.contains(&held_id) {
                if let Some(id) = self
                    .held_start_run(&held_id)?
                    .and_then(|run| run["workflow_id"].as_str().map(str::to_owned))
                {
                    let flows = self.shared_flows();
                    answer =
                        self.shared_flow_reply(flows.startable(&flow_id), &flow_id, &id, None)?;
                    answer["joined"] = json!(false);
                    answer["held_id"] = json!(held_id);
                }
            }
            answer["held"] = json!(!kept.is_empty());
            answer["held_ids"] = json!(kept);
        }
        Ok(answer)
    }

    /// The answer to a start of `flow_id` (`flow`, when it is here) that run `workflow_id`
    /// answers: `skipped` with its reason, or the run it is.
    fn shared_flow_reply(
        &self,
        flow: Option<&SharedFlow>,
        flow_id: &str,
        workflow_id: &str,
        skipped: Option<&str>,
    ) -> Result<Value> {
        let run = self.workflow_status(json!({"workflow_id": workflow_id}))?;
        Ok(json!({
            "flow_id": flow_id,
            "skipped": skipped.is_some(),
            "reason": skipped,
            "workflow_id": workflow_id,
            "status": run["status"],
            // Each step's counts; the steps' own outputs stay in the run.
            "steps": step_counts(&run["outputs"]),
            // The one step the flow delivers, scrubbed of anything secret-looking.
            "deliverable": flow
                .and_then(|flow| flow.deliverable.as_ref())
                .map(|step| tamma_core::redact::scrub_history_json(
                    run["outputs"][step].clone(),
                    DELIVERABLE_STRING_BUDGET,
                )),
        }))
    }

    /// Makes `flows` the shared flow definitions starts use, in place of any before: the app
    /// ships none, so until the host provides them every start says the flow is unavailable.
    /// Flows that come after [`Self::recover`] also start what it could not: the stop of what
    /// ended runs left, once; work that waited for a flow the store turned off goes on once
    /// that flow is on; and a start kept while its flow was downloading is made now that it is
    /// here.
    pub fn set_shared_flows(&self, mut flows: Loaded) {
        refuse_cycles(&mut flows);
        *crate::service::lock(&self.shared_flows) = Arc::new(flows);
        self.flows_were_provided();
        self.stop_left_processes_when_provided();
        // Work that waited for a flow the store had turned off goes on once it is on again.
        if let Err(e) = self.resume_flow_off_waits() {
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "work waiting for a flow that is on again was not resumed"
            );
        }
        self.start_held_shared_flows();
    }

    /// Records that the engine would have used `flow_id`, and why it cannot (`reason`: one of
    /// [`Loaded::absent`]'s values, or why a referenced stop flow could not be used).
    pub(crate) fn say_flow_unavailable(
        &self,
        flow_id: &str,
        project_id: Option<&str>,
        trigger: &str,
        reason: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            let mut e = ev(
                UNAVAILABLE_EVENT,
                json!({
                    "flowId": flow_id,
                    "projectId": project_id,
                    "trigger": trigger,
                    "reason": reason,
                }),
            );
            // A machine-wide flow (no project) is tagged with none.
            if let Some(project) = project_id {
                e = e.tag("projectId", project);
            }
            e.emit(tx)
        })
    }

    /// The flow versions unfinished runs started with, as `(id, version)`.
    pub fn flow_versions_in_use(&self) -> Result<std::collections::BTreeSet<(String, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT definition_id, json_extract(params, '$.input.{PINNED_VERSION}')
                 FROM workflows
                 WHERE status IN ('running', 'waiting', 'escalated')
                   AND json_extract(params, '$.input.{PINNED_VERSION}') IS NOT NULL"
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The shared flow definitions the host provided.
    pub fn shared_flows(&self) -> Arc<Loaded> {
        crate::service::lock(&self.shared_flows).clone()
    }

    /// [`Self::shared_flow_run`] over the definitions in `flows`.
    pub fn shared_flow_run_in(&self, flows: &Loaded, raw: Value, principal: &str) -> Result<Value> {
        self.shared_flow_run_holding(flows, raw, principal, false)
    }

    /// A start over `flows`; `hold`: kept when the flow may still come
    /// ([`Self::shared_flow_start`]).
    pub(crate) fn shared_flow_run_holding(
        &self,
        flows: &Loaded,
        raw: Value,
        principal: &str,
        hold: bool,
    ) -> Result<Value> {
        let word = |field: &str| {
            raw[field]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                .ok_or_else(|| WorkflowError::invalid(format!("{field} is required")))
        };
        let (flow_id, project_id, trigger) =
            (word("flow_id")?, word("project_id")?, word("trigger")?);
        // The caller names the trigger, so a name nothing fires is refused whatever the flow is.
        if Trigger::named(trigger).is_none() {
            return Err(WorkflowError::invalid("nothing fires that trigger"));
        }
        let startable = match flows.startable(flow_id) {
            Some(flow) if flow.runs == Runs::Inline => {
                return Err(WorkflowError::invalid(
                    "this shared flow runs inside a checkout, never by itself",
                ));
            }
            Some(flow) if flow.has_model_stages() => {
                return Err(WorkflowError::invalid(
                    "this shared flow runs through the devrun driver, never workflow.shared.run",
                ));
            }
            Some(flow) => {
                let rule = flow.triggers.get(trigger).ok_or_else(|| {
                    WorkflowError::invalid("this flow does not start on that trigger")
                })?;
                Some((flow, rule))
            }
            None => None,
        };
        let latest = |active: bool| {
            self.read(|c| {
                Ok(c.query_row(
                    &format!(
                        "SELECT workflow_id, status, updated_at, outputs FROM workflows
                         WHERE definition_id = ?1 AND project_id = ?2 AND dry_run = 0
                           AND COALESCE(json_extract(params, '$.input.own_run'), 0) = 0 {}
                         ORDER BY created_at DESC, rowid DESC LIMIT 1",
                        if active {
                            "AND status IN ('running', 'waiting', 'escalated')"
                        } else {
                            ""
                        }
                    ),
                    params![flow_id, project_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
                .optional()?)
            })
        };
        let reply = |workflow_id: &str, skipped: Option<&str>| -> Result<Value> {
            self.shared_flow_reply(
                startable.map(|(flow, _)| flow),
                flow_id,
                workflow_id,
                skipped,
            )
        };
        let (workflow_id, joined) = {
            let _one_start = crate::service::lock(&self.shared_flow_starts);
            // A run already going comes first: it finishes on the version it started with, also
            // when its flow is off now. A built-in workflow's runs are not this call's to show,
            // nor is a run that answers its own start only (`latest` passes those over).
            let each_start_runs = startable.is_some_and(|(_, rule)| rule.each_start_runs);
            let going = if each_start_runs || built_in(flow_id) {
                None
            } else {
                latest(true)?
            };
            if let Some((id, ..)) = going {
                (id, true)
            } else {
                let Some((flow, rule)) = startable else {
                    let hold = hold.then_some((&raw, principal));
                    return self.shared_flow_not_startable(flows, flow_id, hold);
                };
                if let (Some(within), Some((id, status, at, outputs))) =
                    (rule.skip_if_completed_within_secs, latest(false)?)
                {
                    if status == "completed"
                        && counts_as_recent(flow, rule, &outputs)
                        && i128::from(self.secs_since(&at)) < i128::from(within)
                    {
                        return reply(&id, Some("recent"));
                    }
                }
                // What the caller asks the flow (a question), only where each start is its own
                // run. The trigger and the version are always the ones checked above.
                let mut input = match &raw["input"] {
                    Value::Object(fields) if rule.each_start_runs => fields.clone(),
                    _ => serde_json::Map::new(),
                };
                input.insert("trigger".into(), json!(trigger));
                input.insert(PINNED_VERSION.into(), json!(flow.version.to_string()));
                input.insert(PINNED_SHA256.into(), json!(flow.sha256));
                input.insert(OWN_RUN.into(), json!(rule.each_start_runs));
                // Every flow runs only for a project the person has; the registry answers
                // `None` for one that is unknown, removed or without a folder.
                let Some(folder) = self.hygiene_folder(project_id)? else {
                    return Ok(json!({
                        "flow_id": flow.id,
                        "skipped": true,
                        "reason": "no_project",
                        "workflow_id": null,
                    }));
                };
                let mut start = json!({
                    "definition_id": flow.id,
                    "title": flow.title,
                    "project_id": project_id,
                    // The run pins the version it starts with.
                    "input": input,
                    // Driven below, outside the lock, so a trigger arriving meanwhile sees it.
                    "wait": false,
                });
                // The folder goes to the run only when the flow reads it.
                if flow.needs_project_folder {
                    start["repo_path"] = json!(folder.to_string_lossy());
                }
                // A kept start's id: made again after a restart, it is the same run.
                if let Some(id) = raw["command_id"]
                    .as_str()
                    .filter(|id| crate::prompt_wait::is_held_id(id))
                {
                    start["command_id"] = json!(id);
                }
                // A start that is its own run may name its issue (a chat message's).
                if let Some(issue) = raw["issue_id"].as_str().filter(|_| rule.each_start_runs) {
                    start["issue_id"] = json!(issue);
                }
                let started = self.start_shared_flow(start, principal, flow.definition())?;
                (
                    serde_json::from_value::<String>(started["workflow_id"].clone())?,
                    false,
                )
            }
        };
        // One driver per run: a caller that waits on a run already going waits for its driver.
        if raw["wait"].as_bool().unwrap_or(false) {
            self.drive(&workflow_id)?;
        }
        // `joined`: a run already going answered this start; its steps may have read what
        // this trigger is about before it came.
        let mut answer = reply(&workflow_id, None)?;
        answer["joined"] = json!(joined);
        Ok(answer)
    }

    /// The answer to a start of a flow that cannot start: broken, with its reason; turned off
    /// in the flow store (it, or a flow it starts, named); or not provided. With `hold` (the
    /// start and who asked), a flow the store may still bring is not refused: the start is kept
    /// (`held`, `held_id`) and made when the flow comes.
    fn shared_flow_not_startable(
        &self,
        flows: &Loaded,
        flow_id: &str,
        hold: Option<(&Value, &str)>,
    ) -> Result<Value> {
        if let (None, Some(refused)) = (flows.broken(flow_id), flows.start_refused(flow_id)) {
            // Its definition loaded: nothing is broken, the store said no new run starts.
            tracing::info!(flow = ?flow_id, reason = refused.reason(), "a start of a flow that is turned off ran nothing");
            return Ok(json!({
                "flow_id": flow_id,
                "skipped": true,
                "reason": refused.reason(),
                "turned_off": match &refused {
                    Refusal::TurnedOff(off) => json!(off),
                    Refusal::TooDeep => Value::Null,
                },
                "why": refused.text(flow_id),
                "workflow_id": null,
            }));
        }
        let Some(off) = flows.broken(flow_id) else {
            // No definition provided: nothing runs now, and the answer says so (never an
            // error, so a project opening or a person's "Scan again" shows it as a plain line).
            let mut answer = json!({
                "flow_id": flow_id,
                "skipped": true,
                "reason": flows.absent(flow_id),
                "workflow_id": null,
            });
            if let Some((raw, principal)) =
                hold.filter(|_| crate::prompt_wait::still_coming(flows, flow_id))
            {
                answer["held"] = json!(true);
                answer["held_id"] = json!(self.hold_shared_flow_start(raw, principal)?);
            }
            return Ok(answer);
        };
        // Said once per flow and version while this process runs; every start is refused.
        let first = crate::service::lock(&self.shared_flows_reported_off)
            .insert((off.id.clone(), off.version.clone()));
        if first {
            self.tx(|tx| {
                ev(
                    DISABLED_EVENT,
                    json!({"flowId": off.id, "flowVersion": off.version, "reason": off.reason}),
                )
                .emit(tx)
            })?;
        }
        Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidParams,
            FLOW_DISABLED,
            format!("The shared flow {} is off: {}", off.id, off.reason),
        ))
    }
}

/// Each step's counts for `workflow.shared.run`'s reply: the numbers, flags and short codes
/// (an outcome, a reason, a limit) at the top of its output. Text, lists and nested facts stay in
/// the run, so nothing a step read (a note, a folder, a title) reaches the caller this way; what
/// is kept is scrubbed as the deliverable is.
fn step_counts(outputs: &Value) -> Value {
    let is_code = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
    };
    let counts = |output: &Value| -> Value {
        let kept = output
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| match v {
                Value::Number(_) | Value::Bool(_) => true,
                Value::String(s) => is_code(s),
                _ => false,
            });
        Value::Object(kept.map(|(k, v)| (k.clone(), v.clone())).collect())
    };
    let steps = outputs.as_object().into_iter().flatten();
    let kept = Value::Object(steps.map(|(id, out)| (id.clone(), counts(out))).collect());
    // A code-shaped string can still be a token (`ghp_…` is lowercase-safe): scrubbed like the
    // deliverable.
    tamma_core::redact::scrub_history_json(kept, DELIVERABLE_STRING_BUDGET)
}

/// The longest string the reply's deliverable carries, after scrubbing.
const DELIVERABLE_STRING_BUDGET: usize = 64 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up flow for these tests (the app ships no definition).
    const SAMPLE_ID: &str = "sample.repos.scan";
    const SAMPLE: &str =
        include_str!("../tests/fixtures/sample-flows/sample.repos.scan/1.0.0.json");

    fn sample() -> SharedFlow {
        load(&[(SAMPLE_ID, SAMPLE)])
            .flow(SAMPLE_ID)
            .unwrap()
            .clone()
    }

    #[test]
    fn the_sample_flow_loads_and_is_known_by_its_id() {
        let loaded = load(&[(SAMPLE_ID, SAMPLE)]);
        assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
        assert_eq!(loaded.flows.len(), 1);
        assert!(loaded.knows(SAMPLE_ID));
        assert!(!loaded.knows("work"));
        // One that did not load is known too: a plain start still refuses it.
        assert!(load(&[("broken.flow", "{")]).knows("broken.flow"));
    }

    fn discover_with(edit: impl FnOnce(&mut Value)) -> String {
        let mut flow: Value = serde_json::from_str(SAMPLE).unwrap();
        edit(&mut flow);
        flow.to_string()
    }

    #[test]
    fn a_primitive_that_says_it_changes_nothing_where_the_matrix_says_otherwise_is_refused() {
        // A sample primitive: the read step's action, said to change something.
        let writes = Primitive {
            mutating: true,
            ..WORKTREE_PRIMITIVES[0]
        };
        assert!(in_the_matrix(&writes)
            .unwrap_err()
            .contains("worktree.status goes through worktree.status, which"));
        // And the other way: a write said to change nothing.
        let reads = Primitive {
            mutating: false,
            ..WORKTREE_PRIMITIVES[2]
        };
        assert!(in_the_matrix(&reads).is_err());
    }

    #[test]
    fn every_primitive_is_a_shipped_matrix_action_at_its_level() {
        for p in PRIMITIVES.iter().chain(&WORKTREE_PRIMITIVES) {
            assert_eq!(in_the_matrix(p), Ok(()));
        }
        let wrong = Primitive {
            level: 0,
            ..WORKTREE_PRIMITIVES[2]
        };
        assert_eq!(
            in_the_matrix(&wrong),
            Err(
                "worktree.create goes through effect:worktree.create, which is level 20, not 0"
                    .into()
            )
        );
        let unknown = Primitive {
            action_key: "worktree.erase",
            ..WORKTREE_PRIMITIVES[0]
        };
        assert!(in_the_matrix(&unknown)
            .unwrap_err()
            .contains("not an action"));
    }

    #[test]
    fn the_worktree_steps_are_the_worktree_matrix_actions() {
        let steps: Vec<_> = WORKTREE_PRIMITIVES.iter().map(|p| p.id).collect();
        assert_eq!(
            steps,
            ["worktree.status", "worktree.reuse", "worktree.create"]
        );
        let m = tamma_decide::matrix::shipped_matrix();
        let ids: Vec<_> = WORKTREE_PRIMITIVES
            .iter()
            .map(|p| m.canonical_action_id(p.action_key).unwrap())
            .collect();
        assert_eq!(
            ids,
            ["worktree.status", "worktree.create", "worktree.create"]
        );
    }

    #[test]
    fn getting_a_flow_says_why_there_is_none() {
        let loaded = load(&[("x.y", "{")]);
        assert!(loaded.get("x.y").unwrap_err().contains("does not parse"));
        assert!(loaded.get("z.w").unwrap_err().contains("no shared flow"));
        assert_eq!(
            load(&[(SAMPLE_ID, SAMPLE)]).get(SAMPLE_ID).unwrap().id,
            SAMPLE_ID
        );
    }

    #[test]
    fn a_bad_definition_is_off_by_itself_and_says_why() {
        let bad_version = discover_with(|f| f["version"] = json!(0));
        let unknown_action = discover_with(|f| f["stages"][1]["action"] = json!("repos.erase"));
        let bad_param = discover_with(|f| f["stages"][0]["params"]["max_depth"] = json!("deep"));
        let extra_param = discover_with(|f| f["stages"][2]["params"]["loud"] = json!(true));
        let no_trigger = discover_with(|f| f["triggers"] = json!({}));
        let twice = discover_with(|f| f["stages"][1]["stage_id"] = json!("find"));
        let other_id = discover_with(|f| f["id"] = json!("project.repos.other"));
        let cases = [
            ("bad.version", bad_version.as_str(), "/version"),
            (
                "unknown.action",
                unknown_action.as_str(),
                "/stages/1/action",
            ),
            (
                "bad.param",
                bad_param.as_str(),
                "/stages/0/params/max_depth",
            ),
            ("extra.param", extra_param.as_str(), "/stages/2/params"),
            ("no.trigger", no_trigger.as_str(), "/triggers"),
            (
                "step.twice",
                twice.as_str(),
                "named twice, at /stages/1/stage_id",
            ),
            ("other.id", other_id.as_str(), "another id"),
            ("bad.json", "{\"id\": ", "does not parse"),
        ];
        for (id, text, why) in cases {
            // Each one under its own id, beside the good sample flow.
            let text = text.replace(SAMPLE_ID, id);
            let loaded = load(&[(id, &text), (SAMPLE_ID, SAMPLE)]);
            assert!(loaded.flow(SAMPLE_ID).is_some(), "{id}");
            assert!(loaded.flow(id).is_none(), "{id}");
            let off = loaded.broken(id).unwrap();
            assert!(off.reason.contains(why), "{id}: {}", off.reason);
        }
    }

    fn reason(text: &str) -> String {
        let loaded = load(&[(SAMPLE_ID, text)]);
        assert!(loaded.flow(SAMPLE_ID).is_none(), "{text}");
        loaded.broken(SAMPLE_ID).unwrap().reason.clone()
    }

    #[test]
    fn a_version_that_is_not_major_minor_patch_is_refused_by_name() {
        let bad = [
            json!(1),
            json!("1"),
            json!("1.0"),
            json!("1.0.0.0"),
            json!("01.0.0"),
            json!("1.00.0"),
            json!("1.0.0-beta"),
            json!("v1.0.0"),
            json!(" 1.0.0"),
            json!("+1.0.0"),
            json!("1..0"),
            json!(null),
        ];
        for version in bad {
            let why = reason(&discover_with(|f| f["version"] = version.clone()));
            assert!(
                why.ends_with("the definition format, at /version"),
                "{version}: {why}"
            );
        }
        // The format allows any number of digits; the app reads 32 bits.
        let huge = reason(&discover_with(|f| f["version"] = json!("99999999999.0.0")));
        assert_eq!(huge, "it holds a value the app cannot read");
        for good in ["0.1.0", "1.0.0", "10.20.30"] {
            let text = discover_with(|f| f["version"] = json!(good));
            let loaded = load(&[(SAMPLE_ID, &text)]);
            assert_eq!(loaded.flow(SAMPLE_ID).unwrap().version.to_string(), good);
        }
    }

    #[test]
    fn a_definition_names_the_engine_it_needs_and_a_newer_one_is_refused() {
        let newer_engine = ENGINE_API_VERSION + 1;
        // This engine's own version is enough.
        let exact = discover_with(|f| {
            f["requires"]["engine"] = json!(format!(">={ENGINE_API_VERSION}"));
        });
        let loaded = load(&[(SAMPLE_ID, &exact)]);
        assert!(loaded.flow(SAMPLE_ID).is_some(), "{:?}", loaded.broken);
        let missing = reason(&discover_with(|f| {
            f.as_object_mut().unwrap().remove("requires");
        }));
        assert!(missing.ends_with("at /requires"), "{missing}");
        let not_a_table = reason(&discover_with(|f| f["requires"] = json!(">=1")));
        assert!(not_a_table.ends_with("at /requires"), "{not_a_table}");
        let malformed = [
            json!(null),
            json!(1),
            json!("1"),
            json!(">1"),
            json!(">= 1"),
            json!(">=0"),
            json!(">=01"),
            json!(">=1.0"),
        ];
        for engine in malformed {
            let why = reason(&discover_with(|f| f["requires"]["engine"] = engine.clone()));
            assert!(why.ends_with("at /requires/engine"), "{engine}: {why}");
        }
        let huge = reason(&discover_with(|f| {
            f["requires"]["engine"] = json!(">=99999999999")
        }));
        assert_eq!(huge, "it holds a value the app cannot read");
        let newer = reason(&discover_with(|f| {
            f["requires"]["engine"] = json!(format!(">={newer_engine}"));
        }));
        assert_eq!(
            newer,
            format!(
                "sample.repos.scan 1.0.0 needs engine >={newer_engine}; this engine is \
                 {ENGINE_API_VERSION}"
            )
        );
        // Said for that reason even when it uses what this engine cannot read.
        let unknown = reason(&discover_with(|f| {
            f["requires"]["engine"] = json!(format!(">={newer_engine}"));
            f["stages"][0]["kind"] = json!("a-kind-from-later");
            f["since"] = json!("later");
        }));
        assert_eq!(
            unknown,
            format!(
                "sample.repos.scan 1.0.0 needs engine >={newer_engine}; this engine is \
                 {ENGINE_API_VERSION}"
            )
        );
    }

    /// Engine 4 (0.1.71) still runs what needs an older engine, and refuses what needs 5.
    #[test]
    fn engine_4_loads_flows_for_engines_2_and_3_and_refuses_one_for_5() {
        assert_eq!(ENGINE_API_VERSION, 4);
        for older in [">=1", ">=2", ">=3", ">=4"] {
            let text = discover_with(|f| f["requires"]["engine"] = json!(older));
            let loaded = load(&[(SAMPLE_ID, &text)]);
            assert!(
                loaded.flow(SAMPLE_ID).is_some(),
                "{older}: {:?}",
                loaded.broken
            );
        }
        let five = reason(&discover_with(|f| f["requires"]["engine"] = json!(">=5")));
        assert_eq!(
            five,
            "sample.repos.scan 1.0.0 needs engine >=5; this engine is 4"
        );
    }

    #[test]
    fn new_runs_use_the_highest_version_that_loaded() {
        let version = |v: &str| discover_with(|f| f["version"] = json!(v));
        let (a, b, c) = (version("1.2.0"), version("1.10.0"), version("1.9.3"));
        let loaded = load(&[(SAMPLE_ID, &a), (SAMPLE_ID, &b), (SAMPLE_ID, &c)]);
        assert!(loaded.broken.is_empty());
        assert_eq!(
            loaded.flow(SAMPLE_ID).unwrap().version.to_string(),
            "1.10.0"
        );
    }

    #[test]
    fn a_flow_with_any_broken_version_is_refused_by_get_as_at_the_start() {
        // A good 1.0.0 and a broken 1.1.0: nothing falls back to the version that loaded.
        let good = discover_with(|f| f["version"] = json!("1.0.0"));
        let bad = discover_with(|f| {
            f["version"] = json!("1.1.0");
            f["requires"] = json!({"engine": ">=999"});
        });
        let loaded = load(&[(SAMPLE_ID, &good), (SAMPLE_ID, &bad)]);
        let refused = loaded.get(SAMPLE_ID).unwrap_err();
        assert!(refused.contains("needs engine >=999"), "{refused}");
        let only_good = load(&[(SAMPLE_ID, &good)]);
        assert_eq!(
            only_good.get(SAMPLE_ID).unwrap().version.to_string(),
            "1.0.0"
        );
    }

    #[test]
    fn discovery_carries_the_flows_parameters_not_the_codes_caps() {
        let flow = sample();
        assert_eq!(flow.version.to_string(), "1.0.0");
        let StageDef::Action { params, .. } = &flow.stages[0] else {
            unreachable!()
        };
        let find: tamma_git::repos::FindParams = params_of("repos.find", params).unwrap();
        assert_eq!(find.max_depth, 2);
        assert_eq!(find.roots, ["."]);
        assert!(find.skip.iter().any(|s| s == "node_modules"));
        assert!(!find.descend_into_repos);
        assert_eq!(find.skip_case, tamma_git::repos::SkipCase::Platform);
        // The parameters sit under the code's floors, so they apply as written.
        assert_eq!(find.clamped_to(tamma_git::repos::FLOORS), find);
        assert_eq!(
            flow.triggers["project-opened"].skip_if_completed_within_secs,
            Some(300)
        );
        assert!(flow.triggers.contains_key("project-added"));
    }

    #[test]
    fn a_steps_counts_keep_numbers_flags_and_codes_only() {
        let outputs = json!({
            "find": {"outcome": "found", "found": 2, "limited": "max_entries", "entries": 40,
                     "applied": {"roots": 1}, "repos": ["a"]},
            "report": {"outcome": "failed", "reason": "the folder /x is gone", "ok": false,
                       "long": "a".repeat(65)},
            "tell": "a plain string",
        });
        assert_eq!(
            step_counts(&outputs),
            json!({
                "find": {"outcome": "found", "found": 2, "limited": "max_entries", "entries": 40},
                "report": {"outcome": "failed", "ok": false},
                "tell": {},
            })
        );
        assert_eq!(step_counts(&Value::Null), json!({}));
    }

    /// #967 review, should-fix 7: a code-shaped string a step gives at its top level is
    /// scrubbed like the deliverable, so a lowercase token never reaches the reply.
    #[test]
    fn a_token_shaped_code_in_a_steps_output_is_scrubbed_from_its_counts() {
        let token = format!("{}{}", ["gh", "p_"].concat(), "a1".repeat(18));
        let outputs = json!({"find": {"outcome": "found", "x": token, "found": 2}});
        let counts = step_counts(&outputs);
        assert!(!counts.to_string().contains(&token), "{counts}");
        assert_eq!(counts["find"]["outcome"], "found", "{counts}");
        assert_eq!(counts["find"]["found"], 2, "{counts}");
    }

    #[test]
    fn a_shared_flow_runs_without_accounts_and_is_not_in_the_built_in_catalog() {
        // Only `workflow.shared.run` starts it, from the definitions the host provided.
        assert!(crate::engine::definition(SAMPLE_ID).is_none());
        let def = sample().definition();
        assert!(def.local_only());
        assert!(!def.writes_repo());
        let ids: Vec<&str> = def.stages.iter().map(StageDef::id).collect();
        assert_eq!(ids, ["find", "record", "report"]);
        assert!(!def.stages[0].mutating());
        assert!(def.stages[1].mutating());
        assert_eq!(def.stages[1].action_key(), "effect:project.repos.record");
    }

    #[test]
    fn a_run_counts_as_recent_by_the_outcomes_its_trigger_lists() {
        let flow = &sample();
        let opened = &flow.triggers["project-opened"];
        let listed: Vec<&str> = opened
            .outcomes
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        assert_eq!(listed, ["changed", "unchanged"]);
        let run = |report: &str| {
            json!({
                "find": {"outcome": "found"},
                "record": {"outcome": "recorded"},
                "report": {"outcome": report},
            })
            .to_string()
        };
        assert!(counts_as_recent(flow, opened, &run("changed")));
        assert!(counts_as_recent(flow, opened, &run("unchanged")));
        assert!(!counts_as_recent(flow, opened, &run("limited")));
        assert!(!counts_as_recent(flow, opened, &run("failed")));
        assert!(!counts_as_recent(flow, opened, "{}"));
        assert!(!counts_as_recent(flow, opened, "not steps"));
        // A flow may count a limited search as done.
        let lenient = TriggerRule {
            outcomes: Some(vec!["limited".into()]),
            ..opened.clone()
        };
        assert!(counts_as_recent(flow, &lenient, &run("limited")));
    }

    #[test]
    fn a_step_naming_no_primitive_counts_as_a_change_under_its_own_key() {
        // A loaded flow names only primitives; a step built any other way fails closed.
        let step = StageDef::Action {
            stage_id: "x".into(),
            action: "repos.unknown".into(),
            params: json!({}),
            when: None,
            on: BTreeMap::new(),
        };
        assert!(step.mutating());
        assert_eq!(step.action_key(), "shared-flow:repos.unknown");
        assert!(crate::governance::shipped_catalog()
            .descriptors
            .iter()
            .all(|d| d.key != step.action_key()));
    }

    #[test]
    fn a_worktree_step_takes_only_its_own_parameters_and_only_inline() {
        let worktrees: Value = serde_json::from_str(crate::worktree_flow::SAMPLE).unwrap();
        let id = crate::worktree_flow::SAMPLE_ID;
        let with = |edit: &dyn Fn(&mut Value)| {
            let mut flow = worktrees.clone();
            edit(&mut flow);
            flow.to_string()
        };
        assert!(load(&[(id, &with(&|_| {}))]).flow(id).is_some());
        let cases = [
            (
                with(&|f| f["stages"][0]["params"]["child_repos"] = json!("any")),
                "/stages/0/params/child_repos",
            ),
            (
                with(&|f| f["stages"][0]["params"] = json!({})),
                "/stages/0/params",
            ),
            (
                with(&|f| f["stages"][2]["params"]["base_ref"] = json!(1)),
                "/stages/2/params/base_ref",
            ),
            (
                with(&|f| f["stages"][2]["params"]["start_from_origin"] = json!("sometimes")),
                "/stages/2/params/start_from_origin",
            ),
            (
                with(&|f| f["stages"][2]["params"]["setup_from"] = json!("elsewhere")),
                "/stages/2/params/setup_from",
            ),
            (
                with(&|f| f["stages"][2]["params"]["extra"] = json!(true)),
                "/stages/2/params",
            ),
            // A worktree step in a flow that runs as its own run.
            (
                with(&|f| {
                    f.as_object_mut().unwrap().remove("runs");
                }),
                "step look: no primitive action named worktree.status in a flow that runs as its own run",
            ),
        ];
        for (text, why) in cases {
            let off = load(&[(id, &text)]);
            assert!(off.flow(id).is_none(), "{why}");
            let reason = &off.broken(id).unwrap().reason;
            assert!(reason.contains(why), "{why}: {reason}");
        }
        // And a repository step in an inline flow.
        let inline_scan = discover_with(|f| f["runs"] = json!("inline"));
        let reason = load(&[(SAMPLE_ID, &inline_scan)])
            .broken(SAMPLE_ID)
            .unwrap()
            .reason
            .clone();
        assert!(
            reason.contains("no primitive action named repos.find in a flow that runs inline"),
            "{reason}"
        );
    }

    #[test]
    fn a_step_repeated_or_out_of_order_is_refused_by_name() {
        let worktrees: Value = serde_json::from_str(crate::worktree_flow::SAMPLE).unwrap();
        let worktrees_with = |edit: &dyn Fn(&mut Vec<Value>)| {
            let mut flow = worktrees.clone();
            edit(flow["stages"].as_array_mut().unwrap());
            flow.to_string()
        };
        let renamed = |mut step: Value, id: &str| {
            step["stage_id"] = json!(id);
            step
        };
        let find_twice = discover_with(|f| {
            let again = renamed(f["stages"][0].clone(), "find_again");
            f["stages"].as_array_mut().unwrap().insert(1, again);
        });
        let report_first = discover_with(|f| f["stages"].as_array_mut().unwrap().swap(0, 2));
        let create_twice = worktrees_with(&|s| {
            let again = renamed(s[2].clone(), "create_again");
            s.push(again);
        });
        let create_first = worktrees_with(&|s| s.swap(0, 2));
        let no_status = worktrees_with(&|s| {
            s.remove(0);
        });
        let step =
            |flow: &Value, i: usize| flow["stages"][i]["stage_id"].as_str().unwrap().to_owned();
        let discover: Value = serde_json::from_str(SAMPLE).unwrap();
        let cases = [
            (
                SAMPLE_ID,
                find_twice,
                "step find_again: repos.find is already a step".to_owned(),
            ),
            (
                SAMPLE_ID,
                report_first,
                // `repos.report` declares `after: ["repos.find", "repos.record"]`, so putting it
                // first fails its `after` dependency before reaching the position check (which
                // `create_first` below still exercises).
                format!(
                    "step {} (repos.report) reads a repos.find step, which must come before it",
                    step(&discover, 2)
                ),
            ),
            (
                crate::worktree_flow::SAMPLE_ID,
                create_twice,
                "step create_again: worktree.create is already a step".to_owned(),
            ),
            (
                crate::worktree_flow::SAMPLE_ID,
                create_first,
                format!(
                    "step {}: worktree.reuse runs before worktree.create",
                    step(&worktrees, 1)
                ),
            ),
            (
                crate::worktree_flow::SAMPLE_ID,
                no_status,
                "the flow has no worktree.status step".to_owned(),
            ),
        ];
        for (id, text, why) in cases {
            let off = load(&[(id, &text)]);
            assert!(off.flow(id).is_none(), "{why}");
            assert!(
                off.broken(id).unwrap().reason.contains(&why),
                "{why}: {:?}",
                off.broken
            );
        }
    }

    #[test]
    fn a_trigger_that_skips_after_a_recent_run_must_list_the_outcomes_that_count() {
        // A small sample flow, written for this test.
        let sample = |rule: Value| {
            json!({
                "id": "sample.throttle",
                "version": "1.0.0",
                "requires": {"engine": ">=1"},
                "title": "Sample",
                "description": "A sample flow for a test.",
                "triggers": {"person-request": {}, "project-opened": rule},
                "stages": steps_up_to("repos.report", json!({})),
            })
            .to_string()
        };
        let unlisted = load(&[(
            "sample.throttle",
            &sample(json!({"skip_if_completed_within_secs": 600})),
        )]);
        assert!(unlisted.flow("sample.throttle").is_none());
        assert_eq!(
            unlisted.broken("sample.throttle").unwrap().reason,
            "it does not match the definition format, at /triggers"
        );
        let listed = load(&[(
            "sample.throttle",
            &sample(json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchanged"]})),
        )]);
        assert!(listed.flow("sample.throttle").is_some());
        for (rule, why) in [
            (
                json!({"outcomes": ["unchanged"]}),
                "it does not match the definition format, at /triggers",
            ),
            (
                json!({"skip_if_completed_within_secs": 600, "outcomes": []}),
                "it does not match the definition format, at /triggers",
            ),
            // A misspelled outcome would never match, so the skip would never apply.
            (
                json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchaged"]}),
                "a trigger counts an outcome the last step never gives, at /triggers/project-opened/outcomes/0",
            ),
        ] {
            let off = load(&[("sample.throttle", &sample(rule.clone()))]);
            assert!(off.flow("sample.throttle").is_none(), "{rule}");
            assert_eq!(off.broken("sample.throttle").unwrap().reason, why, "{rule}");
        }
    }

    #[test]
    fn parameters_a_primitive_does_not_take_are_refused() {
        assert!(params_of::<RecordParams>("repos.record", &json!({"on_gone": "keep"})).is_err());
        assert!(params_of::<RecordParams>(
            "repos.record",
            &json!({"on_gone": "forget", "extra": 1})
        )
        .is_err());
        let refused = check_params(Runs::Workflow, "repos.unknown", &json!({})).unwrap_err();
        assert!(refused.message.contains("no primitive action"));
    }

    /// A `last` step taking `params`, after the steps it reads.
    fn steps_up_to(last: &str, params: Value) -> Value {
        let find = json!({"roots": ["."], "max_depth": 1, "skip": [], "skip_case": "platform",
                          "descend_into_repos": false, "max_entries": 10, "deadline_ms": 100});
        let mut steps: Vec<Value> = primitive(last)
            .unwrap()
            .after
            .iter()
            .map(|action| {
                let params = match *action {
                    "repos.find" => find.clone(),
                    _ => json!({"on_gone": "mark_missing"}),
                };
                json!({"kind": "action", "stage_id": action.replace('.', "-"),
                       "action": action, "params": params})
            })
            .collect();
        steps.push(json!({"kind": "action", "stage_id": "last", "action": last,
                          "params": params}));
        json!(steps)
    }

    #[test]
    fn a_repository_step_before_the_one_it_reads_or_without_it_is_refused() {
        let swapped = |a: usize, b: usize| {
            reason(&discover_with(|f| {
                f["stages"].as_array_mut().unwrap().swap(a, b);
            }))
        };
        let without = |i: usize| {
            reason(&discover_with(|f| {
                f["stages"].as_array_mut().unwrap().remove(i);
            }))
        };
        let record =
            "step record (repos.record) reads a repos.find step, which must come before it";
        let report =
            "step report (repos.report) reads a repos.record step, which must come before it";
        assert_eq!(swapped(0, 1), record);
        assert_eq!(swapped(1, 2), report);
        assert_eq!(without(0), record);
        assert_eq!(without(1), report);
        // A report alone, with neither.
        assert_eq!(
            reason(&discover_with(|f| {
                f["stages"].as_array_mut().unwrap().drain(..2);
            })),
            "step report (repos.report) reads a repos.find step, which must come before it"
        );
    }

    /// A small sample flow, written for these tests: it ends in `last` taking `params`, with a
    /// `project-opened` trigger with `rule`. Returns why it did not load, if it did not.
    fn sample_refused(last: &str, params: Value, rule: Value) -> Option<String> {
        let text = json!({
            "id": "sample.throttle",
            "version": "1.0.0",
            "requires": {"engine": ">=1"},
            "title": "Sample",
            "description": "A sample flow for a test.",
            "triggers": {"project-opened": rule},
            "stages": steps_up_to(last, params),
        })
        .to_string();
        let loaded = load(&[("sample.throttle", &text)]);
        loaded.broken("sample.throttle").map(|b| b.reason.clone())
    }

    #[test]
    fn a_trigger_rule_names_no_outcome_twice_skips_no_negative_time_and_gives_no_null() {
        let skip = |rule: Value| sample_refused("repos.report", json!({}), rule);
        assert_eq!(
            skip(json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchanged"]})),
            None
        );
        assert_eq!(
            skip(json!({"skip_if_completed_within_secs": 600,
                        "outcomes": ["unchanged", "changed", "unchanged"]})),
            Some("it does not match the definition format, at /triggers".into())
        );
        for rule in [
            json!({"skip_if_completed_within_secs": -1, "outcomes": ["unchanged"]}),
            json!({"skip_if_completed_within_secs": null, "outcomes": ["unchanged"]}),
            json!({"skip_if_completed_within_secs": 600, "outcomes": null}),
            json!({"skip_if_completed_within_secs": null, "outcomes": null}),
            json!({"skip_if_completed_within_secs": null}),
            json!({"outcomes": null}),
        ] {
            let why = skip(rule.clone());
            assert!(
                why.as_deref()
                    .is_some_and(|w| w.starts_with("it does not match the definition format")),
                "{rule}: {why:?}"
            );
        }
        // Left out, both are fine: the trigger starts the flow every time.
        assert_eq!(skip(json!({})), None);
    }

    #[test]
    fn the_outcomes_a_trigger_counts_are_those_of_its_last_step() {
        let ending_in_find = |listed: Value| {
            sample_refused(
                "repos.find",
                json!({"roots": ["."], "max_depth": 1, "skip": [], "skip_case": "platform",
                       "descend_into_repos": false, "max_entries": 10, "deadline_ms": 100}),
                json!({"skip_if_completed_within_secs": 600, "outcomes": listed}),
            )
        };
        assert_eq!(ending_in_find(json!(["found"])), None);
        assert_eq!(
            ending_in_find(json!(["changed"])),
            Some(
                "a trigger counts an outcome the last step never gives, at /triggers/project-opened/outcomes/0"
                    .into()
            )
        );
    }

    /// The sample flow as `id`, starting each of `starts` (its `requires.flows`). Made in
    /// place, past the load's checks, so any tree (a cycle too) can be built.
    fn starting(id: &str, starts: &[&str]) -> SharedFlow {
        let mut flow = sample();
        flow.id = id.to_owned();
        let range = FlowRange::try_from("^1.0".to_owned()).unwrap();
        flow.requires.flows = starts.iter().map(|s| ((*s).to_owned(), range)).collect();
        flow
    }

    fn tree(flows: &[(&str, &[&str])], off: &[&str]) -> Loaded {
        Loaded {
            flows: flows.iter().map(|(id, to)| starting(id, to)).collect(),
            turned_off: off.iter().map(|id| (*id).to_owned()).collect(),
            ..Loaded::default()
        }
    }

    #[test]
    fn a_flow_turned_off_in_the_store_is_not_startable_and_is_not_broken() {
        let loaded = tree(&[("s.a", &[]), ("s.b", &[])], &["s.a"]);
        assert!(loaded.startable("s.a").is_none());
        assert!(loaded.broken("s.a").is_none());
        // Its definition stays, for the runs already going.
        assert!(loaded.flow("s.a").is_some());
        assert_eq!(
            loaded.start_refused("s.a"),
            Some(Refusal::TurnedOff("s.a".into()))
        );
        assert!(loaded.startable("s.b").is_some());
        assert_eq!(loaded.start_refused("s.b"), None);
    }

    #[test]
    fn a_flow_turned_off_anywhere_down_requires_flows_refuses_the_start_by_name() {
        let chain: &[(&str, &[&str])] = &[
            ("s.root", &["s.one"]),
            ("s.one", &["s.two"]),
            ("s.two", &["s.three"]),
            ("s.three", &[]),
        ];
        // The deepest a start follows is the last level it may reach.
        assert_eq!(chain.len() - 1, usize::from(tamma_core::MAX_WORKFLOW_DEPTH));
        for off in ["s.one", "s.two", "s.three"] {
            let loaded = tree(chain, &[off]);
            assert_eq!(
                loaded.start_refused("s.root"),
                Some(Refusal::TurnedOff(off.into())),
                "{off}"
            );
            assert!(loaded.startable("s.root").is_none(), "{off}");
            assert_eq!(
                Refusal::TurnedOff(off.into()).text("s.root"),
                "a flow it starts is turned off in the flow store"
            );
        }
        assert_eq!(tree(chain, &[]).start_refused("s.root"), None);
        // A flow its steps start that is not here is its step's to tell.
        let missing = tree(&[("s.root", &["s.gone"])], &[]);
        assert_eq!(missing.start_refused("s.root"), None);
    }

    /// #1116 review, L3: a debug or coding tree nested too deep to start is held as off (fail
    /// closed), named by the flow whose start it refuses.
    #[test]
    fn a_devrun_tree_nested_too_deep_is_held_as_off() {
        use crate::devruns::{coding, debug, flow_off, Kind};
        let (coding_id, debug_id) = (coding::LOCAL_WORKFLOW_ID, debug::LOCAL_WORKFLOW_ID);
        let deep: &[(&str, &[&str])] = &[
            ("s.one", &["s.two"]),
            ("s.two", &["s.three"]),
            ("s.three", &["s.four"]),
            ("s.four", &[]),
        ];
        let with = |root: &str| {
            let mut flows = vec![(root, &["s.one"][..])];
            flows.extend_from_slice(deep);
            tree(&flows, &[])
        };
        let loaded = with(coding_id);
        assert_eq!(loaded.start_refused(coding_id), Some(Refusal::TooDeep));
        assert_eq!(
            flow_off(&loaded, Kind::Coding).map(|o| o.flow_id),
            Some(coding_id.to_owned())
        );
        assert_eq!(flow_off(&loaded, Kind::Debug).map(|o| o.flow_id), None);
        // Debug is in coding's tree: too deep there holds both.
        let loaded = with(debug_id);
        assert_eq!(
            flow_off(&loaded, Kind::Coding).map(|o| o.flow_id),
            Some(debug_id.to_owned())
        );
        assert_eq!(
            flow_off(&loaded, Kind::Debug).map(|o| o.flow_id),
            Some(debug_id.to_owned())
        );
        // Turned off is still named by the flow that is off.
        let off = tree(&[(coding_id, &[])], &[debug_id]);
        assert_eq!(
            flow_off(&off, Kind::Coding).map(|o| o.flow_id),
            Some(debug_id.to_owned())
        );
    }

    /// #1116 re-review: a refused start's wait takes what refused it from the refusal itself,
    /// never from a second look at flows that may have changed since.
    #[test]
    fn a_refusal_carries_its_flow_and_reason_to_the_wait() {
        use crate::devruns::{flow_turned_off, refusal_of, FlowOff, Kind};
        for (kind, flow_id, reason) in [
            (Kind::Coding, "adl.debug", SWITCH_UNREADABLE),
            (Kind::Debug, "adl.debug", TURNED_OFF),
        ] {
            let off = FlowOff {
                flow_id: flow_id.to_owned(),
                reason,
            };
            assert_eq!(
                refusal_of(&flow_turned_off(kind, &off)),
                Some((kind, off)),
                "{reason}"
            );
        }
        assert_eq!(
            refusal_of(&crate::WorkflowError::invalid("another error")),
            None
        );
    }

    #[test]
    fn flows_nested_deeper_than_a_run_may_start_children_refuse_the_start() {
        let too_deep: &[(&str, &[&str])] = &[
            ("s.root", &["s.one"]),
            ("s.one", &["s.two"]),
            ("s.two", &["s.three"]),
            ("s.three", &["s.four"]),
            ("s.four", &[]),
        ];
        let loaded = tree(too_deep, &[]);
        assert_eq!(loaded.start_refused("s.root"), Some(Refusal::TooDeep));
        assert_eq!(Refusal::TooDeep.reason(), TOO_DEEP);
        assert_eq!(
            Refusal::TooDeep.text("s.root"),
            "the flows it starts nest deeper than 3 levels"
        );
        // From lower down the same tree fits.
        assert_eq!(loaded.start_refused("s.one"), None);
    }

    #[test]
    fn the_unavailable_flows_tell_broken_from_turned_off() {
        let mut loaded = tree(
            &[("s.on", &[]), ("s.off", &[]), ("s.parent", &["s.off"])],
            &["s.off", "s.not_here_yet"],
        );
        loaded.broken.push(Broken {
            id: "s.broken".into(),
            version: Some("1.0.0".into()),
            reason: "the definition cannot be read".into(),
        });
        let got: Vec<_> = loaded
            .unavailable()
            .into_iter()
            .map(|u| (u.id, u.version, u.reason, u.text))
            .collect();
        let v = || Some("1.0.0".to_owned());
        assert_eq!(
            got,
            [
                (
                    "s.broken".to_owned(),
                    v(),
                    DISABLED,
                    "the definition cannot be read".to_owned()
                ),
                (
                    "s.not_here_yet".to_owned(),
                    None,
                    TURNED_OFF,
                    TURNED_OFF_TEXT.to_owned()
                ),
                (
                    "s.off".to_owned(),
                    v(),
                    TURNED_OFF,
                    TURNED_OFF_TEXT.to_owned()
                ),
                (
                    "s.parent".to_owned(),
                    v(),
                    TURNED_OFF,
                    "a flow it starts is turned off in the flow store".to_owned()
                ),
            ]
        );
        assert_eq!(loaded.all_startable().len(), 1);
    }
}
