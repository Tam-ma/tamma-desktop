//! Worktree dependency gating for workflow steps:
//!
//! * Re-checks the lockfile SHA-256 at the start of every step. If it changed while deps are
//!   cloned or linked, drops the link/clone and takes the install path.
//! * A pending dependency install blocks **only** test and run steps ([`StepClass::TestOrRun`]);
//!   research, planning, design, review and editing steps ([`StepClass::NonExec`]) never wait on it.
//! * When an install requires human approval (e.g. `deps.install.scripts` or `deps.change` at 85,
//!   or `deps.install.locked` at 50 when the dial is lower), one card covers the whole install
//!   and shows how many packages have install scripts. No paths or package names enter events.

use serde_json::json;
use tamma_git::{DepsAction, DepsOutcome, DepsRecord};

use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::service::Workflows;
use crate::tasks::{create_task, get_bookmark, open_bookmark, Gate, NewTask};

/// Durable bookmark gate name for worktree dependency install approvals.
pub const GATE: &str = "deps_install";

/// Whether a workflow step executes the project's tests/tools or only reads/plans/edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepClass {
    /// Research, triage, planning, design, review, or editing: never blocked by a pending install.
    NonExec,
    /// Running tests, linters, previews, or project executables: blocks while an install is pending.
    TestOrRun,
}

/// Outcome of checking worktree dependencies before a step runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsGate {
    /// Step may run now.
    Proceed,
    /// Step is paused waiting for a person to approve or decline the dependency install card.
    Wait {
        task_id: String,
        bookmark_id: String,
    },
    /// Person declined the dependency install.
    Declined,
    /// Dependency install failed.
    Failed(String),
}

impl DepsGate {
    /// Converts a non-proceeding gate outcome into an engine [`Step`].
    pub(crate) fn into_blocking_step(self) -> Result<Option<Step>> {
        match self {
            DepsGate::Proceed => Ok(None),
            DepsGate::Wait { bookmark_id, .. } => Ok(Some(Step::Waiting {
                bookmark_id,
                kind: "action".into(),
            })),
            DepsGate::Declined => Ok(Some(Step::Rejected {
                reason: "Dependency install was declined.".into(),
            })),
            DepsGate::Failed(msg) => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "IMPLEMENT.DEPS.FAILED",
                msg,
            )),
        }
    }
}

/// Plain-English copy for the single dependency install approval card: `(title, summary, reason)`.
/// Never includes file paths, commands, or package names; shows how many packages have scripts.
pub fn install_card_copy(deps: &DepsRecord) -> (String, String, String) {
    let eco = deps.ecosystem.as_str();
    let action_id = deps
        .action_id
        .as_deref()
        .unwrap_or(DepsAction::InstallScripts.action_id());
    let title = match action_id {
        "deps.change" => "Install changed project dependencies".to_owned(),
        "deps.install.scripts" => "Install dependencies with build scripts".to_owned(),
        _ => "Install locked project dependencies".to_owned(),
    };
    let summary = if deps.script_packages > 0 {
        let noun = if deps.script_packages == 1 {
            "package has"
        } else {
            "packages have"
        };
        format!(
            "This worktree needs a fresh {eco} dependency install. {} {noun} install scripts or native builds. One approval covers the whole install.",
            deps.script_packages
        )
    } else if deps.project_config_escalation {
        format!(
            "This worktree needs a fresh {eco} dependency install, and the project config sets a custom registry or script option. One approval covers the whole install."
        )
    } else if action_id == "deps.change" {
        format!(
            "This run changed the project's {eco} dependencies. One approval covers installing the updated lockfile."
        )
    } else {
        format!(
            "This worktree needs a locked {eco} dependency install with scripts turned off. One approval covers the whole install."
        )
    };
    let reason = if deps.script_packages > 0 {
        format!(
            "{} package(s) run install scripts or native builds.",
            deps.script_packages
        )
    } else if deps.project_config_escalation {
        "Project config sets a custom registry or script setting.".to_owned()
    } else if action_id == "deps.change" {
        "The run added or upgraded project dependencies.".to_owned()
    } else {
        "Locked dependency install exceeds the current automation level.".to_owned()
    };
    (title, summary, reason)
}

/// Ensures an agent, Tamma itself, or a schedule never answers a dependency install approval card.
pub(crate) fn check_human_answer(
    conn: &rusqlite::Connection,
    bookmark_id: &str,
    principal: &str,
) -> Result<()> {
    let Some(bm) = get_bookmark(conn, bookmark_id)? else {
        return Ok(());
    };
    if bm.gate != GATE {
        return Ok(());
    }
    if crate::requirements::driver::is_agent_principal(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "DEPS.HUMAN_REQUIRED",
            "Only a person can approve or decline dependency installs.",
        ));
    }
    Ok(())
}

impl Workflows {
    /// Re-checks the worktree's lockfile hash at the start of a step and gates test/run steps
    /// when a dependency install is pending.
    ///
    /// - Always re-checks the lockfile SHA-256 first (dropping any cloned/linked deps and taking
    ///   the install path if the lockfile changed mid-run).
    /// - Never blocks [`StepClass::NonExec`] steps.
    /// - Blocks [`StepClass::TestOrRun`] steps until a pending install finishes or is approved.
    pub fn before_step_deps_check(
        &self,
        wf: &WorkflowRow,
        worktree_id: &str,
        step_class: StepClass,
    ) -> Result<DepsGate> {
        let Some(ws) = &self.cfg.ports.workspace else {
            return Ok(DepsGate::Proceed);
        };
        let git_err = |e: tamma_git::GitError| {
            WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "IMPLEMENT.DEPS.FAILED",
                e.to_string(),
            )
        };

