//! `worktree.remove`: rated by what the working copy holds, never by the call's options.
//!
//! * A run that is not finished (running, waiting, stopped halfway) keeps its working copy, at
//!   every level.
//! * Anything saved nowhere else makes it `worktree.remove.dirty`, and the answer names it.
//!   What can't be read counts as unsaved.
//! * One of another project is refused at every level.
//! * The branch and the checkpoints always stay.
//! * It is looked at again right before the removal, with no run able to start: when it changed
//!   since, nothing is removed and it is rated again.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_git::{GitError, RemoveOutcome, Unsaved, Workspace, WorktreeRecord};

use super::git_ops::WorktreeRemoveArgs;
use super::schema::{coded_error, refused_response, resolve_safe_relative_path, RefusalCode};
use super::{as_builtin, OrchToolSpec};
use crate::decision::{DecisionReason, ReasonCode};
use crate::error::Result;
use crate::evidence::OVER;
use crate::service::Workflows;
use crate::tools::{Governed, ToolCaller};

const CLEAN: &str = "worktree.remove.clean";
const DIRTY: &str = "worktree.remove.dirty";

/// A working copy that keeps changing is looked at this often before the call gives up.
const TRIES: usize = 3;

/// The working copy a call names.
#[derive(Debug)]
enum Target {
    Managed(Box<WorktreeRecord>),
    /// One in the project folder that Tamma did not make.
    Other {
        project: PathBuf,
        path: PathBuf,
    },
    /// One of another project.
    OtherProject,
    /// There is nothing to remove.
    Missing(RefusalCode, String),
}

/// Whose working copy it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// A run that is running, waits, or stopped where it can go on.
    ActiveRun,
    FinishedRun,
    Unknown,
}

/// What became of the person's own removal call.
#[derive(Debug)]
pub enum PersonRemoval {
    Removed(RemoveOutcome),
    /// A run that is not finished uses it: nothing was removed, whoever asks.
    RunNotFinished,
    /// Something is only there, or nobody knows whether it is in use: nothing was removed.
    /// The same call with `force` and `seen` set to [`Unsaved::token`] removes it while it
    /// still holds exactly this. One that can't be read has no token, so it always stays.
    Unsaved {
        unsaved: Unsaved,
        owner_known: bool,
    },
}

impl Workflows {
    /// The person's own removal of a managed working copy (Tamma Desktop or the command line,
    /// never an agent or the Orchestrator), by the rules of the tool. `force` counts only with
    /// `seen`, the token of the answer that named what goes. The branch and the checkpoints
    /// stay.
    pub fn worktree_remove_by_person(
        &self,
        ws: &Workspace,
        worktree_id: &str,
        force: bool,
        seen: Option<&str>,
        expected_generation: Option<u64>,
    ) -> tamma_git::Result<PersonRemoval> {
        let target = Target::Managed(Box::new(ws.get(worktree_id)?));
        self.with_runs_held(|c| {
            let Target::Managed(rec) = &target else {
                return Err(GitError::NotFound(format!("worktree {worktree_id}")));
            };
            let owner = self.owner(c, &target);
            if owner == Owner::ActiveRun {
                return Ok(PersonRemoval::RunNotFinished);
            }
            let unsaved = ws.unsaved(rec);
            let asks = !unsaved.is_none() || owner == Owner::Unknown;
            let agreed = force && seen.is_some() && seen == unsaved.token();
            if asks && !agreed {
                return Ok(PersonRemoval::Unsaved {
                    unsaved,
                    owner_known: owner != Owner::Unknown,
                });
            }
            ws.remove_seen(worktree_id, &unsaved, expected_generation)
                .map(PersonRemoval::Removed)
        })
    }

    /// One governed `worktree.remove` call.
    pub(super) fn worktree_remove_call(
        &self,
        caller: &ToolCaller,
        spec: &OrchToolSpec,
        args: &WorktreeRemoveArgs,
    ) -> Result<Value> {
        let target = self.removal_target(caller.project_id(), args)?;
        let force = args.force.unwrap_or(false);
        let mut caller = caller.clone();
        for _ in 0..TRIES {
            if let Some(answer) = self.remove_as_rated(&caller, spec, &target, force)? {
                return Ok(answer);
            }
            // It changed since: a yes to the earlier state is none to this one.
            if let ToolCaller::Person { confirmed, .. } = &mut caller {
                *confirmed = false;
            }
        }
        Err(coded_error(
            RefusalCode::Conflict,
            ErrorCode::Conflict,
            "the working copy keeps changing; nothing was removed",
        ))
    }

