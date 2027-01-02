//! Worktree dependency gating for workflow steps:
//!
//! * Re-checks the lockfile SHA-256 at the start of every step. If it changed while deps are
//!   cloned or linked, drops the link/clone and takes the install path.
//! * A pending dependency install blocks **only** test and run steps ([`StepClass::TestOrRun`]);
//!   research, planning, design, review and editing steps ([`StepClass::NonExec`]) never wait on it.
//! * When an install requires human approval (e.g. `deps.install.scripts` or `deps.change` at 85,
//!   or `deps.install.locked` at 50 when the dial is lower), one card covers the whole install
//!   and shows how many packages have install scripts. No paths or package names enter events.

use std::path::Path;

use serde_json::json;
use sha2::{Digest, Sha256};
use tamma_git::install_proxy::{BlockedInstallHost, BlockedReason};
use tamma_git::{DepsAction, DepsInstallRun, DepsMode, DepsOutcome, DepsRecord};

use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::governance::Decision;
use crate::install_hosts::DEFAULT_INSTALL_HOST_SCOPE;
use crate::service::Workflows;
use crate::tasks::{
    create_task, get_bookmark, open_bookmark, Gate, NewTask, LOCAL_BLOCKED_HOSTS,
    LOCAL_DEFAULT_HOST_SCOPE, LOCAL_SUMMARY, LOCAL_UPSTREAM_PROXY_DETECTED,
};

/// Durable bookmark gate name for worktree dependency install approvals.
pub const GATE: &str = "deps_install";
/// Durable bookmark gate name when a sandboxed dependency install was blocked from reaching one
/// or more hosts by Tamma's per-install proxy (computer-only approval to allow specific host(s)
/// and retry inside the sandbox, or as a secondary option run without protection).
pub const GATE_BLOCKED: &str = "deps_install_blocked";
/// Durable bookmark gate name when a locked dependency install fails and offers a computer-only unconfined retry.
pub const GATE_UNCONFINED: &str = "deps_install_unconfined";

/// Whether a workflow step executes the project's tests/tools or only reads/plans/edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepClass {
    /// Research, triage, planning, design, review, or editing: never blocked by a pending install.
    NonExec,
    /// Running tests, linters, previews, or project executables: blocks while an install is pending.
    TestOrRun,
}

/// The gate once an install the policy allowed (or the person approved) has run: the step
/// proceeds when there is nothing left to install (installed, not needed, no lockfile to install
/// from, or no dependencies at all), stops as declined when it was skipped, and fails otherwise.
fn gate_after_install(outcome: DepsOutcome) -> DepsGate {
    match outcome {
        DepsOutcome::Ready
        | DepsOutcome::NotNeeded
        | DepsOutcome::NoLockfile
        | DepsOutcome::None => DepsGate::Proceed,
        DepsOutcome::Skipped => DepsGate::Declined,
        DepsOutcome::Failed | DepsOutcome::Pending => {
            DepsGate::Failed("Worktree dependency install failed.".into())
        }
    }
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
    /// The workflow run was cancelled while checking or waiting for dependencies.
    Cancelled,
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
            DepsGate::Cancelled => Ok(Some(Step::Rejected {
                reason: "cancelled by person".into(),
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

/// Ensures an agent, Tamma itself, or a schedule never answers a dependency install approval card,
/// and that approvals (`accept`) come from Tamma Desktop on the computer rather than a paired phone.
/// A paired phone can still decline (`reject`) or ask for a change (`request_revision`).
pub(crate) fn check_human_answer(
    conn: &rusqlite::Connection,
    bookmark_id: &str,
    response: crate::tasks::TaskResponse,
    principal: &str,
) -> Result<()> {
    let Some(bm) = get_bookmark(conn, bookmark_id)? else {
        return Ok(());
    };
    if bm.gate != GATE && bm.gate != GATE_UNCONFINED && bm.gate != GATE_BLOCKED {
        return Ok(());
    }
    if crate::requirements::driver::is_agent_principal(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "DEPS.HUMAN_REQUIRED",
            "Only a person can approve or decline dependency installs.",
        ));
    }
    if response == crate::tasks::TaskResponse::Accept
        && crate::done_gates::is_paired_device_principal(principal)
    {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            crate::done_gates::APPROVAL_COMPUTER_ONLY,
            "Approve package installs in Tamma Desktop on the computer where this run is running. From your phone you can decline, stop the run, or ask for a change.",
        ));
    }
    Ok(())
}

