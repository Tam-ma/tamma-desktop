//! Shared local flows: small, mostly mechanical flows that behave the same on every tier.
//!
//! Each one is a declarative definition shipped with the app (`flows/<id>.json`): its id and
//! version, the triggers that start it (with their rules), and its steps. A step names one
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
use crate::Workflows;

/// The repository discovery flow.
pub const REPOS_DISCOVER: &str = "project.repos.discover";
/// Recorded by `repos.report`.
pub const REPOS_EVENT: &str = "PROJECT.REPOS.DISCOVERED";
/// Recorded by `repos.find`: counts and the bounds that applied.
pub const FOUND_EVENT: &str = "PROJECT.REPOS.FOUND";
/// Recorded when a start asks for a shipped flow whose definition did not load.
pub const DISABLED_EVENT: &str = "WORKFLOW.SHARED_FLOW.DISABLED";

/// Every shared flow the app ships, as `(id, definition)`.
const SHIPPED: &[(&str, &str)] = &[
    (
        REPOS_DISCOVER,
        include_str!("../flows/project.repos.discover.json"),
    ),
    (
        crate::worktree_flow::WORKTREES_PREPARE,
        include_str!("../flows/run.worktrees.prepare.json"),
    ),
];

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

/// What may start a shared flow, and the rule for each trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerRule {
    /// Skip the start when a run of this flow for the project completed this recently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if_completed_within_secs: Option<i64>,
    /// The outcomes of a completed run's last step that make it count for
    /// `skip_if_completed_within_secs`. Without the list, a completed run counts when no step
    /// failed or was limited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Vec<String>>,
}

/// One shipped shared flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedFlow {
    pub id: String,
    pub version: u32,
    #[serde(default)]
    pub runs: Runs,
    pub title: String,
    pub description: String,
    pub triggers: BTreeMap<String, TriggerRule>,
    pub stages: Vec<StageDef>,
}

impl SharedFlow {
    pub fn definition(&self) -> WorkflowDefinition {
        WorkflowDefinition {
            id: self.id.clone(),
            version: self.version,
            title: self.title.clone(),
            description: self.description.clone(),
            stages: self.stages.clone(),
            deliverable_stage: None,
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
}

/// Every primitive a flow that runs as its own run can call, with the gate its step goes
/// through. The worktree primitives are not here: they run inside a checkout step
/// ([`crate::worktree_flow`]), under that step's own gate, never as a step of a run.
pub const PRIMITIVES: &[Primitive] = &[
    Primitive {
        id: "repos.find",
        action_key: "platform-task:project.repos.find",
        mutating: false,
        title: "Look for the project's repositories",
    },
    Primitive {
        id: "repos.record",
        action_key: "effect:project.repos.record",
        mutating: true,
        title: "Record the project's repositories?",
    },
    Primitive {
        id: "repos.report",
        action_key: "platform-task:project.repos.find",
        mutating: false,
        title: "Report the project's repositories",
    },
];

/// The steps of an inline (worktree) flow, in the order they run; it names every one.
const WORKTREE_STEPS: [&str; 3] = ["worktree.status", "worktree.reuse", "worktree.create"];

pub fn primitive(id: &str) -> Option<&'static Primitive> {
    PRIMITIVES.iter().find(|p| p.id == id)
}

/// A definition that did not load, and why. Only that flow is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub id: String,
    /// The version the definition names, when it can be read.
    pub version: Option<u64>,
    pub reason: String,
}

/// The definitions a load produced.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub flows: Vec<SharedFlow>,
    pub broken: Vec<Broken>,
}

impl Loaded {
    pub fn flow(&self, id: &str) -> Option<&SharedFlow> {
        self.flows.iter().find(|f| f.id == id)
    }

    pub fn broken(&self, id: &str) -> Option<&Broken> {
        self.broken.iter().find(|b| b.id == id)
    }

    /// The flow `id`, or why there is none: its definition did not load, or no such flow.
    pub fn get(&self, id: &str) -> std::result::Result<&SharedFlow, String> {
        match (self.flow(id), self.broken(id)) {
            (Some(flow), _) => Ok(flow),
            (None, Some(off)) => Err(off.reason.clone()),
            (None, None) => Err(format!("there is no shared flow {id}")),
        }
    }
}

/// Loads `files` (`(id, definition)`), checking each one; a bad one is set aside with its
/// reason and never stops the others.
pub fn load(files: &[(&str, &str)]) -> Loaded {
    let mut loaded = Loaded::default();
    for (id, text) in files {
        match check(id, text) {
            Ok(flow) => loaded.flows.push(flow),
            Err(reason) => loaded.broken.push(Broken {
                id: (*id).to_owned(),
                version: serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v["version"].as_u64()),
                reason,
            }),
        }
    }
    loaded
}

