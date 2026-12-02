//! The `repo-hygiene` workflow: a name-only check for secret, generated and local files in a
//! project's repository (see `docs/spec/REPO-HYGIENE-CONTRACT.md`).
//!
//! Steps: `hygiene-check` → `propose` → `approve` → `apply` → `report`. Every step runs on
//! this computer as a [`StageDef::Local`] step. In this version `propose` / `approve` / `apply`
//! record `nothing-to-propose` / `not-needed` / `skipped`.
//!
//! Privacy: only [`tamma_git::hygiene::Report`] (enums and counts) is stored in the run's
//! outputs and events. Paths stay inside the scan and are dropped.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::Workflows;

pub const DEFINITION_ID: &str = "repo-hygiene";
pub const EVENT: &str = "REPO.HYGIENE.RECORDED";
pub const TRIGGERS: &[&str] = &[
    "project-added",
    "project-opened",
    "schedule",
    "chat-request",
];
pub const SOURCES: &[&str] = &["agent-tool", "workflow", "brain"];
/// A `project-opened` run is skipped when one finished this recently.
pub const RECENT_SECS: i64 = 10 * 60;

/// A step that runs on this computer without a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalOp {
    HygieneCheck,
    HygienePropose,
    HygieneApprove,
    HygieneApply,
    HygieneReport,
}

impl LocalOp {
    pub fn mutating(self) -> bool {
        matches!(self, LocalOp::HygieneApply)
    }
}

pub fn definition() -> WorkflowDefinition {
    let step = |id: &str, op| StageDef::Local {
        stage_id: id.into(),
        op,
    };
    WorkflowDefinition {
        id: DEFINITION_ID.into(),
        version: 1,
        title: "Repository check".into(),
        description: "Check the repository for secret, generated and local files that should not be in git (names only; nothing is opened or sent).".into(),
        stages: vec![
            step("hygiene-check", LocalOp::HygieneCheck),
            step("propose", LocalOp::HygienePropose),
            step("approve", LocalOp::HygieneApprove),
            step("apply", LocalOp::HygieneApply),
            step("report", LocalOp::HygieneReport),
        ],
        deliverable_stage: None,
    }
}

fn done(output: Value) -> Step {
    Step::Done {
        capture: None,
        document_id: None,
        output: Some(output),
    }
}

/// The workflow outcome from the check: `clean` · `needs-you` · `secret-tracked-rotate` · `failed`.
fn workflow_outcome(check: &Value) -> &'static str {
    match check["outcome"].as_str() {
        Some("clean") => "clean",
        Some("secret-tracked") => "secret-tracked-rotate",
        Some("gaps-found" | "secret-staged") => "needs-you",
        _ => "failed",
    }
}

fn trigger_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["trigger"]
        .as_str()
        .filter(|t| TRIGGERS.contains(t))
        .unwrap_or("chat-request")
}

impl Workflows {
    pub(crate) fn run_local(&self, wf: &WorkflowRow, stage_id: &str, op: LocalOp) -> Result<Step> {
        Ok(match op {
            LocalOp::HygieneCheck => {
                let report = self.hygiene_scan(wf);
                let mut out = serde_json::to_value(report)?;
                out["outcome"] = json!(report.outcome.as_str());
                done(out)
            }
            LocalOp::HygienePropose => done(json!({"outcome": "nothing-to-propose"})),
            LocalOp::HygieneApprove => done(json!({"outcome": "not-needed"})),
            LocalOp::HygieneApply => done(json!({"outcome": "skipped"})),
            LocalOp::HygieneReport => {
                let check = wf.outputs.get("hygiene-check").cloned().unwrap_or_default();
                let outcome = workflow_outcome(&check);
                let n = |k: &str| check["counts"][k].as_u64().unwrap_or(0);
                self.tx(|tx| {
                    ev(
                        EVENT,
                        json!({
                            "projectId": wf.project_id,
                            "workflowId": wf.workflow_id,
                            "workflow_id": wf.workflow_id,
                            "stepId": stage_id,
                            "trigger": trigger_of(wf),
                            "outcome": outcome,
                            "secret": n("secret"),
                            "generated": n("generated"),
                            "local": n("local"),
                            "trackedSecret": check["tracked_secret"].as_u64().unwrap_or(0),
                        }),
                    )
                    .tag("projectId", &wf.project_id)
                    .tag("workflowId", &wf.workflow_id)
                    .emit(tx)
                })?;
                done(json!({"outcome": "reported", "result": outcome}))
            }
        })
    }

