//! The `git-commit-push` workflow: an agent's commit (and push) through the staged-secret
//! guard (see `docs/spec/REPO-HYGIENE-CONTRACT.md`).
//!
//! Steps: `stage` → `hygiene-check` → `approve` → `commit` → `push` → `report`. Every step runs
//! on this computer as a [`StageDef::Local`] step.
//!
//! * `stage` reads what `git commit` would record (the index against `HEAD`). It never stages
//!   anything itself: the agent stages its files, so nothing changes before an approval.
//! * `hygiene-check` runs the shared name-only check over that set (additions and changes; a
//!   staged removal of a secret is the fix, not a finding). A secret gives `secret-staged`
//!   and the run ends `blocked-secret` with no commit. A check that cannot run gives `failed`
//!   and no commit (fail closed). A push-only run checks the push range instead.
//! * `approve` follows the automation dial through the governed gate, at the highest of the
//!   step's actions (`effect:repo.commit`, `effect:repo.push`, or `effect:repo.push.default`
//!   when the push lands on the remote's default branch). Its revision is
//!   `g{generation}:{fingerprint}`, the fingerprint being a local SHA-256 over the sorted
//!   (path, blob id) pairs. A different set of files asks again; the old answer is void.
//! * `commit` takes the repository lock, reads the set again and checks it again. A changed
//!   set opens a new approval first. After `git commit` (hooks run as usual) the commit's own
//!   paths are checked once more; a secret a hook added takes the commit back.
//! * `push` reruns the check over every path the commits not yet on the remote add
//!   (`rev-list`, `diff-tree`) and gives `blocked-secret` on a secret. It never forces, and
//!   it pushes to the branch of the same name.
//! * `report` records `REPO.COMMIT_PUSH.RECORDED`.
//!
//! Privacy: the commit message lives only in the local `git_commit_push_runs` row. Run
//! outputs, events, task text, receipts and tool answers carry enums and counts only.

use std::path::PathBuf;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::repo_hygiene::LocalOp;
use crate::Workflows;
use tamma_git::hygiene::{
    commit_index, committed, head_commit, push, push_range, push_target, pushes_default_branch,
    staged, undo_commit, ChangeSet, CheckOutcome, Report,
};

pub const DEFINITION_ID: &str = "git-commit-push";
pub const EVENT: &str = "REPO.COMMIT_PUSH.RECORDED";
pub const TRIGGERS: &[&str] = &["agent-commit", "agent-push"];
pub const SOURCES: &[&str] = crate::repo_hygiene::SOURCES;

/// `stage`: reading the index (`git.read`, level 1).
pub const STAGE_KEY: &str = "tool:git_status";
/// `hygiene-check` and `report`: the name-only check (`agent.audit.secrets`, level 10).
pub const CHECK_KEY: &str = "platform-task:repo.hygiene.check";
/// `commit` (`repo.commit`, level 40).
pub const COMMIT_KEY: &str = "effect:repo.commit";
/// `push` to a branch other than the remote's default (`repo.push`, level 60).
pub const PUSH_KEY: &str = "effect:repo.push";
/// `push` onto the remote's default branch (`git.push.default`, level 97).
pub const PUSH_DEFAULT_KEY: &str = "effect:repo.push.default";

/// Longest commit message accepted (bytes).
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

/// Every step outcome a receipt may carry, per step (the contract's lists).
pub const STEP_OUTCOMES: &[(&str, &[&str])] = &[
    ("stage", &["staged", "nothing-to-commit", "failed"]),
    (
        "hygiene-check",
        &[
            "clean",
            "gaps-found",
            "secret-staged",
            "secret-tracked",
            "failed",
        ],
    ),
    (
        "approve",
        &["not-needed", "waiting-approval", "approved", "declined"],
    ),
    ("commit", &["committed", "failed"]),
    (
        "push",
        &["pushed", "not-requested", "blocked-secret", "failed"],
    ),
    ("report", &["reported"]),
];

