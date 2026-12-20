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
//! Privacy: repository paths and remote addresses stay in local tables (`repos_found` here,
//! the project's repository list on the host). Run outputs and events carry counts, the
//! bounds that applied and repository names only.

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

/// Every shared flow the app ships, as `(id, definition)`.
const SHIPPED: &[(&str, &str)] = &[(
    REPOS_DISCOVER,
    include_str!("../flows/project.repos.discover.json"),
)];

/// What may start a shared flow, and the rule for each trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerRule {
    /// Skip the start when a run of this flow for the project completed this recently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if_completed_within_secs: Option<i64>,
}

/// One shipped shared flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedFlow {
    pub id: String,
    pub version: u32,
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

/// Every primitive a shared flow can call.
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

pub fn primitive(id: &str) -> Option<&'static Primitive> {
    PRIMITIVES.iter().find(|p| p.id == id)
}

/// The shipped shared flows. A definition that does not parse is a build defect: the
/// `every_shipped_flow_is_well_formed` test keeps it from shipping.
pub fn shipped() -> &'static [SharedFlow] {
    static FLOWS: OnceLock<Vec<SharedFlow>> = OnceLock::new();
    FLOWS.get_or_init(|| {
        SHIPPED
            .iter()
            .map(|(id, text)| {
                let flow: SharedFlow = serde_json::from_str(text)
                    .unwrap_or_else(|e| panic!("shipped flow {id} does not parse: {e}"));
                assert_eq!(flow.id, *id, "shipped flow file names another id");
                flow
            })
            .collect()
    })
}

pub fn shared_flow(id: &str) -> Option<&'static SharedFlow> {
    shipped().iter().find(|f| f.id == id)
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

/// The flow and version a step ran in, carried by every event it records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStamp {
    pub flow: String,
    pub flow_version: u32,
    pub workflow_id: String,
    pub trigger: String,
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
    /// The names of the repositories in use.
    pub names: Vec<String>,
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

fn trigger_of(wf: &WorkflowRow) -> String {
    wf.params["input"]["trigger"]
        .as_str()
        .unwrap_or("person-request")
        .to_owned()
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

fn stamp(wf: &WorkflowRow) -> FlowStamp {
    FlowStamp {
        flow: wf.definition_id.clone(),
        flow_version: wf.definition_version,
        workflow_id: wf.workflow_id.clone(),
        trigger: trigger_of(wf),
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
        match action {
            "repos.find" => self.repos_find(wf, params_of(action, params)?),
            "repos.record" => self.repos_record(wf, &params_of::<RecordParams>(action, params)?),
            "repos.report" => {
                params_of::<ReportParams>(action, params)?;
                self.repos_report(wf, stage_id)
            }
            other => Err(WorkflowError::invalid(format!(
                "no primitive action named {other}"
            ))),
        }
    }

    fn repos_find(&self, wf: &WorkflowRow, ask: tamma_git::repos::FindParams) -> Result<Step> {
        let project = wf.params["repo_path"].as_str().map(PathBuf::from);
        let git = match self.cfg.ports.workspace.as_ref() {
            Some(ws) => Some(ws.git().clone()),
            None => tamma_git::Git::system().ok(),
        };
        let (Some(project), Some(git)) = (project, git) else {
            return Ok(done(
                json!({"outcome": "failed", "reason": "no_folder_or_git"}),
            ));
        };
        let found = match tamma_git::repos::find(&git, &project, &ask) {
            Ok(found) => found,
            // The error can name a folder: it is never logged or stored.
            Err(_) => return Ok(done(json!({"outcome": "failed", "reason": "refused"}))),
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
                    "limited": find["limited"],
                    "found": n(&find, "found"),
                    "active": n(&record, "active"),
                    "added": n(&record, "added"),
                    "changed": n(&record, "changed"),
                    "missing": n(&record, "missing"),
                    "forgotten": n(&record, "forgotten"),
                    "excluded": n(&record, "excluded"),
                    "names": record["names"],
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({"outcome": "reported", "result": outcome})))
    }

    /// `flow.shared.run {flow_id, project_id, trigger, wait?}`: starts a shared flow for a
    /// project when the flow declares the trigger and its rule allows it. A run already going
    /// is reused. An unknown or removed project starts nothing.
    pub fn shared_flow_run(&self, raw: Value, principal: &str) -> Result<Value> {
        let flow_id = raw["flow_id"].as_str().unwrap_or_default();
        let flow =
            shared_flow(flow_id).ok_or_else(|| WorkflowError::invalid("unknown shared flow"))?;
        let project_id = raw["project_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            .ok_or_else(|| WorkflowError::invalid("project_id is required"))?;
        let trigger = raw["trigger"].as_str().unwrap_or_default();
        let rule = flow
            .triggers
            .get(trigger)
            .ok_or_else(|| WorkflowError::invalid("this flow does not start on that trigger"))?;
        let skipped = |workflow_id: Option<String>| json!({"flow_id": flow.id, "skipped": true, "workflow_id": workflow_id});
        let latest = |active: bool| {
            self.read(|c| {
                Ok(c.query_row(
                    &format!(
                        "SELECT workflow_id, status, updated_at FROM workflows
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
                        ))
                    },
                )
                .optional()?)
            })
        };
        if let Some((id, _, _)) = latest(true)? {
            return Ok(skipped(Some(id)));
        }
        if let (Some(within), Some((id, status, at))) =
            (rule.skip_if_completed_within_secs, latest(false)?)
        {
            if status == "completed" && self.secs_since(&at) < within {
                return Ok(skipped(Some(id)));
            }
        }
        let Some(folder) = self.hygiene_folder(project_id)? else {
            return Ok(skipped(None));
        };
        let started = self.workflow_start(
            json!({
                "definition_id": flow.id,
                "project_id": project_id,
                "repo_path": folder.to_string_lossy(),
                "input": {"trigger": trigger},
                "wait": raw["wait"].as_bool().unwrap_or(false),
            }),
            principal,
        )?;
        // The run's facts (counts and the bounds that applied; never a path).
        let run = self.workflow_status(json!({"workflow_id": started["workflow_id"]}))?;
        Ok(json!({
            "flow_id": flow.id,
            "skipped": false,
            "workflow_id": started["workflow_id"],
            "status": run["status"],
            "outputs": run["outputs"],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_flow_is_well_formed() {
        assert_eq!(shipped().len(), SHIPPED.len());
        for flow in shipped() {
            assert!(flow.version >= 1, "{}", flow.id);
            assert!(!flow.triggers.is_empty(), "{}", flow.id);
            for stage in &flow.stages {
                let StageDef::Action { action, params, .. } = stage else {
                    panic!("{}: a shared flow's steps are actions", flow.id);
                };
                assert!(primitive(action).is_some(), "{}: unknown {action}", flow.id);
                // Each step's parameters are what its primitive takes.
                match action.as_str() {
                    "repos.find" => {
                        params_of::<tamma_git::repos::FindParams>(action, params).unwrap();
                    }
                    "repos.record" => {
                        params_of::<RecordParams>(action, params).unwrap();
                    }
                    "repos.report" => {
                        params_of::<ReportParams>(action, params).unwrap();
                    }
                    other => panic!("no parameter check for {other}"),
                }
            }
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
        // The defaults sit under the code's floors, so they apply as written.
        assert_eq!(find.clamped(), find);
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
