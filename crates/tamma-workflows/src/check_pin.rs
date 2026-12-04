//! Pins a project's own checks at a commit (#244), so a check runs without asking only while
//! what it runs matches the base branch, never the working tree an agent can edit.
use std::path::Path;

use tamma_providers::project_checks::ProjectChecks;

/// The project checks as they are at `oid`, read from Git in `cwd` (any checkout of the
/// repository). `None` when the commit cannot be read: then no check runs without asking.
pub(crate) fn at_commit(git: &tamma_git::Git, cwd: &Path, oid: &str) -> Option<ProjectChecks> {
    let listing = git
        .cmd(cwd)
        .args(["ls-tree", "-r", "-z", "--full-tree", oid])
        .run_allow_fail()
        .ok()
        .filter(|out| out.success())?;
    // `<mode> <type> <object>\t<path>`. A link is pinned as content no working-tree file (or
    // link) can match, so a check that depends on one always asks.
    let mut links = std::collections::BTreeSet::new();
    let mut paths = Vec::new();
    for entry in listing.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry).ok()?;
        let (meta, path) = entry.split_once('\t')?;
        if !ProjectChecks::tracks(path) {
            continue;
        }
        match meta.split(' ').next() {
            Some("100644" | "100755") => {}
            Some("120000") => {
                links.insert(path.to_owned());
            }
            // A submodule or anything else where a tracked file belongs cannot be pinned.
            _ => return None,
        }
        paths.push(path.to_owned());
    }
    let mut pin = ProjectChecks::from_files(paths, |path| {
        if links.contains(path) {
            return Some(format!("\0link at the base commit:{path}").into_bytes());
        }
        git.cmd(cwd)
            .args(["cat-file", "blob", &format!("{oid}:{path}")])
            .run_allow_fail()
            .ok()
            .filter(|out| out.success())
            .map(|out| out.stdout)
    })?;
    pin.base_oid = Some(oid.to_owned());
    Some(pin)
}

/// True when `cwd` is on `base_oid` with no staged, unstaged, or untracked non-ignored changes.
/// Fail-closed: any Git error returns `false`.
pub(crate) fn is_clean_at_base(git: &tamma_git::Git, cwd: &Path, base_oid: &str) -> bool {
    let Ok(Some(head)) = git.head(cwd) else {
        return false;
    };
    if head != base_oid {
        return false;
    }
    git.cmd(cwd)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignored=no",
        ])
        .run_allow_fail()
        .ok()
        .is_some_and(|out| out.success() && out.stdout.is_empty())
}

/// The checks pinned at the run's base commit, for its stage turns.
pub(crate) fn for_run(
    ws: &tamma_git::Workspace,
    record: &tamma_git::WorktreeRecord,
) -> Option<ProjectChecks> {
    at_commit(ws.git(), &record.worktree_path, &record.resolved_base_oid)
}

/// The checks pinned at a checkout's `HEAD` (the Orchestrator's own checkout).
pub(crate) fn at_head(git: &tamma_git::Git, checkout: &Path) -> Option<ProjectChecks> {
    let head = git.head(checkout).ok()??;
    at_commit(git, checkout, &head)
}
