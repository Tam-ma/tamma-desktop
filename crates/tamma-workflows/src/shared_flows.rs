//! Shared local flows: small, mostly mechanical flows that behave the same on every tier.
//!
//! Each one is a declarative definition shipped with the app, one file per version
//! (`flows/<id>/<major.minor.patch>.json`): its id and version, the engine it needs, the
//! triggers that start it (with their rules), and its steps. A step names one
//! primitive action and the parameters the flow gives it. Code provides only the primitives
//! ([`PRIMITIVES`]); every primitive enforces its own floors (caps, deadlines, path safety,
//! locks), and a flow can ask for less than a floor, never more. On Lite and Full, Tamma AI and
//! the Lite pack call a shared flow as one step by its id and read its facts back; they never
//! re-implement it. The definitions change only with an app release, and every event a step
//! records carries the flow's id and version.
//!
//! The first shared flow is `project.repos.discover`: find the project's repositories
//! (`repos.find`), record them (`repos.record`), and report what changed (`repos.report`).
//!
//! Loading: each definition is checked when the app loads it (its id, a version of 1 or more,
//! at least one trigger, known primitives, and parameters each primitive takes). One that
//! fails is off by itself, with its reason; the other flows still run. The definition format
//! is `flows/shared-flow.schema.json`.
//!
//! Privacy: repository paths, remote addresses and names (which come from folder names) stay
//! in local tables (`repos_found` here, the project's repository list on the host). Run
//! outputs and events carry counts, the bounds that applied and repository identities only.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::repo_hygiene::LocalOp;
use crate::Workflows;

/// The repository discovery flow.
pub const REPOS_DISCOVER: &str = "project.repos.discover";
/// Recorded by `repos.report`.
pub const REPOS_EVENT: &str = "PROJECT.REPOS.DISCOVERED";
/// Recorded by `repos.find`: counts and the bounds that applied.
pub const FOUND_EVENT: &str = "PROJECT.REPOS.FOUND";
/// Recorded when a start asks for a shipped flow whose definition did not load.
/// About a definition, not a run or a project: a family the store keeps no read model of.
pub const DISABLED_EVENT: &str = "SHARED_FLOW.DEFINITION.DISABLED";

/// Where a run's input keeps the flow version it started with.
pub const PINNED_VERSION: &str = "flow_version";

/// The engine API version: it rises whenever the engine adds or changes an action, a node
/// kind, an event shape or the definition schema. A definition names the lowest it needs
/// (`requires.engine`), and a newer one than this engine is refused.
pub const ENGINE_API_VERSION: u32 = 2;

/// The input field naming the earlier id a start was asked under (see [`StartPath`]).
pub(crate) const STARTED_AS: &str = "started_as";

/// Every shared flow the app ships, as `(id, definition)`: each version is its own file,
/// `flows/<id>/<major.minor.patch>.json`, never changed once shipped.
const SHIPPED: &[(&str, &str)] = &[
    (
        REPOS_DISCOVER,
        include_str!("../flows/project.repos.discover/1.0.0.json"),
    ),
    (
        crate::status_answer::DEFINITION_ID,
        include_str!("../flows/status.report/1.0.0.json"),
    ),
];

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
        let bad = || format!("version must be major.minor.patch, like 1.0.0 (got {text:?})");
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// The lowest engine API version, written `>=N`.
    pub engine: EngineAtLeast,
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
            .ok_or_else(|| format!("requires.engine must be >=N, like >=1 (got {text:?})"))
    }
}

impl From<EngineAtLeast> for String {
    fn from(e: EngineAtLeast) -> String {
        format!(">={}", e.0)
    }
}

