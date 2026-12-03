//! The `repo-hygiene` workflow: a name-only check for secret, generated and local files in a
//! project's repository (see `docs/spec/REPO-HYGIENE-CONTRACT.md`).
//!
//! Steps: `hygiene-check` → `propose` → `approve` → `apply` → `report`. Every step runs on
//! this computer as a [`StageDef::Local`] step.
//!
//! * `hygiene-check` scans by name and keeps the findings in the local
//!   `repo_hygiene_findings` table, leaving out paths the person chose to keep tracked.
//! * `propose` builds the `.gitignore` additions and the untrack list
//!   (`repo_hygiene_proposals`).
//! * `approve` asks through the governed gate (`effect:repo.untrack`, or
//!   `effect:repo.ignore.add` when nothing is untracked), keyed by `g{generation}:{fingerprint}`
//!   so a changed set of files asks again.
//! * `apply` checks the fingerprint again, then writes `.gitignore` and runs `git rm --cached`
//!   in a managed worktree from the checkout's branch, commits there on `tamma/<run id>`, and
//!   lands it like other local work. The person's own checkout is never written.
//! * `report` records `REPO.HYGIENE.RECORDED`.
//!
//! Privacy: paths live only in the `repo_hygiene_*` tables and the local-only
//! `repo.hygiene.proposal` answer. Run outputs, events, task text and everything sent off this
//! computer carry enums and counts only.

use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::Workflows;
use tamma_git::hygiene::{apply, fingerprint, path_digest, propose, Category, Finding, Proposal};

/// Shown with a tracked secret. History is never rewritten.
pub const SECRET_WARNING: &str = "This file was committed before. Removing it from git keeps it out of new commits, but older commits still contain it. Replace that secret where it was issued. Tamma never rewrites history.";
/// The default weekly check (Mondays 09:00 UTC).
pub const SCHEDULE_CRON: &str = "0 9 * * 1";
/// Most findings the local proposal view lists.
const MAX_LISTED: usize = 1000;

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

/// The run outcome reported by the `report` step.
fn workflow_outcome(wf: &WorkflowRow, unreplaced: u64) -> &'static str {
    let o = |stage: &str| wf.outputs.get(stage).and_then(|v| v["outcome"].as_str());
    let check = o("hygiene-check");
    let applied = o("apply") == Some("applied");
    let tracked_secret = wf
        .outputs
        .get("hygiene-check")
        .and_then(|v| v["tracked_secret"].as_u64())
        .unwrap_or(0);
    let errored = ["propose", "approve", "apply"]
        .iter()
        .any(|s| o(s) == Some("failed") || wf.outputs.get(*s).is_some_and(|v| v["error"] == true));
    match check {
        None | Some("failed") => "failed",
        _ if errored => "failed",
        // A secret that was ever in git stays in history until it is replaced.
        _ if (tracked_secret > 0 && !applied) || unreplaced > 0 => "secret-tracked-rotate",
        _ if applied => "fixed",
        Some("clean") => "clean",
        _ => "needs-you",
    }
}

fn trigger_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["trigger"]
        .as_str()
        .filter(|t| TRIGGERS.contains(t))
        .unwrap_or("chat-request")
}

fn category_str(c: Category) -> &'static str {
    c.as_str()
}

fn category_of(s: &str) -> Option<Category> {
    Category::ALL.into_iter().find(|c| c.as_str() == s)
}

/// A proposal row (local only).
struct ProposalRow {
    workflow_id: String,
    project_id: String,
    proposal: Proposal,
    fingerprint: String,
    approved: Option<String>,
}

impl Workflows {
    fn git(&self) -> Option<tamma_git::Git> {
        match self.cfg.ports.workspace.as_ref() {
            Some(ws) => Some(ws.git().clone()),
            None => tamma_git::Git::system().ok(),
        }
    }

    fn repo_of(wf: &WorkflowRow) -> Option<PathBuf> {
        wf.params["repo_path"].as_str().map(PathBuf::from)
    }