fn check(id: &str, text: &str) -> std::result::Result<SharedFlow, String> {
    let flow: SharedFlow =
        serde_json::from_str(text).map_err(|e| format!("the definition does not parse: {e}"))?;
    if flow.id != id {
        return Err(format!("the definition names another id, {}", flow.id));
    }
    if flow.version < 1 {
        return Err("the version must be 1 or more".into());
    }
    if flow.triggers.is_empty() {
        return Err("the flow has no trigger".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut named = std::collections::BTreeSet::new();
    let mut last: Option<(usize, &str)> = None;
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
        let at =
            check_params(flow.runs, action, params).map_err(|e| format!("step {stage_id}: {e}"))?;
        if !named.insert(action.as_str()) {
            return Err(format!(
                "step {stage_id}: {action} is already a step of this flow"
            ));
        }
        if let Some((before, previous)) = last {
            if at < before {
                return Err(format!(
                    "step {stage_id}: {action} runs before {previous}, so it must come first"
                ));
            }
        }
        last = Some((at, action));
    }
    if flow.stages.is_empty() {
        return Err("the flow has no step".into());
    }
    if flow.runs == Runs::Inline {
        if let Some(missing) = WORKTREE_STEPS.iter().find(|a| !named.contains(**a)) {
            return Err(format!("the flow has no {missing} step"));
        }
    }
    Ok(flow)
}

/// Whether `params` are what the primitive `action` takes, in a flow that runs as `runs`. A
/// worktree primitive runs only inside a checkout (an inline flow); the others only in a run.
/// Gives the step's place in its flow: a flow's steps run in this order (find, record,
/// report; status, reuse, create).
fn check_params(runs: Runs, action: &str, params: &Value) -> Result<usize> {
    use crate::worktree_flow as wt;
    match (runs, action) {
        (Runs::Workflow, "repos.find") => {
            params_of::<tamma_git::repos::FindParams>(action, params).map(|_| 0)
        }
        (Runs::Workflow, "repos.record") => params_of::<RecordParams>(action, params).map(|_| 1),
        (Runs::Workflow, "repos.report") => params_of::<ReportParams>(action, params).map(|_| 2),
        (Runs::Inline, "worktree.status") => {
            params_of::<wt::StatusParams>(action, params).map(|_| 0)
        }
        (Runs::Inline, "worktree.reuse") => params_of::<wt::ReuseParams>(action, params).map(|_| 1),
        (Runs::Inline, "worktree.create") => {
            params_of::<wt::CreateParams>(action, params).map(|_| 2)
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
}

/// The shared flows as workflow definitions, for the catalog.
/// Only flows that run as their own run are in the catalog; an inline flow is not a run.
pub fn definitions() -> Vec<WorkflowDefinition> {
    shipped()
        .iter()
        .filter(|f| f.runs == Runs::Workflow)
        .map(SharedFlow::definition)
        .collect()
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

/// The flow and version a step ran in, carried by every event it records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStamp {
    pub flow: String,
    pub flow_version: u32,
    pub workflow_id: String,
    /// The trigger `workflow.shared.run` checked against the flow's list.
    pub trigger: Option<String>,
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
/// `rule`: its last step's outcome is one the rule lists or, without a list, no step failed or
/// was limited. Outputs that do not read as steps count only without a list.
fn counts_as_recent(flow: &SharedFlow, rule: &TriggerRule, outputs: &str) -> bool {
    let steps: serde_json::Map<String, Value> = serde_json::from_str(outputs).unwrap_or_default();
    let outcome = |step: &Value| step["outcome"].as_str().map(str::to_owned);
    match &rule.outcomes {
        Some(listed) => flow
            .stages
            .last()
            .and_then(|last| steps.get(last.id()))
            .and_then(outcome)
            .is_some_and(|o| listed.contains(&o)),
        None => !steps
            .values()
            .filter_map(outcome)
            .any(|o| o == "failed" || o == "limited"),
    }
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
        flow: wf.definition_id.clone(),
        flow_version: wf.definition_version,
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
            _ => self.repos_report(wf, stage_id),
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
            payload["projectId"] = json!(wf.project_id);
            payload["workflowId"] = json!(wf.workflow_id);
            payload["flow"] = json!(s.flow);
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
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flow": s.flow,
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
        let flow_id = raw["flow_id"].as_str().unwrap_or_default();
        if let Some(off) = flows.broken(flow_id) {
            // Said once per flow and version while this process runs; every start is refused.
            let first = crate::service::lock(&self.shared_flows_reported_off)
                .insert((off.id.clone(), off.version));
            if first {
                self.tx(|tx| {
                    ev(
                        DISABLED_EVENT,
                        json!({"flow": off.id, "flowVersion": off.version, "reason": off.reason}),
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
        if flow.runs == Runs::Inline {
            return Err(WorkflowError::invalid(
                "this shared flow runs inside a checkout, never by itself",
            ));
        }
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
        let workflow_id = {
            let _one_start = crate::service::lock(&self.shared_flow_starts);
            if let Some((id, ..)) = latest(true)? {
                id
            } else {
                if let (Some(within), Some((id, status, at, outputs))) =
                    (rule.skip_if_completed_within_secs, latest(false)?)
                {
                    if status == "completed"
                        && counts_as_recent(flow, rule, &outputs)
                        && self.secs_since(&at) < within
                    {
                        return reply(&id, Some("recent"));
                    }
                }
                let Some(folder) = self.hygiene_folder(project_id)? else {
                    return Ok(json!({
                        "flow_id": flow.id,
                        "skipped": true,
                        "reason": "no_project",
                        "workflow_id": null,
                    }));
                };
                let started = self.start_shared_flow(
                    json!({
                        "definition_id": flow.id,
                        "project_id": project_id,
                        "repo_path": folder.to_string_lossy(),
                        "input": {"trigger": trigger},
                        // Driven below, outside the lock, so a trigger arriving meanwhile sees it.
                        "wait": false,
                    }),
                    principal,
                )?;
                serde_json::from_value::<String>(started["workflow_id"].clone())?
            }
        };
        // One driver per run: a caller that waits on a run already going waits for its driver.
        if raw["wait"].as_bool().unwrap_or(false) {
            self.drive(&workflow_id)?;
        }
        reply(&workflow_id, None)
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
    fn every_primitive_is_a_shipped_matrix_action() {
        let m = tamma_decide::matrix::shipped_matrix();
        for p in PRIMITIVES {
            assert!(m.canonical_action_id(p.action_key).is_some(), "{}", p.id);
        }
    }

    #[test]
    fn getting_a_flow_says_why_there_is_none() {
        let loaded = load(&[("x.y", "{")]);
        assert!(loaded.get("x.y").unwrap_err().contains("does not parse"));
        assert!(loaded.get("z.w").unwrap_err().contains("no shared flow"));
        assert_eq!(
            load(SHIPPED).get(REPOS_DISCOVER).unwrap().id,
            REPOS_DISCOVER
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

    #[test]
    fn discovery_carries_the_flows_defaults_not_the_codes_caps() {
        let flow = shared_flow(REPOS_DISCOVER).unwrap();
        assert_eq!(flow.version, 1);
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
        // Without a list: any failed or limited step holds it back.
        let plain = TriggerRule {
            outcomes: None,
            ..opened.clone()
        };
        assert!(counts_as_recent(flow, &plain, &run("unchanged")));
        assert!(!counts_as_recent(flow, &plain, &run("limited")));
        let find_failed = json!({"find": {"outcome": "failed"}, "report": {"outcome": "x"}});
        assert!(!counts_as_recent(flow, &plain, &find_failed.to_string()));
        assert!(counts_as_recent(flow, &plain, "not steps"));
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
    fn a_step_repeated_or_out_of_order_is_refused_by_name() {
        let worktrees: Value =
            serde_json::from_str(include_str!("../flows/run.worktrees.prepare.json")).unwrap();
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
        let discover: Value = serde_json::from_str(SHIPPED[0].1).unwrap();
        let cases = [
            (
                REPOS_DISCOVER,
                find_twice,
                "step find_again: repos.find is already a step".to_owned(),
            ),
            (
                REPOS_DISCOVER,
                report_first,
                format!(
                    "step {}: repos.record runs before repos.report",
                    step(&discover, 1)
                ),
            ),
            (
                crate::worktree_flow::WORKTREES_PREPARE,
                create_twice,
                "step create_again: worktree.create is already a step".to_owned(),
            ),
            (
                crate::worktree_flow::WORKTREES_PREPARE,
                create_first,
                format!(
                    "step {}: worktree.reuse runs before worktree.create",
                    step(&worktrees, 1)
                ),
            ),
            (
                crate::worktree_flow::WORKTREES_PREPARE,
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