/// What may start a shared flow, and the rule for each trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerRule {
    /// Skip the start when a run of this flow for the project completed this recently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if_completed_within_secs: Option<i64>,
    /// The outcomes of a completed run's last step that make it count for
    /// `skip_if_completed_within_secs`. Given exactly when the skip is, never empty, and each
    /// one an outcome the last step's primitive can give: a definition otherwise is refused
    /// when it loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Vec<String>>,
    /// Every start is a run of its own (a status question is answered for itself): never
    /// answered with a run already going, never skipped as recent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub each_start_runs: bool,
}

fn yes() -> bool {
    true
}

/// One shipped shared flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedFlow {
    pub id: String,
    pub version: FlowVersion,
    pub requires: Requires,
    pub title: String,
    pub description: String,
    /// The step whose output is the run's deliverable, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable: Option<String>,
    /// The flow reads the project's folder: without one registered, a start is skipped
    /// (`no_project`). A flow that reads only Tamma's own records says `false`.
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub needs_project_folder: bool,
    pub triggers: BTreeMap<String, TriggerRule>,
    pub stages: Vec<StageDef>,
}

impl SharedFlow {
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

/// A primitive action a shared flow's step can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primitive {
    pub id: &'static str,
    /// The governed action key (a matrix alias).
    pub action_key: &'static str,
    /// Changes something (asks through its action's gate).
    pub mutating: bool,
    /// The question a gate shows.
    pub title: &'static str,
    /// Every `outcome` its step can give (a closed set).
    pub outcomes: &'static [&'static str],
}

/// Every primitive a shared flow can call.
pub const PRIMITIVES: &[Primitive] = &[
    Primitive {
        id: "repos.find",
        action_key: "platform-task:project.repos.find",
        mutating: false,
        title: "Look for the project's repositories",
        outcomes: &["found", "failed"],
    },
    Primitive {
        id: "repos.record",
        action_key: "effect:project.repos.record",
        mutating: true,
        title: "Record the project's repositories?",
        outcomes: &["recorded", "skipped", "failed"],
    },
    Primitive {
        id: "repos.report",
        action_key: "platform-task:project.repos.find",
        mutating: false,
        title: "Report the project's repositories",
        outcomes: &["changed", "unchanged", "limited", "failed"],
    },
    // `status.report`: #894's status-answer steps, each a read (`fs.read`, level 0) as before.
    // `fix_stale` asks for each edit through that edit's own matrix action. Their outputs give
    // no `outcome`, so no trigger can skip on one.
    Primitive {
        id: "status.classify",
        action_key: "fs.read",
        mutating: false,
        title: "Classify the status question",
        outcomes: &[],
    },
    Primitive {
        id: "status.gather",
        action_key: "fs.read",
        mutating: false,
        title: "Gather the live sources",
        outcomes: &[],
    },
    Primitive {
        id: "status.reconcile",
        action_key: "fs.read",
        mutating: false,
        title: "Reconcile the sources",
        outcomes: &[],
    },
    Primitive {
        id: "status.answer",
        action_key: "fs.read",
        mutating: false,
        title: "Answer from the sources",
        outcomes: &[],
    },
    Primitive {
        id: "status.fix_stale",
        action_key: "fs.read",
        mutating: false,
        title: "Fix or flag the stale sources",
        outcomes: &[],
    },
];

pub fn primitive(id: &str) -> Option<&'static Primitive> {
    PRIMITIVES.iter().find(|p| p.id == id)
}

/// A definition that did not load, and why. Only that flow is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub id: String,
    /// The version the definition names, as written, when it can be read.
    pub version: Option<String>,
    pub reason: String,
}

/// The definitions a load produced.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub flows: Vec<SharedFlow>,
    pub broken: Vec<Broken>,
}

impl Loaded {
    /// The flow `id` new runs use: its highest version that loaded.
    pub fn flow(&self, id: &str) -> Option<&SharedFlow> {
        self.flows
            .iter()
            .filter(|f| f.id == id)
            .max_by_key(|f| f.version)
    }