        // 1. Always re-check the lockfile hash at the start of each step.
        let _ = ws.recheck_deps(worktree_id).map_err(git_err)?;

        // 2. Non-test / non-run steps are NEVER blocked by a pending install.
        if step_class == StepClass::NonExec {
            return Ok(DepsGate::Proceed);
        }

        // 3. Test and run steps block while a dependency install is pending.
        let rec = ws.get(worktree_id).map_err(git_err)?;
        let Some(mut deps) = rec.deps else {
            return Ok(DepsGate::Proceed);
        };
        match deps.outcome {
            DepsOutcome::Ready | DepsOutcome::NotNeeded | DepsOutcome::None => {
                return Ok(DepsGate::Proceed);
            }
            DepsOutcome::Skipped => return Ok(DepsGate::Declined),
            DepsOutcome::Failed => {
                return Ok(DepsGate::Failed(
                    "Worktree dependency install failed.".into(),
                ));
            }
            DepsOutcome::Pending => {}
        }

        // If an auto-allowed background install is already running, wait for it to finish.
        if deps.pending_reason.as_deref() == Some("installing") {
            let outcome = ws
                .wait_for_pending_deps_install(worktree_id, tamma_git::setup::SETUP_TIMEOUT)
                .map_err(git_err)?;
            match outcome {
                DepsOutcome::Ready | DepsOutcome::NotNeeded | DepsOutcome::None => {
                    return Ok(DepsGate::Proceed);
                }
                DepsOutcome::Skipped => return Ok(DepsGate::Declined),
                DepsOutcome::Failed => {
                    return Ok(DepsGate::Failed(
                        "Worktree dependency install failed.".into(),
                    ));
                }
                DepsOutcome::Pending => {
                    deps = ws.get(worktree_id).map_err(git_err)?.deps.unwrap_or(deps);
                }
            }
        }

        // If the effective dial now covers this install action's level, run it directly.
        let level = deps
            .action_level
            .unwrap_or_else(|| DepsAction::InstallScripts.level());
        if self.effective_dial() >= level {
            let done = ws.run_deps_install(worktree_id).map_err(git_err)?;
            return match done.outcome {
                DepsOutcome::Ready | DepsOutcome::NotNeeded | DepsOutcome::None => {
                    Ok(DepsGate::Proceed)
                }
                DepsOutcome::Skipped => Ok(DepsGate::Declined),
                _ => Ok(DepsGate::Failed(
                    "Worktree dependency install failed.".into(),
                )),
            };
        }

        // Otherwise, gate on one human approval card covering the whole install.
        let subject_rev = deps
            .lockfile_sha256
            .as_deref()
            .unwrap_or("lockfile")
            .chars()
            .take(32)
            .collect::<String>();
        let now = self.now();
        let gate_state = self.tx(|tx| {
            let gate = Gate {
                workflow_id: &wf.workflow_id,
                generation: wf.generation,
                gate: GATE,
                subject_id: worktree_id,
                subject_revision: &subject_rev,
                attempt: 1,
            };
            let action_id = deps
                .action_id
                .clone()
                .unwrap_or_else(|| DepsAction::InstallScripts.action_id().to_owned());
            let request = json!({
                "kind": GATE,
                "ecosystem": deps.ecosystem,
                "action_id": action_id,
                "action_level": level,
                "script_packages": deps.script_packages,
                "project_config_escalation": deps.project_config_escalation,
            });
            let (bm, _) = open_bookmark(tx, &gate, &request, "deps-install/v1", &now)?;
            if let Some(resp) = &bm.response {
                let decision = resp["decision"].as_str().unwrap_or("reject").to_owned();
                return Ok((Some(decision), bm.bookmark_id, String::new()));
            }
            let (title, summary, reason) = install_card_copy(&deps);
            let task = create_task(
                tx,
                &bm.bookmark_id,
                &NewTask {
                    kind: "action",
                    workflow_id: wf.workflow_id.clone(),
                    issue_id: wf.issue_id.clone(),
                    project_id: wf.project_id.clone(),
                    title,
                    summary,
                    subject: json!({
                        "kind": GATE,
                        "ecosystem": deps.ecosystem,
                        "action_id": action_id,
                        "action_level": level,
                        "script_packages": deps.script_packages,
                        "project_config_escalation": deps.project_config_escalation,
                    }),
                    action_key: action_id,
                    reason,
                    always_escalate: false,
                },
                &now,
            )?;
            Ok((None, bm.bookmark_id, task.task_id))
        })?;

        match gate_state {
            (Some(decision), _, _) if decision == "accept" => {
                let done = ws.run_deps_install(worktree_id).map_err(git_err)?;
                match done.outcome {
                    DepsOutcome::Ready | DepsOutcome::NotNeeded | DepsOutcome::None => {
                        Ok(DepsGate::Proceed)
                    }
                    DepsOutcome::Skipped => Ok(DepsGate::Declined),
                    _ => Ok(DepsGate::Failed(
                        "Worktree dependency install failed.".into(),
                    )),
                }
            }
            (Some(_), _, _) => {
                let _ = ws.mark_deps_skipped(worktree_id);
                Ok(DepsGate::Declined)
            }
            (None, bookmark_id, task_id) => Ok(DepsGate::Wait {
                task_id,
                bookmark_id,
            }),
        }
    }
}
