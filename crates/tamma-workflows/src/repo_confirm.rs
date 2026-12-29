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
use crate::ports::PushTargetCheck;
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

/// Human-readable message when a repository confirmation does not match `origin`.
pub fn mismatch_message(origin: &str, chosen: &str) -> String {
    if origin.trim().is_empty() {
        "The project's git push address changed while this card was open. Please start the run again.".to_owned()
    } else {
        format!(
            "This project pushes to {origin}, but you chose {chosen}. Change the git push address for origin or confirm {origin}."
        )
    }
}

/// RAII guard that keeps one waiter `(task_id, token, deadline)` registered for a
/// `brain.run.start` waiter so `repo_confirm::answer` knows whether confirming will
/// actually start the run or whether the person must start it again.
#[derive(Debug)]
pub struct RepoConfirmWaiterGuard {
    workflows: Workflows,
    task_id: String,
    token: u64,
}

impl RepoConfirmWaiterGuard {
    /// Returns `true` iff a committed `repo_confirm` answer explicitly claimed this waiter
    /// before its deadline (coordinating with `claim_live_repo_confirm_waiters` so a waiter
    /// can never consume an affirmative answer that already returned `resumed: false`).
    pub fn is_claimed(&self) -> bool {
        let Ok(map) = self.workflows.live_repo_confirm_waiters.lock() else {
            return false;
        };
        map.get(&self.task_id)
            .is_some_and(|entries| entries.iter().any(|(tok, _, c)| *tok == self.token && *c))
    }

    /// Atomically checks whether this waiter has expired without being claimed by a
    /// committed `repo_confirm` answer. If it has expired and was NOT claimed, removes this
    /// waiter under the lock and returns `true` (meaning a later answer will see no live
    /// waiter and return `resumed: false`). If an answer already claimed this waiter before
    /// the deadline, returns `false` so the waiter proceeds to read the answer and start.
    pub fn expire_if_unclaimed(&self, deadline: std::time::Instant) -> bool {
        let now = std::time::Instant::now();
        if now < deadline {
            return false;
        }
        let Ok(mut map) = self.workflows.live_repo_confirm_waiters.lock() else {
            return true;
        };
        if let Some(entries) = map.get_mut(&self.task_id) {
            if let Some(pos) = entries.iter().position(|(tok, _, _)| *tok == self.token) {
                if entries[pos].2 {
                    // Already claimed by a committed answer before expiry: do NOT expire.
                    return false;
                }
                entries.remove(pos);
                if entries.is_empty() {
                    map.remove(&self.task_id);
                }
            }
        }
        true
    }
}

impl Drop for RepoConfirmWaiterGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.workflows.live_repo_confirm_waiters.lock() {
            if let Some(entries) = map.get_mut(&self.task_id) {
                entries.retain(|(tok, _, _)| *tok != self.token);
                if entries.is_empty() {
                    map.remove(&self.task_id);
                }
            }
        }
    }
}

