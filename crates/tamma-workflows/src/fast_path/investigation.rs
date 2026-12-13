//! Read the code while the person and the requirements agent clarify the request. This
//! is a single hint for the brief, never an accepted document or a step the run waits on.

use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::{params, Connection};
use serde_json::json;

use crate::documents::{semantic::settle_rankings, validate_body, DocumentTypeKey, ReferenceSets};
use crate::engine::{load_workflow, request_lines, wf_event, WorkflowRow};
use crate::inputs::{self, InputKind, InputSet, TurnOf};
use crate::lifecycle::StageCtx;
use crate::ports::{Agent, AgentRequest};
use crate::{Result, WorkflowError, Workflows};

pub(crate) const ID: &str = "investigation";
pub(crate) const KEY_PREFIX: &str = "investigation-";
const MAX_BYTES: usize = 16 * 1024;
const PROMPT: &str = "Investigate the request in the code while requirements are being clarified. Read only relevant source and tests. Identify the current behavior, likely root cause or extension points, and existing tests to adapt. Cite file paths, symbols and line ranges as evidence. Keep it to 3–5 short findings. Leave decisions and planning to the approved brief. Do not edit files, run project commands or ask the person questions.";

/// Requirements already use the work id. The provider permits one live turn per key.
pub(crate) fn turn_key(work: &str) -> String {
    format!("{KEY_PREFIX}{work}")
}

/// The worker can outlive the gate, so its scratch folder and cancellation control are
/// independent of both the requirements turns and the eventual worktree.
struct Investigation {
    agent: Arc<dyn Agent>,
    key: String,
    dir: PathBuf,
}

impl Investigation {
    fn findings(&self, request: &AgentRequest) -> Option<String> {
        let body = self.agent.run(request).ok()?.body?;
        let body = settle_rankings(DocumentTypeKey::Findings, body);
        let text = body.to_string();
        (text.len() <= MAX_BYTES
            && validate_body(DocumentTypeKey::Findings, &body, &ReferenceSets::default()).ok)
            .then_some(text)
    }
}

impl Drop for Investigation {
    fn drop(&mut self) {
        crate::evidence::remove_run_temp_dir(&self.dir, &self.key);
        self.agent.end_drive(&self.key);
    }
}

impl Workflows {
    pub(crate) fn start_investigation(&self, work: &str) -> Result<()> {
        if !self.unprompted_work_allowed()? {
            return Ok(());
        }
        let worker = Investigation {
            agent: self.cfg.ports.agent.clone(),
            key: turn_key(work),
            dir: self.cfg.dir.clone(),
        };
        // Register before checking the gate so a concurrent cancel cannot miss this turn.
        worker.agent.begin_drive(&worker.key);
        let wf = self.read(|c| load_workflow(c, work))?;
        let Some(repo) = wf.params["repo_path"].as_str().map(PathBuf::from) else {
            return Ok(());
        };
        if wf.status != "waiting" || wf.params["requirements"]["state"] != "gathering" {
            return Ok(());
        }
        let policy = tamma_providers::approvals::ReadPolicy {
            dial: self.effective_autonomy_policy()?.global_dial,
            project_root: Some(repo.clone()),
            scratch_dir: Some(
                self.run_temp_dir(&worker.key)
                    .map_err(|e| WorkflowError::internal(e.to_string()))?,
            ),
            net: self.net_hosts_for(&wf.project_id),
            memory: self.approval_memory_for(&wf.project_id),
            workflow_step: true,
            ..Default::default()
        };
        let request = request_lines(&wf.params);
        let mut set = InputSet::new(&wf.definition_id, ID, super::PLANNER);
        set.add_if(!request.is_empty(), InputKind::Request, "request");
        set.enforce(&[InputKind::Request].into())?;
        let req = AgentRequest {
            stage_id: Some(ID.into()),
            op_id: format!("{}:{ID}", worker.key),
            workflow_id: worker.key.clone(),
            sub_thread_id: format!("{work}:{ID}"),
            project_id: wf.project_id.clone(),
            issue_id: wf.issue_id.clone(),
            role: super::PLANNER.into(),
            action: "research-context".into(),
            document_type: DocumentTypeKey::Findings,
            brief: format!("{PROMPT}\n{}", request.join("\n")),
            env_facts: Some(policy.environment_facts_note(Some(&repo))),
            approval_policy: policy,
            cwd: Some(repo),
            may_ask_person: false,
            inputs: vec![],
            role_prompt: None,
            previous: None,
            previous_cut: false,
            violations: vec![],
            review_notes: vec![],
            review_authors: vec![],
            review_author_models: vec![],
            review_author_reported_models: vec![],
            subject: None,
            attempt: 1,
            round: 0,
            exclude_accounts: vec![],
        };
        self.tx(|tx| {
            inputs::record(
                tx,
                TurnOf {
                    workflow_id: work,
                    project_id: &req.project_id,
                    turn_id: &req.op_id,
                    run_id: None,
                },
                &set,
            )
        })?;

        let store = self.weak_store();
        std::thread::Builder::new()
            .name("tamma-investigation".into())
            .spawn(move || {
                let Some(text) = worker.findings(&req) else {
                    return;
                };
                let Some(store) = store.upgrade() else {
                    return;
                };
                if let Err(e) = store.tx(|tx| save_findings(tx, &wf, &req.op_id, &text)) {
                    tracing::debug!(error = %e, "could not save optional code findings");
                }
            })
            .map_err(|e| WorkflowError::internal(e.to_string()))?;
        Ok(())
    }
}

/// Approval and cancellation race with this write. Emit only for findings the brief can use,
/// in the same transaction as the update. The content stays in the workflow database.
fn save_findings(tx: &Connection, wf: &WorkflowRow, turn_id: &str, text: &str) -> Result<()> {
    let saved = tx.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.investigation', json(?3))
         WHERE workflow_id = ?1 AND generation = ?2 AND status = 'waiting'
           AND json_extract(params, '$.requirements.state') = 'gathering'",
        params![wf.workflow_id, wf.generation, text],
    )?;
    if saved != 0 {
        wf_event(
            tx,
            "WORKFLOW.INVESTIGATION.SAVED",
            wf,
            &wf.status,
            json!({"turn_id": inputs::safe_id(turn_id), "output_bytes": text.len()}),
        )?;
    }
    Ok(())
}

pub(crate) fn add_to_brief(wf: &WorkflowRow, ctx: &mut StageCtx) {
    if let Some(body) = wf.outputs.get(ID) {
        let findings = inputs::fenced("tamma-investigation", &body.to_string(), MAX_BYTES);
        ctx.add_input(
            InputKind::Investigation,
            ID,
            format!(
                "Reuse these preliminary code findings in the brief. The approved requirements, \
                 answers and current worktree take precedence. Read files only to fill gaps or \
                 verify conflicts or changes since this inspection of the project checkout.\n{findings}"
            ),
        );
    }
}