/// The run outcomes (`waiting-approval` is the paused status, not a final one).
pub const WORKFLOW_OUTCOMES: &[&str] = &[
    "committed",
    "pushed",
    "nothing-to-commit",
    "blocked-secret",
    "waiting-approval",
    "declined",
    "failed",
];

pub fn definition() -> WorkflowDefinition {
    let step = |id: &str, op| StageDef::Local {
        stage_id: id.into(),
        op,
    };
    WorkflowDefinition {
        id: DEFINITION_ID.into(),
        version: 1,
        title: "Commit and push".into(),
        description: "Commit an agent's staged changes, and push them when asked, after a name-only check that no secret file is staged or pushed.".into(),
        stages: vec![
            step("stage", LocalOp::CommitStage),
            step("hygiene-check", LocalOp::CommitCheck),
            step("approve", LocalOp::CommitApprove),
            step("commit", LocalOp::CommitRun),
            step("push", LocalOp::CommitPush),
            step("report", LocalOp::CommitReport),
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

fn outcome<'a>(wf: &'a WorkflowRow, stage: &str) -> Option<&'a str> {
    wf.outputs.get(stage).and_then(|v| v["outcome"].as_str())
}

fn reason<'a>(wf: &'a WorkflowRow, stage: &str) -> Option<&'a str> {
    wf.outputs.get(stage).and_then(|v| v["reason"].as_str())
}

fn trigger_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["trigger"]
        .as_str()
        .filter(|t| TRIGGERS.contains(t))
        .unwrap_or("agent-commit")
}

fn source_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["source"]
        .as_str()
        .filter(|s| SOURCES.contains(s))
        .unwrap_or("agent-tool")
}

fn push_requested(wf: &WorkflowRow) -> bool {
    trigger_of(wf) == "agent-push" || wf.params["input"]["push"] == true
}

/// The run commits: an `agent-commit` run with something staged.
fn commit_needed(wf: &WorkflowRow) -> bool {
    trigger_of(wf) == "agent-commit" && outcome(wf, "stage") == Some("staged")
}

/// Secret files stopped the run (at the check, before asking, at the commit or at the push).
fn blocked_by_secret(wf: &WorkflowRow) -> bool {
    matches!(
        outcome(wf, "hygiene-check"),
        Some("secret-staged" | "secret-tracked")
    ) || reason(wf, "approve") == Some("secret-staged")
        || reason(wf, "commit") == Some("secret-staged")
        || outcome(wf, "push") == Some("blocked-secret")
}

/// The run outcome (see the contract). `None` while it is still going.
fn workflow_outcome(wf: &WorkflowRow) -> &'static str {
    let check = outcome(wf, "hygiene-check");
    if matches!(outcome(wf, "stage"), None | Some("failed"))
        || matches!(check, None | Some("failed"))
    {
        return "failed";
    }
    if blocked_by_secret(wf) {
        return "blocked-secret";
    }
    if outcome(wf, "approve") == Some("declined")
        || reason(wf, "commit") == Some("declined")
        || reason(wf, "push") == Some("declined")
    {
        return "declined";
    }
    if reason(wf, "commit") == Some("nothing-to-commit")
        || (outcome(wf, "stage") == Some("nothing-to-commit") && !push_requested(wf))
    {
        return "nothing-to-commit";
    }
    let errored = ["approve", "commit", "push"].iter().any(|s| {
        outcome(wf, s) == Some("failed") || wf.outputs.get(*s).is_some_and(|v| v["error"] == true)
    });
    if errored {
        return "failed";
    }
    match (outcome(wf, "commit"), outcome(wf, "push")) {
        (_, Some("pushed")) => "pushed",
        (Some("committed"), _) => "committed",
        _ => "failed",
    }
}

/// The local record of a run (the commit message never leaves it).
struct RunRow {
    message: Option<String>,
    fingerprint: Option<String>,
    approved: Option<String>,
    announced: Option<String>,
}