    pub(crate) fn run_local(&self, wf: &WorkflowRow, stage_id: &str, op: LocalOp) -> Result<Step> {
        match op {
            LocalOp::HygieneCheck => self.hygiene_check(wf),
            LocalOp::HygienePropose => self.hygiene_propose(wf),
            LocalOp::HygieneApprove => self.hygiene_approve(wf, stage_id),
            LocalOp::HygieneApply => self.hygiene_apply(wf),
            LocalOp::HygieneReport => self.hygiene_report(wf, stage_id),
        }
    }

    fn hygiene_check(&self, wf: &WorkflowRow) -> Result<Step> {
        use tamma_git::hygiene::{scan_with, Report, Scope};
        let keep: std::collections::HashSet<String> = self.read(|c| {
            let mut stmt =
                c.prepare("SELECT path_digest FROM repo_hygiene_keep WHERE project_id = ?1")?;
            let rows = stmt
                .query_map([&wf.project_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let scanned = match (Self::repo_of(wf), self.git()) {
            (Some(repo), Some(git)) => {
                // The error can name files: it is never logged or stored.
                scan_with(&git, &repo, Scope::Full, &|p| {
                    keep.contains(&path_digest(p))
                })
                .ok()
            }
            _ => None,
        };
        let (report, findings) = match scanned {
            Some(found) => found,
            None => {
                tracing::warn!("repository check could not list files");
                (Report::failed(), Default::default())
            }
        };
        self.tx(|tx| {
            tx.execute(
                "DELETE FROM repo_hygiene_findings WHERE workflow_id = ?1",
                [&wf.workflow_id],
            )?;
            let mut ins = tx.prepare_cached(
                "INSERT OR IGNORE INTO repo_hygiene_findings (workflow_id, path, category, tracked)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for f in &findings.items {
                ins.execute(params![
                    wf.workflow_id,
                    f.path,
                    category_str(f.category),
                    i64::from(f.tracked)
                ])?;
            }
            Ok(())
        })?;
        Ok(done(serde_json::to_value(report)?))
    }

    fn hygiene_findings(&self, workflow_id: &str) -> Result<Vec<Finding>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT path, category, tracked FROM repo_hygiene_findings
                 WHERE workflow_id = ?1 ORDER BY path",
            )?;
            let rows = stmt
                .query_map([workflow_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(path, cat, tracked)| {
                    Some(Finding {
                        path,
                        category: category_of(&cat)?,
                        tracked: tracked != 0,
                    })
                })
                .collect())
        })
    }

