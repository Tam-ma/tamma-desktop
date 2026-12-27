//! Read the code while the person and the requirements agent clarify the request. This
//! is a single hint for the brief, never an accepted document or a step the run waits on.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use rusqlite::{params, Connection};
use serde_json::json;

use crate::documents::{semantic::settle_rankings, validate_body, DocumentTypeKey, ReferenceSets};
use crate::engine::{existing_checkout, load_workflow, request_lines, wf_event, WorkflowRow};
use crate::inputs::{self, InputKind, InputSet, TurnOf};
use crate::lifecycle::StageCtx;
use crate::ports::{Agent, AgentRequest};
use crate::service::WorkflowStore;
use crate::{Result, WorkflowError, Workflows};

pub(crate) const ID: &str = "investigation";
pub(crate) const KEY_PREFIX: &str = "investigation-";
const MAX_BYTES: usize = 16 * 1024;
const PROMPT: &str = "Investigate the request in the code while requirements are being clarified. Read only relevant source and tests. Identify the current behavior, likely root cause or extension points, and existing tests to adapt. Cite file paths, symbols and line ranges as evidence. Keep it to 3–5 short findings. Your shell has no network access; if an external source (such as a pull request, issue tracker, or web page) cannot be reached, state that plainly instead of omitting it or guessing. Leave decisions and planning to the approved brief. Do not edit files, run project commands or ask the person questions.";

/// Requirements already use the work id. The provider permits one live turn per key.
pub(crate) fn turn_key(work: &str) -> String {
    format!("{KEY_PREFIX}{work}")
}

/// A commit alone cannot describe a folder with local changes. Never run Git status
/// with a project-supplied filter, or use findings when either check was inconclusive.
fn clean_head(ws: &tamma_git::Workspace, repo: &Path) -> Option<String> {
    if tamma_providers::project_checks::has_unsafe_git_filters(repo) || ws.is_dirty(repo).ok()? {
        return None;
    }
    ws.git().head(repo).ok()?
}

/// The worker can outlive the gate, so its scratch folder and cancellation control are
/// independent of both the requirements turns and the eventual worktree.
struct Investigation {
    agent: Arc<dyn Agent>,
    store: Weak<WorkflowStore>,
    workspace: Arc<tamma_git::Workspace>,
    repo: PathBuf,
    key: String,
    dir: PathBuf,
}

impl Investigation {
    fn run(&self, wf: &WorkflowRow, req: &AgentRequest, set: &InputSet) -> Result<()> {
        // Keep Git work off the requirements path. The person can change branches or edit
        // files during the turn, so check both before and after the provider reads them.
        let Some(oid) = clean_head(&self.workspace, &self.repo) else {
            return Ok(());
        };
        let Some(store) = self.store.upgrade() else {
            return Ok(());
        };
        let mut req = req.clone();
        let live_turn_id = req
            .live_turn_id
            .get_or_insert_with(|| uuid::Uuid::now_v7().to_string())
            .clone();
        let open = store.tx(|tx| {
            let current = load_workflow(tx, &wf.workflow_id)?;
            // Approval can finish during the Git check and leave work waiting at a later gate.
            if current.status != "waiting" || current.params["requirements"]["state"] != "gathering"
            {
                return Ok(false);
            }
            inputs::record(
                tx,
                TurnOf {
                    workflow_id: &wf.workflow_id,
                    project_id: &req.project_id,
                    turn_id: &req.op_id,
                    run_id: None,
                    live_turn_id: Some(&live_turn_id),
                },
                set,
            )?;
            Ok(true)
        })?;
        drop(store);
        if !open {
            return Ok(());
        }
        let Some(text) = self.findings(&req) else {
            return Ok(());
        };
        if clean_head(&self.workspace, &self.repo).as_deref() != Some(&oid) {
            return Ok(());
        }
        if let Some(store) = self.store.upgrade() {
            store.tx(|tx| save_findings(tx, wf, &req.op_id, &text, &oid))?;
        }
        Ok(())
    }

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
    pub(crate) fn start_investigation(&self, work: &str, repo: PathBuf) -> Result<()> {
        if !self.unprompted_work_allowed()? {
            return Ok(());
        }
        let Some(workspace) = self.cfg.ports.workspace.clone() else {
            return Ok(());
        };
        let worker = Investigation {
            agent: self.cfg.ports.agent.clone(),
            store: self.weak_store(),
            workspace,
            repo: repo.clone(),
            key: turn_key(work),
            dir: self.cfg.dir.clone(),
        };
        // Register before checking the gate so a concurrent cancel cannot miss this turn.
        worker.agent.begin_drive(&worker.key);
        let wf = self.read(|c| load_workflow(c, work))?;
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
            live_turn_id: None,
        };
        std::thread::Builder::new()
            .name("tamma-investigation".into())
            .spawn(move || {
                if let Err(e) = worker.run(&wf, &req, &set) {
                    tracing::debug!(error = %e, "skipping optional code findings");
                }
            })
            .map_err(|e| WorkflowError::internal(e.to_string()))?;
        Ok(())
    }

    /// The managed checkout may start from an explicit base, a fetched branch, or a new
    /// revision on a retry. Only offer findings for a brief still reading that same tree.
    pub(crate) fn investigation_matches_checkout(&self, wf: &WorkflowRow) -> bool {
        let Some(oid) = wf.outputs.get("investigation_oid").and_then(|v| v.as_str()) else {
            return false;
        };
        wf.graph
            .get(wf.stage_index)
            .is_some_and(|s| s.id() == super::STAGE_ID)
            && self.cfg.ports.workspace.as_ref().is_some_and(|ws| {
                existing_checkout(ws, wf).ok().flatten().is_some_and(|r| {
                    r.resolved_base_oid == oid
                        && clean_head(ws, &r.worktree_path).as_deref() == Some(oid)
                })
            })
    }
}

/// Approval and cancellation race with this write. Emit only for findings the brief can use,
/// in the same transaction as the update. The content stays in the workflow database.
fn save_findings(
    tx: &Connection,
    wf: &WorkflowRow,
    turn_id: &str,
    text: &str,
    oid: &str,
) -> Result<()> {
    let saved = tx.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.investigation', json(?3), '$.investigation_oid', ?4)
         WHERE workflow_id = ?1 AND generation = ?2 AND status = 'waiting'
           AND json_extract(params, '$.requirements.state') = 'gathering'",
        params![wf.workflow_id, wf.generation, text, oid],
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
    if !ctx.available.contains(&InputKind::Investigation) {
        return;
    }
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