    fn removal_target(&self, project_id: &str, args: &WorktreeRemoveArgs) -> Result<Target> {
        let given = |v: &Option<String>| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let Some(ws) = self.config().ports.workspace.clone() else {
            return Ok(Target::Missing(
                RefusalCode::UpstreamUnavailable,
                "managed workspace service is not attached".into(),
            ));
        };
        let project = self.known_project_folder(project_id)?;
        // The person works in the project folder, also when that is a working copy itself.
        let is_project = |path: &Path| {
            let real = |p: &Path| tamma_core::paths::canonicalize(p).unwrap_or(p.to_owned());
            project
                .as_deref()
                .is_some_and(|project| real(project).starts_with(real(path)))
        };
        let project_stays = || {
            Target::Missing(
                RefusalCode::Conflict,
                "that is the project folder itself; it stays".into(),
            )
        };
        if let Some(id) = given(&args.worktree_id) {
            return Ok(match ws.get(&id) {
                Ok(rec) if is_project(&rec.worktree_path) => project_stays(),
                Ok(rec) => self.managed_target(&ws, project_id, rec)?,
                Err(e) => Target::Missing(RefusalCode::Conflict, e.to_string()),
            });
        }
        let Some(project) = project.clone() else {
            return Ok(Target::Missing(
                RefusalCode::NotFound,
                "no project folder is registered for this project".into(),
            ));
        };
        let path =
            match resolve_safe_relative_path(&project, &given(&args.path).unwrap_or_default()) {
                Ok(path) => path,
                Err((code, reason)) => return Ok(Target::Missing(code, reason)),
            };
        if is_project(&path) {
            return Ok(project_stays());
        }
        if let Some(rec) = ws.managed_at(&path) {
            return self.managed_target(&ws, project_id, rec);
        }
        Ok(match ws.is_linked_worktree(&project, &path) {
            Ok(true) => Target::Other { project, path },
            Ok(false) => Target::Missing(
                RefusalCode::NotFound,
                "that path is no working copy of this project".into(),
            ),
            Err(e) => Target::Missing(RefusalCode::CommandFailed, e.to_string()),
        })
    }

    fn managed_target(
        &self,
        ws: &Workspace,
        project_id: &str,
        rec: WorktreeRecord,
    ) -> Result<Target> {
        Ok(if self.is_of_project(ws, project_id, &rec)? {
            Target::Managed(Box::new(rec))
        } else {
            Target::OtherProject
        })
    }