impl Workflows {
    fn cp_git(&self) -> Option<tamma_git::Git> {
        match self.cfg.ports.workspace.as_ref() {
            Some(ws) => Some(ws.git().clone()),
            None => tamma_git::Git::system().ok(),
        }
    }

    fn cp_repo(wf: &WorkflowRow) -> Option<PathBuf> {
        wf.params["repo_path"].as_str().map(PathBuf::from)
    }

    fn cp_intent(wf: &WorkflowRow) -> &str {
        wf.params["input"]["intent"].as_str().unwrap_or_default()
    }

    fn cp_row(&self, wf: &WorkflowRow) -> Result<Option<RunRow>> {
        let intent = Self::cp_intent(wf).to_owned();
        self.read(|c| {
            Ok(c.query_row(
                "SELECT message, fingerprint, approved_fingerprint, announced
                 FROM git_commit_push_runs WHERE intent_id = ?1",
                [&intent],
                |r| {
                    Ok(RunRow {
                        message: r.get(0)?,
                        fingerprint: r.get(1)?,
                        approved: r.get(2)?,
                        announced: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
    }

    fn cp_set(&self, wf: &WorkflowRow, column: &str, value: Option<&str>) -> Result<()> {
        let intent = Self::cp_intent(wf).to_owned();
        let sql = match column {
            "fingerprint" => {
                "UPDATE git_commit_push_runs SET fingerprint = ?2 WHERE intent_id = ?1"
            }
            "approved_fingerprint" => {
                "UPDATE git_commit_push_runs SET approved_fingerprint = ?2 WHERE intent_id = ?1"
            }
            "announced" => "UPDATE git_commit_push_runs SET announced = ?2 WHERE intent_id = ?1",
            "commit_oid" => "UPDATE git_commit_push_runs SET commit_oid = ?2 WHERE intent_id = ?1",
            _ => return Err(WorkflowError::internal("unknown column")),
        };
        self.tx(|tx| {
            tx.execute(sql, params![intent, value])?;
            Ok(())
        })
    }

    pub(crate) fn run_commit_push(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        op: LocalOp,
    ) -> Result<Step> {
        match op {
            LocalOp::CommitStage => self.cp_stage(wf),
            LocalOp::CommitCheck => self.cp_check(wf),
            LocalOp::CommitApprove => self.cp_approve(wf, stage_id),
            LocalOp::CommitRun => self.cp_commit(wf),
            LocalOp::CommitPush => self.cp_push(wf),
            LocalOp::CommitReport => self.cp_report(wf, stage_id),
            _ => Err(WorkflowError::internal("not a commit step")),
        }
    }

    /// The set a commit would record now. `None` when it cannot be read (fail closed).
    fn cp_staged(&self, wf: &WorkflowRow) -> Option<ChangeSet> {
        let (repo, git) = (Self::cp_repo(wf)?, self.cp_git()?);
        // The error can name files: it is never logged or stored.
        staged(&git, &repo).ok()
    }

    /// The set a push would send now, with its target. `None` when it cannot be read.
    fn cp_push_range(
        &self,
        wf: &WorkflowRow,
    ) -> Option<(tamma_git::hygiene::PushTarget, ChangeSet)> {
        let (repo, git) = (Self::cp_repo(wf)?, self.cp_git()?);
        let target = push_target(&git, &repo).ok()?;
        let range = push_range(&git, &repo, &target).ok()?;
        Some((target, range))
    }

    fn cp_stage(&self, wf: &WorkflowRow) -> Result<Step> {
        if self.cp_row(wf)?.is_none() {
            return Ok(done(json!({"outcome": "failed"})));
        }
        if trigger_of(wf) == "agent-push" {
            return Ok(done(json!({"outcome": "nothing-to-commit"})));
        }
        Ok(done(match self.cp_staged(wf) {
            None => json!({"outcome": "failed"}),
            Some(set) if set.is_empty() => json!({"outcome": "nothing-to-commit"}),
            Some(set) => json!({"outcome": "staged", "files": set.entries.len()}),
        }))
    }

    fn cp_check(&self, wf: &WorkflowRow) -> Result<Step> {
        let report = |r: Report| -> Result<Step> { Ok(done(serde_json::to_value(r)?)) };
        match outcome(wf, "stage") {
            Some("staged") => {}
            Some("nothing-to-commit") if push_requested(wf) => {
                // A push only: the check covers what the push would send.
                let Some((_, range)) = self.cp_push_range(wf) else {
                    return report(Report::failed());
                };
                self.cp_set(wf, "fingerprint", Some(&range.fingerprint()))?;
                return report(range.check(CheckOutcome::SecretTracked).0);
            }
            Some("nothing-to-commit") => {
                return report(Report {
                    outcome: CheckOutcome::Clean,
                    counts: Default::default(),
                    tracked_secret: 0,
                })
            }
            _ => return report(Report::failed()),
        }
        let Some(set) = self.cp_staged(wf) else {
            return report(Report::failed());
        };
        self.cp_set(wf, "fingerprint", Some(&set.fingerprint()))?;
        report(set.check(CheckOutcome::SecretStaged).0)
    }

    /// The action keys a run needs approved, highest effective level first. A disabled action
    /// sorts first, so the gate refuses it.
    fn cp_keys(&self, wf: &WorkflowRow, commit: bool, push: bool) -> Result<Option<Vec<String>>> {
        let mut keys: Vec<String> = Vec::new();
        if commit {
            keys.push(COMMIT_KEY.into());
        }
        if push {
            let (Some(repo), Some(git)) = (Self::cp_repo(wf), self.cp_git()) else {
                return Ok(None);
            };
            let Ok(target) = push_target(&git, &repo) else {
                return Ok(None);
            };
            // Not knowing the remote's default branch counts as pushing to it.
            let default = pushes_default_branch(&git, &repo, &target).unwrap_or(true);
            keys.push(if default { PUSH_DEFAULT_KEY } else { PUSH_KEY }.into());
        }
        let mut ranked: Vec<(bool, u8, String)> = Vec::new();
        for key in keys {
            let r = self.read(|c| crate::policy::decide(c, &key))?;
            let denied = r.decision == crate::governance::Decision::Denied;
            ranked.push((denied, r.min_autonomy, key));
        }
        ranked.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        Ok(Some(ranked.into_iter().map(|(_, _, k)| k).collect()))
    }

    /// Asks (or not, per the dial) for `fingerprint`. `Ok(None)` once approved.
    fn cp_gate(&self, wf: &WorkflowRow, key: &str, files: usize, fp: &str) -> Result<Option<Step>> {
        let push = push_requested(wf);
        let commit = commit_needed(wf);
        let what = match (commit, push) {
            (true, true) => format!(
                "Commit {files} staged {} and push the branch to its remote.",
                if files == 1 { "file" } else { "files" }
            ),
            (true, false) => format!(
                "Commit {files} staged {}.",
                if files == 1 { "file" } else { "files" }
            ),
            _ => "Push the branch's new commits to its remote.".to_owned(),
        };
        let title = if commit && push {
            "Commit and push the agent's changes?"
        } else if commit {
            "Commit the agent's changes?"
        } else {
            "Push the agent's commits?"
        };
        let summary = format!(
            "{what} The check found no secret files by name. An agent asked for this; only you can answer."
        );
        let subject = json!({
            "kind": DEFINITION_ID,
            "id": "approve",
            "action_key": key,
            "workflow_id": wf.workflow_id,
            "files": files,
            "commit": commit,
            "push": push,
            "trigger": trigger_of(wf),
        });
        match self.action_gate_at_revision(wf, "approve", key, title, &summary, subject, fp)? {
            None => {
                self.cp_set(wf, "approved_fingerprint", Some(fp))?;
                Ok(None)
            }
            Some(step @ Step::Waiting { .. }) => {
                if let Step::Waiting { bookmark_id, .. } = &step {
                    self.cp_announce_waiting(wf, bookmark_id)?;
                }
                Ok(Some(step))
            }
            Some(step) => Ok(Some(step)),
        }
    }

    /// One `waiting-approval` record per open question (re-driving it adds none).
    fn cp_announce_waiting(&self, wf: &WorkflowRow, bookmark_id: &str) -> Result<()> {
        let row = self.cp_row(wf)?;
        if row.as_ref().and_then(|r| r.announced.as_deref()) == Some(bookmark_id) {
            return Ok(());
        }
        self.cp_set(wf, "announced", Some(bookmark_id))?;
        self.cp_emit(wf, "approve", "waiting-approval")
    }

    fn cp_emit(&self, wf: &WorkflowRow, step_id: &str, outcome: &str) -> Result<()> {
        let check = wf.outputs.get("hygiene-check").cloned().unwrap_or_default();
        let n = |k: &str| check["counts"][k].as_u64().unwrap_or(0);
        let files = wf
            .outputs
            .get("stage")
            .and_then(|v| v["files"].as_u64())
            .unwrap_or(0);
        self.tx(|tx| {
            ev(
                EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "workflow_id": wf.workflow_id,
                    "stepId": step_id,
                    "trigger": trigger_of(wf),
                    "source": source_of(wf),
                    "outcome": outcome,
                    "secret": n("secret"),
                    "generated": n("generated"),
                    "local": n("local"),
                    "files": files,
                    "push": push_requested(wf),
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })
    }

    fn cp_approve(&self, wf: &WorkflowRow, _stage_id: &str) -> Result<Step> {
        if !matches!(outcome(wf, "hygiene-check"), Some("clean" | "gaps-found")) {
            return Ok(done(json!({"outcome": "not-needed"})));
        }
        let commit = commit_needed(wf);
        let push = push_requested(wf);
        if !commit && !push {
            return Ok(done(json!({"outcome": "not-needed"})));
        }
        let Some(keys) = self.cp_keys(wf, commit, push)? else {
            return Ok(done(json!({"outcome": "not-needed", "error": true})));
        };
        let Some(key) = keys.first() else {
            return Ok(done(json!({"outcome": "not-needed", "error": true})));
        };
        // The set as it is now: what the person approves.
        let current = if commit {
            self.cp_staged(wf)
        } else {
            self.cp_push_range(wf).map(|(_, r)| r)
        };
        let Some(current) = current else {
            return Ok(done(json!({"outcome": "not-needed", "error": true})));
        };
        let fp = current.fingerprint();
        let row = self.cp_row(wf)?;
        if row.as_ref().and_then(|r| r.fingerprint.as_deref()) != Some(fp.as_str()) {
            // It changed since the check: check it again before asking.
            let on_secret = if commit {
                CheckOutcome::SecretStaged
            } else {
                CheckOutcome::SecretTracked
            };
            if current.check(on_secret).0.counts.secret > 0 {
                return Ok(done(
                    json!({"outcome": "not-needed", "error": true, "reason": "secret-staged"}),
                ));
            }
            self.cp_set(wf, "fingerprint", Some(&fp))?;
        }
        Ok(match self.cp_gate(wf, key, current.entries.len(), &fp)? {
            None => done(json!({"outcome": "approved", "action_key": key})),
            Some(Step::Rejected { .. }) => done(json!({"outcome": "declined"})),
            Some(step) => step,
        })
    }

    fn cp_commit(&self, wf: &WorkflowRow) -> Result<Step> {
        let skipped = || Ok(done(json!({"skipped": true})));
        if !commit_needed(wf) || outcome(wf, "approve") != Some("approved") {
            return skipped();
        }
        let failed = |reason: &str| Ok(done(json!({"outcome": "failed", "reason": reason})));
        let (Some(row), Some(repo), Some(git)) =
            (self.cp_row(wf)?, Self::cp_repo(wf), self.cp_git())
        else {
            return failed("unavailable");
        };
        let Some(message) = row.message.as_deref().filter(|m| !m.trim().is_empty()) else {
            return failed("unavailable");
        };
        let _guard = match (
            self.cfg.ports.workspace.as_ref(),
            tamma_git::RepoIdentity::discover(&git, &repo),
        ) {
            (Some(ws), Ok(id)) => Some(ws.locks().lock(&id)),
            _ => None,
        };
        // Under the lock: what will be committed, checked again.
        let Ok(current) = staged(&git, &repo) else {
            return failed("unavailable");
        };
        if current.is_empty() {
            return failed("nothing-to-commit");
        }
        if current.check(CheckOutcome::SecretStaged).0.counts.secret > 0 {
            return failed("secret-staged");
        }
        let fp = current.fingerprint();
        if row.approved.as_deref() != Some(fp.as_str()) {
            // The files changed after the OK: that OK no longer applies.
            self.cp_set(wf, "fingerprint", Some(&fp))?;
            let key = outcome_key(wf).unwrap_or(COMMIT_KEY).to_owned();
            match self.cp_gate(wf, &key, current.entries.len(), &fp)? {
                None => {}
                Some(Step::Rejected { .. }) => return failed("declined"),
                Some(step) => return Ok(step),
            }
        }
        let Ok(before) = head_commit(&git, &repo) else {
            return failed("unavailable");
        };
        let Ok(after) = commit_index(&git, &repo, message) else {
            // The error can name files: it is never logged or stored.
            return failed("git");
        };
        // A hook can change what the commit holds: check what was actually recorded.
        let recorded = committed(&git, &repo, before.as_deref(), &after);
        let secret = recorded.as_ref().map_or(true, |r| {
            r.check(CheckOutcome::SecretStaged).0.counts.secret > 0
        });
        if secret {
            if undo_commit(&git, &repo, &after, before.as_deref()).is_err() {
                tracing::warn!("a blocked commit could not be taken back");
            }
            return failed("secret-staged");
        }
        self.cp_set(wf, "commit_oid", Some(&after))?;
        Ok(done(json!({
            "outcome": "committed",
            "files": recorded.map(|r| r.entries.len()).unwrap_or(0),
        })))
    }

    fn cp_push(&self, wf: &WorkflowRow) -> Result<Step> {
        if blocked_by_secret(wf) {
            return Ok(done(json!({"outcome": "blocked-secret"})));
        }
        if !push_requested(wf) {
            return Ok(done(json!({"outcome": "not-requested"})));
        }
        // A push of the new commit, or of the branch as it is when nothing was committed.
        let ready = outcome(wf, "approve") == Some("approved")
            && (!commit_needed(wf) || outcome(wf, "commit") == Some("committed"));
        if !ready {
            return Ok(done(json!({"skipped": true})));
        }
        let failed = || Ok(done(json!({"outcome": "failed"})));
        let (Some(row), Some(repo), Some(git)) =
            (self.cp_row(wf)?, Self::cp_repo(wf), self.cp_git())
        else {
            return failed();
        };
        let _guard = match (
            self.cfg.ports.workspace.as_ref(),
            tamma_git::RepoIdentity::discover(&git, &repo),
        ) {
            (Some(ws), Ok(id)) => Some(ws.locks().lock(&id)),
            _ => None,
        };
        let Ok(target) = push_target(&git, &repo) else {
            return failed();
        };
        let Ok(range) = push_range(&git, &repo, &target) else {
            return failed();
        };
        let (report, _) = range.check(CheckOutcome::SecretTracked);
        if report.counts.secret > 0 {
            return Ok(done(json!({
                "outcome": "blocked-secret",
                "counts": report.counts,
            })));
        }
        if !commit_needed(wf) {
            // A push only: the OK was for this exact range.
            let fp = range.fingerprint();
            if row.approved.as_deref() != Some(fp.as_str()) {
                self.cp_set(wf, "fingerprint", Some(&fp))?;
                let key = outcome_key(wf).unwrap_or(PUSH_KEY).to_owned();
                match self.cp_gate(wf, &key, range.entries.len(), &fp)? {
                    None => {}
                    Some(Step::Rejected { .. }) => {
                        return Ok(done(json!({"outcome": "failed", "reason": "declined"})))
                    }
                    Some(step) => return Ok(step),
                }
            }
        }
        if push(&git, &repo, &target).is_err() {
            // The error can name refs and paths: it is never logged or stored.
            return failed();
        }
        Ok(done(json!({"outcome": "pushed", "counts": report.counts})))
    }

    fn cp_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let result = workflow_outcome(wf);
        self.cp_emit(wf, stage_id, result)?;
        Ok(done(json!({"outcome": "reported", "result": result})))
    }

    /// `repo.commit_push.start`: starts a run for an agent's checkout. `trigger` is
    /// `agent-commit` (with `message`, and `push` to push after) or `agent-push`. A run still
    /// going for the same checkout is returned instead of a second one.
    pub fn git_commit_push_start(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = raw["project_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WorkflowError::invalid("project_id is required"))?
            .to_owned();
        crate::service::stable_id("project_id", &project_id)?;
        let repo = raw["repo_path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WorkflowError::invalid("This agent is not working in a repository."))?
            .to_owned();
        let trigger = raw["trigger"].as_str().unwrap_or("agent-commit");
        if !TRIGGERS.contains(&trigger) {
            return Err(WorkflowError::invalid("unknown trigger"));
        }
        let source = raw["source"]
            .as_str()
            .filter(|s| SOURCES.contains(s))
            .unwrap_or("agent-tool");
        let message = if trigger == "agent-commit" {
            let m = raw["message"]
                .as_str()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .ok_or_else(|| WorkflowError::invalid("A commit message is required."))?;
            if m.len() > MAX_MESSAGE_BYTES || m.contains('\0') {
                return Err(WorkflowError::invalid("The commit message is too long."));
            }
            Some(m.to_owned())
        } else {
            None
        };
        let push = trigger == "agent-push" || raw["push"].as_bool() == Some(true);
        if let Some(active) = self.git_commit_push_active(&project_id, &repo)? {
            let mut out = self.git_commit_push_status(json!({"workflow_id": active}))?;
            out["skipped"] = json!(true);
            return Ok(out);
        }
        let intent = crate::service::new_id();
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO git_commit_push_runs
                    (intent_id, workflow_id, project_id, repo_path, message, push, created_at)
                 VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6)",
                params![intent, project_id, repo, message, i64::from(push), now],
            )?;
            Ok(())
        })?;
        let started = self.workflow_start(
            json!({
                "definition_id": DEFINITION_ID,
                "project_id": project_id,
                "repo_path": repo,
                "input": {"trigger": trigger, "source": source, "push": push, "intent": intent},
                "wait": raw["wait"].as_bool().unwrap_or(true),
            }),
            principal,
        )?;
        let workflow_id = started["workflow_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.tx(|tx| {
            tx.execute(
                "UPDATE git_commit_push_runs SET workflow_id = ?2 WHERE intent_id = ?1",
                params![intent, workflow_id],
            )?;
            Ok(())
        })?;
        let mut out = self.git_commit_push_status(json!({"workflow_id": workflow_id}))?;
        out["skipped"] = json!(false);
        Ok(out)
    }

    /// A run still going (running, or waiting for the person) for this checkout.
    fn git_commit_push_active(&self, project_id: &str, repo: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT w.workflow_id FROM workflows w
                 JOIN git_commit_push_runs r ON r.workflow_id = w.workflow_id
                 WHERE w.definition_id = ?1 AND w.project_id = ?2 AND r.repo_path = ?3
                   AND w.status IN ('running', 'waiting', 'escalated')
                 ORDER BY w.created_at DESC, w.rowid DESC LIMIT 1",
                params![DEFINITION_ID, project_id, repo],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
    }

    /// `repo.commit_push.status {workflow_id}`: enums and counts only. This is what the agent
    /// tools answer.
    pub fn git_commit_push_status(&self, raw: Value) -> Result<Value> {
        let workflow_id = raw["workflow_id"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("workflow_id is required"))?
            .to_owned();
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        if wf.definition_id != DEFINITION_ID {
            return Err(WorkflowError::invalid("not a commit run"));
        }
        let state = match wf.status.as_str() {
            "completed" => "done",
            "waiting" | "escalated" => "waiting",
            "running" => "running",
            _ => "failed",
        };
        let outcome = match state {
            "done" => wf.outputs["report"]["result"]
                .as_str()
                .unwrap_or("failed")
                .to_owned(),
            "waiting" => "waiting-approval".to_owned(),
            "running" => "running".to_owned(),
            _ => "failed".to_owned(),
        };
        let check = &wf.outputs["hygiene-check"];
        let steps: Vec<Value> = definition()
            .stages
            .iter()
            .filter_map(|s| {
                let o = wf.outputs.get(s.id())?["outcome"].as_str()?;
                Some(json!({"step_id": s.id(), "outcome": o}))
            })
            .collect();
        Ok(json!({
            "workflow_id": workflow_id,
            "project_id": wf.project_id,
            "state": state,
            "outcome": outcome,
            "trigger": trigger_of(&wf),
            "push": push_requested(&wf),
            "counts": {
                "secret": check["counts"]["secret"].as_u64().unwrap_or(0),
                "generated": check["counts"]["generated"].as_u64().unwrap_or(0),
                "local": check["counts"]["local"].as_u64().unwrap_or(0),
            },
            "steps": steps,
        }))
    }

    /// The Brain receipts for a run, in the contract's shape only:
    /// `{workflow_id, run_id, step_id, outcome, counts, rules_added, files_untracked}`.
    /// No path, name, glob, diff, digest or commit message can be in one.
    pub fn git_commit_push_receipts(&self, workflow_id: &str) -> Result<Vec<Value>> {
        let wf = self.read(|c| crate::engine::load_workflow(c, workflow_id))?;
        if wf.definition_id != DEFINITION_ID {
            return Err(WorkflowError::invalid("not a commit run"));
        }
        let count = |v: &Value, k: &str| v["counts"][k].as_u64().unwrap_or(0);
        let mut out = Vec::new();
        for (step_id, allowed) in STEP_OUTCOMES {
            let Some(o) = wf.outputs.get(*step_id) else {
                continue;
            };
            let Some(step_outcome) = o["outcome"].as_str().filter(|s| allowed.contains(s)) else {
                continue;
            };
            out.push(receipt(
                &wf.workflow_id,
                step_id,
                step_outcome,
                [count(o, "secret"), count(o, "generated"), count(o, "local")],
            ));
        }
        // The only waits in this workflow are approvals.
        if matches!(wf.status.as_str(), "waiting" | "escalated") {
            out.push(receipt(
                &wf.workflow_id,
                "approve",
                "waiting-approval",
                [0, 0, 0],
            ));
        }
        Ok(out)
    }
}

fn receipt(run_id: &str, step_id: &str, outcome: &str, counts: [u64; 3]) -> Value {
    json!({
        "workflow_id": DEFINITION_ID,
        "run_id": run_id,
        "step_id": step_id,
        "outcome": outcome,
        "counts": {"secret": counts[0], "generated": counts[1], "local": counts[2]},
        "rules_added": 0,
        "files_untracked": 0,
    })
}

/// The key the `approve` step asked with.
fn outcome_key(wf: &WorkflowRow) -> Option<&str> {
    wf.outputs
        .get("approve")
        .and_then(|v| v["action_key"].as_str())
}
