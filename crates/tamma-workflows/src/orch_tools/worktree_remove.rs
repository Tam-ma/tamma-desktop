//! `worktree.remove`: rated by what the working copy holds, never by the call's options.
//!
//! * A run that is not finished (running, waiting, stopped halfway) keeps its working copy, at
//!   every level.
//! * Anything saved nowhere else makes it `worktree.remove.dirty`, and the question names it.
//!   What can't be read counts as unsaved.
//! * The branch and the checkpoints always stay.
//! * It is looked at again right before the removal, with no run able to start: when it changed
//!   since, nothing is removed and it is rated again.

use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_git::{GitError, Unsaved, Workspace, WorktreeRecord};

use super::git_ops::WorktreeRemoveArgs;
use super::schema::{coded_error, refused_response, resolve_safe_relative_path, RefusalCode};
use super::{as_builtin, OrchToolSpec};
use crate::decision::{DecisionReason, ReasonCode};
use crate::error::Result;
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

impl Workflows {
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
        if let Some(id) = given(&args.worktree_id) {
            return Ok(match ws.get(&id) {
                Ok(rec) => Target::Managed(Box::new(rec)),
                Err(e) => Target::Missing(RefusalCode::Conflict, e.to_string()),
            });
        }
        let Some(project) = self.known_project_folder(project_id)? else {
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
        if let Some(rec) = ws.managed_at(&path) {
            return Ok(Target::Managed(Box::new(rec)));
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
        let action_id = if asks || owner == Owner::ActiveRun {
            DIRTY
        } else {
            CLEAN
        };
        let builtin = as_builtin(spec, action_id);
        let (mut req, dial) = self.tool_request(caller.project_id(), &builtin, None)?;
        if owner == Owner::ActiveRun {
            req.action.primary = req
                .action
                .primary
                .with_refused(true, Some(DecisionReason::new(ReasonCode::RunNotFinished)));
        }
        let (mut base, decision_id) = match self.govern_tool_call(caller, &builtin, &req, dial)? {
            Governed::Proceed { base, decision_id } => (base, decision_id),
            Governed::Stop(mut answer) => {
                if answer["status"] == "needs_you" {
                    // The fixed sentence is what an event may carry; the question names files.
                    answer["event_message"] = answer["message"].take();
                    answer["message"] = json!(question(target, &unsaved, owner));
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
        // Without `force`, only the person's own yes takes files with it.
        let person_agreed = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        let takes_files = unsaved.files > 0 || unsaved.repositories > 0 || unsaved.unreadable;
        if takes_files && !force && !person_agreed {
            return refused(
                RefusalCode::Conflict,
                "the working copy has unsaved work; nothing was removed".into(),
            );
        }
        let removed = match (&ws, target) {
            (_, Target::Missing(code, reason)) => return refused(*code, reason.clone()),
            (Some(ws), _) => self.with_runs_held(|c| {
                // A run may have taken it up since.
                if self.owner(c, target) != owner {
                    return Err(GitError::ChangedSince);
                }
                remove(ws, target, &unsaved)
            }),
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

    /// Whose `target` is, from the runs stored in `c`. A run is finished only when it is over
    /// and can't go on from where it is.
    fn owner(&self, c: &Connection, target: &Target) -> Owner {
        let (run, path) = match target {
            Target::Managed(rec) => (rec.workflow_id.as_str(), &rec.worktree_path),
            Target::Other { path, .. } => ("", path),
            Target::Missing(..) => return Owner::FinishedRun,
        };
        let path = path.to_string_lossy();
        let read = || -> rusqlite::Result<(Option<bool>, u64, u64)> {
            // Lock order: the database, then `driving` (see `running_workflow_count`).
            let over = c
                .query_row(
                    "SELECT status IN ('completed', 'cancelled', 'rejected', 'dry_run_completed')
                        AND COALESCE(json_extract(outputs, '$.completion_check.verdict'), '')
                            NOT IN ('not_finished', 'ready_to_merge')
                     FROM workflows WHERE workflow_id = ?1",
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
            let out = ws.remove_seen(&rec.worktree_id, seen)?;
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
        Target::Missing(_, reason) => Err(GitError::NotFound(reason.clone())),
    }
}

/// What the person is asked: what goes with the working copy, and what stays.
fn question(target: &Target, unsaved: &Unsaved, owner: Owner) -> String {
    let many = |n: u64, one: &str, more: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {more}")),
    };
    let mut lost: Vec<String> = [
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
    if !unsaved.ignored.is_empty() {
        lost.push(format!(
            "what Git ignores there: {}",
            tamma_git::nested::names(&unsaved.ignored)
        ));
    }
    let mut text = String::from("Remove this working copy?");
    if unsaved.unreadable {
        text.push_str(" Tamma can't read it, so it can't say what would be lost.");
    }
    if !lost.is_empty() {
        text.push_str(&format!(" This would be lost: {}.", lost.join("; ")));
    }
    let kept = unsaved.commits.saturating_sub(unsaved.loose_commits);
    match kept {
        0 => {}
        1 => text.push_str(" 1 commit is only on its own branch."),
        n => text.push_str(&format!(" {n} commits are only on its own branch.")),
    }
    if owner == Owner::Unknown {
        text.push_str(" Tamma can't tell whether something still uses it.");
    }
    text.push_str(match target {
        Target::Managed(_) => " Its branch and its checkpoints stay.",
        _ => " Its branch stays.",
    });
    text
}