    pub fn broken(&self, id: &str) -> Option<&Broken> {
        self.broken.iter().find(|b| b.id == id)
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
        match check(id, text, engine) {
            Ok(flow) => loaded.flows.push(flow),
            Err(reason) => loaded.broken.push(Broken {
                id: (*id).to_owned(),
                version: serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v["version"].as_str().map(str::to_owned)),
                reason,
            }),
        }
    }
    loaded
}

fn check(id: &str, text: &str, this_engine: u32) -> std::result::Result<SharedFlow, String> {
    let raw: Value =
        serde_json::from_str(text).map_err(|e| format!("the definition does not parse: {e}"))?;
    // The version and the engine it needs come first: a definition for a newer engine may use
    // what this one cannot read, and is refused for that, by name.
    let version = match raw["version"].as_str() {
        Some(v) => FlowVersion::try_from(v.to_owned())?,
        None => {
            return Err(format!(
                "version must be major.minor.patch, like 1.0.0 (got {})",
                raw["version"]
            ))
        }
    };
    if !raw["requires"].is_object() {
        return Err(
            "requires must name the engine the definition needs, like {\"engine\": \">=1\"}".into(),
        );
    }
    let engine = match raw["requires"]["engine"].as_str() {
        Some(e) => EngineAtLeast::try_from(e.to_owned())?,
        None => {
            return Err(format!(
                "requires.engine must be >=N, like >=1 (got {})",
                raw["requires"]["engine"]
            ))
        }
    };
    if engine.0 > this_engine {
        return Err(format!(
            "{id} {version} needs engine >={}; this engine is {this_engine}",
            engine.0
        ));
    }
    let flow: SharedFlow =
        serde_json::from_value(raw).map_err(|e| format!("the definition does not parse: {e}"))?;
    if flow.id != id {
        return Err(format!("the definition names another id, {}", flow.id));
    }
    if flow.triggers.is_empty() {
        return Err("the flow has no trigger".into());
    }
    for (trigger, rule) in &flow.triggers {
        match (rule.skip_if_completed_within_secs, &rule.outcomes) {
            (Some(_), None) => {
                return Err(format!(
                    "trigger {trigger} skips after a recent run but lists no outcomes that count"
                ))
            }
            (None, Some(_)) => {
                return Err(format!(
                    "trigger {trigger} lists outcomes but never skips after a recent run"
                ))
            }
            (_, Some(listed)) if listed.is_empty() => {
                return Err(format!("trigger {trigger} lists no outcomes"))
            }
            _ => {}
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut last_action = None;
    for stage in &flow.stages {
        let StageDef::Action {
            stage_id,
            action,
            params,
        } = stage
        else {
            return Err("a shared flow's steps are actions".into());
        };
        if !ids.insert(stage_id.as_str()) {
            return Err(format!("step {stage_id} is named twice"));
        }
        check_params(action, params).map_err(|e| format!("step {stage_id}: {e}"))?;
        last_action = Some(action.as_str());
    }
    let Some(last) = last_action else {
        return Err("the flow has no step".into());
    };
    // The outcomes a trigger counts are ones its last step's primitive can give.
    let last = primitive(last);
    for (trigger, rule) in &flow.triggers {
        for listed in rule.outcomes.iter().flatten() {
            if !last.is_some_and(|p| p.outcomes.contains(&listed.as_str())) {
                return Err(format!(
                    "trigger {trigger} counts the outcome {listed}, which the last step never gives"
                ));
            }
        }
    }
    if let Some(deliverable) = &flow.deliverable {
        if !ids.contains(deliverable.as_str()) {
            return Err(format!("the deliverable {deliverable} is not a step"));
        }
    }
    // The status report's callers read its answer: that step is what it delivers.
    if flow.id == crate::status_answer::DEFINITION_ID {
        let answer = flow.stages.iter().find_map(|s| match s {
            StageDef::Action {
                stage_id, action, ..
            } if action == "status.answer" => Some(stage_id.as_str()),
            _ => None,
        });
        if answer.is_none() || flow.deliverable.as_deref() != answer {
            return Err("the deliverable must be the status.answer step".into());
        }
    }
    // A primitive that reads another's output comes after it.
    let actions: Vec<&str> = flow
        .stages
        .iter()
        .filter_map(|s| match s {
            StageDef::Action { action, .. } => Some(action.as_str()),
            _ => None,
        })
        .collect();
    for (i, action) in actions.iter().enumerate() {
        for (later, earlier) in MUST_FOLLOW {
            if action == later && !actions[..i].contains(earlier) {
                return Err(format!("{later} must come after {earlier}"));
            }
        }
    }
    Ok(flow)
}

/// `(primitive, the primitive it reads)`: the first must come after the second in a flow.
const MUST_FOLLOW: &[(&str, &str)] = &[
    ("status.gather", "status.classify"),
    ("status.reconcile", "status.gather"),
    ("status.answer", "status.reconcile"),
    ("status.fix_stale", "status.answer"),
];

/// Whether `params` are what the primitive `action` takes.
fn check_params(action: &str, params: &Value) -> Result<()> {
    match action {
        "repos.find" => params_of::<tamma_git::repos::FindParams>(action, params).map(drop),
        "repos.record" => params_of::<RecordParams>(action, params).map(drop),
        "repos.report" => params_of::<ReportParams>(action, params).map(drop),
        "status.gather" => {
            params_of::<crate::status_answer::GatherParams>(action, params).map(drop)
        }
        "status.answer" => {
            params_of::<crate::status_answer::AnswerParams>(action, params).map(drop)
        }
        "status.classify" | "status.reconcile" | "status.fix_stale" => {
            params_of::<crate::status_answer::NoParams>(action, params).map(drop)
        }
        other => Err(WorkflowError::invalid(format!(
            "no primitive action named {other}"
        ))),
    }
}

/// The shipped definitions, checked once.
pub fn loaded() -> &'static Loaded {
    static LOADED: OnceLock<Loaded> = OnceLock::new();
    LOADED.get_or_init(|| load(SHIPPED))
}

/// The shipped flows that loaded.
pub fn shipped() -> &'static [SharedFlow] {
    &loaded().flows
}

