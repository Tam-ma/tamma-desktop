//! Pre-start repository confirmation gate.
//!
//! When a run that may push or open a pull request starts on a project with a GitHub `origin`
//! push address and a project-bound GitHub account, and the project does not yet have a
//! confirmed repository (and is not in remembered local-only mode), Tamma opens one local
//! `repo_confirm` task card **before** any AI turn or remote Brain start call:
//!
//! "Is `<owner/repo>` this project's repository?"
//! - **Yes** — confirms `<owner/repo>` for this project (Desktop-only).
//! - **Choose another** — confirms the repository the person entered (Desktop-only).
//! - **Work only on this computer** — keeps work on its own branch with zero remote calls
//!   (for this run only, unless the person checks "Remember for this project").
//! - **Cancel / No** — does not start the run.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;
use crate::tasks::{
    consume_bookmark, create_task, get_task, open_bookmark, Gate, NewTask, RespondParams, TaskItem,
    TaskResponse,
};

/// Task and bookmark kind for pre-start repository confirmation.
pub const KIND: &str = "repo_confirm";

/// Stable error code when a non-Desktop session tries to answer a `repo_confirm` card.
pub const DESKTOP_REQUIRED: &str = "REPO_CONFIRM.USER_SESSION_REQUIRED";

/// Stable outcome of checking or opening the pre-start repository confirmation gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoConfirmState {
    /// Repository is already confirmed (or no GitHub remote / no bound GitHub account).
    Confirmed(String),
    /// Person chose "Work only on this computer" (this run only or remembered for project).
    LocalOnly,
    /// Person chose "Choose another" with a repository that does not match `origin`'s push URL.
    Mismatch { origin: String, chosen: String },
    /// Person declined / cancelled on the card.
    Declined,
    /// Card is open and waiting for the person's click in Tamma Desktop.
    Asked {
        task_id: String,
        bookmark_id: String,
        host: String,
        repo: String,
    },
}

/// What a workflow run does at its pre-start repository confirmation gate.
pub(crate) enum Stage {
    /// Confirmed or not applicable: proceed.
    Ready,
    /// Workflow params were updated (e.g. `local_only: true`): reload and proceed.
    Updated,
    /// Wait on the card, or stop because the person declined.
    Stop(Step),
}

fn card_owner(project_id: &str) -> String {
    format!("repo-confirm:{project_id}")
}

fn validate_repo_slug(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches("repo:");
    let Some((owner, raw_name)) = trimmed.split_once('/') else {
        return Err(WorkflowError::invalid(
            "repository must be in `owner/repo` format",
        ));
    };
    let name = raw_name.strip_suffix(".git").unwrap_or(raw_name);
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) || name.contains('/') {
        return Err(WorkflowError::invalid(
            "repository must be in `owner/repo` format",
        ));
    }
    Ok(format!("{owner}/{name}"))
}

fn open_card(
    tx: &Connection,
    project_id: &str,
    host: &str,
    repo: &str,
    now: &str,
) -> Result<(String, String)> {
    let owner = card_owner(project_id);
    if let Some((task_id, bookmark_id, subject_raw)) = tx
        .query_row(
            "SELECT task_id, bookmark_id, subject FROM tasks
             WHERE workflow_id = ?1 AND kind = ?2 AND state = 'pending'
             ORDER BY created_at DESC LIMIT 1",
            params![owner, KIND],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        let subject: Value = serde_json::from_str(&subject_raw).unwrap_or(Value::Null);
        let same_host = subject["host"]
            .as_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(host));
        let same_repo = subject["repo"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(repo));
        if same_host && same_repo {
            return Ok((task_id, bookmark_id));
        }
        // Origin changed while the previous card was pending: cancel the stale card so
        // confirming it cannot approve an outdated repository.
        tx.execute(
            "UPDATE tasks SET state = 'cancelled', revision = revision + 1, updated_at = ?2 WHERE task_id = ?1 AND state = 'pending'",
            params![task_id, now],
        )?;
        tx.execute(
            "UPDATE bookmarks SET closed_at = ?2, consumed_by = 'superseded' WHERE bookmark_id = ?1 AND closed_at IS NULL",
            params![bookmark_id, now],
        )?;
    }
    let attempt: i64 = tx.query_row(
        "SELECT COUNT(*) FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2",
        params![owner, KIND],
        |r| r.get(0),
    )?;
    let gate = Gate {
        workflow_id: &owner,
        generation: 0,
        gate: KIND,
        subject_id: "project",
        subject_revision: "1",
        attempt: attempt + 1,
    };
    let request = json!({
        "kind": KIND,
        "project_id": project_id,
        "host": host,
        "repo": repo,
    });
    let (bm, _) = open_bookmark(tx, &gate, &request, "repo-confirm/v1", now)?;
    let title = format!("Is {repo} this project's repository?");
    let summary = "Confirm the repository Tamma may push to for this project, choose another repository, or work only on this computer (keeping work on its own branch).";
    let reason = "Tamma needs confirmation of this project's repository before starting work that may push or open a pull request.";
    let task = create_task(
        tx,
        &bm.bookmark_id,
        &NewTask {
            kind: KIND,
            workflow_id: owner.clone(),
            issue_id: owner,
            project_id: project_id.to_owned(),
            title,
            summary: summary.into(),
            subject: json!({
                "kind": KIND,
                "project_id": project_id,
                "host": host,
                "repo": repo,
            }),
            action_key: "platform-task:workflow.control".into(),
            reason: reason.into(),
            always_escalate: true,
        },
        now,
    )?;
    ev(
        "REPO_CONFIRM.CARD.ASKED",
        json!({
            "project_id": project_id,
            "task_id": task.task_id,
            "host": host,
            "repo": repo,
        }),
    )
    .tag("projectId", project_id)
    .emit(tx)?;
    Ok((task.task_id, bm.bookmark_id))
}

