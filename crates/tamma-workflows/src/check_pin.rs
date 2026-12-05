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

/// Verifies `cwd` is clean at `base_oid` (checking for unsafe Git clean/process/smudge filters
/// BEFORE `git status`, rejecting `assume-unchanged`/`skip-worktree` index flags, and verifying
/// zero tracked/untracked modifications) and returns the baseline fingerprint of any pre-existing
/// gitignored entries. Fail-closed: any error or dirty state returns `None`.
pub(crate) fn clean_ignored_baseline(
    cwd: &Path,
    base_oid: &str,
) -> Option<std::collections::BTreeMap<String, String>> {
    tamma_providers::project_checks::capture_clean_ignored_baseline(cwd, base_oid)
}

/// Captures the sealed implementation checkout state (`head`, `index_tree`, reviewed commit, and
/// gitignored baseline) so a read-only diff review may run base-pinned project checks only while
/// the worktree still matches the exact sealed state.
pub(crate) fn reviewed_checkout(
    cwd: &Path,
    commit: &str,
    head: &str,
    index_tree: &str,
) -> Option<tamma_providers::project_checks::ReviewedCheckout> {
    tamma_providers::project_checks::ReviewedCheckout::capture(cwd, commit, head, index_tree)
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