impl Workflows {
    /// Re-checks the worktree's lockfile, manifest, and ecosystem config/hook hashes at the start
    /// of a step and gates test/run steps when a dependency install is pending or failed.
    ///
    /// - Always re-checks all dependency inputs first (dropping any cloned/linked deps and taking
    ///   the install path if inputs changed mid-run; failing closed if cleanup fails).
    /// - Never blocks [`StepClass::NonExec`] steps on a pending install.
    /// - Blocks [`StepClass::TestOrRun`] steps until a pending install finishes or is approved,
    ///   routing automatic decisions through the full policy resolver (honoring per-action/group
    ///   overrides and floors) and binding approvals to the full plan digest.
    pub fn before_step_deps_check(
        &self,
        wf: &WorkflowRow,
        worktree_id: &str,
        step_class: StepClass,
    ) -> Result<DepsGate> {
        let Some(ws) = &self.cfg.ports.workspace else {
            return Ok(DepsGate::Proceed);
        };
        let git_err = |e| WorkflowError::from_git_step("IMPLEMENT.DEPS.FAILED", e);

        // 1. Always re-check lockfile, manifest, and config hashes at the start of each step.
        let _ = ws.recheck_deps(worktree_id).map_err(git_err)?;

        // 2. Non-test / non-run steps are NEVER blocked by a pending install.
        if step_class == StepClass::NonExec {
            return Ok(DepsGate::Proceed);
        }

        // 3. Test and run steps block while a dependency install is pending, failed, or unsafe.
        let rec = ws.get(worktree_id).map_err(git_err)?;
        let Some(mut deps) = rec.deps else {
            return Ok(DepsGate::Proceed);
        };
        if deps.mode == DepsMode::Linked && !ws.deps_sandbox_write_confined() {
            return Ok(DepsGate::Failed(
                "Refusing unsandboxed execution against linked worktree dependencies.".into(),
            ));
        }
        match deps.outcome {
            DepsOutcome::Ready
            | DepsOutcome::NotNeeded
            | DepsOutcome::NoLockfile
            | DepsOutcome::None => {
                return Ok(DepsGate::Proceed);
            }
            DepsOutcome::Skipped => return Ok(DepsGate::Declined),
            DepsOutcome::Failed => {
                // If a locked install failed and we are awaiting/resuming a computer-only
                // blocked-host or unconfined fallback decision, handle it below; otherwise fail closed.
                if !matches!(
                    deps.pending_reason.as_deref(),
                    Some("awaiting_unconfined_approval" | "awaiting_blocked_host_approval")
                ) {
                    return Ok(DepsGate::Failed(
                        "Worktree dependency install failed.".into(),
                    ));
                }
            }
            DepsOutcome::Pending => {}
        }

        self.unless_shutting_down()?;
        let cancelled = self.workflow_cancel_poll(&wf.workflow_id);
        if cancelled() {
            return Ok(DepsGate::Cancelled);
        }

        // If an auto-allowed background install is already running, wait for it to finish
        // (stopping promptly if the run is cancelled or the daemon is shutting down).
        if deps.pending_reason.as_deref() == Some("installing") {
            let outcome = ws
                .wait_for_pending_deps_install_until(
                    worktree_id,
                    tamma_git::setup::SETUP_TIMEOUT,
                    &cancelled,
                )
                .map_err(git_err)?;
            self.unless_shutting_down()?;
            if cancelled() {
                return Ok(DepsGate::Cancelled);
            }
            return match outcome {
                DepsOutcome::Ready
                | DepsOutcome::NotNeeded
                | DepsOutcome::NoLockfile
                | DepsOutcome::None => Ok(DepsGate::Proceed),
                DepsOutcome::Skipped => Ok(DepsGate::Declined),
                DepsOutcome::Failed => Ok(DepsGate::Failed(
                    "Worktree dependency install failed.".into(),
                )),
                DepsOutcome::Pending => Ok(DepsGate::Failed(
                    "Worktree dependency install timed out before completion.".into(),
                )),
            };
        }

        // Evaluate the exact planned action through the full policy resolver (tutorial gate,
        // global dial, per-action/group overrides, and always_escalate floors).
        // Loop at most twice in case live files drift between approval check and execution, so
        // an old approval can never authorize a newly mutated plan.
        for _attempt in 0..2 {
            let action_id = deps
                .action_id
                .clone()
                .unwrap_or_else(|| DepsAction::InstallScripts.action_id().to_owned());
            let level = deps
                .action_level
                .unwrap_or_else(|| DepsAction::InstallScripts.level());
            let Some(plan_digest) = deps.plan_digest.clone() else {
                return Ok(DepsGate::Failed(
                    "Worktree dependency plan digest is missing; refusing to run install.".into(),
                ));
            };

            let sandbox_available = ws.deps_install_sandbox_available();
            let resuming_blocked_hosts = deps.outcome == DepsOutcome::Failed
                && deps.pending_reason.as_deref() == Some("awaiting_blocked_host_approval")
                && !deps.blocked_hosts.is_empty();
            let resuming_unconfined_fallback = deps.outcome == DepsOutcome::Failed
                && deps.pending_reason.as_deref() == Some("awaiting_unconfined_approval");

            if resuming_blocked_hosts {
                return self.gate_blocked_hosts_deps_install(
                    wf,
                    ws,
                    worktree_id,
                    &deps,
                    &action_id,
                    level,
                    &plan_digest,
                    true,
                );
            }

            if resuming_unconfined_fallback {
                return self.gate_unconfined_deps_install(
                    wf,
                    ws,
                    worktree_id,
                    &deps,
                    &action_id,
                    level,
                    &plan_digest,
                    true,
                );
            }

            if !sandbox_available {
                return self.gate_unconfined_deps_install(
                    wf,
                    ws,
                    worktree_id,
                    &deps,
                    &action_id,
                    level,
                    &plan_digest,
                    false,
                );
            }

            let resolved = self.decide_action(&action_id)?;
            match resolved.decision {
                Decision::Automated => {
                    let run_res = ws.run_deps_install_for_plan_cancellable(
                        worktree_id,
                        Some(&plan_digest),
                        &cancelled,
                    );
                    self.unless_shutting_down()?;
                    if cancelled() {
                        return Ok(DepsGate::Cancelled);
                    }
                    match run_res.map_err(git_err)? {
                        DepsInstallRun::Completed(done) => {
                            if done.outcome == DepsOutcome::Failed {
                                if !done.blocked_hosts.is_empty() {
                                    return self.gate_blocked_hosts_deps_install(
                                        wf,
                                        ws,
                                        worktree_id,
                                        &done,
                                        &action_id,
                                        level,
                                        &plan_digest,
                                        false,
                                    );
                                }
                                let _ = ws.mark_deps_awaiting_unconfined_approval(worktree_id);
                                return self.gate_unconfined_deps_install(
                                    wf,
                                    ws,
                                    worktree_id,
                                    &done,
                                    &action_id,
                                    level,
                                    &plan_digest,
                                    true,
                                );
                            }
                            return Ok(gate_after_install(done.outcome));
                        }
                        DepsInstallRun::PlanChanged(updated) => {
                            // Inputs changed before spawn: re-evaluate policy on the new plan.
                            deps = updated;
                            continue;
                        }
                    }
                }
                Decision::Denied => {
                    let _ = ws.mark_deps_skipped(worktree_id);
                    return Ok(DepsGate::Declined);
                }
                Decision::Human => {}
            }

            // Gate on one human approval card bound to the exact `plan_digest` (which covers
            // lockfile, manifest, all ecosystem configs/hooks, action, level, and argv).
            let subject_rev: String = plan_digest.chars().take(32).collect();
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
                let request = json!({
                    "kind": GATE,
                    "ecosystem": deps.ecosystem,
                    "action_id": action_id,
                    "action_level": level,
                    "plan_digest": plan_digest,
                    "script_packages": deps.script_packages,
                    "project_config_escalation": deps.project_config_escalation,
                });
                let (bm, _) = open_bookmark(tx, &gate, &request, "deps-install/v2", &now)?;
                if let Some(resp) = &bm.response {
                    let decision = resp["decision"].as_str().unwrap_or("reject").to_owned();
                    return Ok((Some(decision), bm.bookmark_id, String::new()));
                }
                let (title, mut summary, reason) = install_card_copy(&deps);
                if ws.deps_install_sandbox_available() {
                    summary.push_str(
                        " Runs in a sandbox: writes stay in this copy and its scratch folder; personal files, tokens, Docker, localhost, local network, and unapproved sites are blocked (only approved package sites are reachable through Tamma's proxy).",
                    );
                }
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
                            "plan_digest": plan_digest,
                            "script_packages": deps.script_packages,
                            "project_config_escalation": deps.project_config_escalation,
                        }),
                        action_key: action_id.clone(),
                        reason,
                        always_escalate: resolved.always_escalate,
                    },
                    &now,
                )?;
                Ok((None, bm.bookmark_id, task.task_id))
            })?;

            match gate_state {
                (Some(decision), _, _) if decision == "accept" => {
                    let run_res = ws.run_deps_install_for_plan_cancellable(
                        worktree_id,
                        Some(&plan_digest),
                        &cancelled,
                    );
                    self.unless_shutting_down()?;
                    if cancelled() {
                        return Ok(DepsGate::Cancelled);
                    }
                    match run_res.map_err(git_err)? {
                        DepsInstallRun::Completed(done) => {
                            if done.outcome == DepsOutcome::Failed {
                                if !done.blocked_hosts.is_empty() {
                                    return self.gate_blocked_hosts_deps_install(
                                        wf,
                                        ws,
                                        worktree_id,
                                        &done,
                                        &action_id,
                                        level,
                                        &plan_digest,
                                        false,
                                    );
                                }
                                let _ = ws.mark_deps_awaiting_unconfined_approval(worktree_id);
                                return self.gate_unconfined_deps_install(
                                    wf,
                                    ws,
                                    worktree_id,
                                    &done,
                                    &action_id,
                                    level,
                                    &plan_digest,
                                    true,
                                );
                            }
                            return Ok(gate_after_install(done.outcome));
                        }
                        DepsInstallRun::PlanChanged(updated) => {
                            // Live files changed after the human approved the earlier plan:
                            // NEVER run the new plan under the old approval; open a new card.
                            deps = updated;
                            continue;
                        }
                    }
                }
                (Some(_), _, _) => {
                    let _ = ws.mark_deps_skipped(worktree_id);
                    return Ok(DepsGate::Declined);
                }
                (None, bookmark_id, task_id) => {
                    return Ok(DepsGate::Wait {
                        task_id,
                        bookmark_id,
                    });
                }
            }
        }

        Ok(DepsGate::Failed(
            "Worktree dependency inputs kept changing during approval; aborting install.".into(),
        ))
    }

    /// Computer-only approval gate when Tamma's per-install proxy blocked one or more hosts.
    ///
    /// - Primary action on Desktop: allow one or more blocked host(s) and retry once inside the
    ///   sandbox (`allow_consume_retry = true` only when resuming from a pending blocked-host wait;
    ///   one answer covers at most one retry, never an endless loop).
    /// - Secondary (less prominent) action: route to the existing unconfined approval card
    ///   (`GATE_UNCONFINED`) with its files-and-tokens warning and confirmation tick box.
    /// - Hostnames stay strictly local (`LOCAL_SUMMARY` + `LOCAL_BLOCKED_HOSTS`, stripped from
    ///   events and remote/phone inbox reads).
    /// - Never auto-approved by dial, agent, Lawh, or paired phone (`computer_only: true`,
    ///   `always_escalate: true`).
    #[allow(clippy::too_many_arguments)]
    fn gate_blocked_hosts_deps_install(
        &self,
        wf: &WorkflowRow,
        ws: &tamma_git::Workspace,
        worktree_id: &str,
        deps: &DepsRecord,
        action_id: &str,
        level: u8,
        plan_digest: &str,
        allow_consume_retry: bool,
    ) -> Result<DepsGate> {
        let git_err = |e| WorkflowError::from_git_step("IMPLEMENT.DEPS.FAILED", e);
        let subject_rev = blocked_hosts_revision(plan_digest, &deps.blocked_hosts);
        let now = self.now();
        let count = deps.blocked_hosts.len();
        let any_allowable = deps.blocked_hosts.iter().any(|b| b.reason.can_user_allow());
        let any_tamma_port = deps
            .blocked_hosts
            .iter()
            .any(|b| b.reason == BlockedReason::TammaPort);
        let title = if any_allowable {
            if count == 1 {
                "Package install blocked from contacting an unapproved site".to_owned()
            } else {
                format!("Package install blocked from contacting {count} sites")
            }
        } else {
            "Package install tried to reach a blocked local address".to_owned()
        };
        // Privacy-safe remote summary: never names hosts or paths.
        let summary = format!(
            "The sandboxed {} dependency install stopped because it tried to contact {} unapproved site(s). Review the site(s) in Tamma Desktop on this computer before allowing or retrying.",
            deps.ecosystem.as_str(),
            count
        );
        let local_summary = format_blocked_hosts_local_summary(
            deps.ecosystem.as_str(),
            &deps.blocked_hosts,
            deps.upstream_proxy_detected,
        );
        let blocked_json: Vec<serde_json::Value> = deps
            .blocked_hosts
            .iter()
            .map(|b| {
                json!({
                    "host": b.host,
                    "port": b.port,
                    "reason": b.reason.code(),
                    "can_allow": b.reason.can_user_allow(),
                    "requester": b.requester,
                })
            })
            .collect();
        let reason = if any_allowable {
            "Package install tried to contact a site not on the approved package sites list."
                .to_owned()
        } else if any_tamma_port {
            "Package install tried to contact one of Tamma's own local ports.".to_owned()
        } else {
            "Package install tried to contact a local, link-local, metadata, or reserved address that cannot be allowed.".to_owned()
        };

        let (attempt, gate_state) = self.tx(|tx| {
            let attempt = blocked_hosts_attempt(
                tx,
                &wf.workflow_id,
                wf.generation,
                worktree_id,
                &subject_rev,
                &wf.project_id,
                &deps.blocked_hosts,
            )?;
            let gate = Gate {
                workflow_id: &wf.workflow_id,
                generation: wf.generation,
                gate: GATE_BLOCKED,
                subject_id: worktree_id,
                subject_revision: &subject_rev,
                attempt,
            };
            let request = json!({
                "kind": GATE_BLOCKED,
                "ecosystem": deps.ecosystem,
                "action_id": action_id,
                "action_level": level,
                "plan_digest": plan_digest,
                "blocked_count": count,
                "computer_only": true,
            });
            let (bm, _) = open_bookmark(tx, &gate, &request, "deps-install-blocked/v1", &now)?;
            if let Some(resp) = &bm.response {
                let decision = resp["decision"].as_str().unwrap_or("reject").to_owned();
                let action = resp["action"].as_str().map(str::to_owned);
                return Ok((
                    attempt,
                    (Some((decision, action)), bm.bookmark_id, String::new()),
                ));
            }
            // Supersede any earlier pending blocked-host card for this worktree (for example,
            // when a site is removed in Settings while an older attempt's card is still waiting)
            // so the inbox never keeps a stale card whose answer would be ignored.
            close_superseded_blocked_host_cards(
                tx,
                &wf.workflow_id,
                wf.generation,
                worktree_id,
                &bm.bookmark_id,
                &now,
            )?;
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
                        "kind": GATE_BLOCKED,
                        "ecosystem": deps.ecosystem,
                        "action_id": action_id,
                        "action_level": level,
                        "plan_digest": plan_digest,
                        "blocked_count": count,
                        "computer_only": true,
                        LOCAL_SUMMARY: local_summary,
                        LOCAL_BLOCKED_HOSTS: blocked_json,
                        LOCAL_DEFAULT_HOST_SCOPE: DEFAULT_INSTALL_HOST_SCOPE.as_str(),
                        LOCAL_UPSTREAM_PROXY_DETECTED: deps.upstream_proxy_detected,
                    }),
                    action_key: action_id.to_owned(),
                    reason,
                    always_escalate: true,
                },
                &now,
            )?;
            Ok((attempt, (None, bm.bookmark_id, task.task_id)))
        })?;

        match gate_state {
            (Some((decision, action)), bm_id, _) if decision == "accept" => {
                if !allow_consume_retry {
                    // Never automatically re-run on a previously consumed accept (e.g., if a
                    // retry oscillates back to an already-answered blocked set).
                    return Ok(DepsGate::Failed(format_still_blocked_message(
                        &deps.blocked_hosts,
                    )));
                }
                if matches!(
                    action.as_deref(),
                    Some("offer_unconfined" | "run_unconfined")
                ) {
                    // Always route through the existing unconfined card (files-and-tokens warning
                    // + explicit confirmation checkbox) rather than running unconfined directly.
                    let _ = ws.mark_deps_awaiting_unconfined_approval(worktree_id);
                    return self.gate_unconfined_deps_install(
                        wf,
                        ws,
                        worktree_id,
                        deps,
                        action_id,
                        level,
                        plan_digest,
                        true,
                    );
                }
                // Person allowed one or more blocked host(s): retry ONCE inside the sandbox.
                let cancelled = self.workflow_cancel_poll(&wf.workflow_id);
                let run_res = ws.run_deps_install_for_plan_cancellable(
                    worktree_id,
                    Some(plan_digest),
                    &cancelled,
                );
                if let Err(shutdown_err) = self.unless_shutting_down() {
                    let completed_ready = matches!(
                        &run_res,
                        Ok(DepsInstallRun::Completed(d)) if d.outcome == DepsOutcome::Ready
                    );
                    if !completed_ready {
                        // The app closed mid-retry: mark this bookmark as interrupted by shutdown
                        // and keep `awaiting_blocked_host_approval`, so reopening offers the card
                        // again instead of treating the retry as used up or silently re-running.
                        let _ = self.tx(|tx| {
                            mark_bookmark_interrupted_by_shutdown(tx, &wf.workflow_id, &bm_id)
                        });
                        let _ = ws.mark_deps_awaiting_blocked_host_approval(
                            worktree_id,
                            deps.blocked_hosts.clone(),
                            deps.upstream_proxy_detected,
                        );
                    }
                    return Err(shutdown_err);
                }
                if cancelled() {
                    return Ok(DepsGate::Cancelled);
                }
                match run_res.map_err(git_err)? {
                    DepsInstallRun::Completed(done) => {
                        if done.outcome == DepsOutcome::Failed {
                            if !done.blocked_hosts.is_empty() {
                                let new_rev =
                                    blocked_hosts_revision(plan_digest, &done.blocked_hosts);
                                let new_attempt = self.read(|c| {
                                    blocked_hosts_attempt(
                                        c,
                                        &wf.workflow_id,
                                        wf.generation,
                                        worktree_id,
                                        &new_rev,
                                        &wf.project_id,
                                        &done.blocked_hosts,
                                    )
                                })?;
                                if new_rev == subject_rev && new_attempt == attempt {
                                    // Same blocked set after retry (and no host was revoked in
                                    // Settings): stop with a clear message and no automatic loop.
                                    return Ok(DepsGate::Failed(format_still_blocked_message(
                                        &done.blocked_hosts,
                                    )));
                                }
                                // Either a different blocked set appeared or a host was revoked in
                                // Settings: open a fresh card (but never auto-consume an
                                // already-answered bookmark).
                                return self.gate_blocked_hosts_deps_install(
                                    wf,
                                    ws,
                                    worktree_id,
                                    &done,
                                    action_id,
                                    level,
                                    plan_digest,
                                    false,
                                );
                            }
                            let _ = ws.mark_deps_awaiting_unconfined_approval(worktree_id);
                            return self.gate_unconfined_deps_install(
                                wf,
                                ws,
                                worktree_id,
                                &done,
                                action_id,
                                level,
                                plan_digest,
                                true,
                            );
                        }
                        Ok(gate_after_install(done.outcome))
                    }
                    DepsInstallRun::PlanChanged(_) => Ok(DepsGate::Failed(
                        "Worktree dependency inputs changed before retrying install; aborting."
                            .into(),
                    )),
                }
            }
            (Some(_), _, _) => {
                let _ = ws.mark_deps_skipped(worktree_id);
                Ok(DepsGate::Declined)
            }
            (None, bookmark_id, task_id) => {
                let _ = ws.mark_deps_awaiting_blocked_host_approval(
                    worktree_id,
                    deps.blocked_hosts.clone(),
                    deps.upstream_proxy_detected,
                );
                Ok(DepsGate::Wait {
                    task_id,
                    bookmark_id,
                })
            }
        }
    }

    /// Non-blocking computer-only approval gate for running one dependency install without the
    /// sandbox lock (either because no install sandbox is available on this host, or because a
    /// locked install failed and may need a private registry token or personal setting).
    ///
    /// Sets `subject["computer_only"] = true` and `always_escalate = true`, so `tasks.rs` rejects
    /// paired phones (`APPROVAL.COMPUTER_ONLY`), Lawh (`APPROVAL.COMPUTER_ONLY`), and Orchestrator
    /// / agent principals (`COMPLETION.OVERRIDE.PERSON_ONLY`).
    #[allow(clippy::too_many_arguments)]
    fn gate_unconfined_deps_install(
        &self,
        wf: &WorkflowRow,
        ws: &tamma_git::Workspace,
        worktree_id: &str,
        deps: &DepsRecord,
        action_id: &str,
        level: u8,
        plan_digest: &str,
        failed_locked: bool,
    ) -> Result<DepsGate> {
        let git_err = |e| WorkflowError::from_git_step("IMPLEMENT.DEPS.FAILED", e);
        let gate_name = if failed_locked { GATE_UNCONFINED } else { GATE };
        let subject_rev: String = plan_digest.chars().take(32).collect();
        let now = self.now();
        let cmd_text = if deps.planned_argv.is_empty() {
            deps.ecosystem.as_str().to_owned()
        } else {
            deps.planned_argv.join(" ")
        };
        let folder = ws
            .get(worktree_id)
            .map(|r| r.worktree_path.display().to_string())
            .unwrap_or_else(|_| worktree_id.to_owned());
        let (base_title, base_summary, base_reason) = install_card_copy(deps);
        let upstream_note = if deps.upstream_proxy_detected {
            "\nNote: Your computer has an outbound proxy configured (HTTPS_PROXY/HTTP_PROXY), and direct connections from Tamma's install proxy failed. Tamma's install proxy does not chain through a company outbound proxy yet."
        } else {
            ""
        };
        let (title, summary, local_summary, reason) = if failed_locked {
            (
                "Allow this dependency install without the sandbox lock?".to_owned(),
                "The locked dependency install failed (for example, it may need a private registry token or personal setting). Approve on the computer to run this one install without the sandbox lock; install scripts will be able to read your files and tokens.".to_owned(),
                format!(
                    "The locked dependency install failed (for example, it may need a private registry token or personal setting). Allow this one install to run without the sandbox lock on this computer? Install scripts will be able to read your files and tokens.{upstream_note}\nCommand: {cmd_text}\nFolder: {folder}"
                ),
                "Locked dependency install failed; computer-only approval required to retry without the sandbox lock.".to_owned(),
            )
        } else {
            (
                base_title,
                format!(
                    "{base_summary} Dependency installs are not locked to the project copy on this computer; approve on the computer to run this one install without the sandbox lock (install scripts will be able to read your files and tokens)."
                ),
                format!(
                    "{base_summary} Dependency installs are not locked to the project copy on this computer; install scripts will be able to read your files and tokens.\nCommand: {cmd_text}\nFolder: {folder}"
                ),
                format!(
                    "{base_reason} Computer-only approval required because the install sandbox is unavailable."
                ),
            )
        };
        let gate_state = self.tx(|tx| {
            let gate = Gate {
                workflow_id: &wf.workflow_id,
                generation: wf.generation,
                gate: gate_name,
                subject_id: worktree_id,
                subject_revision: &subject_rev,
                attempt: 1,
            };
            let request = json!({
                "kind": gate_name,
                "ecosystem": deps.ecosystem,
                "action_id": action_id,
                "action_level": level,
                "plan_digest": plan_digest,
                "script_packages": deps.script_packages,
                "project_config_escalation": deps.project_config_escalation,
                "computer_only": true,
                "unconfined_fallback": failed_locked,
            });
            let (bm, _) = open_bookmark(tx, &gate, &request, "deps-install/v2", &now)?;
            if let Some(resp) = &bm.response {
                let decision = resp["decision"].as_str().unwrap_or("reject").to_owned();
                return Ok((Some(decision), bm.bookmark_id, String::new()));
            }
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
                        "kind": gate_name,
                        "ecosystem": deps.ecosystem,
                        "action_id": action_id,
                        "action_level": level,
                        "plan_digest": plan_digest,
                        "script_packages": deps.script_packages,
                        "project_config_escalation": deps.project_config_escalation,
                        "computer_only": true,
                        "unconfined_fallback": failed_locked,
                        crate::tasks::LOCAL_SUMMARY: local_summary,
                    }),
                    action_key: action_id.to_owned(),
                    reason,
                    always_escalate: true,
                },
                &now,
            )?;
            Ok((None, bm.bookmark_id, task.task_id))
        })?;

        match gate_state {
            (Some(decision), _, _) if decision == "accept" => {
                let cancelled = self.workflow_cancel_poll(&wf.workflow_id);
                let run_res = ws.run_deps_install_for_plan_unconfined_cancellable(
                    worktree_id,
                    Some(plan_digest),
                    &cancelled,
                );
                self.unless_shutting_down()?;
                if cancelled() {
                    return Ok(DepsGate::Cancelled);
                }
                match run_res.map_err(git_err)? {
                    DepsInstallRun::Completed(done) => Ok(gate_after_install(done.outcome)),
                    DepsInstallRun::PlanChanged(_) => Ok(DepsGate::Failed(
                        "Worktree dependency inputs changed before unconfined install; aborting."
                            .into(),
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

    /// Fail-closed pre-execution check immediately before running tests, linters, or project
    /// commands in `worktree_id`. Propagates recheck errors, failed/declined installs, timeouts,
    /// pending approvals, and unsafe unsandboxed linked dependencies.
    pub(crate) fn ensure_deps_ready_for_exec(&self, worktree_id: &str) -> Result<()> {
        let Some(ws) = &self.cfg.ports.workspace else {
            return Ok(());
        };
        let git_err = |e| WorkflowError::from_git_step("IMPLEMENT.DEPS.FAILED", e);
        let _ = ws.recheck_deps(worktree_id).map_err(git_err)?;
        let rec = ws.get(worktree_id).map_err(git_err)?;
        let Some(deps) = &rec.deps else {
            return Ok(());
        };
        if deps.mode == DepsMode::Linked && !ws.deps_sandbox_write_confined() {
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "IMPLEMENT.DEPS.UNSAFE_LINK",
                "Refusing unsandboxed execution against linked worktree dependencies.",
            ));
        }
        match deps.outcome {
            DepsOutcome::Ready
            | DepsOutcome::NotNeeded
            | DepsOutcome::NoLockfile
            | DepsOutcome::None => Ok(()),
            DepsOutcome::Failed => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "IMPLEMENT.DEPS.FAILED",
                "Worktree dependency provisioning failed; refusing to run tests.",
            )),
            DepsOutcome::Skipped => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "IMPLEMENT.DEPS.DECLINED",
                "Worktree dependency install was declined; refusing to run tests.",
            )),
            DepsOutcome::Pending => {
                if deps.pending_reason.as_deref() == Some("installing") {
                    let waited = ws
                        .wait_for_pending_deps_install(worktree_id, tamma_git::setup::SETUP_TIMEOUT)
                        .map_err(git_err)?;
                    match waited {
                        DepsOutcome::Ready
                        | DepsOutcome::NotNeeded
                        | DepsOutcome::NoLockfile
                        | DepsOutcome::None => Ok(()),
                        DepsOutcome::Pending => Err(WorkflowError::coded(
                            tamma_core::ErrorCode::Conflict,
                            "IMPLEMENT.DEPS.TIMEOUT",
                            "Worktree dependency install timed out; refusing to run tests.",
                        )),
                        DepsOutcome::Skipped => Err(WorkflowError::coded(
                            tamma_core::ErrorCode::Conflict,
                            "IMPLEMENT.DEPS.DECLINED",
                            "Worktree dependency install was declined; refusing to run tests.",
                        )),
                        DepsOutcome::Failed => Err(WorkflowError::coded(
                            tamma_core::ErrorCode::Conflict,
                            "IMPLEMENT.DEPS.FAILED",
                            "Worktree dependency install failed; refusing to run tests.",
                        )),
                    }
                } else {
                    Err(WorkflowError::coded(
                        tamma_core::ErrorCode::Conflict,
                        "IMPLEMENT.DEPS.PENDING",
                        "Worktree dependencies require install approval before running tests.",
                    ))
                }
            }
        }
    }

    /// Runs [`Self::ensure_deps_ready_for_exec`] when `dir` belongs to a managed worktree.
    pub(crate) fn ensure_deps_ready_for_path(&self, dir: &Path) -> Result<()> {
        let Some(ws) = &self.cfg.ports.workspace else {
            return Ok(());
        };
        if let Some(wt) = ws.worktree_containing(dir) {
            self.ensure_deps_ready_for_exec(&wt.worktree_id)?;
        }
        Ok(())
    }

    /// Standalone pre-execution gate (for devruns without a parent workflow row): re-checks
    /// inputs, auto-runs installs when the policy resolver returns [`Decision::Automated`], and
    /// surfaces an actionable `IMPLEMENT.DEPS.PENDING` error (with closed action/ecosystem/count
    /// metadata) when human approval is required instead of silently deadlocking.
    pub(crate) fn ensure_deps_ready_or_auto_install(&self, worktree_id: &str) -> Result<()> {
        let Some(ws) = &self.cfg.ports.workspace else {
            return Ok(());
        };
        let git_err = |e| WorkflowError::from_git_step("IMPLEMENT.DEPS.FAILED", e);
        let _ = ws.recheck_deps(worktree_id).map_err(git_err)?;
        let rec = ws.get(worktree_id).map_err(git_err)?;
        let Some(mut deps) = rec.deps else {
            return Ok(());
        };
        if deps.outcome == DepsOutcome::Pending
            && deps.pending_reason.as_deref() != Some("installing")
        {
            for _ in 0..2 {
                let action_id = deps
                    .action_id
                    .clone()
                    .unwrap_or_else(|| DepsAction::InstallScripts.action_id().to_owned());
                let level = deps
                    .action_level
                    .unwrap_or_else(|| DepsAction::InstallScripts.level());
                let Some(plan_digest) = deps.plan_digest.clone() else {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::Conflict,
                        "IMPLEMENT.DEPS.FAILED",
                        "Worktree dependency plan digest is missing; refusing to run install.",
                    ));
                };
                if !ws.deps_install_sandbox_available() {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::Conflict,
                        "IMPLEMENT.DEPS.PENDING",
                        format!(
                            "Worktree {} dependency install ({action_id}, level {level}) requires human approval before running tests (install sandbox unavailable; computer-only approval required).",
                            deps.ecosystem.as_str()
                        ),
                    )
                    .with_data(json!({
                        "code": "IMPLEMENT.DEPS.PENDING",
                        "reason": "IMPLEMENT.DEPS.PENDING",
                        "worktree_id": worktree_id,
                        "ecosystem": deps.ecosystem,
                        "action_id": action_id,
                        "action_level": level,
                        "script_packages": deps.script_packages,
                        "project_config_escalation": deps.project_config_escalation,
                        "computer_only": true,
                    })));
                }
                match self.decide_action(&action_id)?.decision {
                    Decision::Automated => {
                        match ws
                            .run_deps_install_for_plan(worktree_id, Some(&plan_digest))
                            .map_err(git_err)?
                        {
                            DepsInstallRun::Completed(_) => break,
                            DepsInstallRun::PlanChanged(updated) => {
                                deps = updated;
                                continue;
                            }
                        }
                    }
                    Decision::Denied => {
                        let _ = ws.mark_deps_skipped(worktree_id);
                        break;
                    }
                    Decision::Human => {
                        return Err(WorkflowError::coded(
                            tamma_core::ErrorCode::Conflict,
                            "IMPLEMENT.DEPS.PENDING",
                            format!(
                                "Worktree {} dependency install ({action_id}, level {level}) requires human approval before running tests.",
                                deps.ecosystem.as_str()
                            ),
                        )
                        .with_data(json!({
                            "code": "IMPLEMENT.DEPS.PENDING",
                            "reason": "IMPLEMENT.DEPS.PENDING",
                            "worktree_id": worktree_id,
                            "ecosystem": deps.ecosystem,
                            "action_id": action_id,
                            "action_level": level,
                            "script_packages": deps.script_packages,
                            "project_config_escalation": deps.project_config_escalation,
                        })));
                    }
                }
            }
        }
        self.ensure_deps_ready_for_exec(worktree_id)
    }
}