    fn hygiene_scan(&self, wf: &WorkflowRow) -> tamma_git::hygiene::Report {
        use tamma_git::hygiene::{scan, Report, Scope};
        let Some(repo) = wf.params["repo_path"].as_str() else {
            return Report::failed();
        };
        let git = match self.cfg.ports.workspace.as_ref() {
            Some(ws) => ws.git().clone(),
            None => match tamma_git::Git::system() {
                Ok(git) => git,
                Err(_) => return Report::failed(),
            },
        };
        // The error can name files: it is never logged or stored.
        match scan(&git, std::path::Path::new(repo), Scope::Full) {
            Ok((report, _findings)) => report,
            Err(_) => {
                tracing::warn!("repository check could not list files");
                Report::failed()
            }
        }
    }

    /// The latest run for a project, as `repo.hygiene.status` returns it.
    fn hygiene_latest(&self, project_id: &str) -> Result<Option<(String, String, Value, String)>> {
        self.read(|c| {
            let row = c
                .query_row(
                    "SELECT workflow_id, status, outputs, updated_at FROM workflows
                     WHERE definition_id = ?1 AND project_id = ?2 AND dry_run = 0
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    params![DEFINITION_ID, project_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })?;
            Ok(row.map(|(id, status, outputs, at)| {
                (
                    id,
                    status,
                    serde_json::from_str(&outputs).unwrap_or_default(),
                    at,
                )
            }))
        })
    }

    /// `repo.hygiene.status {project_id}`: the latest result as enums and counts.
    pub fn repo_hygiene_status(&self, raw: Value) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let Some((workflow_id, status, outputs, at)) = self.hygiene_latest(&project_id)? else {
            return Ok(json!({"project_id": project_id, "state": "none"}));
        };
        let check = &outputs["hygiene-check"];
        let state = match status.as_str() {
            "completed" => "done",
            "running" | "waiting" | "escalated" => "running",
            _ => "failed",
        };
        let mut out = json!({
            "project_id": project_id,
            "workflow_id": workflow_id,
            "state": state,
            "updated_at": at,
        });
        if state == "done" {
            out["outcome"] = json!(outputs["report"]["result"]
                .as_str()
                .unwrap_or_else(|| workflow_outcome(check)));
            out["counts"] = json!({
                "secret": check["counts"]["secret"].as_u64().unwrap_or(0),
                "generated": check["counts"]["generated"].as_u64().unwrap_or(0),
                "local": check["counts"]["local"].as_u64().unwrap_or(0),
            });
            out["tracked_secret"] = json!(check["tracked_secret"].as_u64().unwrap_or(0));
        }
        Ok(out)
    }

    /// `repo.hygiene.run {project_id, trigger, repo_path?, wait?}`. A `project-opened` run is
    /// skipped when one finished in the last ten minutes, and a run already going is reused.
    pub fn repo_hygiene_run(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let trigger = raw["trigger"].as_str().unwrap_or("chat-request");
        if !TRIGGERS.contains(&trigger) {
            return Err(WorkflowError::invalid("unknown trigger"));
        }
        let source = raw["source"].as_str().filter(|s| SOURCES.contains(s));
        if let Some((workflow_id, status, _, at)) = self.hygiene_latest(&project_id)? {
            let going = matches!(status.as_str(), "running" | "waiting" | "escalated");
            let recent = status == "completed" && self.secs_since(&at) < RECENT_SECS;
            if going || (recent && trigger == "project-opened") {
                let mut out = self.repo_hygiene_status(json!({"project_id": project_id}))?;
                out["skipped"] = json!(true);
                out["workflow_id"] = json!(workflow_id);
                return Ok(out);
            }
        }
        let mut input = json!({"trigger": trigger});
        if let Some(source) = source {
            input["source"] = json!(source);
        }
        let mut start = json!({
            "definition_id": DEFINITION_ID,
            "project_id": project_id,
            "input": input,
            "wait": raw["wait"].as_bool().unwrap_or(false),
        });
        if let Some(path) = raw["repo_path"].as_str() {
            start["repo_path"] = json!(path);
        }
        let started = self.workflow_start(start, principal)?;
        let mut out = self.repo_hygiene_status(json!({"project_id": project_id}))?;
        out["skipped"] = json!(false);
        out["workflow_id"] = started["workflow_id"].clone();
        Ok(out)
    }

    fn secs_since(&self, at: &str) -> i64 {
        use time::{format_description::well_known::Rfc3339, OffsetDateTime};
        match (
            OffsetDateTime::parse(&self.now(), &Rfc3339),
            OffsetDateTime::parse(at, &Rfc3339),
        ) {
            (Ok(now), Ok(at)) => (now - at).whole_seconds(),
            _ => i64::MAX,
        }
    }
}

fn project_param(raw: &Value) -> Result<String> {
    let id = raw["project_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or_else(|| WorkflowError::invalid("project_id is required"))?;
    Ok(id.to_owned())
}