/// RAII guard that keeps `task_id` registered as an active in-process waiter for a
/// deferred `brain.run.start` so `repo_confirm::answer` knows whether confirming will
/// actually start the run or whether the person must start it again.
#[derive(Debug)]
pub struct RepoConfirmWaiterGuard {
    workflows: Workflows,
    task_id: String,
}

impl Drop for RepoConfirmWaiterGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.workflows.live_repo_confirm_waiters.lock() {
            if let Some(count) = map.get_mut(&self.task_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    map.remove(&self.task_id);
                }
            }
        }
    }
}

fn task_has_waiting_local_workflow(tx: &Connection, task_id: &str) -> bool {
    tx.query_row(
        "SELECT 1 FROM workflows WHERE status IN ('running', 'waiting') AND json_extract(outputs, '$.repo_confirm_wait') = ?1 LIMIT 1",
        [task_id],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

impl Workflows {
    /// Registers an active in-process waiter for `task_id`; dropped when the waiter exits.
    pub fn register_repo_confirm_waiter(&self, task_id: &str) -> RepoConfirmWaiterGuard {
        if let Ok(mut map) = self.live_repo_confirm_waiters.lock() {
            *map.entry(task_id.to_owned()).or_insert(0) += 1;
        }
        RepoConfirmWaiterGuard {
            workflows: self.clone(),
            task_id: task_id.to_owned(),
        }
    }

    pub(crate) fn has_live_repo_confirm_waiter(&self, task_id: &str) -> bool {
        self.live_repo_confirm_waiters
            .lock()
            .map(|map| map.get(task_id).copied().unwrap_or(0) > 0)
            .unwrap_or(false)
    }

    /// Reads the live GitHub `origin` push target for `(project_id, repo)` regardless of
    /// whether it is already confirmed.
    pub fn live_github_push_target(
        &self,
        project_id: &str,
        repo: &Path,
    ) -> Result<Option<(String, String)>> {
        self.cfg
            .ports
            .forge
            .live_github_push_target(project_id, repo)
            .map_err(|e| WorkflowError::conflict(e.message))
    }

    /// Re-reads the live GitHub `origin` push target for `project_id` when its folder was
    /// observed in this process. Returns `None` if no folder is cached (e.g. after restart),
    /// `Some(None)` if `origin` was removed or changed to an unsupported host, or
    /// `Some(Some((host, slug)))` for the current GitHub `origin` push address.
    pub(crate) fn live_push_target_for_project(
        &self,
        project_id: &str,
    ) -> Option<Option<(String, String)>> {
        let path = self
            .repo_confirm_paths
            .lock()
            .ok()
            .and_then(|map| map.get(project_id).cloned())?;
        self.cfg
            .ports
            .forge
            .live_github_push_target(project_id, &path)
            .ok()
    }

    /// Checks whether `project_id` at `repo` needs repository confirmation before starting
    /// work that may push or open a pull request; if so, opens (or reuses) a `repo_confirm`
    /// card. Never confirms silently.
    pub fn repo_confirm_stage(&self, project_id: &str, repo: &Path) -> Result<RepoConfirmState> {
        let project = if project_id.trim().is_empty() {
            crate::orc::DEFAULT_PROJECT
        } else {
            project_id.trim()
        };
        if let Ok(mut map) = self.repo_confirm_paths.lock() {
            map.insert(project.to_owned(), repo.to_path_buf());
        }
        if self
            .cfg
            .ports
            .forge
            .is_project_local_only(project)
            .unwrap_or(false)
        {
            return Ok(RepoConfirmState::LocalOnly);
        }
        let target = self
            .cfg
            .ports
            .forge
            .unconfirmed_push_target(project, repo)
            .map_err(|e| WorkflowError::conflict(e.message))?;
        let Some((host, slug)) = target else {
            return Ok(RepoConfirmState::Confirmed(String::new()));
        };
        let now = self.now();
        let (task_id, bookmark_id) = self.tx(|tx| open_card(tx, project, &host, &slug, &now))?;
        Ok(RepoConfirmState::Asked {
            task_id,
            bookmark_id,
            host: host.to_owned(),
            repo: slug.to_owned(),
        })
    }

    /// Reads the person's settled answer on `task_id` (`None` while still pending).
    pub fn repo_confirm_answer(&self, task_id: &str) -> Result<Option<RepoConfirmState>> {
        let row: Option<(String, Option<String>)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT state, response FROM tasks WHERE task_id = ?1 AND kind = ?2",
                params![task_id, KIND],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let Some((state, response_raw)) = row else {
            return Ok(Some(RepoConfirmState::Declined));
        };
        match state.as_str() {
            "pending" => Ok(None),
            "resolved" => {
                let resp: Value = response_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                if resp["decision"] == "reject" || resp["repo_choice"] == "declined" {
                    return Ok(Some(RepoConfirmState::Declined));
                }
                if resp["repo_choice"] == "mismatch" {
                    return Ok(Some(RepoConfirmState::Mismatch {
                        origin: resp["origin"].as_str().unwrap_or_default().to_owned(),
                        chosen: resp["chosen"].as_str().unwrap_or_default().to_owned(),
                    }));
                }
                if resp["repo_choice"] == "local_only" {
                    Ok(Some(RepoConfirmState::LocalOnly))
                } else {
                    Ok(Some(RepoConfirmState::Confirmed(
                        resp["repo"].as_str().unwrap_or_default().to_owned(),
                    )))
                }
            }
            _ => Ok(Some(RepoConfirmState::Declined)),
        }
    }

    /// Pre-start repository confirmation gate for a workflow run about to start coding or
    /// cloud execution.
    pub(crate) fn repo_confirm_gate(&self, wf: &WorkflowRow) -> Result<Stage> {
        if wf.params["local_only"] == true {
            return Ok(Stage::Ready);
        }
        let Some(repo) = wf.params["repo_path"].as_str().map(Path::new) else {
            return Ok(Stage::Ready);
        };
        let project = if wf.project_id.trim().is_empty() {
            crate::orc::DEFAULT_PROJECT
        } else {
            wf.project_id.as_str()
        };
        if let Some(wait_task_id) = wf.outputs.get("repo_confirm_wait").and_then(Value::as_str) {
            match self.repo_confirm_answer(wait_task_id)? {
                None => {
                    let bm_id = self
                        .read(|c| {
                            Ok(c.query_row(
                                "SELECT bookmark_id FROM tasks WHERE task_id = ?1",
                                [wait_task_id],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()?)
                        })?
                        .unwrap_or_else(|| wait_task_id.to_owned());
                    return Ok(Stage::Stop(Step::Waiting {
                        bookmark_id: bm_id,
                        kind: KIND.into(),
                    }));
                }
                Some(RepoConfirmState::Confirmed(_)) => {
                    let now = self.now();
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE workflows SET outputs = json_remove(outputs, '$.repo_confirm_wait'), updated_at = ?2 WHERE workflow_id = ?1",
                            params![wf.workflow_id, now],
                        )?;
                        ev(
                            "WORKFLOW.REPO_CONFIRM.RECORDED",
                            json!({"workflow_id": wf.workflow_id, "outcome": "confirmed"}),
                        )
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                        Ok(())
                    })?;
                    return Ok(Stage::Ready);
                }
                Some(RepoConfirmState::LocalOnly) => {
                    let now = self.now();
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE workflows SET params = json_set(params, '$.local_only', json('true')), outputs = json_remove(outputs, '$.repo_confirm_wait'), updated_at = ?2 WHERE workflow_id = ?1",
                            params![wf.workflow_id, now],
                        )?;
                        ev(
                            "WORKFLOW.REPO_CONFIRM.RECORDED",
                            json!({"workflow_id": wf.workflow_id, "outcome": "local_only"}),
                        )
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                        Ok(())
                    })?;
                    return Ok(Stage::Updated);
                }
                Some(RepoConfirmState::Mismatch { origin, chosen }) => {
                    let now = self.now();
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE workflows SET outputs = json_remove(outputs, '$.repo_confirm_wait'), updated_at = ?2 WHERE workflow_id = ?1",
                            params![wf.workflow_id, now],
                        )?;
                        ev(
                            "WORKFLOW.REPO_CONFIRM.RECORDED",
                            json!({"workflow_id": wf.workflow_id, "outcome": "mismatch"}),
                        )
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                        Ok(())
                    })?;
                    return Ok(Stage::Stop(Step::Rejected {
                        reason: format!(
                            "This project pushes to {origin}, but you chose {chosen}. Change the git push address for origin or confirm {origin}."
                        ),
                    }));
                }
                Some(RepoConfirmState::Declined) => {
                    let now = self.now();
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE workflows SET outputs = json_remove(outputs, '$.repo_confirm_wait'), updated_at = ?2 WHERE workflow_id = ?1",
                            params![wf.workflow_id, now],
                        )?;
                        ev(
                            "WORKFLOW.REPO_CONFIRM.RECORDED",
                            json!({"workflow_id": wf.workflow_id, "outcome": "declined"}),
                        )
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                        Ok(())
                    })?;
                    return Ok(Stage::Stop(Step::Rejected {
                        reason: "Repository confirmation was declined.".into(),
                    }));
                }
                Some(RepoConfirmState::Asked { .. }) => {}
            }
        }
        match self.repo_confirm_stage(project, repo)? {
            RepoConfirmState::Confirmed(_) => Ok(Stage::Ready),
            RepoConfirmState::LocalOnly => {
                let now = self.now();
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE workflows SET params = json_set(params, '$.local_only', json('true')), updated_at = ?2 WHERE workflow_id = ?1",
                        params![wf.workflow_id, now],
                    )?;
                    ev(
                        "WORKFLOW.REPO_CONFIRM.RECORDED",
                        json!({"workflow_id": wf.workflow_id, "outcome": "local_only"}),
                    )
                    .tag("workflowId", &wf.workflow_id)
                    .emit(tx)?;
                    Ok(())
                })?;
                Ok(Stage::Updated)
            }
            RepoConfirmState::Mismatch { origin, chosen } => Ok(Stage::Stop(Step::Rejected {
                reason: format!(
                    "This project pushes to {origin}, but you chose {chosen}. Change the git push address for origin or confirm {origin}."
                ),
            })),
            RepoConfirmState::Declined => Ok(Stage::Stop(Step::Rejected {
                reason: "Repository confirmation was declined.".into(),
            })),
            RepoConfirmState::Asked {
                task_id,
                bookmark_id,
                ..
            } => {
                let now = self.now();
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE workflows SET outputs = json_set(outputs, '$.repo_confirm_wait', ?2), updated_at = ?3 WHERE workflow_id = ?1",
                        params![wf.workflow_id, task_id, now],
                    )?;
                    ev(
                        "WORKFLOW.REPO_CONFIRM.RECORDED",
                        json!({"workflow_id": wf.workflow_id, "outcome": "asked", "task_id": task_id}),
                    )
                    .tag("workflowId", &wf.workflow_id)
                    .emit(tx)?;
                    Ok(())
                })?;
                Ok(Stage::Stop(Step::Waiting {
                    bookmark_id,
                    kind: KIND.into(),
                }))
            }
        }
    }

    /// Marks a workflow row as local-only ("Work only on this computer") for this run.
    pub fn set_workflow_local_only(&self, workflow_id: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE workflows SET params = json_set(params, '$.local_only', json('true')), updated_at = ?2 WHERE workflow_id = ?1",
                params![workflow_id, now],
            )?;
            ev(
                "WORKFLOW.REPO_CONFIRM.RECORDED",
                json!({"workflow_id": workflow_id, "outcome": "local_only"}),
            )
            .tag("workflowId", workflow_id)
            .emit(tx)?;
            Ok(())
        })
    }

    /// Resumes any workflow rows waiting on `task_id` after the person answers the card.
    pub(crate) fn repo_confirm_resume(&self, task_id: &str) -> Result<()> {
        let waiting: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT workflow_id FROM workflows
                 WHERE json_extract(outputs, '$.repo_confirm_wait') = ?1",
            )?;
            let rows = stmt.query_map([task_id], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        for wf_id in waiting {
            let _ = self.drive(&wf_id);
        }
        Ok(())
    }
}