/// Closes any earlier open `GATE_BLOCKED` bookmark and cancels its pending task for this
/// `(workflow_id, generation, worktree_id)` other than `keep_bookmark_id`, so removing a site in
/// Settings while an earlier card is waiting never leaves a stale duplicate in the inbox.
fn close_superseded_blocked_host_cards(
    tx: &rusqlite::Connection,
    workflow_id: &str,
    generation: i64,
    worktree_id: &str,
    keep_bookmark_id: &str,
    now: &str,
) -> Result<()> {
    let stale: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT bookmark_id FROM bookmarks
             WHERE workflow_id = ?1 AND generation = ?2 AND gate = ?3
               AND subject_id = ?4 AND bookmark_id <> ?5 AND closed_at IS NULL",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![
                workflow_id,
                generation,
                GATE_BLOCKED,
                worktree_id,
                keep_bookmark_id
            ],
            |r| r.get(0),
        )?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let superseded = json!({"decision": "superseded"});
    for old_bm_id in stale {
        crate::tasks::cancel_task_for_bookmark(tx, &old_bm_id, now)?;
        let _ = crate::tasks::consume_bookmark(tx, &old_bm_id, "superseded", &superseded, now)?;
    }
    Ok(())
}

/// Records on a consumed `GATE_BLOCKED` bookmark that its retry was interrupted by daemon
/// shutdown, so reopening opens a fresh card at the next attempt instead of treating the retry
/// as used up.
fn mark_bookmark_interrupted_by_shutdown(
    tx: &rusqlite::Connection,
    workflow_id: &str,
    bookmark_id: &str,
) -> Result<()> {
    let existing: Option<String> = rusqlite::OptionalExtension::optional(tx.query_row(
        "SELECT response FROM bookmarks WHERE bookmark_id = ?1",
        [bookmark_id],
        |r| r.get(0),
    ))?;
    let mut val = existing
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("interrupted_by_shutdown".into(), json!(true));
    }
    tx.execute(
        "UPDATE bookmarks SET response = ?2 WHERE bookmark_id = ?1",
        rusqlite::params![bookmark_id, serde_json::to_string(&val)?],
    )?;
    crate::events::ev(
        "WORKFLOW.BOOKMARK.CONSUMED",
        json!({
            "workflow_id": workflow_id,
            "status": "interrupted",
            "bookmark_id": bookmark_id,
            "gate": GATE_BLOCKED,
            "consumed_by": "daemon_shutdown",
            "decision": "interrupted_by_shutdown",
        }),
    )
    .tag("workflowId", workflow_id)
    .emit(tx)?;
    Ok(())
}

