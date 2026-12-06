//! A read-only step must leave the run's worktree as it found it. The Orchestrator allows a
//! read-only step's local runs (`node script.mjs`, `npm run lint`); the sandbox still lets such
//! a run write inside the worktree until it mounts the run folder read-only. Until then, Tamma
//! diffs the worktree around each read-only step and records what changed
//! ([`EVENT`], an event, not an ask), and tells verify and self-review so they report it.
//!
//! The diff covers what git sees: tracked and untracked files, not ignored ones (build output,
//! dependencies), and whether `HEAD` moved.
use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};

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
/// Files larger than this are compared by size and modification time, not content.
const MAX_HASHED_BYTES: u64 = 8 << 20;
/// Events read back for one brief.
const MAX_NOTED: usize = 10;

/// What git sees of a worktree: `HEAD` and every changed or untracked file's fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    head: Option<String>,
    files: BTreeMap<String, String>,
}

/// What a read-only step changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Redacted, capped paths relative to the worktree, at most [`MAX_PATHS`].
    pub paths: Vec<String>,
    /// How many paths changed in all.
    pub path_count: usize,
    pub head_moved: bool,
}

impl Snapshot {
    /// The worktree at `root` as git sees it now; `None` when it is not a git checkout.
    pub fn take(git: &tamma_git::Git, root: &Path) -> Option<Self> {
        let status = git
            .cmd(root)
            .args([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
            ])
            .run()
            .ok()?;
        let head = git
            .cmd(root)
            .args(["rev-parse", "--verify", "-q", "HEAD"])
            .run()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|h| !h.is_empty());
        let files = status
            .stdout
            .split(|b| *b == 0)
            .filter(|entry| entry.len() > 3)
            .map(|entry| {
                let rel = String::from_utf8_lossy(&entry[3..]).into_owned();
                let print = fingerprint(&root.join(&rel));
                (rel, print)
            })
            .collect();
        Some(Self { head, files })
    }

    /// What changed between `self` (before the step) and `after`; `None` when nothing did.
    pub fn change_to(&self, after: &Self) -> Option<Change> {
        let mut changed: Vec<&String> = self
            .files
            .keys()
            .chain(after.files.keys())
            .filter(|p| self.files.get(*p) != after.files.get(*p))
            .collect();
        changed.sort();
        changed.dedup();
        let head_moved = self.head != after.head;
        if changed.is_empty() && !head_moved {
            return None;
        }
        Some(Change {
            path_count: changed.len(),
            paths: changed
                .into_iter()
                .take(MAX_PATHS)
                .map(|p| {
                    tamma_core::redact::strip_control_and_bidi(&tamma_core::redact::sanitize(
                        p,
                        MAX_PATH_BYTES,
                    ))
                })
                .collect(),
            head_moved,
        })
    }
}

/// A file's content hash, or its size and modification time when it is large; "missing" when
/// it is gone (a deletion git lists).
fn fingerprint(path: &Path) -> String {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return "missing".into();
    };
    if meta.is_file() && meta.len() <= MAX_HASHED_BYTES {
        if let Ok(bytes) = std::fs::read(path) {
            return hex::encode(Sha256::digest(&bytes));
        }
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("{}:{modified}", meta.len())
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
        let mut line = format!("- {}: {}", e.stage, e.paths.join(", "));
        if e.path_count > e.paths.len() {
            line.push_str(&format!(" (and {} more)", e.path_count - e.paths.len()));
        }
        if e.head_moved {
            line.push_str(if e.paths.is_empty() {
                "the branch's last commit moved"
            } else {
                "; the branch's last commit moved"
            });
        }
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