pub fn shared_flow(id: &str) -> Option<&'static SharedFlow> {
    loaded().flow(id)
}

/// Whether `id` names a shipped shared flow, loaded or not: only `workflow.shared.run`
/// starts one.
pub fn is_shared_flow(id: &str) -> bool {
    SHIPPED.iter().any(|(shipped, _)| *shipped == id)
        || crate::status_answer::LEGACY_IDS.contains(&id)
}

/// The shared flows as workflow definitions, for the catalog.
pub fn definitions() -> Vec<WorkflowDefinition> {
    shipped().iter().map(SharedFlow::definition).collect()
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
    /// Adds `flowId` and `flowVersion` to an event's payload. A run started before its flow
    /// was a shared flow pinned no version: the field is left out, never null.
    pub(crate) fn add_to(&self, payload: &mut serde_json::Map<String, Value>) {
        payload.insert("flowId".into(), json!(self.flow_id));
        if let Some(version) = &self.flow_version {
            payload.insert("flowVersion".into(), json!(version));
        }
    }
}

/// What the start path a shared flow was reached by applies to the run, as it would to any
/// other start made that way: a `workflow.start` under the status flow's earlier ids keeps its
/// caller's path (a turn's approved start, a start refused while requirements are open, a
/// retried command). [`Workflows::shared_flow_run`] uses the default: none of them.
#[derive(Debug, Clone, Default)]
pub(crate) struct StartPath {
    pub approved_proposal: bool,
    pub unless_open_on: Option<String>,
    pub command_id: Option<String>,
    /// The earlier id the start was asked under; kept only for `status.report` and only when
    /// it is one of that flow's earlier ids.
    pub started_as: Option<String>,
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

pub(crate) fn params_of<T: serde::de::DeserializeOwned>(action: &str, params: &Value) -> Result<T> {
    let params = if params.is_null() { &json!({}) } else { params };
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

    /// Runs one step of a shared flow. The run's steps are those of a definition the load
    /// checked, parameters included; a step naming no primitive (a run whose stored steps were
    /// changed) is refused.
    pub(crate) fn run_shared_action(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        action: &str,
        params: &Value,
    ) -> Result<Step> {
        match action {
            "repos.find" => self.repos_find(wf, params_of(action, params)?),
            "repos.record" => self.repos_record(wf, &params_of::<RecordParams>(action, params)?),
            "status.classify" => {
                self.run_status_answer(wf, stage_id, LocalOp::StatusClassify, &stamp(wf))
            }
            "status.gather" => {
                self.run_status_answer(wf, stage_id, LocalOp::StatusGather, &stamp(wf))
            }
            "status.reconcile" => {
                self.run_status_answer(wf, stage_id, LocalOp::StatusReconcile, &stamp(wf))
            }
            "status.answer" => {
                self.run_status_answer(wf, stage_id, LocalOp::StatusAnswer, &stamp(wf))
            }
            "status.fix_stale" => {
                self.run_status_answer(wf, stage_id, LocalOp::StatusFixStale, &stamp(wf))
            }
            "repos.report" => self.repos_report(wf, stage_id),
            other => Err(WorkflowError::invalid(format!(
                "{other} is not a shared flow primitive"
            ))),
        }
    }

    fn repos_find(&self, wf: &WorkflowRow, ask: tamma_git::repos::FindParams) -> Result<Step> {
        let failed = |reason: &str| Ok(done(json!({"outcome": "failed", "reason": reason})));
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
            "outcome": "found",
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
        if output_of(wf, "repos.find")["outcome"] != "found" {
            return Ok(done(
                json!({"outcome": "skipped", "reason": "nothing_found"}),
            ));
        }
        let registry = crate::service::lock(&self.repo_registry).clone();
        let Some(registry) = registry else {
            return Ok(done(json!({"outcome": "failed", "reason": "no_registry"})));
        };
        let found = self.repos_found(&wf.workflow_id)?;
        let summary = registry.record_found(&wf.project_id, &found, ask.on_gone, &stamp(wf))?;
        let mut out = serde_json::to_value(&summary)?;
        out["outcome"] = json!("recorded");
        Ok(done(out))
    }

    fn repos_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let find = output_of(wf, "repos.find");
        let record = output_of(wf, "repos.record");
        let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
        // Why nothing was recorded: the search's reason when it failed, else the record's.
        let reason = if find["outcome"] == "failed" {
            &find["reason"]
        } else {
            &record["reason"]
        };
        let outcome = if record["outcome"] != "recorded" {
            "failed"
        } else if !find["limited"].is_null() {
            "limited"
        } else if n(&record, "added")
            + n(&record, "changed")
            + n(&record, "missing")
            + n(&record, "forgotten")
            == 0
        {
            "unchanged"
        } else {
            "changed"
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
    /// already going (it may wait on the person) is answered with its status, and a skipped
    /// start says why. Two triggers at once start one run. An unknown or removed project
    /// starts nothing.
    pub fn shared_flow_run(&self, raw: Value, principal: &str) -> Result<Value> {
        self.shared_flow_run_in(loaded(), raw, principal)
    }

    /// [`Self::shared_flow_run`] over the definitions in `flows`.
    pub fn shared_flow_run_in(&self, flows: &Loaded, raw: Value, principal: &str) -> Result<Value> {
        self.shared_flow_run_by(flows, raw, principal, &StartPath::default())
    }

    /// [`Self::shared_flow_run_in`] reached by `path`.
    pub(crate) fn shared_flow_run_by(
        &self,
        flows: &Loaded,
        raw: Value,
        principal: &str,
        path: &StartPath,
    ) -> Result<Value> {
        let flow_id = raw["flow_id"].as_str().unwrap_or_default();
        if let Some(off) = flows.broken(flow_id) {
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
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "WORKFLOW.SHARED_FLOW.DISABLED",
                format!("The shared flow {} is off: {}", off.id, off.reason),
            ));
        }
        let flow = flows
            .flow(flow_id)
            .ok_or_else(|| WorkflowError::invalid("unknown shared flow"))?;
        let project_id = raw["project_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            .ok_or_else(|| WorkflowError::invalid("project_id is required"))?;
        let trigger = raw["trigger"].as_str().unwrap_or_default();
        let rule = flow
            .triggers
            .get(trigger)
            .ok_or_else(|| WorkflowError::invalid("this flow does not start on that trigger"))?;
        let latest = |active: bool| {
            self.read(|c| {
                Ok(c.query_row(
                    &format!(
                        "SELECT workflow_id, status, updated_at, outputs FROM workflows
                         WHERE definition_id = ?1 AND project_id = ?2 AND dry_run = 0 {}
                         ORDER BY created_at DESC, rowid DESC LIMIT 1",
                        if active {
                            "AND status IN ('running', 'waiting', 'escalated')"
                        } else {
                            ""
                        }
                    ),
                    params![flow.id, project_id],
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
            let run = self.workflow_status(json!({"workflow_id": workflow_id}))?;
            Ok(json!({
                "flow_id": flow.id,
                "skipped": skipped.is_some(),
                "reason": skipped,
                "workflow_id": workflow_id,
                "status": run["status"],
                // The run's facts (counts and the bounds that applied; never a path).
                "outputs": run["outputs"],
            }))
        };
        // What the caller asks the flow (a status question); the trigger is always the one
        // checked above.
        let mut input = match &raw["input"] {
            Value::Object(fields) if rule.each_start_runs => fields.clone(),
            _ => serde_json::Map::new(),
        };
        input.insert("trigger".into(), json!(trigger));
        input.insert(PINNED_VERSION.into(), json!(flow.version.to_string()));
        // Only the start path says which earlier id a start came under: never the caller's input.
        input.remove(STARTED_AS);
        if let Some(alias) = path
            .started_as
            .as_deref()
            .filter(|alias| crate::status_answer::is_earlier_id(&flow.id, alias))
        {
            input.insert(STARTED_AS.into(), json!(alias));
        }
        let mut replayed = None;
        let workflow_id = {
            let _one_start = crate::service::lock(&self.shared_flow_starts);
            let going = if rule.each_start_runs {
                None
            } else {
                latest(true)?
            };
            if let Some((id, ..)) = going {
                id
            } else {
                if let (false, Some(within), Some((id, status, at, outputs))) = (
                    rule.each_start_runs,
                    rule.skip_if_completed_within_secs,
                    latest(false)?,
                ) {
                    if status == "completed"
                        && counts_as_recent(flow, rule, &outputs)
                        && self.secs_since(&at) < within
                    {
                        return reply(&id, Some("recent"));
                    }
                }
                let folder = self.hygiene_folder(project_id)?;
                if folder.is_none() && flow.needs_project_folder {
                    return Ok(json!({
                        "flow_id": flow.id,
                        "skipped": true,
                        "reason": "no_project",
                        "workflow_id": null,
                    }));
                }
                let mut start = json!({
                    "definition_id": flow.id,
                    "project_id": project_id,
                    // The run pins the version it starts with (set above).
                    "input": input,
                    // Driven below, outside the lock, so a trigger arriving meanwhile sees it.
                    "wait": false,
                });
                if let Some(folder) = folder {
                    start["repo_path"] = json!(folder.to_string_lossy());
                }
                // A start that is its own run may name its issue (a chat message's).
                if let Some(issue) = raw["issue_id"].as_str().filter(|_| rule.each_start_runs) {
                    start["issue_id"] = json!(issue);
                }
                if let Some(command_id) = &path.command_id {
                    start["command_id"] = json!(command_id);
                }
                let started = self.start_shared_flow(start, principal, flow.definition(), path)?;
                replayed = started["replayed"].as_bool();
                serde_json::from_value::<String>(started["workflow_id"].clone())?
            }
        };
        // One driver per run: a caller that waits on a run already going waits for its driver.
        if raw["wait"].as_bool().unwrap_or(false) {
            self.drive(&workflow_id)?;
        }
        let mut answer = reply(&workflow_id, None)?;
        // A retried command (only a start path carries one) says it was answered from before.
        if path.command_id.is_some() {
            answer["replayed"] = json!(replayed.unwrap_or(false));
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_flow_loads() {
        let loaded = load(SHIPPED);
        assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
        assert_eq!(loaded.flows.len(), SHIPPED.len());
        assert!(SHIPPED.iter().all(|(id, _)| is_shared_flow(id)));
        assert!(!is_shared_flow("work"));
    }

    fn discover_with(edit: impl FnOnce(&mut Value)) -> String {
        let mut flow: Value = serde_json::from_str(SHIPPED[0].1).unwrap();
        edit(&mut flow);
        flow.to_string()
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
            ("bad-version", bad_version.as_str(), "version"),
            ("unknown-action", unknown_action.as_str(), "repos.erase"),
            ("bad-param", bad_param.as_str(), "repos.find"),
            ("extra-param", extra_param.as_str(), "repos.report"),
            ("no-trigger", no_trigger.as_str(), "trigger"),
            ("twice", twice.as_str(), "twice"),
            ("other-id", other_id.as_str(), "another id"),
            ("bad-json", "{\"id\": ", "does not parse"),
        ];
        for (id, text, why) in cases {
            // Each one under its own id, beside the good shipped flow.
            let text = text.replace(REPOS_DISCOVER, id);
            let loaded = load(&[(id, &text), SHIPPED[0]]);
            assert!(loaded.flow(REPOS_DISCOVER).is_some(), "{id}");
            assert!(loaded.flow(id).is_none(), "{id}");
            let off = loaded.broken(id).unwrap();
            assert!(off.reason.contains(why), "{id}: {}", off.reason);
        }
    }

    fn reason(text: &str) -> String {
        let loaded = load(&[(REPOS_DISCOVER, text)]);
        assert!(loaded.flow(REPOS_DISCOVER).is_none(), "{text}");
        loaded.broken(REPOS_DISCOVER).unwrap().reason.clone()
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
            json!("99999999999.0.0"),
            json!(null),
        ];
        for version in bad {
            let why = reason(&discover_with(|f| f["version"] = version.clone()));
            assert!(
                why.contains("version must be major.minor.patch"),
                "{version}: {why}"
            );
        }
        for good in ["0.1.0", "1.0.0", "10.20.30"] {
            let text = discover_with(|f| f["version"] = json!(good));
            let loaded = load(&[(REPOS_DISCOVER, &text)]);
            assert_eq!(
                loaded.flow(REPOS_DISCOVER).unwrap().version.to_string(),
                good
            );
        }
    }

    #[test]
    fn a_definition_names_the_engine_it_needs_and_a_newer_one_is_refused() {
        assert_eq!(ENGINE_API_VERSION, 2);
        let missing = reason(&discover_with(|f| {
            f.as_object_mut().unwrap().remove("requires");
        }));
        assert!(
            missing.contains("requires must name the engine"),
            "{missing}"
        );
        let not_a_table = reason(&discover_with(|f| f["requires"] = json!(">=1")));
        assert!(
            not_a_table.contains("requires must name the engine"),
            "{not_a_table}"
        );
        let malformed = [
            json!(null),
            json!(1),
            json!("1"),
            json!(">1"),
            json!(">= 1"),
            json!(">=0"),
            json!(">=01"),
            json!(">=1.0"),
            json!(">=99999999999"),
        ];
        for engine in malformed {
            let why = reason(&discover_with(|f| f["requires"]["engine"] = engine.clone()));
            assert!(
                why.contains("requires.engine must be >=N"),
                "{engine}: {why}"
            );
        }
        let newer = reason(&discover_with(|f| f["requires"]["engine"] = json!(">=3")));
        assert_eq!(
            newer,
            "project.repos.discover 1.0.0 needs engine >=3; this engine is 2"
        );
        // Said for that reason even when it uses what this engine cannot read.
        let unknown = reason(&discover_with(|f| {
            f["requires"]["engine"] = json!(">=4");
            f["stages"][0]["kind"] = json!("a-kind-from-later");
            f["since"] = json!("later");
        }));
        assert_eq!(
            unknown,
            "project.repos.discover 1.0.0 needs engine >=4; this engine is 2"
        );
    }

    #[test]
    fn new_runs_use_the_highest_version_that_loaded() {
        let version = |v: &str| discover_with(|f| f["version"] = json!(v));
        let (a, b, c) = (version("1.2.0"), version("1.10.0"), version("1.9.3"));
        let loaded = load(&[
            (REPOS_DISCOVER, &a),
            (REPOS_DISCOVER, &b),
            (REPOS_DISCOVER, &c),
        ]);
        assert!(loaded.broken.is_empty());
        assert_eq!(
            loaded.flow(REPOS_DISCOVER).unwrap().version.to_string(),
            "1.10.0"
        );
    }

    #[test]
    fn discovery_carries_the_flows_defaults_not_the_codes_caps() {
        let flow = shared_flow(REPOS_DISCOVER).unwrap();
        assert_eq!(flow.version.to_string(), "1.0.0");
        let StageDef::Action { params, .. } = &flow.stages[0] else {
            unreachable!()
        };
        let find: tamma_git::repos::FindParams = params_of("repos.find", params).unwrap();
        assert_eq!(find.max_depth, 3);
        assert_eq!(find.roots, ["."]);
        assert!(find.skip.iter().any(|s| s == "node_modules"));
        assert!(!find.descend_into_repos);
        assert_eq!(find.skip_case, tamma_git::repos::SkipCase::Platform);
        // The defaults sit under the code's floors, so they apply as written.
        assert_eq!(find.clamped_to(tamma_git::repos::FLOORS), find);
        assert_eq!(
            flow.triggers["project-opened"].skip_if_completed_within_secs,
            Some(600)
        );
        assert!(flow.triggers.contains_key("project-added"));
    }

    #[test]
    fn a_shared_flow_is_in_the_catalog_and_runs_without_accounts() {
        let def = crate::engine::definition(REPOS_DISCOVER).unwrap();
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
        let flow = shared_flow(REPOS_DISCOVER).unwrap();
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
        };
        assert!(step.mutating());
        assert_eq!(step.action_key(), "shared-flow:repos.unknown");
        assert!(crate::governance::shipped_catalog()
            .descriptors
            .iter()
            .all(|d| d.key != step.action_key()));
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
                "stages": [{"kind": "action", "stage_id": "report", "action": "repos.report"}],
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
            "trigger project-opened skips after a recent run but lists no outcomes that count"
        );
        let listed = load(&[(
            "sample.throttle",
            &sample(json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchanged"]})),
        )]);
        assert!(listed.flow("sample.throttle").is_some());
        for (rule, why) in [
            (
                json!({"outcomes": ["unchanged"]}),
                "trigger project-opened lists outcomes but never skips after a recent run",
            ),
            (
                json!({"skip_if_completed_within_secs": 600, "outcomes": []}),
                "trigger project-opened lists no outcomes",
            ),
            // A misspelled outcome would never match, so the skip would never apply.
            (
                json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchaged"]}),
                "trigger project-opened counts the outcome unchaged, which the last step never gives",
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
        assert!(params_of::<ReportParams>("repos.report", &Value::Null).is_ok());
    }
}