/// Computes the durable bookmark attempt number for `blocked`. Starts at 1 and increments for
/// each revoked `install_proxy_hosts` entry matching a currently allowlistable blocked `(host, port)`
/// in this project or computer-wide, and for each earlier `GATE_BLOCKED` attempt for this exact
/// revision whose retry was interrupted by daemon shutdown.
fn blocked_hosts_attempt(
    conn: &rusqlite::Connection,
    workflow_id: &str,
    generation: i64,
    worktree_id: &str,
    subject_rev: &str,
    project_id: &str,
    blocked: &[BlockedInstallHost],
) -> Result<i64> {
    let mut revocations: i64 = 0;
    let mut seen: Vec<(&str, u16)> = Vec::new();
    for b in blocked {
        if !b.reason.can_user_allow() {
            continue;
        }
        let key = (b.host.as_str(), b.port);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM install_proxy_hosts
             WHERE revoked_at IS NOT NULL
               AND (scope = 'computer' OR (scope = 'project' AND project_id = ?1))
               AND host = ?2 AND IFNULL(port, 443) = ?3",
            rusqlite::params![project_id, b.host, i64::from(b.port)],
            |r| r.get(0),
        )?;
        revocations = revocations.saturating_add(count);
    }
    let mut stmt = conn.prepare(
        "SELECT response FROM bookmarks
         WHERE workflow_id = ?1 AND generation = ?2 AND gate = ?3
           AND subject_id = ?4 AND subject_revision = ?5 AND response IS NOT NULL",
    )?;
    let responses = stmt.query_map(
        rusqlite::params![
            workflow_id,
            generation,
            GATE_BLOCKED,
            worktree_id,
            subject_rev
        ],
        |r| r.get::<_, String>(0),
    )?;
    let mut interrupted: i64 = 0;
    for raw in responses {
        let raw = raw?;
        if serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("interrupted_by_shutdown")?.as_bool())
            == Some(true)
        {
            interrupted = interrupted.saturating_add(1);
        }
    }
    Ok(1i64.saturating_add(revocations).saturating_add(interrupted))
}