fn task_has_waiting_local_workflow(tx: &Connection, task_id: &str) -> Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM workflows WHERE status IN ('running', 'waiting') AND json_extract(outputs, '$.repo_confirm_wait') = ?1 LIMIT 1",
            [task_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Result of resolving the live GitHub `origin` push target for a project during `answer`.
enum LivePushLookup {
    /// Confirmed live GitHub `origin` slug.
    Target(String),
    /// Folder resolved, but `origin` is absent or not a supported GitHub remote.
    NoRemote,
    /// Folder could not be resolved or git lookup errored (fail closed).
    Unverifiable,
}

impl Workflows {
    /// Registers an active in-process waiter for `task_id` with optional expiry `deadline`;
    /// dropped when the waiter exits.
    pub fn register_repo_confirm_waiter(
        &self,
        task_id: &str,
        deadline: Option<std::time::Instant>,
    ) -> RepoConfirmWaiterGuard {
        let token = self
            .next_repo_confirm_waiter_token
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut map) = self.live_repo_confirm_waiters.lock() {
            map.entry(task_id.to_owned())
                .or_default()
                .push((token, deadline, false));
        }
        RepoConfirmWaiterGuard {
            workflows: self.clone(),
            task_id: task_id.to_owned(),
            token,
        }
    }

    /// Atomically claims all still-live waiters for `task_id` under the lock and returns
    /// the newly claimed tokens (empty if no live waiter exists). Callers roll back via
    /// [`Self::release_repo_confirm_claims`] if the enclosing SQLite transaction fails.
    pub(crate) fn claim_live_repo_confirm_waiters(&self, task_id: &str) -> Vec<u64> {
        let now = std::time::Instant::now();
        let Ok(mut map) = self.live_repo_confirm_waiters.lock() else {
            return Vec::new();
        };
        let Some(entries) = map.get_mut(task_id) else {
            return Vec::new();
        };
        let mut newly_claimed = Vec::new();
        entries.retain_mut(|(tok, dl, claimed)| {
            if *claimed {
                true
            } else if dl.is_none_or(|d| now < d) {
                *claimed = true;
                newly_claimed.push(*tok);
                true
            } else {
                false
            }
        });
        if entries.is_empty() {
            map.remove(task_id);
        }
        newly_claimed
    }

    /// Releases waiter claims recorded inside a `task.respond` transaction that rolled back
    /// before committing, so those waiters can expire normally.
    pub(crate) fn release_repo_confirm_claims(&self, task_id: &str, tokens: &[u64]) {
        if tokens.is_empty() {
            return;
        }
        let Ok(mut map) = self.live_repo_confirm_waiters.lock() else {
            return;
        };
        if let Some(entries) = map.get_mut(task_id) {
            for (tok, _, claimed) in entries.iter_mut() {
                if tokens.contains(tok) {
                    *claimed = false;
                }
            }
        }
    }

    /// Single-lookup check of the live GitHub `origin` push target against remembered
    /// local-only mode and confirmed project repository bindings.
    pub fn check_push_target(
        &self,
        project_id: &str,
        repo: &Path,
    ) -> Result<crate::ports::PushTargetCheck> {
        self.cfg
            .ports
            .forge
            .check_push_target(project_id, repo)
            .map_err(|e| WorkflowError::conflict(e.message))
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

    /// Re-reads the live GitHub `origin` push target for `project_id`. When the persisted
    /// project registry resolver (`project_folder`) is installed, it is authoritative: a
    /// removed project or lookup error fails closed (`Unverifiable`) instead of falling back
    /// to cached RAM state. The RAM cache is only used when no registry resolver is wired.
    fn live_push_target_for_project(&self, project_id: &str) -> LivePushLookup {
        let resolver = self
            .project_folder
            .lock()
            .ok()
            .and_then(|g| g.as_ref().cloned());
        let path = match resolver {
            Some(resolve) => match resolve(project_id) {
                Ok(Some(p)) => p,
                Ok(None) | Err(_) => return LivePushLookup::Unverifiable,
            },
            None => match self
                .repo_confirm_paths
                .lock()
                .ok()
                .and_then(|map| map.get(project_id).cloned())
            {
                Some(p) => p,
                None => return LivePushLookup::Unverifiable,
            },
        };
        match self
            .cfg
            .ports
            .forge
            .live_github_push_target(project_id, &path)
        {
            Ok(Some((_, slug))) => LivePushLookup::Target(slug),
            Ok(None) => LivePushLookup::NoRemote,
            Err(_) => LivePushLookup::Unverifiable,
        }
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
        let (host, slug) = match self
            .cfg
            .ports
            .forge
            .check_push_target(project, repo)
            .map_err(|e| WorkflowError::conflict(e.message))?
        {
            crate::ports::PushTargetCheck::LocalOnly => return Ok(RepoConfirmState::LocalOnly),
            crate::ports::PushTargetCheck::NoTarget => {
                return Ok(RepoConfirmState::Confirmed(String::new()));
            }
            crate::ports::PushTargetCheck::Confirmed(slug) => {
                return Ok(RepoConfirmState::Confirmed(slug));
            }
            crate::ports::PushTargetCheck::Unconfirmed { host, repo: slug } => (host, slug),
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

    /// Returns whether a delivering cloud run for `wf` already satisfies repository confirmation
    /// (local-only, no GitHub push target when no repo was pinned, or `origin` matches the
    /// confirmed project repo and any pinned `expected_repo`).
    pub fn cloud_repo_confirm_ready(
        &self,
        wf: &WorkflowRow,
        expected_repo: Option<&str>,
    ) -> Result<bool> {
        if wf.params["local_only"] == true {
            return Ok(true);
        }
        let expected = expected_repo.filter(|s| !s.is_empty()).or_else(|| {
            wf.outputs
                .get("repo_confirm_expected")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        });
        let Some(repo) = wf
            .params
            .get("repo_path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(Path::new)
        else {
            return Ok(expected.is_none());
        };
        let project = if wf.project_id.trim().is_empty() {
            crate::orc::DEFAULT_PROJECT
        } else {
            wf.project_id.as_str()
        };
        match self.check_push_target(project, repo)? {
            PushTargetCheck::Confirmed(live_slug) => {
                Ok(expected.is_none_or(|exp| live_slug.eq_ignore_ascii_case(exp)))
            }
            PushTargetCheck::LocalOnly | PushTargetCheck::NoTarget => Ok(expected.is_none()),
            PushTargetCheck::Unconfirmed { .. } => Ok(false),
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
                Some(RepoConfirmState::Confirmed(answered_repo)) => {
                    let live_ok = matches!(
                        self.check_push_target(project, repo)?,
                        PushTargetCheck::Confirmed(live_slug)
                            if !answered_repo.is_empty()
                                && live_slug.eq_ignore_ascii_case(&answered_repo)
                    );
                    let now = self.now();
                    let outcome = if live_ok { "confirmed" } else { "mismatch" };
                    self.tx(|tx| {
                        if live_ok {
                            tx.execute(
                                "UPDATE workflows SET outputs = json_set(json_remove(outputs, '$.repo_confirm_wait'), '$.repo_confirm_expected', ?3), updated_at = ?2 WHERE workflow_id = ?1",
                                params![wf.workflow_id, now, answered_repo],
                            )?;
                        } else {
                            tx.execute(
                                "UPDATE workflows SET outputs = json_remove(outputs, '$.repo_confirm_wait'), updated_at = ?2 WHERE workflow_id = ?1",
                                params![wf.workflow_id, now],
                            )?;
                        }
                        ev(
                            "WORKFLOW.REPO_CONFIRM.RECORDED",
                            json!({"workflow_id": wf.workflow_id, "outcome": outcome}),
                        )
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                        Ok(())
                    })?;
                    if live_ok {
                        return Ok(Stage::Updated);
                    }
                    return Ok(Stage::Stop(Step::Rejected {
                        reason: "This project's repository or confirmation changed while waiting. Please start the run again.".to_owned(),
                    }));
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
                        reason: mismatch_message(&origin, &chosen),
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
        if let Some(expected) = wf
            .outputs
            .get("repo_confirm_expected")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return match self.check_push_target(project, repo)? {
                PushTargetCheck::Confirmed(live_slug)
                    if live_slug.eq_ignore_ascii_case(expected) =>
                {
                    Ok(Stage::Ready)
                }
                _ => Ok(Stage::Stop(Step::Rejected {
                    reason: "This project's repository or confirmation changed while waiting. Please start the run again.".to_owned(),
                })),
            };
        }
        if let Ok(mut map) = self.repo_confirm_paths.lock() {
            map.insert(project.to_owned(), repo.to_path_buf());
        }
        let target = if self
            .cfg
            .ports
            .forge
            .is_project_local_only(project)
            .unwrap_or(false)
        {
            PushTargetCheck::LocalOnly
        } else {
            self.check_push_target(project, repo)?
        };
        match target {
            PushTargetCheck::Confirmed(slug) if !slug.is_empty() => {
                let now = self.now();
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE workflows SET outputs = json_set(outputs, '$.repo_confirm_expected', ?3), updated_at = ?2 WHERE workflow_id = ?1",
                        params![wf.workflow_id, now, slug],
                    )?;
                    Ok(())
                })?;
                Ok(Stage::Updated)
            }
            PushTargetCheck::Confirmed(_) | PushTargetCheck::NoTarget => Ok(Stage::Ready),
            PushTargetCheck::LocalOnly => {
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
            PushTargetCheck::Unconfirmed { host, repo: slug } => {
                // Create/reuse the card AND record `repo_confirm_wait` in one atomic transaction
                // so a concurrent `task.respond` cannot observe the card without the waiting
                // workflow and falsely report `resumed: false`.
                let now = self.now();
                let bookmark_id = self.tx(|tx| {
                    let (task_id, bookmark_id) = open_card(tx, project, &host, &slug, &now)?;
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
                    Ok(bookmark_id)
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
) -> Result<(Value, Vec<u64>)> {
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
                "confirm" | "other" => {
                    let slug = if choice == "other" {
                        let chosen = p.repo.as_deref().ok_or_else(|| {
                            WorkflowError::invalid("choose another requires a `repo` (owner/repo)")
                        })?;
                        validate_repo_slug(chosen)?
                    } else {
                        validate_repo_slug(subject_repo)?
                    };
                    match &live_target {
                        LivePushLookup::NoRemote => json!({
                            "decision": "accept",
                            "repo_choice": "mismatch",
                            "host": host,
                            "origin": "",
                            "chosen": slug,
                            "origin_gone": true,
                            "by": principal,
                            "task_revision": task.revision,
                        }),
                        LivePushLookup::Unverifiable => json!({
                            "decision": "accept",
                            "repo_choice": "mismatch",
                            "host": host,
                            "origin": "",
                            "chosen": slug,
                            "unverifiable": true,
                            "by": principal,
                            "task_revision": task.revision,
                        }),
                        LivePushLookup::Target(live_slug)
                            if !slug.eq_ignore_ascii_case(live_slug) =>
                        {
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
                        LivePushLookup::Target(live_slug) => {
                            workflows
                                .cfg
                                .ports
                                .forge
                                .confirm_project_repo(project_id, host, live_slug, principal)
                                .map_err(|e| WorkflowError::conflict(e.message))?;
                            json!({
                                "decision": "accept",
                                "repo_choice": choice,
                                "host": host,
                                "repo": live_slug,
                                "by": principal,
                                "task_revision": task.revision,
                            })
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
        let origin = payload["origin"].as_str().unwrap_or("");
        let chosen = payload["chosen"].as_str().unwrap_or_default();
        let message = if payload["unverifiable"] == true {
            "Could not verify this project's git push address. Please start the run again."
                .to_owned()
        } else {
            mismatch_message(origin, chosen)
        };
        return Ok((
            json!({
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
            }),
            Vec::new(),
        ));
    }
    let claimed_tokens = if choice == "declined" {
        Vec::new()
    } else {
        workflows.claim_live_repo_confirm_waiters(&task.task_id)
    };
    let has_waiter =
        !claimed_tokens.is_empty() || task_has_waiting_local_workflow(tx, &task.task_id)?;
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
    Ok((out, claimed_tokens))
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

    #[test]
    fn mismatch_message_handles_empty_origin() {
        let gone = mismatch_message("", "acme/app");
        assert!(gone.contains("push address changed"));
        assert!(!gone.contains("pushes to ,"));
        let diff = mismatch_message("acme/app", "other/repo");
        assert!(diff.contains("acme/app") && diff.contains("other/repo"));
    }

    #[test]
    fn waiter_claim_and_expiry_never_disagree_across_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::service::WorkflowsConfig::new(
            dir.path().join("wf"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();

        // Case 1: Answer arrives BEFORE deadline -> claimed=true, so even after deadline
        // `expire_if_unclaimed` returns false and `is_claimed()` remains true.
        let soon = std::time::Instant::now() + std::time::Duration::from_millis(250);
        let g1 = wf.register_repo_confirm_waiter("task-1", Some(soon));
        let tokens1 = wf.claim_live_repo_confirm_waiters("task-1");
        assert!(!tokens1.is_empty());
        assert!(g1.is_claimed());
        std::thread::sleep(std::time::Duration::from_millis(270));
        assert!(!g1.expire_if_unclaimed(soon));
        assert!(g1.is_claimed());
        drop(g1);

        // Case 2: Answer arrives AFTER deadline -> claim returns empty (resumed: false),
        // and `g2.is_claimed()` is false so waiter cannot consume the late answer.
        let past = std::time::Instant::now() - std::time::Duration::from_millis(1);
        let g2 = wf.register_repo_confirm_waiter("task-2", Some(past));
        assert!(wf.claim_live_repo_confirm_waiters("task-2").is_empty());
        assert!(!g2.is_claimed());
        assert!(g2.expire_if_unclaimed(past));

        // Case 3: Transaction rollback releases claims so the waiter expires normally.
        let soon3 = std::time::Instant::now() + std::time::Duration::from_millis(100);
        let g3 = wf.register_repo_confirm_waiter("task-3", Some(soon3));
        let tokens3 = wf.claim_live_repo_confirm_waiters("task-3");
        assert_eq!(tokens3.len(), 1);
        assert!(g3.is_claimed());
        wf.release_repo_confirm_claims("task-3", &tokens3);
        assert!(!g3.is_claimed());
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(g3.expire_if_unclaimed(soon3));
    }

    #[test]
    fn rollback_releases_claim_atomically_for_concurrent_retry() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::service::WorkflowsConfig::new(
            dir.path().join("wf"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = std::sync::Arc::new(Workflows::open(cfg, crate::events::null_sink()).unwrap());

        // Inject a deterministic failure during `receipt_store` (AFTER `repo_confirm::answer`
        // has claimed the live waiter) for a specific command_id.
        wf.tx(|tx| {
            tx.execute_batch(
                "CREATE TEMP TRIGGER fail_once_receipt
                 BEFORE INSERT ON receipts
                 WHEN NEW.command_id LIKE 'cmd-fail-%'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected receipt failure');
                 END;",
            )?;
            Ok(())
        })
        .unwrap();

        for iter in 0..12 {
            let project_id = format!("proj-rollback-{iter}");
            let (task_id, _) = wf
                .tx(|tx| open_card(tx, &project_id, "github.com", "acme/app", &wf.now()))
                .unwrap();
            let guard = wf.register_repo_confirm_waiter(
                &task_id,
                Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
            );

            // First, verify sequential rollback immediately clears the claim before returning.
            let fail_cmd = format!("cmd-fail-seq-{iter}");
            let err = wf.task_respond(
                json!({
                    "task_id": task_id,
                    "expected_revision": 1,
                    "command_id": fail_cmd,
                    "response": "accept",
                    "repo_choice": "local_only",
                }),
                "desktop",
            );
            assert!(err.is_err(), "injected receipt failure must roll back");
            assert!(
                !guard.is_claimed(),
                "rollback must release waiter claim before returning"
            );

            // Now race a failing answer against a concurrent retry under the writer lock.
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let wf1 = wf.clone();
            let b1 = barrier.clone();
            let t1_id = task_id.clone();
            let h1 = std::thread::spawn(move || {
                b1.wait();
                wf1.task_respond(
                    json!({
                        "task_id": t1_id,
                        "expected_revision": 1,
                        "command_id": format!("cmd-fail-race-{iter}"),
                        "response": "accept",
                        "repo_choice": "local_only",
                    }),
                    "desktop",
                )
            });

            let wf2 = wf.clone();
            let b2 = barrier.clone();
            let t2_id = task_id.clone();
            let h2 = std::thread::spawn(move || {
                b2.wait();
                wf2.task_respond(
                    json!({
                        "task_id": t2_id,
                        "expected_revision": 1,
                        "command_id": format!("cmd-retry-ok-{iter}"),
                        "response": "accept",
                        "repo_choice": "local_only",
                    }),
                    "desktop",
                )
            });

            let r1 = h1.join().unwrap();
            let r2 = h2.join().unwrap();
            assert!(r1.is_err(), "failing transaction must not succeed");
            let ok = r2.expect("concurrent retry must succeed");
            assert_eq!(
                ok["resumed"],
                json!(true),
                "concurrent retry must never observe a rolled-back claim and report resumed: false"
            );
            assert!(
                guard.is_claimed(),
                "live waiter must be claimed by the winning retry"
            );
        }
    }

    #[test]
    fn repo_confirm_gate_rejects_when_origin_removed_or_unconfirmed_after_answer() {
        use std::sync::Mutex;

        #[derive(Debug)]
        struct SwitchableForge {
            check: Mutex<PushTargetCheck>,
        }
        impl crate::ports::Forge for SwitchableForge {
            fn perform(
                &self,
                _req: &crate::ports::EffectRequest,
            ) -> std::result::Result<Value, crate::ports::PortError> {
                Ok(json!({}))
            }
            fn reconcile(&self, _effect_key: &str) -> Option<Value> {
                None
            }
            fn check_push_target(
                &self,
                _project_id: &str,
                _repo: &Path,
            ) -> std::result::Result<PushTargetCheck, crate::ports::PortError> {
                Ok(self.check.lock().unwrap().clone())
            }
            fn live_github_push_target(
                &self,
                _project_id: &str,
                _repo: &Path,
            ) -> std::result::Result<Option<(String, String)>, crate::ports::PortError>
            {
                Ok(Some(("github.com".into(), "acme/app".into())))
            }
            fn confirm_project_repo(
                &self,
                _project_id: &str,
                _host: &str,
                _repo: &str,
                _principal: &str,
            ) -> std::result::Result<(), crate::ports::PortError> {
                Ok(())
            }
        }

        for (label, after_answer) in [
            ("origin_removed", PushTargetCheck::NoTarget),
            (
                "consent_withdrawn",
                PushTargetCheck::Unconfirmed {
                    host: "github.com".into(),
                    repo: "acme/app".into(),
                },
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let repo_dir = dir.path().join("repo");
            std::fs::create_dir_all(&repo_dir).unwrap();
            let forge = std::sync::Arc::new(SwitchableForge {
                check: Mutex::new(PushTargetCheck::Unconfirmed {
                    host: "github.com".into(),
                    repo: "acme/app".into(),
                }),
            });
            let mut cfg = crate::service::WorkflowsConfig::new(
                dir.path().join("wf"),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            );
            cfg.ports.forge = forge.clone();
            let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();

            let wf_id = format!("wf-{label}");
            let now = wf.now();
            wf.tx(|tx| {
                tx.execute(
                    "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id, project_id,
                        correlation_id, status, stage_index, generation, dry_run, params, graph, accepted, outputs,
                        occurrence_id, created_at, updated_at)
                     VALUES (?1, 'adl.coding', '1', 'iss-1', 'proj-1', 'corr-1', 'running', 0, 1, 0, ?2, '[]', '{}', '{}', NULL, ?3, ?3)",
                    params![
                        wf_id,
                        json!({"repo_path": repo_dir.to_string_lossy()}).to_string(),
                        now,
                    ],
                )?;
                Ok(())
            })
            .unwrap();
            let row = wf
                .read(|c| crate::engine::load_workflow(c, &wf_id))
                .unwrap();

            // 1. Gate opens a repo_confirm card.
            let stage1 = wf.repo_confirm_gate(&row).unwrap();
            assert!(
                matches!(stage1, Stage::Stop(Step::Waiting { .. })),
                "{label}"
            );
            let reloaded = wf
                .read(|c| crate::engine::load_workflow(c, &wf_id))
                .unwrap();
            let task_id = reloaded.outputs["repo_confirm_wait"]
                .as_str()
                .unwrap()
                .to_owned();

            // 2. Person confirms acme/app on the card.
            let _ = wf
                .task_respond(
                    json!({
                        "task_id": task_id,
                        "expected_revision": 1,
                        "command_id": format!("cmd-confirm-{label}"),
                        "response": "accept",
                        "repo_choice": "confirm",
                    }),
                    "desktop",
                )
                .unwrap();

            // 3. Before the workflow resumes, origin disappears or consent is withdrawn.
            *forge.check.lock().unwrap() = after_answer;

            // 4. Gate must reject rather than returning Stage::Ready.
            let stage2 = wf.repo_confirm_gate(&reloaded).unwrap();
            assert!(
                matches!(stage2, Stage::Stop(Step::Rejected { .. })),
                "{label}: stale confirmation must be rejected"
            );
        }

        // Also verify that after confirming `acme/app`, `repo_confirm_expected` is retained so
        // if a subsequent test-command wait pauses and `origin` disappears, re-entering
        // `repo_confirm_gate` rejects `NoTarget`.
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo-persist");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let forge = std::sync::Arc::new(SwitchableForge {
            check: Mutex::new(PushTargetCheck::Confirmed("acme/app".into())),
        });
        let mut cfg = crate::service::WorkflowsConfig::new(
            dir.path().join("wf"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.ports.forge = forge.clone();
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();
        let wf_id = "wf-expected-retained";
        let now = wf.now();
        wf.tx(|tx| {
            tx.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id, project_id,
                    correlation_id, status, stage_index, generation, dry_run, params, graph, accepted, outputs,
                    occurrence_id, created_at, updated_at)
                 VALUES (?1, 'adl.coding', '1', 'iss-1', 'proj-1', 'corr-1', 'running', 0, 1, 0, ?2, '[]', '{}', '{}', NULL, ?3, ?3)",
                params![
                    wf_id,
                    json!({"repo_path": repo_dir.to_string_lossy()}).to_string(),
                    now,
                ],
            )?;
            Ok(())
        })
        .unwrap();
        let row = wf.read(|c| crate::engine::load_workflow(c, wf_id)).unwrap();
        assert!(matches!(
            wf.repo_confirm_gate(&row).unwrap(),
            Stage::Updated
        ));
        let with_expected = wf.read(|c| crate::engine::load_workflow(c, wf_id)).unwrap();
        assert_eq!(
            with_expected.outputs.get("repo_confirm_expected"),
            Some(&json!("acme/app"))
        );
        *forge.check.lock().unwrap() = PushTargetCheck::NoTarget;
        assert!(matches!(
            wf.repo_confirm_gate(&with_expected).unwrap(),
            Stage::Stop(Step::Rejected { .. })
        ));
        assert!(!wf.cloud_repo_confirm_ready(&with_expected, None).unwrap());
    }
}