/// Validates and records a Desktop-only answer to a `repo_confirm` task card inside the
/// `task.respond` transaction.
pub(crate) fn answer(
    workflows: &Workflows,
    tx: &Connection,
    task: &TaskItem,
    p: &RespondParams,
    principal: &str,
    desktop: bool,
    now: &str,
) -> Result<Value> {
    if !desktop {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            DESKTOP_REQUIRED,
            "only Tamma Desktop can confirm a project repository",
        ));
    }
    let project_id = task.subject["project_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&task.project_id);
    let host = task.subject["host"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("github.com");
    let subject_repo = task.subject["repo"].as_str().unwrap_or_default();

    let live_target = workflows.live_push_target_for_project(project_id);
    let payload = match p.response {
        TaskResponse::Accept => {
            let choice = p.repo_choice.as_deref().unwrap_or("confirm");
            match choice {
                "confirm" => {
                    let slug = validate_repo_slug(subject_repo)?;
                    match live_target.as_ref() {
                        Some(None) => json!({
                            "decision": "accept",
                            "repo_choice": "mismatch",
                            "host": host,
                            "origin": "",
                            "chosen": slug,
                            "origin_gone": true,
                            "by": principal,
                            "task_revision": task.revision,
                        }),
                        Some(Some((_, live_slug))) if !slug.eq_ignore_ascii_case(live_slug) => {
                            json!({
                                "decision": "accept",
                                "repo_choice": "mismatch",
                                "host": host,
                                "origin": live_slug,
                                "chosen": slug,
                                "by": principal,
                                "task_revision": task.revision,
                            })
                        }
                        _ => {
                            workflows
                                .cfg
                                .ports
                                .forge
                                .confirm_project_repo(project_id, host, &slug, principal)
                                .map_err(|e| WorkflowError::conflict(e.message))?;
                            json!({
                                "decision": "accept",
                                "repo_choice": "confirm",
                                "host": host,
                                "repo": slug,
                                "by": principal,
                                "task_revision": task.revision,
                            })
                        }
                    }
                }
                "other" => {
                    let chosen = p.repo.as_deref().ok_or_else(|| {
                        WorkflowError::invalid("choose another requires a `repo` (owner/repo)")
                    })?;
                    let slug = validate_repo_slug(chosen)?;
                    match live_target.as_ref() {
                        Some(None) => json!({
                            "decision": "accept",
                            "repo_choice": "mismatch",
                            "host": host,
                            "origin": "",
                            "chosen": slug,
                            "origin_gone": true,
                            "by": principal,
                            "task_revision": task.revision,
                        }),
                        Some(Some((_, live_slug))) => {
                            if !slug.eq_ignore_ascii_case(live_slug) {
                                json!({
                                    "decision": "accept",
                                    "repo_choice": "mismatch",
                                    "host": host,
                                    "origin": live_slug,
                                    "chosen": slug,
                                    "by": principal,
                                    "task_revision": task.revision,
                                })
                            } else {
                                workflows
                                    .cfg
                                    .ports
                                    .forge
                                    .confirm_project_repo(project_id, host, &slug, principal)
                                    .map_err(|e| WorkflowError::conflict(e.message))?;
                                json!({
                                    "decision": "accept",
                                    "repo_choice": "other",
                                    "host": host,
                                    "repo": slug,
                                    "by": principal,
                                    "task_revision": task.revision,
                                })
                            }
                        }
                        None => {
                            if !subject_repo.is_empty() && !slug.eq_ignore_ascii_case(subject_repo)
                            {
                                json!({
                                    "decision": "accept",
                                    "repo_choice": "mismatch",
                                    "host": host,
                                    "origin": subject_repo,
                                    "chosen": slug,
                                    "by": principal,
                                    "task_revision": task.revision,
                                })
                            } else {
                                workflows
                                    .cfg
                                    .ports
                                    .forge
                                    .confirm_project_repo(project_id, host, &slug, principal)
                                    .map_err(|e| WorkflowError::conflict(e.message))?;
                                json!({
                                    "decision": "accept",
                                    "repo_choice": "other",
                                    "host": host,
                                    "repo": slug,
                                    "by": principal,
                                    "task_revision": task.revision,
                                })
                            }
                        }
                    }
                }
                "local_only" => {
                    let remember = p.remember_local_only == Some(true);
                    if remember {
                        workflows
                            .cfg
                            .ports
                            .forge
                            .set_project_local_only(project_id, true, principal)
                            .map_err(|e| WorkflowError::conflict(e.message))?;
                    }
                    json!({
                        "decision": "accept",
                        "repo_choice": "local_only",
                        "remember_local_only": remember,
                        "by": principal,
                        "task_revision": task.revision,
                    })
                }
                other => {
                    return Err(WorkflowError::invalid(format!(
                        "repo_choice must be `confirm`, `other`, or `local_only`, got `{other}`"
                    )))
                }
            }
        }
        TaskResponse::Reject => json!({
            "decision": "reject",
            "repo_choice": "declined",
            "by": principal,
            "task_revision": task.revision,
        }),
        _ => {
            return Err(WorkflowError::invalid(
                "repository confirmation cards can only be accepted or rejected",
            ))
        }
    };

    let changed = tx.execute(
        "UPDATE tasks SET state = 'resolved', revision = revision + 1, response = ?3,
            resolved_by = ?4, updated_at = ?5
         WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
        params![
            task.task_id,
            task.revision,
            serde_json::to_string(&payload)?,
            principal,
            now
        ],
    )?;
    if changed != 1 || !consume_bookmark(tx, &task.bookmark_id, principal, &payload, now)? {
        return Err(WorkflowError::conflict(format!(
            "task {} was already decided",
            task.task_id
        )));
    }
    ev(
        "TASK.GATE.RESOLVED",
        json!({
            "task_id": task.task_id,
            "workflow_id": task.workflow_id,
            "project_id": task.project_id,
            "kind": KIND,
            "decision": p.response.as_str(),
            "repo_choice": payload["repo_choice"],
        }),
    )
    .tag("projectId", &task.project_id)
    .emit(tx)?;
    let updated = get_task(tx, &task.task_id)?;
    let choice = payload["repo_choice"].as_str().unwrap_or_default();
    if choice == "mismatch" {
        let origin = payload["origin"].as_str().unwrap_or(subject_repo);
        let chosen = payload["chosen"].as_str().unwrap_or_default();
        let message = if payload["origin_gone"] == true || origin.is_empty() {
            "The project's git push address changed while this card was open. Please start the run again.".to_owned()
        } else {
            format!(
                "This project pushes to {origin}, but you chose {chosen}. Change the git push address for origin or confirm {origin}."
            )
        };
        return Ok(json!({
            "task": updated,
            "resumed": false,
            "notice": message,
            "mismatch": {
                "origin": origin,
                "chosen": chosen,
                "message": message,
            },
            "repo_confirm": {
                "task_id": task.task_id,
                "project_id": project_id,
                "repo_choice": "mismatch",
            },
        }));
    }
    let has_waiter = workflows.has_live_repo_confirm_waiter(&task.task_id)
        || task_has_waiting_local_workflow(tx, &task.task_id);
    let remembered = payload["remember_local_only"] == true;
    let (resumed, notice) = match choice {
        "declined" => (false, None),
        "local_only" if !has_waiter && remembered => (
            false,
            Some("Saved: work only on this computer. Please start the run again."),
        ),
        "local_only" if !has_waiter => (
            false,
            Some(
                "Work only on this computer was selected for a run that is no longer waiting. Please start the run again.",
            ),
        ),
        "confirm" | "other" if !has_waiter => (
            false,
            Some("Repository confirmed. Please start the run again."),
        ),
        _ => (true, None),
    };
    let mut out = json!({
        "task": updated,
        "resumed": resumed,
        "repo_confirm": {
            "task_id": task.task_id,
            "project_id": project_id,
            "repo_choice": payload["repo_choice"],
        },
    });
    if let Some(msg) = notice {
        out["notice"] = json!(msg);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_repo_slug_strips_optional_git_suffix() {
        assert_eq!(validate_repo_slug("acme/app.git").unwrap(), "acme/app");
        assert_eq!(validate_repo_slug("repo:acme/app").unwrap(), "acme/app");
        assert!(validate_repo_slug("not-a-slug").is_err());
    }
}