fn blocked_hosts_revision(plan_digest: &str, blocked: &[BlockedInstallHost]) -> String {
    let mut h = Sha256::new();
    h.update(plan_digest.as_bytes());
    h.update(b"\0");
    let mut keys: Vec<String> = blocked
        .iter()
        .map(|b| format!("{}:{}:{}", b.host, b.port, b.reason.code()))
        .collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        h.update(k.as_bytes());
        h.update(b"\n");
    }
    let hex = hex::encode(h.finalize());
    hex.chars().take(32).collect()
}

fn format_still_blocked_message(blocked: &[BlockedInstallHost]) -> String {
    let details: Vec<String> = blocked
        .iter()
        .map(|b| format!("{}:{} ({})", b.host, b.port, b.reason.plain_reason()))
        .collect();
    if details.is_empty() {
        "Dependency install is still blocked after retry.".to_owned()
    } else {
        format!(
            "Dependency install is still blocked from contacting {} after retry.",
            details.join(", ")
        )
    }
}

fn format_blocked_hosts_local_summary(
    ecosystem: &str,
    blocked: &[BlockedInstallHost],
    upstream_proxy_detected: bool,
) -> String {
    let mut lines = vec![format!(
        "The sandboxed {ecosystem} dependency install stopped because Tamma's install proxy blocked these site(s):"
    )];
    for b in blocked {
        let requester = b
            .requester
            .as_deref()
            .map(|r| format!(" (requested by {r})"))
            .unwrap_or_default();
        let why = match b.reason {
            BlockedReason::HostNotAllowed => "not on the approved package sites list",
            BlockedReason::PortNotAllowed => "port is not allowed for this site",
            BlockedReason::PlainHttpNotAllowed => {
                "plain HTTP is not allowed for default package sites"
            }
            BlockedReason::PrivateAddress => {
                "resolved to a private or internal network address (allowing it permits reaching that private address)"
            }
            BlockedReason::UnallowableAddress => {
                "resolved to an address that cannot be allowed (link-local, cloud metadata, reserved, or loopback through an ordinary name)"
            }
            BlockedReason::TammaPort => {
                "points to one of Tamma's own local ports (can never be allowed)"
            }
        };
        lines.push(format!("• {}:{}{requester} — {why}", b.host, b.port));
    }
    lines.push(
        "Warning: allowing a site lets install scripts send data to it over HTTPS. You can manage added sites later in Settings → Automation → Sites and secrets."
            .to_owned(),
    );
    if upstream_proxy_detected {
        lines.push(
            "Note: Your computer has an outbound proxy configured (HTTPS_PROXY/HTTP_PROXY) and direct connections failed. Tamma's install proxy does not chain through a company outbound proxy yet."
                .to_owned(),
        );
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_that_ran_lets_the_step_go_on_only_when_nothing_is_left_to_install() {
        let failed = DepsGate::Failed("Worktree dependency install failed.".into());
        for (outcome, gate) in [
            (DepsOutcome::Ready, DepsGate::Proceed),
            (DepsOutcome::NotNeeded, DepsGate::Proceed),
            // A package.json with dependencies and no lockfile: nothing to install from.
            (DepsOutcome::NoLockfile, DepsGate::Proceed),
            (DepsOutcome::None, DepsGate::Proceed),
            (DepsOutcome::Skipped, DepsGate::Declined),
            (DepsOutcome::Failed, failed.clone()),
            (DepsOutcome::Pending, failed.clone()),
        ] {
            assert_eq!(gate_after_install(outcome), gate, "{}", outcome.as_str());
        }
    }
}
