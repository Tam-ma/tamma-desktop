//! Turn attribution.
//!
//! A turn's authored content is the ordered list of **segments** between observed states:
//!
//! ```text
//! before ──seg0──▶ pre₀ ┄incoming┄▶ post₀ ──seg1──▶ pre₁ ┄incoming┄▶ post₁ ──seg2──▶ after
//! ```
//!
//! Incoming transitions (`pre → post`) are recorded but never shown as turn edits, so a pulled
//! file that the turn never touched disappears from the diff, while an agent edit before or
//! after the integration stays in its own segment.
//!
//! When HEAD moves between observations without a managed integration, attribution becomes
//! **uncertain** — unless every new commit is local-only (not reachable from any remote-tracking
//! branch, tag or other local branch), which is how the agent's own commits look.

use serde::{Deserialize, Serialize};

use crate::checkpoint::{Snapshot, TurnCheckpoint};
use crate::error::Result;
use crate::registry::WorktreeRecord;
use crate::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionStatus {
    /// Every base transition inside the turn was observed.
    Clean,
    /// Some transition could not be attributed; the diff is shown with this warning.
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub status: AttributionStatus,
    pub reasons: Vec<String>,
}

impl Attribution {
    pub fn clean() -> Self {
        Attribution {
            status: AttributionStatus::Clean,
            reasons: Vec::new(),
        }
    }

    pub fn add_reason(&mut self, reason: impl Into<String>) {
        self.status = AttributionStatus::Uncertain;
        self.reasons.push(reason.into());
    }

    pub fn is_clean(&self) -> bool {
        self.status == AttributionStatus::Clean
    }
}

/// An authored segment between two snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub index: usize,
    pub from_commit: String,
    pub to_commit: String,
}

/// The authored segments of a turn. An open turn ends at its last observed state.
pub fn segments(cp: &TurnCheckpoint) -> Vec<Segment> {
    let mut points: Vec<(&Snapshot, &Snapshot)> = Vec::new();
    let mut start = &cp.before;
    for b in &cp.boundaries {
        points.push((start, &b.pre));
        start = &b.post;
    }
    if let Some(after) = &cp.after {
        points.push((start, after));
    }
    points
        .into_iter()
        .enumerate()
        .filter(|(_, (a, b))| a.tree != b.tree)
        .map(|(index, (a, b))| Segment {
            index,
            from_commit: a.commit.clone(),
            to_commit: b.commit.clone(),
        })
        .collect()
}

/// Records uncertainty when HEAD moved from `expected` to `actual` outside a managed
/// integration and the move cannot be explained as local-only commits.
pub(crate) fn check_transition(
    ws: &Workspace,
    rec: &WorktreeRecord,
    expected: Option<&str>,
    actual: Option<&str>,
    at: &str,
    attribution: &mut Attribution,
) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    let wt = &rec.worktree_path;
    let (Some(old), Some(new)) = (expected, actual) else {
        attribution.add_reason(format!(
            "HEAD changed from {expected:?} to {actual:?} before {at} without a managed integration"
        ));
        return Ok(());
    };
    if !ws.git().is_ancestor(wt, old, new)? {
        attribution.add_reason(format!(
            "HEAD was rewritten from {old} to {new} before {at} without a managed integration"
        ));
        return Ok(());
    }
    let range = format!("{old}..{new}");
    let total = count(ws, wt, &[range.as_str()])?;
    let mut args = vec![range.as_str(), "--not"];
    let exclude;
    if let Some(branch) = &rec.branch {
        exclude = format!("--exclude={}", branch.trim_start_matches("refs/heads/"));
        args.push(exclude.as_str());
    }
    args.extend(["--branches", "--remotes", "--tags"]);
    let local_only = count(ws, wt, &args)?;
    if local_only != total {
        attribution.add_reason(format!(
            "HEAD advanced from {old} to {new} before {at} with {} commit(s) from other refs and no managed integration",
            total - local_only
        ));
    }
    Ok(())
}

fn count(ws: &Workspace, wt: &std::path::Path, args: &[&str]) -> Result<u64> {
    let out = ws
        .git()
        .cmd(wt)
        .args(["rev-list", "--count"])
        .args(args)
        .run()?;
    Ok(out.text().parse().unwrap_or(0))
}
