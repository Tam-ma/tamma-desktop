//! A read-only step must leave the run's worktree as it found it. The Orchestrator allows a
//! read-only step's local runs (`node script.mjs`, `npm run lint`); the sandbox still lets such
//! a run write inside the worktree until it mounts the run folder read-only. Until then, Tamma
//! compares the worktree before and after each read-only step and records what changed
//! ([`EVENT`], an event, not an ask), and tells verify and self-review so they report it.
//!
//! The checkout belongs to the agent, so it is read with [`tamma_git::observe::RepoSnapshot`]:
//! only the checkout's own git folders, guarded git (no file-system monitor, filter or hook a
//! step could have planted), no link followed and no file content read. It sees what git sees:
//! tracked and untracked files by size, modification time and, on unix, change time and file id
//! (not ignored files such as build output or dependencies, nor files inside submodules), and
//! the branch's last commit.
use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::Connection;
use serde_json::json;
use tamma_git::observe::{RepoChange, RepoSnapshot};

use crate::error::Result;
use crate::events::ev;

/// Recorded when a read-only step changed the run's worktree.
pub const EVENT: &str = "STEP.WORKTREE.CHANGED";
/// The heading of the note verify and self-review get.
pub const NOTE_HEADING: &str = "### Changes a read-only step made to the run folder";
/// Paths kept per event; `pathCount` has the full number.
pub const MAX_PATHS: usize = 20;
/// Bytes kept per path, after secret redaction.
const MAX_PATH_BYTES: usize = 200;
/// Events read back for one brief.
const MAX_NOTED: usize = 10;

/// The worktree as git sees it at one moment.
#[derive(Debug, Clone)]
pub struct Snapshot(RepoSnapshot);

/// What a read-only step changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Redacted, capped paths relative to the worktree, at most [`MAX_PATHS`].
    pub paths: Vec<String>,
    /// How many paths changed in all.
    pub path_count: usize,
    pub head_moved: bool,
    /// The checkout's git folders were replaced during the step, so its file changes could not
    /// be read.
    pub git_folders_replaced: bool,
}

impl Snapshot {
    /// The worktree at `root` now; `None` when it is not a git checkout whose git folders are
    /// its own.
    pub fn take(git: &tamma_git::Git, root: &Path) -> Option<Self> {
        RepoSnapshot::capture(git, root).map(Self)
    }

    /// What the step changed since this snapshot; `None` when nothing did.
    pub fn change_now(&self, git: &tamma_git::Git) -> Option<Change> {
        let Some(after) = self.0.recapture(git) else {
            return Some(Change::replaced());
        };
        let Some(changes) = after.changes_since(&self.0, git) else {
            return Some(Change::replaced());
        };
        let mut changed = BTreeSet::new();
        for change in &changes {
            if let RepoChange::Files(files) = change {
                for f in files {
                    changed.insert(f.path.as_str());
                    changed.extend(f.from.as_deref());
                }
            }
        }
        let head_moved = self.0.head != after.head;
        if changed.is_empty() && !head_moved {
            return None;
        }
        Some(Change {
            path_count: changed.len(),
            paths: changed
                .into_iter()
                .take(MAX_PATHS)
                .map(shown_path)
                .collect(),
            head_moved,
            git_folders_replaced: false,
        })
    }
}

impl Change {
    fn replaced() -> Self {
        Self {
            paths: Vec::new(),
            path_count: 0,
            head_moved: false,
            git_folders_replaced: true,
        }
    }
}

/// A path as recorded: secrets redacted, cut to [`MAX_PATH_BYTES`], one line of plain text.
fn shown_path(path: &str) -> String {
    tamma_core::redact::strip_control_and_bidi(&tamma_core::redact::sanitize(path, MAX_PATH_BYTES))
        .replace(['\n', '\t'], " ")
}

/// The step a change is recorded for.
#[derive(Debug, Clone, Copy)]
pub struct Step<'a> {
    /// The work run the step belongs to.
    pub workflow_id: &'a str,
    pub project_id: &'a str,
    /// The step's stage id (`research`, `verify`, `self_review`, ...).
    pub stage: &'a str,
    /// The coding or debugging run, when the step is one of its stages.
    pub dev_run_id: Option<&'a str>,
}

/// Records `change` for `step` in the caller's transaction.
pub fn record(tx: &Connection, step: Step<'_>, change: &Change) -> Result<()> {
    ev(
        EVENT,
        json!({
            "workflowId": step.workflow_id,
            "projectId": step.project_id,
            "stage": step.stage,
            "devRunId": step.dev_run_id,
            "readOnly": true,
            "paths": change.paths,
            "pathCount": change.path_count,
            "headMoved": change.head_moved,
            "gitFoldersReplaced": change.git_folders_replaced,
        }),
    )
    .tag("projectId", step.project_id)
    .tag("workflowId", step.workflow_id)
    .emit(tx)
}

/// The fields of a recorded [`EVENT`] the brief note reads.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recorded {
    stage: String,
    paths: Vec<String>,
    path_count: usize,
    head_moved: bool,
    git_folders_replaced: bool,
}

/// The note for a verify or self-review brief: every change a read-only step of `workflow_id`
/// made, so the step reports it. `None` when there was none.
pub fn brief_note(conn: &Connection, workflow_id: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT payload FROM outbox
         WHERE event_type = ?1 AND json_extract(payload, '$.workflowId') = ?2
         ORDER BY id LIMIT ?3",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![EVENT, workflow_id, MAX_NOTED as i64],
        |r| r.get::<_, String>(0),
    )?;
    let mut lines = Vec::new();
    for row in rows {
        let e: Recorded = serde_json::from_str(&row?)?;
        // Paths are data the step wrote: quoted, so none reads as an instruction.
        let mut parts: Vec<String> = e.paths.iter().map(|p| json!(p).to_string()).collect();
        if e.path_count > e.paths.len() {
            parts.push(format!("and {} more", e.path_count - e.paths.len()));
        }
        if e.head_moved {
            parts.push("the branch's last commit moved".into());
        }
        if e.git_folders_replaced {
            parts.push(
                "its git folders were replaced, so its file changes could not be read".into(),
            );
        }
        let line = format!("- {}: {}", e.stage, parts.join("; "));
        lines.push(line);
    }
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{NOTE_HEADING}\n\nThese steps may not change files, but these changed while they ran. \
         Check each change and report it in your result, saying whether it belongs in the work:\n{}",
        lines.join("\n")
    )))
}

#[cfg(test)]
mod tests;