    /// Whether `rec` is `project_id`'s: its run's, or for a run not stored here, one of a
    /// repository the project tracks.
    fn is_of_project(
        &self,
        ws: &Workspace,
        project_id: &str,
        rec: &WorktreeRecord,
    ) -> Result<bool> {
        let of_run = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id FROM workflows WHERE workflow_id = ?1
                 UNION ALL SELECT project_id FROM dev_runs WHERE run_id = ?1 LIMIT 1",
                [&rec.workflow_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })?;
        if let Some(of_run) = of_run.filter(|p| !p.is_empty()) {
            return Ok(of_run == project_id);
        }
        Ok(self.project_repos(project_id)?.iter().any(|repo| {
            ws.list(Some(repo))
                .is_ok_and(|all| all.iter().any(|r| r.worktree_id == rec.worktree_id))
        }))
    }

    /// Rates the removal by what `target` holds now, and removes it when that is allowed.
    /// `None`: it changed in between, and nothing was removed.
    fn remove_as_rated(
        &self,
        caller: &ToolCaller,
        spec: &OrchToolSpec,
        target: &Target,
        force: bool,
    ) -> Result<Option<Value>> {
        let ws = self.config().ports.workspace.clone();
        let (unsaved, owner) = match (&ws, target) {
            (Some(ws), Target::Managed(rec)) => {
                (ws.unsaved(rec), self.read(|c| Ok(self.owner(c, target)))?)
            }
            (Some(ws), Target::Other { path, .. }) => (
                ws.unsaved_at(path),
                self.read(|c| Ok(self.owner(c, target)))?,
            ),
            // Nothing is there to lose: the call only says so.
            _ => (Unsaved::default(), Owner::FinishedRun),
        };
        let asks = !unsaved.is_none() || owner == Owner::Unknown;
        let refuse = if matches!(target, Target::OtherProject) {
            Some(ReasonCode::OutsideProject)
        } else if owner == Owner::ActiveRun {
            Some(ReasonCode::RunNotFinished)
        } else {
            None
        };
        let action_id = if asks || refuse.is_some() {
            DIRTY
        } else {
            CLEAN
        };
        let builtin = as_builtin(spec, action_id);
        let (mut req, dial) = self.tool_request(caller.project_id(), &builtin, None)?;
        if let Some(reason) = refuse {
            req.action.primary = req
                .action
                .primary
                .with_refused(true, Some(DecisionReason::new(reason)));
        }
        let (mut base, decision_id) = match self.govern_tool_call(caller, &builtin, &req, dial)? {
            Governed::Proceed { base, decision_id } => (base, decision_id),
            Governed::Stop(mut answer) => {
                if answer["status"] == "needs_you" {
                    // An event may carry the fixed sentence; the other one names files.
                    answer["event_message"] =
                        json!("The working copy stays; only the person can remove it.");
                    answer["message"] = json!(stays(target, &unsaved, owner));
                }
                return Ok(Some(answer));
            }
        };
        let refused = |code: RefusalCode, reason: String| {
            Ok(Some(refused_response(
                spec.name,
                action_id,
                &decision_id,
                code,
                reason,
                None,
            )))
        };
        // Nobody saw what is in one that can't be read, so nobody can agree to lose it.
        if unsaved.unreadable {
            return refused(
                RefusalCode::Conflict,
                "Tamma can't read this working copy, so it can't say what would be lost; nothing was removed. The person looks at its folder first, then removes it with `git worktree remove --force`.".into(),
            );
        }
        // Without `force`, only the person's own yes takes work with it.
        let person_agreed = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        if unsaved.takes_work() && !force && !person_agreed {
            return refused(
                RefusalCode::Conflict,
                "the working copy has unsaved work; nothing was removed".into(),
            );
        }
        let removed = match (&ws, target) {
            (_, Target::Missing(code, reason)) => return refused(*code, reason.clone()),
            (Some(ws), _) => self.remove_held(ws, target, &unsaved, owner),
            (None, _) => return refused(RefusalCode::UpstreamUnavailable, String::new()),
        };
        match removed {
            Ok(result) => {
                self.tool_event(caller, &builtin, json!({"group": spec.group.as_str()}))?;
                base["status"] = json!("completed");
                base["result"] = result;
                Ok(Some(base))
            }
            Err(GitError::ChangedSince) => Ok(None),
            Err(e) => refused(
                RefusalCode::Conflict,
                tamma_core::redact::sanitize(&e.to_string(), 1_000),
            ),
        }
    }

    /// Removes `target` as it was rated, with no run able to start until it is gone.
    fn remove_held(
        &self,
        ws: &Workspace,
        target: &Target,
        unsaved: &Unsaved,
        owner: Owner,
    ) -> tamma_git::Result<Value> {
        self.with_runs_held(|c| {
            // A run may have taken it up since.
            if self.owner(c, target) != owner {
                return Err(GitError::ChangedSince);
            }
            remove(ws, target, unsaved)
        })
    }

    /// Whose `target` is, from the runs stored in `c`. A run is finished only when it is over
    /// and can't go on from where it is.
    fn owner(&self, c: &Connection, target: &Target) -> Owner {
        let (run, path) = match target {
            Target::Managed(rec) => (rec.workflow_id.as_str(), &rec.worktree_path),
            Target::Other { path, .. } => ("", path),
            Target::OtherProject | Target::Missing(..) => return Owner::FinishedRun,
        };
        let path = path.to_string_lossy();
        let read = || -> rusqlite::Result<(Option<bool>, u64, u64)> {
            // Lock order: the database, then `driving` (see `running_workflow_count`).
            let over = c
                .query_row(
                    &format!("SELECT {OVER} FROM workflows WHERE workflow_id = ?1"),
                    [run],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?;
            let (open, all) = c.query_row(
                "SELECT COALESCE(SUM(phase <> 'done'), 0), COUNT(*) FROM dev_runs
                 WHERE (?1 <> '' AND ?1 IN (run_id, workflow_id, work_workflow_id))
                    OR run_id IN (SELECT run_id FROM dev_run_data WHERE worktree = ?2)",
                [run, path.as_ref()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((over, open, all))
        };
        match read() {
            Ok((Some(false), _, _)) => Owner::ActiveRun,
            Ok((_, open, _)) if open > 0 => Owner::ActiveRun,
            _ if !run.is_empty() && self.is_driving_run(c, run) => Owner::ActiveRun,
            Ok((over, _, all)) if over.is_some() || all > 0 => Owner::FinishedRun,
            _ => Owner::Unknown,
        }
    }
}

fn remove(ws: &Workspace, target: &Target, seen: &Unsaved) -> tamma_git::Result<Value> {
    match target {
        Target::Managed(rec) => {
            let out = ws.remove_seen(&rec.worktree_id, seen, None)?;
            Ok(json!({
                "worktree_id": out.worktree_id,
                "removed": true,
                "branch_kept": out.branch_retained,
            }))
        }
        Target::Other { project, path } => {
            ws.remove_unmanaged(project, path, seen)?;
            Ok(json!({
                "path": path.strip_prefix(project).unwrap_or(path),
                "removed": true,
            }))
        }
        Target::OtherProject => Err(GitError::NotFound("worktree".into())),
        Target::Missing(_, reason) => Err(GitError::NotFound(reason.clone())),
    }
}

/// Why the working copy stays, what is only there, and where the person removes it. There is no
/// way to say yes to this in chat, so it asks for none.
fn stays(target: &Target, unsaved: &Unsaved, owner: Owner) -> String {
    let many = |n: u64, one: &str, more: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {more}")),
    };
    let mut only_here: Vec<String> = [
        many(
            unsaved.files,
            "file with unsaved changes",
            "files with unsaved changes",
        ),
        many(
            unsaved.loose_commits,
            "commit that is on no branch",
            "commits that are on no branch",
        ),
        many(
            unsaved.repositories,
            "repository inside it",
            "repositories inside it",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    // Storage removes a working copy only once none of these are left.
    let first = !only_here.is_empty();
    if !unsaved.ignored.is_empty() {
        only_here.push(format!(
            "what Git ignores there: {}",
            tamma_git::nested::names(&unsaved.ignored)
        ));
    }
    let mut text = String::from("This working copy stays.");
    text.push_str(if unsaved.unreadable {
        " Tamma can't read it, so it can't say what would be lost."
    } else {
        " Tamma doesn't remove it at this automation level, and a yes in chat doesn't change that."
    });
    if !only_here.is_empty() {
        text.push_str(&format!(" Only there: {}.", only_here.join("; ")));
    }
    match unsaved.commits.saturating_sub(unsaved.loose_commits) {
        0 => {}
        1 => text.push_str(" 1 commit is only on its own branch."),
        n => text.push_str(&format!(" {n} commits are only on its own branch.")),
    }
    if owner == Owner::Unknown {
        text.push_str(" Tamma can't tell whether something still uses it.");
    }
    text.push_str(match (target, owner) {
        (Target::Managed(_), Owner::FinishedRun) if unsaved.unreadable => {
            " Look at its folder first, then remove it yourself with `git worktree remove --force`. Its branch stays."
        }
        (Target::Managed(_), Owner::FinishedRun) if first => {
            " Save or delete that first; then you can remove it in Settings → Storage → Worktrees. Its branch and its checkpoints stay."
        }
        (Target::Managed(_), Owner::FinishedRun) => {
            " You can remove it in Settings → Storage → Worktrees. Its branch and its checkpoints stay."
        }
        _ => " You can remove it yourself with `git worktree remove`. Its branch stays.",
    });
    text
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// It was rated when its run was over; the run goes on before the removal.
    #[test]
    fn a_run_that_goes_on_after_the_rating_keeps_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        let ws = Workspace::open(tamma_git::WorkspaceConfig::new(base.join("copies"))).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@example.invalid"],
            &["commit", "-q", "--allow-empty", "--no-verify", "-m", "init"],
        ] {
            ws.git().cmd(&repo).args(args).run().unwrap();
        }
        let rec = ws
            .create(&tamma_git::CreateRequest {
                repo_path: repo,
                workflow_id: "wf-1".into(),
                base_ref: "main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        let wf = Workflows::open(
            crate::WorkflowsConfig::new(
                base.join("workflows"),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            crate::events::null_sink(),
        )
        .unwrap();
        let store = |status: &str| {
            wf.with_runs_held(|c| {
                c.execute(
                    "INSERT OR REPLACE INTO workflows (workflow_id, definition_id,
                        definition_version, issue_id, project_id, correlation_id, status,
                        stage_index, generation, dry_run, params, graph, accepted, outputs,
                        created_at, updated_at)
                     VALUES ('wf-1', 'adl.plan', 1, 'I-1', 'proj', 'c-1', ?1, 0, 0, 0, '{}',
                        '[]', '{}', '{}', '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z')",
                    [status],
                )
                .unwrap()
            })
        };
        let target = Target::Managed(Box::new(rec.clone()));
        let unsaved = ws.unsaved(&rec);
        store("running");
        let err = wf
            .remove_held(&ws, &target, &unsaved, Owner::FinishedRun)
            .unwrap_err();
        assert!(matches!(err, GitError::ChangedSince), "{err:?}");
        assert!(rec.worktree_path.exists());

        store("completed");
        wf.remove_held(&ws, &target, &unsaved, Owner::FinishedRun)
            .unwrap();
        assert!(!rec.worktree_path.exists());
    }
}
