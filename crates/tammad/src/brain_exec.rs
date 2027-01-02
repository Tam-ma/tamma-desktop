//! The daemon's production [`ExactCallExecutor`] for Tamma AI remote steps.
//!
//! * `provider_turn` — one fenced turn through the [`ProviderHub`] (routing, failover, budget
//!   admission). The Brain's `allowed_tools` / `max_turns` travel as hard restrictions: the
//!   hub routes only to accounts whose driver genuinely enforces them and otherwise fails
//!   closed (`provider_turn.restrictions_unenforced`). The turn is marked `ephemeral`, so
//!   the compiled brief and the model output are kept out of the hub's persisted lineage;
//!   only a SHA-256 digest of the output goes into the receipt. Each step names a role; the
//!   hub resolves it through that role's ranking (never an account named by the service).
//!
//! Verification and delivery run inside a project-managed checkout. Only the immutable,
//! locally verified and approved commit can enter the normal forge effect ledger.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tamma_providers::driver::{ApprovalDecision, ApprovalRequest};
use tamma_workflows::cloud_tests::{TestGuard, TestsBase};
use tamma_workflows::{engine::WorkflowRow, Workflows};

use serde_json::{json, Value};
use tamma_brain_client::protocol::{CanonicalRole, DocumentKind, ExactCall, Role};
use tamma_brain_client::{Artifact, CallOutcome, CallStatus, ExactCallExecutor, StepContext};
use tamma_providers::driver::{valid_tool_name, MAX_ALLOWED_TOOLS};

/// Supported `ExactCall` types executed by [`DaemonExecutor`]. Exported in
/// `crates/tammad/contracts/brain-call-keys.v1.json` so `Tam-ma/flows` pins it per release.
pub const SUPPORTED_CALL_TYPES: &[&str] = &[
    "file_issue",
    "git_action",
    "mcp_tool",
    "provider_turn",
    "tracker_action",
    "verify_gate",
];

/// `ExactCall` types recognized on the wire but currently unsupported (returned with explicit
/// `*.unsupported` reason codes).
pub const UNSUPPORTED_CALL_TYPES: &[&str] = &["done_facts", "hygiene_action", "project_probe"];

/// Supported `ExactCall` types executed by `brain_devruns` for coded `desktop-coding` and
/// `desktop-debug` runs.
pub const SUPPORTED_DEVRUN_CALL_TYPES: &[&str] = &[
    "file_issue",
    "git_action",
    "provider_turn",
    "tracker_action",
    "verify_gate",
];

/// Supported `git_action.action_key` values executed by `brain_devruns` (`desktop-coding` /
/// `desktop-debug`).
pub const SUPPORTED_DEVRUN_GIT_ACTION_KEYS: &[&str] = &["commit", "commit_work_in_progress"];

/// Supported `ExactCall` types executed by `brain_requirements` (`desktop-requirements`).
pub const SUPPORTED_REQUIREMENTS_CALL_TYPES: &[&str] = &["provider_turn"];

/// Supported `tracker_action.action` keys actually executed by Desktop today.
/// Engine 14 `data_calls` keys land in 0.1.71.
pub const SUPPORTED_TRACKER_ACTION_KEYS: &[&str] = &["file_issue"];

/// Supported `git_action.action_key` values handled by [`DaemonExecutor::git_action`].
/// Any other key returns `git_action.unsupported` (never `git_action.requires_approval`).
pub const SUPPORTED_GIT_ACTION_KEYS: &[&str] = &[
    "commit",
    "commit_work_in_progress",
    "diff_stat",
    "merge",
    "open_pull_request",
    "push",
    "status",
    "sync",
];

/// Supported `verify_gate.required_checks` values.
pub const SUPPORTED_VERIFY_GATE_CHECKS: &[&str] = &["build", "lint", "test", "tests"];

/// Supported `(server, tool)` pairs for `mcp_tool`.
pub const SUPPORTED_MCP_TOOLS: &[(&str, &str)] = &[("github", "get_pull_request_diff")];

/// Generates the machine-readable manifest of every Brain call type and `git_action` key this
/// Desktop release can run (`crates/tammad/contracts/brain-call-keys.v1.json`).
/// Any flow not listed in `call_types_by_flow` / `git_action_keys_by_flow` uses the top-level
/// `call_types` / `git_action_keys`.
pub fn brain_call_keys_manifest() -> Value {
    json!({
        "schema": "tamma.brain-call-keys.v1",
        "source": "tamma-desktop",
        "call_types": SUPPORTED_CALL_TYPES,
        "call_types_by_flow": {
            "desktop-coding": SUPPORTED_DEVRUN_CALL_TYPES,
            "desktop-debug": SUPPORTED_DEVRUN_CALL_TYPES,
            "desktop-issue-cycle": SUPPORTED_CALL_TYPES,
            "desktop-requirements": SUPPORTED_REQUIREMENTS_CALL_TYPES,
            "desktop-subtask": SUPPORTED_CALL_TYPES,
            "desktop-triage": SUPPORTED_CALL_TYPES,
        },
        "unsupported_call_types": UNSUPPORTED_CALL_TYPES,
        "git_action_keys": SUPPORTED_GIT_ACTION_KEYS,
        "git_action_keys_by_flow": {
            "desktop-coding": SUPPORTED_DEVRUN_GIT_ACTION_KEYS,
            "desktop-debug": SUPPORTED_DEVRUN_GIT_ACTION_KEYS,
        },
        "tracker_action_keys": SUPPORTED_TRACKER_ACTION_KEYS,
        "verify_gate_checks": SUPPORTED_VERIFY_GATE_CHECKS,
        "mcp_tools": SUPPORTED_MCP_TOOLS
            .iter()
            .map(|(server, tool)| json!({"server": server, "tool": tool}))
            .collect::<Vec<_>>(),
    })
}

/// The note a `git_action` the staged-secret guard stopped carries: the contract's outcome
/// (`docs/spec/REPO-HYGIENE-CONTRACT.md`), never a name.
const BLOCKED_SECRET: &str = "blocked-secret";
/// A `commit` stage found nothing the run's branch does not already have.
const NOTHING_TO_COMMIT: &str = "git_action.nothing_to_commit";
/// The run's branch (or, for a commit that was only sealed, its worktree) no longer has the last
/// commit Tamma made, or the one the run started from: a reset, a rebase or an amend. Not a commit
/// that failed, and never nothing to do.
const COMMIT_LOST: &str = "git_action.commit_lost";
const COMMIT_ACTION: &str = "agent-action:implement-task";
const COMMIT_TITLE: &str = "Commit the changes in this worktree?";
use tamma_providers::hub::{TurnSpec, RESTRICTIONS_UNENFORCED};
use tamma_providers::ProviderHub;
use zeroize::Zeroizing;

mod file_issue;
pub(crate) use file_issue::deferred_issue;
mod triage;

/// Whether the work's project has a git remote to push to. A project git cannot read, or a
/// run without a project folder, is an error: never taken as "no remote".
fn project_has_remote(wf: &WorkflowRow) -> Result<bool, String> {
    let repo = wf.params["repo_path"]
        .as_str()
        .ok_or_else(|| "the work has no project folder".to_owned())?;
    tamma_git::Git::system()
        .and_then(|git| crate::workflow_forge::has_git_remote(&git, Path::new(repo)))
        .map_err(|e| e.to_string())
}

/// The reason code of the Brain's question once a delivery's done checks failed and the repair
/// rounds are spent.
const DONE_CHECKS_FAILED_WAIT: &str = "done_checks_failed";

/// The receipt for a delivery that ran but delivered nothing. Done checks that ran on the
/// commit in this delivery and failed report their own code, so the Brain sends the change
/// back to repair rather than retrying a git error. What failed never leaves this computer:
/// the check names, what clears each and the unmet criteria become the repair turn's check
/// output, and the note the person sees if the Brain asks them once the repair rounds are
/// spent.
fn undelivered(
    w: &Workflows,
    wf: &WorkflowRow,
    change: &Value,
    delivery: &mut Delivery,
    result: tamma_workflows::Result<tamma_workflows::engine::CloudDelivered>,
) -> CallOutcome {
    use tamma_workflows::engine::CloudDelivered;
    match result {
        Ok(CloudDelivered::Delivered) => CallOutcome::default(),
        Ok(CloudDelivered::DeliveredNoRemote) => CallOutcome {
            action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Done),
            note: Some("git_action.no_remote".into()),
            ..CallOutcome::default()
        },
        Ok(CloudDelivered::DeliveredLocalMerge) => CallOutcome {
            action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Done),
            note: Some("git_action.merged_locally_no_pr".into()),
            ..CallOutcome::default()
        },
        Ok(CloudDelivered::DeliveredLocalReady) => CallOutcome {
            action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Done),
            note: Some("git_action.local_branch_ready".into()),
            ..CallOutcome::default()
        },
        // Nothing merged: the merge step failed, and the person was told which branch holds
        // the work. Never a `done` the flow would read as delivered.
        Ok(CloudDelivered::MergeBlocked(why)) => CallOutcome {
            local_detail: Some(why),
            ..CallOutcome::failed("git_action.failed")
        },
        Ok(CloudDelivered::Denied) => CallOutcome {
            action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
            ..CallOutcome::blocked("governance.denied")
        },
        Ok(CloudDelivered::ChecksFailed(failed_checks)) => {
            tracing::warn!(
                ?failed_checks,
                "the change failed its done checks before delivery"
            );
            let branch = change
                .get("branch")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|b| !b.is_empty());
            let branch_tail = match branch {
                Some(b) => format!(
                    "Your work is safe on branch `{b}`. Answering here only repeats the check."
                ),
                None => {
                    "Your work is safe on its local branch. Answering here only repeats the check."
                        .to_owned()
                }
            };
            if let Some((_, Some(note))) = w.cloud_premerge_failure(wf, change) {
                let partial_only = failed_checks.len() == 1
                    && failed_checks[0] == "ask_completed"
                    && note.contains("The reviewer saw only part of this change.");
                let full_note = format!("{note}\n\n{branch_tail}");
                delivery.done_checks = Some(Zeroizing::new(full_note));
                if partial_only {
                    // Never trigger a repair turn when partiality is the only pre-merge fault:
                    // block with `review_partial` so the person sees the unseen files directly.
                    return CallOutcome {
                        status: CallStatus::Blocked,
                        review_approved: None,
                        note: Some("review_partial".into()),
                        ..CallOutcome::default()
                    };
                }
                if w.keep_live_evidence(&wf.workflow_id, "checks", &note)
                    .is_none()
                {
                    tracing::warn!("could not keep what the done checks say in the run's evidence");
                }
                delivery.check_output = Zeroizing::new(note);
            } else {
                // The repair turn then gets no account of what failed, but the person's card
                // must still say plainly that the reason is unavailable rather than staying silent.
                tracing::warn!(
                    ?failed_checks,
                    "the done checks failed before delivery but left no repair note"
                );
                delivery.done_checks = Some(Zeroizing::new(format!(
                    "The check before delivery did not pass, and the specific reason was not recorded.\n\n{branch_tail}"
                )));
            }
            CallOutcome::failed("git_action.premerge_failed")
        }
        // The push range holds a secret file: nothing was sent.
        Err(e) if e.is_blocked_secret() => CallOutcome::blocked(BLOCKED_SECRET),
        // The connector repository guard stopped delivery before anything left this computer:
        // keep only the opaque code for Brain and surface the local detail to the person.
        Err(e) if e.is_repo_guard_refusal() => CallOutcome {
            local_detail: Some(e.message),
            ..CallOutcome::failed("git_action.failed")
        },
        _ => CallOutcome::failed("git_action.failed"),
    }
}

/// Upper bound for one verification command.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct Delivery {
    change: Option<Value>,
    /// Who wrote the delivery's steps: each account and its turn's models by kind.
    authors: Vec<tamma_providers::model_kinds::TurnAuthor>,
    /// Immutable lowercase provider vendors captured at the moment each authoring turn ran,
    /// keyed to the exact `ProviderInstance` that produced work so removing/reusing an account
    /// ID later can never weaken Engine 10 cross-provider seat exclusion.
    author_vendors: std::collections::BTreeSet<String>,
    /// Lowercased author account IDs whose immutable vendor has already been captured into
    /// `author_vendors`.
    captured_author_ids: std::collections::BTreeSet<String>,
    /// Set if an authoring turn completed without a resolvable provider vendor (fail closed).
    unknown_author_vendor: bool,
    verified: bool,
    /// Outcome of the most recent `verify_gate` on the current unmutated revision (`None` before
    /// any verify gate runs or after verification is invalidated).
    last_verify_passed: Option<bool>,
    approved: bool,
    /// Set when the person (or governance) explicitly refused a delivery gate in this review
    /// cycle; prevents any later fallback `merge` stage from landing the refused change.
    refused: bool,
    /// With no recorded change, the worktree tree the verify gate checked (unchanged by the
    /// checks). Delivery commits only this tree.
    checked_tree: Option<String>,
    check_output: Zeroizing<String>,
    /// What the done checks the last delivery attempt failed say (see [`undelivered`]); `None`
    /// once another delivery attempt starts. Shown only under the Brain's
    /// `done_checks_failed` question (see [`DaemonExecutor::wait_note`]), which follows that
    /// failed attempt.
    done_checks: Option<Zeroizing<String>>,
    /// Local-only state for a blocked partial review, scoped to the exact wait so unrelated
    /// `blocked` waits at other stages never show a stale notice or become person-only.
    partial_review_block: Option<tamma_workflows::cloud_inputs::PartialReviewBlock>,
    /// Cached passing `verify_gate` result keyed by worktree fingerprint so an unchanged
    /// worktree never runs verify twice.
    verify_cache: Option<tamma_workflows::devruns::worktree_floors::VerifyCache>,
    /// What the next writing turn is told about the test edit Desktop refused last, until a
    /// writing turn leaves the existing tests as they were. Local only.
    refused_tests: Option<Zeroizing<String>>,
}

impl Delivery {
    /// Clears verification, approval, and cached check state whenever the revision changes or a
    /// new verification gate begins so stale outcomes can never bleed into later review rounds.
    fn invalidate_verification(&mut self) {
        self.verified = false;
        self.approved = false;
        self.checked_tree = None;
        self.last_verify_passed = None;
        self.verify_cache = None;
    }
}

/// The run edited or removed tests or test helpers the project already had: the server's own
/// spelling of this refusal (tamma `DesktopRefusals`).
const EXISTING_TESTS_EDITED: &str = "existing_tests_edited";
/// Desktop has no recorded base commit to compare the run's tests with, so nothing passes. As a
/// blocked step, the server asks the person, who can go on or stop the work.
const NO_BASE_COMMIT: &str = "no_base_commit";

fn no_base_commit(why: String) -> CallOutcome {
    CallOutcome::blocked_with_detail(NO_BASE_COMMIT, why)
}

/// The run has a recorded base, and its tests could not be compared with it: git could not
/// read the worktree. Blocked like a change whose diff cannot be read.
fn tests_not_compared(why: String) -> CallOutcome {
    CallOutcome::blocked_with_detail("git_action.failed", why)
}

/// The run's existing tests are as its recorded base holds them, or as approved.
struct GuardedTests {
    base: String,
    /// What a commit of the worktree records, as checked (`None`: no complete snapshot).
    tree: Option<String>,
}

/// Single-use action approval recorded when the person explicitly approves an `action_approval`
/// human wait, optionally bound to the exact SHA-256 of the local plan shown at approval time.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ApprovedActionGrant {
    /// Parameterless `action_approval` with no plan evidence shown and none required.
    Unbound,
    /// Bound to the exact untruncated SHA-256 of `stage_id` shown at approval time.
    BoundPlan { stage_id: String, sha256: String },
    /// Approval could not be bound (plan was truncated or required evidence was missing):
    /// execution must explicitly ask the person even at high governance dials.
    RequireHuman,
}

/// Exact local stage output hash bound when the person explicitly approves a `binds`-tagged
/// human wait (`plan_decision` or `action_approval`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ApprovedPlanHash {
    stage_id: String,
    sha256: String,
}

/// One seat's local output and open review issues buffered until all seats in the panel finish.
struct SeatOutputRecord {
    seat_role: CanonicalRole,
    approved: Option<bool>,
    open_issues: Vec<Value>,
    output: Zeroizing<String>,
}

/// Buffered seat outputs for the currently executing Engine 10 multi-seat review panel.
struct PendingSeatPanel {
    run_id: String,
    stage_id: String,
    step_seq: u32,
    seats: Vec<SeatOutputRecord>,
    partial_review: Option<(String, String)>,
}

pub(crate) struct DaemonExecutor {
    hub: Option<Arc<ProviderHub>>,
    workspace_root: Option<PathBuf>,
    pub(crate) projects: Option<Weak<tamma_threads::Threads>>,
    pub(crate) agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    workflows: Weak<Workflows>,
    workflow: Option<WorkflowRow>,
    worktree: OnceLock<PathBuf>,
    delivery: Mutex<Delivery>,
    /// The issue a `desktop-triage` run triages, and what its earlier steps decided.
    triage: Option<triage::TriageTarget>,
    triage_state: Mutex<triage::TriageLocal>,
    /// Single-use approvals granted by the person through a Brain `action_approval` wait
    /// (`(run_id, canonical_matrix_action_id)`), consumed on first matching `tracker_action`
    /// only if any bound plan hash still matches the current local step output.
    approved_actions: Mutex<std::collections::HashMap<(String, String), ApprovedActionGrant>>,
    /// Approved plan hashes keyed by `(run_id, bind_key)` from `AwaitHumanDirective.binds`.
    approved_plan_hashes: Mutex<std::collections::HashMap<(String, String), ApprovedPlanHash>>,
    /// Buffered outputs of an in-flight Engine 10 multi-seat review panel.
    pending_seat_outputs: Mutex<Option<PendingSeatPanel>>,
}

impl std::fmt::Debug for DaemonExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonExecutor")
            .field("hub", &self.hub.is_some())
            .field("workspace_root", &self.workspace_root)
            .finish_non_exhaustive()
    }
}

impl DaemonExecutor {
    pub(crate) fn new(
        hub: Option<Arc<ProviderHub>>,
        workspace_root: Option<PathBuf>,
        workflows: Weak<Workflows>,
        workflow: Option<WorkflowRow>,
        agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    ) -> Self {
        let triage = triage::TriageTarget::from_workflow(workflow.as_ref());
        DaemonExecutor {
            hub,
            workspace_root,
            projects: None,
            agent_pids,
            workflows,
            workflow,
            worktree: OnceLock::new(),
            delivery: Mutex::default(),
            triage,
            triage_state: Mutex::default(),
            approved_actions: Mutex::default(),
            approved_plan_hashes: Mutex::default(),
            pending_seat_outputs: Mutex::default(),
        }
    }

    /// Names the issue a `desktop-triage` run triages (its `triage.mark`, `labels.write`,
    /// `split.create` and turns act on it).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_triage_issue(
        mut self,
        project_id: impl Into<String>,
        issue: tamma_workflows::issues::IssueRef,
    ) -> Self {
        self.triage = Some(triage::TriageTarget {
            project_id: project_id.into(),
            issue,
        });
        self
    }

    fn allowed(&self, ctx: &StepContext<'_>, action: &str, title: &str) -> bool {
        self.allowed_until(ctx.cancel, action, title)
    }

    fn allowed_forced_human(&self, ctx: &StepContext<'_>, action: &str, title: &str) -> bool {
        self.workflows.upgrade().is_some_and(|w| {
            w.authorize_cloud_action_forced(self.workflow.as_ref(), action, title, || {
                ctx.cancel.is_cancelled()
            })
            .unwrap_or(false)
        })
    }

    /// [`Self::allowed`] for an action the rules classified, at the level they gave it; its
    /// card, when it asks, says `summary`. Preserves [`tamma_workflows::engine::CloudAnswer::NotAsked`]
    /// so daemon shutdown or cancellation is never recorded as a refusal.
    fn allowed_described_answer(
        &self,
        ctx: &StepContext<'_>,
        action: &str,
        level: u8,
        title: &str,
        card: &CardText,
    ) -> tamma_workflows::engine::CloudAnswer {
        let Some(w) = self.workflows.upgrade() else {
            return tamma_workflows::engine::CloudAnswer::NotAsked;
        };
        let res = if action == TEST_RUN_UNSANDBOXED_MODIFIED {
            w.authorize_cloud_action_by_policy_described_answer(
                self.workflow.as_ref(),
                action,
                title,
                card.as_summary(),
                || ctx.cancel.is_cancelled(),
            )
        } else {
            w.authorize_cloud_action_described_answer(
                self.workflow.as_ref(),
                action,
                level,
                title,
                card.as_summary(),
                || ctx.cancel.is_cancelled(),
            )
        };
        match res {
            Ok(ans) => ans,
            Err(_) if w.unless_shutting_down().is_err() || ctx.cancel.is_cancelled() => {
                tamma_workflows::engine::CloudAnswer::NotAsked
            }
            Err(_) => tamma_workflows::engine::CloudAnswer::Refused,
        }
    }

    /// Asks the person on this computer only (`ALWAYS_HUMAN`, `computer_only = true`): no dial,
    /// rule, Orchestrator, or paired phone can allow it. Preserves `NotAsked` on shutdown/cancel.
    fn allowed_computer_only_answer(
        &self,
        ctx: &StepContext<'_>,
        action: &str,
        title: &str,
        card: &CardText,
    ) -> tamma_workflows::engine::CloudAnswer {
        let Some(w) = self.workflows.upgrade() else {
            return tamma_workflows::engine::CloudAnswer::NotAsked;
        };
        match w.authorize_cloud_action_computer_only_answer(
            self.workflow.as_ref(),
            action,
            title,
            card.as_summary(),
            || ctx.cancel.is_cancelled(),
        ) {
            Ok(ans) => ans,
            Err(_) if w.unless_shutting_down().is_err() || ctx.cancel.is_cancelled() => {
                tamma_workflows::engine::CloudAnswer::NotAsked
            }
            Err(_) => tamma_workflows::engine::CloudAnswer::Refused,
        }
    }

    /// The project's checks pinned at this run's base commit (`None` without a checkout).
    fn check_pin(&self) -> Option<tamma_providers::project_checks::ProjectChecks> {
        match (self.workflows.upgrade(), self.workflow.as_ref()) {
            (Some(w), Some(wf)) => w.cloud_check_pin(wf),
            _ => None,
        }
    }

    fn allowed_until(
        &self,
        cancel: &tokio_util::sync::CancellationToken,
        action: &str,
        title: &str,
    ) -> bool {
        self.workflows.upgrade().is_some_and(|w| {
            w.authorize_cloud_action(self.workflow.as_ref(), action, title, || {
                cancel.is_cancelled()
            })
            .unwrap_or(false)
        })
    }

    fn ensure_worktree(&self, ctx: &StepContext<'_>) -> bool {
        self.ensure_worktree_until(ctx.cancel).is_some()
    }

    /// The work's managed checkout, created (after its approval) when it does not exist yet.
    fn ensure_worktree_until(
        &self,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Option<PathBuf> {
        if let Some(path) = self.worktree.get() {
            return Some(path.clone());
        }
        let wf = self.workflow.as_ref()?;
        if !self.allowed_until(
            cancel,
            "effect:worktree.create",
            "Create a project worktree?",
        ) {
            return None;
        }
        let path = self
            .workflows
            .upgrade()
            .and_then(|w| w.cloud_worktree(wf).ok())?;
        // A concurrent caller may have set it first; both name the work's one checkout.
        Some(self.worktree.get_or_init(|| path).clone())
    }

    fn root(&self) -> Option<PathBuf> {
        let path = self
            .worktree
            .get()
            .or(self.workspace_root.as_ref())
            .cloned()
            .or_else(|| {
                let projects = self.projects.as_ref()?.upgrade()?;
                projects.sole_project_path().ok()?.map(PathBuf::from)
            })?;
        // A plain drive path on Windows, which git and the tools a step runs understand.
        tamma_core::paths::canonicalize(path)
            .ok()
            .filter(|p| p.is_dir())
    }

    fn commands(&self) -> Vec<Vec<String>> {
        self.workflow
            .as_ref()
            .and_then(|wf| serde_json::from_value(wf.params["confirmed_commands"].clone()).ok())
            .unwrap_or_default()
    }

    /// The existing-test guard ([`Workflows::guard_cloud_tests`]) of this run, for a writing
    /// turn, the check gate and a commit alike. `Ok(None)`: this executor has no managed
    /// worktree, so nothing it holds can be committed or delivered. A refusal drops the recorded
    /// change with its checks and approval, and keeps what was refused on this computer: the
    /// outcome's note is a closed code.
    fn guard_tests(
        &self,
        stage_id: &str,
        delivery: &mut Delivery,
    ) -> Result<Option<GuardedTests>, Box<CallOutcome>> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return Ok(None);
        };
        let rejected = match w.guard_cloud_tests(wf) {
            TestGuard::Unmanaged => return Ok(None),
            TestGuard::Unchanged { base, tree } => return Ok(Some(GuardedTests { base, tree })),
            TestGuard::Refused(refused) => {
                let detail = refused.local_detail();
                let _ = w.keep_live_evidence(
                    &wf.workflow_id,
                    &format!("step:{stage_id}:{EXISTING_TESTS_EDITED}"),
                    &detail,
                );
                delivery.refused_tests = Some(Zeroizing::new(refused.agent_note()));
                CallOutcome {
                    status: CallStatus::NeedsRevision,
                    note: Some(EXISTING_TESTS_EDITED.into()),
                    local_detail: Some(detail),
                    ..Default::default()
                }
            }
            TestGuard::NoBase(why) => no_base_commit(why),
            TestGuard::Unavailable(why) => tests_not_compared(why),
        };
        tracing::warn!(
            stage = %stage_id,
            reason = rejected.note.as_deref().unwrap_or_default(),
            "the existing-test guard stopped a step"
        );
        delivery.change = None;
        delivery.invalidate_verification();
        let _ = w.record_cloud_review(wf, false, &[]);
        Err(Box::new(rejected))
    }

    fn provider_turn(
        &self,
        ctx: &StepContext<'_>,
        role: Role,
        allowed_tools: &[String],
        max_turns: Option<u16>,
        delivery: &mut Delivery,
        extra_input: Option<&str>,
    ) -> CallOutcome {
        let permissions = match TurnPermissions::for_call(role, allowed_tools) {
            Ok(p) => p,
            Err(err) => {
                let detail = err.to_string();
                tracing::warn!(
                    stage = %ctx.directive.stage_id,
                    reason = err.receipt_reason(),
                    detail = %detail,
                    "refused Brain step tool allowlist"
                );
                if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
                    let _ = w.keep_live_evidence(
                        &wf.workflow_id,
                        &format!("step:{}:tool_allowlist", ctx.directive.stage_id),
                        &detail,
                    );
                }
                return CallOutcome::blocked_with_detail(err.receipt_reason(), detail);
            }
        };
        let confirmed = self.commands();
        let commands = permissions.commands(&confirmed, self.workflow.as_ref());
        // Only harness shell (`bash`, `run_tests`, `run_lint`) requires confirmed project checks
        // up front: a matrix-scoped shell action such as `tracker_read` or `git_read` must not
        // require a confirmed test command.
        if permissions.harness_shell && commands.is_empty() {
            return CallOutcome::blocked("verify_gate.unknown_check");
        }
        if permissions
            .actions
            .iter()
            .any(|(action, title)| !self.allowed(ctx, action, title))
            || (permissions.needs_worktree() && !self.ensure_worktree(ctx))
            || ctx.cancel.is_cancelled()
        {
            return CallOutcome::blocked("governance.denied");
        }
        // Fail closed: never run a Tamma AI step outside a project folder or worktree.
        let Some(cwd) = self.root() else {
            return CallOutcome::blocked("provider_turn.no_workspace");
        };
        let Some(hub) = &self.hub else {
            return CallOutcome::blocked("provider_turn.no_provider_hub");
        };
        let d = ctx.directive;
        let is_triage = tamma_brain_client::is_desktop_triage_stage(&d.stage_id);
        let is_review_vote = d.is_review_vote()
            || tamma_brain_client::triage::is_desktop_triage_review_stage(&d.stage_id);
        let is_review = d.is_review_operation(role);
        // A triage or review turn never records a plan for the run.
        let plans = role.canonical() == CanonicalRole::Architect
            && d.stage_id != "clarify"
            && !is_triage
            && !is_review;
        // A planning step: the run's tasks are verified against the plan it saves. Recorded
        // before it runs, so a plan that is then missing is never taken for a playbook
        // without one.
        if plans {
            if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
                if let Err(e) = w.expect_cloud_plan(wf, &d.stage_id) {
                    tracing::warn!(error = %e, "could not record the cloud run's planning step");
                    return CallOutcome::failed("step.failed");
                }
            }
        }
        let assembled_brief = match self.assemble_step_brief(d, role) {
            Ok(b) => b,
            Err(reason) => return CallOutcome::failed(reason),
        };
        // The base this turn's test edits are compared with is known before the turn is spent.
        if permissions.write && self.worktree.get().is_some() {
            if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
                match w.cloud_tests_base(wf) {
                    TestsBase::Missing(why) => return no_base_commit(why),
                    TestsBase::Unreadable(why) => return tests_not_compared(why),
                    TestsBase::Unmanaged | TestsBase::Commit(_) => {}
                }
            }
        }
        let mut input = Zeroizing::new(String::with_capacity(assembled_brief.len() + 256));
        input.push_str(&assembled_brief);
        // A repairer reads it as the last check's output when the check gate refused.
        if let Some(note) = delivery.refused_tests.as_ref().filter(|note| {
            permissions.write
                && !(role == Role::Repairer && delivery.check_output.contains(note.as_str()))
        }) {
            input.push_str("\n\n");
            input.push_str(note);
        }
        if let Some(extra) = extra_input {
            input.push_str("\n\n");
            input.push_str(extra);
        }
        // The change under work, read before an implementing step starts a new one: a review
        // operation reviews it and the repairer repairs it. When no explicit commit has been
        // recorded yet (e.g. changes produced by a coding child), fall back to the worktree's
        // diff against HEAD so the reviewer still sees the actual changes.
        let mut omitted_oversized_files: Vec<String> = Vec::new();
        let diff = if is_review || role == Role::Repairer {
            if delivery.change.is_some() {
                match self.review_diff(ctx, delivery) {
                    Ok(d) => Some(Zeroizing::new(String::from_utf8_lossy(&d).into_owned())),
                    Err(()) => return CallOutcome::blocked("git_action.failed"),
                }
            } else if self.worktree.get().is_some() {
                match self.working_tree_review_diff(ctx) {
                    Ok((d, omitted)) => {
                        omitted_oversized_files = omitted;
                        if !d.is_empty() {
                            Some(Zeroizing::new(String::from_utf8_lossy(&d).into_owned()))
                        } else {
                            None
                        }
                    }
                    Err(()) => return CallOutcome::blocked("git_action.failed"),
                }
            } else {
                None
            }
        } else {
            None
        };
        let diff_limit = self.review_diff_limit();
        let bounded_diff = diff.as_deref().filter(|d| !d.trim().is_empty()).map(|d| {
            tamma_workflows::cloud_inputs::format_bounded_diff_with_omitted(
                d,
                diff_limit,
                &omitted_oversized_files,
            )
        });
        let full_diff_sha256 = diff
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(|d| tamma_workflows::requirements::stages::sha256_hex(d.as_bytes()));
        // Retry without changing a diff that was already blocked as too large must not start
        // another AI turn that can only end the same way.
        if is_review && !is_triage {
            if let (Some(bd), Some(full_hash)) = (&bounded_diff, &full_diff_sha256) {
                if bd.partial && self.is_partial_review_blocked(delivery, full_hash) {
                    let branch = self.current_worktree_branch();
                    let notice = tamma_workflows::cloud_inputs::format_partial_review_notice(
                        bd,
                        branch.as_deref(),
                    );
                    self.record_partial_review_block(
                        delivery,
                        tamma_workflows::cloud_inputs::PartialReviewBlock {
                            hash: full_hash.clone(),
                            note: notice,
                            run_id: ctx.run_id.to_owned(),
                            stage_id: d.stage_id.clone(),
                            step_seq: d.step_seq,
                        },
                    );
                    return CallOutcome {
                        status: CallStatus::Blocked,
                        review_approved: None,
                        note: Some("review_partial".into()),
                        ..Default::default()
                    };
                }
            }
            if bounded_diff.as_ref().is_none_or(|b| !b.partial) {
                self.clear_partial_review_block(delivery);
            }
        }
        // The request, the person's answers, the approved requirements and the earlier steps'
        // outputs never went to the server (it has hashes only): the step reads them here,
        // with the change and Tamma's own check output its role needs.
        let directive_mutating = directive_is_mutating(d);
        let live_turn_id = uuid::Uuid::now_v7().to_string();
        let Ok(pinned) = self.pinned_output(ctx.run_id, d) else {
            return CallOutcome::failed("hash_missing");
        };
        let local = match (self.workflows.upgrade(), self.workflow.as_ref()) {
            (Some(w), Some(wf)) => {
                let run_id = ctx.run_id.to_string();
                let checks = (!delivery.check_output.trim().is_empty())
                    .then_some(delivery.check_output.as_str());
                let step = tamma_workflows::cloud_inputs::CloudStep {
                    role: role.as_str(),
                    stage_id: &d.stage_id,
                    step_seq: d.step_seq,
                    run_id: &run_id,
                    diff: diff.as_deref().map(String::as_str),
                    checks: (is_review || role == Role::Repairer)
                        .then_some(checks)
                        .flatten(),
                    live_turn_id: Some(live_turn_id.as_str()),
                    reads_stages: &d.reads_stages,
                    mutating: directive_mutating || permissions.is_mutating(),
                    pinned: pinned.as_ref().map(|(row, sha256)| {
                        tamma_workflows::cloud_inputs::PinnedOutput { row, sha256 }
                    }),
                };
                match w.cloud_turn_inputs_with_diff_limit_and_omitted(
                    wf,
                    &step,
                    diff_limit,
                    &omitted_oversized_files,
                ) {
                    Ok(text) => Some(Zeroizing::new(text)),
                    Err(e) => return turn_inputs_refused(&e),
                }
            }
            _ if !d.reads_stages.is_empty() => {
                if tamma_workflows::cloud_inputs::validate_reads_stages(
                    &d.stage_id,
                    &d.reads_stages,
                )
                .is_err()
                {
                    return CallOutcome::blocked("inputs.invalid_reads_stages");
                }
                if directive_mutating || permissions.is_mutating() {
                    return CallOutcome::blocked("inputs.stage_missing");
                }
                Some(Zeroizing::new(
                    tamma_workflows::cloud_inputs::format_unavailable_reads_stages(&d.reads_stages),
                ))
            }
            _ => None,
        };
        if let Some(text) = &local {
            input.push_str(text);
        }
        if !d.acceptance_checks.is_empty() {
            input.push_str("\n\nAcceptance checks:\n");
            for c in &d.acceptance_checks {
                input.push_str("- ");
                input.push_str(c);
                input.push('\n');
            }
        }
        let matrix_mutates_tree = permissions.allowed_matrix_actions.iter().any(|id| {
            id != "test.run"
                && tamma_workflows::brain_tools::lookup_matrix_action(id)
                    .is_some_and(|info| !info.is_read_only)
        });
        if permissions.write
            || matrix_mutates_tree
            || (role.canonical() == CanonicalRole::Developer && !is_review && !is_triage)
        {
            delivery.change = None;
            delivery.invalidate_verification();
            if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
                let _ = w.record_cloud_review(wf, false, &[]);
            }
        }
        // Without a local work run the change and the checks still reach their roles.
        if local.is_none() {
            if role == Role::Repairer {
                input.push_str("\nLocal verification output:\n");
                input.push_str(&delivery.check_output);
            }
            if is_review {
                if let Some(diff) = &diff {
                    input.push_str("\nLocal diff to review:\n");
                    input.push_str(diff);
                }
            }
        }
        if is_review {
            delivery.approved = false;
            input.push_str(
                r#"
Return a JSON object with:
- "verdict": "approve", "request_changes", or "reject"
- "issues": array of every unaddressed issue or comment (empty array [] only when there are none), each with {"id": string, "severity": "blocking" | "major" | "minor", "description": string}."#,
            );
        }
        // The run's own records, private temp folder, commits, and (when running in a managed
        // worktree) the project's original checkout, from the run as stored now (not the row this
        // executor started with): what the step may read besides the worktree.
        let in_worktree = self.worktree.get().is_some();
        let (evidence, original_checkout, revisions, scratch_dir) =
            match (self.workflows.upgrade(), self.workflow.as_ref()) {
                (Some(w), Some(wf)) => (
                    w.run_evidence(&wf.workflow_id),
                    in_worktree
                        .then(|| w.run_original_checkout(&wf.workflow_id))
                        .flatten(),
                    w.run_revisions(&wf.workflow_id),
                    w.run_scratch_dir(&wf.workflow_id),
                ),
                _ => (None, None, Vec::new(), None),
            };
        let mut access = read_access(
            evidence,
            original_checkout,
            revisions,
            delivery.change.as_ref(),
        );
        access.scratch_dir = scratch_dir;
        if let Some(note) = tamma_workflows::evidence::note(&access) {
            input.push_str("\n\n");
            input.push_str(&note);
        }
        if let Some(note) = tamma_workflows::evidence::temp_dir_note(&access) {
            input.push_str("\n\n");
            input.push_str(&note);
        }
        if let Some(w) = self.workflows.upgrade() {
            if let Ok(autonomy_policy) = w.effective_autonomy_policy() {
                let env_note = brain_env_facts_note(
                    &permissions,
                    !commands.is_empty(),
                    !access.read_roots.is_empty(),
                    self.workflow.is_some(),
                    &autonomy_policy,
                );
                input.push_str("\n\n");
                input.push_str(&env_note);
            }
        }
        let mut workflow_id = format!("brain-{}", ctx.run_id);
        workflow_id.truncate(128);
        let review_authors = if is_review && !is_triage {
            tamma_providers::model_kinds::author_lists(&delivery.authors)
        } else {
            Default::default()
        };
        // The turn routes, ranks and records as the step's canonical role; `brain_role` keeps
        // the name the Brain sent.
        let routed = role.canonical().as_str();
        let step_read_only = !permissions.needs_worktree();
        let offline_sources = if step_read_only && !is_review && !is_triage && !plans {
            TurnPermissions::offline_shell_sources(allowed_tools)
        } else {
            Vec::new()
        };
        if !offline_sources.is_empty() {
            input.push_str("\n\nShell commands in this run have no outbound network access, so external sources (");
            input.push_str(&offline_sources.join(", "));
            input.push_str(") cannot be fetched from the shell. If any source could not be reached, list it at the very top of your response before the first finding.");
        }
        let step_scope = StepToolScope::from_permissions(&permissions);
        let spec = TurnSpec {
            stage_id: Some(d.stage_id.clone()),
            place: tamma_providers::hub::TurnPlace {
                step_id: Some(format!("{}-{}", d.stage_id, d.step_seq)),
                stage: Some(d.stage_id.clone()),
                brain_role: Some(role.as_str().to_owned()),
                live_turn_id: Some(live_turn_id),
                ..Default::default()
            },
            required_session: None,
            resume_session_if_same: None,
            // A step's agent never puts itself to sleep, as the approvals below hold too.
            approval_policy: tamma_providers::approvals::ReadPolicy {
                workflow_step: true,
                sandbox_read_only: step_read_only,
                ..permissions.turn_policy(access.scratch_dir.clone())
            },
            cwd: Some(cwd.clone()),
            workflow_id,
            input: input.to_string(),
            project_id: self.workflow.as_ref().map(|wf| wf.project_id.clone()),
            role: Some(routed.to_owned()),
            // Usage totals roll up by the workflow run the completion card shows.
            run_id: Some(
                self.workflow
                    .as_ref()
                    .map(|wf| wf.workflow_id.clone())
                    .unwrap_or_else(|| ctx.run_id.to_string()),
            ),
            agent_id: Some(format!("tamma-ai:{routed}")),
            task_type: None,
            phase: Some(d.stage_id.clone()),
            // A neutral label: the hub would otherwise derive one from the brief.
            task: Some(format!("tamma-ai {routed} step {}", d.step_seq)),
            estimated_input_tokens: None,
            max_output_tokens: None,
            checkpoint_id: None,
            review_authors: review_authors.0,
            review_author_models: review_authors.1,
            review_author_reported_models: review_authors.2,
            start_at: None,
            ephemeral: true,
            fresh_session: is_review,
            mcp_servers: Vec::new(),
            allowed_tools: Some(permissions.tools),
            max_turns,
            model: None,
            options: None,
            long_task: false,
            strict_pin: false,
            quota_switch: Default::default(),
            exclude_accounts: Vec::new(),
            private_folder: false,
            require_approval_gate: false,
            require_builtin_web_disabled: false,
            require_command_sandbox: false,
        };
        drop(input);
        let scope = spec.cwd.clone();
        let policy = tamma_providers::approvals::ReadPolicy {
            // The action gates above already obtained authority; still check each concrete
            // tool argument against the same path and command rules as local implementation.
            worktree_edits: permissions.write,
            commands,
            allowed_matrix_actions: permissions.allowed_matrix_actions.clone(),
            matrix_write_only: permissions.write && !permissions.harness_write,
            allow_mutating_matrix_shell: in_worktree,
            // The project's checks pinned at the run's base commit, as a local stage turn pins
            // them: a confirmed check whose script the agent changed is no longer `test.run`.
            project_checks: self.check_pin(),
            // A step's agent never puts itself to sleep.
            workflow_step: true,
            // The secret scan's approved hosts, caller-info lists and this computer's HMACs.
            net: match (self.workflows.upgrade(), &self.workflow) {
                (Some(wf), Some(row)) => wf.net_hosts_for(&row.project_id),
                (Some(wf), None) => wf.net_hosts_for(""),
                _ => access.net.clone(),
            },
            ..access
        };
        let workflows = self.workflows.clone();
        let workflow = self.workflow.clone();
        let cancel = ctx.cancel.clone();
        // Whether this turn's shell commands run in the verified sandbox, as the hub and the
        // driver set it for the attempt running now: both `shell.run.local` (40 confined vs 85
        // unconfined) and `test.run` (confined vs clean-at-base, TAM-110) follow it.
        let turn_sandbox = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        let confined_turn = turn_sandbox.clone();
        // The hub records the environment it launches the agent with here, after this is built.
        let inherited_env = tamma_providers::driver::InheritedEnvSlot::default();
        let execution = tamma_providers::driver::TurnExecutionContext::default()
            .with_sandbox_controller(turn_sandbox)
            .with_inherited_env_slot(inherited_env.clone())
            .with_approvals(Arc::new(BrainStepApprovals {
                step: d.stage_id.clone(),
                role,
                in_worktree,
                workflows,
                workflow,
                policy,
                scope: scope.clone(),
                cancel,
                confined_turn,
                inherited_env,
                step_scope,
            }))
            .with_control(tamma_providers::driver::TurnControl::from_token(
                ctx.cancel.clone(),
            ));
        let floor_git = in_worktree.then(|| tamma_git::Git::system().ok()).flatten();
        let floor_root = scope.clone();
        let dirty_before = match (&floor_git, &floor_root) {
            (Some(g), Some(r)) => tamma_workflows::devruns::trusted::dirty_files(g, r),
            _ => Vec::new(),
        };
        let tracked_tests_before = match (&floor_git, &floor_root) {
            (Some(g), Some(r)) => tamma_workflows::devruns::trusted::tracked_test_files(g, r),
            _ => Vec::new(),
        };
        let before_fp = match (&floor_git, &floor_root) {
            (Some(g), Some(r)) => {
                tamma_workflows::devruns::worktree_floors::worktree_fingerprint(Some(g), r)
            }
            _ => None,
        };
        let result = hub.run_turn_streaming(spec, &execution);
        // Enforce shared worktree safety floors after EVERY worktree turn (completed, failed,
        // or errored) so partial edits before an error/abort can never survive uninspected or
        // leave a stale verify_gate cache behind.
        let read_only = is_review_vote || !permissions.write;
        // A turn that may edit: the existing tests against the run's recorded base, on disk and
        // in what a commit would record, whatever the turn did to `HEAD`.
        let mut recorded_base = None;
        if in_worktree && !read_only {
            match self.guard_tests(&d.stage_id, delivery) {
                Err(rejected) => return *rejected,
                Ok(Some(guarded)) => {
                    delivery.refused_tests = None;
                    recorded_base = Some(guarded.base);
                }
                Ok(None) => {}
            }
        }
        let floor_rejection: Option<CallOutcome> =
            if let (Some(g), Some(r)) = (&floor_git, &floor_root) {
                let after_fp =
                    tamma_workflows::devruns::worktree_floors::worktree_fingerprint(Some(g), r);
                let base_ref = recorded_base
                    .as_deref()
                    .or_else(|| {
                        self.workflow
                            .as_ref()
                            .and_then(|wf| wf.params["base_oid"].as_str())
                    })
                    .unwrap_or("HEAD");
                let mut tracked_tests = tracked_tests_before;
                tracked_tests.extend(tamma_workflows::devruns::trusted::tracked_test_files(g, r));
                tracked_tests.sort();
                tracked_tests.dedup();
                // Compared above with the recorded base, approvals included.
                if recorded_base.is_some() {
                    tracked_tests.clear();
                }
                let test_cmd: Option<Vec<String>> = self.workflow.as_ref().and_then(|wf| {
                    serde_json::from_value::<Vec<String>>(wf.params["test_command"].clone())
                        .ok()
                        .filter(|c| !c.is_empty())
                });
                let prove_workflows = self.workflows.upgrade();
                let run_id_for_floor = self
                    .workflow
                    .as_ref()
                    .map(|wf| wf.workflow_id.clone())
                    .unwrap_or_else(|| ctx.run_id.to_string());
                let step_seq_for_floor = d.step_seq;
                let prove_on_base = |new_test_files: &[String]| -> Result<
                    bool,
                    tamma_workflows::devruns::worktree_floors::BaseProofError,
                > {
                    use tamma_workflows::devruns::worktree_floors::BaseProofError;
                    if self
                        .workflows
                        .upgrade()
                        .is_some_and(|w| w.unless_shutting_down().is_err())
                    {
                        return Err(BaseProofError::Stopping);
                    }
                    if ctx.cancel.is_cancelled() {
                        return Err(BaseProofError::Cancelled);
                    }
                    let Some(wf_svc) = prove_workflows.as_ref() else {
                        return Err(BaseProofError::Unavailable(
                        "cannot prove newly added tests fail on base: workflow service unavailable"
                            .into(),
                    ));
                    };
                    let Some(cmd) = test_cmd.as_ref() else {
                        return Err(BaseProofError::Unavailable(
                        "cannot prove newly added tests fail on base: no configured test command"
                            .into(),
                    ));
                    };
                    wf_svc.prove_new_tests_fail_on_base(
                        r,
                        &run_id_for_floor,
                        step_seq_for_floor,
                        Some(g),
                        base_ref,
                        new_test_files,
                        cmd,
                    )
                };
                let floor = tamma_workflows::devruns::worktree_floors::enforce_post_turn_floors(
                    &tamma_workflows::devruns::worktree_floors::FloorCheck {
                        git: Some(g),
                        root: r,
                        base_ref,
                        dirty_before: &dirty_before,
                        before_fp: before_fp.as_deref(),
                        after_fp: after_fp.as_deref(),
                        read_only,
                        tracked_test_files: &tracked_tests,
                        base_tracked_snapshot: &[],
                        base_tracked_snapshot_incomplete: false,
                        run_changes: &[],
                    },
                    Some(prove_on_base),
                );
                match floor {
                tamma_workflows::devruns::worktree_floors::FloorOutcome::Clean {
                    worktree_changed: true,
                    ..
                } => {
                    delivery.invalidate_verification();
                    None
                }
                tamma_workflows::devruns::worktree_floors::FloorOutcome::Clean {
                    worktree_changed: false,
                    ..
                } => None,
                tamma_workflows::devruns::worktree_floors::FloorOutcome::ReadOnlyMutated {
                    ..
                } => {
                    delivery.invalidate_verification();
                    Some(CallOutcome::failed("read_only.mutated_worktree"))
                }
                tamma_workflows::devruns::worktree_floors::FloorOutcome::ExistingTestsEdited {
                    detail,
                    ..
                } => {
                    delivery.invalidate_verification();
                    Some(CallOutcome {
                        status: CallStatus::NeedsRevision,
                        note: Some(EXISTING_TESTS_EDITED.into()),
                        local_detail: Some(detail),
                        ..Default::default()
                    })
                }
                tamma_workflows::devruns::worktree_floors::FloorOutcome::NewTestsPassOnBase {
                    detail,
                    ..
                } => {
                    delivery.invalidate_verification();
                    Some(CallOutcome {
                        status: CallStatus::NeedsRevision,
                        note: Some("new_tests.pass_on_base".into()),
                        local_detail: Some(detail),
                        ..Default::default()
                    })
                }
                tamma_workflows::devruns::worktree_floors::FloorOutcome::Interrupted {
                    stopping,
                } => {
                    delivery.invalidate_verification();
                    if stopping {
                        Some(CallOutcome::failed(tamma_brain_client::STOPPING))
                    } else {
                        Some(CallOutcome::failed("worktree_floors.cancelled"))
                    }
                }
                tamma_workflows::devruns::worktree_floors::FloorOutcome::Unavailable { reason } => {
                    delivery.invalidate_verification();
                    Some(CallOutcome {
                        status: CallStatus::Failed,
                        note: Some("worktree_floors.unavailable".into()),
                        local_detail: Some(reason),
                        ..Default::default()
                    })
                }
            }
            } else {
                None
            };
        if let Some(rejected) = floor_rejection {
            return rejected;
        }
        match result {
            Ok(v) => match v.get("status").and_then(Value::as_str) {
                Some("completed") => {
                    let raw_output = v.get("output").and_then(Value::as_str).unwrap_or_default();
                    let trimmed_start = raw_output.trim_start();
                    let looks_structured_json = trimmed_start.starts_with('{')
                        || trimmed_start.starts_with('[')
                        || trimmed_start.starts_with("```json");
                    let final_output = if !offline_sources.is_empty()
                        && !trimmed_start.is_empty()
                        && !looks_structured_json
                        && !raw_output.starts_with("Note: Shell network access is disabled")
                    {
                        format!(
                            "Note: Shell network access is disabled in this run, so external sources ({}) could not be reached from shell commands.\n\n{raw_output}",
                            offline_sources.join(", ")
                        )
                    } else {
                        raw_output.to_owned()
                    };
                    let output = Zeroizing::new(final_output.into_bytes());
                    // The role the hub admitted the turn's dispatch as (through any failover).
                    let executed_role = v
                        .get("executed_role")
                        .and_then(|r| serde_json::from_value::<CanonicalRole>(r.clone()).ok());
                    let provider = v
                        .pointer("/selected/instance_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    // Every step that produced content (a plan, a spec, a change, a test) is an
                    // author: a later review must not be one of them, nor resume their session.
                    if !is_review && !is_triage {
                        let vendor = v
                            .get("vendor")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_ascii_lowercase)
                            .or_else(|| provider.as_deref().and_then(|id| hub.account_vendor(id)));
                        match vendor {
                            Some(v_name) => {
                                delivery.author_vendors.insert(v_name);
                                if let Some(author) = &provider {
                                    delivery
                                        .captured_author_ids
                                        .insert(author.to_ascii_lowercase());
                                }
                            }
                            None => {
                                delivery.unknown_author_vendor = true;
                            }
                        }
                        if let Some(author) = &provider {
                            record_author(
                                &mut delivery.authors,
                                tamma_providers::model_kinds::TurnAuthor {
                                    provider_instance_id: author.clone(),
                                    models: tamma_providers::model_kinds::TurnModels::read(&v),
                                },
                            );
                        }
                    }
                    let review_details = is_review.then(|| reviewer_verdict_details(&output));
                    let verdict = review_details
                        .as_ref()
                        .map(|d| d.as_ref().map(|(approved, _)| *approved));
                    let open_issues = review_details
                        .flatten()
                        .map(|(_, open)| open)
                        .unwrap_or_default();
                    let local_over_48k = diff.as_deref().is_some_and(|d| d.len() > 48 * 1024)
                        && provider
                            .as_deref()
                            .is_some_and(|id| hub.is_local_unknown_window_account(id));
                    let partial_yes = is_review
                        && !is_triage
                        && verdict == Some(Some(true))
                        && (bounded_diff.as_ref().is_some_and(|b| b.partial) || local_over_48k);
                    // Never mark delivery approved or persist an approval verdict when the
                    // reviewer only saw part of the diff or used an unknown-window local model.
                    delivery.approved = !partial_yes && verdict == Some(Some(true));
                    if delivery.approved {
                        delivery.refused = false;
                    }
                    // A plan or step output this computer could not save would leave later steps
                    // or completion checks reading stale or missing state: fail closed instead of
                    // reporting `Succeeded`. Skip saving incomplete reviews with no verdict.
                    let mut output_unsaved = false;
                    let mut plan_unsaved = false;
                    let mut scratch_failure_note: Option<String> = None;
                    if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref())
                    {
                        let raw_text = String::from_utf8_lossy(&output);
                        let text_to_keep = if is_step_result_envelope(&raw_text) {
                            match w.try_run_scratch_dir(&wf.workflow_id) {
                                Ok(scratch_for_step) => match self.maybe_materialize_step_result(
                                    &raw_text,
                                    !permissions.write && !matrix_mutates_tree,
                                    &scratch_for_step,
                                    Some(&cwd),
                                    &d.stage_id,
                                    d.step_seq,
                                ) {
                                    Ok(Some(normalized)) => normalized,
                                    Ok(None) => raw_text.into_owned(),
                                    Err(err) => {
                                        tracing::warn!(
                                            error = %err,
                                            stage = %d.stage_id,
                                            "step result files or serialization failed validation"
                                        );
                                        output_unsaved = true;
                                        String::new()
                                    }
                                },
                                Err(io_err) => {
                                    let reason = describe_scratch_error(&io_err);
                                    tracing::warn!(
                                        error = %io_err,
                                        reason,
                                        stage = %d.stage_id,
                                        "could not create private scratch folder for step result; refusing to fall back to project folder"
                                    );
                                    // Preserve the AI's raw reply in the run if possible so it is
                                    // never lost silently, without touching the project folder or
                                    // any shared temp directory.
                                    let kept = verdict != Some(None)
                                        && w.keep_cloud_output(
                                            wf,
                                            ctx.run_id,
                                            role.as_str(),
                                            &d.stage_id,
                                            d.step_seq,
                                            &raw_text,
                                        )
                                        .is_ok();
                                    scratch_failure_note = Some(if kept {
                                        format!(
                                            "Tamma could not create its private folder for this run ({reason}). The project folder was not modified, and the AI's reply was kept in the run."
                                        )
                                    } else {
                                        format!(
                                            "Tamma could not create its private folder for this run ({reason}). The AI's reply could not be saved and this step will need to be run again."
                                        )
                                    });
                                    output_unsaved = true;
                                    String::new()
                                }
                            }
                        } else {
                            raw_text.into_owned()
                        };
                        if !output_unsaved && verdict != Some(None) {
                            // Kept on this computer for later steps (the server gets a hash).
                            if let Err(e) = w.keep_cloud_output(
                                wf,
                                ctx.run_id,
                                role.as_str(),
                                &d.stage_id,
                                d.step_seq,
                                &text_to_keep,
                            ) {
                                tracing::warn!(
                                    error = %e,
                                    stage = %d.stage_id,
                                    "could not save the cloud step's local output"
                                );
                                output_unsaved = true;
                            }
                        }
                        if output_unsaved {
                            delivery.approved = false;
                            if is_review && !is_triage {
                                let _ = w.record_cloud_review(wf, false, &open_issues);
                            }
                        } else if is_review && !is_triage && !partial_yes {
                            let _ = w.record_cloud_review(wf, delivery.approved, &open_issues);
                        } else if role == Role::Repairer {
                            // Items the repairer found already met, with why: the next pre-merge
                            // ask check reads them with the change.
                            if let Err(e) = w.record_ask_replies(wf, &text_to_keep) {
                                tracing::warn!(error = %e, "could not keep the repair's replies to the ask check");
                            }
                        } else if plans {
                            let tasks = serde_json::from_slice::<Value>(&output)
                                .ok()
                                .and_then(|v| v["tasks"].as_array().cloned())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|t| {
                                            t.as_str()
                                                .or_else(|| t["title"].as_str())
                                                .or_else(|| t["summary"].as_str())
                                                // The audited planning cells name a task by its description.
                                                .or_else(|| t["description"].as_str())
                                                .map(str::to_owned)
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .filter(|v| !v.is_empty())
                                .unwrap_or_else(|| vec![format!("Complete {}", d.stage_id)]);
                            if let Err(e) = w.record_cloud_plan(wf, tasks) {
                                tracing::warn!(error = %e, "could not save the cloud run's plan");
                                plan_unsaved = true;
                            }
                        }
                    }
                    let (status, review_approved, note) = if plan_unsaved || output_unsaved {
                        (CallStatus::Failed, None, Some("step.failed".into()))
                    } else if partial_yes {
                        // A yes on a partial diff (or from an unknown-window local model) never
                        // passes at any automation level: send `blocked` with a short code only
                        // (no filenames to the server) and surface the local notice through
                        // `wait_note`, scoped strictly to this wait.
                        let branch = self.current_worktree_branch();
                        let notice = if bounded_diff.as_ref().is_some_and(|b| b.partial) {
                            tamma_workflows::cloud_inputs::format_partial_review_notice(
                                bounded_diff.as_ref().expect("partial diff"),
                                branch.as_deref(),
                            )
                        } else {
                            let mut m = "This local model can't read the whole change (its active context window is unknown). Use a cloud reviewer or review on your own, then try again.".to_owned();
                            if let Some(b) = branch.as_deref() {
                                m.push_str(&format!(
                                    "\nStopping keeps your work on branch `{b}` (and in the run's folder)."
                                ));
                            } else {
                                m.push_str("\nStopping keeps your work in the run's folder.");
                            }
                            m
                        };
                        let full_hash = full_diff_sha256.clone().unwrap_or_default();
                        self.record_partial_review_block(
                            delivery,
                            tamma_workflows::cloud_inputs::PartialReviewBlock {
                                hash: full_hash,
                                note: notice,
                                run_id: ctx.run_id.to_owned(),
                                stage_id: d.stage_id.clone(),
                                step_seq: d.step_seq,
                            },
                        );
                        (CallStatus::Blocked, None, Some("review_partial".into()))
                    } else if is_review_vote {
                        if is_review && !is_triage {
                            self.clear_partial_review_block(delivery);
                        }
                        // D15-2: on review-vote stages, a valid reject vote reports `succeeded`
                        // with `review_approved: false` (so Brain counts it as a reject vote
                        // rather than a step failure); a malformed/missing verdict returns
                        // `needs_revision` with `review_approved: None` so Brain retries cleanly
                        // without corrupting the vote tally.
                        match verdict {
                            Some(Some(approved)) => (CallStatus::Succeeded, Some(approved), None),
                            Some(None) => (
                                CallStatus::NeedsRevision,
                                None,
                                Some("review.missing_verdict".into()),
                            ),
                            None => (CallStatus::Succeeded, None, None),
                        }
                    } else {
                        if is_review && !is_triage {
                            self.clear_partial_review_block(delivery);
                        }
                        (
                            match verdict {
                                Some(None) => CallStatus::Blocked,
                                Some(Some(false)) => CallStatus::NeedsRevision,
                                _ => CallStatus::Succeeded,
                            },
                            verdict.map(|v| v.unwrap_or(false)),
                            (verdict == Some(None)).then(|| "review.missing_verdict".into()),
                        )
                    };
                    if status == CallStatus::Succeeded && !is_triage {
                        if let (Some(w), Some(wf)) =
                            (self.workflows.upgrade(), self.workflow.as_ref())
                        {
                            if let Err(e) = w.record_cloud_result(
                                wf,
                                ctx.run_id,
                                &d.stage_id,
                                d.step_seq,
                                &String::from_utf8_lossy(&output),
                            ) {
                                tracing::warn!(error = %e, "could not persist cloud step result");
                            }
                        }
                    }
                    let mut report = std::collections::BTreeMap::new();
                    let mut result = None;
                    if is_review && !is_triage && !partial_yes && !output_unsaved && !plan_unsaved {
                        if let (Some(Some(approved)), Some(field)) =
                            (verdict, d.expects_review_progress())
                        {
                            if let (Some(w), Some(wf)) =
                                (self.workflows.upgrade(), self.workflow.as_ref())
                            {
                                let blocking_ids =
                                    tamma_workflows::review_progress::extract_blocking_finding_ids(
                                        &output,
                                    );
                                let change_sha = delivery
                                    .change
                                    .as_ref()
                                    .and_then(|c| c["head"].as_str())
                                    .or_else(|| {
                                        delivery
                                            .verified
                                            .then_some(delivery.checked_tree.as_deref())
                                            .flatten()
                                    });
                                let tests_green = delivery.last_verify_passed.unwrap_or(true);
                                match w.judge_catalog_review_round(
                                    wf,
                                    ctx.run_id,
                                    &d.stage_id,
                                    approved,
                                    blocking_ids.as_deref(),
                                    tests_green,
                                    None,
                                    change_sha,
                                ) {
                                    Ok(progress) => {
                                        let code = progress.as_str().to_owned();
                                        report.insert(
                                            field,
                                            tamma_brain_client::ReportValue::Text(code.clone()),
                                        );
                                        result = Some(code);
                                    }
                                    Err(e) => {
                                        tracing::warn!(
                                            error = %e,
                                            stage = %d.stage_id,
                                            "could not evaluate catalog review progress"
                                        );
                                    }
                                }
                            }
                        }
                    }
                    CallOutcome {
                        review_approved,
                        status,
                        note,
                        local_detail: scratch_failure_note,
                        artifacts: vec![Artifact {
                            kind: if role == Role::Planner && d.stage_id == "clarify" {
                                DocumentKind::Summary
                            } else {
                                document_kind(role)
                            },
                            bytes: output,
                            summary: format!("{} turn output", role.as_str()),
                        }],
                        executed_role,
                        result,
                        report,
                        ..Default::default()
                    }
                }
                Some("failed") => {
                    if in_worktree {
                        delivery.invalidate_verification();
                    }
                    CallOutcome::failed("provider_turn.failed")
                }
                _ => {
                    if in_worktree {
                        delivery.invalidate_verification();
                    }
                    CallOutcome::blocked("provider_turn.no_route")
                }
            },
            Err(e) => {
                if in_worktree {
                    delivery.invalidate_verification();
                }
                match e
                    .data
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str)
                {
                    Some(RESTRICTIONS_UNENFORCED) => CallOutcome::blocked(RESTRICTIONS_UNENFORCED),
                    Some(
                        r @ ("provider_turn.invalid_turn_budget"
                        | "provider_turn.invalid_tool_allowlist"),
                    ) => CallOutcome::blocked(r),
                    Some("spend_over_limit" | "level_lowered" | "level_check_unavailable") => {
                        CallOutcome::blocked("governance.denied")
                    }
                    Some("workflow_cancelled") => CallOutcome::blocked("cancelled"),
                    // No chain matches this role: nothing can serve the turn locally.
                    _ if e.code == tamma_core::ErrorCode::NotFound => {
                        CallOutcome::blocked("provider_turn.no_route")
                    }
                    _ => CallOutcome::failed(format!("provider_turn.{}", e.code.code())),
                }
            }
        }
    }

    /// Runs `f` as a heavy step of this step's run (#959), a check of `family`: it waits in the machine-load line
    /// as the flow says, and every long-lived program it starts is recorded for the run, so a
    /// check left running after the run ends is stopped with the rest (#958). Without a run
    /// there is nothing to wait for or record against.
    fn for_run<T>(
        &self,
        family: &str,
        f: impl FnOnce() -> T,
    ) -> Result<T, tamma_workflows::WorkflowError> {
        match (self.workflows.upgrade(), &self.workflow) {
            (Some(w), Some(wf)) => {
                let step = tamma_workflows::machine::HeavyStep::Check(family);
                w.heavy_step(Some(&wf.workflow_id), step, || {
                    tamma_core::long_lived::recording(w.run_recorder(&wf.workflow_id), f)
                })
            }
            _ => Ok(f()),
        }
    }

    /// [`Self::guard_tests`] before the checks, which pass on a weakened test. The repairer
    /// reads why nothing ran.
    fn guard_before_checks(
        &self,
        ctx: &StepContext<'_>,
        delivery: &mut Delivery,
    ) -> Result<Option<GuardedTests>, Box<CallOutcome>> {
        self.guard_tests(&ctx.directive.stage_id, delivery)
            .inspect_err(|rejected| {
                if let Some(note) = &delivery.refused_tests {
                    if rejected.note.as_deref() == Some(EXISTING_TESTS_EDITED) {
                        delivery.check_output = note.clone();
                    }
                }
            })
    }

    fn verify_gate(
        &self,
        ctx: &StepContext<'_>,
        checks: &[String],
        delivery: &mut Delivery,
    ) -> CallOutcome {
        if checks.is_empty() || checks.len() > 16 {
            delivery.invalidate_verification();
            return CallOutcome::blocked("governance.denied");
        }
        // Reuse cached passing verify_gate result when the worktree fingerprint has not changed
        // since Tamma last ran and passed all requested checks.
        if let (Some(root), Some(cache)) = (self.worktree.get(), delivery.verify_cache.as_ref()) {
            let git = tamma_git::Git::system().ok();
            if let Some(fp) =
                tamma_workflows::devruns::worktree_floors::worktree_fingerprint(git.as_ref(), root)
            {
                if cache.covers(&fp, checks) {
                    let output = Zeroizing::new(cache.output.as_bytes().to_vec());
                    // The fingerprint is what `git status` lists, and an agent can keep a file
                    // out of that.
                    if let Err(rejected) = self.guard_before_checks(ctx, delivery) {
                        return *rejected;
                    }
                    let tests_req = checks
                        .iter()
                        .any(|c| matches!(c.as_str(), "test" | "tests"));
                    let lint_req = checks.iter().any(|c| c == "lint");
                    return CallOutcome {
                        status: CallStatus::Succeeded,
                        artifacts: vec![Artifact {
                            kind: DocumentKind::TestReport,
                            bytes: output,
                            summary: "verification gate results (cached, worktree unchanged)"
                                .into(),
                        }],
                        tests_passed: tests_req.then_some(true),
                        lint_passed: lint_req.then_some(true),
                        ..Default::default()
                    };
                }
            }
        }
        delivery.invalidate_verification();
        // What an earlier check or a failed delivery said is stale from here, even when these
        // checks do not run: a later reviewer or repairer never reads it as this round's.
        delivery.check_output.clear();
        if self
            .workflows
            .upgrade()
            .is_some_and(|w| w.unless_shutting_down().is_err())
        {
            return CallOutcome::failed(tamma_brain_client::STOPPING);
        }
        if ctx.cancel.is_cancelled() {
            return CallOutcome::failed("verify_gate.cancelled");
        }
        let confirmed = self.commands();
        if confirmed.is_empty() {
            return CallOutcome::blocked("governance.denied");
        }
        // Each confirmed check is also gated below as what it runs. Use `ask_cloud_action` so a
        // real "no" from the person or a rule is always `governance.denied` (never `STOPPING`),
        // while shutdown or cancellation returns `STOPPING` / `verify_gate.cancelled`.
        let gate_answer = match self.workflows.upgrade() {
            Some(w) => match w.ask_cloud_action(
                self.workflow.as_ref(),
                "tool:test_run",
                "Run the project checks?",
                None,
                || ctx.cancel.is_cancelled(),
            ) {
                Ok(ans) => ans,
                Err(_) if w.unless_shutting_down().is_err() || ctx.cancel.is_cancelled() => {
                    tamma_workflows::engine::CloudAnswer::NotAsked
                }
                Err(_) => tamma_workflows::engine::CloudAnswer::Refused,
            },
            None => tamma_workflows::engine::CloudAnswer::NotAsked,
        };
        match gate_answer {
            tamma_workflows::engine::CloudAnswer::Allowed => {}
            tamma_workflows::engine::CloudAnswer::Refused => {
                return CallOutcome::blocked("governance.denied");
            }
            tamma_workflows::engine::CloudAnswer::NotAsked => {
                if self
                    .workflows
                    .upgrade()
                    .is_some_and(|w| w.unless_shutting_down().is_err())
                {
                    return CallOutcome::failed(tamma_brain_client::STOPPING);
                }
                if ctx.cancel.is_cancelled() {
                    return CallOutcome::failed("verify_gate.cancelled");
                }
                return CallOutcome::blocked("governance.denied");
            }
        }
        if !self.ensure_worktree(ctx) {
            if self
                .workflows
                .upgrade()
                .is_some_and(|w| w.unless_shutting_down().is_err())
            {
                return CallOutcome::failed(tamma_brain_client::STOPPING);
            }
            if ctx.cancel.is_cancelled() {
                return CallOutcome::failed("verify_gate.cancelled");
            }
            return CallOutcome::blocked("governance.denied");
        }
        let Some(root) = self.worktree.get() else {
            return CallOutcome::blocked("verify_gate.no_workspace");
        };
        let guarded = match self.guard_before_checks(ctx, delivery) {
            Ok(guarded) => guarded,
            Err(rejected) => return *rejected,
        };
        let verify_git = tamma_git::Git::system().ok();
        let fp_before = tamma_workflows::devruns::worktree_floors::worktree_fingerprint(
            verify_git.as_ref(),
            root,
        );
        // With a recorded change, the checks run on that commit. Without one (a checks-only
        // playbook, or one like Lite `issue-to-pr` whose implement stage never commits), they
        // run on the worktree as it is, and its tree is recorded below for a later delivery.
        // It is the tree the existing-test guard compared, never a second look.
        let tree_before = guarded
            .and_then(|g| g.tree)
            .filter(|_| delivery.change.is_none());
        // What a check may run, read-only, as the step's own shell calls are read. It reads
        // tammad's own environment (no `inherited_env`), on purpose: a check runs from an
        // emptied environment that gets only some of tammad's variables back (`PATH`, `HOME`, the
        // temp and toolchain folders), so what tammad has is everything the check could inherit.
        // A variable tammad has and the check lacks can only make Tamma more cautious about which
        // names are present; on the confined path a value the check sees may differ from tammad's.
        let check_policy = tamma_providers::approvals::ReadPolicy {
            commands: confirmed.clone(),
            project_checks: self.check_pin(),
            workflow_step: true,
            ..Default::default()
        };
        let matches_commit = || match (&delivery.change, self.workflows.upgrade(), &self.workflow) {
            (Some(change), Some(w), Some(wf)) => w.cloud_checkout_matches(wf, change),
            (None, _, _) => true,
            _ => false,
        };
        if !matches_commit() {
            return CallOutcome::failed("verify_gate.changed_checkout");
        }
        // The checks run in the agent's own sandbox where the host has one (TAM-110): the
        // same policy for the worktree and the run's scratch folder as a turn's commands.
        let sandbox = self.hub.as_ref().and_then(|h| h.confining_sandbox());
        let local_servers = self
            .hub
            .as_ref()
            .is_some_and(|h| h.local_test_server_enabled());
        let scratch = match (self.workflows.upgrade(), &self.workflow) {
            (Some(w), Some(wf)) => w.run_scratch_dir(&wf.workflow_id),
            _ => None,
        };
        let mut tests: Option<bool> = None;
        let mut lint: Option<bool> = None;
        let mut build_ok = true;
        let mut report = String::new();
        // A gate where every requested check was skipped ran nothing: it proves nothing.
        let mut ran = false;
        for check in checks.iter().take(16) {
            let configured = match check.as_str() {
                "test" | "tests" => Some(("tests", "test_command")),
                "build" => Some(("build", "build_command")),
                "lint" => Some(("lint", "lint_command")),
                _ => None,
            }
            .and_then(|(family, key)| {
                self.workflow
                    .as_ref()
                    .and_then(|wf| {
                        serde_json::from_value::<Vec<String>>(wf.params[key].clone()).ok()
                    })
                    .map(|argv| (family, argv))
            });
            let Some((family, argv)) = configured.or_else(|| check_command(root, check)) else {
                // A build step is optional: a project without one (a plain Node package) names
                // no `build_command`, and no default build applies. Nothing runs and nothing
                // passes: the report says so, and the tests still decide the result. A set but
                // unreadable command, and every other check, still blocks.
                if optional_check_unset(check, self.workflow.as_ref()) {
                    report.push_str(&format!("{}: not configured\n", sanitize_id(check)));
                    delivery
                        .check_output
                        .push_str(&format!("{}: not configured\n", sanitize_id(check)));
                    continue;
                }
                return CallOutcome::blocked("verify_gate.unknown_check");
            };
            if ctx.cancel.is_cancelled() {
                return CallOutcome::failed("verify_gate.cancelled");
            }
            if !confirmed.contains(&argv) {
                return CallOutcome::blocked("governance.denied");
            }
            // Gated as what it runs: a confirmed check unchanged since the run's base commit is
            // `test.run`; a build, or a check whose pinned script or hooks changed, is not. The
            // pin covers the command, not the code it runs (tests the agent may have edited):
            // `test.run` holds only while that code runs in the agent's own sandbox, or, on a
            // host without one, while the worktree is still as at the base commit (TAM-110).
            let gate = |confinement: CheckConfinement| {
                let gate_policy = tamma_providers::approvals::ReadPolicy {
                    sandbox_verified: matches!(confinement, CheckConfinement::Sandboxed),
                    ..check_policy.clone()
                };
                let Some((command, (action, level))) =
                    shlex::try_join(argv.iter().map(String::as_str))
                        .ok()
                        .and_then(|command| {
                            let gated = shell_gate(
                                &gate_policy,
                                Some(root),
                                &ApprovalRequest {
                                    request_id: "verify-check".into(),
                                    tool_name: "Bash".into(),
                                    input: serde_json::json!({ "command": command }),
                                    tool_use_id: None,
                                    suggestions: None,
                                    tool_set: None,
                                },
                                confinement,
                            )?;
                            Some((command, gated))
                        })
                else {
                    return tamma_workflows::engine::CloudAnswer::Refused;
                };
                let summary = shell_card_summary(&command, &action, &gate_policy.commands);
                if !matches!(confinement, CheckConfinement::Sandboxed) {
                    let explicitly_opted_in = action == TEST_RUN_UNSANDBOXED_MODIFIED
                        && !matches!(confinement, CheckConfinement::SandboxFailed)
                        && self.workflows.upgrade().is_some_and(|w| {
                            w.decide_action(&action).is_ok_and(|res| {
                                res.decision == tamma_workflows::governance::Decision::Automated
                            })
                        });
                    let ask_computer_only = cfg!(windows)
                        || matches!(confinement, CheckConfinement::SandboxFailed)
                        || (action != "test.run" && !explicitly_opted_in);
                    if ask_computer_only {
                        let Some(w) = self.workflows.upgrade() else {
                            return tamma_workflows::engine::CloudAnswer::NotAsked;
                        };
                        // Keep policy deny rules on the classified action enforced before any
                        // run-scoped check approval.
                        if w.decide_action(&action).is_ok_and(|res| {
                            res.decision == tamma_workflows::governance::Decision::Denied
                        }) || (action == TEST_RUN_UNSANDBOXED_MODIFIED
                            && w.decide_action(TEST_RUN).is_ok_and(|res| {
                                res.decision == tamma_workflows::governance::Decision::Denied
                            }))
                        {
                            return tamma_workflows::engine::CloudAnswer::Refused;
                        }
                        // If the check asks for a reason other than the missing sandbox (such as
                        // an edited pinned script or an action whose own level is above the
                        // unsandboxed shell level), keep its own always-ask gate intact.
                        let pin_changed = check_policy
                            .project_checks
                            .as_ref()
                            .and_then(|pin| pin.verify(root, &argv))
                            .is_some_and(|v| {
                                matches!(
                                    v,
                                    tamma_providers::project_checks::Verdict::Changed { .. }
                                )
                            });
                        let unsandboxed_level =
                            tamma_decide::matrix::shipped_matrix().unsandboxed_shell_level();
                        let only_missing_sandbox = !pin_changed
                            && (action == TEST_RUN
                                || level <= unsandboxed_level
                                || (action == TEST_RUN_UNSANDBOXED_MODIFIED
                                    && shell_gate(
                                        &tamma_providers::approvals::ReadPolicy {
                                            sandbox_verified: true,
                                            ..check_policy.clone()
                                        },
                                        Some(root),
                                        &ApprovalRequest {
                                            request_id: "verify-check".into(),
                                            tool_name: "Bash".into(),
                                            input: serde_json::json!({ "command": &command }),
                                            tool_use_id: None,
                                            suggestions: None,
                                            tool_set: None,
                                        },
                                        CheckConfinement::Sandboxed,
                                    )
                                    .is_some_and(
                                        |(_, sandboxed_level)| sandboxed_level <= unsandboxed_level,
                                    )));
                        if only_missing_sandbox {
                            let check_scope = self
                                .workflow
                                .as_ref()
                                .and_then(|wf| wf.params["repo_path"].as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(Path::new)
                                .unwrap_or(root);
                            return match w.authorize_unconfined_check_for_unconfined_exec(
                                self.workflow.as_ref(),
                                Some(check_scope),
                                &argv,
                                || ctx.cancel.is_cancelled(),
                            ) {
                                tamma_workflows::engine::CheckAuth::Allowed => {
                                    tamma_workflows::engine::CloudAnswer::Allowed
                                }
                                tamma_workflows::engine::CheckAuth::Declined => {
                                    tamma_workflows::engine::CloudAnswer::Refused
                                }
                                tamma_workflows::engine::CheckAuth::NotAsked => {
                                    tamma_workflows::engine::CloudAnswer::NotAsked
                                }
                            };
                        }
                        let mut unconfined_card = summary;
                        let note = "This check is not locked to the project copy on this computer.";
                        unconfined_card.shared = format!("{note} {}", unconfined_card.shared);
                        unconfined_card.local = format!("{note} {}", unconfined_card.local);
                        return self.allowed_computer_only_answer(
                            ctx,
                            &action,
                            "Run this project check without the sandbox lock?",
                            &unconfined_card,
                        );
                    }
                }
                self.allowed_described_answer(
                    ctx,
                    &action,
                    level,
                    "Run this project check?",
                    &summary,
                )
            };
            let mut confinement = match (&sandbox, &scratch) {
                (Some(_), Some(_)) => CheckConfinement::Sandboxed,
                // A sandbox but no run scratch folder to confine the check in: it cannot run
                // as the agent's commands do.
                (Some(_), None) => CheckConfinement::SandboxFailed,
                (None, _) => CheckConfinement::Unsandboxed,
            };
            let output = loop {
                match gate(confinement) {
                    tamma_workflows::engine::CloudAnswer::Allowed => {}
                    tamma_workflows::engine::CloudAnswer::Refused => {
                        return CallOutcome::blocked("governance.denied");
                    }
                    tamma_workflows::engine::CloudAnswer::NotAsked => {
                        if self
                            .workflows
                            .upgrade()
                            .is_some_and(|w| w.unless_shutting_down().is_err())
                        {
                            return CallOutcome::failed(tamma_brain_client::STOPPING);
                        }
                        if ctx.cancel.is_cancelled() {
                            return CallOutcome::failed("verify_gate.cancelled");
                        }
                        return CallOutcome::blocked("governance.denied");
                    }
                }
                ran = true;
                match (confinement, &sandbox, &scratch) {
                    (CheckConfinement::Sandboxed, Some(sandbox), Some(scratch)) => {
                        let started = self.for_run(family, || {
                            if self
                                .workflows
                                .upgrade()
                                .is_some_and(|w| w.unless_shutting_down().is_err())
                                || ctx.cancel.is_cancelled()
                            {
                                return Ok(None);
                            }
                            run_check_confined(
                                sandbox,
                                scratch,
                                local_servers,
                                root,
                                &argv,
                                ctx,
                                &self.agent_pids,
                            )
                            .map(Some)
                        });
                        let started = match started {
                            Ok(started) => started,
                            Err(e) => return held_out(&e),
                        };
                        match started {
                            Ok(Some(output)) => break output,
                            Ok(None) => {
                                if self
                                    .workflows
                                    .upgrade()
                                    .is_some_and(|w| w.unless_shutting_down().is_err())
                                {
                                    return CallOutcome::failed(tamma_brain_client::STOPPING);
                                }
                                return CallOutcome::failed("verify_gate.cancelled");
                            }
                            // It never started: asked again as the same command unconfirmed
                            // (`shell.run.local`), and run only if that is allowed. Never run
                            // unconfined at `test.run`.
                            Err(e) => {
                                tracing::warn!(
                                    code = e.code(),
                                    "a project check could not start in the sandbox"
                                );
                                confinement = CheckConfinement::SandboxFailed;
                            }
                        }
                    }
                    // No sandbox on this host (gated as above), or the sandbox failed and the
                    // check was allowed as an unconfirmed command.
                    _ => {
                        match self.for_run(family, || {
                            if self
                                .workflows
                                .upgrade()
                                .is_some_and(|w| w.unless_shutting_down().is_err())
                                || ctx.cancel.is_cancelled()
                            {
                                return None;
                            }
                            Some(run_bounded(root, &argv, ctx, &self.agent_pids))
                        }) {
                            Ok(Some(output)) => break output,
                            Ok(None) => {
                                if self
                                    .workflows
                                    .upgrade()
                                    .is_some_and(|w| w.unless_shutting_down().is_err())
                                {
                                    return CallOutcome::failed(tamma_brain_client::STOPPING);
                                }
                                return CallOutcome::failed("verify_gate.cancelled");
                            }
                            Err(e) => return held_out(&e),
                        }
                    }
                }
            };
            let passed = output.passed();
            delivery.check_output.push_str(&output.output_tail);
            delivery.check_output.push('\n');
            if ctx.cancel.is_cancelled() {
                return CallOutcome::failed("verify_gate.cancelled");
            }
            report.push_str(&format!(
                "{}: {}\n",
                sanitize_id(check),
                if passed { "pass" } else { "fail" }
            ));
            if family == "build" {
                build_ok &= passed;
                continue;
            }
            let slot = if family == "lint" {
                &mut lint
            } else {
                &mut tests
            };
            *slot = Some(slot.unwrap_or(true) && passed);
        }
        if !ran {
            return CallOutcome::blocked("verify_gate.nothing_ran");
        }
        if !matches_commit() {
            return CallOutcome::failed("verify_gate.changed_checkout");
        }
        // Later steps (the repairer, the reviewer) read what Tamma measured here.
        if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
            let _ = w.keep_live_evidence(&wf.workflow_id, "checks", &delivery.check_output);
        }
        let ok = build_ok && tests.unwrap_or(true) && lint.unwrap_or(true);
        delivery.last_verify_passed = Some(ok);
        delivery.verified = ok
            && tests == Some(true)
            && (self
                .workflow
                .as_ref()
                .is_none_or(|wf| wf.params["lint_command"].is_null())
                || lint == Some(true));
        // The tree the checks ran on, for a later delivery to commit; nothing is committed
        // here, so a checks-only playbook never commits or asks to. A check that changed the
        // worktree (a non-ignored coverage file, say) leaves it unequal to this tree, so that
        // delivery refuses (`cloud_commit_tree`) instead of committing an unchecked tree.
        if delivery.verified && delivery.change.is_none() {
            delivery.checked_tree = tree_before;
        } else if !delivery.verified {
            delivery.checked_tree = None;
        }
        if ok {
            let fp_after = tamma_workflows::devruns::worktree_floors::worktree_fingerprint(
                verify_git.as_ref(),
                root,
            );
            if let (Some(before), Some(after)) = (fp_before.as_deref(), fp_after) {
                if before == after {
                    delivery.verify_cache =
                        Some(tamma_workflows::devruns::worktree_floors::VerifyCache::new(
                            after,
                            checks,
                            report.clone(),
                        ));
                }
            }
        }
        CallOutcome {
            status: if ok {
                CallStatus::Succeeded
            } else {
                CallStatus::NeedsRevision
            },
            artifacts: vec![Artifact {
                kind: DocumentKind::TestReport,
                bytes: Zeroizing::new(report.into_bytes()),
                summary: "verification gate results".into(),
            }],
            tests_passed: tests,
            lint_passed: lint,
            ..Default::default()
        }
    }

    fn review_diff(&self, ctx: &StepContext<'_>, delivery: &Delivery) -> Result<Vec<u8>, ()> {
        let change = delivery.change.as_ref().ok_or(())?;
        let root = self.worktree.get().ok_or(())?;
        if !self.allowed(
            ctx,
            "tool:git_operations.read",
            "Read the changes proposed for review?",
        ) {
            return Err(());
        }
        let git = tamma_git::Git::system().map_err(|_| ())?;
        let git = tamma_git::repo_guard::for_checks(&git, root, false).map_err(|_| ())?;
        let result = git
            .cmd(root)
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                change["base_oid"].as_str().ok_or(())?,
                change["head"].as_str().ok_or(())?,
                "--",
            ])
            .run()
            .map_err(|_| ())?;
        Ok(result.stdout)
    }

    fn working_tree_review_diff(
        &self,
        ctx: &StepContext<'_>,
    ) -> Result<(Vec<u8>, Vec<String>), ()> {
        let root = self.worktree.get().ok_or(())?;
        let git = tamma_git::Git::system().map_err(|_| ())?;
        // Verify repository identity first (failing closed on damaged `.git`, including a
        // damaged nested `.git` inside a healthy parent repository). Plain non-git folders
        // (e.g. triage runs without a checkout) have no working-tree diff to attach.
        match crate::workflow_forge::check_is_git_repo(&git, root) {
            Ok(false) => return Ok((Vec::new(), Vec::new())),
            Err(_) => return Err(()),
            Ok(true) => {}
        }
        // Managed review worktrees must resolve as their own repository top-level so a
        // checkout that lost its `.git` entry inside a healthy parent repository can never
        // pull unrelated parent changes into the review.
        let toplevel = git
            .cmd(root)
            .args(["rev-parse", "--show-toplevel"])
            .run()
            .map_err(|_| ())?;
        if toplevel.code != Some(0) {
            return Err(());
        }
        let top_text = toplevel.text();
        if !crate::workflow_forge::same_real_path(Path::new(top_text.trim()), root) {
            return Err(());
        }
        // Distinguish a genuinely unborn branch from a corrupt or unreadable HEAD/branch
        // reference (which must fail closed). A branch is genuinely unborn only when HEAD is a
        // valid symbolic ref under `refs/heads/`, its loose ref file does not exist on disk,
        // and `for-each-ref` succeeds with no matching ref (including packed-refs).
        let is_unborn = match git.cmd(root).args(["rev-parse", "--verify", "HEAD"]).run() {
            Ok(out) if out.code == Some(0) => false,
            _ => {
                let sym = git
                    .cmd(root)
                    .args(["symbolic-ref", "-q", "HEAD"])
                    .run()
                    .map_err(|_| ())?;
                let ref_name = sym.text().trim().to_owned();
                if sym.code != Some(0) || !ref_name.starts_with("refs/heads/") {
                    return Err(());
                }
                let ref_path_out = git
                    .cmd(root)
                    .args(["rev-parse", "--git-path", &ref_name])
                    .run()
                    .map_err(|_| ())?;
                if ref_path_out.code != Some(0) {
                    return Err(());
                }
                let ref_path_text = ref_path_out.text();
                let raw_path = Path::new(ref_path_text.trim());
                let full_ref_path = if raw_path.is_absolute() {
                    raw_path.to_path_buf()
                } else {
                    root.join(raw_path)
                };
                match std::fs::symlink_metadata(&full_ref_path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    _ => return Err(()),
                }
                let refs = git
                    .cmd(root)
                    .args(["for-each-ref", "--", &ref_name])
                    .run()
                    .map_err(|_| ())?;
                if refs.code == Some(0) && refs.text().trim().is_empty() {
                    // Genuinely unborn branch (no commits yet): diff against Git's empty tree
                    // and include untracked files so pending changes are never silently skipped.
                    true
                } else {
                    return Err(());
                }
            }
        };
        if !self.allowed(
            ctx,
            "tool:git_operations.read",
            "Read the changes proposed for review?",
        ) {
            return Err(());
        }
        let git = tamma_git::repo_guard::for_checks(&git, root, false).map_err(|_| ())?;
        let diff_base = if is_unborn {
            let fmt = git
                .cmd(root)
                .args(["rev-parse", "--show-object-format"])
                .run()
                .map_err(|_| ())?;
            if fmt.code != Some(0) {
                return Err(());
            }
            if fmt.text().trim() == "sha256" {
                "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
            } else {
                "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
            }
        } else {
            "HEAD"
        };
        let diff_out = git
            .cmd(root)
            .args(["diff", "--no-ext-diff", "--no-textconv", diff_base, "--"])
            .run()
            .map_err(|_| ())?;
        if diff_out.code != Some(0) {
            return Err(());
        }
        let mut out = diff_out.stdout;
        let mut omitted_oversized = Vec::new();
        let untracked = git
            .cmd(root)
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .run()
            .map_err(|_| ())?;
        if untracked.code != Some(0) {
            return Err(());
        }
        for raw in untracked
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
        {
            let rel = std::str::from_utf8(raw).map_err(|_| ())?;
            let comps: Vec<&std::ffi::OsStr> = Path::new(rel)
                .components()
                .map(|c| match c {
                    std::path::Component::Normal(seg) => Ok(seg),
                    _ => Err(()),
                })
                .collect::<Result<Vec<_>, ()>>()?;
            let Some((leaf, dirs)) = comps.split_last() else {
                return Err(());
            };
            enum UntrackedEntry {
                Symlink(String),
                File(std::fs::File),
                Other,
            }
            #[cfg(unix)]
            let entry = {
                use rustix::fs::{AtFlags, FileType, Mode, OFlags, CWD};
                const DIR_FLAGS: OFlags = OFlags::DIRECTORY
                    .union(OFlags::NOFOLLOW)
                    .union(OFlags::CLOEXEC)
                    .union(OFlags::RDONLY);
                let mut dir_fd =
                    rustix::fs::openat(CWD, root, DIR_FLAGS, Mode::empty()).map_err(|_| ())?;
                for d in dirs {
                    dir_fd = rustix::fs::openat(&dir_fd, *d, DIR_FLAGS, Mode::empty())
                        .map_err(|_| ())?;
                }
                let st = rustix::fs::statat(&dir_fd, *leaf, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|_| ())?;
                match FileType::from_raw_mode(st.st_mode) {
                    FileType::Symlink => {
                        let target =
                            rustix::fs::readlinkat(&dir_fd, *leaf, Vec::new()).map_err(|_| ())?;
                        UntrackedEntry::Symlink(target.to_string_lossy().into_owned())
                    }
                    FileType::RegularFile => {
                        let fd = rustix::fs::openat(
                            &dir_fd,
                            *leaf,
                            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                            Mode::empty(),
                        )
                        .map_err(|_| ())?;
                        UntrackedEntry::File(std::fs::File::from(fd))
                    }
                    _ => UntrackedEntry::Other,
                }
            };
            #[cfg(not(unix))]
            let entry = {
                let mut cur = root.to_path_buf();
                for d in dirs {
                    cur.push(d);
                    let m = std::fs::symlink_metadata(&cur).map_err(|_| ())?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(());
                    }
                }
                cur.push(leaf);
                let meta = cur.symlink_metadata().map_err(|_| ())?;
                if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(&cur).map_err(|_| ())?;
                    UntrackedEntry::Symlink(target.to_string_lossy().into_owned())
                } else if meta.file_type().is_file() {
                    let f = tamma_core::private_dir::open_regular_nofollow(&cur).map_err(|_| ())?;
                    UntrackedEntry::File(f)
                } else {
                    UntrackedEntry::Other
                }
            };
            match entry {
                UntrackedEntry::Symlink(link_target) => {
                    if !out.is_empty() && !out.ends_with(b"\n") {
                        out.push(b'\n');
                    }
                    out.extend_from_slice(
                        format!(
                            "diff --git a/{rel} b/{rel}\nnew file mode 120000\n--- /dev/null\n+++ b/{rel}\n+{link_target}\n"
                        )
                        .as_bytes(),
                    );
                }
                UntrackedEntry::File(f) => {
                    use std::io::Read;
                    const MAX_UNTRACKED_REVIEW_BYTES: u64 = 2 * 1024 * 1024;
                    if !out.is_empty() && !out.ends_with(b"\n") {
                        out.push(b'\n');
                    }
                    let fd_meta = f.metadata().map_err(|_| ())?;
                    if !fd_meta.is_file() {
                        return Err(());
                    }
                    if fd_meta.len() > MAX_UNTRACKED_REVIEW_BYTES {
                        omitted_oversized.push(rel.to_owned());
                        out.extend_from_slice(
                            format!(
                                "diff --git a/{rel} b/{rel}\nnew file mode 100644\n# content not shown: too large to review ({} bytes)\n",
                                fd_meta.len()
                            )
                            .as_bytes(),
                        );
                        continue;
                    }
                    let mut bytes = Vec::new();
                    f.take(MAX_UNTRACKED_REVIEW_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|_| ())?;
                    if bytes.len() as u64 > MAX_UNTRACKED_REVIEW_BYTES {
                        omitted_oversized.push(rel.to_owned());
                        out.extend_from_slice(
                            format!(
                                "diff --git a/{rel} b/{rel}\nnew file mode 100644\n# content not shown: too large to review (>{MAX_UNTRACKED_REVIEW_BYTES} bytes)\n",
                            )
                            .as_bytes(),
                        );
                        continue;
                    }
                    match std::str::from_utf8(&bytes) {
                        Ok(text) => {
                            out.extend_from_slice(
                                format!("diff --git a/{rel} b/{rel}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel}\n").as_bytes(),
                            );
                            for line in text.lines() {
                                out.push(b'+');
                                out.extend_from_slice(line.as_bytes());
                                out.push(b'\n');
                            }
                        }
                        Err(_) => {
                            out.extend_from_slice(
                                format!("diff --git a/{rel} b/{rel}\nnew file mode 100644\nBinary files /dev/null and b/{rel} differ\n").as_bytes(),
                            );
                        }
                    }
                }
                UntrackedEntry::Other => {}
            }
        }
        Ok((out, omitted_oversized))
    }

    fn sync_branch(&self, ctx: &StepContext<'_>, delivery: &mut Delivery) -> CallOutcome {
        if !self.allowed(
            ctx,
            "agent-action:implement-task",
            "Sync this worktree branch with its base branch?",
        ) {
            return CallOutcome {
                status: CallStatus::Blocked,
                changed: Some(false),
                note: Some("governance.denied".into()),
                ..Default::default()
            };
        }
        if !self.ensure_worktree(ctx) {
            return CallOutcome {
                status: CallStatus::Blocked,
                changed: Some(false),
                note: Some("git_action.no_workspace".into()),
                ..Default::default()
            };
        }
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return CallOutcome {
                status: CallStatus::Blocked,
                changed: Some(false),
                note: Some("git_action.no_workspace".into()),
                ..Default::default()
            };
        };
        match w.cloud_sync(wf, delivery.change.as_ref()) {
            Ok((
                tamma_git::BranchSyncOutcome::Synced {
                    changed,
                    base_moved,
                    base_unread,
                    ..
                },
                updated,
            )) => {
                if let Some(change) = updated {
                    delivery.change = Some(change);
                }
                // The checks compared the tests with the base from before. The server verifies again
                // on `changed` only, so it is also set when `HEAD` already held the new base:
                // else the run would arrive at its delivery with nothing verified.
                let changed = changed || base_moved;
                if changed {
                    delivery.invalidate_verification();
                    let _ = w.record_cloud_review(wf, false, &[]);
                }
                // The run goes on as it is. Only this computer is told why nothing came in.
                let local_detail = base_unread.map(|why| {
                    match why {
                        tamma_git::BaseUnread::NotFetched => {
                            "The base branch could not be fetched from the remote, so nothing \
new was merged from it."
                        }
                        tamma_git::BaseUnread::NotOnRemote => {
                            "There is no such base branch on the remote, so there was nothing to \
merge from it. Push the base branch to have it synced."
                        }
                    }
                    .to_owned()
                });
                if let Some(detail) = &local_detail {
                    let _ = w.keep_live_evidence(
                        &wf.workflow_id,
                        &format!("step:{}:base_not_fetched", ctx.directive.stage_id),
                        detail,
                    );
                }
                CallOutcome {
                    status: CallStatus::Succeeded,
                    changed: Some(changed),
                    local_detail,
                    ..Default::default()
                }
            }
            Ok((tamma_git::BranchSyncOutcome::Conflict { .. }, _)) => {
                delivery.invalidate_verification();
                CallOutcome {
                    status: CallStatus::Blocked,
                    changed: Some(false),
                    note: Some("git_action.sync_conflict".into()),
                    ..Default::default()
                }
            }
            Err(e) => {
                // `cloud_sync` may have moved HEAD before persistence failed, so fail closed and
                // invalidate all verification state alongside approval.
                delivery.invalidate_verification();
                // The merge would bring in a secret file: stopped before it started.
                if e.is_blocked_secret() {
                    return CallOutcome {
                        status: CallStatus::Blocked,
                        changed: Some(false),
                        note: Some(BLOCKED_SECRET.into()),
                        ..Default::default()
                    };
                }
                CallOutcome {
                    status: CallStatus::Failed,
                    changed: Some(false),
                    note: Some("git_action.failed".into()),
                    ..Default::default()
                }
            }
        }
    }

    /// A Tamma AI delivery stage (protocol v2): `push` sends the reviewed branch to its remote,
    /// `merge` merges it into its base locally (the fallback when a push or pull request is
    /// denied). What the stage reports:
    /// * `denied`: a push in a project with no git remote, or the person refused the review
    ///   ("Accept the review and deliver this change?"). The run takes its fallback instead of
    ///   holding for an approval that cannot help.
    /// * `needs_approval`: the change is not verified and approved yet.
    /// * `done`: the effect ran.
    /// * failed (no outcome): the project's remotes could not be read, the effect failed, or
    ///   its own gate (push / merge) was declined; the run's retry and escalation apply.
    fn deliver_stage(
        &self,
        ctx: &StepContext<'_>,
        key: &str,
        delivery: &mut Delivery,
    ) -> CallOutcome {
        let denied = |note: &str| CallOutcome {
            action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
            ..CallOutcome::blocked(note)
        };
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return CallOutcome::blocked("git_action.requires_approval");
        };
        if key == "push" {
            // An unreadable repository (missing git, moved folder, ownership error) still fails
            // honestly instead of falling into the local delivery path. A readable project with
            // no git remote flows through `CloudDelivery::Push` so the run continues to
            // `open_pull_request` (approved local merge) while reporting `git_action.no_remote`.
            if let Err(e) = project_has_remote(wf) {
                // The cause stays in this computer's log; the Brain hears the code only.
                tracing::warn!(error = %e, "could not read the project's git remotes");
                return CallOutcome::failed("git_action.failed");
            }
        }
        if delivery.refused {
            return denied("governance.denied");
        }
        if !delivery.verified || !delivery.approved {
            return CallOutcome::blocked("git_action.requires_approval");
        }
        if !self.allowed(
            ctx,
            "document-type:review",
            "Accept the review and deliver this change?",
        ) {
            return denied("governance.denied");
        }
        let change = match self.deliverable_change(ctx, &w, wf, delivery) {
            Ok(change) => change,
            Err(outcome) => return *outcome,
        };
        let effects = if key == "push" {
            tamma_workflows::engine::CloudDelivery::Push
        } else {
            tamma_workflows::engine::CloudDelivery::LocalMerge
        };
        let out = undelivered(
            &w,
            wf,
            &change,
            delivery,
            w.cloud_deliver_effects(wf, &change, effects, || ctx.cancel.is_cancelled()),
        );
        if out.status == CallStatus::Blocked && out.note.as_deref() == Some("review_partial") {
            let note = delivery
                .done_checks
                .as_deref()
                .map(|s| s.to_string())
                .unwrap_or_default();
            self.record_partial_review_block(
                delivery,
                tamma_workflows::cloud_inputs::PartialReviewBlock {
                    hash: String::new(),
                    note,
                    run_id: ctx.run_id.to_owned(),
                    stage_id: ctx.directive.stage_id.clone(),
                    step_seq: ctx.directive.step_seq,
                },
            );
        }
        out
    }

    /// The verified, reviewed change to deliver. A recorded commit is delivered as it is (the
    /// effect dispatch refuses it if the checkout moved since). With none (the Lite
    /// `issue-to-pr` implement stage never commits), the worktree is committed here, behind
    /// the same gate as the explicit `commit` action, and only while it still holds exactly
    /// the tree the verify gate checked: an edit made after the checks or the review is never
    /// committed or shipped.
    fn deliverable_change(
        &self,
        ctx: &StepContext<'_>,
        w: &Workflows,
        wf: &WorkflowRow,
        delivery: &mut Delivery,
    ) -> Result<Value, Box<CallOutcome>> {
        if let Some(change) = &delivery.change {
            return Ok(change.clone());
        }
        let failed = |why: &str| {
            tracing::warn!("{why}: nothing is delivered");
            Box::new(CallOutcome::failed("git_action.failed"))
        };
        let Some(checked) = delivery.checked_tree.clone() else {
            return Err(failed("no verified tree to deliver"));
        };
        if w.cloud_checkout_tree(wf).as_deref() != Some(checked.as_str()) {
            return Err(failed("the worktree changed after its checks"));
        }
        if !self.allowed(ctx, COMMIT_ACTION, COMMIT_TITLE) {
            return Err(Box::new(CallOutcome {
                action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
                ..CallOutcome::blocked("governance.denied")
            }));
        }
        // The commit card can wait for the person: the commit itself checks the tree it
        // records against the checked tree, so an edit made meanwhile is never committed.
        match w.cloud_commit_tree(
            wf,
            &format!("commit-{}-{}", ctx.run_id, ctx.directive.step_seq),
            &checked,
        ) {
            Ok(change) => {
                delivery.change = Some(change.clone());
                Ok(change)
            }
            // A secret file in what the commit records: nothing is committed.
            Err(e) if e.is_blocked_secret() => Err(Box::new(CallOutcome::blocked(BLOCKED_SECRET))),
            Err(e) => {
                tracing::warn!(error = %e, "could not commit the checked work");
                Err(Box::new(CallOutcome::failed("git_action.failed")))
            }
        }
    }

    /// A stage whose own call is `commit`. It reports what git holds:
    /// * `done`: the run's branch is at a commit of what the worktree holds, made here or by an
    ///   agent since Tamma's last one (the approval then says what is in it). A restart between
    ///   the commit and its report finds that commit: no second one, and nobody is asked again.
    /// * `denied`: the person or the rules refused; nothing was committed here.
    /// * [`NOTHING_TO_COMMIT`], with no outcome: the branch has nothing new. The cell
    ///   has no outcome for it, so it is not reported as one of the others.
    /// * succeeded, with no outcome: the same after a model's turn. The turn is the step's work
    ///   and may change no file (it wrote a plan or a report), so the step does not fail for it.
    /// * [`COMMIT_LOST`], with no outcome: the last commit Tamma made, or the one the run started
    ///   from, is gone.
    /// * `needs_revision`, with no outcome: an existing test was edited ([`Self::guard_tests`]).
    /// * `failed`, or `blocked` for a secret file, with no outcome: nothing was committed, or
    ///   the question could not be asked.
    fn commit_step(
        &self,
        ctx: &StepContext<'_>,
        w: &Workflows,
        wf: &WorkflowRow,
        turn: &str,
        delivery: &mut Delivery,
    ) -> CallOutcome {
        use tamma_brain_client::protocol::ActionOutcome;
        use tamma_workflows::engine::CloudAnswer;
        let mut asked_at = None;
        let made = w.cloud_commit_made(wf, turn);
        if !made {
            // Before anything is asked, also when no agent committed anything: something it left
            // running can still commit while the approval waits.
            asked_at = match w.cloud_head(wf) {
                Ok(at) => at,
                Err(e) => return commit_failed(&e),
            };
            let own = asked_at
                .as_deref()
                .map_or(Ok(None), |at| w.cloud_agent_commits(wf, at));
            let own = match own {
                Ok(own) => own,
                Err(e) => return commit_failed(&e),
            };
            let card = own.as_ref().map(agent_commits_card);
            let answer = w.ask_cloud_action(
                Some(wf),
                COMMIT_ACTION,
                COMMIT_TITLE,
                card.as_ref().map(CardText::as_summary),
                || ctx.cancel.is_cancelled(),
            );
            match answer {
                Ok(CloudAnswer::Allowed) => {}
                Ok(CloudAnswer::Refused) => {
                    return CallOutcome {
                        action_outcome: Some(ActionOutcome::Denied),
                        ..CallOutcome::blocked("governance.denied")
                    }
                }
                Ok(CloudAnswer::NotAsked) => return CallOutcome::failed("git_action.failed"),
                Err(e) => return commit_failed(&e),
            }
        }
        if !self.ensure_worktree(ctx) {
            return CallOutcome::failed("git_action.failed");
        }
        if !made && asked_at.is_none() {
            // There was no checkout yet: it is where it was just made.
            asked_at = match w.cloud_head(wf) {
                Ok(Some(at)) => Some(at),
                Ok(None) => return CallOutcome::failed("git_action.failed"),
                Err(e) => return commit_failed(&e),
            };
        }
        // The existing tests, as before any other commit: the commit records exactly the tree that
        // was checked, also when an agent committed it. One this step already made was checked then.
        let mut checked = None;
        if !made {
            match self.guard_tests(&ctx.directive.stage_id, delivery) {
                Err(rejected) => return *rejected,
                Ok(None) => {}
                Ok(Some(GuardedTests { tree: None, .. })) => {
                    delivery.invalidate_verification();
                    delivery.change = None;
                    return CallOutcome::failed("git_action.failed");
                }
                Ok(Some(GuardedTests { tree, .. })) => checked = tree,
            }
        }
        match w.cloud_commit_step(wf, turn, asked_at.as_deref(), checked.as_deref()) {
            Ok(Some(change)) => {
                delivery.invalidate_verification();
                delivery.change = Some(change);
                CallOutcome {
                    action_outcome: Some(ActionOutcome::Done),
                    ..CallOutcome::default()
                }
            }
            // Nothing moved, so what was verified, and the change it holds, still stand.
            Ok(None) if has_model_turn(ctx.directive) => CallOutcome::default(),
            Ok(None) => CallOutcome::failed(NOTHING_TO_COMMIT),
            Err(e) => {
                delivery.invalidate_verification();
                delivery.change = None;
                commit_failed(&e)
            }
        }
    }

    fn git_action(&self, ctx: &StepContext<'_>, key: &str, delivery: &mut Delivery) -> CallOutcome {
        if key == "sync" {
            return self.sync_branch(ctx, delivery);
        }
        if matches!(key, "push" | "merge" | "open_pull_request") {
            delivery.done_checks = None;
        }
        if matches!(key, "push" | "merge") {
            return self.deliver_stage(ctx, key, delivery);
        }
        if matches!(
            key,
            "commit" | "commit_work_in_progress" | "open_pull_request"
        ) {
            let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
                return CallOutcome::blocked("git_action.requires_approval");
            };
            if key == "open_pull_request" {
                if delivery.refused {
                    return CallOutcome {
                        action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
                        ..CallOutcome::blocked("governance.denied")
                    };
                }
                if !delivery.verified || !delivery.approved {
                    return CallOutcome::blocked("git_action.requires_approval");
                }
                if !self.allowed(
                    ctx,
                    "document-type:review",
                    "Accept the review and deliver this change?",
                ) {
                    return CallOutcome {
                        action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
                        ..CallOutcome::blocked("governance.denied")
                    };
                }
                let change = match self.deliverable_change(ctx, &w, wf, delivery) {
                    Ok(change) => change,
                    Err(outcome) => return *outcome,
                };
                let out = undelivered(
                    &w,
                    wf,
                    &change,
                    delivery,
                    w.cloud_deliver_effects(
                        wf,
                        &change,
                        tamma_workflows::engine::CloudDelivery::PullRequest,
                        || ctx.cancel.is_cancelled(),
                    ),
                );
                if out.status == CallStatus::Blocked
                    && out.note.as_deref() == Some("review_partial")
                {
                    let note = delivery
                        .done_checks
                        .as_deref()
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    self.record_partial_review_block(
                        delivery,
                        tamma_workflows::cloud_inputs::PartialReviewBlock {
                            hash: String::new(),
                            note,
                            run_id: ctx.run_id.to_owned(),
                            stage_id: ctx.directive.stage_id.clone(),
                            step_seq: ctx.directive.step_seq,
                        },
                    );
                }
                return out;
            }
            let turn = format!("commit-{}-{}", ctx.run_id, ctx.directive.step_seq);
            if commits_as_its_own_call(ctx.directive) {
                return self.commit_step(ctx, &w, wf, &turn, delivery);
            }
            match w.ask_cloud_action(Some(wf), COMMIT_ACTION, COMMIT_TITLE, None, || {
                ctx.cancel.is_cancelled()
            }) {
                Ok(tamma_workflows::engine::CloudAnswer::Allowed) => {}
                Ok(tamma_workflows::engine::CloudAnswer::Refused) => {
                    return CallOutcome {
                        action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
                        ..CallOutcome::blocked("governance.denied")
                    };
                }
                Ok(tamma_workflows::engine::CloudAnswer::NotAsked) | Err(_) => {
                    return CallOutcome::failed("git_action.failed");
                }
            }
            if self.ensure_worktree(ctx) {
                delivery.invalidate_verification();
                // Before the commit, and the commit records exactly the tree that was checked:
                // an agent's own commit of a weakened test stays behind it in the branch's
                // history, but what is delivered never holds it.
                let committed = match self.guard_tests(&ctx.directive.stage_id, delivery) {
                    Err(rejected) => return *rejected,
                    Ok(None) => w.cloud_commit(wf, &turn),
                    Ok(Some(GuardedTests { tree: None, .. })) => {
                        delivery.change = None;
                        return CallOutcome::failed("git_action.failed");
                    }
                    Ok(Some(GuardedTests {
                        tree: Some(tree), ..
                    })) => w.cloud_commit_tree(wf, &turn, &tree),
                };
                // A secret file in what the commit records: nothing is committed, and Brain
                // reads the contract's `blocked-secret`.
                if committed.as_ref().is_err_and(|e| e.is_blocked_secret()) {
                    delivery.change = None;
                    return CallOutcome::blocked(BLOCKED_SECRET);
                }
                delivery.change = committed.ok();
                if delivery.change.is_some() {
                    return CallOutcome::default();
                }
            }
            return CallOutcome::failed("git_action.failed");
        }
        let git_args: &[&str] = match key {
            "status" => &["status", "--porcelain"],
            "diff_stat" => &["diff", "--no-ext-diff", "--no-textconv", "--stat"],
            _ => return CallOutcome::failed("git_action.unsupported"),
        };
        let action = if key == "status" {
            "tool:git_status"
        } else {
            "tool:git_operations.read"
        };
        if !self.allowed(ctx, action, "Inspect the project changes?") {
            return CallOutcome::blocked("governance.denied");
        }
        // The run's changes live in its own worktree; the project folder is the person's.
        if self.workflow.is_some() && !self.ensure_worktree(ctx) {
            return CallOutcome::blocked("git_action.no_workspace");
        }
        let Some(root) = self.root() else {
            return CallOutcome::blocked("git_action.no_workspace");
        };
        let Ok(git) = tamma_git::Git::system()
            .and_then(|g| tamma_git::repo_guard::for_checks(&g, &root, false))
        else {
            return CallOutcome::failed("git_action.failed");
        };
        if git.cmd(&root).args(git_args).run().is_ok() {
            CallOutcome::default()
        } else {
            CallOutcome::failed("git_action.failed")
        }
    }
}

impl DaemonExecutor {
    /// A confirmed project command for a check family (`tests`, `lint`): the work run's own
    /// command, or the fixed table's, and only when the person confirmed it.
    fn confirmed_command(&self, root: &Path, family: &str, key: &str) -> Option<Vec<String>> {
        let confirmed = self.commands();
        self.workflow
            .as_ref()
            .and_then(|wf| serde_json::from_value::<Vec<String>>(wf.params[key].clone()).ok())
            .or_else(|| check_command(root, family).map(|(_, argv)| argv))
            .filter(|argv| confirmed.contains(argv))
    }

    /// Verifies that the local step output for `(run_id, stage_id)` still exists, is not
    /// truncated, and recomputes to exact SHA-256 `expected_sha256`. Fails closed if any check
    /// fails or if the stored digest disagrees with the live text.
    fn plan_hash_matches_current(
        &self,
        run_id: &str,
        stage_id: &str,
        expected_sha256: &str,
    ) -> bool {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return false;
        };
        let Ok(Some(step)) = w.cloud_step_output_by_stage(&wf.workflow_id, run_id, stage_id) else {
            return false;
        };
        step.verified_untruncated_sha256().as_deref() == Some(expected_sha256)
    }

    /// Returns true iff `bind_key` was explicitly approved by the person in `run_id` AND the
    /// bound local step output still matches the exact SHA-256 shown at approval time.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn verify_approved_plan_hash(&self, run_id: &str, bind_key: &str) -> bool {
        let recorded = self
            .approved_plan_hashes
            .lock()
            .ok()
            .and_then(|map| map.get(&(run_id.to_owned(), bind_key.to_owned())).cloned());
        let Some(entry) = recorded else {
            return false;
        };
        self.plan_hash_matches_current(run_id, &entry.stage_id, &entry.sha256)
    }

    /// Resolves a `tracker_action` key against the shipped action matrix, checks local
    /// governance/approval (consuming a single-use `action_approval` grant from the same run
    /// when `params` are absent and any bound plan hash still matches), and returns a closed
    /// blocked reason if unknown, denied, or not yet implemented on Desktop (never silently
    /// succeeding).
    fn tracker_action(
        &self,
        ctx: &StepContext<'_>,
        action: &str,
        params: Option<&Value>,
    ) -> CallOutcome {
        let Some(matrix_id) = resolve_tracker_matrix_id(action) else {
            return CallOutcome {
                local_detail: Some(format!(
                    "unknown tracker_action key `{action}`: not in the shipped action matrix"
                )),
                ..CallOutcome::blocked("tracker_action.unknown_action")
            };
        };
        let is_file_issue = action.trim() == tamma_brain_client::protocol::file_issue::ACTION_KEY;
        let parsed_file_issue = if is_file_issue {
            match file_issue::parse_tracker_file_issue_params(params) {
                Ok(issue) => Some(issue),
                Err(reason) => return CallOutcome::failed(reason),
            }
        } else {
            None
        };
        // A prior `action_approval` human wait in this same run counts ONCE for the exact
        // parameterless action key — and only when any bound plan hash still matches the
        // current untruncated local step output. If `params` are present or the plan changed,
        // fall through to the local governance gate so the person is asked again.
        let grant = self.approved_actions.lock().ok().and_then(|mut map| {
            let key = (ctx.run_id.to_owned(), matrix_id.to_owned());
            if params.is_some() && matches!(map.get(&key), Some(ApprovedActionGrant::Unbound)) {
                None
            } else {
                map.remove(&key)
            }
        });
        let mut must_ask_human = false;
        let pre_approved = match grant {
            None => false,
            Some(ApprovedActionGrant::Unbound) => true,
            Some(ApprovedActionGrant::BoundPlan { stage_id, sha256 }) => {
                if params.is_none()
                    && self.plan_hash_matches_current(ctx.run_id, &stage_id, &sha256)
                {
                    true
                } else {
                    must_ask_human = true;
                    false
                }
            }
            Some(ApprovedActionGrant::RequireHuman) => {
                must_ask_human = true;
                false
            }
        };
        let gate_action = if is_file_issue {
            tamma_brain_client::protocol::file_issue::ACTION_KEY
        } else {
            matrix_id
        };
        let prompt = match &parsed_file_issue {
            Some(issue) => issue.approval_question(),
            None => format!("Allow tracker action `{matrix_id}`?"),
        };
        let forced_prompt = match &parsed_file_issue {
            Some(issue) => format!("Plan changed — {}", issue.approval_question()),
            None => format!("Plan changed — re-approve tracker action `{matrix_id}`?"),
        };
        let authorized = if pre_approved {
            true
        } else if must_ask_human {
            self.allowed_forced_human(ctx, gate_action, &forced_prompt)
        } else {
            self.allowed(ctx, gate_action, &prompt)
        };
        if !authorized {
            return CallOutcome {
                action_outcome: Some(tamma_brain_client::protocol::ActionOutcome::Denied),
                ..CallOutcome::blocked("tracker_action.denied")
            };
        }
        if let Some(issue) = parsed_file_issue {
            let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
                return CallOutcome::blocked(tamma_brain_client::protocol::file_issue::UNSUPPORTED);
            };
            return file_issue::outcome_of(w.file_tracker_issue(
                &wf.project_id,
                &issue,
                &tamma_workflows::deferred_issue::command_id(ctx.run_id, &issue.title),
                true,
            ));
        }
        // Known matrix key, approved (or auto-allowed), but Desktop has no generic tracker
        // mutation executor for `tracker_action` yet: return blocked with a closed reason,
        // NEVER as done.
        CallOutcome {
            local_detail: Some(format!(
                "tracker action `{matrix_id}` is recognized in the action matrix but has no Desktop executor yet"
            )),
            ..CallOutcome::blocked("tracker_action.unsupported")
        }
    }

    /// Drives an issue cycle's `desktop-coding` child through the coding driver here.
    fn run_coding_child(
        &self,
        child: tamma_brain_client::protocol::SubWorkflowSpawn,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> tamma_brain_client::BrainResult<tamma_brain_client::ChildRun> {
        use tamma_brain_client::protocol::ChildOutcome;
        use tamma_brain_client::BrainClientError;
        if !child.directive.reads_stages.is_empty() || !child.reads_stages.is_empty() {
            return Err(BrainClientError::Protocol(
                "coding child does not support reads_stages".into(),
            ));
        }
        let (Some(w), Some(work)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return Err(BrainClientError::NoWorkspace);
        };
        if !self.allowed_until(cancel, "tool:test_run", "Run the project checks?") {
            return Err(BrainClientError::NoWorkspace);
        }
        let Some(root) = self.ensure_worktree_until(cancel) else {
            return Err(BrainClientError::NoWorkspace);
        };
        // What was asked; the requirements, the answers, the plan, the test specification and
        // the review reach every turn of the child from the work run, read fresh each turn.
        let request = tamma_workflows::engine::work_request_text(&work.params);
        let start = tamma_workflows::devruns::DevStart {
            kind: tamma_workflows::devruns::Kind::Coding,
            project_id: work.project_id.clone(),
            thread_id: None,
            work_workflow_id: work.workflow_id.clone(),
            work_stage: String::new(),
            parent_run_id: None,
            request,
            labels: tamma_workflows::devruns::labels_of(&work.params),
            worktree: root.clone(),
            origin: "issue".into(),
            request_id: Some(work.workflow_id.clone()),
            test_command: self.confirmed_command(&root, "tests", "test_command"),
            lint_command: self.confirmed_command(&root, "lint", "lint_command"),
            // The child's own change is what it reviews: its base is where it starts.
            base_oid: head_oid(&root),
            single_session: false,
            direct_fix_reason: None,
        };
        let directive = child.directive;
        // The issue cycle stops (cancelled, or the work run ended): the child stops with it,
        // even before its row exists.
        let watcher = tokio::runtime::Handle::try_current().ok().map(|h| {
            let (cancel, weak) = (cancel.clone(), self.workflows.clone());
            let (work_id, remote) = (work.workflow_id.clone(), child.child_run_id.clone());
            h.spawn(async move {
                cancel.cancelled().await;
                if let Some(w) = weak.upgrade() {
                    let stopped =
                        tokio::task::spawn_blocking(move || w.devrun_stop_child(&work_id, &remote))
                            .await;
                    if let Ok(Err(e)) = stopped {
                        tracing::warn!(error = %e, "could not stop the coding child");
                    }
                }
            })
        });
        let stopped = || cancel.is_cancelled();
        let ran = w.devrun_run_child(
            tamma_workflows::devruns::DevChild {
                start,
                remote_run_id: child.child_run_id,
                token: child.child_run_token,
                stage_id: directive.stage_id.clone(),
                step_seq: directive.step_seq,
                brief: directive.compiled_brief.clone(),
                brain_role: Some(directive.role.as_str().to_owned()),
            },
            &stopped,
        );
        if let Some(h) = watcher {
            h.abort();
        }
        drop(directive);
        let (status, token) = ran.map_err(|e| {
            let code = e.stable_code().unwrap_or("DEVRUN.CHILD.FAILED");
            // The cycle's cancel token is set (a cancel, a shutdown or a sign-out): a child that
            // ended short with it (stopped before its row existed) ends the cycle cancelled, not
            // failed. Its own code is still logged; any other code than the stop's at warn, as
            // it may be a real error that came with the cancel.
            if cancel.is_cancelled() {
                if code == "DEVRUN.CHILD.STOPPED" {
                    tracing::info!(error_code = code, "coding child stopped: cancel token set");
                } else {
                    tracing::warn!(error_code = code, "coding child failed: cancel token set");
                }
                return BrainClientError::Cancelled;
            }
            BrainClientError::Protocol(format!("coding child: {code}"))
        })?;
        let outcome = match status.as_str() {
            "completed" => ChildOutcome::Completed,
            "escalated" => ChildOutcome::Escalated,
            _ => ChildOutcome::Halted,
        };
        // Propagate every coding child (and debug hand-off) author into the parent cycle's
        // author list so the parent review enforces author independence across child turns.
        // Fail closed if child author evidence cannot be loaded.
        let child_authors = w.devrun_work_authors(&work.workflow_id).map_err(|e| {
            BrainClientError::Protocol(format!("could not load coding child authors: {e}"))
        })?;
        let mut delivery = self
            .delivery
            .lock()
            .map_err(|_| BrainClientError::Protocol("delivery lock poisoned".into()))?;
        for a in child_authors {
            let vendor = self
                .hub
                .as_ref()
                .and_then(|hub| hub.account_vendor(&a.provider_instance_id));
            match vendor {
                Some(v) => {
                    delivery.author_vendors.insert(v);
                    delivery
                        .captured_author_ids
                        .insert(a.provider_instance_id.to_ascii_lowercase());
                }
                None => {
                    delivery.unknown_author_vendor = true;
                }
            }
            if !delivery.authors.iter().any(|o| o.same(&a)) {
                delivery.authors.push(a);
            }
        }
        drop(delivery);
        Ok(tamma_brain_client::ChildRun {
            outcome,
            completion_proof: token,
            cancelled: status == "cancelled",
        })
    }

    /// An engine 8 `match` step's locked output and the hash the step was given, which its
    /// turn's inputs pin ([`tamma_workflows::cloud_inputs::CloudStep::pinned`]). `Ok(None)` for
    /// any other step; `Err` when the lock is gone (the turn does not run: `hash_missing`).
    fn pinned_output(
        &self,
        run_id: &str,
        d: &tamma_brain_client::protocol::StepDirective,
    ) -> Result<Option<(tamma_workflows::cloud_inputs::StepRow, String)>, ()> {
        let Ok(Some(tamma_brain_client::step_output::HashRule::Match { name, sha256 })) =
            tamma_brain_client::step_output::HashRule::of(d)
        else {
            return Ok(None);
        };
        let row = tamma_brain_client::ExactCallExecutor::hash_lock(self, run_id, &name).ok_or(())?;
        Ok(Some((step_row(&row), sha256)))
    }

    /// Validates `StepDirective.reads_stages` and enforces the mutating-step stop BEFORE any
    /// approval prompt, worktree creation, `expect_cloud_plan`, or non-provider exact call
    /// (`GitAction`, `FileIssue`, `sync`, triage writes). Returns `Some(CallOutcome::blocked)`
    /// when the directive must not run; `None` when execution may proceed.
    fn preflight_reads_stages(&self, ctx: &StepContext<'_>) -> Option<CallOutcome> {
        let d = ctx.directive;
        if d.reads_stages.is_empty() {
            return None;
        }
        let mutating = directive_is_mutating(d);
        match (self.workflows.upgrade(), self.workflow.as_ref()) {
            (Some(w), Some(wf)) => {
                let step = tamma_workflows::cloud_inputs::CloudStep {
                    role: d.role.as_str(),
                    stage_id: &d.stage_id,
                    step_seq: d.step_seq,
                    run_id: ctx.run_id,
                    diff: None,
                    checks: None,
                    live_turn_id: None,
                    reads_stages: &d.reads_stages,
                    mutating,
                    pinned: None,
                };
                match w.check_cloud_reads_stages(wf, &step) {
                    Ok(()) => None,
                    Err(e) => Some(CallOutcome::blocked(reads_stages_error_reason(&e))),
                }
            }
            _ => {
                if tamma_workflows::cloud_inputs::validate_reads_stages(
                    &d.stage_id,
                    &d.reads_stages,
                )
                .is_err()
                {
                    return Some(CallOutcome::blocked("inputs.invalid_reads_stages"));
                }
                if mutating {
                    return Some(CallOutcome::blocked("inputs.stage_missing"));
                }
                None
            }
        }
    }
}

/// The local result of a check gate, kept for later steps' `reads_stages`: its outcome with
/// Tamma's own check output. `None` for a call whose result is kept elsewhere (a provider
/// turn keeps its reply, `file_issue` its filing) or has none to read.
fn app_step_result(call: &ExactCall, outcome: &CallOutcome, check_output: &str) -> Option<String> {
    let status = match outcome.status {
        CallStatus::Succeeded => "succeeded",
        CallStatus::NeedsRevision => "needs_revision",
        CallStatus::Failed => "failed",
        CallStatus::Blocked => "blocked",
    };
    let value = match call {
        ExactCall::VerifyGate { .. } => serde_json::json!({
            "status": status,
            "note": outcome.note,
            "tests_passed": outcome.tests_passed,
            "lint_passed": outcome.lint_passed,
            "checks": check_output,
        }),
        // `file_issue` keeps its own result (`persist_local_filing`).
        _ => return None,
    };
    serde_json::to_string_pretty(&value).ok()
}

/// A turn whose inputs could not be built. An engine 8 `match` step whose locked output changed,
/// or is no longer kept whole, at the time the turn reads it fails like the driver's own check
/// (`hash_changed`, `hash_missing`); anything else blocks with its reads reason.
fn turn_inputs_refused(e: &tamma_workflows::WorkflowError) -> CallOutcome {
    match e.stable_code() {
        Some(tamma_workflows::inputs::LOCKED_OUTPUT_CHANGED) => CallOutcome::failed("hash_changed"),
        Some(tamma_workflows::inputs::LOCKED_OUTPUT_MISSING) => CallOutcome::failed("hash_missing"),
        _ => CallOutcome::blocked(reads_stages_error_reason(e)),
    }
}

/// The workflow store's name for a saved step output the driver names.
fn step_row(row: &tamma_brain_client::SavedRow) -> tamma_workflows::cloud_inputs::StepRow {
    tamma_workflows::cloud_inputs::StepRow {
        stage_id: row.stage_id.clone(),
        step_seq: row.step_seq,
        role: row.role.clone(),
    }
}

fn reads_stages_error_reason(e: &tamma_workflows::WorkflowError) -> &'static str {
    match e.stable_code() {
        Some(tamma_workflows::inputs::STAGE_OUTPUT_MISSING) => "inputs.stage_missing",
        Some(tamma_workflows::inputs::STAGE_OUTPUT_TRUNCATED) => "inputs.stage_truncated",
        Some(tamma_workflows::inputs::INVALID_READS_STAGES) => "inputs.invalid_reads_stages",
        _ => "inputs.missing",
    }
}

/// True when any call on `directive` may modify files, repositories, trackers, or external
/// state (not read-only). Evaluated across the whole directive so a read-only turn paired with
/// a mutating `GitAction` / `FileIssue` / triage write stops closed before any call runs.
fn directive_is_mutating(directive: &tamma_brain_client::protocol::StepDirective) -> bool {
    if directive.stage_id == "sync" {
        return true;
    }
    if tamma_brain_client::triage::is_desktop_triage_bookkeeping_stage(&directive.stage_id) {
        return true;
    }
    let default_call;
    let calls: &[ExactCall] = if directive.exact_calls.is_empty() {
        default_call = [tamma_brain_client::driver::default_turn(directive)];
        &default_call
    } else {
        &directive.exact_calls
    };
    calls.iter().any(|call| match call {
        ExactCall::ProviderTurn {
            role,
            allowed_tools,
            ..
        } => match TurnPermissions::for_call(*role, allowed_tools) {
            Ok(p) => p.is_mutating(),
            Err(_) => true,
        },
        ExactCall::GitAction { action_key, .. } => {
            !matches!(action_key.as_str(), "status" | "diff_stat")
        }
        ExactCall::FileIssue(_)
        | ExactCall::TrackerAction { .. }
        | ExactCall::HygieneAction { .. } => true,
        ExactCall::ProjectProbe { .. } | ExactCall::DoneFacts { .. } => false,
        ExactCall::McpTool { server, tool, .. } => {
            !(server == "github" && tool == "get_pull_request_diff")
        }
        ExactCall::VerifyGate { .. } => true,
    })
}

/// Resolves a `tracker_action` key (canonical matrix id, underscore form, or matrix alias) to
/// its canonical shipped action matrix id.
fn resolve_tracker_matrix_id(action: &str) -> Option<&'static str> {
    let trimmed = action.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(entry) = tamma_workflows::brain_tools::lookup_matrix_action(trimmed) {
        return Some(entry.action_id.as_str());
    }
    tamma_decide::matrix::shipped_matrix()
        .resolve_action(trimmed)
        .map(|a| a.id.as_str())
}

impl DaemonExecutor {
    /// Byte cap for review diffs, shared with the pre-merge check (`ProviderHub::review_diff_limit`).
    fn review_diff_limit(&self) -> usize {
        self.hub
            .as_ref()
            .map_or(tamma_workflows::cloud_inputs::MAX_REVIEW_DIFF, |h| {
                h.review_diff_limit()
            })
    }

    fn current_worktree_branch(&self) -> Option<String> {
        let root = self.worktree.get()?;
        let git = tamma_git::Git::system().ok()?;
        let out = git
            .cmd(root)
            .args(["symbolic-ref", "--short", "-q", "HEAD"])
            .run()
            .ok()?;
        (out.code == Some(0))
            .then(|| out.text().trim().to_owned())
            .filter(|b| !b.is_empty())
    }

    fn is_partial_review_blocked(&self, delivery: &Delivery, full_hash: &str) -> bool {
        if delivery
            .partial_review_block
            .as_ref()
            .is_some_and(|b| b.hash == full_hash)
        {
            return true;
        }
        if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
            if let Ok(Some(saved)) = w.load_partial_review_block(&wf.workflow_id) {
                return saved.hash == full_hash;
            }
        }
        false
    }

    fn record_partial_review_block(
        &self,
        delivery: &mut Delivery,
        block: tamma_workflows::cloud_inputs::PartialReviewBlock,
    ) {
        if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
            if let Err(e) = w.record_partial_review_block(&wf.workflow_id, &block) {
                tracing::warn!(
                    workflow_id = %wf.workflow_id,
                    error = %e,
                    "could not persist partial-review block state"
                );
            }
        }
        delivery.partial_review_block = Some(block);
    }

    fn clear_partial_review_block(&self, delivery: &mut Delivery) {
        delivery.partial_review_block = None;
        if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
            if let Err(e) = w.clear_partial_review_block(&wf.workflow_id) {
                tracing::warn!(
                    workflow_id = %wf.workflow_id,
                    error = %e,
                    "could not clear partial-review block state"
                );
            }
        }
    }

    fn matching_partial_review_note(
        &self,
        wait: &tamma_brain_client::protocol::AwaitHumanDirective,
    ) -> Option<String> {
        let saved = self
            .delivery
            .lock()
            .ok()
            .and_then(|d| d.partial_review_block.clone())
            .or_else(|| {
                let (w, wf) = (self.workflows.upgrade()?, self.workflow.as_ref()?);
                w.load_partial_review_block(&wf.workflow_id).ok().flatten()
            })?;
        match wait.reason_code.as_deref() {
            Some("blocked") => {
                // The server emits the `blocked` escalation card on the step immediately
                // following the blocked step (`step_seq + 1`).
                let stage_matches = !saved.stage_id.is_empty() && wait.stage_id == saved.stage_id;
                let step_matches =
                    saved.step_seq > 0 && wait.step_seq == saved.step_seq.saturating_add(1);
                (stage_matches && step_matches).then_some(saved.note)
            }
            Some("child_escalated") => {
                if wait.stage_id != "implement" || saved.stage_id != "implement" {
                    return None;
                }
                // Confirm the child run's own partial-review block is still active and matches
                // so a stale parent notice never leaks onto a later unrelated child escalation.
                let child_active = self.workflows.upgrade().is_some_and(|w| {
                    w.load_partial_review_block(&saved.run_id)
                        .ok()
                        .flatten()
                        .is_some_and(|child| child.hash == saved.hash)
                });
                child_active.then_some(saved.note)
            }
            _ => None,
        }
    }
}

impl ExactCallExecutor for DaemonExecutor {
    /// Under the Brain's `done_checks_failed` question (or full-server `step_failed` at a
    /// delivery stage), what failed. Under `blocked` or `child_escalated` matching the exact
    /// partial-review wait, the local notice naming unseen/cut files and branch.
    fn wait_note(
        &self,
        wait: &tamma_brain_client::protocol::AwaitHumanDirective,
    ) -> Option<String> {
        let is_delivery_step_failed = wait.reason_code.as_deref() == Some("step_failed")
            && matches!(
                wait.stage_id.as_str(),
                "push" | "open_pull_request" | "merge" | "deliver" | "pr"
            );
        if wait.reason_code.as_deref() == Some(DONE_CHECKS_FAILED_WAIT) || is_delivery_step_failed {
            let delivery = self.delivery.lock().ok()?;
            return delivery.done_checks.as_ref().map(|n| n.to_string());
        }
        self.matching_partial_review_note(wait)
    }

    fn wait_requires_person(
        &self,
        wait: &tamma_brain_client::protocol::AwaitHumanDirective,
    ) -> bool {
        self.matching_partial_review_note(wait).is_some()
    }

    fn wait_plan_evidence(
        &self,
        run_id: &str,
        wait: &tamma_brain_client::protocol::AwaitHumanDirective,
    ) -> Option<tamma_brain_client::WaitPlanEvidence> {
        let bind_name = wait
            .binds
            .as_ref()
            .map(tamma_brain_client::protocol::WaitBinds::name);
        let expected_sha = wait
            .binds
            .as_ref()
            .and_then(tamma_brain_client::protocol::WaitBinds::expected_sha256);
        let has_explicit = bind_name.is_some_and(|s| !s.is_empty());
        // Engine 8: a gate that binds a hash shows exactly the saved output that locked it,
        // which is what was hashed (checked against `binds.sha256` below).
        let locked = match wait.binds.as_ref() {
            Some(tamma_brain_client::protocol::WaitBinds::Structured { name, .. }) => {
                tamma_brain_client::ExactCallExecutor::hash_lock(self, run_id, name)
            }
            _ => None,
        };
        let allow_latest_fallback = matches!(
            wait.kind,
            tamma_brain_client::protocol::HumanWaitKind::PlanDecision
                | tamma_brain_client::protocol::HumanWaitKind::ActionApproval
        );
        if !has_explicit && !allow_latest_fallback {
            return None;
        }
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return None;
        };
        let step = match &locked {
            Some(row) => w
                .cloud_step_output_by_row(&wf.workflow_id, run_id, &step_row(row))
                .ok()??,
            None => w
                .latest_cloud_step_for_wait(
                    &wf.workflow_id,
                    run_id,
                    bind_name,
                    &wait.stage_id,
                    allow_latest_fallback,
                )
                .ok()??,
        };
        let truncated = step.is_truncated();
        if truncated {
            let eff_sha = step.effective_sha256();
            let sha_mismatch = expected_sha.is_some_and(|exp| exp != eff_sha);
            if step.text.trim().is_empty() || sha_mismatch {
                return Some(tamma_brain_client::WaitPlanEvidence {
                    stage_id: step.stage_id.clone(),
                    body: String::new(),
                    sha256: String::new(),
                    truncated: true,
                    invalid: true,
                });
            }
            return Some(tamma_brain_client::WaitPlanEvidence {
                stage_id: step.stage_id.clone(),
                body: step.text.clone(),
                sha256: eff_sha,
                truncated: true,
                invalid: false,
            });
        }
        match step.verified_untruncated_sha256() {
            Some(sha256) if expected_sha.is_some_and(|exp| exp != sha256) => {
                // Cell locked a different SHA-256 in `binds.sha256` than our live local output:
                // fail closed so approval never binds to mismatched content.
                Some(tamma_brain_client::WaitPlanEvidence {
                    stage_id: step.stage_id.clone(),
                    body: String::new(),
                    sha256: String::new(),
                    truncated: false,
                    invalid: true,
                })
            }
            Some(sha256) if !step.text.trim().is_empty() => {
                Some(tamma_brain_client::WaitPlanEvidence {
                    stage_id: step.stage_id.clone(),
                    body: step.text.clone(),
                    sha256,
                    truncated: false,
                    invalid: false,
                })
            }
            Some(_) => None,
            // Stored digest disagreed with live untruncated text (including blank tampered text):
            // mark invalid so approval fails closed rather than treating evidence as absent.
            None => Some(tamma_brain_client::WaitPlanEvidence {
                stage_id: step.stage_id.clone(),
                body: String::new(),
                sha256: String::new(),
                truncated: false,
                invalid: true,
            }),
        }
    }

    fn on_action_approved(&self, run_id: &str, action_key: &str) {
        let Some(canonical) = resolve_tracker_matrix_id(action_key) else {
            return;
        };
        if let Ok(mut map) = self.approved_actions.lock() {
            map.insert(
                (run_id.to_owned(), canonical.to_owned()),
                ApprovedActionGrant::Unbound,
            );
        }
    }

    fn on_wait_approved(&self, run_id: &str, binding: &tamma_brain_client::ApprovedWaitBinding) {
        let requires_evidence = binding.binds.is_some();
        let has_plan_hash = binding.plan_stage_id.is_some()
            && binding
                .plan_sha256
                .as_deref()
                .is_some_and(tamma_brain_client::protocol::is_valid_sha256_hex);
        // Fail closed when the plan shown was truncated, failed integrity verification, or
        // explicit evidence (`binds`) could not be satisfied: never
        // record a bound plan hash, and if this wait targeted an action, force explicit human
        // approval at execution time even at high governance dials.
        if binding.plan_truncated || binding.plan_invalid || (requires_evidence && !has_plan_hash) {
            if let Some(canonical) = binding
                .action_key
                .as_deref()
                .and_then(resolve_tracker_matrix_id)
            {
                if let Ok(mut map) = self.approved_actions.lock() {
                    map.insert(
                        (run_id.to_owned(), canonical.to_owned()),
                        ApprovedActionGrant::RequireHuman,
                    );
                }
            }
            return;
        }
        if let (Some(bind_key), Some(stage_id), Some(sha256)) = (
            binding.binds.as_deref(),
            binding.plan_stage_id.as_deref(),
            binding.plan_sha256.as_deref(),
        ) {
            if has_plan_hash {
                if let Ok(mut map) = self.approved_plan_hashes.lock() {
                    map.insert(
                        (run_id.to_owned(), bind_key.to_owned()),
                        ApprovedPlanHash {
                            stage_id: stage_id.to_owned(),
                            sha256: sha256.to_owned(),
                        },
                    );
                }
            }
        }
        if let Some(action_key) = binding.action_key.as_deref() {
            let Some(canonical) = resolve_tracker_matrix_id(action_key) else {
                return;
            };
            let grant = match (
                has_plan_hash,
                binding.plan_stage_id.clone(),
                binding.plan_sha256.clone(),
            ) {
                (true, Some(stage_id), Some(sha256)) => {
                    ApprovedActionGrant::BoundPlan { stage_id, sha256 }
                }
                _ => ApprovedActionGrant::Unbound,
            };
            if let Ok(mut map) = self.approved_actions.lock() {
                map.insert((run_id.to_owned(), canonical.to_owned()), grant);
            }
        }
    }

    fn owns_local_brief_context(&self) -> bool {
        self.workflows.upgrade().is_some() && self.workflow.is_some()
    }

    fn takes_child(&self, workflow_id: &str) -> bool {
        workflow_id == tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID
            && self.workflows.upgrade().is_some_and(|w| w.devruns_ready())
    }

    fn run_child(
        &self,
        _parent_run_id: &str,
        child: tamma_brain_client::protocol::SubWorkflowSpawn,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> tamma_brain_client::BrainResult<tamma_brain_client::ChildRun> {
        use tamma_brain_client::BrainClientError;
        match self.run_coding_child(child, cancel) {
            // The cycle's cancel token is set (a cancel, a shutdown or a sign-out) and the child
            // did not run (its approval or worktree refused because of it): the cycle ends
            // cancelled, not failed. The child's own errors are mapped where their code is known
            // (`run_coding_child`). Any other code than the refusal's is logged at warn, as it
            // may be a real error that came with the cancel.
            Err(e) if cancel.is_cancelled() && !matches!(e, BrainClientError::Cancelled) => {
                let code = e.stable_code();
                if matches!(e, BrainClientError::NoWorkspace) {
                    tracing::info!(error_code = %code, "coding child not started: cancel token set");
                } else {
                    tracing::warn!(error_code = %code, "coding child failed: cancel token set");
                }
                Err(BrainClientError::Cancelled)
            }
            other => other,
        }
    }

    fn for_each_targets(
        &self,
        run_id: &str,
        from_stage: &str,
    ) -> tamma_brain_client::ForEachTargetSource {
        match self.local_stage_output(run_id, from_stage) {
            tamma_brain_client::LocalStageOutput::Present(text) => {
                tamma_brain_client::ForEachTargetSource::Targets(
                    tamma_brain_client::parse_for_each_targets(&text),
                )
            }
            tamma_brain_client::LocalStageOutput::Missing => {
                tamma_brain_client::ForEachTargetSource::Missing
            }
            tamma_brain_client::LocalStageOutput::Truncated => {
                tamma_brain_client::ForEachTargetSource::Truncated
            }
        }
    }

    fn saved_step_output(
        &self,
        run_id: &str,
        row: &tamma_brain_client::SavedRow,
    ) -> tamma_brain_client::LocalStageOutput {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return tamma_brain_client::LocalStageOutput::Missing;
        };
        let Ok(Some(step)) = w.cloud_step_output_by_row(&wf.workflow_id, run_id, &step_row(row))
        else {
            return tamma_brain_client::LocalStageOutput::Missing;
        };
        if step.verified_untruncated_sha256().is_none() {
            return tamma_brain_client::LocalStageOutput::Truncated;
        }
        tamma_brain_client::LocalStageOutput::Present(step.text)
    }

    fn local_stage_output(
        &self,
        run_id: &str,
        stage_id: &str,
    ) -> tamma_brain_client::LocalStageOutput {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return tamma_brain_client::LocalStageOutput::Missing;
        };
        let Ok(Some(step)) = w.cloud_step_output_by_stage(&wf.workflow_id, run_id, stage_id) else {
            return tamma_brain_client::LocalStageOutput::Missing;
        };
        if step.is_truncated() || step.verified_untruncated_sha256().is_none() {
            return tamma_brain_client::LocalStageOutput::Truncated;
        }
        tamma_brain_client::LocalStageOutput::Present(step.text)
    }

    fn keep_hash_lock(
        &self,
        run_id: &str,
        name: &str,
        row: &tamma_brain_client::SavedRow,
    ) -> tamma_brain_client::BrainResult<()> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return Err(tamma_brain_client::BrainClientError::Local(
                "cannot keep a hash lock without an attached workflow store".into(),
            ));
        };
        w.keep_hash_lock(wf, run_id, name, &step_row(row))
            .map_err(|e| tamma_brain_client::BrainClientError::Local(e.to_string()))
    }

    fn settle_hash_lock(
        &self,
        run_id: &str,
        name: &str,
        succeeded: bool,
    ) -> tamma_brain_client::BrainResult<()> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return Ok(());
        };
        w.settle_hash_lock(wf, run_id, name, succeeded)
            .map_err(|e| tamma_brain_client::BrainClientError::Local(e.to_string()))
    }

    fn drop_hash_locks(&self, run_id: &str) {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return;
        };
        if let Err(e) = w.drop_hash_locks(wf, run_id) {
            tracing::warn!(run_id, error = %e, "could not drop the ended run's hash locks");
        }
    }

    fn hash_lock(&self, run_id: &str, name: &str) -> Option<tamma_brain_client::SavedRow> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return None;
        };
        let row = w.hash_lock(&wf.workflow_id, run_id, name).ok().flatten()?;
        Some(tamma_brain_client::SavedRow {
            stage_id: row.stage_id,
            step_seq: row.step_seq,
            role: row.role,
        })
    }

    fn on_local_wait_answer(
        &self,
        run_id: &str,
        stage_id: &str,
        wait_id: &str,
        _choice: &str,
        answer: &str,
    ) -> tamma_brain_client::BrainResult<()> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return Err(tamma_brain_client::BrainClientError::Local(
                "cannot persist answer_stays_local without an attached workflow store".into(),
            ));
        };
        w.keep_cloud_user_answer(wf, run_id, stage_id, wait_id, answer)
            .map_err(|e| tamma_brain_client::BrainClientError::Local(e.to_string()))
    }

    fn preflight_for_each_calls(
        &self,
        ctx: &StepContext<'_>,
        calls: &[ExactCall],
    ) -> Option<&'static str> {
        if tamma_brain_client::is_desktop_triage_stage(&ctx.directive.stage_id)
            || ctx.directive.stage_id == "sync"
        {
            return Some("failed");
        }
        if calls
            .iter()
            .any(|c| !matches!(c, ExactCall::ProviderTurn { .. }))
        {
            return Some("failed");
        }
        None
    }

    fn execute_for_target(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        target: &tamma_brain_client::ForEachTarget<'_>,
    ) -> CallOutcome {
        self.execute_inner(ctx, call, Some(target))
    }

    fn execute_seat_review(
        &self,
        ctx: &StepContext<'_>,
        seat_role: CanonicalRole,
        seat_index: usize,
        call: &ExactCall,
    ) -> tamma_brain_client::SeatReviewOutcome {
        self.execute_seat_review_inner(ctx, seat_role, seat_index, call)
    }

    fn finish_seat_review(
        &self,
        ctx: &StepContext<'_>,
        passed: bool,
        votes: tamma_brain_client::protocol::ReviewVotes,
    ) -> Result<(), &'static str> {
        self.finish_seat_review_inner(ctx, passed, votes)
    }

    // Every Tamma AI step names a role, never an account. Each role turn routes locally
    // through that role's ranking on this computer (Settings → AI accounts → Roles).
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        self.execute_inner(ctx, call, None)
    }

    fn prepare_child_inputs(
        &self,
        parent_run_id: &str,
        child_run_id: &str,
        reads_stages: &[String],
        _parent_inputs: &std::collections::BTreeMap<String, tamma_brain_client::ReportValue>,
    ) {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return;
        };
        for stage in reads_stages {
            if let Ok(Some(parent_step)) =
                w.cloud_step_output_by_stage(&wf.workflow_id, parent_run_id, stage)
            {
                let _ = w.keep_cloud_output(
                    wf,
                    child_run_id,
                    &parent_step.role,
                    stage,
                    parent_step.step_seq,
                    &parent_step.text,
                );
            }
        }
    }

    fn child_final_result(
        &self,
        child_run_id: &str,
    ) -> Option<tamma_brain_client::ChildStepResult> {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return None;
        };
        let step = w
            .latest_cloud_output_for_run(&wf.workflow_id, child_run_id)
            .ok()??;
        let parsed = tamma_workflows::step_result::extract_json_object(&step.text).ok();
        let status = parsed
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let summary = parsed
            .as_ref()
            .and_then(|v| v.get("summary"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let open_questions = parsed
            .as_ref()
            .and_then(|v| v.pointer("/data/open_questions"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|q| {
                        q.as_str()
                            .or_else(|| q.get("question").and_then(Value::as_str))
                            .or_else(|| q.get("text").and_then(Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(tamma_brain_client::ChildStepResult {
            child_run_id: child_run_id.to_owned(),
            status,
            summary,
            raw_output: step.text,
            open_questions,
        })
    }

    fn record_child_fan_in(
        &self,
        parent_run_id: &str,
        stage_id: &str,
        step_seq: u32,
        results: &[tamma_brain_client::ChildStepResult],
    ) {
        let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) else {
            return;
        };
        let payload = if results.len() == 1 {
            let r = &results[0];
            if let Ok(mut v) = tamma_workflows::step_result::extract_json_object(&r.raw_output) {
                if v.get("status").is_some() && v.get("summary").is_some() {
                    v.to_string()
                } else {
                    if !r.open_questions.is_empty() {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert("open_questions".into(), json!(r.open_questions));
                        }
                    }
                    json!({
                        "status": r.status.as_deref().unwrap_or("done"),
                        "summary": r.summary.as_deref().unwrap_or("Child sub-workflow finished."),
                        "data": v,
                        "files": [],
                    })
                    .to_string()
                }
            } else {
                json!({
                    "status": r.status.as_deref().unwrap_or("done"),
                    "summary": r.summary.as_deref().unwrap_or("Child sub-workflow finished."),
                    "data": { "raw": r.raw_output, "open_questions": r.open_questions },
                    "files": [],
                })
                .to_string()
            }
        } else {
            let mut all_open_questions = Vec::new();
            let mut child_entries = Vec::with_capacity(results.len());
            let mut overall = "done";
            for r in results {
                all_open_questions.extend(r.open_questions.iter().cloned());
                if r.status.as_deref() == Some("failed") {
                    overall = "failed";
                } else if r.status.as_deref() == Some("blocked") && overall != "failed" {
                    overall = "blocked";
                }
                let parsed = tamma_workflows::step_result::extract_json_object(&r.raw_output)
                    .unwrap_or_else(|_| json!({ "raw": r.raw_output }));
                child_entries.push(json!({
                    "child_run_id": r.child_run_id,
                    "status": r.status.as_deref().unwrap_or("done"),
                    "summary": r.summary,
                    "result": parsed,
                }));
            }
            json!({
                "status": overall,
                "summary": format!("{} child sub-workflow(s) finished ({overall}).", results.len()),
                "data": {
                    "children": child_entries,
                    "open_questions": all_open_questions,
                },
                "files": [],
            })
            .to_string()
        };
        let _ = w.keep_cloud_output(
            wf,
            parent_run_id,
            "subworkflow",
            stage_id,
            step_seq,
            &payload,
        );
    }
}

impl DaemonExecutor {
    /// Assembles the Engine 13 `stage_prompts` parts (when `d.prompt` is present) with project →
    /// user → Brain overrides on `role`/`action` parts only, exact `## Standalone input and reply`
    /// cuts, and template rendering on `role`/`action` only. Falls back to `d.compiled_brief`
    /// when `d.prompt` is absent.
    fn assemble_step_brief(
        &self,
        d: &tamma_brain_client::protocol::StepDirective,
        role: Role,
    ) -> Result<String, &'static str> {
        let Some(prompt) = d.prompt.as_ref() else {
            return Ok(d.compiled_brief.clone());
        };
        use tamma_brain_client::protocol::StagePromptPart;
        use tamma_workflows::stage_prompts::{
            assemble_stage_prompt, PromptOverrideLookup, PromptPartKind, PromptPartRef,
        };
        struct ThreadsOverrides {
            threads: Option<Arc<tamma_threads::Threads>>,
            repo: Option<PathBuf>,
        }
        impl PromptOverrideLookup for ThreadsOverrides {
            fn lookup_override(
                &self,
                kind: PromptPartKind,
                name: &str,
                wire_role: &str,
            ) -> Option<String> {
                self.threads.as_ref()?.lookup_stage_prompt_override(
                    self.repo.as_deref(),
                    kind,
                    name,
                    wire_role,
                )
            }
        }
        let parts: Vec<PromptPartRef<'_>> = prompt
            .parts
            .iter()
            .map(|p| match p {
                StagePromptPart::Role { role, text } => PromptPartRef::Role { role, text },
                StagePromptPart::Action { role, action, text } => {
                    PromptPartRef::Action { role, action, text }
                }
                StagePromptPart::Step { text } => PromptPartRef::Step { text },
            })
            .collect();
        let overrides = ThreadsOverrides {
            threads: self.projects.as_ref().and_then(Weak::upgrade),
            repo: self.root(),
        };
        assemble_stage_prompt(&parts, &d.compiled_brief, None, role.as_str(), &overrides)
            .map_err(|e| e.receipt_reason())
    }

    /// If `raw_text` carries a unified JSON+files `StepResult` (`status` in
    /// `done|needs_revision|blocked|failed` plus `summary`), validates and materializes `files[]`
    /// under `<scratch_dir>/steps/<stage_id>/<attempt>/` (10 MiB loud cap; writable paths
    /// confined to worktree/scratch) and preserves full JSON via `result.json` when > 64 KiB.
    /// Returns `Ok(None)` for legacy non-envelope outputs so existing steps continue seamlessly.
    fn maybe_materialize_step_result(
        &self,
        raw_text: &str,
        read_only: bool,
        scratch_dir: &Path,
        worktree: Option<&Path>,
        stage_id: &str,
        attempt: u32,
    ) -> Result<Option<String>, tamma_workflows::step_result::StepResultError> {
        if !is_step_result_envelope(raw_text) {
            return Ok(None);
        }
        let ctx = tamma_workflows::step_result::MaterializeContext {
            read_only,
            scratch_dir,
            worktree,
            stage_id,
            attempt,
        };
        let mut res = tamma_workflows::step_result::parse_and_materialize(raw_text, &ctx)?;
        let serialized = res.serialize_preserving_full(scratch_dir, stage_id, attempt)?;
        Ok(Some(serialized))
    }
}

fn is_step_result_envelope(raw_text: &str) -> bool {
    let Ok(obj_val) = tamma_workflows::step_result::extract_json_object(raw_text) else {
        return false;
    };
    obj_val
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "done" | "needs_revision" | "blocked" | "failed"))
        && obj_val.get("summary").and_then(Value::as_str).is_some()
}

fn describe_scratch_error(err: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::StorageFull => "disk full",
        ErrorKind::PermissionDenied => "no permission",
        ErrorKind::ReadOnlyFilesystem => "read-only filesystem",
        ErrorKind::NotFound => "folder missing",
        _ => {
            #[cfg(unix)]
            if matches!(err.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
                return "disk full";
            }
            #[cfg(windows)]
            if matches!(err.raw_os_error(), Some(39 | 112)) {
                return "disk full";
            }
            "could not be created"
        }
    }
}

impl DaemonExecutor {
    /// Runs one seat of an Engine 10 multi-seat review panel with strict cross-provider author
    /// exclusion. Never sets `delivery.approved = true` or overwrites the stage output until
    /// [`Self::finish_seat_review_inner`] evaluates the whole panel's pass rule.
    fn execute_seat_review_inner(
        &self,
        ctx: &StepContext<'_>,
        seat_role: CanonicalRole,
        seat_index: usize,
        call: &ExactCall,
    ) -> tamma_brain_client::SeatReviewOutcome {
        use tamma_brain_client::SeatReviewOutcome;

        if ctx.cancel.is_cancelled() {
            return SeatReviewOutcome::Aborted(CallOutcome::failed("cancelled"));
        }
        if let Some(blocked) = self.preflight_reads_stages(ctx) {
            return SeatReviewOutcome::Aborted(blocked);
        }
        let ExactCall::ProviderTurn {
            allowed_tools,
            max_turns,
            ..
        } = call
        else {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked("seats.invalid_directive"));
        };
        let permissions = match TurnPermissions::for_call(Role::Reviewer, allowed_tools) {
            Ok(p) => p,
            Err(err) => {
                return SeatReviewOutcome::Aborted(CallOutcome::blocked_with_detail(
                    err.receipt_reason(),
                    err.to_string(),
                ));
            }
        };
        // A review seat must never mutate files or external state.
        if permissions.write || permissions.mutating_matrix_shell {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                "provider_turn.invalid_tool_allowlist",
            ));
        }
        let confirmed = self.commands();
        let commands = permissions.commands(&confirmed, self.workflow.as_ref());
        if permissions.harness_shell && commands.is_empty() {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked("verify_gate.unknown_check"));
        }
        if permissions
            .actions
            .iter()
            .any(|(action, title)| !self.allowed(ctx, action, title))
            || ctx.cancel.is_cancelled()
        {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked("governance.denied"));
        }
        let Some(cwd) = self.root() else {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked("provider_turn.no_workspace"));
        };
        let Some(hub) = &self.hub else {
            return SeatReviewOutcome::Undecided {
                outcome: CallOutcome::blocked("provider_turn.no_provider_hub"),
            };
        };
        if hub.is_closed() {
            return SeatReviewOutcome::Aborted(CallOutcome::blocked(tamma_brain_client::STOPPING));
        }

        let d = ctx.directive;
        // Reset the panel buffer on seat 0 (or whenever a new run/stage/step starts) and clear
        // `delivery.approved` until the whole panel passes.
        if let Ok(mut pending) = self.pending_seat_outputs.lock() {
            let same_panel = seat_index > 0
                && pending.as_ref().is_some_and(|p| {
                    p.run_id == ctx.run_id && p.stage_id == d.stage_id && p.step_seq == d.step_seq
                });
            if !same_panel {
                *pending = Some(PendingSeatPanel {
                    run_id: ctx.run_id.to_owned(),
                    stage_id: d.stage_id.clone(),
                    step_seq: d.step_seq,
                    seats: Vec::new(),
                    partial_review: None,
                });
            }
        }
        let (
            review_authors,
            recorded_author_vendors,
            captured_author_ids,
            unknown_author_vendor,
            diff,
            panel_omitted_oversized,
            check_output,
            change_snapshot,
        ) = {
            let Ok(mut delivery) = self.delivery.lock() else {
                return SeatReviewOutcome::Aborted(CallOutcome::failed("step.failed"));
            };
            delivery.approved = false;
            let authors = tamma_providers::model_kinds::author_lists(&delivery.authors);
            let mut panel_omitted_oversized: Vec<String> = Vec::new();
            let diff = if delivery.change.is_some() {
                match self.review_diff(ctx, &delivery) {
                    Ok(bytes) => Some(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned())),
                    Err(()) => {
                        return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                            "git_action.failed",
                        ));
                    }
                }
            } else if self.worktree.get().is_some() {
                match self.working_tree_review_diff(ctx) {
                    Ok((bytes, omitted)) => {
                        panel_omitted_oversized = omitted;
                        if !bytes.is_empty() {
                            Some(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned()))
                        } else {
                            None
                        }
                    }
                    Err(()) => {
                        return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                            "git_action.failed",
                        ));
                    }
                }
            } else {
                None
            };
            (
                authors,
                delivery.author_vendors.clone(),
                delivery.captured_author_ids.clone(),
                delivery.unknown_author_vendor,
                diff,
                panel_omitted_oversized,
                delivery.check_output.clone(),
                delivery.change.clone(),
            )
        };

        // Strict cross-provider author exclusion: use immutable vendors captured when each
        // authoring turn ran, plus registry lookup for any uncaptured author IDs. If any author
        // vendor is unknown, fail closed to undecided without launching any turn.
        if unknown_author_vendor {
            return SeatReviewOutcome::Undecided {
                outcome: CallOutcome::blocked("seats.author_provider_unknown"),
            };
        }
        let mut effective_author_vendors = recorded_author_vendors;
        for author_id in &review_authors.0 {
            if !captured_author_ids.contains(&author_id.to_ascii_lowercase()) {
                let Some(vendor) = hub.account_vendor(author_id) else {
                    return SeatReviewOutcome::Undecided {
                        outcome: CallOutcome::blocked("seats.author_provider_unknown"),
                    };
                };
                effective_author_vendors.insert(vendor);
            }
        }
        let excluded_accounts = hub.accounts_for_vendors(&effective_author_vendors);

        let seat_role_wire = Role::from(seat_role);
        let routed = seat_role.as_str();
        let assembled_brief = match self.assemble_step_brief(d, seat_role_wire) {
            Ok(b) => b,
            Err(reason) => return SeatReviewOutcome::Aborted(CallOutcome::failed(reason)),
        };
        let mut input = Zeroizing::new(String::with_capacity(assembled_brief.len() + 256));
        input.push_str(&assembled_brief);
        input.push_str(&format!("\n\nReview seat role: {routed}."));
        let diff_limit = self.review_diff_limit();
        let bounded_diff = diff.as_deref().filter(|d| !d.trim().is_empty()).map(|d| {
            tamma_workflows::cloud_inputs::format_bounded_diff_with_omitted(
                d,
                diff_limit,
                &panel_omitted_oversized,
            )
        });
        let full_diff_sha256 = diff
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(|d| tamma_workflows::requirements::stages::sha256_hex(d.as_bytes()));
        if seat_index == 0 {
            if let (Some(bd), Some(full_hash)) = (&bounded_diff, &full_diff_sha256) {
                if bd.partial {
                    let already_blocked = self
                        .delivery
                        .lock()
                        .ok()
                        .is_some_and(|d| self.is_partial_review_blocked(&d, full_hash));
                    if already_blocked {
                        let branch = self.current_worktree_branch();
                        let notice = tamma_workflows::cloud_inputs::format_partial_review_notice(
                            bd,
                            branch.as_deref(),
                        );
                        if let Ok(mut d_guard) = self.delivery.lock() {
                            self.record_partial_review_block(
                                &mut d_guard,
                                tamma_workflows::cloud_inputs::PartialReviewBlock {
                                    hash: full_hash.clone(),
                                    note: notice,
                                    run_id: ctx.run_id.to_owned(),
                                    stage_id: d.stage_id.clone(),
                                    step_seq: d.step_seq,
                                },
                            );
                        }
                        return SeatReviewOutcome::Aborted(CallOutcome {
                            status: CallStatus::Blocked,
                            review_approved: None,
                            note: Some("review_partial".into()),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        let live_turn_id = uuid::Uuid::now_v7().to_string();
        let local = match (self.workflows.upgrade(), self.workflow.as_ref()) {
            (Some(w), Some(wf)) => {
                let run_id = ctx.run_id.to_string();
                let checks = (!check_output.trim().is_empty()).then_some(check_output.as_str());
                let step = tamma_workflows::cloud_inputs::CloudStep {
                    role: routed,
                    stage_id: &d.stage_id,
                    step_seq: d.step_seq,
                    run_id: &run_id,
                    diff: diff.as_deref().map(String::as_str),
                    checks,
                    live_turn_id: Some(live_turn_id.as_str()),
                    reads_stages: &d.reads_stages,
                    mutating: false,
                    // The driver refuses a seats step that declares a hash before it runs.
                    pinned: None,
                };
                match w.cloud_turn_inputs_with_diff_limit_and_omitted(
                    wf,
                    &step,
                    diff_limit,
                    &panel_omitted_oversized,
                ) {
                    Ok(text) => Some(Zeroizing::new(text)),
                    Err(e) => {
                        return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                            reads_stages_error_reason(&e),
                        ));
                    }
                }
            }
            _ if !d.reads_stages.is_empty() => {
                if tamma_workflows::cloud_inputs::validate_reads_stages(
                    &d.stage_id,
                    &d.reads_stages,
                )
                .is_err()
                {
                    return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                        "inputs.invalid_reads_stages",
                    ));
                }
                Some(Zeroizing::new(
                    tamma_workflows::cloud_inputs::format_unavailable_reads_stages(&d.reads_stages),
                ))
            }
            _ => None,
        };
        if let Some(text) = &local {
            input.push_str(text);
        }
        if !d.acceptance_checks.is_empty() {
            input.push_str("\n\nAcceptance checks:\n");
            for c in &d.acceptance_checks {
                input.push_str("- ");
                input.push_str(c);
                input.push('\n');
            }
        }
        if local.is_none() {
            if let Some(diff) = &diff {
                input.push_str("\nLocal diff to review:\n");
                input.push_str(diff);
            }
        }
        input.push_str(
            r#"
Return a JSON object with:
- "verdict": "approve", "request_changes", or "reject"
- "issues": array of every unaddressed issue or comment (empty array [] only when there are none), each with {"id": string, "severity": "blocking" | "major" | "minor", "description": string}."#,
        );

        let in_worktree = self.worktree.get().is_some();
        let (evidence, original_checkout, revisions, scratch_dir) =
            match (self.workflows.upgrade(), self.workflow.as_ref()) {
                (Some(w), Some(wf)) => (
                    w.run_evidence(&wf.workflow_id),
                    in_worktree
                        .then(|| w.run_original_checkout(&wf.workflow_id))
                        .flatten(),
                    w.run_revisions(&wf.workflow_id),
                    w.run_scratch_dir(&wf.workflow_id),
                ),
                _ => (None, None, Vec::new(), None),
            };
        let mut access = read_access(
            evidence,
            original_checkout,
            revisions,
            change_snapshot.as_ref(),
        );
        access.scratch_dir = scratch_dir;
        if let Some(note) = tamma_workflows::evidence::note(&access) {
            input.push_str("\n\n");
            input.push_str(&note);
        }
        if let Some(note) = tamma_workflows::evidence::temp_dir_note(&access) {
            input.push_str("\n\n");
            input.push_str(&note);
        }
        if let Some(w) = self.workflows.upgrade() {
            if let Ok(autonomy_policy) = w.effective_autonomy_policy() {
                let env_note = brain_env_facts_note(
                    &permissions,
                    !commands.is_empty(),
                    !access.read_roots.is_empty(),
                    self.workflow.is_some(),
                    &autonomy_policy,
                );
                input.push_str("\n\n");
                input.push_str(&env_note);
            }
        }

        // Per-seat ephemeral workflow_id prevents any saved route or pending switch from
        // carrying over across seats or from an authoring turn.
        let mut workflow_id = format!("brain-{}-s{}-seat-{}", ctx.run_id, d.step_seq, seat_index);
        workflow_id.truncate(128);
        let step_scope = StepToolScope::from_permissions(&permissions);
        let spec = TurnSpec {
            stage_id: Some(d.stage_id.clone()),
            place: tamma_providers::hub::TurnPlace {
                step_id: Some(format!("{}-{}-seat-{}", d.stage_id, d.step_seq, seat_index)),
                stage: Some(d.stage_id.clone()),
                brain_role: Some(routed.to_owned()),
                live_turn_id: Some(live_turn_id),
                ..Default::default()
            },
            required_session: None,
            approval_policy: tamma_providers::approvals::ReadPolicy {
                workflow_step: true,
                sandbox_read_only: !permissions.needs_worktree(),
                ..permissions.turn_policy(access.scratch_dir.clone())
            },
            cwd: Some(cwd),
            workflow_id,
            input: input.to_string(),
            project_id: self.workflow.as_ref().map(|wf| wf.project_id.clone()),
            role: Some(routed.to_owned()),
            run_id: Some(
                self.workflow
                    .as_ref()
                    .map(|wf| wf.workflow_id.clone())
                    .unwrap_or_else(|| ctx.run_id.to_string()),
            ),
            agent_id: Some(format!("tamma-ai:{routed}")),
            task_type: None,
            phase: Some(d.stage_id.clone()),
            task: Some(format!(
                "tamma-ai {routed} seat {} step {}",
                seat_index + 1,
                d.step_seq
            )),
            estimated_input_tokens: None,
            max_output_tokens: None,
            checkpoint_id: None,
            review_authors: review_authors.0.clone(),
            review_author_models: review_authors.1,
            review_author_reported_models: review_authors.2,
            start_at: None,
            ephemeral: true,
            fresh_session: true,
            resume_session_if_same: None,
            mcp_servers: Vec::new(),
            allowed_tools: Some(permissions.tools),
            max_turns: *max_turns,
            model: None,
            options: None,
            long_task: false,
            strict_pin: false,
            quota_switch: Default::default(),
            exclude_accounts: excluded_accounts,
            private_folder: false,
            require_approval_gate: false,
            require_builtin_web_disabled: false,
            require_command_sandbox: false,
        };
        drop(input);

        if !hub.has_eligible_account(&spec) {
            return SeatReviewOutcome::Undecided {
                outcome: CallOutcome::blocked("seats.no_independent_provider"),
            };
        }

        let scope = spec.cwd.clone();
        let policy = tamma_providers::approvals::ReadPolicy {
            worktree_edits: false,
            commands,
            allowed_matrix_actions: permissions.allowed_matrix_actions.clone(),
            matrix_write_only: false,
            allow_mutating_matrix_shell: false,
            project_checks: self.check_pin(),
            workflow_step: true,
            net: match (self.workflows.upgrade(), &self.workflow) {
                (Some(wf), Some(row)) => wf.net_hosts_for(&row.project_id),
                (Some(wf), None) => wf.net_hosts_for(""),
                _ => access.net.clone(),
            },
            ..access
        };
        let turn_sandbox = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        let confined_turn = turn_sandbox.clone();
        let inherited_env = tamma_providers::driver::InheritedEnvSlot::default();
        let execution = tamma_providers::driver::TurnExecutionContext::default()
            .with_sandbox_controller(turn_sandbox)
            .with_inherited_env_slot(inherited_env.clone())
            .with_approvals(Arc::new(BrainStepApprovals {
                step: d.stage_id.clone(),
                role: seat_role_wire,
                in_worktree,
                workflows: self.workflows.clone(),
                workflow: self.workflow.clone(),
                policy,
                scope,
                cancel: ctx.cancel.clone(),
                confined_turn,
                inherited_env,
                step_scope,
            }))
            .with_control(tamma_providers::driver::TurnControl::from_token(
                ctx.cancel.clone(),
            ));

        match hub.run_turn_streaming(spec, &execution) {
            Ok(v) if v.get("status").and_then(Value::as_str) == Some("completed") => {
                // Defense-in-depth: confirm the executed account's immutable vendor differs from
                // every author vendor captured when work was produced; if not (or unresolvable),
                // discard its vote as undecided.
                if !effective_author_vendors.is_empty() {
                    let executed_vendor = v
                        .get("vendor")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase)
                        .or_else(|| {
                            v.pointer("/selected/instance_id")
                                .and_then(Value::as_str)
                                .and_then(|id| hub.account_vendor(id))
                        });
                    if !executed_vendor
                        .as_deref()
                        .is_some_and(|vendor| !effective_author_vendors.contains(vendor))
                    {
                        return SeatReviewOutcome::Undecided {
                            outcome: CallOutcome::blocked("seats.author_provider_excluded"),
                        };
                    }
                }
                let output = Zeroizing::new(
                    v.get("output")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .as_bytes()
                        .to_vec(),
                );
                let executed_role = v
                    .get("executed_role")
                    .and_then(|r| serde_json::from_value::<CanonicalRole>(r.clone()).ok());
                let details = reviewer_verdict_details(&output);
                let verdict = details.as_ref().map(|(approved, _)| *approved);
                let open_issues = details.map(|(_, open)| open).unwrap_or_default();
                let output_text = Zeroizing::new(String::from_utf8_lossy(&output).into_owned());
                if let Ok(mut pending) = self.pending_seat_outputs.lock() {
                    if let Some(panel) = pending.as_mut() {
                        panel.seats.push(SeatOutputRecord {
                            seat_role,
                            approved: verdict,
                            open_issues,
                            output: output_text,
                        });
                    }
                }
                let artifact = Artifact {
                    kind: DocumentKind::Review,
                    bytes: output,
                    summary: format!("{} seat review output", routed),
                };
                let seat_local_over_48k = diff.as_deref().is_some_and(|d| d.len() > 48 * 1024)
                    && v.pointer("/selected/instance_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| hub.is_local_unknown_window_account(id));
                match verdict {
                    Some(true)
                        if bounded_diff.as_ref().is_some_and(|b| b.partial)
                            || seat_local_over_48k =>
                    {
                        let branch = self.current_worktree_branch();
                        let notice = if bounded_diff.as_ref().is_some_and(|b| b.partial) {
                            tamma_workflows::cloud_inputs::format_partial_review_notice(
                                bounded_diff.as_ref().expect("partial diff"),
                                branch.as_deref(),
                            )
                        } else {
                            let mut m = "This local model can't read the whole change (over 48 KB with an unknown context window). Use a cloud reviewer or review on your own, then try again.".to_owned();
                            if let Some(b) = branch.as_deref() {
                                m.push_str(&format!(
                                    "\nStopping keeps your work on branch `{b}` (and in the run's folder)."
                                ));
                            } else {
                                m.push_str("\nStopping keeps your work in the run's folder.");
                            }
                            m
                        };
                        let full_hash = full_diff_sha256.clone().unwrap_or_default();
                        if let Ok(mut pending) = self.pending_seat_outputs.lock() {
                            if let Some(panel) = pending.as_mut() {
                                panel.partial_review.get_or_insert((full_hash, notice));
                            }
                        }
                        // Return `Undecided` (not `Aborted`) so remaining seats still run and
                        // any rejecting seat's `no` is still heard before the panel ends.
                        SeatReviewOutcome::Undecided {
                            outcome: CallOutcome {
                                review_approved: None,
                                status: CallStatus::Blocked,
                                note: Some("review_partial".into()),
                                artifacts: vec![artifact],
                                executed_role,
                                ..Default::default()
                            },
                        }
                    }
                    Some(approved) => SeatReviewOutcome::Voted {
                        approved,
                        outcome: CallOutcome {
                            review_approved: Some(approved),
                            status: CallStatus::Succeeded,
                            artifacts: vec![artifact],
                            executed_role,
                            ..Default::default()
                        },
                    },
                    None => SeatReviewOutcome::Undecided {
                        outcome: CallOutcome {
                            review_approved: None,
                            status: CallStatus::NeedsRevision,
                            note: Some("review.missing_verdict".into()),
                            artifacts: vec![artifact],
                            executed_role,
                            ..Default::default()
                        },
                    },
                }
            }
            Ok(_) => {
                if ctx.cancel.is_cancelled() {
                    SeatReviewOutcome::Aborted(CallOutcome::failed("cancelled"))
                } else if hub.is_closed() {
                    SeatReviewOutcome::Aborted(CallOutcome::blocked(tamma_brain_client::STOPPING))
                } else {
                    SeatReviewOutcome::Undecided {
                        outcome: CallOutcome::failed("provider_turn.failed"),
                    }
                }
            }
            Err(e) => {
                if ctx.cancel.is_cancelled() {
                    return SeatReviewOutcome::Aborted(CallOutcome::failed("cancelled"));
                }
                if hub.is_closed() {
                    return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                        tamma_brain_client::STOPPING,
                    ));
                }
                if e.data
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str)
                    == Some(RESTRICTIONS_UNENFORCED)
                {
                    return SeatReviewOutcome::Aborted(CallOutcome::blocked(
                        RESTRICTIONS_UNENFORCED,
                    ));
                }
                SeatReviewOutcome::Undecided {
                    outcome: CallOutcome::blocked("seats.no_independent_provider"),
                }
            }
        }
    }

    fn finish_seat_review_inner(
        &self,
        ctx: &StepContext<'_>,
        passed: bool,
        votes: tamma_brain_client::protocol::ReviewVotes,
    ) -> Result<(), &'static str> {
        let d = ctx.directive;
        let panel = self
            .pending_seat_outputs
            .lock()
            .ok()
            .and_then(|mut p| p.take())
            .filter(|p| {
                p.run_id == ctx.run_id && p.stage_id == d.stage_id && p.step_seq == d.step_seq
            });
        let mut all_open_issues = Vec::new();
        let mut combined = Zeroizing::new(format!(
            "Review panel result: {} (approved: {}, rejected: {}, undecided: {})\n",
            if passed { "approved" } else { "rejected" },
            votes.approved,
            votes.rejected,
            votes.undecided
        ));
        let mut panel_partial: Option<(String, String)> = None;
        if let Some(panel) = panel {
            panel_partial = panel.partial_review;
            for seat in panel.seats {
                let status_label = match seat.approved {
                    Some(true) => "approved",
                    Some(false) => "rejected",
                    None => "undecided",
                };
                combined.push_str(&format!(
                    "\n## Seat: {} ({status_label})\n{}\n",
                    seat.seat_role.as_str(),
                    seat.output.as_str()
                ));
                all_open_issues.extend(seat.open_issues);
            }
        }
        let mut persistence_failed = false;
        match (self.workflows.upgrade(), self.workflow.as_ref()) {
            (Some(w), Some(wf)) => {
                if let Err(e) = w.keep_cloud_output(
                    wf,
                    ctx.run_id,
                    d.role.as_str(),
                    &d.stage_id,
                    d.step_seq,
                    combined.as_str(),
                ) {
                    tracing::warn!(
                        error = %e,
                        stage = %d.stage_id,
                        "could not save multi-seat review output"
                    );
                    persistence_failed = true;
                }
                let recorded_pass = passed && !persistence_failed;
                if let Err(e) = w.record_cloud_review(wf, recorded_pass, &all_open_issues) {
                    tracing::warn!(
                        error = %e,
                        stage = %d.stage_id,
                        "could not record multi-seat review verdict"
                    );
                    persistence_failed = true;
                }
            }
            _ => {
                // Without durable workflow persistence, never grant delivery approval; fail
                // closed if a workflow row was attached or the panel tried to approve.
                if self.workflow.is_some() || passed {
                    persistence_failed = true;
                }
            }
        }
        if let Ok(mut delivery) = self.delivery.lock() {
            delivery.approved = passed && !persistence_failed;
            if !passed && votes.rejected == 0 {
                if let Some((hash, note)) = panel_partial {
                    self.record_partial_review_block(
                        &mut delivery,
                        tamma_workflows::cloud_inputs::PartialReviewBlock {
                            hash,
                            note,
                            run_id: ctx.run_id.to_owned(),
                            stage_id: d.stage_id.clone(),
                            step_seq: d.step_seq,
                        },
                    );
                } else {
                    self.clear_partial_review_block(&mut delivery);
                }
            } else {
                self.clear_partial_review_block(&mut delivery);
            }
            if delivery.approved {
                delivery.refused = false;
            }
        }
        if persistence_failed {
            return Err("step.failed");
        }
        Ok(())
    }

    fn execute_inner(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        target: Option<&tamma_brain_client::ForEachTarget<'_>>,
    ) -> CallOutcome {
        if ctx.cancel.is_cancelled() {
            return CallOutcome::failed("cancelled");
        }
        if let Some(blocked) = self.preflight_reads_stages(ctx) {
            return blocked;
        }
        if target.is_some()
            && (tamma_brain_client::is_desktop_triage_stage(&ctx.directive.stage_id)
                || ctx.directive.stage_id == "sync"
                || !matches!(call, ExactCall::ProviderTurn { .. }))
        {
            return CallOutcome::failed("for_each.unsupported_call");
        }
        let mut delivery = self.delivery.lock().unwrap_or_else(|e| e.into_inner());
        let mut outcome = match call {
            ExactCall::TrackerAction { action, params } => {
                self.tracker_action(ctx, action, params.as_ref())
            }
            ExactCall::ProjectProbe { .. } => CallOutcome::blocked("project_probe.unsupported"),
            ExactCall::HygieneAction { .. } => CallOutcome::blocked("hygiene_action.unsupported"),
            ExactCall::DoneFacts { .. } => CallOutcome::blocked("done_facts.unsupported"),
            _ if tamma_brain_client::is_desktop_triage_stage(&ctx.directive.stage_id) => {
                self.triage_call(ctx, call, &mut delivery)
            }
            ExactCall::ProviderTurn { .. } if ctx.directive.stage_id == "sync" => {
                self.sync_branch(ctx, &mut delivery)
            }
            ExactCall::ProviderTurn {
                role,
                allowed_tools,
                max_turns,
                skill,
                ..
            } => match turn_restriction_gap(allowed_tools, *max_turns) {
                Some(reason) => CallOutcome::blocked(reason),
                None => match skill
                    .as_deref()
                    .map(|id| tamma_workflows::skills::resolve(role.canonical(), id))
                    .transpose()
                {
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            role = role.canonical().as_str(),
                            "rejected provider_turn skill"
                        );
                        CallOutcome::blocked("provider_turn.unknown_skill")
                    }
                    Ok(skill_spec) => {
                        let mut extra = String::new();
                        if let Some(spec) = skill_spec {
                            extra.push_str(&tamma_workflows::skills::format_skill_section(spec));
                        }
                        if let Some(t) = target {
                            if !extra.is_empty() {
                                extra.push_str("\n\n");
                            }
                            extra.push_str(&format!(
                                "Current target ({} of {}, id {}):\n{}",
                                t.index + 1,
                                t.total,
                                t.id,
                                t.value
                            ));
                            if !t.prior_outcomes.is_empty() {
                                extra.push_str("\n\nEarlier for_each outcomes for this target:");
                                for (prev_stage, outcome) in t.prior_outcomes {
                                    let status = serde_json::to_value(outcome.status)
                                        .ok()
                                        .and_then(|v| v.as_str().map(str::to_owned))
                                        .unwrap_or_else(|| "unknown".into());
                                    match outcome.reason_code.as_deref() {
                                        Some(reason) => extra.push_str(&format!(
                                            "\n- stage '{prev_stage}': {status} ({reason})"
                                        )),
                                        None => extra.push_str(&format!(
                                            "\n- stage '{prev_stage}': {status}"
                                        )),
                                    }
                                }
                            }
                        }
                        self.provider_turn(
                            ctx,
                            *role,
                            allowed_tools,
                            *max_turns,
                            &mut delivery,
                            (!extra.is_empty()).then_some(extra.as_str()),
                        )
                    }
                },
            },
            ExactCall::VerifyGate {
                required_checks, ..
            } => self.verify_gate(ctx, required_checks, &mut delivery),
            ExactCall::GitAction { action_key, .. } => {
                self.git_action(ctx, action_key, &mut delivery)
            }
            ExactCall::McpTool { server, tool, .. }
                if server == "github" && tool == "get_pull_request_diff" =>
            {
                if !self.allowed(
                    ctx,
                    "effect:mcp.tool.invoke",
                    "Allow the requested pull request diff read?",
                ) {
                    CallOutcome::blocked("mcp_tool.not_approved")
                } else {
                    match self.review_diff(ctx, &delivery) {
                        Ok(_) => CallOutcome::default(),
                        Err(_) => CallOutcome::blocked("mcp_tool.not_approved"),
                    }
                }
            }
            ExactCall::McpTool { .. } => CallOutcome::blocked("mcp_tool.not_approved"),
            ExactCall::FileIssue(f) => self.file_issue(ctx, f),
        };
        if let (Some(w), Some(wf), Some(text)) = (
            self.workflows.upgrade(),
            self.workflow.as_ref(),
            app_step_result(call, &outcome, &delivery.check_output),
        ) {
            // An app-run step's result is kept like a turn's, so a later step that names its
            // stage in `reads_stages` (a fix sent back by failed checks) reads why. It is kept
            // under the app's own role: a step that reads by role never takes it for a model
            // step's output.
            if let Err(e) = w.keep_cloud_output(
                wf,
                ctx.run_id,
                tamma_workflows::cloud_inputs::APP_ROLE,
                &ctx.directive.stage_id,
                ctx.directive.step_seq,
                &text,
            ) {
                tracing::warn!(
                    error = %e,
                    stage = %ctx.directive.stage_id,
                    "could not save the app-run step's local result"
                );
            }
        }
        if let (Some(w), Some(wf)) = (self.workflows.upgrade(), self.workflow.as_ref()) {
            let status_str = match outcome.status {
                CallStatus::Succeeded => "succeeded",
                CallStatus::NeedsRevision => "needs_revision",
                CallStatus::Failed => "failed",
                CallStatus::Blocked => "blocked",
            };
            if let Err(e) = w.record_cloud_step_outcome(
                wf,
                ctx.run_id,
                &ctx.directive.stage_id,
                ctx.directive.step_seq,
                status_str,
                outcome.note.as_deref(),
            ) {
                // Fail closed if a succeeding step's execution evidence cannot be persisted,
                // while preserving an already-blocked or already-failed outcome (never
                // downgrading a governance refusal into a retryable failure).
                tracing::warn!(error = %e, "could not persist cloud step outcome");
                if outcome.status == CallStatus::Succeeded {
                    outcome = CallOutcome::failed("step.failed");
                }
            }
        }
        // A person's `denied` refusal on push, PR, merge, commit, or review (or any
        // non-delivery failure) invalidates delivery authorization so a later fallback `merge`
        // stage can never land a change the person refused. A technical failure during a
        // delivery step (e.g. a transient push/network error) keeps the review's approval so
        // retrying delivery does not trap the run in an unrecoverable approval loop.
        let is_delivery_call = matches!(
            call,
            ExactCall::GitAction { action_key, .. }
                if matches!(action_key.as_str(), "push" | "open_pull_request" | "merge")
        );
        if !matches!(call, ExactCall::FileIssue(_)) && outcome.status != CallStatus::Succeeded {
            let denied =
                outcome.action_outcome == Some(tamma_brain_client::protocol::ActionOutcome::Denied);
            if denied {
                delivery.refused = true;
                delivery.approved = false;
            } else if !is_delivery_call {
                delivery.approved = false;
            }
        }
        outcome
    }
}

/// Translate recognized remote tool names — harness tools (`read`, `edit`, `bash`, ...) and
/// action matrix keys (`tracker_read`, `forge_read`, `fs_write_ci`, ...) — into concrete
/// harness/MCP tools, upfront governance gates, and per-channel runtime scoping.
#[derive(Default)]
pub(crate) struct TurnPermissions {
    actions: Vec<(&'static str, &'static str)>,
    tools: Vec<String>,
    pub(crate) write: bool,
    /// True when the step asked for unscoped harness shell (`bash`, `run_tests`, `run_lint`).
    harness_shell: bool,
    /// True when the step asked for unscoped harness read (`read`, `grep`, `glob`, `search`).
    harness_read: bool,
    /// True when the step asked for unscoped harness write (`edit`, `write`, `MultiEdit`).
    harness_write: bool,
    /// True when any matrix action in `allowed_tools` grants shell execution (`Bash`), scoped to
    /// `allowed_matrix_actions` only.
    matrix_shell: bool,
    /// True when any matrix-scoped shell action carries `Mutating` or `Destructive` flags.
    mutating_matrix_shell: bool,
    /// True when any listed matrix action is not read-only (for triage read-only gating).
    has_non_readonly_matrix_action: bool,
    /// Compatibility aggregate (`harness_shell || matrix_shell`).
    shell: bool,
    tests: bool,
    lint: bool,
    /// Canonical matrix `action_id`s explicitly listed by the step.
    allowed_matrix_actions: std::collections::BTreeSet<String>,
}

impl TurnPermissions {
    /// True when this step may modify files or external state (not read-only).
    /// Includes `shell` (`bash`, `run_tests`, `run_lint`) because every shell tool invokes the
    /// harness `Bash` tool.
    fn is_mutating(&self) -> bool {
        self.write || self.shell || self.has_non_readonly_matrix_action
    }
    /// The policy the hub routes the turn by: it may edit the worktree exactly when its
    /// tools may (as the approvals that check each call say), so a step that may write is
    /// never taken for a read-only review and handed to another account mid-change.
    fn turn_policy(&self, scratch_dir: Option<PathBuf>) -> tamma_providers::approvals::ReadPolicy {
        tamma_providers::approvals::ReadPolicy {
            scratch_dir,
            worktree_edits: self.write,
            ..Default::default()
        }
    }

    fn has_read(&self) -> bool {
        self.tools
            .iter()
            .any(|t| matches!(t.as_str(), "Read" | "Grep" | "Glob"))
    }

    fn needs_worktree(&self) -> bool {
        self.write || self.harness_shell || self.mutating_matrix_shell
    }

    /// External network-backed source kinds that a reading step lists in `allowed_tools` which
    /// shell commands cannot reach when outbound shell network is disabled.
    fn offline_shell_sources(allowed_tools: &[String]) -> Vec<&'static str> {
        let mut out = Vec::new();
        for tool in allowed_tools {
            let label = match tool.as_str() {
                "forge_read" => Some("pull requests and repository host"),
                "tracker_read" => Some("issues and tickets"),
                "web_fetch" => Some("web pages"),
                _ => None,
            };
            if let Some(l) = label {
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
        out
    }

    /// True when this step only reads (project files and/or read-only matrix actions such as
    /// `tracker_read`) and never edits the worktree or runs non-read-only commands/actions.
    fn is_triage_read_only(&self) -> bool {
        !self.write
            && !self.harness_shell
            && !self.mutating_matrix_shell
            && !self.has_non_readonly_matrix_action
    }

    /// The implement gate: an implementing role's step, and any step with write tools.
    const IMPLEMENT: (&'static str, &'static str) = (
        "agent-action:implement-task",
        "Implement the requested change?",
    );

    fn require(&mut self, action: (&'static str, &'static str)) {
        if !self.actions.contains(&action) {
            self.actions.push(action);
        }
    }

    pub(crate) fn for_call(
        role: Role,
        names: &[String],
    ) -> Result<Self, tamma_workflows::brain_tools::ToolAllowlistError> {
        const TEST: (&str, &str) = ("tool:test_run", "Run project checks?");
        let resolved = tamma_workflows::brain_tools::resolve_step_tools(names)?;
        let mut p = Self::default();
        p.require(match role {
            Role::Implementer | Role::Repairer | Role::Developer => Self::IMPLEMENT,
            Role::Reviewer | Role::Pentester => {
                ("agent-action:review-diff", "Review the project changes?")
            }
            Role::Tester => TEST,
            Role::Planner
            | Role::Architect
            | Role::Orchestrator
            | Role::ProductOwner
            | Role::Devops
            | Role::Sre
            | Role::TechWriter
            | Role::UxDesigner
            | Role::Researcher
            | Role::Dba
            | Role::ScrumMaster
            | Role::Support => ("agent-action:plan-work", "Plan the requested work?"),
        });
        if resolved.has_read() {
            p.require(("tool:file_read", "Read project files?"));
        }
        if resolved.write {
            p.require(Self::IMPLEMENT);
            p.require(("tool:file_write", "Edit files in the project worktree?"));
        }
        // Only harness shell (`bash`, `run_tests`, `run_lint`) requires the `tool:test_run`
        // upfront gate. Matrix-scoped shell actions (e.g. `tracker_read`, `git_read`) are judged
        // per call at their own matrix action level.
        if resolved.harness_shell {
            p.require(TEST);
        }
        p.write = resolved.write;
        p.harness_read = resolved.harness_read;
        p.harness_write = resolved.harness_write;
        p.harness_shell = resolved.harness_shell;
        p.matrix_shell = resolved.matrix_shell;
        p.mutating_matrix_shell = resolved.mutating_matrix_shell;
        p.has_non_readonly_matrix_action = resolved.has_non_readonly_matrix_action;
        p.shell = resolved.has_shell();
        p.tests = resolved.tests;
        p.lint = resolved.lint;
        p.allowed_matrix_actions = resolved.allowed_matrix_actions;
        p.tools = resolved.tools;
        Ok(p)
    }

    fn commands(&self, confirmed: &[Vec<String>], wf: Option<&WorkflowRow>) -> Vec<Vec<String>> {
        let Some(wf) = wf else { return vec![] };
        [(self.tests, "test_command"), (self.lint, "lint_command")]
            .into_iter()
            .filter(|(needed, _)| *needed)
            .filter_map(|(_, key)| {
                serde_json::from_value::<Vec<String>>(wf.params[key].clone()).ok()
            })
            .filter(|argv| confirmed.contains(argv))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrainAccess {
    Auto,
    Asks,
    Denied,
}

/// Factual environment note for a Brain turn, derived directly from [`TurnPermissions`],
/// the turn's `within_bounds` rules (run folder, external evidence folder when attached,
/// confirmed project commands, and known in-scope read commands), and the same
/// `resolve_threshold` policy evaluation used by `authorize_cloud_action` in the callback.
fn brain_env_facts_note(
    permissions: &TurnPermissions,
    has_confirmed_commands: bool,
    has_evidence_root: bool,
    has_workflow: bool,
    policy: &tamma_workflows::governance::AutonomyPolicy,
) -> String {
    use tamma_workflows::governance::{resolve_threshold, shipped_catalog, Decision};

    let catalog = shipped_catalog();
    let classify = |allowed_by_turn: bool, action_key: &str| -> BrainAccess {
        if !allowed_by_turn {
            return BrainAccess::Denied;
        }
        match resolve_threshold(catalog, policy, action_key, policy.global_dial).decision {
            Decision::Automated => BrainAccess::Auto,
            Decision::Human if has_workflow => BrainAccess::Asks,
            Decision::Human | Decision::Denied => BrainAccess::Denied,
        }
    };

    let read_label = if has_evidence_root {
        "reading files in the run folder and the run's evidence folder"
    } else {
        "reading files in the run folder"
    };
    let outside_read_label = if has_evidence_root {
        "reads outside the run and evidence folders"
    } else {
        "reads outside the run folder"
    };

    let matrix = tamma_decide::matrix::shipped_matrix();
    let classify_level = |level: u8| -> BrainAccess {
        if level <= policy.global_dial {
            BrainAccess::Auto
        } else if has_workflow {
            BrainAccess::Asks
        } else {
            BrainAccess::Denied
        }
    };
    let max_matrix_level_for =
        |pred: &dyn Fn(&tamma_workflows::brain_tools::MatrixActionTools) -> bool| -> Option<u8> {
            permissions
                .allowed_matrix_actions
                .iter()
                .filter_map(|id| {
                    let info = tamma_workflows::brain_tools::lookup_matrix_action(id)?;
                    if !pred(info) {
                        return None;
                    }
                    let shipped = matrix
                        .action_by_id(id)
                        .map_or(tamma_decide::decision::ALWAYS_HUMAN, |a| a.level);
                    // Reflect runtime matcher floors: package installs (`NETWORK_REACH`) are always
                    // raised to `shell.run`, and `shell.run.local`/`process.server` are raised
                    // to `shell.run` before sandbox verification.
                    let shell_floor = matrix.unsandboxed_shell_level();
                    let effective = if matches!(
                        id.as_str(),
                        "deps.add"
                            | "deps.install"
                            | "deps.upgrade.major"
                            | "shell.run.local"
                            | "process.server"
                    ) {
                        shipped.max(shell_floor)
                    } else {
                        shipped
                    };
                    Some(effective)
                })
                .max()
        };

    let (write_label, write_access) = if permissions.write && !permissions.harness_write {
        let lvl = max_matrix_level_for(&|info| info.grants_write)
            .unwrap_or(tamma_decide::decision::ALWAYS_HUMAN);
        (
            "matrix-scoped file edits in the run folder",
            classify_level(lvl),
        )
    } else {
        (
            "editing files in the run folder",
            classify(permissions.write, "tool:file_write"),
        )
    };

    let mut items: Vec<(&'static str, BrainAccess)> = vec![
        (
            read_label,
            classify(permissions.has_read(), "tool:file_read"),
        ),
        (write_label, write_access),
    ];

    if permissions.harness_shell {
        // Each command is decided at its own level (`decide_tool_call`): a confirmed check is
        // `test.run`; other in-scope commands are told at the most they may need, a shell
        // command's (`shell.run`) on an editing turn and a read's on a read-only one.
        if has_confirmed_commands {
            items.push(("confirmed project checks", classify(true, "tool:test_run")));
        }
        let (other_label, other_access, denied_shell_label) = match (permissions.harness_write, has_confirmed_commands) {
            (true, true) => (
                "other known in-scope run-folder commands",
                classify(true, "tool:shell_execute"),
                "inline interpreter scripts and out-of-scope or unclassified commands",
            ),
            (true, false) => (
                "known in-scope run-folder commands",
                classify(true, "tool:shell_execute"),
                "inline interpreter scripts and out-of-scope or unclassified commands",
            ),
            (false, _) => (
                "in-scope read commands",
                classify(true, "tool:file_read"),
                "inline interpreter scripts, worktree-mutating commands, and out-of-scope or unclassified commands",
            ),
        };
        items.push((other_label, other_access));
        // `within_bounds` admits confirmed commands and known in-scope run-folder commands
        // (reads only on read-only turns; reads + worktree mutations on editing turns), while
        // denying inline scripts and out-of-scope or unclassified commands.
        items.push((denied_shell_label, BrainAccess::Denied));
    } else if permissions.matrix_shell {
        if has_confirmed_commands {
            items.push(("confirmed project checks", classify(true, "tool:test_run")));
        }
        let shell_lvl = max_matrix_level_for(&|info| info.grants_shell)
            .unwrap_or(tamma_decide::decision::ALWAYS_HUMAN);
        items.push((
            "matrix-scoped shell commands matching this step's listed actions",
            classify_level(shell_lvl),
        ));
        items.push((
            "unlisted shell commands, inline interpreter scripts, and out-of-scope or unclassified commands",
            BrainAccess::Denied,
        ));
    } else {
        items.push(("shell commands and project checks", BrainAccess::Denied));
    }

    if let Some(web_lvl) = max_matrix_level_for(&|info| {
        info.tools
            .iter()
            .any(|t| matches!(t.as_str(), "WebFetch" | "WebSearch"))
    }) {
        items.push(("allowlisted web lookups", classify_level(web_lvl)));
    }
    if let Some(mcp_lvl) =
        max_matrix_level_for(&|info| info.tools.iter().any(|t| t.starts_with("mcp__tamma__")))
    {
        items.push(("allowlisted Tamma MCP tools", classify_level(mcp_lvl)));
    }

    items.push((outside_read_label, BrainAccess::Denied));
    items.push(("writes outside the run folder", BrainAccess::Denied));

    let mut auto = Vec::new();
    let mut asks = Vec::new();
    let mut denied = Vec::new();
    for (label, access) in items {
        match access {
            BrainAccess::Auto => auto.push(label),
            BrainAccess::Asks => asks.push(label),
            BrainAccess::Denied => denied.push(label),
        }
    }

    let mode = if !permissions.write && !permissions.shell {
        "read-only scoped turn"
    } else {
        "scoped turn"
    };
    let auto_line = if auto.is_empty() {
        "none".to_owned()
    } else {
        auto.join(", ")
    };
    let mut out = format!(
        "Environment (dial {}, {mode}):\n- Runs automatically: {auto_line}.",
        policy.global_dial
    );
    if !asks.is_empty() {
        out.push_str(&format!("\n- Asks the person: {}.", asks.join(", ")));
    }
    if !denied.is_empty() {
        out.push_str(&format!("\n- Denied: {}.", denied.join(", ")));
    }
    if !permissions.allowed_matrix_actions.is_empty() {
        let listed = permissions
            .allowed_matrix_actions
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "\n- Matrix action scope: only [{listed}] are permitted on matrix-scoped tools."
        ));
    }
    out
}

fn document_kind(role: Role) -> DocumentKind {
    match role {
        Role::Planner | Role::Architect => DocumentKind::Plan,
        Role::Implementer | Role::Repairer | Role::Developer => DocumentKind::Patch,
        Role::Reviewer | Role::Pentester => DocumentKind::Review,
        Role::Tester => DocumentKind::TestReport,
        Role::Orchestrator
        | Role::ProductOwner
        | Role::Devops
        | Role::Sre
        | Role::TechWriter
        | Role::UxDesigner
        | Role::Researcher
        | Role::Dba
        | Role::ScrumMaster
        | Role::Support => DocumentKind::Summary,
    }
}

fn sanitize_id(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_.:".contains(*c))
        .take(64)
        .collect()
}

/// Whether the flow asks for the commit itself (a stage's own `call`, or one of its
/// `after_calls`), and not for a model's turn that Tamma commits as part of the same step.
fn commits_as_its_own_call(d: &tamma_brain_client::protocol::StepDirective) -> bool {
    d.exact_calls
        .iter()
        .any(|c| matches!(c, ExactCall::GitAction { action_key, .. } if action_key == "commit"))
        && (d.after_calls.unwrap_or(0) > 0 || !has_model_turn(d))
}

/// Whether a model works in this step, before any commit it also makes.
fn has_model_turn(d: &tamma_brain_client::protocol::StepDirective) -> bool {
    d.exact_calls
        .iter()
        .any(|c| matches!(c, ExactCall::ProviderTurn { .. }))
}

/// A `commit` stage that committed nothing because something went wrong. Stopping sends no
/// receipt: the step runs again after the restart.
fn commit_failed(e: &tamma_workflows::WorkflowError) -> CallOutcome {
    if e.is_blocked_secret() {
        return CallOutcome::blocked(BLOCKED_SECRET);
    }
    if e.stable_code() == Some(tamma_workflows::ports::DAEMON_STOPPING) {
        return CallOutcome::failed(tamma_brain_client::STOPPING);
    }
    if e.stable_code() == Some(tamma_workflows::engine::COMMIT_LOST) {
        tracing::warn!(error = %e, "the run's branch lost a commit it was built on");
        return CallOutcome::failed(COMMIT_LOST);
    }
    tracing::warn!(error = %e, "could not commit the run's work");
    CallOutcome::failed("git_action.failed")
}

/// A check the machine-load gate did not let run (#959). It did not run, so it did not fail:
/// the step is blocked (no turn to fix tests that never ran), and the log says why (the gate's
/// own event already did). Turned away because Tamma is stopping, it says so, and the driver
/// sends no receipt: the step runs again after the restart.
fn held_out(e: &tamma_workflows::WorkflowError) -> CallOutcome {
    tracing::warn!(
        code = e.stable_code(),
        "a project check was not let run: {}",
        e.message
    );
    if e.stable_code() == Some(tamma_workflows::ports::DAEMON_STOPPING) {
        return CallOutcome::failed(tamma_brain_client::STOPPING);
    }
    CallOutcome::blocked("verify_gate.load_gate")
}

/// Fixed check table. Returns the check family (`tests` | `lint`) and argv.
/// The checks a project may not have: only `build` (many projects, a plain Node package or a
/// script folder, build nothing). Tests always must run; lint already has a default for the
/// projects the gate knows; any other name is the cell's to get right.
const OPTIONAL_CHECKS: [&str; 1] = ["build"];

/// Whether `check` is optional and the run names no command for it at all (the parameter is
/// absent, not merely unreadable).
fn optional_check_unset(check: &str, wf: Option<&WorkflowRow>) -> bool {
    OPTIONAL_CHECKS.contains(&check)
        && wf.is_some_and(|wf| wf.params[format!("{check}_command")].is_null())
}

fn check_command(root: &Path, check: &str) -> Option<(&'static str, Vec<String>)> {
    let rust = root.join("Cargo.toml").is_file();
    let node = root.join("package.json").is_file();
    let argv: &[&str] = match check {
        "cargo_test" => &["cargo", "test", "--quiet"],
        "cargo_clippy" => &["cargo", "clippy", "--quiet", "--", "-D", "warnings"],
        "pnpm_test" => &["pnpm", "test"],
        "pnpm_lint" => &["pnpm", "lint"],
        "tests" if rust => &["cargo", "test", "--quiet"],
        "tests" if node => &["pnpm", "test"],
        "lint" if rust => &["cargo", "clippy", "--quiet", "--", "-D", "warnings"],
        "lint" if node => &["pnpm", "lint"],
        _ => return None,
    };
    let family = if check.contains("lint") || check.contains("clippy") {
        "lint"
    } else {
        "tests"
    };
    Some((family, argv.iter().map(|s| (*s).to_owned()).collect()))
}

/// Whether a reviewer approved, from any reply shape a review cell has asked for:
/// * `{"verdict": "approve" | "request_changes" | "reject"}` (the contract this step appends);
/// * `{"decision": "approve" | "request-changes" | "needs-discussion"}` (the Review shape the
///   audited plan-review and triage-review cells ask for);
/// * `{"summary": {"decision": "APPROVE" | "REQUEST_CHANGES"}}` (the code-review cells);
/// * `{"verdict": {"decision": "APPROVE" | "REQUEST_CHANGES" | "NEEDS_DISCUSSION"}}` (the review
///   cells before the audit, which a stored run can still produce).
///
/// `needs-discussion` is the reviewer's stop rule (a person has to decide): never an approval.
/// Every slot present is read: an unrecognised value, or slots that disagree, give `None`
/// (the reply names no clear decision), so only a reply whose every decision approves
/// approves.
fn review_approved(doc: &Value) -> Option<bool> {
    let verdict = &doc["verdict"];
    // `verdict` is a slot of its own unless it is the pre-audit object holding `decision`.
    let slots = [
        (!verdict.is_object()).then_some(verdict),
        Some(&doc["decision"]),
        Some(&doc["summary"]["decision"]),
        Some(&verdict["decision"]),
    ];
    let mut decision = None;
    for slot in slots.into_iter().flatten().filter(|v| !v.is_null()) {
        let approved = match slot
            .as_str()?
            .trim()
            .to_ascii_lowercase()
            .replace('-', "_")
            .as_str()
        {
            "approve" => true,
            "request_changes" | "reject" | "needs_discussion" => false,
            _ => return None,
        };
        if decision.is_some_and(|d| d != approved) {
            return None;
        }
        decision = Some(approved);
    }
    decision
}

/// Severities that block delivery whatever the decision says.
const BLOCKING_SEVERITIES: &[&str] = &["blocking", "critical"];

/// One open review finding as the completion check keeps it: its text and severity, so the
/// run's next step can name what to address.
fn open_issue(issue: &Value) -> Value {
    let text = match issue {
        Value::String(s) => s.as_str(),
        _ => ["description", "text", "title", "message", "summary"]
            .iter()
            .find_map(|k| issue[*k].as_str())
            .unwrap_or_default(),
    };
    json!({
        "text": tamma_core::redact::sanitize(text.trim(), 300),
        "severity": issue["severity"].as_str().map(|s| s.trim().to_ascii_lowercase()),
    })
}

/// The review's decision and the findings that still need a response.
fn reviewer_verdict_details(bytes: &[u8]) -> Option<(bool, Vec<Value>)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = tamma_workflows::ports::extract_review_object(text)?;
    let issues = doc["issues"].as_array();
    // Read as `is_polish_severity` reads polish: any case, surrounding spaces ignored.
    let blocking = |i: &Value| {
        i["severity"].as_str().is_some_and(|s| {
            BLOCKING_SEVERITIES
                .iter()
                .any(|b| b.eq_ignore_ascii_case(s.trim()))
        })
    };
    // The pre-audit shape lists blocking findings in `verdict.blockingIssues`: each one is
    // an open comment, and any one blocks approval.
    let blocking_listed: Vec<Value> = doc["verdict"]["blockingIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let mut issue = open_issue(i);
            if issue["severity"].is_null() {
                issue["severity"] = json!("blocking");
            }
            issue
        })
        .collect();
    if !blocking_listed.is_empty() || issues.is_some_and(|list| list.iter().any(blocking)) {
        let mut open: Vec<Value> = issues.into_iter().flatten().map(open_issue).collect();
        open.extend(blocking_listed);
        return Some((false, open));
    }
    let approved = review_approved(&doc)?;
    // Polish on a review that approved is optional, with the same severities a local run's
    // completion check accepts (`tamma_workflows::completion::POLISH_SEVERITIES`). Every
    // other issue, and any issue on a review that did not approve, still needs a response.
    let open = issues
        .into_iter()
        .flatten()
        .filter(|i| {
            !(approved
                && i["severity"]
                    .as_str()
                    .is_some_and(tamma_workflows::completion::is_polish_severity))
        })
        .map(open_issue)
        .collect();
    Some((approved, open))
}

#[cfg(test)]
fn reviewer_verdict(bytes: &[u8]) -> Option<bool> {
    reviewer_verdict_details(bytes).map(|(approved, _)| approved)
}

fn step_runner(
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> tamma_workflows::ports::ProcessRunner {
    tamma_workflows::ports::ProcessRunner {
        terminate_tree: Some(tamma_pty::process::terminate_tree),
        agent_pids: agent_pids.clone(),
        confine_with: None,
    }
}

/// Runs `argv` with no OS sandbox: Tamma's own read-only git commands, and a check only where
/// no sandbox confines agent code ([`CheckConfinement::Unsandboxed`]) or where it was allowed
/// as an unconfirmed command after the sandbox failed ([`CheckConfinement::SandboxFailed`]).
fn run_bounded(
    cwd: &Path,
    argv: &[String],
    ctx: &StepContext<'_>,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> tamma_workflows::ports::CommandOutcome {
    step_runner(agent_pids).run_cancellable(cwd, argv, CHECK_TIMEOUT, || ctx.cancel.is_cancelled())
}

/// Runs a confirmed check inside `sandbox`, confined as the agent's own shell commands are
/// (TAM-110). `Err`: the sandbox could not confine it, and it did not run.
fn run_check_confined(
    sandbox: &tamma_providers::sandbox::CommandSandbox,
    scratch: &Path,
    local_servers: bool,
    cwd: &Path,
    argv: &[String],
    ctx: &StepContext<'_>,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> Result<tamma_workflows::ports::CommandOutcome, tamma_providers::sandbox::Unavailable> {
    #[cfg(unix)]
    {
        step_runner(agent_pids).run_confined(
            sandbox,
            scratch,
            local_servers,
            cwd,
            argv,
            CHECK_TIMEOUT,
            || ctx.cancel.is_cancelled(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (sandbox, scratch, local_servers, cwd, argv, ctx, agent_pids);
        Err(tamma_providers::sandbox::Unavailable::UnsupportedOs)
    }
}

/// The reason a ProviderTurn is malformed, if any. `allowed_tools` (empty = no tools) is a
/// hard allowlist restriction; `max_turns` is optional (`None` = no limit, `Some(0)` invalid).
fn turn_restriction_gap(allowed_tools: &[String], max_turns: Option<u16>) -> Option<&'static str> {
    if max_turns == Some(0) {
        return Some("provider_turn.invalid_turn_budget");
    }
    if allowed_tools.len() > MAX_ALLOWED_TOOLS || !allowed_tools.iter().all(|t| valid_tool_name(t))
    {
        return Some("provider_turn.invalid_tool_allowlist");
    }
    None
}

pub(crate) struct ChatPlanner {
    pub workflows: Weak<Workflows>,
    pub service: Arc<tamma_brain_client::BrainService>,
    pub hub: Option<Arc<ProviderHub>>,
    pub runtime: tokio::runtime::Handle,
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    /// Cancelled when the daemon stops: a wait for an approval ends with it.
    pub shutdown: tokio_util::sync::CancellationToken,
}

fn cloud_request_id(
    workflow_id: &str,
    outputs: &serde_json::Map<String, Value>,
    playbook: &str,
) -> String {
    let continuations = outputs
        .get("cloud_binding")
        .and_then(|v| v["continuations"].as_u64())
        .or_else(|| {
            outputs
                .get(playbook)
                .and_then(|v| v["continuations"].as_u64())
        })
        .unwrap_or(0);
    let gate_attempts = outputs
        .get("cloud_binding")
        .and_then(|v| v["gate_attempts"].as_u64())
        .unwrap_or(0);
    let base = if continuations == 0 {
        workflow_id.to_owned()
    } else {
        format!("{workflow_id}:c{continuations}")
    };
    if gate_attempts == 0 {
        base
    } else {
        format!("{base}:g{gate_attempts}")
    }
}

impl ChatPlanner {
    /// Starts the debug run for work whose requirements named `desktop-debug`. The run uses
    /// the work's managed checkout and the project's confirmed test and lint commands.
    fn start_debug(
        &self,
        w: &Workflows,
        workflow: &tamma_workflows::engine::WorkflowRow,
    ) -> tamma_workflows::Result<String> {
        use tamma_workflows::devruns::{labels_of, DevStart, Kind};
        if !w.devruns_ready() {
            return Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::InvalidRequest,
                "DEVRUN.UNAVAILABLE",
                "Debug runs are off on this computer. Turn them on to hunt this bug.",
            ));
        }
        let exec = DaemonExecutor::new(
            self.hub.clone(),
            workflow.params["repo_path"].as_str().map(PathBuf::from),
            self.workflows.clone(),
            Some(workflow.clone()),
            self.agent_pids.clone(),
        );
        // The same `effect:worktree.create` check as every other Tamma AI step: the person
        // approves the checkout (or policy allows it) before the hunt touches the project. The
        // check gives up when the work run stops or the daemon does.
        let Some(root) = exec.ensure_worktree_until(&self.shutdown) else {
            // The daemon stopped while the approval was open: the work run is not failed; it
            // asks again after the restart.
            if self.shutdown.is_cancelled() {
                return Err(tamma_workflows::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    tamma_workflows::ports::DAEMON_STOPPING,
                    "Tamma is stopping.",
                ));
            }
            return Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::InvalidRequest,
                "DEVRUN.WORKTREE_DECLINED",
                "The debug run needs a project worktree, and it was not created.",
            ));
        };
        let request = tamma_workflows::engine::work_request_text(&workflow.params);
        // The same run context as the requirements run that named `desktop-debug`. Only a
        // requirements hand-off starts a debug run, and a hand-off names its requirements run.
        let Some(source) = w.requirements_source(workflow)? else {
            return Err(tamma_workflows::WorkflowError::internal(
                "A debug run starts only from a requirements hand-off.",
            ));
        };
        let id = w.devrun_start(&DevStart {
            kind: Kind::Debug,
            project_id: workflow.project_id.clone(),
            thread_id: Some(source.thread_id),
            work_workflow_id: workflow.workflow_id.clone(),
            work_stage: "cloud/debug".into(),
            parent_run_id: None,
            request,
            labels: labels_of(&workflow.params),
            worktree: root.clone(),
            origin: source.origin,
            request_id: Some(source.request_id),
            test_command: exec.confirmed_command(&root, "tests", "test_command"),
            lint_command: exec.confirmed_command(&root, "lint", "lint_command"),
            base_oid: head_oid(&root),
            single_session: false,
            direct_fix_reason: None,
        })?;
        // Driven in the background; the cloud stage watches its status.
        w.devrun_kick(&id);
        Ok(id)
    }
}

/// The commit a worktree is at, when git can tell.
fn head_oid(root: &std::path::Path) -> Option<String> {
    let git = tamma_git::Git::system().ok()?;
    let out = git
        .cmd(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .run()
        .ok()?;
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit())).then_some(oid)
}

pub(crate) fn workflow_error(
    e: tamma_brain_client::BrainClientError,
) -> tamma_workflows::WorkflowError {
    let message = if e.is_update_required() {
        tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE.to_owned()
    } else {
        match e.code() {
            Some(tamma_brain_client::protocol::ErrorCode::WorkflowNotAvailable) => {
                tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE.to_owned()
            }
            _ => e.to_string(),
        }
    };
    workflow_error_with_message(&e.stable_code(), &message)
}

fn workflow_error_code(code: &str) -> tamma_workflows::WorkflowError {
    let message = match code {
        "BRAIN.RESTRICTIONS_UNENFORCED" => {
            tamma_brain_client::BrainClientError::RestrictionsUnenforced.to_string()
        }
        "BRAIN.NO_WORKSPACE" => tamma_brain_client::BrainClientError::NoWorkspace.to_string(),
        tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE => {
            tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE_MESSAGE.to_owned()
        }
        tamma_brain_client::error::CLIENT_UPDATE_REQUIRED
        | "client_update_required"
        | tamma_brain_client::error::PROTOCOL_UPDATE_REQUIRED => {
            tamma_brain_client::error::CLIENT_UPDATE_REQUIRED_MESSAGE.to_owned()
        }
        _ => "Tamma AI".to_owned(),
    };
    workflow_error_with_message(code, &message)
}

fn workflow_error_with_message(code: &str, message: &str) -> tamma_workflows::WorkflowError {
    let code = code.replacen("BRAIN.", "TAMMA_AI.", 1);
    tamma_workflows::WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, &code, message)
}

/// Why this version cannot run the flow `id`, though Tamma AI offers it. Triage works on one
/// issue of the project's tracker, and no start here names one yet.
fn not_startable_here(id: &str) -> Option<&'static str> {
    (id == tamma_brain_client::triage::DESKTOP_TRIAGE_WORKFLOW_ID)
        .then_some("Triage with Tamma AI is not available in this version yet.")
}

fn to_cloud_catalog_entries(
    catalog: tamma_brain_client::WorkflowCatalogResponse,
) -> Vec<tamma_workflows::service::CloudCatalogEntry> {
    catalog
        .workflows
        .into_iter()
        .map(|e| {
            let here = not_startable_here(&e.id);
            tamma_workflows::service::CloudCatalogEntry {
                id: e.id,
                title: e.title,
                description: e.description,
                workflow_version: e.workflow_version,
                tier: e.tier.as_str().to_owned(),
                delivers_changes: e.delivers_changes,
                roles: e.roles.into_iter().map(|r| r.as_str().to_owned()).collect(),
                available: e.available && here.is_none(),
                unavailable_reason: here.map(str::to_owned).or(e.unavailable_reason),
            }
        })
        .collect()
}

impl tamma_workflows::service::CloudPlanner for ChatPlanner {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        self.service.planning_enabled().map_err(workflow_error)
    }

    fn validate_request(&self, request: &str) -> tamma_workflows::Result<()> {
        use tamma_brain_client::protocol::limits::{MAX_SUMMARY_CHARS, MAX_TITLE_CHARS};
        if request
            .chars()
            .take(MAX_TITLE_CHARS)
            .all(char::is_whitespace)
            || request.chars().count() > MAX_TITLE_CHARS + MAX_SUMMARY_CHARS
        {
            return Err(tamma_workflows::WorkflowError::invalid(
                "Enter a request of 1 to 4,256 characters for Tamma AI.",
            ));
        }
        Ok(())
    }

    fn start(
        &self,
        workflow: &tamma_workflows::engine::WorkflowRow,
        playbook: &str,
    ) -> tamma_workflows::Result<String> {
        Ok(self.start_run(workflow, playbook)?.run_id)
    }

    fn start_run(
        &self,
        workflow: &tamma_workflows::engine::WorkflowRow,
        playbook: &str,
    ) -> tamma_workflows::Result<tamma_workflows::service::CloudStart> {
        if let Some(why) = not_startable_here(playbook) {
            return Err(workflow_error_with_message(
                tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE,
                why,
            ));
        }
        let request = workflow.params["brief"].as_str().unwrap_or_default();
        let workflows = self.workflows.upgrade();
        // Work whose requirements were settled keeps the request and the document here: each
        // step this computer runs reads them locally (`DaemonExecutor`), the server gets a fixed
        // title. Settled on Tamma AI, the work starts the workflow the server named next
        // (`desktop-issue-cycle`), with the same run context.
        let settled = match &workflows {
            Some(w) => w.requirements_brief(workflow)?.is_some(),
            None => false,
        };
        let handoff = match &workflows {
            Some(w) => w.requirements_handoff(workflow)?,
            None => None,
        };
        let workflow_id = handoff
            .as_ref()
            .map_or_else(|| playbook.to_owned(), |h| h.next_workflow_id.clone());
        if let Some(why) = not_startable_here(&workflow_id) {
            return Err(workflow_error_with_message(
                tamma_brain_client::error::WORKFLOW_NOT_AVAILABLE,
                why,
            ));
        }
        // A bug whose cause is unknown: the debug hunt runs here as a debug run (its steps and
        // trusted values on this computer, its decisions on Tamma AI), not as a generic cycle.
        if let (Some(w), Some(h)) = (&workflows, &handoff) {
            if h.next_workflow_id == tamma_brain_client::devruns::DESKTOP_DEBUG_WORKFLOW_ID {
                return Ok(tamma_workflows::service::CloudStart {
                    run_id: self.start_debug(w, workflow)?,
                    delivers_changes: Some(true),
                });
            }
        }
        // Scrub the whole request before cutting it, so a key or a home folder that straddles
        // the 256-character title cut is still removed. `BrainService::run_with_executor` keeps
        // this title and summary on this computer and sends only `title: "-"` / `summary: ""`
        // to the server.
        let (title, summary) = if settled && request.trim().is_empty() {
            (
                tamma_brain_client::protocol::WIRE_REQUEST_TITLE.to_owned(),
                String::new(),
            )
        } else {
            tamma_brain_client::scrub::split_request(request)
        };
        let params = tamma_brain_client::RunStartParams {
            workflow_id,
            issue: tamma_brain_client::service::IssueParams {
                title,
                summary: (!summary.is_empty()).then_some(summary),
                labels: None,
                language: None,
            },
            client_request_id: Some(cloud_request_id(
                &workflow.workflow_id,
                &workflow.outputs,
                playbook,
            )),
            wait: false,
            inputs: std::collections::BTreeMap::new(),
        };
        let root = workflow.params["repo_path"].as_str().map(PathBuf::from);
        let exec = Arc::new(DaemonExecutor::new(
            self.hub.clone(),
            root,
            self.workflows.clone(),
            Some(workflow.clone()),
            self.agent_pids.clone(),
        ));
        let context = handoff
            .as_ref()
            .and_then(|h| crate::brain_requirements::handoff_context(&self.service, &h.context));
        let cached_dc = self
            .service
            .cached_workflow_catalog()
            .ok()
            .flatten()
            .and_then(|c| c.workflows.into_iter().find(|e| e.id == playbook))
            .map(|e| e.delivers_changes);
        let on_started: Option<tamma_brain_client::service::RunStartedObserver> =
            workflows.clone().map(|w| {
                let wf_clone = workflow.clone();
                let playbook_owned = playbook.to_owned();
                Arc::new(move |run_id: &str, started_dc: Option<bool>| {
                    let effective_dc = started_dc.or(cached_dc).unwrap_or(true);
                    if effective_dc {
                        let repo_ready = w
                            .cloud_repo_confirm_ready(&wf_clone, None)
                            .map_err(|e| tamma_brain_client::BrainClientError::Local(e.message))?;
                        if !repo_ready {
                            return Err(tamma_brain_client::BrainClientError::Local(
                                "REPO_CONFIRM.REQUIRED".into(),
                            ));
                        }
                        let ready = w
                            .cloud_test_command_ready(&wf_clone)
                            .map_err(|e| tamma_brain_client::BrainClientError::Local(e.message))?;
                        if !ready {
                            return Err(tamma_brain_client::BrainClientError::Local(
                                "TEST_COMMAND.REQUIRED".into(),
                            ));
                        }
                    }
                    w.bind_cloud_workflow_run(
                        &wf_clone.workflow_id,
                        &playbook_owned,
                        run_id,
                        effective_dc,
                    )
                    .map_err(|e| tamma_brain_client::BrainClientError::Local(e.message))
                }) as tamma_brain_client::service::RunStartedObserver
            });
        let run = match context {
            Some(ctx) => self.runtime.block_on(
                self.service
                    .run_in_context_gated(params, ctx, exec, on_started),
            ),
            None => self
                .runtime
                .block_on(self.service.run_from_chat_gated(params, exec, on_started)),
        }
        .map_err(|e| match &e {
            tamma_brain_client::BrainClientError::Local(msg) if msg == "REPO_CONFIRM.REQUIRED" => {
                tamma_workflows::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    "TAMMA_AI.REPO_CONFIRM_REQUIRED",
                    "Confirm this project's repository before running a delivering playbook.",
                )
            }
            tamma_brain_client::BrainClientError::Local(msg) if msg == "TEST_COMMAND.REQUIRED" => {
                tamma_workflows::WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    "TAMMA_AI.TEST_COMMAND_REQUIRED",
                    "Confirm a test command for this project before running a delivering playbook.",
                )
            }
            _ => workflow_error(e),
        })?;
        // `run_with_executor` builds this answer in this process: either its own `json!` with
        // the started run's `String` id, or, on a replay, `run_status` over the stored
        // `RunRecord`, whose `run_id` is a `String` too.
        Ok(tamma_workflows::service::CloudStart {
            run_id: run["run_id"]
                .as_str()
                .expect("a started Brain run always carries its run_id")
                .to_owned(),
            delivers_changes: run["delivers_changes"].as_bool(),
        })
    }

    fn catalog(&self) -> tamma_workflows::Result<tamma_workflows::service::CloudCatalogResult> {
        match self.runtime.block_on(self.service.workflow_catalog()) {
            Ok(Some(c)) => Ok(tamma_workflows::service::CloudCatalogResult::Loaded(
                to_cloud_catalog_entries(c),
            )),
            Ok(None) => Ok(tamma_workflows::service::CloudCatalogResult::Unavailable),
            Err(e) => Err(workflow_error(e)),
        }
    }

    fn cached_catalog(
        &self,
    ) -> tamma_workflows::Result<Option<Vec<tamma_workflows::service::CloudCatalogEntry>>> {
        Ok(self
            .service
            .cached_workflow_catalog()
            .map_err(workflow_error)?
            .map(to_cloud_catalog_entries))
    }

    fn status(&self, run_id: &str) -> tamma_workflows::Result<String> {
        if let Some(w) = self.workflows.upgrade() {
            if let Some((status, code)) = w.devrun_status(run_id)? {
                return match status.as_str() {
                    "active" => Ok("running".into()),
                    // An escalated hunt escalates the work run (`Step::CloudEscalated`), so the
                    // person sees it in the inbox instead of a failed stage.
                    "completed" | "escalated" => Ok(status),
                    _ => Err(tamma_workflows::WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidRequest,
                        "DEVRUN.NOT_COMPLETED",
                        format!(
                            "The debug run ended without a fix ({}).",
                            code.as_deref().unwrap_or(&status)
                        ),
                    )),
                };
            }
        }
        let run = self
            .service
            .run_status(tamma_brain_client::RunIdParams {
                run_id: run_id.into(),
            })
            .map_err(workflow_error)?;
        let status = run["status"].as_str().unwrap_or("failed");
        if status == "awaiting_children" && run["has_waiting_descendant"].as_bool().unwrap_or(false)
        {
            return Ok("awaiting_human".to_owned());
        }
        if !matches!(
            status,
            "running" | "awaiting_children" | "awaiting_human" | "completed"
        ) {
            if let Some(code) = run["last_error_code"].as_str() {
                if code == "BRAIN.UNKNOWN_INSTANCE" {
                    return Ok("expired".to_owned());
                }
                return Err(workflow_error_code(code));
            }
        }
        Ok(status.to_owned())
    }

    fn cancel(&self, run_id: &str) -> tamma_workflows::Result<()> {
        if let Some(w) = self.workflows.upgrade() {
            if w.devrun_status(run_id)?.is_some() {
                return w.devrun_stop(run_id);
            }
        }
        self.service
            .run_cancel(tamma_brain_client::RunIdParams {
                run_id: run_id.into(),
            })
            .map_err(workflow_error)?;
        Ok(())
    }

    fn cell_run_presence(
        &self,
        run_id: &str,
    ) -> tamma_workflows::Result<tamma_workflows::service::CellRunPresence> {
        let presence = self
            .runtime
            .block_on(self.service.cell_run_presence(run_id))
            .map_err(workflow_error)?;
        Ok(match presence {
            tamma_brain_client::CellRunPresence::Exists => {
                tamma_workflows::service::CellRunPresence::Exists
            }
            tamma_brain_client::CellRunPresence::Missing => {
                tamma_workflows::service::CellRunPresence::Missing
            }
            tamma_brain_client::CellRunPresence::Unknown => {
                tamma_workflows::service::CellRunPresence::Unknown
            }
        })
    }
}

/// When a turn's sandbox wrapper is armed (`TurnConfinement::Pending`) but no Bash call has
/// completed the live wrapper handshake yet, a direct-first project command (e.g. `node t.js`,
/// level 85 unsandboxed vs 40 sandboxed) would otherwise open a person gate at dial 75 because
/// the provider waits for approval before invoking the wrapper. Rather than granting unverified
/// credit or blocking on a person, deny once per armed attempt with a short instruction to run
/// `pwd` first (which auto-approves within the dial and completes the handshake) and retry.
/// If the command is refused, still above the dial when sandboxed, or the one-time retry was
/// already used, return `None` so normal gating runs.
fn pending_sandbox_handshake_deny(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    cancel: &tokio_util::sync::CancellationToken,
    request: &ApprovalRequest,
    controller: &tamma_providers::sandbox::TurnSandboxController,
) -> Option<&'static str> {
    if cancel.is_cancelled() || policy.sleep_refused(request) {
        return None;
    }
    let canonical = tamma_providers::tool_actions::canonical(request);
    if !matches!(canonical.tool_name.as_str(), "Bash" | "shell") || shell_without_command(request) {
        return None;
    }
    let (_, unsandboxed_level) = shell_gate(policy, scope, request, CheckConfinement::Unsandboxed)?;
    if unsandboxed_level <= policy.dial {
        // Already auto-approved (e.g. `pwd`, `ls`): let it run immediately so it performs the
        // live wrapper handshake.
        return None;
    }
    let sandboxed_policy = tamma_providers::approvals::ReadPolicy {
        sandbox_verified: true,
        ..policy.clone()
    };
    let (_, sandboxed_level) = shell_gate(
        &sandboxed_policy,
        scope,
        request,
        CheckConfinement::Sandboxed,
    )?;
    if sandboxed_level > policy.dial {
        // Still requires a person even inside the verified sandbox; ask immediately.
        return None;
    }
    if !controller.take_pending_handshake_retry() {
        return None;
    }
    Some(
        "Sandbox not confirmed yet for this turn: run `pwd` first to confirm confinement, then retry.",
    )
}

/// Per-channel runtime scope for one Brain step: distinguishes harness-granted channels
/// (`read`, `edit`, `bash`) from channels granted only for specific matrix action keys
/// (`tracker_read`, `forge_read`, `fs_write_ci`, `web_fetch`, ...).
///
/// `Default` fails closed (denies every channel).
#[derive(Debug, Clone, Default)]
struct StepToolScope {
    harness_read: bool,
    harness_write: bool,
    harness_shell: bool,
    allowed_matrix_actions: std::collections::BTreeSet<String>,
    allowed_tools: Vec<String>,
}

impl StepToolScope {
    /// Unscoped harness channels for pre-existing unit tests that construct
    /// [`BrainStepApprovals`] directly without [`TurnPermissions`].
    #[cfg(test)]
    fn legacy_unscoped_for_tests() -> Self {
        Self {
            harness_read: true,
            harness_write: true,
            harness_shell: true,
            allowed_matrix_actions: std::collections::BTreeSet::new(),
            allowed_tools: Vec::new(),
        }
    }

    fn from_permissions(p: &TurnPermissions) -> Self {
        Self {
            harness_read: p.harness_read,
            harness_write: p.harness_write,
            harness_shell: p.harness_shell,
            allowed_matrix_actions: p.allowed_matrix_actions.clone(),
            allowed_tools: p.tools.clone(),
        }
    }

    /// True when the harness tool channel is granted unscoped by a harness tool name.
    ///
    /// When `harness_shell` is combined with matrix-only writes (e.g. `["run_tests", "fs_write_ci"]`
    /// or `["bash", "fs_write_ci"]` where `!harness_write`), shell calls are NOT unscoped so that
    /// matrix write keys can never widen shell writes across the worktree.
    fn is_channel_unscoped(&self, canonical_tool_name: &str) -> bool {
        match canonical_tool_name {
            "Read" | "Grep" | "Glob" => self.harness_read,
            "Write" | "Edit" | "MultiEdit" | "apply_patch" => self.harness_write,
            "Bash" | "shell" => {
                self.harness_shell && (self.harness_write || self.allowed_matrix_actions.is_empty())
            }
            _ => false,
        }
    }

    /// True when one classified action part on a scoped channel is permitted by this step.
    fn permits_part_action(&self, canonical_tool_name: &str, action_id: &str) -> bool {
        if self.allowed_matrix_actions.contains(action_id) {
            return true;
        }
        // Harness shell without harness write (e.g. `["run_tests", "fs_write_ci"]`,
        // `["bash", "fs_write_ci"]`): permits local reads and confirmed `test.run`, while
        // requiring any mutating/remote shell action to be explicitly listed in
        // `allowed_matrix_actions`.
        if self.harness_shell
            && !self.harness_write
            && matches!(canonical_tool_name, "Bash" | "shell")
            && matches!(
                action_id,
                "fs.read" | "fs.read.toolchain" | "git.read" | "test.run"
            )
        {
            return true;
        }
        // Harness read steps (`["read", "grep", "glob"]`) allow Codex's pure-read shell path
        // (and rewritten multi-path reads like `cat`) when every shell part is a safe local read.
        if self.harness_read
            && matches!(canonical_tool_name, "Bash" | "shell")
            && matches!(action_id, "fs.read" | "fs.read.toolchain" | "git.read")
        {
            return true;
        }
        false
    }

    /// Verifies that EVERY part/target of `classified` (plus `winning_action_id`) is permitted
    /// by this step's scope, and fails closed if any target list was truncated.
    fn permits_classified_call(
        &self,
        canonical_tool_name: &str,
        classified: &tamma_providers::approvals::Classified,
        winning_action_id: &str,
    ) -> Result<(), String> {
        if self.is_channel_unscoped(canonical_tool_name) {
            return Ok(());
        }
        if classified.part_actions_truncated {
            return Err("truncated_targets".to_owned());
        }
        if classified.part_action_ids.is_empty() {
            return Err(winning_action_id.to_owned());
        }
        for part_id in &classified.part_action_ids {
            if !self.permits_part_action(canonical_tool_name, part_id) {
                return Err(part_id.clone());
            }
        }
        if !self.permits_part_action(canonical_tool_name, winning_action_id) {
            return Err(winning_action_id.to_owned());
        }
        Ok(())
    }

    fn refusal_message(&self, step: &str, action_id: &str) -> String {
        if self.allowed_matrix_actions.is_empty() {
            format!(
                "Step '{step}' does not permit action '{action_id}' on this tool. \
                 Continue without using it."
            )
        } else {
            let listed = self
                .allowed_matrix_actions
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Step '{step}' only permits [{listed}] on this tool, not '{action_id}'. \
                 Continue without using it."
            )
        }
    }
}

/// Approval handler for one Brain step: in-allowlist calls go through [`decide_tool_call`];
/// out-of-allowlist calls (including calls on matrix-scoped channels that classify to an action
/// the step did not list) are held pre-execution and routed through the orchestrator's rules-only
/// decider ([`Workflows::authorize_held_tool_call`], <= 100 ms, no model call).
struct BrainStepApprovals {
    step: String,
    role: Role,
    /// True only when this step runs in a managed Git worktree (never the person's original
    /// checkout). Without a managed worktree, held writes must never be classified as
    /// `fs.write.worktree` or auto-allowed.
    in_worktree: bool,
    workflows: Weak<Workflows>,
    workflow: Option<WorkflowRow>,
    policy: tamma_providers::approvals::ReadPolicy,
    scope: Option<PathBuf>,
    cancel: tokio_util::sync::CancellationToken,
    confined_turn: Arc<tamma_providers::sandbox::TurnSandboxController>,
    /// The environment the hub launched the agent with, once it did
    /// ([`tamma_providers::driver::TurnExecutionContext::record_inherited_env`]).
    inherited_env: tamma_providers::driver::InheritedEnvSlot,
    /// Per-channel matrix-action scope derived from [`TurnPermissions`].
    step_scope: StepToolScope,
}

impl BrainStepApprovals {
    fn live_policy_and_confinement(
        &self,
    ) -> (
        std::borrow::Cow<'_, tamma_providers::approvals::ReadPolicy>,
        CheckConfinement,
        tamma_providers::sandbox::TurnConfinement,
    ) {
        let turn_confinement = self.confined_turn.confinement();
        let (sandbox_verified, confinement) = match turn_confinement {
            tamma_providers::sandbox::TurnConfinement::Verified => {
                (true, CheckConfinement::Sandboxed)
            }
            tamma_providers::sandbox::TurnConfinement::Failed => {
                (false, CheckConfinement::SandboxFailed)
            }
            tamma_providers::sandbox::TurnConfinement::Pending
            | tamma_providers::sandbox::TurnConfinement::Unsandboxed => {
                (false, CheckConfinement::Unsandboxed)
            }
        };
        let live_dial = self
            .workflows
            .upgrade()
            .map(|wf| wf.effective_dial())
            .unwrap_or(self.policy.dial);
        let eff_worktree_edits = self.policy.worktree_edits && self.in_worktree;
        let eff_allow_mutating_matrix_shell =
            self.policy.allow_mutating_matrix_shell && self.in_worktree;
        let inherited_env = self
            .inherited_env
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| self.policy.inherited_env.clone());
        let turn_policy = if sandbox_verified == self.policy.sandbox_verified
            && inherited_env == self.policy.inherited_env
            && live_dial == self.policy.dial
            && eff_worktree_edits == self.policy.worktree_edits
            && eff_allow_mutating_matrix_shell == self.policy.allow_mutating_matrix_shell
        {
            std::borrow::Cow::Borrowed(&self.policy)
        } else {
            std::borrow::Cow::Owned(tamma_providers::approvals::ReadPolicy {
                dial: live_dial,
                worktree_edits: eff_worktree_edits,
                allow_mutating_matrix_shell: eff_allow_mutating_matrix_shell,
                sandbox_verified,
                inherited_env,
                ..self.policy.clone()
            })
        };
        (turn_policy, confinement, turn_confinement)
    }

    fn live_context(
        &self,
        request: &ApprovalRequest,
    ) -> Result<
        (
            std::borrow::Cow<'_, tamma_providers::approvals::ReadPolicy>,
            CheckConfinement,
        ),
        &'static str,
    > {
        let (turn_policy, confinement, turn_confinement) = self.live_policy_and_confinement();
        if turn_confinement == tamma_providers::sandbox::TurnConfinement::Pending {
            if let Some(reason) = pending_sandbox_handshake_deny(
                &turn_policy,
                self.scope.as_deref(),
                &self.cancel,
                request,
                &self.confined_turn,
            ) {
                return Err(reason);
            }
        }
        Ok((turn_policy, confinement))
    }
    fn decide_in_allowlist(
        &self,
        request: &ApprovalRequest,
        gate_ctx: Option<&tamma_providers::tool_allowlist::AllowlistGateContext>,
    ) -> ApprovalDecision {
        let (turn_policy, confinement) = match self.live_context(request) {
            Ok(v) => v,
            Err(reason) => return ApprovalDecision::deny(reason),
        };
        let bounded_policy = match gate_ctx {
            Some(ctx) => std::borrow::Cow::Owned(tamma_providers::approvals::ReadPolicy {
                walk_cap: Some(ctx.remaining_walk_cap()),
                ..turn_policy.into_owned()
            }),
            None => turn_policy,
        };
        let canonical = tamma_providers::tool_actions::canonical(request);
        if !self.step_scope.is_channel_unscoped(&canonical.tool_name) {
            let preclassified = gate_ctx.and_then(|ctx| ctx.preclassified.as_ref());
            let classified = match preclassified {
                Some(c) => std::borrow::Cow::Borrowed(c),
                None => std::borrow::Cow::Owned(bounded_policy.classify(
                    "",
                    "",
                    self.scope.as_deref(),
                    request,
                )),
            };
            let winning = tamma_decide::decision::DecisionModule::with_rules(bounded_policy.dial)
                .preview(&classified.request);
            if let Err(disallowed) = self.step_scope.permits_classified_call(
                &canonical.tool_name,
                &classified,
                &winning.action_id,
            ) {
                let category = tamma_providers::tool_allowlist::classify_by_tool(
                    request.tool_set,
                    &request.tool_name,
                    &request.input,
                );
                let violation = tamma_providers::tool_allowlist::AllowlistViolation {
                    tool_name: request.tool_name.clone(),
                    category,
                    allowed_tools: self.step_scope.allowed_tools.clone(),
                };
                let mut held_ctx = gate_ctx
                    .cloned()
                    .unwrap_or_else(tamma_providers::tool_allowlist::AllowlistGateContext::start);
                if held_ctx.preclassified.is_none() {
                    held_ctx.preclassified = Some(classified.into_owned());
                }
                let gate = tamma_providers::driver::ApprovalGate::new();
                let refusal = self.step_scope.refusal_message(&self.step, &disallowed);
                return decide_outside_allowlist_call(
                    &self.step,
                    self.role,
                    self.in_worktree,
                    self.policy.worktree_edits && self.step_scope.harness_write,
                    &self.step_scope,
                    &self.workflows,
                    self.workflow.as_ref(),
                    &bounded_policy,
                    self.scope.as_deref(),
                    &self.cancel,
                    &gate,
                    request,
                    &violation,
                    confinement,
                    &held_ctx,
                    Some(&refusal),
                );
            }
            return decide_tool_call_with_preclassified(
                &self.step,
                &self.workflows,
                self.workflow.as_ref(),
                &bounded_policy,
                self.scope.as_deref(),
                &self.cancel,
                request,
                confinement,
                Some(classified.as_ref()),
            );
        }
        decide_tool_call_with_preclassified(
            &self.step,
            &self.workflows,
            self.workflow.as_ref(),
            &bounded_policy,
            self.scope.as_deref(),
            &self.cancel,
            request,
            confinement,
            gate_ctx.and_then(|ctx| ctx.preclassified.as_ref()),
        )
    }
}

impl tamma_providers::driver::ApprovalHandler for BrainStepApprovals {
    fn allowlist_read_policy(
        &self,
        _request: &ApprovalRequest,
    ) -> Option<(tamma_providers::approvals::ReadPolicy, Option<PathBuf>)> {
        let (turn_policy, _, _) = self.live_policy_and_confinement();
        Some((turn_policy.into_owned(), self.scope.clone()))
    }

    fn decide(&self, request: &ApprovalRequest) -> ApprovalDecision {
        self.decide_in_allowlist(request, None)
    }

    fn decide_judged_with_gate_ctx(
        &self,
        request: &ApprovalRequest,
        gate_ctx: &tamma_providers::tool_allowlist::AllowlistGateContext,
    ) -> (ApprovalDecision, bool) {
        let decision = self.decide_in_allowlist(request, Some(gate_ctx));
        let may_change = decision.is_allow() && !tamma_providers::driver::reads_files_only(request);
        (decision, may_change)
    }

    fn decide_outside_allowlist(
        &self,
        request: &ApprovalRequest,
        violation: &tamma_providers::tool_allowlist::AllowlistViolation,
        gate: &tamma_providers::driver::ApprovalGate,
    ) -> (ApprovalDecision, bool) {
        let gate_ctx = tamma_providers::tool_allowlist::AllowlistGateContext::start();
        self.decide_outside_allowlist_with_gate_ctx(request, violation, gate, &gate_ctx)
    }

    fn decide_outside_allowlist_with_gate_ctx(
        &self,
        request: &ApprovalRequest,
        violation: &tamma_providers::tool_allowlist::AllowlistViolation,
        gate: &tamma_providers::driver::ApprovalGate,
        gate_ctx: &tamma_providers::tool_allowlist::AllowlistGateContext,
    ) -> (ApprovalDecision, bool) {
        let (turn_policy, confinement) = match self.live_context(request) {
            Ok(v) => v,
            Err(reason) => {
                // Written before it is answered, as every held denial is.
                if let Some(w) = self.workflows.upgrade() {
                    w.record_held_denial(
                        gate.decision_key(),
                        tamma_workflows::engine::HeldDenial::Refused,
                        reason,
                        u64::try_from(gate_ctx.started_at.elapsed().as_millis())
                            .unwrap_or(u64::MAX),
                        self.workflow.as_ref(),
                    );
                } else {
                    tracing::warn!(
                        tool = %violation.tool_name,
                        decision_key = gate.decision_key(),
                        "held tool call denied by the sandbox handshake with no decision row \
                         written: the workflow store is closed"
                    );
                }
                return (ApprovalDecision::deny(reason), false);
            }
        };
        let decision = decide_outside_allowlist_call(
            &self.step,
            self.role,
            self.in_worktree,
            self.policy.worktree_edits && self.step_scope.harness_write,
            &self.step_scope,
            &self.workflows,
            self.workflow.as_ref(),
            &turn_policy,
            self.scope.as_deref(),
            &self.cancel,
            gate,
            request,
            violation,
            confinement,
            gate_ctx,
            None,
        );
        let may_change = decision.is_allow() && !tamma_providers::driver::reads_files_only(request);
        (decision, may_change)
    }

    fn recover_committed_decision(
        &self,
        request: &ApprovalRequest,
        gate: &tamma_providers::driver::ApprovalGate,
        deadline: std::time::Instant,
    ) -> Option<(ApprovalDecision, bool)> {
        let w = self.workflows.upgrade()?;
        match w
            .lookup_held_tool_decision_until(gate.decision_key(), deadline)
            .ok()?
        {
            Some(tamma_workflows::engine::HeldToolDecision::Allow { .. }) => {
                let (turn_policy, _, _) = self.live_policy_and_confinement();
                let decision = match tamma_providers::shell_git_guard::check_request(
                    self.scope.as_deref(),
                    request,
                    &turn_policy.shell_env(),
                ) {
                    Ok(()) => ApprovalDecision::AllowOnce,
                    Err(blocked) => ApprovalDecision::deny(blocked.message()),
                };
                let may_change =
                    decision.is_allow() && !tamma_providers::driver::reads_files_only(request);
                Some((decision, may_change))
            }
            Some(tamma_workflows::engine::HeldToolDecision::Deny { reason, .. }) => {
                let (turn_policy, _, _) = self.live_policy_and_confinement();
                Some((
                    tamma_providers::shell_git_guard::steer(
                        ApprovalDecision::deny(reason),
                        request,
                        &turn_policy.shell_env(),
                    ),
                    false,
                ))
            }
            None => None,
        }
    }
}

/// The roles that never edit files or run commands other than reads (the role floor below).
const FLOOR_ROLES: &[Role] = &[Role::Planner, Role::Reviewer, Role::Orchestrator];
/// Matrix action ids (and their sub-ids) that change files: refused to [`FLOOR_ROLES`] however
/// the call is made, an edit tool or the shell.
const FLOOR_WRITE_PREFIXES: &[&str] = &["fs.write", "fs.delete", "deps."];
/// Shell actions [`FLOOR_ROLES`] may still run: reads only.
const FLOOR_READ_SHELL_IDS: &[&str] = &["fs.read", "git.read"];
/// Sub-ids of `fs.read` (`fs.read.toolchain`, ...), also reads.
const FLOOR_READ_SHELL_PREFIXES: &[&str] = &["fs.read."];

/// A fail-closed role floor: Planner, Reviewer and Orchestrator never edit files and run only
/// read commands, whatever their step allows. A step or flow can tighten this, never loosen it.
/// It is a floor, not the role policy: which role may use which kind of action belongs in the
/// role configuration and the matrix, and #945 (the matrix role column) replaces this copy.
/// Every id and prefix here is a shipped matrix action (`tests/role_floor.rs`).
fn role_denial_reason(
    role: Role,
    category: &tamma_providers::tool_allowlist::ToolCategory,
    action_id: &str,
) -> Option<String> {
    use tamma_providers::tool_allowlist::ToolCategory;
    if !FLOOR_ROLES.contains(&role) {
        return None;
    }
    let is_write = matches!(category, ToolCategory::Write)
        || FLOOR_WRITE_PREFIXES
            .iter()
            .any(|p| action_id.starts_with(p));
    if is_write {
        return Some(format!(
            "Role '{}' is not permitted to edit files ({}). Continue without editing.",
            role.as_str(),
            action_id,
        ));
    }
    let is_read = FLOOR_READ_SHELL_IDS.contains(&action_id)
        || FLOOR_READ_SHELL_PREFIXES
            .iter()
            .any(|p| action_id.starts_with(p));
    if matches!(category, ToolCategory::Shell) && !is_read {
        return Some(format!(
            "Role '{}' is not permitted to execute commands ({}). Continue without running it.",
            role.as_str(),
            action_id,
        ));
    }
    None
}

/// Single-pass bounds check over an already-classified [`DecisionRequest`] (avoids re-running
/// `in_scope` / `refused` / `floor_holds` / `classify_decision` multiple times on the 100 ms
/// approval path).
fn decision_is_bounded(decision: &tamma_decide::decision::DecisionRequest, dial: u8) -> bool {
    let entries_ok = decision.action.all_entries().all(|entry| {
        !(entry.refused
            || entry.force_human
            || entry.out_of_scope
            || entry.level.is_none()
            || entry.is_always_human()
            || is_secret(&entry.action_id))
    });
    // Also mirror `ReadPolicy::floor_holds` (`floor_asks`): any additional floor/outside entry
    // above the current dial holds the call outside bounds.
    let additional_ok = decision
        .action
        .additional
        .iter()
        .all(|entry| entry.level.is_some_and(|lvl| lvl <= dial));
    entries_ok && additional_ok
}

/// Whether `action_id` reaches a secret file: `fs.read.secrets`, the catalog's one secret-file
/// action, for a read and a write alike (a `Write` or `Edit` of `.env` is classed as it).
fn is_secret(action_id: &str) -> bool {
    action_id == tamma_providers::approvals::SECRET_FILE_READ_KEY
}

/// What a step's call that reaches a secret file is told, held or its own.
const SECRET_FILE_REFUSAL: &str =
    "Refused: this targets a secret file. Continue without reading or writing secrets.";

fn held_refusal_message(
    decision: &tamma_decide::decision::DecisionRequest,
    winning: &tamma_decide::decision::Decision,
    ask_reason: Option<tamma_providers::approvals::AskReason>,
    out_of_time: Option<tamma_decide::matrix::OutOfTime>,
) -> String {
    if decision.action.all_entries().any(|e| e.refused) {
        return format!(
            "Refused by local security bounds ({}). Continue without using it.",
            winning.action_id,
        );
    }
    if is_secret(&winning.action_id) || action_has_secret(&decision.action) {
        return SECRET_FILE_REFUSAL.to_owned();
    }
    // Nothing refuses the call: a check that ran out of time failed closed, so the rest may be
    // that, not the call. (The caller passes it only when [`time_is_why`] says so.)
    if let Some(check) = out_of_time {
        return out_of_time_refusal(check);
    }
    if let Some(reason) = ask_reason {
        return format!(
            "Refused ({}, {}): outside this step's bounds. Continue without using it.",
            winning.action_id,
            reason.code(),
        );
    }
    format!(
        "Refused ({}): outside this step's bounds. Continue without using it.",
        winning.action_id,
    )
}

/// Decides a tool call held outside a Brain step's `allowed_tools` allowlist by asking the
/// orchestrator's fast rules engine (<= 100 ms, no model call).
#[allow(clippy::too_many_arguments)]
fn decide_outside_allowlist_call(
    step: &str,
    role: Role,
    in_worktree: bool,
    step_allows_writes: bool,
    step_scope: &StepToolScope,
    workflows: &Weak<Workflows>,
    workflow: Option<&WorkflowRow>,
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    cancel: &tokio_util::sync::CancellationToken,
    gate: &tamma_providers::driver::ApprovalGate,
    request: &ApprovalRequest,
    violation: &tamma_providers::tool_allowlist::AllowlistViolation,
    confinement: CheckConfinement,
    gate_ctx: &tamma_providers::tool_allowlist::AllowlistGateContext,
    matrix_scope_refusal: Option<&str>,
) -> ApprovalDecision {
    use tamma_workflows::engine::{HeldDenial, HeldToolCall, HeldToolDecision};

    let Some(w) = workflows.upgrade() else {
        // The workflow store is closed (the daemon is stopping): there is nowhere to write, so
        // the call is denied (the safe outcome) and the missing row is logged.
        tracing::warn!(
            tool = %violation.tool_name,
            decision_key = gate.decision_key(),
            "held tool call denied with no decision row written: the workflow store is closed"
        );
        return ApprovalDecision::deny(violation.denial_message());
    };
    // Each denial here is written (a terminal row under the gate's decision key) before it is
    // answered, as the rules' own denials are.
    let elapsed_ms =
        || u64::try_from(gate_ctx.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    if policy.sleep_refused(request) {
        let reason = tamma_providers::turns::WORKFLOW_SLEEP_REFUSAL;
        w.record_held_denial(
            gate.decision_key(),
            HeldDenial::Refused,
            reason,
            elapsed_ms(),
            workflow,
        );
        return ApprovalDecision::deny(reason);
    }
    if cancel.is_cancelled() || gate.is_timed_out() {
        let reason = "the step was cancelled";
        w.record_held_denial(
            gate.decision_key(),
            HeldDenial::Expired,
            reason,
            elapsed_ms(),
            workflow,
        );
        return ApprovalDecision::deny(reason);
    }

    // The step's `allowed_tools` (`step_allows_writes`) is the hard boundary regardless of
    // worktree or role: a non-writing step (e.g. `verify`, `self-review`, `plan`, `review`)
    // NEVER gets `worktree_edits: true`. And even on a writing step, without a managed
    // worktree (`!in_worktree`), `scope` is the person's original checkout and a held write
    // must NEVER be classified as a worktree edit or auto-allowed there.
    // Never credit `sandbox_verified` unless confinement is actually `Sandboxed`.
    // Cap the matcher walk budget from the shared gate-entry deadline so end-to-end rules
    // decisions stay <= 100 ms.
    policy.checkout_memo.asking(&request.request_id);
    let eff_worktree_edits = step_allows_writes && in_worktree;
    let classify_policy = tamma_providers::approvals::ReadPolicy {
        worktree_edits: eff_worktree_edits,
        sandbox_verified: policy.sandbox_verified && confinement == CheckConfinement::Sandboxed,
        walk_cap: Some(gate_ctx.remaining_walk_cap()),
        walk_deadline: Some(gate_ctx.walk_deadline()),
        ..policy.clone()
    };
    // One classification of the call, the gate's own when it made one. One refused only because
    // a check ran out of time ([`should_retry`]) is made again with the matcher's full budget
    // when the run says to retry or hold (`tool_checks.on_time_out`): its verdict, if it
    // finishes, stands.
    let on_time_out = tamma_workflows::tool_checks::on_time_out(workflow);
    let classify_held = |p: &tamma_providers::approvals::ReadPolicy| {
        let first = gate_ctx
            .preclassified
            .clone()
            .unwrap_or_else(|| p.classify("", "", scope, request));
        if on_time_out != tamma_workflows::tool_checks::OnTimeOut::Refuse
            && should_retry(p, scope, request, &first)
        {
            with_full_walk_budget(p).classify("", "", scope, request)
        } else {
            first
        }
    };
    // A refusal only because a check still ran out of time with the full budget (`out_of_time`,
    // from [`time_is_why`]) is put to a person instead when the run says to hold it, within the
    // write floor ([`may_put_to_person`]).
    let hold_instead = |out_of_time: Option<tamma_decide::matrix::OutOfTime>| {
        out_of_time.is_some()
            && on_time_out == tamma_workflows::tool_checks::OnTimeOut::Hold
            && may_put_to_person(step_allows_writes, request)
    };
    let canonical = tamma_providers::tool_actions::canonical(request);
    let mut summary = None;
    let mut hard_refusal: Option<String> = None;
    // The check that ran out of time, when time is why this call is held or refused: on its
    // decision. Never on an allow, a role denial or a git guard's refusal.
    let mut call_out_of_time = None;
    let (action, level, title) = match canonical.tool_name.as_str() {
        // A call that reaches a secret file (by its name, its secret folder, or where its links
        // land) is refused before anything else is weighed (#1021): whatever the rules class it
        // as, it is never put to a person nor allowed.
        _ if tamma_providers::approvals::reads_secret_file_in(
            scope,
            request,
            &policy.shell_env(),
        ) =>
        {
            hard_refusal = Some(SECRET_FILE_REFUSAL.to_owned());
            (
                tamma_providers::approvals::SECRET_FILE_READ_KEY.to_owned(),
                Some(tamma_decide::decision::ALWAYS_HUMAN),
                "Allow this step's tool call?",
            )
        }
        "Bash" | "shell" if shell_without_command(request) => {
            hard_refusal = Some(NO_COMMAND_REFUSAL.to_owned());
            (
                "shell.run".to_owned(),
                Some(tamma_decide::decision::ALWAYS_HUMAN),
                "Run this project command?",
            )
        }
        "Bash" | "shell" => {
            let classified_all = classify_held(&classify_policy);
            let in_scope = classified_all.in_scope;
            let out_of_time = time_is_why(&classify_policy, scope, request, &classified_all);
            let winning = tamma_decide::decision::DecisionModule::with_rules(classify_policy.dial)
                .preview(&classified_all.request);
            if matrix_scope_refusal.is_none() && !step_scope.allowed_matrix_actions.is_empty() {
                if let Err(disallowed) = step_scope.permits_classified_call(
                    &canonical.tool_name,
                    &classified_all,
                    &winning.action_id,
                ) {
                    hard_refusal = Some(step_scope.refusal_message(step, &disallowed));
                }
            }
            let classified = classified_all.request;
            let ask_reason = classified_all.reason;
            if in_scope
                && decision_is_bounded(&classified, classify_policy.dial)
                && winning.action_id != TEST_RUN
            {
                let (act, lvl) = if !matches!(confinement, CheckConfinement::Sandboxed)
                    && winning.level < 101
                    && is_test_runner_command(&canonical)
                {
                    (TEST_RUN_UNSANDBOXED_MODIFIED.to_owned(), None)
                } else {
                    (winning.action_id, Some(winning.level))
                };
                summary = Some(shell_card_summary_from_value(
                    &canonical.input["command"],
                    &act,
                    &classify_policy.commands,
                ));
                (act, lvl, "Run this project command?")
            } else if in_scope && decision_is_bounded(&classified, classify_policy.dial) {
                // Fast-path role denial BEFORE expensive clean-checkout git verification:
                // if this role cannot execute commands at all (e.g. Planner on `test.run`),
                // skip `shell_gate_from_classified` completely.
                if role_denial_reason(role, &violation.category, &winning.action_id).is_some() {
                    (
                        winning.action_id,
                        Some(winning.level),
                        "Run this project command?",
                    )
                } else {
                    // `test.run`: consult `shell_gate` reusing the already-classified result and
                    // bounded by the shared gate-entry deadline so pinned-check / clean-worktree
                    // verification never escapes the 100 ms budget.
                    match shell_gate_from_classified(
                        &classify_policy,
                        scope,
                        request,
                        confinement,
                        &classified,
                        winning.clone(),
                        Some(gate_ctx.deadline),
                    ) {
                        Some((act, lvl)) => {
                            summary = Some(shell_card_summary_from_value(
                                &canonical.input["command"],
                                &act,
                                &classify_policy.commands,
                            ));
                            let gate_level = (act != TEST_RUN_UNSANDBOXED_MODIFIED).then_some(lvl);
                            (act, gate_level, "Run this project command?")
                        }
                        None => {
                            // The gate refuses a call in bounds for its own reasons: not time.
                            hard_refusal = Some(held_refusal_message(
                                &classified,
                                &winning,
                                ask_reason,
                                None,
                            ));
                            (
                                winning.action_id,
                                Some(winning.level),
                                "Run this project command?",
                            )
                        }
                    }
                }
            } else if hold_instead(out_of_time) {
                call_out_of_time = out_of_time;
                summary = Some(shell_card_summary_from_value(
                    &canonical.input["command"],
                    &winning.action_id,
                    &classify_policy.commands,
                ));
                (
                    winning.action_id,
                    Some(tamma_decide::decision::ALWAYS_HUMAN),
                    OUT_OF_TIME_HOLD_TITLE,
                )
            } else {
                call_out_of_time = out_of_time;
                hard_refusal = Some(held_refusal_message(
                    &classified,
                    &winning,
                    ask_reason,
                    out_of_time,
                ));
                (
                    winning.action_id,
                    Some(winning.level),
                    "Run this project command?",
                )
            }
        }
        tool => {
            let is_write_tool = matches!(tool, "Write" | "Edit" | "MultiEdit" | "apply_patch");
            let classified_all = classify_held(&classify_policy);
            let in_scope = classified_all.in_scope;
            let out_of_time = time_is_why(&classify_policy, scope, request, &classified_all);
            let winning = tamma_decide::decision::DecisionModule::with_rules(classify_policy.dial)
                .preview(&classified_all.request);
            if matrix_scope_refusal.is_none() && !step_scope.allowed_matrix_actions.is_empty() {
                if let Err(disallowed) = step_scope.permits_classified_call(
                    &canonical.tool_name,
                    &classified_all,
                    &winning.action_id,
                ) {
                    hard_refusal = Some(step_scope.refusal_message(step, &disallowed));
                }
            }
            let classified = classified_all.request;
            let ask_reason = classified_all.reason;
            if in_scope && decision_is_bounded(&classified, classify_policy.dial) {
                // Preserve the matrix's real action and strictest level across all targets
                // (e.g. `.github/workflows/ci.yml` -> `fs.write.ci` at 70, `src/lib.rs` inside
                // a managed worktree on a writing step -> `fs.write` at 25). Never collapse
                // edits down to a flat `tool:file_write` (25).
                let title = match tool {
                    "Write" | "Edit" | "MultiEdit" | "apply_patch" => {
                        "Apply this edit in the project worktree?"
                    }
                    "Read" | "Grep" | "Glob" => "Read this project file?",
                    t if t.starts_with("mcp__") => "Allow this MCP tool call?",
                    _ => "Allow this step's tool call?",
                };
                (winning.action_id, Some(winning.level), title)
            } else {
                let any_refused = classified.action.all_entries().any(|e| e.refused);
                let any_secret = action_has_secret(&classified.action);
                let any_floor = classified
                    .action
                    .additional
                    .iter()
                    .any(|e| e.refused || e.force_human);
                if step_allows_writes
                    && !in_worktree
                    && is_write_tool
                    && !any_refused
                    && !any_floor
                    && !any_secret
                {
                    // Writing step with no managed worktree: never classify an edit to the
                    // person's original checkout as a worktree edit; route it as
                    // `fs.write.outside` (ALWAYS_HUMAN = 101) so it escalates by level or
                    // denies when no inbox is attached.
                    (
                        "fs.write.outside".to_owned(),
                        Some(tamma_decide::decision::ALWAYS_HUMAN),
                        "Edit a file outside a managed worktree?",
                    )
                } else if hold_instead(out_of_time) {
                    call_out_of_time = out_of_time;
                    summary = file_tool_card(tool, &canonical.input);
                    (
                        held_action(request, winning.action_id),
                        Some(tamma_decide::decision::ALWAYS_HUMAN),
                        OUT_OF_TIME_HOLD_TITLE,
                    )
                } else {
                    hard_refusal = Some(if !step_allows_writes && is_write_tool {
                        format!(
                            "Step '{}' does not allow file edits ({}). Continue without modifying files.",
                            step, winning.action_id,
                        )
                    } else {
                        call_out_of_time = out_of_time;
                        held_refusal_message(&classified, &winning, ask_reason, out_of_time)
                    });
                    let (act, lvl) =
                        if !in_worktree && is_write_tool && !is_secret(&winning.action_id) {
                            (
                                "fs.write.outside".to_owned(),
                                winning.level.max(tamma_decide::decision::ALWAYS_HUMAN),
                            )
                        } else {
                            (winning.action_id, winning.level)
                        };
                    (act, Some(lvl), "Allow this step's tool call?")
                }
            }
        }
    };

    if let Some(reason) = matrix_scope_refusal {
        if hard_refusal.is_none() {
            hard_refusal = Some(reason.to_owned());
        }
    }

    // Enforce the step's allowed-tools boundary for writes and mutating/destructive actions
    // regardless of worktree or role: no exception unless the step itself permits writes
    // (`step_allows_writes == true`).
    let call_is_mutating_matrix_action = tamma_decide::matrix::shipped_matrix()
        .action_by_id(&action)
        .is_some_and(|a| {
            a.traits.flags.iter().any(|f| {
                matches!(
                    f,
                    tamma_decide::matrix::MatrixFlag::Mutating
                        | tamma_decide::matrix::MatrixFlag::Destructive
                )
            })
        });
    let call_is_write = matches!(
        violation.category,
        tamma_providers::tool_allowlist::ToolCategory::Write
    ) || matches!(
        canonical.tool_name.as_str(),
        "Write" | "Edit" | "MultiEdit" | "apply_patch"
    ) || action.starts_with("fs.write")
        || action.starts_with("fs.delete")
        || action.starts_with("config.")
        || action.starts_with("deps.");
    if !step_allows_writes
        && (call_is_write || call_is_mutating_matrix_action)
        && hard_refusal.is_none()
    {
        hard_refusal = Some(format!(
            "Step '{}' does not allow mutating action '{}'. Continue without modifying state.",
            step, action,
        ));
    }

    // A commit or push the git guard blocks is refused by the rules (and recorded as refused),
    // never allowed and then blocked after its allow was recorded.
    let guard_refusal = hard_refusal.is_none().then(|| {
        tamma_providers::shell_git_guard::check_request(scope, request, &policy.shell_env())
            .err()
            .map(|blocked| blocked.message())
    });
    let guard_refusal = guard_refusal.flatten();
    if guard_refusal.is_some() {
        hard_refusal.clone_from(&guard_refusal);
    }

    let role_denied = role_denial_reason(role, &violation.category, &action);
    let held = HeldToolCall {
        step,
        tool_call: &violation.tool_name,
        action_key: &action,
        level,
        hard_refusal: hard_refusal.as_deref(),
        role_denied: role_denied.as_deref(),
        title,
        card: summary.as_ref().map(|c| c.as_summary()),
        started_at: Some(gate_ctx.started_at),
        deadline: Some(gate_ctx.deadline),
        decision_key: Some(gate.decision_key()),
        out_of_time: call_out_of_time.map(tamma_decide::matrix::OutOfTime::name),
        outside_allowlist: true,
    };
    match w.authorize_held_tool_call_with_commit(
        workflow,
        &held,
        || cancel.is_cancelled() || gate.is_timed_out(),
        || gate.try_claim_worker(),
    ) {
        Ok(HeldToolDecision::Allow { .. }) => ApprovalDecision::AllowOnce,
        // The guard's own message is final, as it was when it blocked after an allow.
        Ok(HeldToolDecision::Deny { reason, .. }) if guard_refusal.is_some() => {
            ApprovalDecision::deny(reason)
        }
        Ok(HeldToolDecision::Deny { reason, .. }) => tamma_providers::shell_git_guard::steer(
            ApprovalDecision::deny(reason),
            request,
            &policy.shell_env(),
        ),
        Err(e) => {
            // The rules' answer could not be read or saved: the call is denied all the same, and
            // the denial is written like any other. When the store itself failed, that write
            // fails too and `record_held_denial` logs it.
            tracing::warn!(
                error = %e,
                tool = %violation.tool_name,
                decision_key = gate.decision_key(),
                "held tool call denied: its decision could not be read or saved"
            );
            w.record_held_denial(
                gate.decision_key(),
                HeldDenial::Refused,
                HELD_DECISION_FAILED,
                elapsed_ms(),
                workflow,
            );
            ApprovalDecision::deny(violation.denial_message())
        }
    }
}

/// The recorded reason of a held call denied because its decision could not be read or saved.
const HELD_DECISION_FAILED: &str =
    "Denied: Tamma could not read or save its decision on this call.";

/// One tool call of a Tamma AI step: refused outside its bounds, then put to the run's
/// governance gate. The tests' form of [`decide_tool_call_with_preclassified`].
#[cfg(test)]
fn decide_tool_call(
    workflows: &Weak<Workflows>,
    workflow: Option<&WorkflowRow>,
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    cancel: &tokio_util::sync::CancellationToken,
    request: &ApprovalRequest,
    confinement: CheckConfinement,
) -> ApprovalDecision {
    decide_tool_call_with_preclassified(
        "step",
        workflows,
        workflow,
        policy,
        scope,
        cancel,
        request,
        confinement,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn decide_tool_call_with_preclassified(
    step: &str,
    workflows: &Weak<Workflows>,
    workflow: Option<&WorkflowRow>,
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    cancel: &tokio_util::sync::CancellationToken,
    request: &ApprovalRequest,
    confinement: CheckConfinement,
    preclassified: Option<&tamma_providers::approvals::Classified>,
) -> ApprovalDecision {
    if policy.sleep_refused(request) {
        return ApprovalDecision::deny(tamma_providers::turns::WORKFLOW_SLEEP_REFUSAL);
    }
    use tamma_workflows::tool_checks::OnTimeOut;
    let started = std::time::Instant::now();
    let on_time_out = tamma_workflows::tool_checks::on_time_out(workflow);
    // The refusal names what the classification that refused found, never a second one's
    // ([`refusal`], one pass). A refusal because a check ran out of time (and nothing else
    // refuses the call) is recorded, with the check, before it is answered; the other refusals
    // of a step's own calls are not recorded yet (#1013).
    let refused = |classified: &tamma_providers::approvals::Classified, why: Refusal| {
        if let Some(check) = why.out_of_time {
            if let Some(w) = workflows.upgrade() {
                return record_out_of_time_refusal(
                    &w,
                    workflow,
                    step,
                    policy,
                    request,
                    classified,
                    check,
                    &why.reason,
                    started,
                );
            }
        }
        ApprovalDecision::deny(why.reason)
    };
    if cancel.is_cancelled() {
        return ApprovalDecision::deny("the step was cancelled");
    }
    // A call that reaches a secret file is refused as one before the rules weigh it, as a held
    // call is (#1021): where a link lands counts, which the rules' classing may not see.
    if tamma_providers::approvals::reads_secret_file_in(scope, request, &policy.shell_env()) {
        return ApprovalDecision::deny(SECRET_FILE_REFUSAL);
    }
    // One classification per call, under the policy its gate reads, shared by the gate and the
    // refusal. One refused only because a check ran out of time ([`should_retry`]) is made
    // again with the matcher's full budget when the run says to retry or hold
    // (`tool_checks.on_time_out`): its verdict, if it finishes, stands.
    let classify_with = |p: &tamma_providers::approvals::ReadPolicy| {
        let first = match preclassified {
            Some(c) => std::borrow::Cow::Borrowed(c),
            None => std::borrow::Cow::Owned(p.classify("", "", scope, request)),
        };
        if on_time_out != OnTimeOut::Refuse && should_retry(p, scope, request, &first) {
            std::borrow::Cow::Owned(with_full_walk_budget(p).classify("", "", scope, request))
        } else {
            first
        }
    };
    // A call refused because a check still ran out of time with the full budget (`why`) is put
    // to a person when the run says to hold it ([`may_put_to_person`]): what it is, at the
    // level that always asks.
    let held = |classified: &tamma_providers::approvals::Classified, why: &Refusal| {
        let check = why.out_of_time?;
        (on_time_out == OnTimeOut::Hold && may_put_to_person(policy.worktree_edits, request)).then(
            || {
                let named = tamma_decide::decision::DecisionModule::with_rules(policy.dial)
                    .preview(&classified.request)
                    .action_id;
                (held_action(request, named), check)
            },
        )
    };
    // A shell call whose command Tamma cannot read (any harness's shell tool) runs nothing it
    // can judge: refused.
    if shell_without_command(request) {
        return ApprovalDecision::deny(NO_COMMAND_REFUSAL);
    }
    // What the call is, whatever the harness names its tool: Claude Code's `Bash`, Codex's
    // `shell`, OpenCode's and Pi's `bash` and an ACP `execute` tool are all one shell shape.
    let canonical = tamma_providers::tool_actions::canonical(request);
    // The card of a shell call says the exact command and why it needs the person.
    let mut summary = None;
    let (action, level, title) = match canonical.tool_name.as_str() {
        // A command is decided at the level of what it is ([`shell_gate`]).
        "Bash" | "shell" => {
            let shell_policy = confined_policy(policy, confinement);
            let classified = classify_with(&shell_policy);
            match shell_gate_with_preclassified(
                &shell_policy,
                scope,
                request,
                confinement,
                Some(&*classified),
            ) {
                Some((action, level)) => {
                    summary = Some(shell_card_summary_from_value(
                        &canonical.input["command"],
                        &action,
                        &policy.commands,
                    ));
                    (action, Some(level), "Run this project command?")
                }
                None => {
                    let why = refusal(&shell_policy, scope, request, &classified);
                    return match held(&classified, &why) {
                        Some((action, check)) => {
                            let card = shell_card_summary_from_value(
                                &canonical.input["command"],
                                &action,
                                &policy.commands,
                            );
                            hold_for_person(
                                workflows,
                                workflow,
                                step,
                                policy,
                                scope,
                                cancel,
                                request,
                                &action,
                                check,
                                Some(&card),
                                started,
                                || refused(&classified, why),
                            )
                        }
                        None => refused(&classified, why),
                    };
                }
            }
        }
        tool => {
            let classified_all = classify_with(policy);
            match bounded_classification_with_preclassified(
                policy,
                scope,
                request,
                Some(&*classified_all),
            ) {
                None => {
                    let why = refusal(policy, scope, request, &classified_all);
                    return match held(&classified_all, &why) {
                        Some((action, check)) => hold_for_person(
                            workflows,
                            workflow,
                            step,
                            policy,
                            scope,
                            cancel,
                            request,
                            &action,
                            check,
                            file_tool_card(tool, &canonical.input).as_ref(),
                            started,
                            || refused(&classified_all, why),
                        ),
                        None => refused(&classified_all, why),
                    };
                }
                Some(classified) => match tool {
                    "Write" | "Edit" | "MultiEdit" => {
                        let winning =
                            tamma_decide::decision::DecisionModule::with_rules(policy.dial)
                                .preview(&classified);
                        if winning.action_id == "fs.write" {
                            (
                                "tool:file_write".to_owned(),
                                None,
                                "Apply this edit in the project worktree?",
                            )
                        } else {
                            (
                                winning.action_id,
                                Some(winning.level),
                                "Apply this edit in the project worktree?",
                            )
                        }
                    }
                    "Read" | "Grep" | "Glob" => {
                        ("tool:file_read".to_owned(), None, "Read this project file?")
                    }
                    // Anything else in bounds (Codex's `apply_patch`) is gated as what the rules
                    // say it is, at their level. A tool no harness defines never gets here:
                    // `bounded_classification` refuses it, whatever it carries.
                    _ => {
                        let winning =
                            tamma_decide::decision::DecisionModule::with_rules(policy.dial)
                                .preview(&classified);
                        (
                            winning.action_id,
                            Some(winning.level),
                            "Allow this step's tool call?",
                        )
                    }
                },
            }
        }
    };
    let authorized = |w: Arc<Workflows>| {
        let cancelled = || cancel.is_cancelled();
        if action == TEST_RUN_UNSANDBOXED_MODIFIED {
            return match summary.as_ref() {
                Some(card) => w.authorize_cloud_action_by_policy_described(
                    workflow,
                    &action,
                    title,
                    card.as_summary(),
                    cancelled,
                ),
                None => w.authorize_cloud_action(workflow, &action, title, cancelled),
            }
            .unwrap_or(false);
        }
        match (level, summary.as_ref()) {
            (Some(level), Some(card)) => w.authorize_cloud_action_described(
                workflow,
                &action,
                level,
                title,
                card.as_summary(),
                cancelled,
            ),
            (Some(level), None) => {
                w.authorize_cloud_action_at_level(workflow, &action, level, title, cancelled)
            }
            (None, _) => w.authorize_cloud_action(workflow, &action, title, cancelled),
        }
        .unwrap_or(false)
    };
    if workflows.upgrade().is_some_and(authorized) {
        // A shell commit or push runs only after Tamma's secret-file check. The rules put every
        // shell commit or push they can read at 101, which a step refuses before this point, so
        // the check is the floor for rules that don't (tested past the rules, with the
        // launch's `GIT_DIR`, in `an_inherited_git_dir_blocks_an_in_allowlist_commit_...`).
        match tamma_providers::shell_git_guard::check_request(scope, request, &policy.shell_env()) {
            Ok(()) => ApprovalDecision::AllowOnce,
            Err(blocked) => ApprovalDecision::deny(blocked.message()),
        }
    } else {
        tamma_providers::shell_git_guard::steer(
            ApprovalDecision::deny("Project policy requires approval."),
            request,
            &policy.shell_env(),
        )
    }
}

/// The bounds every tool call of a Tamma AI step keeps, as a local turn does: in scope (the
/// worktree, the run's evidence folder, original checkout and commits, the confirmed commands),
/// concrete action classification never hits an always-human / secret / refused / out-of-scope
/// rule (so direct `.env` reads fail closed as `fs.read.secrets` (101) before consulting the
/// generic `tool:file_read` gate), and nothing the environment floor refuses (Tamma's own data,
/// the labels, a server it must not reach) or puts before a person (paths Tamma can't resolve):
/// the step has no one to ask. Calls are decided through [`bounded_classification`]; this
/// form is the tests'.
#[cfg(test)]
fn within_bounds(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
) -> bool {
    bounded_classification(policy, scope, request).is_some()
}

/// The action and level a Tamma AI step's shell call is gated at; `None` outside the step's
/// bounds ([`bounded_classification`]). It is the rules' winning action for the whole command
/// line (its highest part) at the level they gave it, as a local turn decides it
/// (`ReadPolicy::baseline_of`). A confirmed check (`test.run`) keeps its lower level only while
/// every confirmed command it can be is a pinned project check whose script, hooks and files
/// are unchanged since the run's base commit: otherwise it may run code the agent wrote, and it
/// is gated as the same call unconfirmed (`shell.run.local`, 85 without a verified sandbox).
/// Only npm, pnpm and yarn `test`/`lint`/`build` scripts and `cargo test|build|check|clippy`
/// can be pinned (`ProjectChecks`); any other confirmed command (`make test`, `pytest`) is
/// gated unconfirmed.
///
/// The pin covers the command, not the code it runs: the tests and the files a script loads
/// are the agent's to edit. So `test.run` also needs that code to stay confined as the agent's
/// own shell is ([`CheckConfinement`], TAM-110): in the sandbox, it holds; on a host with no
/// sandbox, only while the worktree is still clean at the base commit (nothing the agent wrote
/// can run); where the sandbox failed for this run, never.
fn shell_gate(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    confinement: CheckConfinement,
) -> Option<(String, u8)> {
    shell_gate_with_preclassified(policy, scope, request, confinement, None)
}

fn shell_gate_with_preclassified(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    confinement: CheckConfinement,
    preclassified: Option<&tamma_providers::approvals::Classified>,
) -> Option<(String, u8)> {
    use tamma_decide::decision::DecisionModule;
    let policy = confined_policy(policy, confinement);
    let classified =
        bounded_classification_with_preclassified(&policy, scope, request, preclassified)?;
    let winning = DecisionModule::with_rules(policy.dial).preview(&classified);
    shell_gate_from_classified(
        &policy,
        scope,
        request,
        confinement,
        &classified,
        winning,
        None,
    )
}

/// `policy` as a shell call of this attempt is classified: never crediting a command with a
/// verified sandbox unless this attempt is actually confined.
fn confined_policy(
    policy: &tamma_providers::approvals::ReadPolicy,
    confinement: CheckConfinement,
) -> std::borrow::Cow<'_, tamma_providers::approvals::ReadPolicy> {
    if policy.sandbox_verified && confinement != CheckConfinement::Sandboxed {
        std::borrow::Cow::Owned(tamma_providers::approvals::ReadPolicy {
            sandbox_verified: false,
            ..policy.clone()
        })
    } else {
        std::borrow::Cow::Borrowed(policy)
    }
}

fn shell_gate_from_classified(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    confinement: CheckConfinement,
    _classified: &tamma_decide::decision::DecisionRequest,
    winning: tamma_decide::decision::Decision,
    deadline: Option<std::time::Instant>,
) -> Option<(String, u8)> {
    use tamma_decide::decision::DecisionModule;
    use tamma_providers::project_checks::Verdict;
    let unsandboxed = !matches!(confinement, CheckConfinement::Sandboxed);
    if winning.action_id != TEST_RUN {
        if unsandboxed && winning.level < 101 && is_test_runner_command(request) {
            return Some((TEST_RUN_UNSANDBOXED_MODIFIED.to_owned(), 101));
        }
        return Some((winning.action_id, winning.level));
    }
    // Leave >= 35 ms headroom for subprocess teardown, fallback classification, SQLite rules
    // evaluation, and audit commit when running under a shared 100 ms gate deadline.
    let check_deadline = deadline.map(|d| {
        d.checked_sub(std::time::Duration::from_millis(35))
            .unwrap_or(d)
    });
    // Unconfined, agent-written code must not be able to run: the worktree is exactly as at
    // the base commit (`HEAD` there, every tracked file's content as there whatever the
    // repository's stat-cache or submodule settings say, nothing untracked, no submodule) and
    // holds no gitignored entries at all. A fresh checkout has none, and no baseline of them
    // is kept for a run, so any ignored file (an installed `node_modules`, a file an agent
    // wrote where Git does not look) could hold code a check loads: fail closed and ask.
    // Files outside the worktree (`../x.js`, a parent folder's `node_modules`, `~/.npmrc`)
    // are NOT covered: on a host with no sandbox a check could still load them. Asked once
    // per call, cached per turn generation (invalidated on any write tool), and bounded by
    // `check_deadline` (failing closed if cold git verification exceeds the budget).
    let clean_at_base = std::cell::OnceCell::new();
    let confined_or_clean = |root: &Path, pin: &tamma_providers::project_checks::ProjectChecks| {
        match confinement {
            CheckConfinement::Sandboxed => true,
            CheckConfinement::SandboxFailed => false,
            CheckConfinement::Unsandboxed => *clean_at_base.get_or_init(|| {
                pin.base_oid.as_deref().is_some_and(|base| {
                    policy
                        .checkout_memo
                        .clean_by_content_turn(root, base, || {
                            tamma_providers::project_checks::capture_clean_ignored_baseline_by_content_until(
                                root,
                                base,
                                check_deadline,
                            )
                            .map(|ignored| ignored.is_empty())
                        })
                        .unwrap_or(false)
                })
            }),
        }
    };
    // The same call with only the confirmed commands that are unchanged pinned checks.
    let unchanged = |argv: &Vec<String>| {
        scope
            .zip(policy.project_checks.as_ref())
            .is_some_and(|(root, pin)| {
                let verdict = policy.checkout_memo.verify_pinned(root, argv, || {
                    let v = pin.verify_until(root, argv, check_deadline);
                    let timed_out = check_deadline.is_some_and(|d| std::time::Instant::now() >= d);
                    (v, !timed_out)
                });
                verdict == Some(Verdict::Unchanged) && confined_or_clean(root, pin)
            })
    };
    let pinned_cmds: Vec<Vec<String>> = policy
        .commands
        .iter()
        .filter(|a| unchanged(a))
        .cloned()
        .collect();
    // If every confirmed command is still unchanged and confined, the existing classification is
    // identical — avoid re-running the classifier and matcher walks.
    if pinned_cmds.len() == policy.commands.len() {
        return Some((winning.action_id, winning.level));
    }
    // If no pinned check could be verified within the checkout-check deadline, `winning` was
    // `test.run` (so every other shell part had level <= `test.run`). Unsandboxed tests whose
    // state cannot be verified fail closed to `test.run.unsandboxed_modified` (default 101);
    // sandboxed checks fail closed to `shell.run.local` (85).
    if pinned_cmds.is_empty() && check_deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return if unsandboxed {
            Some((TEST_RUN_UNSANDBOXED_MODIFIED.to_owned(), 101))
        } else {
            Some(("shell.run.local".to_owned(), 85))
        };
    }
    let fallback_walk_cap = check_deadline.map(|d| {
        d.saturating_duration_since(std::time::Instant::now())
            .max(std::time::Duration::from_millis(1))
    });
    let pinned_only = tamma_providers::approvals::ReadPolicy {
        commands: pinned_cmds,
        walk_cap: fallback_walk_cap.or(policy.walk_cap),
        ..policy.clone()
    };
    let strict = DecisionModule::with_rules(policy.dial)
        .preview(&pinned_only.classify_decision("", "", scope, request));
    if unsandboxed && strict.level < 101 {
        return Some((TEST_RUN_UNSANDBOXED_MODIFIED.to_owned(), 101));
    }
    Some((strict.action_id, strict.level))
}

/// The matrix action of a confirmed project check.
const TEST_RUN: &str = "test.run";
/// The matrix action of running project tests without a sandbox when tests or worktree may have
/// been modified (shipped default 101; configurable in Settings).
const TEST_RUN_UNSANDBOXED_MODIFIED: &str = "test.run.unsandboxed_modified";

/// Whether a shell approval request invokes a test runner command (so unsandboxed execution
/// cannot bypass `test.run.unsandboxed_modified` via `shell.run.local@85`).
fn is_test_runner_command(request: &ApprovalRequest) -> bool {
    let Some(cmd) = request
        .input
        .get("command")
        .and_then(|v| v.as_str())
        .or_else(|| request.input.get("cmd").and_then(|v| v.as_str()))
    else {
        return false;
    };
    let lower = cmd.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|'))
        .filter(|t| !t.is_empty())
        .collect();
    for (i, &tok) in tokens.iter().enumerate() {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if matches!(
            base,
            "pytest"
                | "py.test"
                | "vitest"
                | "jest"
                | "mocha"
                | "ava"
                | "rspec"
                | "phpunit"
                | "ctest"
                | "cargo-nextest"
        ) {
            return true;
        }
        let next = tokens.get(i + 1).copied().unwrap_or("");
        let next2 = tokens.get(i + 2).copied().unwrap_or("");
        if matches!(
            (base, next),
            ("cargo", "test" | "nextest")
                | ("npm" | "pnpm" | "yarn" | "bun", "test")
                | ("go", "test")
                | ("dotnet", "test")
                | ("mvn" | "mvnw" | "gradle" | "gradlew", "test")
                | ("make" | "gmake" | "just" | "mix" | "rake", "test")
        ) {
            return true;
        }
        if matches!(base, "npm" | "pnpm" | "yarn" | "bun")
            && next == "run"
            && (next2 == "test" || next2.starts_with("test:"))
        {
            return true;
        }
        if matches!(base, "python" | "python3")
            && next == "-m"
            && matches!(next2, "pytest" | "unittest")
        {
            return true;
        }
    }
    false
}

/// The most of a command a card shows, after whitespace runs are collapsed.
const MAX_CARD_COMMAND_CHARS: usize = 4_000;

/// The most of a command a gate event (`TASK.GATE.OPENED`) carries, after redaction and
/// whitespace collapsing.
const MAX_GATE_COMMAND_CHARS: usize = 500;

/// `text` with every character other than printable ASCII, line breaks and tabs written as a
/// visible escape (`\u{200B}`): an allowlist, so no invisible, look-alike or direction-changing
/// character reaches the card, and what it shows is what the shell gets.
fn escape_invisible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\n' || c == '\t' || (' '..='~').contains(&c) {
            out.push(c);
        } else {
            out.push_str(&format!("\\u{{{:04X}}}", u32::from(c)));
        }
    }
    out
}

/// A command with secret-shaped values, personal details and local paths hidden, as history
/// text hides them, but read from the command as the shell gets it: nothing is stripped first,
/// so a control character inside a secret cannot split it past the redactor.
fn redact_command(command: &str) -> String {
    let redacted = tamma_core::redact::redact(command);
    let personal = tamma_core::redact::redact_personal(&redacted);
    tamma_core::redact::redact_local_paths(&personal).into_owned()
}

/// `text` with each run of spaces and tabs as one space and each run of line breaks as one,
/// so padding never pushes part of a command out of the person's view. Only ASCII spaces,
/// tabs and line breaks are left to collapse ([`escape_invisible`] wrote every other).
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending: Option<char> = None;
    for c in text.trim_matches([' ', '\t', '\n']).chars() {
        match c {
            '\n' => pending = Some('\n'),
            ' ' | '\t' => pending = pending.or(Some(' ')),
            _ => {
                if let Some(gap) = pending.take() {
                    out.push(gap);
                }
                out.push(c);
            }
        }
    }
    out
}

/// The two texts of a Tamma AI step's command card. `local` is what the person at this
/// computer sees: secret-shaped values hidden, local paths shown, because the path can be what
/// the command really acts on (`rm -rf <path>`, `cat <path>/.env`). `shared` is the task's
/// summary, which can leave this computer (events, `task.inbox` for agents, the Orchestrator's
/// model and remote devices), so it also hides personal details and local paths.
#[derive(Debug, Clone)]
pub(crate) struct CardText {
    pub(crate) local: String,
    pub(crate) shared: String,
    pub(crate) command_local: String,
    pub(crate) command_local_truncated: usize,
    pub(crate) command_shared: String,
    pub(crate) command_shared_truncated: usize,
}

impl CardText {
    fn as_summary(&self) -> tamma_workflows::engine::CardSummary<'_> {
        tamma_workflows::engine::CardSummary {
            shared: &self.shared,
            local: &self.local,
            command_shared: (!self.command_shared.is_empty())
                .then_some(self.command_shared.as_str()),
            command_shared_truncated: self.command_shared_truncated,
            command_local: (!self.command_local.is_empty()).then_some(self.command_local.as_str()),
            command_local_truncated: self.command_local_truncated,
        }
    }
}

/// Single formatting result shared by a card's command field and its summary prose so both
/// always agree on the shown prefix, truncation count, and whether values were hidden.
struct FormattedCommand {
    /// Bounded display string for the dedicated command field (at most `max_chars`, ending with
    /// `…` when truncated).
    display: String,
    /// The exact kept prefix before any trailing ellipsis (at most `max_chars - 1` when
    /// truncated, or the whole plain command when not truncated).
    prefix: String,
    /// Exact number of trailing characters omitted from `plain` (`0` when not truncated).
    omitted: usize,
    /// Whether redaction altered the command text.
    hidden: bool,
}

/// Formats one redacted command line (invisible characters escaped, whitespace collapsed) so
/// `display` is at most `max_chars` Unicode scalar values, counting the language-neutral
/// trailing ellipsis (`…`) inside the budget.
fn format_command_display(
    command: &str,
    redactor: fn(&str) -> String,
    max_chars: usize,
) -> FormattedCommand {
    let scrubbed = redactor(command);
    let hidden = scrubbed != command;
    let plain = collapse_whitespace(&escape_invisible(&scrubbed));
    let total = plain.chars().count();
    if total <= max_chars {
        return FormattedCommand {
            display: plain.clone(),
            prefix: plain,
            omitted: 0,
            hidden,
        };
    }
    const ELLIPSIS: &str = "…";
    let keep = max_chars.saturating_sub(ELLIPSIS.chars().count());
    let prefix: String = plain.chars().take(keep).collect();
    let mut display = prefix.clone();
    display.push_str(ELLIPSIS);
    FormattedCommand {
        display,
        prefix,
        omitted: total - keep,
        hidden,
    }
}

/// Returns the index of the shell script argument when `argv` invokes a shell with an inline
/// script flag (`bash -c`, `sh -c`, `zsh -c`, `bash -lc`, `sh -eu -c`, `pwsh -c`,
/// `powershell -Command`, `cmd /c`, etc.), including when prefixed by `env`.
fn shell_script_arg_index(argv: &[&str]) -> Option<usize> {
    let mut i = 0;
    if argv
        .first()
        .and_then(|s| std::path::Path::new(s).file_name())
        .and_then(|n| n.to_str())
        == Some("env")
    {
        i += 1;
        while i < argv.len() && (argv[i].starts_with('-') || argv[i].contains('=')) {
            i += 1;
        }
    }
    let bin = argv
        .get(i)
        .and_then(|s| std::path::Path::new(s).file_name())
        .and_then(|n| n.to_str())?
        .to_ascii_lowercase();
    let bin = bin.strip_suffix(".exe").unwrap_or(&bin);
    let is_posix_shell = matches!(bin, "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "fish");
    let is_ps = matches!(bin, "pwsh" | "powershell");
    let is_cmd = bin == "cmd";
    if !(is_posix_shell || is_ps || is_cmd) {
        return None;
    }
    for (idx, flag) in argv.iter().enumerate().skip(i + 1) {
        if *flag == "--" {
            break;
        }
        let is_script_flag = if is_posix_shell {
            flag.starts_with('-')
                && !flag.starts_with("--")
                && flag.len() >= 2
                && flag[1..].bytes().all(|b| b.is_ascii_alphabetic())
                && flag[1..].contains('c')
        } else if is_ps {
            matches!(
                flag.to_ascii_lowercase().as_str(),
                "-c" | "-command" | "/c" | "/command"
            )
        } else {
            matches!(flag.to_ascii_lowercase().as_str(), "/c" | "/k")
        };
        if is_script_flag {
            return (idx + 1 < argv.len()).then_some(idx + 1);
        }
    }
    None
}

/// Redacts a single argv element BEFORE shell-joining: shell script elements (e.g. after
/// `bash -c`/`sh -c`/`zsh -c`) always go through the string `redactor`, while non-script
/// `KEY=VALUE` arguments with a sensitive key have their entire value scrubbed before
/// `shlex::try_join` wraps the token in quotes.
fn redact_argv_element(arg: &str, is_script: bool, redactor: fn(&str) -> String) -> String {
    if !is_script {
        if let Some((key, _val)) = arg.split_once('=') {
            if !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && tamma_core::redact::is_sensitive_key(key)
            {
                return format!("{key}=[REDACTED]");
            }
        }
    }
    redactor(arg)
}

/// Redacts every element of an argv slice before joining with `shlex::try_join`, returning the
/// joined string and whether any element changed under redaction.
fn redact_shell_argv(argv: &[&str], redactor: fn(&str) -> String) -> (String, bool) {
    let script_idx = shell_script_arg_index(argv);
    let mut hidden = false;
    let redacted_args: Vec<String> = argv
        .iter()
        .enumerate()
        .map(|(idx, arg)| {
            let out = redact_argv_element(arg, script_idx == Some(idx), redactor);
            if out != *arg {
                hidden = true;
            }
            out
        })
        .collect();
    let joined = shlex::try_join(redacted_args.iter().map(String::as_str))
        .unwrap_or_else(|_| redacted_args.join(" "));
    (joined, hidden)
}

/// Formats a confirmed check argv array by redacting each element before shell-joining.
fn format_confirmed_check(argv: &[String], redactor: fn(&str) -> String) -> Option<String> {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let (joined, _) = redact_shell_argv(&words, redactor);
    Some(collapse_whitespace(&escape_invisible(&joined)))
}

/// Formats a command given as a `serde_json::Value` (either a shell string or an argv array),
/// redacting argv elements BEFORE shell-joining so `shlex::try_join` never mangles quotes or
/// hides sensitive `KEY=VALUE` / `-c <script>` elements from the redactor.
fn format_command_value(
    command: &serde_json::Value,
    redactor: fn(&str) -> String,
    max_chars: usize,
) -> FormattedCommand {
    match command {
        serde_json::Value::String(text) => format_command_display(text, redactor, max_chars),
        serde_json::Value::Array(words) => {
            let words: Vec<&str> = words.iter().filter_map(|w| w.as_str()).collect();
            let (scrubbed, hidden) = redact_shell_argv(&words, redactor);
            let plain = collapse_whitespace(&escape_invisible(&scrubbed));
            let total = plain.chars().count();
            if total <= max_chars {
                return FormattedCommand {
                    display: plain.clone(),
                    prefix: plain,
                    omitted: 0,
                    hidden,
                };
            }
            const ELLIPSIS: &str = "…";
            let keep = max_chars.saturating_sub(ELLIPSIS.chars().count());
            let prefix: String = plain.chars().take(keep).collect();
            let mut display = prefix.clone();
            display.push_str(ELLIPSIS);
            FormattedCommand {
                display,
                prefix,
                omitted: total - keep,
                hidden,
            }
        }
        _ => format_command_display("", redactor, max_chars),
    }
}

/// Card text and command fields built directly from a tool call's `command` JSON value (string
/// or argv array).
fn shell_card_summary_from_value(
    command: &serde_json::Value,
    action: &str,
    confirmed: &[Vec<String>],
) -> CardText {
    let local_fmt = format_command_value(command, redact_secrets, MAX_CARD_COMMAND_CHARS);
    let shared_fmt = format_command_value(command, redact_command, MAX_GATE_COMMAND_CHARS);
    CardText {
        local: card_text(
            &local_fmt,
            action,
            confirmed,
            redact_secrets,
            "Values that look like secrets are hidden.",
        ),
        shared: card_text(
            &shared_fmt,
            action,
            confirmed,
            redact_command,
            "Values that look like secrets, personal details or local folders are hidden.",
        ),
        command_local: local_fmt.display,
        command_local_truncated: local_fmt.omitted,
        command_shared: shared_fmt.display,
        command_shared_truncated: shared_fmt.omitted,
    }
}

/// What a commit step's approval says when an agent already committed on the run's branch: how
/// much, and on this computer's card also which commits and files.
fn agent_commits_card(own: &tamma_workflows::engine::AgentCommits) -> CardText {
    let some = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    // Not "the agent's": a fast-forward to the base puts the base's own commits here too.
    let merges = match own.merges {
        0 => String::new(),
        1 => ", 1 of them a merge".to_owned(),
        n => format!(", {n} of them merges"),
    };
    let merged = match own.merged_files.len() {
        0 => String::new(),
        n => format!(
            " Merging brought in changes to {}.",
            some(n, "other file", "other files")
        ),
    };
    let shared = format!(
        "This run's branch already has {} that Tamma did not make{merges}, changing {}.{merged} \
         That counts as this step's commit, with anything not committed yet.",
        some(own.commits.len(), "commit", "commits"),
        some(own.files.len(), "file", "files"),
    );
    let list = |items: &[String]| {
        format_command_display(&items.join(", "), redact_secrets, MAX_CARD_COMMAND_CHARS).display
    };
    CardText {
        local: format!(
            "{shared}\nCommits: {}\nFiles: {}{}",
            list(&own.commits),
            list(&own.files),
            if own.merged_files.is_empty() {
                String::new()
            } else {
                format!("\nFiles from merging: {}", list(&own.merged_files))
            }
        ),
        shared,
        command_local: String::new(),
        command_local_truncated: 0,
        command_shared: String::new(),
        command_shared_truncated: 0,
    }
}

/// A command with only secret-shaped values hidden, read as the shell gets it.
fn redact_secrets(command: &str) -> String {
    tamma_core::redact::redact(command)
}

/// What the card of a Tamma AI step's command says when it asks the person: the command and
/// why it is theirs to allow (see [`CardText`] for what each copy hides). Invisible characters
/// show as escapes; it says when values were hidden, and a command too long to show whole says
/// so and how much is missing: the person is never shown part of a command as if it were all
/// of it. Both the dedicated command field and the summary prose derive from the same
/// [`FormattedCommand`] so their truncation counts never contradict each other.
fn shell_card_summary(command: &str, action: &str, confirmed: &[Vec<String>]) -> CardText {
    let local_fmt = format_command_display(command, redact_secrets, MAX_CARD_COMMAND_CHARS);
    let shared_fmt = format_command_display(command, redact_command, MAX_GATE_COMMAND_CHARS);
    CardText {
        local: card_text(
            &local_fmt,
            action,
            confirmed,
            redact_secrets,
            "Values that look like secrets are hidden.",
        ),
        shared: card_text(
            &shared_fmt,
            action,
            confirmed,
            redact_command,
            "Values that look like secrets, personal details or local folders are hidden.",
        ),
        command_local: local_fmt.display,
        command_local_truncated: local_fmt.omitted,
        command_shared: shared_fmt.display,
        command_shared_truncated: shared_fmt.omitted,
    }
}

fn card_text(
    fmt: &FormattedCommand,
    action: &str,
    confirmed: &[Vec<String>],
    redactor: fn(&str) -> String,
    hidden_note: &str,
) -> String {
    let mut notes = Vec::new();
    if fmt.omitted > 0 {
        notes.push(format!(
            "The command is too long to show whole: the last {} characters are not shown. \
             Do not allow it unless you know what the rest runs.",
            fmt.omitted
        ));
    }
    if fmt.hidden {
        notes.push(hidden_note.to_owned());
    }
    let checks: Vec<String> = confirmed
        .iter()
        .filter_map(|argv| format_confirmed_check(argv, redactor))
        .collect();
    notes.push(match action {
        TEST_RUN => "It is one of this project's confirmed checks, and your automation level \
                     asks before checks run."
            .to_owned(),
        "shell.run.local" if checks.is_empty() => "It runs code in this project's worktree, \
             and this project has no confirmed check it matches, so at your automation level \
             it needs your OK."
            .to_owned(),
        "shell.run.local" => format!(
            "It runs code in this project's worktree but is not one of its confirmed checks \
             ({}) as they were when this work started, so at your automation level it needs \
             your OK.",
            checks.join(", ")
        ),
        _ => "The rules rate what it does above your automation level, so it needs your OK."
            .to_owned(),
    });
    let cut = if fmt.omitted > 0 {
        " [… not shown]"
    } else {
        ""
    };
    format!(
        "Tamma AI wants to run this command in the project worktree:\n\n{}{cut}\n\n{}",
        fmt.prefix,
        notes.join("\n\n")
    )
}

/// Where the code a confirmed project check runs is confined (TAM-110): the pin vouches only
/// for the command, so this decides whether a pinned, unchanged check may stay `test.run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckConfinement {
    /// In the agent's own OS sandbox: Tamma's check run inside it
    /// ([`run_check_confined`]), or a turn whose commands its driver confined.
    Sandboxed,
    /// The host has no sandbox that confines agent code (none passed its self-test, a driver
    /// that does not wrap its shell, or Windows): `test.run` only while the worktree is clean
    /// at the base commit, by content, and holds no gitignored entries. Files outside the
    /// worktree are not covered.
    Unsandboxed,
    /// The host's sandbox could not confine this check: gated as the same command unconfirmed
    /// (`shell.run.local`), never `test.run`.
    SandboxFailed,
}

/// The refusal of a shell call whose command Tamma cannot read.
const NO_COMMAND_REFUSAL: &str = "Refused: no command found in the call, so Tamma cannot tell \
                                  what it would run. Report it instead.";

/// Why a Tamma AI step's call is refused before any gate, read once from the classification
/// that refused it: what the agent is told (so it may report the blocker rather than retry),
/// and the check that ran out of time when time is why ([`time_is_why`]). Its entries are
/// read, never a fresh classification's; the changed-check, rules and floor lookups make
/// their own checks (with their own time), each once.
struct Refusal {
    reason: String,
    out_of_time: Option<tamma_decide::matrix::OutOfTime>,
}

/// Why `request` is refused, from `classified`, in one order: a changed check, a secret, a rule,
/// the floor or a refused entry first; only when none of those refuses it, a check that ran out
/// of time; then what the classification says. Each of `policy.refused`, `floor_holds` and
/// `check_review` is asked once, so the reason and whether time is why never disagree.
fn refusal(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    classified: &tamma_providers::approvals::Classified,
) -> Refusal {
    let not_time = |reason: String| Refusal {
        reason,
        out_of_time: None,
    };
    // Attribution checks must not inherit an already-expired classification walk deadline:
    // otherwise a timed-out pinned check reads as "project files changed" (unreadable) and a
    // timed-out evidence read drops its floor_roots and reads as "Refused by Tamma's rules".
    let attribution_policy = if policy.walk_deadline.is_some() || policy.walk_cap.is_some() {
        std::borrow::Cow::Owned(tamma_providers::approvals::ReadPolicy {
            walk_cap: None,
            walk_deadline: None,
            ..policy.clone()
        })
    } else {
        std::borrow::Cow::Borrowed(policy)
    };
    if let Some(review) = attribution_policy.check_review(scope, request) {
        let mut changed: Vec<String> = review
            .changes
            .iter()
            .map(|c| match c.item.strip_prefix("scripts.") {
                Some(script) => format!("{script} script"),
                None => c.item.clone(),
            })
            .collect();
        changed.dedup();
        return not_time(format!(
            "Refused: the project's {} changed in this run, so the confirmed check no longer \
             runs what was confirmed. Report the change instead of running it.",
            changed.join(", ")
        ));
    }
    let entries: Vec<_> = classified.request.action.all_entries().collect();
    if action_has_secret(&classified.request.action) {
        // The catalog has one secret-file action for reads and writes alike: the call's tool
        // says which it is.
        let reaches = match tamma_providers::tool_actions::canonical(request)
            .tool_name
            .as_str()
        {
            "Write" | "Edit" | "MultiEdit" | "apply_patch" => "writes",
            "Bash" | "shell" => "reads or writes",
            _ => "reads",
        };
        return not_time(format!("Refused: this {reaches} a secret file."));
    }
    if tamma_providers::approvals::is_worktree_escape_refusal(request, &entries) {
        return not_time(tamma_providers::turns::WORKTREE_ESCAPE_REFUSAL.to_owned());
    }
    if attribution_policy.refused(scope, request)
        || attribution_policy.floor_holds(scope, request)
        || entries.iter().any(|e| e.refused)
    {
        return not_time(
            "Refused by Tamma's rules: Tamma's own data, a blocked site, or a path it cannot \
             check."
                .to_owned(),
        );
    }
    if let Some(check) = classified.out_of_time {
        // Nothing refuses the call: a check that ran out of time failed closed, so the rest of
        // what the classification says may be that, not the call.
        return Refusal {
            reason: out_of_time_refusal(check),
            out_of_time: Some(check),
        };
    }
    not_time(
        if entries.iter().any(|e| e.force_human || e.is_always_human()) {
            "Refused: only a person may allow this, and a workflow step cannot ask one. Report \
             it instead."
        } else if entries.iter().any(|e| e.level.is_none()) {
            "Refused: Tamma does not know this tool or command."
        } else {
            "Outside the approved project worktree or commands."
        }
        .to_owned(),
    )
}

/// The check that ran out of time, when it is why the call is refused: a check of
/// `classified` stopped at its time budget and nothing else refuses the call (no changed
/// check, no secret, no rule, floor or refused entry; [`refusal`]). Otherwise the real reason
/// stands and time is not mentioned.
fn time_is_why(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    classified: &tamma_providers::approvals::Classified,
) -> Option<tamma_decide::matrix::OutOfTime> {
    classified.out_of_time?;
    refusal(policy, scope, request, classified).out_of_time
}

/// Whether any entry or compound shell part in `action` reaches a secret file.
fn action_has_secret(action: &tamma_decide::decision::ActionRef) -> bool {
    action.all_entries().any(|e| is_secret(&e.action_id))
        || action.parts.iter().any(|p| is_secret(&p.action_id))
}

/// The refusal of a call one of whose checks stopped at its time budget (`check`) and that
/// nothing else refuses: it says time ran out, not that the call is out of bounds.
fn out_of_time_refusal(check: tamma_decide::matrix::OutOfTime) -> String {
    format!(
        "Refused: Tamma could not check this call in time (its {} ran out of time), so it was \
         not allowed. Try it again, or report it if it keeps happening.",
        check.name()
    )
}

/// Whether `first`, classified under `p`, is worth classifying again with the matcher's full
/// budget: it ran with less than that (a gate's cap or deadline), and it is refused only
/// because a check ran out of time ([`time_is_why`]). A rule, a secret or the floor refusing it
/// stands without a second look.
fn should_retry(
    p: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    first: &tamma_providers::approvals::Classified,
) -> bool {
    (p.walk_cap.is_some() || p.walk_deadline.is_some())
        && time_is_why(p, scope, request, first).is_some()
}

/// Whether a call refused only because a check ran out of time ([`time_is_why`]: nothing
/// else refuses it) may be put to a person when the run says to hold it. On a step that does
/// not allow writes, only a native file-read, search, or listing tool
/// ([`tamma_providers::driver::reads_files_only`]) may be held: a shell command whose late
/// link walk fails closed as `fs.read.outside` (90) can outrank a lower-level write or delete
/// in the same command (`rm a && ls -LR big`, `ls -LR big > out`, `find -L big -delete`), so
/// shell commands are always refused as out of time on read-only steps. The other floors (a
/// secret, a rule, the floor, a refused entry, a changed check) already make the refusal not
/// time's. Both paths ask this.
fn may_put_to_person(step_allows_writes: bool, request: &ApprovalRequest) -> bool {
    step_allows_writes || tamma_providers::driver::reads_files_only(request)
}

/// The action a call held because its check ran out of time is put to a person as: what the
/// rules name it. A check that stopped fails closed as
/// [`tamma_decide::matrix::UNKNOWN_ACTION`], which no person can be asked about; a file read,
/// search or listing by its tool alone is then the read it is, `fs.read`, as the rules name it
/// once its check finishes.
fn held_action(request: &ApprovalRequest, named: String) -> String {
    if named == tamma_decide::matrix::UNKNOWN_ACTION
        && tamma_providers::driver::reads_files_only(request)
    {
        "fs.read".to_owned()
    } else {
        named
    }
}

/// What a held file read, search or listing acts on, as its card shows it the way a command's
/// card shows the command: the path (`Read`), the pattern/glob and where it searches (`Grep`),
/// the pattern and/or where (`Glob`, including canonicalized directory listings). `None` for any
/// other tool, or one that names none.
fn file_tool_target(tool: &str, input: &serde_json::Value) -> Option<String> {
    let field = |key: &str| input[key].as_str().map(str::trim).filter(|v| !v.is_empty());
    let path = field("file_path").or_else(|| field("path"));
    let pattern = field("pattern");
    match tool {
        "Read" => path.map(str::to_owned),
        "Grep" => match (pattern, field("glob"), path) {
            (Some(p), _, dir) => Some(format!("\"{p}\" in {}", dir.unwrap_or("."))),
            (None, Some(g), Some(dir)) => Some(format!("{g} in {dir}")),
            (None, Some(g), None) => Some(g.to_owned()),
            (None, None, Some(dir)) => Some(dir.to_owned()),
            (None, None, None) => None,
        },
        "Glob" => match (pattern, path) {
            (Some(p), Some(dir)) => Some(format!("{p} in {dir}")),
            (Some(p), None) => Some(p.to_owned()),
            (None, Some(dir)) => Some(dir.to_owned()),
            (None, None) => None,
        },
        _ => None,
    }
}

/// The card of a held file read, search or listing ([`file_tool_target`]), hidden as a
/// command's card is ([`CardText`]).
fn file_tool_card(tool: &str, input: &serde_json::Value) -> Option<CardText> {
    let target = file_tool_target(tool, input)?;
    let local_fmt = format_command_display(&target, redact_secrets, MAX_CARD_COMMAND_CHARS);
    let shared_fmt = format_command_display(&target, redact_command, MAX_GATE_COMMAND_CHARS);
    Some(CardText {
        local: file_tool_card_text(
            tool,
            &local_fmt,
            "Values that look like secrets are hidden.",
        ),
        shared: file_tool_card_text(
            tool,
            &shared_fmt,
            "Values that look like secrets, personal details or local folders are hidden.",
        ),
        command_local: local_fmt.display,
        command_local_truncated: local_fmt.omitted,
        command_shared: shared_fmt.display,
        command_shared_truncated: shared_fmt.omitted,
    })
}

fn file_tool_card_text(tool: &str, fmt: &FormattedCommand, hidden_note: &str) -> String {
    let what = match tool {
        "Read" => "read this file",
        "Grep" => "search the project's files for this",
        _ => "list the files that match this",
    };
    let mut notes = Vec::new();
    if fmt.omitted > 0 {
        notes.push(format!(
            "It is too long to show whole: the last {} characters are not shown.",
            fmt.omitted
        ));
    }
    if fmt.hidden {
        notes.push(hidden_note.to_owned());
    }
    notes.push("Tamma could not check it in time, so it needs your OK.".to_owned());
    let cut = if fmt.omitted > 0 {
        " [… not shown]"
    } else {
        ""
    };
    format!(
        "Tamma AI wants to {what}:\n\n{}{cut}\n\n{}",
        fmt.prefix,
        notes.join("\n\n")
    )
}

/// The card title of a call held for a person because a check of it ran out of time.
const OUT_OF_TIME_HOLD_TITLE: &str = "Tamma could not check this call in time. Allow it?";

/// `policy` with the walk budget of a fresh classification: no gate cap or deadline, so the
/// matcher's own ceiling bounds it. A retry after a check ran out of time gets this once.
fn with_full_walk_budget(
    policy: &tamma_providers::approvals::ReadPolicy,
) -> tamma_providers::approvals::ReadPolicy {
    tamma_providers::approvals::ReadPolicy {
        walk_cap: None,
        walk_deadline: None,
        ..policy.clone()
    }
}

/// Refuses a step's call whose check ran out of time (`check`, and nothing else refuses it),
/// recording the refusal (`DECISION.MADE`, outcome refuse, `outOfTime`) before it is answered.
#[allow(clippy::too_many_arguments)]
fn record_out_of_time_refusal(
    w: &Workflows,
    workflow: Option<&WorkflowRow>,
    step: &str,
    policy: &tamma_providers::approvals::ReadPolicy,
    request: &ApprovalRequest,
    classified: &tamma_providers::approvals::Classified,
    check: tamma_decide::matrix::OutOfTime,
    reason: &str,
    started: std::time::Instant,
) -> ApprovalDecision {
    let winning = tamma_decide::decision::DecisionModule::with_rules(policy.dial)
        .preview(&classified.request);
    let tool = tamma_providers::tool_actions::canonical(request)
        .tool_name
        .clone();
    ApprovalDecision::deny(w.record_tool_call_refusal(
        workflow,
        &tamma_workflows::engine::ToolCallRefusal {
            step,
            tool_call: &tool,
            action_key: &winning.action_id,
            level: Some(winning.level),
            reason,
            started_at: Some(started),
            out_of_time: Some(check.name()),
            outside_allowlist: false,
        },
    ))
}

/// Puts a step's own call, refused only because a check ran out of time, to a person, as the
/// run said to (`hold`): through the held-call recorder, so the ask and the person's answer
/// each carry `outOfTime`, routed in the project's agent channel as a cloud action's ask is.
/// With no run store to ask in, it is refused (`refuse`).
#[allow(clippy::too_many_arguments)]
fn hold_for_person(
    workflows: &Weak<Workflows>,
    workflow: Option<&WorkflowRow>,
    step: &str,
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    cancel: &tokio_util::sync::CancellationToken,
    request: &ApprovalRequest,
    action: &str,
    check: tamma_decide::matrix::OutOfTime,
    card: Option<&CardText>,
    started: std::time::Instant,
    refuse: impl FnOnce() -> ApprovalDecision,
) -> ApprovalDecision {
    let Some(w) = workflows.upgrade() else {
        return refuse();
    };
    let tool = tamma_providers::tool_actions::canonical(request)
        .tool_name
        .clone();
    let held = tamma_workflows::engine::HeldToolCall {
        step,
        tool_call: &tool,
        action_key: action,
        level: Some(tamma_decide::decision::ALWAYS_HUMAN),
        hard_refusal: None,
        role_denied: None,
        title: OUT_OF_TIME_HOLD_TITLE,
        card: card.map(|c| c.as_summary()),
        started_at: Some(started),
        deadline: None,
        decision_key: None,
        out_of_time: Some(check.name()),
        outside_allowlist: false,
    };
    match w.authorize_held_tool_call(workflow, &held, || cancel.is_cancelled()) {
        // A shell commit or push runs only after Tamma's secret-file check.
        Ok(tamma_workflows::engine::HeldToolDecision::Allow { .. }) => {
            match tamma_providers::shell_git_guard::check_request(
                scope,
                request,
                &policy.shell_env(),
            ) {
                Ok(()) => ApprovalDecision::AllowOnce,
                Err(blocked) => ApprovalDecision::deny(blocked.message()),
            }
        }
        Ok(tamma_workflows::engine::HeldToolDecision::Deny { reason, .. }) => {
            tamma_providers::shell_git_guard::steer(
                ApprovalDecision::deny(reason),
                request,
                &policy.shell_env(),
            )
        }
        Err(_) => ApprovalDecision::deny("Project policy requires approval."),
    }
}

/// Whether `request` is a harness's shell tool whose command Tamma cannot read: the harness
/// sent no `command` (or its other command fields), only an argv, a script, an input or, for
/// Pi, the confirm dialog's `title` and `message`.
fn shell_without_command(request: &ApprovalRequest) -> bool {
    use tamma_providers::tool_actions::canonical;
    let is_shell = |name: &str| matches!(name, "Bash" | "shell");
    let call = canonical(request);
    if is_shell(&call.tool_name) {
        // A native shell tool (Claude Code's `Bash`, Codex's `shell`) as the harness sent it.
        let command = &call.input["command"];
        let readable = command.as_str().is_some_and(|c| !c.trim().is_empty())
            || command
                .as_array()
                .is_some_and(|argv| !argv.is_empty() && argv.iter().all(|w| w.is_string()));
        return !readable;
    }
    // Another harness's shell tool: the same tool with a command it can read is a shell shape.
    let with_command = ApprovalRequest {
        input: serde_json::json!({ "command": "true" }),
        ..request.clone()
    };
    is_shell(&canonical(&with_command).tool_name)
}

/// The rules' classification of a call [`within_bounds`] admits; `None` for any other call.
#[cfg(test)]
fn bounded_classification(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
) -> Option<tamma_decide::decision::DecisionRequest> {
    bounded_classification_with_preclassified(policy, scope, request, None)
}

/// Single-pass bounds check reusing `preclassified` when available.
///
/// `ReadPolicy::classify` computes `in_scope` (including `shell_stays_in_folder` for shell
/// calls), `out_of_scope`, `refused`, and `floor` entries in one pass, avoiding duplicate
/// recursive directory walks on large repositories.
fn bounded_classification_with_preclassified(
    policy: &tamma_providers::approvals::ReadPolicy,
    scope: Option<&std::path::Path>,
    request: &ApprovalRequest,
    preclassified: Option<&tamma_providers::approvals::Classified>,
) -> Option<tamma_decide::decision::DecisionRequest> {
    let classified = match preclassified {
        Some(c) => std::borrow::Cow::Borrowed(c),
        None => std::borrow::Cow::Owned(policy.classify("", "", scope, request)),
    };
    (classified.in_scope && decision_is_bounded(&classified.request, policy.dial))
        .then(|| classified.request.clone())
}

/// What a Tamma AI step may read besides its worktree: the run's evidence folder, the
/// project's original checkout (when running in a worktree), and the run's commits, with the
/// change's base and head.
fn read_access(
    evidence: Option<std::path::PathBuf>,
    original_checkout: Option<std::path::PathBuf>,
    mut revisions: Vec<String>,
    change: Option<&Value>,
) -> tamma_providers::approvals::ReadPolicy {
    if let Some(change) = change {
        for key in ["base_oid", "head"] {
            if let Some(rev) = change[key].as_str() {
                revisions.push(rev.to_owned());
            }
        }
    }
    let mut read_roots: Vec<std::path::PathBuf> = evidence.iter().cloned().collect();
    if let Some(orig) = original_checkout {
        if !read_roots.contains(&orig) {
            read_roots.push(orig);
        }
    }
    tamma_providers::approvals::ReadPolicy {
        evidence_dir: evidence,
        read_roots,
        revisions,
        ..Default::default()
    }
}

/// Adds `author` unless that exact account and models are already there: one account that
/// wrote with two models is two authors (each model is excluded from reviewing).
fn record_author(
    authors: &mut Vec<tamma_providers::model_kinds::TurnAuthor>,
    author: tamma_providers::model_kinds::TurnAuthor,
) {
    if !authors.iter().any(|a| a.same(&author)) {
        authors.push(author);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_account_that_wrote_with_two_models_is_two_authors() {
        use tamma_providers::model_kinds::{author_lists, TurnAuthor, TurnModels};
        let author = |id: &str, resolved: &str, reported: Option<&str>| TurnAuthor {
            provider_instance_id: id.into(),
            models: TurnModels::new(None, Some(resolved), reported),
        };
        let mut authors = Vec::new();
        super::record_author(&mut authors, author("claude-1", "sonnet", None));
        super::record_author(
            &mut authors,
            author("claude-1", "opus", Some("claude-opus-4-1")),
        );
        super::record_author(&mut authors, author("CLAUDE-1", "sonnet", None));
        let (ids, resolved, reported) = author_lists(&authors);
        assert_eq!(ids, ["claude-1", "claude-1"]);
        assert_eq!(resolved, ["sonnet", "opus"]);
        assert_eq!(reported, ["", "claude-opus-4-1"]);
    }
    use super::*;

    /// The Tamma AI path checks each tool call as a local turn does: the run's evidence
    /// folder and its commits are readable, nothing else of Tamma's is (refused, not only out
    /// of scope), and nothing there is writable.
    #[test]
    fn a_tamma_ai_step_reads_its_runs_evidence_and_commits_only() {
        use tamma_decide::env_floor;
        let tmp = tempfile::tempdir().unwrap();
        env_floor::set_state_root(&std::fs::canonicalize(tmp.path()).unwrap());
        // The floor's root for this process (another test may have pinned its own first).
        let state = std::fs::canonicalize(env_floor::state_root().unwrap()).unwrap();
        let wt = state.join("worktrees/brain-ev");
        let runs = state.join("workflows/runs");
        let evidence = runs.join("brain-ev-a/evidence");
        let other = runs.join("brain-ev-b/evidence");
        for dir in [&wt, &evidence, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("checks.txt"), "1 failed").unwrap();
        }
        let store = state.join("workflows/workflows.sqlite");
        if !store.exists() {
            std::fs::write(&store, "").unwrap();
        }
        let (b, h) = (
            "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
            "0f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6",
        );
        let g = "--no-ext-diff --no-textconv";
        let change = serde_json::json!({"base_oid": b, "head": h});
        let policy = super::read_access(Some(evidence.clone()), None, Vec::new(), Some(&change));
        let req = |tool: &str, input: Value| ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let path = |p: &std::path::Path| p.join("checks.txt").to_string_lossy().into_owned();
        // Quoted: on Windows `Bash` is Git Bash, where an unquoted `\` is an escape.
        let shell = |c: String| req("Bash", serde_json::json!({ "command": c }));
        let ok = |r: &ApprovalRequest| super::within_bounds(&policy, Some(&wt), r);
        for r in [
            req("Read", serde_json::json!({"file_path": path(&evidence)})),
            shell(format!("cat '{}'", path(&evidence))),
            shell(format!("git diff {g} {b} {h}")),
            shell(format!("git log {g} --oneline {b}..{h}")),
            // With no diff program configured the flags turn nothing off.
            shell(format!("git diff {b} {h}")),
            req(
                "Grep",
                serde_json::json!({"pattern": "failed", "path": evidence.to_string_lossy()}),
            ),
            req(
                "Glob",
                serde_json::json!({"pattern": "*.txt", "path": evidence.to_string_lossy()}),
            ),
            req("Grep", serde_json::json!({"pattern": "failed"})),
        ] {
            assert!(ok(&r), "{:?}", r.input);
        }
        let refused = [
            req("Read", serde_json::json!({"file_path": path(&other)})),
            req(
                "Read",
                serde_json::json!({"file_path": store.to_string_lossy()}),
            ),
            shell(format!("cat '{}'", path(&other))),
            shell(format!("cat '{}'", store.display())),
            shell("cat ../../workflows/workflows.sqlite".into()),
            req(
                "Grep",
                serde_json::json!({"pattern": "x", "path": state.to_string_lossy()}),
            ),
            req(
                "Write",
                serde_json::json!({"file_path": path(&evidence), "content": "0"}),
            ),
        ];
        for r in &refused {
            assert!(!ok(r), "{:?}", r.input);
            assert!(policy.refused(Some(&wt), r), "{:?}", r.input);
        }
        for r in [
            shell(format!("git show {g} {}", &h[..12])),
            shell(format!(
                "git diff {g} 1234567890abcdef1234567890abcdef12345678"
            )),
            req(
                "Glob",
                serde_json::json!({"pattern": "../**", "path": evidence.to_string_lossy()}),
            ),
        ] {
            assert!(!ok(&r), "{:?}", r.input);
        }
        // Where git would start a diff program, the diff must turn it off: here the step's
        // worktree is a repository with two real commits and `diff.external` set.
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@e",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&wt)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        let b2 = git(&["rev-parse", "HEAD"]);
        std::fs::write(wt.join("checks.txt"), "0 failed").unwrap();
        git(&["commit", "-qam", "head"]);
        let h2 = git(&["rev-parse", "HEAD"]);
        let real = serde_json::json!({"base_oid": b2, "head": h2});
        let runs_in_wt = |c: String| {
            // A new step's policy: each check reads git's config afresh.
            let policy = super::read_access(Some(evidence.clone()), None, Vec::new(), Some(&real));
            super::within_bounds(&policy, Some(&wt), &shell(c))
        };
        assert!(runs_in_wt(format!("git diff {b2} {h2}")));
        git(&["config", "diff.external", "false"]);
        assert!(!runs_in_wt(format!("git diff {b2} {h2}")));
        assert!(!runs_in_wt(format!("git diff --no-textconv {b2} {h2}")));
        assert!(!runs_in_wt(format!("git diff --no-ext-diff {b2} {h2}")));
        assert!(runs_in_wt(format!("git diff {g} {b2} {h2}")));
        // What the floor puts before a person is out too: a step has no one to ask. (Since
        // the fourth review of #320 the matcher's own decision for a walk over Tamma's data
        // also stands: #315's read check no longer lowers it, so either layer keeps it out.)
        let above = state.parent().unwrap();
        let search = shell("rg secret".into());
        assert!(!policy.refused(Some(above), &search));
        assert!(!super::within_bounds(&policy, Some(above), &search));
        // Without a run there is nothing to read beyond the worktree.
        let bare = super::read_access(None, None, Vec::new(), None);
        assert!(!super::within_bounds(
            &bare,
            Some(&wt),
            &req("Read", serde_json::json!({"file_path": path(&evidence)}))
        ));
    }

    /// Cloud AI (`brain_exec`) enforces concrete `fs.read.secrets` (101) classification in
    /// `within_bounds` before consulting the generic `tool:file_read` gate, blocking direct
    /// `.env` reads, `cat .env`, and `Grep`/`Glob` over secret-bearing dirs in both the worktree
    /// and the original checkout while still allowing ordinary non-secret reads there.
    #[test]
    fn tamma_ai_within_bounds_blocks_secret_reads_before_generic_file_read_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let wt = base.join("wt");
        let orig = base.join("orig");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(orig.join("src")).unwrap();
        std::fs::write(wt.join("src/a.rs"), "pub fn wt() {}\n").unwrap();
        std::fs::write(wt.join(".env"), "SECRET=wt-secret\n").unwrap();
        std::fs::write(orig.join("src/a.rs"), "pub fn orig() {}\n").unwrap();
        std::fs::write(orig.join(".env"), "SECRET=orig-secret\n").unwrap();

        let policy = super::read_access(None, Some(orig.clone()), Vec::new(), None);
        let req = |tool: &str, input: Value| ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let ok = |r: &ApprovalRequest| super::within_bounds(&policy, Some(&wt), r);

        // Ordinary reads in worktree and original checkout pass.
        assert!(ok(&req(
            "Read",
            serde_json::json!({"file_path": wt.join("src/a.rs").to_string_lossy()})
        )));
        assert!(ok(&req(
            "Read",
            serde_json::json!({"file_path": orig.join("src/a.rs").to_string_lossy()})
        )));
        assert!(ok(&req(
            "Grep",
            serde_json::json!({"pattern": "orig", "path": orig.join("src").to_string_lossy()})
        )));

        // Direct `.env` reads, shell reads, and searches reaching `.env` are blocked.
        for blocked in [
            req(
                "Read",
                serde_json::json!({"file_path": wt.join(".env").to_string_lossy()}),
            ),
            req("Read", serde_json::json!({"file_path": ".env"})),
            req(
                "Read",
                serde_json::json!({"file_path": orig.join(".env").to_string_lossy()}),
            ),
            req(
                "Bash",
                serde_json::json!({"command": format!("cat '{}'", orig.join(".env").display())}),
            ),
            req(
                "Grep",
                serde_json::json!({"pattern": "SECRET", "path": orig.to_string_lossy()}),
            ),
            req(
                "Glob",
                serde_json::json!({"pattern": "**/*", "path": orig.to_string_lossy()}),
            ),
            req(
                "Write",
                serde_json::json!({"file_path": orig.join("src/a.rs").to_string_lossy(), "content": "x"}),
            ),
        ] {
            assert!(
                !ok(&blocked),
                "within_bounds must block secret/outside request: {:?}",
                blocked.input
            );
        }
    }

    #[test]
    fn provider_turn_restrictions_fail_closed() {
        let read = vec!["read".to_owned()];
        assert_eq!(
            turn_restriction_gap(&read, Some(0)),
            Some("provider_turn.invalid_turn_budget")
        );
        assert_eq!(
            turn_restriction_gap(&[String::new()], Some(2)),
            Some("provider_turn.invalid_tool_allowlist")
        );
        assert_eq!(
            turn_restriction_gap(&["Bash(rm -rf /)".to_owned()], Some(2)),
            Some("provider_turn.invalid_tool_allowlist")
        );
        assert_eq!(
            turn_restriction_gap(&vec!["read".to_owned(); 65], Some(2)),
            Some("provider_turn.invalid_tool_allowlist")
        );
        // Well-formed restrictions pass on to the hub, including omitted `max_turns` (`None`).
        assert_eq!(turn_restriction_gap(&read, None), None);
        assert_eq!(turn_restriction_gap(&read, Some(4)), None);
        assert_eq!(turn_restriction_gap(&[], None), None);
        assert_eq!(turn_restriction_gap(&[], Some(1)), None);
    }

    /// Tabby v0.1.48 round 2: a reviewer step given a write tool may edit the worktree, so the
    /// hub must not treat it as a read-only review (which fails over even when its outcome is
    /// unknown). The policy the hub routes by says so, as the approvals do.
    #[test]
    fn a_reviewer_step_that_may_write_is_never_a_read_only_turn() {
        let scratch = Some(PathBuf::from("scratch"));
        for (tools, write) in [
            (vec!["read".to_owned()], false),
            (vec!["read".to_owned(), "run_tests".to_owned()], false),
            (vec!["read".to_owned(), "edit_file".to_owned()], true),
            (vec!["Write".to_owned()], true),
        ] {
            let p = TurnPermissions::for_call(Role::Reviewer, &tools).unwrap();
            let policy = p.turn_policy(scratch.clone());
            assert_eq!(policy.worktree_edits, write, "{tools:?}");
            assert_eq!(policy.scratch_dir, scratch, "{tools:?}");
        }
    }

    #[test]
    fn mutating_tools_require_local_actions_regardless_of_the_requested_role() {
        let p = TurnPermissions::for_call(Role::Planner, &["edit_file".into(), "run_tests".into()])
            .unwrap();
        let keys: Vec<_> = p.actions.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            keys,
            [
                "agent-action:plan-work",
                "agent-action:implement-task",
                "tool:file_write",
                "tool:test_run",
            ]
        );
        assert!(p.write && p.tests && !p.lint);
        for name in ["forge.pr.merge", "*", "Task", "not_a_real_tool"] {
            assert!(
                matches!(
                    TurnPermissions::for_call(Role::Implementer, &[name.into()]),
                    Err(tamma_workflows::brain_tools::ToolAllowlistError::UnknownTool { .. })
                ),
                "expected UnknownTool for {name}"
            );
        }
        assert!(matches!(
            TurnPermissions::for_call(Role::Implementer, &["secret_rotate".into()]),
            Err(tamma_workflows::brain_tools::ToolAllowlistError::NoToolYet { .. })
        ));
    }

    /// Tamma AI offers triage; nothing here names the issue it works on, so it is not offered.
    #[test]
    fn a_flow_this_version_cannot_run_is_not_offered() {
        let entry = |id: &str| json!({"id": id, "title": id, "tier": "full", "delivers_changes": true, "available": true});
        let catalog = serde_json::from_value(json!({
            "protocol_version": "v2",
            "workflows": [entry("desktop-triage"), entry("desktop-issue-cycle")]
        }))
        .unwrap();
        let entries = to_cloud_catalog_entries(catalog);
        assert!(!entries[0].available);
        assert!(entries[0]
            .unavailable_reason
            .as_deref()
            .is_some_and(|r| r.contains("not available")));
        assert!(entries[1].available && entries[1].unavailable_reason.is_none());
    }

    #[test]
    fn only_an_explicit_approval_can_authorize_delivery() {
        assert_eq!(reviewer_verdict(br#"{"verdict":"approve"}"#), Some(true));
        assert_eq!(
            reviewer_verdict(br#"{"verdict":"request_changes"}"#),
            Some(false)
        );
        assert_eq!(
            reviewer_verdict(br#"{"verdict":"approve","issues":[{"severity":"blocking"}]}"#),
            Some(false)
        );
        assert_eq!(reviewer_verdict(b"probably approved"), None);
        // Prose that quotes code with braces, then the decision.
        let prose = "`total` takes `{ rounded = false } = {}` now.\n\n";
        let approve = "```json\n{\n  \"verdict\": \"approve\",\n  \"issues\": []\n}\n```";
        let refuse = "{\"verdict\": \"reject\", \"issues\": []}";
        let read = |reply: String| reviewer_verdict(reply.as_bytes());
        assert_eq!(read(format!("{prose}{approve}")), Some(true));
        assert_eq!(read(format!("{prose}{refuse}\n")), Some(false));
        // An example without a decision before it changes nothing.
        assert_eq!(
            read(format!("{prose}{{\"rounded\": true}}\n\n{approve}")),
            Some(true)
        );
        // Two decisions, text after it, or one that is quoted inside a line: no clear decision.
        assert_eq!(read(format!("{prose}{refuse}\n\n{approve}")), None);
        assert_eq!(read(format!("{prose}{approve}\nif `{{a}}` holds")), None);
        assert_eq!(read(format!("{prose}It is not {refuse}")), None);
        assert_eq!(reviewer_verdict(br#"{"summary":"approve"}"#), None);
        assert_eq!(
            reviewer_verdict_details(
                br#"{"verdict":"approve","issues":[{"severity":"minor","description":"nit"}]}"#
            ),
            Some((true, vec![]))
        );
    }

    #[test]
    fn the_audited_review_shapes_are_read_and_the_old_ones_still_are() {
        let details = |json: &str| {
            reviewer_verdict_details(json.as_bytes()).map(|(approved, open)| (approved, open.len()))
        };
        // plan-review and the triage reviews: the Review shape.
        assert_eq!(
            details(
                r#"{"subject":{"kind":"document","documentId":"d","documentType":"plan"},"decision":"approve","summary":"Checked the tasks.","issues":[{"severity":"suggestion","category":"naming","description":"d","suggestedFix":"f"}]}"#
            ),
            Some((true, 0))
        );
        assert_eq!(
            details(
                r#"{"decision":"request-changes","summary":"s","issues":[{"severity":"major","category":"scope","description":"d","suggestedFix":"f"}]}"#
            ),
            Some((false, 1))
        );
        // The stop rule: a person has to decide. Not an approval, and not a missing verdict.
        assert_eq!(
            details(r#"{"decision":"needs-discussion","summary":"s","issues":[]}"#),
            Some((false, 0))
        );
        // A critical issue blocks even an approve.
        assert_eq!(
            details(r#"{"decision":"approve","summary":"s","issues":[{"severity":"critical"}]}"#),
            Some((false, 1))
        );
        // code-review: the decision sits in `summary`; `style` is polish.
        assert_eq!(
            details(
                r#"{"issues":[{"severity":"style"},{"severity":"minor"}],"summary":{"decision":"APPROVE","text":"t"}}"#
            ),
            Some((true, 0))
        );
        assert_eq!(
            details(r#"{"issues":[],"summary":{"decision":"REQUEST_CHANGES","text":"t"}}"#),
            Some((false, 0))
        );
        // The shape the review cells asked for before the audit.
        assert_eq!(
            details(
                r#"{"issues":[],"verdict":{"decision":"APPROVE","summary":"s","blockingIssues":[]}}"#
            ),
            Some((true, 0))
        );
        assert_eq!(
            details(r#"{"issues":[],"verdict":{"decision":"NEEDS_DISCUSSION"}}"#),
            Some((false, 0))
        );
        // Still fail-closed on an unknown decision.
        assert_eq!(details(r#"{"decision":"maybe","issues":[]}"#), None);
        assert_eq!(details(r#"{"decision":3,"issues":[]}"#), None);
    }

    #[test]
    fn a_review_approves_only_when_every_decision_it_states_approves() {
        let details = |json: &str| {
            reviewer_verdict_details(json.as_bytes()).map(|(approved, open)| (approved, open.len()))
        };
        // The step sends both the compiled brief and the appended contract, so a reply can
        // carry several decision slots. Disagreement or an unknown value is no decision.
        for conflicting in [
            r#"{"verdict":"approve","decision":"request-changes","issues":[]}"#,
            r#"{"verdict":"approve","summary":{"decision":"REQUEST_CHANGES"},"issues":[]}"#,
            r#"{"decision":"approve","summary":{"decision":"REQUEST_CHANGES"},"issues":[]}"#,
            r#"{"verdict":"approve","decision":"needs-discussion","issues":[]}"#,
            r#"{"verdict":"approve","decision":"maybe","issues":[]}"#,
            r#"{"decision":"approve","verdict":{"decision":"NEEDS_DISCUSSION"},"issues":[]}"#,
            r#"{"verdict":"approve","summary":{"decision":7},"issues":[]}"#,
        ] {
            assert_eq!(details(conflicting), None, "{conflicting}");
        }
        // Every stated decision agrees: read as stated.
        assert_eq!(
            details(
                r#"{"verdict":"approve","decision":"approve","summary":{"decision":"APPROVE","text":"t"},"issues":[]}"#
            ),
            Some((true, 0))
        );
        assert_eq!(
            details(r#"{"verdict":"request_changes","decision":"request-changes","issues":[]}"#),
            Some((false, 0))
        );
        // A plain-text summary is not a decision slot.
        assert_eq!(
            details(r#"{"verdict":"approve","summary":"Looks good.","issues":[]}"#),
            Some((true, 0))
        );
    }

    #[test]
    fn pre_audit_blocking_issues_block_and_count_as_open_comments() {
        let details = |json: &str| {
            reviewer_verdict_details(json.as_bytes()).map(|(approved, open)| (approved, open.len()))
        };
        assert_eq!(
            details(
                r#"{"issues":[],"verdict":{"decision":"APPROVE","blockingIssues":["Missing auth check"]}}"#
            ),
            Some((false, 1))
        );
        assert_eq!(
            details(
                r#"{"issues":[{"severity":"minor"}],"verdict":{"decision":"REQUEST_CHANGES","blockingIssues":["a","b"]}}"#
            ),
            Some((false, 3))
        );
        // An empty list blocks nothing.
        assert_eq!(
            details(r#"{"issues":[],"verdict":{"decision":"APPROVE","blockingIssues":[]}}"#),
            Some((true, 0))
        );
    }

    #[test]
    fn a_nit_on_an_approved_review_is_not_an_open_comment() {
        let details = |json: &str| {
            reviewer_verdict_details(json.as_bytes()).map(|(approved, open)| (approved, open.len()))
        };
        assert_eq!(
            details(r#"{"verdict":"approve","issues":[{"id":"ISSUE-1","severity":"nit"}]}"#),
            Some((true, 0))
        );
        // Every other issue next to it still counts, including an unlabelled one. `minor`
        // is polish too, as in a local run's completion check.
        assert_eq!(
            details(
                r#"{"verdict":"approve","issues":[{"severity":"nit"},{"severity":"minor"},{"severity":"major"},{"description":"no severity"}]}"#
            ),
            Some((true, 2))
        );
        // A nit on a review that did not approve still needs a response.
        assert_eq!(
            details(r#"{"verdict":"request_changes","issues":[{"severity":"nit"}]}"#),
            Some((false, 1))
        );
        assert_eq!(
            details(
                r#"{"verdict":"approve","issues":[{"severity":"nit"},{"severity":"blocking"}]}"#
            ),
            Some((false, 2))
        );
    }

    #[test]
    fn the_open_review_findings_keep_their_text_and_severity() {
        let (approved, open) = reviewer_verdict_details(
            br#"{"verdict":"approve","issues":[{"severity":"Minor","description":"Rename x."},{"severity":" MAJOR ","description":"Handle an empty grid."},{"title":"No severity given."}]}"#,
        )
        .unwrap();
        assert!(approved);
        assert_eq!(
            open,
            vec![
                json!({"text":"Handle an empty grid.","severity":"major"}),
                json!({"text":"No severity given.","severity":null}),
            ]
        );
        // A padded or capitalised `blocking` still blocks an approval.
        for severity in [" blocking", "Blocking ", " CRITICAL\n"] {
            let reply = json!({"verdict":"approve","issues":[{"severity":severity,"description":"Drops rows."}]});
            let (approved, open) = reviewer_verdict_details(reply.to_string().as_bytes()).unwrap();
            assert!(!approved, "{severity:?}");
            assert_eq!(open.len(), 1, "{severity:?}");
        }
        let (approved, open) = reviewer_verdict_details(
            br#"{"issues":[],"verdict":{"decision":"APPROVE","blockingIssues":["Missing auth check"]}}"#,
        )
        .unwrap();
        assert!(!approved);
        assert_eq!(
            open,
            vec![json!({"text":"Missing auth check","severity":"blocking"})]
        );
    }

    #[test]
    fn reviewer_verdict_accepts_fenced_and_framed_json_and_fails_closed_on_prose() {
        assert_eq!(
            reviewer_verdict(b"```json\n{\"verdict\":\"approve\"}\n```"),
            Some(true)
        );
        assert_eq!(
            reviewer_verdict(
                b"Here is my review:\n```json\n{\"verdict\": \"request_changes\", \"issues\": []}\n```\nPlease update."
            ),
            Some(false)
        );
        assert_eq!(
            reviewer_verdict(
                b"Looks good overall.\n{\"verdict\": \"approve\", \"issues\": [{\"severity\": \"blocking\"}]}\n"
            ),
            Some(false)
        );
        // Non-JSON prose, multiple objects, and invalid UTF-8 remain fail-closed.
        assert_eq!(reviewer_verdict(b"LGTM, approved!"), None);
        assert_eq!(
            reviewer_verdict(br#"{"verdict":"reject"} {"verdict":"approve"}"#),
            None
        );
        assert_eq!(reviewer_verdict(&[0xff, 0xfe]), None);
    }

    #[test]
    fn check_table_is_fixed_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_command(dir.path(), "tests").is_none(), "no manifest");
        assert!(check_command(dir.path(), "rm -rf /").is_none());
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        let (family, argv) = check_command(dir.path(), "lint").unwrap();
        assert_eq!(family, "lint");
        assert_eq!(argv[0], "cargo");
        let (family, _) = check_command(dir.path(), "tests").unwrap();
        assert_eq!(family, "tests");
        assert_eq!(sanitize_id("a b;c"), "abc");
    }

    #[test]
    fn sync_branch_without_worktree_reports_no_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let wf = Arc::new(
            tamma_workflows::Workflows::open(
                tamma_workflows::WorkflowsConfig::new(
                    dir.path().into(),
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                ),
                Arc::new(|_| Ok(())),
            )
            .unwrap(),
        );
        tamma_workflows::tutorial::testing::seed_finished(dir.path()).unwrap();
        wf.governance_dial_set(serde_json::json!({"value": 100}), "test")
            .unwrap();
        let exec = DaemonExecutor::new(
            None,
            None,
            Arc::downgrade(&wf),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let directive = tamma_brain_client::protocol::StepDirective {
            step_id: "sync-1".into(),
            step_seq: 1,
            stage_id: "sync".into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role: Role::Implementer,
            recommended_tier: tamma_brain_client::protocol::ModelTier::Balanced,
            compiled_brief: String::new(),
            acceptance_checks: vec![],
            exact_calls: vec![],
            max_retries: 1,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        };
        let ctx = StepContext {
            run_id: "run-1",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let outcome = exec.execute(
            &ctx,
            &ExactCall::GitAction {
                action_key: "sync".into(),
                base_ref: None,
                allow_detached: None,
            },
        );
        assert_eq!(outcome.status, CallStatus::Blocked);
        assert_eq!(outcome.changed, Some(false));
        assert_eq!(outcome.note.as_deref(), Some("git_action.no_workspace"));
        let repo = tempfile::tempdir().unwrap();
        let exec = DaemonExecutor::new(
            None,
            Some(repo.path().into()),
            Arc::downgrade(&wf),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        assert!(!exec.takes_child(tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID));
        let status = ExactCall::GitAction {
            action_key: "status".into(),
            base_ref: None,
            allow_detached: None,
        };
        assert_eq!(
            exec.execute(&ctx, &status).note.as_deref(),
            Some("git_action.failed")
        );
        tamma_git::Git::system()
            .unwrap()
            .cmd(repo.path())
            .args(["init", "-q"])
            .run()
            .unwrap();
        for key in ["status", "diff_stat"] {
            assert_eq!(
                exec.execute(
                    &ctx,
                    &ExactCall::GitAction {
                        action_key: key.into(),
                        base_ref: None,
                        allow_detached: None,
                    }
                )
                .status,
                CallStatus::Succeeded
            );
        }
    }

    fn lone_step(stage: &str) -> tamma_brain_client::protocol::StepDirective {
        tamma_brain_client::protocol::StepDirective {
            step_id: format!("{stage}-1"),
            step_seq: 1,
            stage_id: stage.into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role: Role::Implementer,
            recommended_tier: tamma_brain_client::protocol::ModelTier::Balanced,
            compiled_brief: String::new(),
            acceptance_checks: vec![],
            exact_calls: vec![],
            max_retries: 1,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        }
    }

    /// What failed before delivery shows only under the Brain's `done_checks_failed` question.
    /// A later question (a commit approval, a failed step) never shows it, and each delivery
    /// attempt drops it, so a later `done_checks_failed` question never shows an older note.
    #[test]
    fn the_done_checks_note_shows_only_under_its_question_and_until_the_next_delivery() {
        use tamma_brain_client::protocol::{AwaitHumanDirective, HumanWaitKind};
        let exec = DaemonExecutor::new(
            None,
            None,
            Weak::new(),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wait = |reason: &str| AwaitHumanDirective {
            wait_id: "w".into(),
            step_seq: 9,
            stage_id: "merge_local".into(),
            kind: HumanWaitKind::Escalation,
            reason_code: Some(reason.into()),
            question: "?".into(),
            options: vec![],
            action_key: None,
            assumed: None,
            assumption_reason: None,
            expires_at_ms: 0,
            questions: vec![],
            binds: None,
            question_fill: None,
            questions_from: None,
            reads_stages: Vec::new(),
            answer_stays_local: None,
        };
        let cancel = tokio_util::sync::CancellationToken::new();
        for key in ["push", "merge", "open_pull_request"] {
            let directive = lone_step(key);
            let ctx = StepContext {
                run_id: "run-1",
                depth: 0,
                directive: &directive,
                cancel: &cancel,
            };
            exec.delivery.lock().unwrap().done_checks = Some(Zeroizing::new("WHAT-FAILED".into()));
            assert_eq!(
                exec.wait_note(&wait("done_checks_failed")).as_deref(),
                Some("WHAT-FAILED")
            );
            for other in [
                "action_needs_approval",
                "stage_exhausted",
                "retries_exhausted",
            ] {
                assert_eq!(exec.wait_note(&wait(other)), None, "{other}");
            }
            let mut no_reason = wait("done_checks_failed");
            no_reason.reason_code = None;
            assert_eq!(exec.wait_note(&no_reason), None);
            exec.execute(
                &ctx,
                &ExactCall::GitAction {
                    action_key: key.into(),
                    base_ref: None,
                    allow_detached: None,
                },
            );
            assert_eq!(exec.wait_note(&wait("done_checks_failed")), None, "{key}");
        }
    }

    /// The verify gate drops the earlier check output (a failed delivery's note included) even
    /// when its checks do not run, so the next reviewer or repairer never reads it as this
    /// round's.
    #[test]
    fn a_verify_gate_that_does_not_run_leaves_no_stale_check_output() {
        let exec = DaemonExecutor::new(
            None,
            None,
            Weak::new(),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let directive = lone_step("verify");
        let ctx = StepContext {
            run_id: "run-1",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        exec.delivery.lock().unwrap().check_output = Zeroizing::new("OLD-NOTE".into());
        let outcome = exec.execute(
            &ctx,
            &ExactCall::VerifyGate {
                gate_id: "g1".into(),
                required_checks: vec!["tests".into()],
                checks: vec![],
            },
        );
        assert_eq!(outcome.status, CallStatus::Blocked);
        assert!(exec.delivery.lock().unwrap().check_output.is_empty());
    }

    /// Done checks that failed but left no repair note (their record was not stored for this
    /// commit: another write won the run's generation, or it was cleared) still fail the
    /// delivery as `git_action.premerge_failed`, leave the repair turn's check output and the
    /// person's note empty, and say so in the log.
    #[test]
    fn checks_failed_without_a_repair_note_warns() {
        use std::io::Write;
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let w = tamma_workflows::Workflows::open(
            tamma_workflows::WorkflowsConfig::new(
                dir.path().into(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            Arc::new(|_| Ok(())),
        )
        .unwrap();
        // A run with no stored pre-merge check.
        let row = WorkflowRow {
            workflow_id: "wf-none".into(),
            definition_id: "tamma-ai.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "issue-1".into(),
            project_id: "project-1".into(),
            correlation_id: "c-1".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: serde_json::json!({}),
            graph: Vec::new(),
            accepted: Default::default(),
            outputs: Default::default(),
            escalation: None,
            occurrence_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        let mut delivery = Delivery::default();
        let outcome = tracing::subscriber::with_default(subscriber, || {
            undelivered(
                &w,
                &row,
                &serde_json::json!({"head": "head-1"}),
                &mut delivery,
                Ok(tamma_workflows::engine::CloudDelivered::ChecksFailed(vec![
                    "ask_completed".into(),
                ])),
            )
        });
        assert_eq!(outcome.status, CallStatus::Failed);
        assert_eq!(outcome.note.as_deref(), Some("git_action.premerge_failed"));
        assert!(delivery.check_output.is_empty());
        assert!(
            delivery
                .done_checks
                .as_deref()
                .is_some_and(|s| s.contains("specific reason was not recorded")
                    && s.contains("Answering here only repeats the check.")),
            "{:?}",
            delivery.done_checks
        );
        let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains("the done checks failed before delivery but left no repair note"),
            "{logs}"
        );
    }

    /// A Lite `push` / `merge` stage delivers nothing before the change is verified and
    /// approved (`needs_approval`, and neither a gate nor an effect is reached). A push in a
    /// project whose remotes git cannot read fails; it is never taken as "no remote". A push
    /// in a project with no remote is `denied`, so the run takes its local-merge fallback.
    #[test]
    fn delivery_stages_refuse_unready_work_and_unreadable_remotes() {
        use tamma_brain_client::protocol::ActionOutcome;
        let dir = tempfile::tempdir().unwrap();
        let wf = Arc::new(
            tamma_workflows::Workflows::open(
                tamma_workflows::WorkflowsConfig::new(
                    dir.path().into(),
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                ),
                Arc::new(|_| Ok(())),
            )
            .unwrap(),
        );
        tamma_workflows::tutorial::testing::seed_finished(dir.path()).unwrap();
        wf.governance_dial_set(serde_json::json!({"value": 100}), "test")
            .unwrap();
        let git = |repo: &Path, args: &[&str]| {
            tamma_git::Git::system()
                .unwrap()
                .cmd(repo)
                .args(args)
                .run()
                .unwrap();
        };
        let with_remote = tempfile::tempdir().unwrap();
        git(with_remote.path(), &["init", "-q"]);
        git(
            with_remote.path(),
            &["remote", "add", "origin", "/nowhere/origin.git"],
        );
        let no_remote = tempfile::tempdir().unwrap();
        git(no_remote.path(), &["init", "-q"]);
        let not_a_repo = tempfile::tempdir().unwrap();
        let exec_for = |repo_path: Value| {
            let row = WorkflowRow {
                workflow_id: "wf-1".into(),
                definition_id: "tamma-ai.issue-to-pr".into(),
                definition_version: 1,
                issue_id: "issue-1".into(),
                project_id: "project-1".into(),
                correlation_id: "c-1".into(),
                status: "running".into(),
                stage_index: 0,
                generation: 1,
                dry_run: false,
                params: serde_json::json!({ "repo_path": repo_path }),
                graph: Vec::new(),
                accepted: Default::default(),
                outputs: Default::default(),
                escalation: None,
                occurrence_id: None,
                created_at: String::new(),
                updated_at: String::new(),
            };
            DaemonExecutor::new(
                None,
                None,
                Arc::downgrade(&wf),
                Some(row),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
        };
        let cancel = tokio_util::sync::CancellationToken::new();
        let directive = tamma_brain_client::protocol::StepDirective {
            step_id: "push-1".into(),
            step_seq: 1,
            stage_id: "push".into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role: Role::Implementer,
            recommended_tier: tamma_brain_client::protocol::ModelTier::Fast,
            compiled_brief: String::new(),
            acceptance_checks: vec![],
            exact_calls: vec![],
            max_retries: 1,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        };
        let ctx = StepContext {
            run_id: "run-1",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let call = |key: &str| ExactCall::GitAction {
            action_key: key.into(),
            base_ref: None,
            allow_detached: None,
        };
        let repo_json = |p: &Path| serde_json::json!(p.to_str().unwrap());

        // Not verified, not approved, or neither: nothing is delivered, and the person's
        // review gate is never asked (it would report `governance.denied`).
        for (verified, approved) in [(false, false), (true, false), (false, true)] {
            for key in ["push", "merge"] {
                let exec = exec_for(repo_json(with_remote.path()));
                {
                    let mut d = exec.delivery.lock().unwrap();
                    d.verified = verified;
                    d.approved = approved;
                }
                let out = exec.execute(&ctx, &call(key));
                assert_eq!(
                    out.status,
                    CallStatus::Blocked,
                    "{key} {verified} {approved}"
                );
                assert_eq!(
                    out.note.as_deref(),
                    Some("git_action.requires_approval"),
                    "{key} {verified} {approved}"
                );
                assert_eq!(
                    tamma_brain_client::derive_action_outcome(&out),
                    Some(ActionOutcome::NeedsApproval),
                    "{key} {verified} {approved}"
                );
            }
        }

        // Remotes git cannot read (not a repository, or no project folder): the push fails.
        for repo_path in [repo_json(not_a_repo.path()), Value::Null] {
            let out = exec_for(repo_path.clone()).execute(&ctx, &call("push"));
            assert_eq!(out.status, CallStatus::Failed, "{repo_path}");
            assert_eq!(
                out.note.as_deref(),
                Some("git_action.failed"),
                "{repo_path}"
            );
            assert_eq!(out.action_outcome, None, "{repo_path}");
        }

        // No remote: flows through the normal review/approval gate (not an early denial), so an
        // unverified/unapproved delivery asks for approval instead of claiming `no_remote`.
        let out = exec_for(repo_json(no_remote.path())).execute(&ctx, &call("push"));
        assert_eq!(out.status, CallStatus::Blocked);
        assert_eq!(out.note.as_deref(), Some("git_action.requires_approval"));
        assert_eq!(
            tamma_brain_client::derive_action_outcome(&out),
            Some(ActionOutcome::NeedsApproval)
        );

        // `undelivered` maps honest local-delivery outcomes and gate denials to exact receipts.
        let mut delivery = Delivery::default();
        let row = WorkflowRow {
            workflow_id: "wf-undeliv".into(),
            definition_id: "tamma-ai.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "ISSUE-1".into(),
            project_id: "p1".into(),
            correlation_id: "c1".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: serde_json::json!({}),
            graph: Vec::new(),
            accepted: Default::default(),
            outputs: Default::default(),
            escalation: None,
            occurrence_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let no_remote_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Ok(tamma_workflows::engine::CloudDelivered::DeliveredNoRemote),
        );
        assert_eq!(no_remote_out.status, CallStatus::Succeeded);
        assert_eq!(no_remote_out.action_outcome, Some(ActionOutcome::Done));
        assert_eq!(no_remote_out.note.as_deref(), Some("git_action.no_remote"));

        let local_merge_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Ok(tamma_workflows::engine::CloudDelivered::DeliveredLocalMerge),
        );
        assert_eq!(local_merge_out.status, CallStatus::Succeeded);
        assert_eq!(local_merge_out.action_outcome, Some(ActionOutcome::Done));
        assert_eq!(
            local_merge_out.note.as_deref(),
            Some("git_action.merged_locally_no_pr")
        );

        let local_ready_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Ok(tamma_workflows::engine::CloudDelivered::DeliveredLocalReady),
        );
        assert_eq!(local_ready_out.status, CallStatus::Succeeded);
        assert_eq!(local_ready_out.action_outcome, Some(ActionOutcome::Done));
        assert_eq!(
            local_ready_out.note.as_deref(),
            Some("git_action.local_branch_ready")
        );

        let blocked_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Ok(tamma_workflows::engine::CloudDelivered::MergeBlocked(
                "Not merged. Your work is on branch tamma/wf-1.".into(),
            )),
        );
        assert_eq!(blocked_out.status, CallStatus::Failed);
        assert_ne!(blocked_out.action_outcome, Some(ActionOutcome::Done));
        assert_eq!(blocked_out.note.as_deref(), Some("git_action.failed"));
        assert!(blocked_out
            .local_detail
            .as_deref()
            .is_some_and(|d| d.contains("tamma/wf-1")));

        let denied_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Ok(tamma_workflows::engine::CloudDelivered::Denied),
        );
        assert_eq!(denied_out.status, CallStatus::Blocked);
        assert_eq!(denied_out.action_outcome, Some(ActionOutcome::Denied));
        assert_eq!(denied_out.note.as_deref(), Some("governance.denied"));

        let repo_guard_err = tamma_workflows::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            "CONNECTOR.REPO.CONSENT_REQUIRED",
            "`git.push` (write) on `github.com/acme/app` requires explicit confirmation. Confirm `acme/app` for this project in Settings → Connectors. Your work is safe on its run branch.",
        );
        let guard_out = undelivered(
            &wf,
            &row,
            &serde_json::json!({}),
            &mut delivery,
            Err(repo_guard_err),
        );
        assert_eq!(guard_out.status, CallStatus::Failed);
        assert_eq!(guard_out.note.as_deref(), Some("git_action.failed"));
        let detail = guard_out
            .local_detail
            .as_deref()
            .expect("repo guard refusal must surface local_detail to the person");
        assert!(detail.contains("acme/app"));
        assert!(detail.contains("Settings → Connectors"));
        assert!(detail.contains("safe on its run branch"));
    }

    #[test]
    fn brain_env_facts_match_turn_permissions_and_hard_denials() {
        use tamma_workflows::governance::AutonomyPolicy;

        let policy_75 = AutonomyPolicy {
            global_dial: 75,
            ..AutonomyPolicy::default()
        };

        // Read-only Brain planner with an attached evidence folder: no write or shell tools,
        // while reading both the run folder and the run's evidence folder runs automatically.
        let planner_perms = TurnPermissions::for_call(
            Role::Planner,
            &["Read".into(), "Grep".into(), "Glob".into()],
        )
        .unwrap();
        let planner_note = brain_env_facts_note(&planner_perms, false, true, true, &policy_75);
        assert!(
            planner_note.contains("Environment (dial 75, read-only scoped turn):"),
            "{planner_note}"
        );
        let (planner_auto, planner_denied) = planner_note.split_once("- Denied:").unwrap();
        assert!(
            planner_auto.contains("reading files in the run folder and the run's evidence folder")
        );
        assert!(!planner_auto.contains("confirmed project checks"));
        assert!(!planner_note.contains("- Asks the person:"));
        assert!(planner_denied.contains("editing files in the run folder"));
        assert!(planner_denied.contains("shell commands and project checks"));
        assert!(planner_denied.contains("reads outside the run and evidence folders"));

        // Shell-enabled Brain implementer (editing turn) at dial 75 with confirmed commands
        // and evidence root: callback permits reads in run+evidence folders (`tool:file_read`
        // <= 75), writes in run folder (`tool:file_write` <= 75), and confirmed checks +
        // known in-scope run-folder commands (reads like `cat` and worktree writes like
        // `mkdir sub`) told at `tool:shell_execute` (level 85 > 75 -> asks), and confirmed
        // checks at `tool:test_run` (30 <= 75 -> runs), while hard-denying
        // inline scripts, out-of-scope/unclassified commands, and reads/writes outside.
        let impl_perms = TurnPermissions::for_call(
            Role::Implementer,
            &["Read".into(), "Edit".into(), "Bash".into()],
        )
        .unwrap();
        let impl_75 = brain_env_facts_note(&impl_perms, true, true, true, &policy_75);
        assert!(
            impl_75.contains("Environment (dial 75, scoped turn):"),
            "{impl_75}"
        );
        let (auto_75, rest_75) = impl_75.split_once("- Asks the person:").unwrap();
        let (asks_75, denied_75) = rest_75.split_once("- Denied:").unwrap();
        assert!(auto_75.contains("reading files in the run folder and the run's evidence folder"));
        assert!(auto_75.contains("editing files in the run folder"));
        assert!(auto_75.contains("confirmed project checks"));
        assert!(asks_75.contains("other known in-scope run-folder commands"));
        assert!(!asks_75.contains("confirmed project checks"));
        assert!(denied_75
            .contains("inline interpreter scripts and out-of-scope or unclassified commands"));
        assert!(!denied_75.contains("worktree-mutating commands"));
        assert!(denied_75.contains("reads outside the run and evidence folders"));
        assert!(denied_75.contains("writes outside the run folder"));

        // Read-only shell-enabled Brain turn (e.g. Tester with Read + Bash, no Edit):
        // confirmed checks (`tool:test_run`) and in-scope read commands (`tool:file_read`) run
        // at 75 with no one asked, while worktree-mutating commands like `mkdir sub` are
        // denied by `within_bounds`.
        let ro_shell_perms =
            TurnPermissions::for_call(Role::Tester, &["Read".into(), "Bash".into()]).unwrap();
        let ro_shell_75 = brain_env_facts_note(&ro_shell_perms, true, true, true, &policy_75);
        assert!(!ro_shell_75.contains("- Asks the person:"), "{ro_shell_75}");
        let (ro_shell_auto, ro_shell_denied) = ro_shell_75.split_once("- Denied:").unwrap();
        assert!(ro_shell_auto.contains("confirmed project checks"));
        assert!(ro_shell_auto.contains("in-scope read commands"));
        assert!(ro_shell_denied.contains("worktree-mutating commands"));

        // Verify the callback's `within_bounds` actually permits external evidence reads,
        // known in-scope read commands (`cat`) without confirmed argv, and `mkdir sub` on
        // editing turns (while denying `mkdir sub` on read-only turns, inline scripts, and
        // reads outside the run+evidence folders).
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let wt = root.join("worktrees/brain-env-facts");
        let evidence = root.join("workflows/runs/brain-env-facts/evidence");
        let other = root.join("workflows/runs/brain-env-other/evidence");
        for dir in [&wt, &evidence, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("checks.txt"), "ok\n").unwrap();
        }
        let access = super::read_access(Some(evidence.clone()), None, Vec::new(), None);
        let edit_shell_policy = tamma_providers::approvals::ReadPolicy {
            worktree_edits: true,
            commands: Vec::new(), // no confirmed argv at all
            ..access.clone()
        };
        let ro_shell_policy = tamma_providers::approvals::ReadPolicy {
            worktree_edits: false,
            commands: Vec::new(),
            ..access
        };
        let mk = |tool: &str, input: Value| ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        assert!(super::within_bounds(
            &edit_shell_policy,
            Some(&wt),
            &mk(
                "Read",
                serde_json::json!({"file_path": evidence.join("checks.txt")})
            ),
        ));
        assert!(super::within_bounds(
            &edit_shell_policy,
            Some(&wt),
            &mk(
                "Bash",
                serde_json::json!({"command": format!("cat '{}'", evidence.join("checks.txt").display())})
            ),
        ));
        // `mkdir sub` is admitted on editing turns, denied on read-only turns.
        assert!(super::within_bounds(
            &edit_shell_policy,
            Some(&wt),
            &mk("Bash", serde_json::json!({"command": "mkdir sub"})),
        ));
        assert!(!super::within_bounds(
            &ro_shell_policy,
            Some(&wt),
            &mk("Bash", serde_json::json!({"command": "mkdir sub"})),
        ));
        assert!(!super::within_bounds(
            &edit_shell_policy,
            Some(&wt),
            &mk(
                "Bash",
                serde_json::json!({"command": "node -e 'console.log(1)'"})
            ),
        ));
        assert!(!super::within_bounds(
            &edit_shell_policy,
            Some(&wt),
            &mk(
                "Read",
                serde_json::json!({"file_path": other.join("checks.txt")})
            ),
        ));

        // Even with no confirmed commands, a shell-enabled editing turn still reports known
        // in-scope run-folder commands under asks/auto rather than denied.
        let impl_no_confirmed = brain_env_facts_note(&impl_perms, false, true, true, &policy_75);
        let (_, rest_nc) = impl_no_confirmed.split_once("- Asks the person:").unwrap();
        let (asks_nc, denied_nc) = rest_nc.split_once("- Denied:").unwrap();
        assert!(asks_nc.contains("known in-scope run-folder commands"));
        assert!(!denied_nc.contains("known in-scope run-folder commands"));

        // At dial 90 (>= 85) without an evidence root, confirmed checks and known in-scope
        // run-folder commands run automatically, while inline scripts and out-of-scope /
        // unclassified commands remain hard-denied.
        let policy_90 = AutonomyPolicy {
            global_dial: 90,
            ..AutonomyPolicy::default()
        };
        let impl_90 = brain_env_facts_note(&impl_perms, true, false, true, &policy_90);
        let (auto_90, denied_90) = impl_90.split_once("- Denied:").unwrap();
        assert!(auto_90.contains("confirmed project checks"));
        assert!(auto_90.contains("other known in-scope run-folder commands"));
        assert!(!impl_90.contains("- Asks the person:"));
        assert!(denied_90
            .contains("inline interpreter scripts and out-of-scope or unclassified commands"));
        assert!(denied_90.contains("reads outside the run folder"));

        // Without a workflow to ask, `authorize_cloud_action` denies non-automated actions.
        let impl_no_wf = brain_env_facts_note(&impl_perms, true, false, false, &policy_75);
        assert!(!impl_no_wf.contains("- Asks the person:"), "{impl_no_wf}");
        let (auto_no_wf, denied_no_wf) = impl_no_wf.split_once("- Denied:").unwrap();
        assert!(auto_no_wf.contains("confirmed project checks"));
        assert!(denied_no_wf.contains("other known in-scope run-folder commands"));

        // Tool-neutral and compact across all variants.
        for note in [
            &planner_note,
            &impl_75,
            &ro_shell_75,
            &impl_no_confirmed,
            &impl_90,
            &impl_no_wf,
        ] {
            assert!(note.lines().count() <= 4, "{note}");
            for banned in ["use Edit", "use Bash", "Bash", "Grep", "Glob"] {
                assert!(!note.contains(banned), "banned `{banned}` in:\n{note}");
            }
        }
    }

    #[test]
    fn read_access_does_not_misidentify_checkout_ending_in_runs_evidence() {
        let spoofed_checkout = std::path::PathBuf::from("/home/dev/work/runs/wf-42/evidence");
        let access_no_ev = super::read_access(None, Some(spoofed_checkout.clone()), vec![], None);
        assert_eq!(access_no_ev.evidence_dir, None);
        assert_eq!(access_no_ev.read_roots, vec![spoofed_checkout.clone()]);
        assert!(tamma_workflows::evidence::note(&access_no_ev).is_none());

        let real_ev = std::path::PathBuf::from("/home/dev/.tamma/workflows/runs/wf-42/evidence");
        let access_with_ev = super::read_access(
            Some(real_ev.clone()),
            Some(spoofed_checkout.clone()),
            vec![],
            None,
        );
        assert_eq!(
            access_with_ev.evidence_dir.as_deref(),
            Some(real_ev.as_path())
        );
        let note = tamma_workflows::evidence::note(&access_with_ev).expect("evidence note");
        assert!(note.contains(&real_ev.display().to_string()));
        assert!(!note.contains(&spoofed_checkout.display().to_string()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn child_awaiting_human_posts_root_waiting_note_in_chat() {
        use std::sync::{Arc, Mutex, Weak};
        use std::time::Duration;
        use tamma_brain_client::mock::MockBrain;
        use tamma_brain_client::protocol::ExactCall;
        use tamma_brain_client::{
            BrainConfig, BrainService, CallOutcome, CallStatus, ConfigureParams, ExactCallExecutor,
            RegisterParams, RetryPolicy, RunIdParams, RunPendingParams, RunStartParams,
        };
        use tamma_workflows::service::CloudPlanner;
        use tamma_workflows::{Workflows, WorkflowsConfig};

        struct OkExec;
        impl ExactCallExecutor for OkExec {
            fn execute(
                &self,
                _ctx: &tamma_brain_client::StepContext<'_>,
                call: &ExactCall,
            ) -> CallOutcome {
                match call {
                    ExactCall::ProviderTurn { .. } => CallOutcome {
                        status: CallStatus::Succeeded,
                        ..Default::default()
                    },
                    ExactCall::VerifyGate { .. } => CallOutcome {
                        tests_passed: Some(true),
                        lint_passed: Some(true),
                        ..Default::default()
                    },
                    _ => CallOutcome::default(),
                }
            }
        }

        let fixture = "h.e30.s";
        let mock = MockBrain::start(fixture, "MARKER-CHILD-WAIT")
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = BrainConfig::new(dir.path().join("brain"));
        cfg.retry = RetryPolicy {
            attempts: 3,
            base: Duration::from_millis(5),
            max: Duration::from_millis(20),
        };
        cfg.event_poll = Duration::from_millis(20);
        let service = Arc::new(BrainService::open(cfg, Arc::new(OkExec)).unwrap());
        service
            .configure(ConfigureParams {
                tamma_ai_enabled: Some(true),
                brain_url: Some(mock.url()),
                engine: None,
            })
            .unwrap();
        service.accept_workflow_consent().unwrap();
        service
            .set_session(serde_json::from_value(json!({"seat_jwt": fixture})).unwrap())
            .await
            .unwrap();
        service
            .register_device(RegisterParams {
                label: Some("test-host".into()),
            })
            .await
            .unwrap();

        let events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let events_sink = events.clone();
        let wf_cfg = WorkflowsConfig::new(
            dir.path().join("wf"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Arc::new(
            Workflows::open(
                wf_cfg,
                Arc::new(move |ev| {
                    events_sink
                        .lock()
                        .unwrap()
                        .push(serde_json::to_value(ev).unwrap());
                    Ok(())
                }),
            )
            .unwrap(),
        );
        tamma_workflows::tutorial::testing::seed_finished(&dir.path().join("wf")).unwrap();
        wf.governance_dial_set(json!({"value": 100}), "local:test")
            .unwrap();

        let chat_planner = Arc::new(super::ChatPlanner {
            workflows: Weak::new(),
            service: service.clone(),
            hub: None,
            runtime: tokio::runtime::Handle::current(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            shutdown: tokio_util::sync::CancellationToken::new(),
        });

        struct ChildWaitFixturePlanner {
            inner: Arc<super::ChatPlanner>,
            started_root: Mutex<Option<String>>,
        }
        impl CloudPlanner for ChildWaitFixturePlanner {
            fn enabled(&self) -> tamma_workflows::Result<bool> {
                self.inner.enabled()
            }
            fn validate_request(&self, request: &str) -> tamma_workflows::Result<()> {
                self.inner.validate_request(request)
            }
            fn start(
                &self,
                _workflow: &tamma_workflows::engine::WorkflowRow,
                _playbook: &str,
            ) -> tamma_workflows::Result<String> {
                let params: RunStartParams = serde_json::from_value(json!({
                    "workflow_id": "await-human-child.v1",
                    "issue": {"title": "Child wait", "summary": "Test child wait card", "labels": [], "language": "rust"},
                    "wait": false,
                }))
                .unwrap();
                let run = self
                    .inner
                    .runtime
                    .block_on(self.inner.service.run_start(params))
                    .map_err(super::workflow_error)?;
                let id = run["run_id"].as_str().unwrap().to_owned();
                *self.started_root.lock().unwrap() = Some(id.clone());
                Ok(id)
            }
            fn status(&self, run_id: &str) -> tamma_workflows::Result<String> {
                self.inner.status(run_id)
            }
            fn cancel(&self, run_id: &str) -> tamma_workflows::Result<()> {
                self.inner.cancel(run_id)
            }
        }

        let planner = Arc::new(ChildWaitFixturePlanner {
            inner: chat_planner,
            started_root: Mutex::new(None),
        });
        wf.set_cloud_planner(planner.clone());

        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = tamma_git::Git::system().unwrap();
        git.cmd(&repo).args(["init", "-q"]).run().unwrap();
        git.cmd(&repo)
            .args(["config", "user.email", "test@example.com"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        git.cmd(&repo).args(["add", "README.md"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-q", "-m", "init"])
            .run()
            .unwrap();
        let wf_bg = wf.clone();
        let repo_bg = repo.clone();
        let drive = tokio::task::spawn_blocking(move || {
            let res = wf_bg.workflow_start(
                json!({
                    "definition_id": "tamma-ai.issue-to-pr",
                    "repo_path": repo_bg,
                    "project_id": "shop",
                    "brief": "Move booking with child wait.",
                    "test_command": ["true"],
                }),
                "local:test",
            );
            if let Err(e) = &res {
                panic!("workflow_start failed: {e:?}");
            }
            res
        });

        // Wait for the root's `tamma_ai.waiting` chat note to be posted while the root run itself
        // stays in `awaiting_children` and its child is `awaiting_human`.
        let (root_id, child_id, wait_id) = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let root = planner.started_root.lock().unwrap().clone();
                if let Some(root_id) = root {
                    let pending = service
                        .run_pending(RunPendingParams {
                            run_id: Some(root_id.clone()),
                        })
                        .unwrap();
                    let note = events
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|e| {
                            e["event_type"] == "ORC.MESSAGE.APPENDED"
                                && e["payload"]["kind"] == "tamma_ai.waiting"
                        })
                        .cloned();
                    if let (Some(w), Some(ev)) =
                        (pending["pending"].as_array().and_then(|a| a.first()), note)
                    {
                        assert_eq!(ev["payload"]["runId"], json!(root_id.as_str()));
                        assert_eq!(w["root_run_id"], json!(root_id.as_str()));
                        let status = service
                            .run_status(RunIdParams {
                                run_id: root_id.clone(),
                            })
                            .unwrap();
                        assert_eq!(status["status"], "awaiting_children");
                        assert_eq!(status["has_waiting_descendant"], true);
                        break (
                            root_id,
                            w["run_id"].as_str().unwrap().to_owned(),
                            w["wait_id"].as_str().unwrap().to_owned(),
                        );
                    }
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("root tamma_ai.waiting chat note must be posted when child awaits human");

        assert_ne!(child_id, root_id);
        service
            .run_respond(
                serde_json::from_value(json!({
                    "run_id": child_id,
                    "wait_id": wait_id,
                    "choice": "approve",
                    "answered_by": "user",
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(15), drive)
            .await
            .expect("workflow drive completes after child wait is answered");
    }

    #[test]
    fn tracker_action_checks_matrix_honors_single_use_grant_and_never_reports_done() {
        use tamma_brain_client::protocol::ActionOutcome;
        let dir = tempfile::tempdir().unwrap();
        let wf = Arc::new(
            tamma_workflows::Workflows::open(
                tamma_workflows::WorkflowsConfig::new(
                    dir.path().into(),
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                ),
                Arc::new(|_| Ok(())),
            )
            .unwrap(),
        );
        tamma_workflows::tutorial::testing::seed_finished(dir.path()).unwrap();
        // Dial 0 refuses non-zero actions when no workflow/card is attached.
        wf.governance_dial_set(serde_json::json!({"value": 0}), "test")
            .unwrap();
        let exec = DaemonExecutor::new(
            None,
            None,
            Arc::downgrade(&wf),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let directive = lone_step("bookkeep");
        let ctx = StepContext {
            run_id: "run-tracker-1",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };

        // 1. Unknown action key -> closed unknown_action, never done.
        let unknown = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "made_up.not_in_matrix".into(),
                params: None,
            },
        );
        assert_eq!(unknown.status, CallStatus::Blocked);
        assert_eq!(
            unknown.note.as_deref(),
            Some("tracker_action.unknown_action")
        );
        assert_eq!(unknown.action_outcome, None);

        // 2. Known matrix action refused at dial 0 -> denied, never needs_approval.
        let denied = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            },
        );
        assert_eq!(denied.status, CallStatus::Blocked);
        assert_eq!(denied.note.as_deref(), Some("tracker_action.denied"));
        assert_eq!(denied.action_outcome, Some(ActionOutcome::Denied));

        // 3. Single-use approval from the step's human wait (via alias or canonical id):
        //    - skipped when `params` is present (target/command changed -> must re-ask)
        //    - consumed ONCE when `params` is absent -> blocked with `tracker_action.unsupported`
        //    - second call on the same run is denied again.
        exec.on_action_approved("run-tracker-1", "effect:git.issue.labels.set");
        let with_params = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: Some(serde_json::json!({"label": "urgent"})),
            },
        );
        assert_eq!(with_params.status, CallStatus::Blocked);
        assert_eq!(with_params.note.as_deref(), Some("tracker_action.denied"));
        assert_eq!(with_params.action_outcome, Some(ActionOutcome::Denied));

        let once = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            },
        );
        assert_eq!(once.status, CallStatus::Blocked);
        assert_eq!(once.note.as_deref(), Some("tracker_action.unsupported"));
        assert_eq!(once.action_outcome, None);

        let twice = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            },
        );
        assert_eq!(twice.status, CallStatus::Blocked);
        assert_eq!(twice.note.as_deref(), Some("tracker_action.denied"));
        assert_eq!(twice.action_outcome, Some(ActionOutcome::Denied));

        // 4. Even at dial 100 (fully automated), a known tracker_action Desktop cannot yet
        //    perform comes back as blocked (`tracker_action.unsupported`), never succeeded.
        wf.governance_dial_set(serde_json::json!({"value": 100}), "test")
            .unwrap();
        let unsupported = exec.execute(
            &ctx,
            &ExactCall::TrackerAction {
                action: "tracker.issue.label".into(),
                params: None,
            },
        );
        assert_eq!(unsupported.status, CallStatus::Blocked);
        assert_eq!(
            unsupported.note.as_deref(),
            Some("tracker_action.unsupported")
        );
        assert_eq!(unsupported.action_outcome, None);

        // 5. Cell-only call variants return closed unsupported reasons.
        for (call, expected) in [
            (
                ExactCall::ProjectProbe {
                    probes: vec!["git_status".into()],
                },
                "project_probe.unsupported",
            ),
            (
                ExactCall::HygieneAction {
                    action: tamma_brain_client::protocol::HygieneActionKind::Scan,
                },
                "hygiene_action.unsupported",
            ),
            (
                ExactCall::DoneFacts {
                    checks: vec!["tests_passed".into()],
                },
                "done_facts.unsupported",
            ),
        ] {
            let o = exec.execute(&ctx, &call);
            assert_eq!(o.status, CallStatus::Blocked, "{expected}");
            assert_eq!(o.note.as_deref(), Some(expected));
        }

        // 6. Triage bookkeeping stages never hijack explicit `TrackerAction` calls:
        //    every bookkeeping stage routes `TrackerAction` through `tracker_action`, never
        //    executing triage bookkeeping or returning `Succeeded`.
        for stage in [
            "triage.mark",
            "labels.write",
            "triage.unmark",
            "split.create",
        ] {
            let d = lone_step(stage);
            let triage_ctx = StepContext {
                run_id: "run-tracker-triage",
                depth: 0,
                directive: &d,
                cancel: &cancel,
            };
            let known = exec.execute(
                &triage_ctx,
                &ExactCall::TrackerAction {
                    action: "tracker.issue.label".into(),
                    params: None,
                },
            );
            assert_eq!(known.status, CallStatus::Blocked, "{stage}");
            assert_eq!(
                known.note.as_deref(),
                Some("tracker_action.unsupported"),
                "{stage}"
            );
            let unknown = exec.execute(
                &triage_ctx,
                &ExactCall::TrackerAction {
                    action: "made_up.not_in_matrix".into(),
                    params: None,
                },
            );
            assert_eq!(unknown.status, CallStatus::Blocked, "{stage}");
            assert_eq!(
                unknown.note.as_deref(),
                Some("tracker_action.unknown_action"),
                "{stage}"
            );
        }
    }
    #[test]
    fn brain_call_keys_manifest_matches_checked_in_json_and_unknown_git_action_is_unsupported() {
        let checked_in: Value =
            serde_json::from_str(include_str!("../contracts/brain-call-keys.v1.json"))
                .expect("checked-in brain-call-keys.v1.json is valid JSON");
        assert_eq!(
            checked_in,
            brain_call_keys_manifest(),
            "crates/tammad/contracts/brain-call-keys.v1.json drifted from brain_exec dispatch"
        );

        let exec = DaemonExecutor::new(
            None,
            None,
            Weak::new(),
            None,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let d = lone_step("git_unknown");
        let ctx = StepContext {
            run_id: "run-git-unknown",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        let out = exec.execute(
            &ctx,
            &ExactCall::GitAction {
                action_key: "branch.delete.made_up".into(),
                base_ref: None,
                allow_detached: None,
            },
        );
        assert_eq!(out.status, CallStatus::Failed);
        assert_eq!(
            out.note.as_deref(),
            Some("git_action.unsupported"),
            "unknown git_action key must report git_action.unsupported, never requires_approval"
        );
    }

    #[test]
    fn private_run_scratch_error_messages_name_reason() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            describe_scratch_error(&Error::new(ErrorKind::StorageFull, "full")),
            "disk full"
        );
        assert_eq!(
            describe_scratch_error(&Error::new(ErrorKind::PermissionDenied, "denied")),
            "no permission"
        );
        assert_eq!(
            describe_scratch_error(&Error::new(ErrorKind::NotFound, "missing")),
            "folder missing"
        );
        #[cfg(unix)]
        assert_eq!(
            describe_scratch_error(&Error::from_raw_os_error(libc::ENOSPC)),
            "disk full"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn private_run_scratch_missing_or_unwritable_fails_step_keeps_reply_and_leaves_project_untouched(
    ) {
        use tamma_brain_client::mock::CatalogStage;
        use tamma_brain_client::protocol::{ModelTier, StepDirective};

        let w = triage_run::world().await;
        let flow = "private-scratch-flow";
        let stage = StepDirective {
            step_id: "step-research".into(),
            step_seq: 0,
            stage_id: "research".into(),
            pack_version: "test@1.0.0".into(),
            workflow_version: "1".into(),
            role: Role::Planner,
            recommended_tier: ModelTier::Balanced,
            compiled_brief: "Read the repo".into(),
            acceptance_checks: Vec::new(),
            exact_calls: vec![ExactCall::ProviderTurn {
                role: Role::Planner,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(2),
                skill: None,
                timeout_ms: None,
            }],
            max_retries: 0,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: "wm-scratch".into(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        };
        w.mock
            .set_catalog_flow(flow, vec![CatalogStage::Step(Box::new(stage))]);

        let inline_reply = json!({
            "status": "done",
            "summary": "Read-only research brief",
            "files": [
                { "path": "brief.md", "content": "MUST NEVER LAND IN PROJECT FOLDER" }
            ]
        })
        .to_string();
        let expected_reply = inline_reply.clone();
        w.account
            .next_turn_from(move |_| triage_run::reply(inline_reply));

        // Block `<workflows_dir>/runs` with a regular file so creating the per-run private
        // folder genuinely fails with an OS error on every platform (macOS, Linux, Windows).
        let workflows_dir = w.workflows_db.parent().expect("workflows dir");
        let runs_path = workflows_dir.join("runs");
        if runs_path.exists() {
            let _ = std::fs::remove_dir_all(&runs_path);
        }
        std::fs::write(&runs_path, b"blocker").expect("block runs dir");

        let params: tamma_brain_client::RunStartParams = serde_json::from_value(json!({
            "workflow_id": flow,
            "issue": { "title": "Private scratch test" },
            "wait": true,
        }))
        .unwrap();
        let exec = w.executor("acme/ledger#21");
        let out = w
            .svc
            .run_from_chat(params, exec)
            .await
            .expect("run completes");
        assert_ne!(
            out["status"], "completed",
            "step must fail when private scratch folder cannot be created: {out}"
        );
        assert_eq!(
            w.account.counters().turns,
            1,
            "AI turn must have actually executed"
        );
        assert!(
            !w.checkout.join("steps").exists(),
            "project folder must never receive materialized step files"
        );
        assert!(
            !w.worktree.join("steps").exists(),
            "worktree must never receive materialized step files via cwd fallback"
        );
        let receipts = w.mock.receipts();
        assert_eq!(receipts.len(), 1, "{receipts:?}");
        assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
        assert_eq!(receipts[0]["notes"], "step.failed", "{receipts:?}");
        // The AI's raw reply was preserved in the run's local outputs (`cloud.steps` receipt).
        let conn = rusqlite::Connection::open(&w.workflows_db).expect("open workflows db");
        let kept_json: String = conn
            .query_row(
                "SELECT response FROM receipts WHERE scope LIKE '%cloud.steps' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("AI reply must be preserved in receipts(cloud.steps)");
        assert!(
            kept_json.contains("Read-only research brief")
                && kept_json.contains("MUST NEVER LAND IN PROJECT FOLDER"),
            "preserved reply missing expected content: {kept_json}"
        );
        let _ = expected_reply;
    }

    mod check_results;
    mod commit_step;
    mod engine9_fill_open_wait;
    mod file_issue_run;
    mod full_cycle_tools;
    mod held_inherited_env;
    mod held_secret_write;
    mod listed_reads;
    mod matrix_tool_resolution;
    mod out_of_time;
    mod plan_approval_binding;
    mod probe816;
    mod reads_stages;
    mod refused_test_edit;
    mod review_progress;
    mod role_floor;
    mod seats;
    mod sec816_gap;
    mod shell_approvals;
    mod step_report_hash;
    mod tracker_file_issue;
    mod triage_run;
    mod verify_optional_checks;
}