    fn hygiene_proposal_row(&self, workflow_id: &str) -> Result<Option<ProposalRow>> {
        self.read(|c| {
            let row = c
                .query_row(
                    "SELECT project_id, rules, untrack, fingerprint, approved_fingerprint
                     FROM repo_hygiene_proposals WHERE workflow_id = ?1",
                    [workflow_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<String>>(4)?,
                        ))
                    },
                )
                .optional()?;
            Ok(row.map(
                |(project_id, rules, untrack, fingerprint, approved)| ProposalRow {
                    workflow_id: workflow_id.to_owned(),
                    project_id,
                    proposal: Proposal {
                        rules: serde_json::from_str(&rules).unwrap_or_default(),
                        untrack: serde_json::from_str(&untrack).unwrap_or_default(),
                    },
                    fingerprint,
                    approved,
                },
            ))
        })
    }

    /// Builds and stores the proposal for a run from its findings.
    fn hygiene_store_proposal(
        &self,
        wf_id: &str,
        project_id: &str,
        repo: &Path,
    ) -> Result<Option<Proposal>> {
        let findings = self.hygiene_findings(wf_id)?;
        let Some(git) = self.git() else {
            return Ok(None);
        };
        let Ok(proposal) = propose(&git, repo, &findings) else {
            return Ok(None);
        };
        let Ok(fp) = fingerprint(&git, repo, &proposal) else {
            return Ok(None);
        };
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO repo_hygiene_proposals
                    (workflow_id, project_id, rules, untrack, fingerprint, approved_fingerprint, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)
                 ON CONFLICT (workflow_id) DO UPDATE SET rules = ?3, untrack = ?4, fingerprint = ?5,
                    approved_fingerprint = NULL",
                params![
                    wf_id,
                    project_id,
                    serde_json::to_string(&proposal.rules)?,
                    serde_json::to_string(&proposal.untrack)?,
                    fp,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Some(proposal))
    }

    fn hygiene_propose(&self, wf: &WorkflowRow) -> Result<Step> {
        let check = wf
            .outputs
            .get("hygiene-check")
            .and_then(|v| v["outcome"].as_str());
        if !matches!(
            check,
            Some("gaps-found" | "secret-tracked" | "secret-staged")
        ) {
            return Ok(done(json!({"outcome": "nothing-to-propose"})));
        }
        let Some(repo) = Self::repo_of(wf) else {
            return Ok(done(
                json!({"outcome": "nothing-to-propose", "error": true}),
            ));
        };
        Ok(
            match self.hygiene_store_proposal(&wf.workflow_id, &wf.project_id, &repo)? {
                None => done(json!({"outcome": "nothing-to-propose", "error": true})),
                Some(p) if p.is_empty() => done(json!({"outcome": "nothing-to-propose"})),
                Some(p) => done(json!({
                    "outcome": "proposed",
                    "rules_added": p.rules.len(),
                    "files_untracked": p.untrack.len(),
                })),
            },
        )
    }

    fn hygiene_approve(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let row = match self.hygiene_proposal_row(&wf.workflow_id)? {
            Some(row) if !row.proposal.is_empty() => row,
            _ => return Ok(done(json!({"outcome": "not-needed"}))),
        };
        let (Some(repo), Some(git)) = (Self::repo_of(wf), self.git()) else {
            return Ok(done(json!({"outcome": "not-needed", "error": true})));
        };
        let Ok(fp) = fingerprint(&git, &repo, &row.proposal) else {
            return Ok(done(json!({"outcome": "not-needed", "error": true})));
        };
        if fp != row.fingerprint {
            self.tx(|tx| {
                tx.execute(
                    "UPDATE repo_hygiene_proposals SET fingerprint = ?2 WHERE workflow_id = ?1",
                    params![wf.workflow_id, fp],
                )?;
                Ok(())
            })?;
        }
        let (n, m) = (row.proposal.rules.len(), row.proposal.untrack.len());
        let action_key = if m > 0 {
            "effect:repo.untrack"
        } else {
            "effect:repo.ignore.add"
        };
        let tracked_secret = wf
            .outputs
            .get("hygiene-check")
            .and_then(|v| v["tracked_secret"].as_u64())
            .unwrap_or(0);
        let mut summary = format!(
            "Add {n} {} to .gitignore and stop tracking {m} {}. The files stay on this computer, and nothing is committed.",
            if n == 1 { "rule" } else { "rules" },
            if m == 1 { "file" } else { "files" },
        );
        if tracked_secret > 0 {
            summary.push(' ');
            summary.push_str(SECRET_WARNING);
        }
        let subject = json!({
            "kind": "repo-hygiene",
            "id": stage_id,
            "action_key": action_key,
            "workflow_id": wf.workflow_id,
            "rules": n,
            "untrack": m,
            "tracked_secret": tracked_secret,
        });
        Ok(
            match self.action_gate_at_revision(
                wf,
                stage_id,
                action_key,
                "Repository check: suggested fixes",
                &summary,
                subject,
                &fp,
            )? {
                None => {
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE repo_hygiene_proposals SET approved_fingerprint = ?2 WHERE workflow_id = ?1",
                            params![wf.workflow_id, fp],
                        )?;
                        Ok(())
                    })?;
                    done(json!({"outcome": "approved"}))
                }
                Some(Step::Rejected { .. }) => done(json!({"outcome": "declined"})),
                Some(step) => step,
            },
        )
    }

    fn hygiene_apply(&self, wf: &WorkflowRow) -> Result<Step> {
        let approved = wf
            .outputs
            .get("approve")
            .and_then(|v| v["outcome"].as_str())
            == Some("approved");
        let row = self.hygiene_proposal_row(&wf.workflow_id)?;
        let (Some(row), true) = (row, approved) else {
            return Ok(done(json!({"outcome": "skipped"})));
        };
        let (Some(repo), Some(ws)) = (Self::repo_of(wf), self.cfg.ports.workspace.clone()) else {
            return Ok(done(json!({"outcome": "failed"})));
        };
        // The fix is committed in a managed worktree and lands like any other work, so the
        // person's checkout is never written.
        let landing = match self.hygiene_commit(&ws, &repo, &row) {
            Ok(Some(landing)) => landing,
            Ok(None) => return Ok(done(json!({"outcome": "failed", "reason": "changed"}))),
            // The error can name files: it is never logged or stored.
            Err(_) => return Ok(done(json!({"outcome": "failed"}))),
        };
        let secrets: Vec<String> = self
            .hygiene_findings(&wf.workflow_id)?
            .into_iter()
            .filter(|f| f.tracked && f.category == Category::Secret)
            .filter(|f| row.proposal.untrack.contains(&f.path))
            .map(|f| path_digest(&f.path))
            .collect();
        let now = self.now();
        self.tx(|tx| {
            for d in &secrets {
                tx.execute(
                    "INSERT INTO repo_hygiene_secrets (project_id, path_digest, untracked_at, replaced_at)
                     VALUES (?1, ?2, ?3, NULL)
                     ON CONFLICT (project_id, path_digest) DO UPDATE SET untracked_at = ?3, replaced_at = NULL",
                    params![row.project_id, d, now],
                )?;
            }
            Ok(())
        })?;
        Ok(done(json!({
            "outcome": "applied",
            "rules_added": row.proposal.rules.len(),
            "files_untracked": row.proposal.untrack.len(),
            "landing": landing.as_str(),
        })))
    }

    /// Checks the approved fingerprint against the project checkout (read only), commits the
    /// proposal on `tamma/<workflow_id>` from the checkout's branch, and lands it. `None` when
    /// what was approved no longer matches.
    fn hygiene_commit(
        &self,
        ws: &tamma_git::Workspace,
        repo: &Path,
        row: &ProposalRow,
    ) -> tamma_git::Result<Option<tamma_git::Landing>> {
        let git = ws.git();
        let identity = tamma_git::RepoIdentity::discover(git, repo)?;
        let base = {
            let _guard = ws.locks().lock(&identity);
            // What was approved must still be exactly what would change.
            let current = fingerprint(git, repo, &row.proposal).ok();
            if current.is_none() || current != row.approved {
                return Ok(None);
            }
            git.cmd(repo)
                .args(["symbolic-ref", "--quiet", "HEAD"])
                .run()?
                .text()
        };
        let rec = ws.create_without_setup(&tamma_git::CreateRequest {
            repo_path: repo.to_path_buf(),
            workflow_id: row.workflow_id.clone(),
            base_ref: base.clone(),
            mode: tamma_git::CheckoutMode::Branch,
            start_from_origin: false,
        })?;
        let wt = rec.worktree_path.as_path();
        let scratch = tamma_git::RemoveOptions {
            force: true,
            expected_generation: None,
        };
        let commit = || -> tamma_git::Result<String> {
            apply(git, wt, &row.proposal)?;
            if !row.proposal.rules.is_empty() {
                git.cmd(wt).args(["add", "--", ".gitignore"]).run()?;
            }
            git.cmd(wt)
                .repository_identity()?
                .args([
                    "commit",
                    "-q",
                    "--no-verify",
                    "--allow-empty",
                    "-m",
                    "Keep secret, generated and local files out of git",
                ])
                .run()?;
            Ok(git.resolve_commit(wt, "HEAD")?.oid)
        };
        let head = match commit() {
            Ok(head) => head,
            Err(e) => {
                let _ = ws.remove(&rec.worktree_id, &scratch);
                return Err(e);
            }
        };
        let guard = ws.locks().lock(&identity);
        let landing = ws.land_local(repo, &base, &head)?;
        drop(guard);
        // The checkout is only a scratch space; a waiting fix keeps its branch.
        let _ = match landing {
            tamma_git::Landing::Merged => ws.remove_merged(&rec.worktree_id, &base, &head),
            tamma_git::Landing::ReadyToMerge => ws.remove(&rec.worktree_id, &scratch),
        };
        Ok(Some(landing))
    }

    fn hygiene_unreplaced(&self, project_id: &str) -> Result<u64> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM repo_hygiene_secrets WHERE project_id = ?1 AND replaced_at IS NULL",
                [project_id],
                |r| r.get::<_, i64>(0),
            )?
            .try_into()
            .unwrap_or(0))
        })
    }

    fn hygiene_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let check = wf.outputs.get("hygiene-check").cloned().unwrap_or_default();
        let unreplaced = self.hygiene_unreplaced(&wf.project_id)?;
        let outcome = workflow_outcome(wf, unreplaced);
        let n = |k: &str| check["counts"][k].as_u64().unwrap_or(0);
        let applied = wf.outputs.get("apply").cloned().unwrap_or_default();
        let (rules, files) = (
            applied["rules_added"].as_u64().unwrap_or(0),
            applied["files_untracked"].as_u64().unwrap_or(0),
        );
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
                    "secretToReplace": unreplaced,
                    "rulesAdded": rules,
                    "filesUntracked": files,
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({
            "outcome": "reported",
            "result": outcome,
            "rules_added": rules,
            "files_untracked": files,
        })))
    }

    /// A check for the project that is still going (running, or waiting for the person).
    pub(crate) fn hygiene_active(&self, project_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT workflow_id FROM workflows
                 WHERE definition_id = ?1 AND project_id = ?2 AND dry_run = 0
                   AND status IN ('running', 'waiting', 'escalated')
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                params![DEFINITION_ID, project_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
    }

    /// The folder of a project the person still has. With a host registry installed, a
    /// removed project answers `None`; without one (tests, headless), past runs are used.
    pub(crate) fn hygiene_folder(&self, project_id: &str) -> Result<Option<PathBuf>> {
        let registered = crate::service::lock(&self.registered_project).clone();
        match registered {
            Some(lookup) => lookup(project_id),
            None => self.known_project_folder(project_id),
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
            "waiting" | "escalated" => "waiting",
            "running" => "running",
            _ => "failed",
        };
        let mut out = json!({
            "project_id": project_id,
            "workflow_id": workflow_id,
            "state": state,
            "updated_at": at,
            "secret_to_replace": self.hygiene_unreplaced(&project_id)?,
        });
        if matches!(state, "done" | "waiting") {
            out["outcome"] = json!(if state == "waiting" {
                "needs-you"
            } else {
                outputs["report"]["result"].as_str().unwrap_or("failed")
            });
            out["counts"] = json!({
                "secret": check["counts"]["secret"].as_u64().unwrap_or(0),
                "generated": check["counts"]["generated"].as_u64().unwrap_or(0),
                "local": check["counts"]["local"].as_u64().unwrap_or(0),
            });
            out["tracked_secret"] = json!(check["tracked_secret"].as_u64().unwrap_or(0));
            out["rules_added"] = json!(outputs["apply"]["rules_added"].as_u64().unwrap_or(0));
            out["files_untracked"] =
                json!(outputs["apply"]["files_untracked"].as_u64().unwrap_or(0));
        }
        Ok(out)
    }

    /// `repo.hygiene.proposal {workflow_id}`: the paths behind a run's proposal. **Local only**:
    /// the one answer with file names, for the Show changes view on this computer.
    pub fn repo_hygiene_proposal(&self, raw: Value) -> Result<Value> {
        let workflow_id = raw["workflow_id"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("workflow_id is required"))?;
        let findings = self.hygiene_findings(workflow_id)?;
        let row = self.hygiene_proposal_row(workflow_id)?;
        let (rules, untrack) = row
            .map(|r| (r.proposal.rules, r.proposal.untrack))
            .unwrap_or_default();
        let listed: Vec<Value> = findings
            .iter()
            .take(MAX_LISTED)
            .map(|f| {
                json!({
                    "path": f.path,
                    "category": f.category.as_str(),
                    "tracked": f.tracked,
                    "untrack": untrack.contains(&f.path),
                })
            })
            .collect();
        Ok(json!({
            "workflow_id": workflow_id,
            "gitignore_added": rules,
            "untrack": untrack,
            "findings": listed,
            "secret_warning": findings.iter().any(|f| f.tracked && f.category == Category::Secret),
        }))
    }

    /// `repo.hygiene.keep {workflow_id, path}`: "Keep tracked". The path is left out of this and
    /// later checks for the project (stored as a local digest). A pending approval is replaced
    /// by one for the smaller set.
    pub fn repo_hygiene_keep(&self, raw: Value) -> Result<Value> {
        let workflow_id = raw["workflow_id"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("workflow_id is required"))?
            .to_owned();
        let path = raw["path"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("path is required"))?;
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        if wf.definition_id != DEFINITION_ID {
            return Err(WorkflowError::invalid("not a repository check"));
        }
        let kept = self
            .hygiene_findings(&workflow_id)?
            .into_iter()
            .find(|f| f.path == path);
        if kept.is_none() {
            return Err(WorkflowError::not_found("That file is not in this check."));
        }
        let now = self.now();
        let pending: Vec<String> = self.tx(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO repo_hygiene_keep (project_id, path_digest, created_at) VALUES (?1, ?2, ?3)",
                params![wf.project_id, path_digest(path), now],
            )?;
            tx.execute(
                "DELETE FROM repo_hygiene_findings WHERE workflow_id = ?1 AND path = ?2",
                params![workflow_id, path],
            )?;
            // While the run is going, its check result loses the kept file, so a run whose
            // last finding was kept ends `clean`.
            if let Some(f) = &kept {
                let current = crate::engine::load_workflow(tx, &workflow_id)?;
                if matches!(current.status.as_str(), "running" | "waiting" | "escalated") {
                    let mut check = current.outputs["hygiene-check"].clone();
                    if check.is_object() {
                        let key = category_str(f.category);
                        let n = check["counts"][key].as_u64().unwrap_or(0);
                        check["counts"][key] = json!(n.saturating_sub(1));
                        if f.tracked && f.category == Category::Secret {
                            let t = check["tracked_secret"].as_u64().unwrap_or(0);
                            check["tracked_secret"] = json!(t.saturating_sub(1));
                        }
                        let total: u64 = ["secret", "generated", "local"]
                            .iter()
                            .map(|k| check["counts"][*k].as_u64().unwrap_or(0))
                            .sum();
                        check["outcome"] = json!(if check["tracked_secret"].as_u64().unwrap_or(0) > 0 {
                            "secret-tracked"
                        } else if total > 0 {
                            check["outcome"].as_str().filter(|o| *o != "clean").unwrap_or("gaps-found")
                        } else {
                            "clean"
                        });
                        tx.execute(
                            "UPDATE workflows SET outputs = json_set(outputs, '$.\"hygiene-check\"', json(?2)) WHERE workflow_id = ?1",
                            params![workflow_id, serde_json::to_string(&check)?],
                        )?;
                    }
                }
            }
            // Every open question of the run: the approval, or its escalation.
            let mut stmt = tx.prepare(
                "SELECT bookmark_id FROM bookmarks WHERE workflow_id = ?1 AND closed_at IS NULL",
            )?;
            let open = stmt
                .query_map([&workflow_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(open)
        })?;
        let before = self
            .hygiene_proposal_row(&workflow_id)?
            .map(|r| r.fingerprint);
        if let Some(repo) = Self::repo_of(&wf).filter(|_| before.is_some()) {
            self.hygiene_store_proposal(&workflow_id, &wf.project_id, &repo)?;
        }
        let after = self
            .hygiene_proposal_row(&workflow_id)?
            .map(|r| r.fingerprint);
        // An open question about a different set of files no longer applies.
        if !pending.is_empty() && before != after {
            self.tx(|tx| {
                for id in &pending {
                    if crate::tasks::consume_bookmark(
                        tx,
                        id,
                        "local",
                        &json!({"decision": "superseded"}),
                        &now,
                    )? {
                        crate::tasks::cancel_task_for_bookmark(tx, id, &now)?;
                    }
                }
                Ok(())
            })?;
            self.drive(&workflow_id)?;
        }
        self.repo_hygiene_proposal(json!({"workflow_id": workflow_id}))
    }

    /// `repo.hygiene.replaced {project_id}`: the person replaced the secrets that were in git.
    /// Clears `secret-tracked-rotate` and checks the repository again.
    pub fn repo_hygiene_replaced(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE repo_hygiene_secrets SET replaced_at = ?2 WHERE project_id = ?1 AND replaced_at IS NULL",
                params![project_id, now],
            )?;
            Ok(())
        })?;
        let mut run = json!({"project_id": project_id, "trigger": "chat-request"});
        for k in ["repo_path", "wait"] {
            if !raw[k].is_null() {
                run[k] = raw[k].clone();
            }
        }
        self.repo_hygiene_run(run, principal)
    }

    /// The default weekly check for a project (`repo-hygiene:<project>`, created once).
    pub fn repo_hygiene_ensure_schedule(&self, project_id: &str, principal: &str) -> Result<()> {
        let schedule_id = format!("{DEFINITION_ID}:{project_id}");
        match self.schedule_create(
            json!({
                "schedule_id": schedule_id,
                "project_id": project_id,
                "definition_id": DEFINITION_ID,
                "trigger": {"kind": "cron", "expr": SCHEDULE_CRON},
                "input": {"input": {"trigger": "schedule"}},
            }),
            principal,
        ) {
            Ok(_) => Ok(()),
            // Already there: a project added again gets its weekly check back.
            Err(e) if e.code == tamma_core::ErrorCode::Conflict => self
                .schedule_resume(json!({"schedule_id": schedule_id}), principal)
                .map(|_| ()),
            Err(e) => Err(e),
        }
    }

    /// The project was removed: its weekly check stops. Runs for it end quietly from now on
    /// (see [`Self::hygiene_folder`]).
    pub fn repo_hygiene_forget(&self, project_id: &str, principal: &str) -> Result<()> {
        let schedule_id = format!("{DEFINITION_ID}:{project_id}");
        match self.schedule_pause(json!({"schedule_id": schedule_id}), principal) {
            Ok(_) => Ok(()),
            Err(e) if e.code == tamma_core::ErrorCode::NotFound => Ok(()),
            Err(e) => Err(e),
        }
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
        if trigger == "project-added" {
            self.repo_hygiene_ensure_schedule(&project_id, principal)?;
        }
        let skipped = |workflow_id: Option<String>| -> Result<Value> {
            let mut out = self.repo_hygiene_status(json!({"project_id": project_id}))?;
            out["skipped"] = json!(true);
            if let Some(id) = workflow_id {
                out["workflow_id"] = json!(id);
            }
            Ok(out)
        };
        if let Some(active) = self.hygiene_active(&project_id)? {
            return skipped(Some(active));
        }
        if let Some((workflow_id, status, _, at)) = self.hygiene_latest(&project_id)? {
            let recent = status == "completed" && self.secs_since(&at) < RECENT_SECS;
            if recent && trigger == "project-opened" {
                return skipped(Some(workflow_id));
            }
        }
        // An unknown or removed project ends quietly: no run, and its folder is not read.
        let repo_path = match raw["repo_path"].as_str() {
            Some(path) => Some(PathBuf::from(path)),
            None => self.hygiene_folder(&project_id)?,
        };
        let Some(repo_path) = repo_path else {
            return skipped(None);
        };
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
        start["repo_path"] = json!(repo_path.to_string_lossy());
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
