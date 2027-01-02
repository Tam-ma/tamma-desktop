//! Repositories nested in a checkout (gitlinks: submodules, or just `git init n && git add n`).
//!
//! A nested repository has settings of its own, which an agent can write. For a plain `diff`,
//! `status` or `add` of the outer checkout, git runs `git status` inside each nested repository,
//! and that runs the filter drivers its settings name: switching off the outer checkout's
//! drivers does not reach them. `--ignore-submodules=dirty` stops it, and still reports a
//! nested repository whose commit changed. Only the command-line option does: the checkout's
//! own `.gitmodules` and `submodule.<name>.ignore` beat `-c diff.ignoreSubmodules`.
//!
//! * The runner adds the option to every command that takes it ([`option_position`]).
//! * `git add` does not take it: [`stage`] leaves the nested repositories out of its paths and
//!   stages their commits with `update-index`, which never looks inside.
//! * What changed inside is asked with the nested repository's own programs switched off
//!   ([`changed`]), for a caller that must not lose or overlook it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::{GitError, Result};
use crate::runner::{rel_path, split_nul, Git};

/// Reports a nested repository's changed commit, and never starts git inside it.
pub(crate) const OPTION: &str = "--ignore-submodules=dirty";

/// Commands that would start `git status` inside nested repositories and take [`OPTION`].
const READS: &[&str] = &["diff", "diff-files", "diff-index", "status"];

/// Where [`OPTION`] goes in `args`, whose git command is at `command`: after every other option
/// (the last one wins), so before `--`. `None` when the command needs none, or ignores nested
/// repositories altogether (`--ignore-submodules=all`).
pub(crate) fn option_position(args: &[OsString], command: usize) -> Option<usize> {
    if !READS.iter().any(|r| args[command] == *r) {
        return None;
    }
    let end = args[command..]
        .iter()
        .position(|a| a == "--" || a == "--end-of-options")
        .map_or(args.len(), |at| command + at);
    let all = args[command..end]
        .iter()
        .any(|a| a == "--ignore-submodules=all");
    (!all).then_some(end)
}

/// What [`stage`] stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Changed and deleted tracked files (`git add --update`).
    Tracked,
    /// Those and every untracked file that isn't ignored (`git add -A`).
    All,
}

/// Stages exactly what `git add` does, into `index` (`None`: the checkout's own), without
/// starting git inside a nested repository.
///
/// `git add` does the staging itself, so filters, line endings, sparse checkouts, modes and
/// names behave as they do for anyone. Only the tracked nested repositories are kept out of it;
/// `update-index` stages those, and reads nothing of them but their current commit. (Adding a
/// new one is safe as it is: git only looks inside one it tracks.) When this fails, `index` may
/// hold part of the changes.
pub fn stage(git: &Git, checkout: &Path, index: Option<&Path>, what: Stage) -> Result<()> {
    let cmd = || match index {
        Some(index) => git.cmd(checkout).index_file(index),
        None => git.cmd(checkout),
    };
    let mut links = gitlinks(
        &cmd()
            // Without it, git forgets which entries a sparse checkout leaves out when their
            // folders exist.
            .args(["-c", "sparse.expectFilesOutsideOfPatterns=true"])
            .args(LIST)
            .run()?
            .stdout,
    )?;
    if links.is_empty() {
        let add: &[&str] = match what {
            Stage::Tracked => &["add", "--update"],
            Stage::All => &["add", "-A", "--", "."],
        };
        cmd().args(add).run()?;
        return Ok(());
    }

    // A folder above it became a symlink: to git it is deleted (so `git add` looks at nothing in
    // it), and it can't be named in a path.
    links.retain(|l| !beyond_symlink(checkout, &l.path));

    // Those that changed, listed before `git add` runs. `git add` stages nothing a sparse
    // checkout leaves out.
    let changed = cmd()
        .args(["diff-files", "--name-only", "-z"])
        .run()?
        .stdout;
    let changed = nul_list(
        split_nul(&changed).filter(|name| links.iter().any(|l| !l.left_out && l.path == *name)),
    );

    let excluded: Vec<Vec<u8>> = links
        .iter()
        .map(|l| [&b":(top,exclude,literal)"[..], &l.path[..]].concat())
        .collect();
    let paths = std::iter::once(&b":(top)"[..]).chain(excluded.iter().map(|e| &e[..]));
    cmd()
        .arg("add")
        .arg(match what {
            Stage::Tracked => "--update",
            Stage::All => "-A",
        })
        .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
        .env("GIT_LITERAL_PATHSPECS", "0")
        .stdin(nul_list(paths))
        .run()?;
    if !changed.is_empty() {
        cmd()
            .args(["update-index", "-z", "--remove", "--stdin"])
            .stdin(changed)
            .run()?;
    }
    Ok(())
}

/// Maximum number of paths accepted by [`stage_paths`] in a single commit request.
pub const MAX_STAGE_PATHS: usize = 512;
/// Maximum byte length of a single path accepted by [`stage_paths`].
pub const MAX_STAGE_PATH_BYTES: usize = 4096;

const MAX_DIR_SCAN_DEPTH: usize = 64;
const MAX_DIR_SCAN_ENTRIES: usize = 10_000;

fn is_dot_git_segment(seg: &str) -> bool {
    seg.trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

/// Validates that a symlink at `link_path` (inside canonical `canon_root`) does not point
/// outside `canon_root` or into `.git`.
fn validate_symlink_within(canon_root: &Path, link_path: &Path) -> Result<()> {
    let target = std::fs::read_link(link_path)?;
    if target.is_absolute() {
        return Err(GitError::Conflict("symlink target escapes checkout".into()));
    }
    let parent = link_path
        .parent()
        .and_then(|p| p.strip_prefix(canon_root).ok())
        .ok_or_else(|| GitError::Conflict("symlink parent outside checkout".into()))?;
    let mut parts: Vec<OsString> = parent
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();
    for comp in target.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(GitError::Conflict("symlink target escapes checkout".into()));
                }
            }
            Component::Normal(seg) => {
                if seg.to_str().is_none_or(is_dot_git_segment) {
                    return Err(GitError::Conflict("symlink target references .git".into()));
                }
                parts.push(seg.to_os_string());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::Conflict("symlink target escapes checkout".into()));
            }
        }
    }
    let mut resolved = canon_root.to_path_buf();
    for p in &parts {
        resolved.push(p);
    }
    // If the destination exists, canonicalize it too so chained symlinks cannot escape.
    if let Ok(canon_target) = std::fs::canonicalize(&resolved) {
        if !canon_target.starts_with(canon_root) {
            return Err(GitError::Conflict("symlink target escapes checkout".into()));
        }
        if let Ok(rel) = canon_target.strip_prefix(canon_root) {
            if rel.components().any(|c| match c {
                Component::Normal(s) => s.to_str().is_none_or(is_dot_git_segment),
                _ => false,
            }) {
                return Err(GitError::Conflict("symlink target references .git".into()));
            }
        }
    }
    Ok(())
}

/// Scans a directory inside `canon_root` without following symlinks, refusing nested `.git`
/// repositories and symlinks that point outside `canon_root` or into `.git`.
fn scan_dir_safe(
    canon_root: &Path,
    dir: &Path,
    depth: usize,
    entries_seen: &mut usize,
) -> Result<()> {
    if depth > MAX_DIR_SCAN_DEPTH {
        return Err(GitError::Conflict(
            "directory nesting depth exceeded".into(),
        ));
    }
    let not_there = [ErrorKind::NotFound, ErrorKind::NotADirectory];
    if !std::fs::symlink_metadata(dir.join(".git")).is_err_and(|e| not_there.contains(&e.kind())) {
        return Err(GitError::Conflict(
            "path contains a nested git repository".into(),
        ));
    }
    for entry in std::fs::read_dir(dir)? {
        *entries_seen += 1;
        if *entries_seen > MAX_DIR_SCAN_ENTRIES {
            return Err(GitError::Conflict("directory entry limit exceeded".into()));
        }
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(is_dot_git_segment) {
            return Err(GitError::Conflict(
                "path contains a nested git repository".into(),
            ));
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            validate_symlink_within(canon_root, &path)?;
        } else if meta.is_dir() {
            scan_dir_safe(canon_root, &path, depth + 1, entries_seen)?;
        } else {
            check_single_hard_link(&meta)?;
        }
    }
    Ok(())
}

/// Defence in depth against staging a file hard-linked to another path (possibly outside the
/// checkout): refuses regular files with link count > 1.
fn check_single_hard_link(meta: &std::fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() > 1 {
            return Err(GitError::Conflict(
                "cannot stage a file with multiple hard links".into(),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = meta;
    Ok(())
}

/// Validates and normalizes checkout-relative paths for [`stage_paths`]:
/// - non-empty list, bounded count and byte length;
/// - relative POSIX paths only: no leading `/`, no `\`, no drive prefix, no `.` or `..`, no
///   empty segments, no `.git` segment;
/// - no symlink escape through any ancestor or target symlink;
/// - no nested `.git` repository at any ancestor or inside a named directory.
///
/// Missing target paths are allowed so deletions and rename sources can be staged (git itself
/// rejects untracked nonexistent pathspecs).
pub fn validate_checkout_paths(checkout: &Path, raw_paths: &[String]) -> Result<Vec<String>> {
    if raw_paths.is_empty() || raw_paths.len() > MAX_STAGE_PATHS {
        return Err(GitError::Conflict(
            "paths must contain between 1 and 512 entries".into(),
        ));
    }
    let canon_root = std::fs::canonicalize(checkout)?;
    let mut out = Vec::with_capacity(raw_paths.len());
    let mut seen = HashSet::new();
    let not_there = [ErrorKind::NotFound, ErrorKind::NotADirectory];

    for raw in raw_paths {
        if raw.is_empty()
            || raw.len() > MAX_STAGE_PATH_BYTES
            || raw.contains(['\0', '\r', '\n', '\\'])
            || raw.starts_with('/')
        {
            return Err(GitError::Conflict("invalid checkout path".into()));
        }
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(GitError::Conflict("invalid checkout path".into()));
        }
        let segments: Vec<&str> = trimmed.split('/').collect();
        if segments.is_empty() {
            return Err(GitError::Conflict("invalid checkout path".into()));
        }
        if let Some(first) = segments.first() {
            if first.len() >= 2
                && first.as_bytes()[0].is_ascii_alphabetic()
                && first.as_bytes()[1] == b':'
            {
                return Err(GitError::Conflict("invalid checkout path".into()));
            }
        }
        for seg in &segments {
            if seg.is_empty() || *seg == "." || *seg == ".." || is_dot_git_segment(seg) {
                return Err(GitError::Conflict("invalid checkout path".into()));
            }
        }
        let rel = Path::new(trimmed);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(GitError::Conflict("invalid checkout path".into()));
        }

        // Walk existing ancestor directories without following symlinks.
        let mut cur = canon_root.clone();
        for seg in &segments[..segments.len() - 1] {
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(GitError::Conflict("path traverses a symbolic link".into()));
                }
                Ok(m) if m.is_dir() => {
                    if !std::fs::symlink_metadata(cur.join(".git"))
                        .is_err_and(|e| not_there.contains(&e.kind()))
                    {
                        return Err(GitError::Conflict(
                            "path reaches inside a nested git repository".into(),
                        ));
                    }
                }
                Ok(_) => {
                    return Err(GitError::Conflict("path parent is not a directory".into()));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }

        // Inspect the target path itself without following symlinks.
        let target = canon_root.join(trimmed);
        match std::fs::symlink_metadata(&target) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // Allowed: deletion or rename source (git add verifies it is tracked).
            }
            Err(e) => return Err(e.into()),
            Ok(m) if m.file_type().is_symlink() => {
                validate_symlink_within(&canon_root, &target)?;
            }
            Ok(m) if m.is_dir() => {
                let mut entries_seen = 0;
                scan_dir_safe(&canon_root, &target, 0, &mut entries_seen)?;
            }
            Ok(m) => {
                check_single_hard_link(&m)?;
                let canon_target = std::fs::canonicalize(&target)?;
                if !canon_target.starts_with(&canon_root) {
                    return Err(GitError::Conflict("path escapes checkout".into()));
                }
            }
        }

        if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

/// Stages exactly `raw_paths` (additions, modifications, deletions, and renames) into `index`
/// (`None`: the checkout's own) using literal pathspecs, after verifying every path stays inside
/// `checkout` with no `..`, symlink escape, hard-link escape, `.git`, sparse-cone escape,
/// repo-only filter driver, or nested repository tricks.
///
/// Callers staging on behalf of an agent should pass the checkout's guarded git (keeping the
/// person's global filters such as Git LFS while `repo_guard::refuse_repo_only_filters` and
/// `programs::take_back` refuse repository-defined filter drivers).
pub fn stage_paths(
    git: &Git,
    checkout: &Path,
    index: Option<&Path>,
    raw_paths: &[String],
) -> Result<()> {
    let paths = validate_checkout_paths(checkout, raw_paths)?;
    crate::repo_guard::refuse_repo_only_filters(git, checkout, &paths)?;
    let cmd = || match index {
        Some(index) => git.cmd(checkout).index_file(index),
        None => git.cmd(checkout),
    };
    refuse_outside_sparse_cone(&cmd, &paths)?;

    let check_links_against = |links: &[Gitlink]| -> Result<()> {
        for link in links {
            let link_str = String::from_utf8_lossy(&link.path);
            let link_s: &str = link_str.as_ref();
            for p in &paths {
                let touches = p.as_str() == link_s
                    || p.strip_prefix(link_s)
                        .is_some_and(|rest| rest.starts_with('/'))
                    || link_s
                        .strip_prefix(p.as_str())
                        .is_some_and(|rest| rest.starts_with('/'));
                if touches {
                    return Err(GitError::Conflict(
                        "cannot stage a nested git repository".into(),
                    ));
                }
            }
        }
        Ok(())
    };

    let mut links = gitlinks(
        &cmd()
            .args(["-c", "sparse.expectFilesOutsideOfPatterns=true"])
            .args(LIST)
            .run()?
            .stdout,
    )?;
    check_links_against(&links)?;
    links.retain(|l| !beyond_symlink(checkout, &l.path));

    let positive: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| [&b":(top,literal)"[..], p.as_bytes()].concat())
        .collect();
    let excluded: Vec<Vec<u8>> = links
        .iter()
        .map(|l| [&b":(top,exclude,literal)"[..], &l.path[..]].concat())
        .collect();
    let specs = positive.iter().chain(excluded.iter()).map(|s| s.as_slice());
    cmd()
        .args(["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .env("GIT_LITERAL_PATHSPECS", "0")
        .stdin(nul_list(specs))
        .run()?;

    // Recheck after `git add` to close any check-then-use gap where a nested `.git` appeared
    // between initial validation and staging.
    let links_after = gitlinks(
        &cmd()
            .args(["-c", "sparse.expectFilesOutsideOfPatterns=true"])
            .args(LIST)
            .run()?
            .stdout,
    )?;
    check_links_against(&links_after)?;
    validate_checkout_paths(checkout, &paths)?;
    Ok(())
}

/// Refuses any path outside a sparse checkout's cone (or carrying the `skip-worktree` bit in the
/// index), so naming an unmaterialized sparse path can never stage a spurious deletion. Fails
/// closed if any check command cannot run.
fn refuse_outside_sparse_cone<'a>(
    cmd: &impl Fn() -> crate::runner::GitCmd<'a>,
    paths: &[String],
) -> Result<()> {
    let sparse_cfg = cmd()
        .args(["config", "--bool", "--get", "core.sparseCheckout"])
        .run_allow_fail()?;
    let sparse_on = match sparse_cfg.code {
        Some(0) => sparse_cfg.text().eq_ignore_ascii_case("true"),
        Some(1) => false,
        _ => {
            return Err(GitError::Conflict(
                "could not read sparse-checkout configuration".into(),
            ));
        }
    };
    if sparse_on {
        let mut stdin = Vec::new();
        for p in paths {
            stdin.extend_from_slice(p.as_bytes());
            stdin.push(0);
        }
        let check = cmd()
            .args(["sparse-checkout", "check-rules", "--stdin", "-z"])
            .stdin(stdin)
            .run_allow_fail()?;
        if !check.success() {
            return Err(GitError::Conflict(
                "could not verify sparse-checkout rules".into(),
            ));
        }
        let allowed: HashSet<&[u8]> = split_nul(&check.stdout).filter(|b| !b.is_empty()).collect();
        for p in paths {
            if !allowed.contains(p.as_bytes()) {
                return Err(GitError::Conflict(
                    "path is outside sparse-checkout cone".into(),
                ));
            }
        }
    }
    // Also inspect `skip-worktree` flags (`S `) directly in the index.
    for chunk in crate::hygiene::argv_chunks(paths) {
        let ls = cmd()
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["ls-files", "-v", "-z", "--"])
            .args(chunk)
            .run_allow_fail()?;
        if !ls.success() {
            return Err(GitError::Conflict(
                "could not inspect index skip-worktree flags".into(),
            ));
        }
        for rec in split_nul(&ls.stdout) {
            if rec.starts_with(b"S ") || rec.starts_with(b"s ") {
                return Err(GitError::Conflict(
                    "path is outside sparse-checkout cone".into(),
                ));
            }
        }
    }
    Ok(())
}

fn nul_list<'a>(names: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    names.flat_map(|n| [n, b"\0"].concat()).collect()
}

/// Whether a folder above `path` in `checkout` is a symlink.
fn beyond_symlink(checkout: &Path, path: &[u8]) -> bool {
    let path = rel_path(path);
    path.ancestors()
        .skip(1)
        .filter(|a| !a.as_os_str().is_empty())
        .any(|a| {
            std::fs::symlink_metadata(checkout.join(a)).is_ok_and(|m| m.file_type().is_symlink())
        })
}

/// Nested repositories inside nested repositories are followed this far.
const MAX_DEPTH: usize = 8;

/// Whether a repository nested in `checkout` holds uncommitted changes (see [`changed`]).
pub fn has_changes(git: &Git, checkout: &Path, untracked: bool) -> Result<bool> {
    has_changes_in_index(git, checkout, None, untracked)
}

/// Like [`has_changes`], reading `checkout`'s gitlinks from `index` (`None`: the checkout's own
/// index) without leaking `GIT_INDEX_FILE` into nested repositories.
pub fn has_changes_in_index(
    git: &Git,
    checkout: &Path,
    index: Option<&Path>,
    untracked: bool,
) -> Result<bool> {
    Ok(!changed_at(git, checkout, index, untracked, 0)?.is_empty())
}

/// The names of what [`changed`] found, only for the person at this computer: never in an event,
/// a log, or anything a model or another device reads. They come from the checkout, so they are
/// quoted and escaped.
pub fn names(changed: &[PathBuf]) -> String {
    const SHOWN: usize = 3;
    let names: Vec<String> = changed
        .iter()
        .take(SHOWN)
        .map(|p| format!("{p:?}"))
        .collect();
    let names = names.join(", ");
    match changed.len().saturating_sub(SHOWN) {
        0 => names,
        more => format!("{names} and {more} more"),
    }
}

/// The repositories nested in `checkout` (paths in it) that hold uncommitted changes (with
/// `untracked`, new files too), themselves or in one nested in them. Each is asked with its own
/// programs switched off ([`crate::repo_guard::for_checks`]); one that can't be asked counts as
/// changed. A nested repository whose commit changed shows in the checkout's own `git status`,
/// not here.
pub fn changed(git: &Git, checkout: &Path, untracked: bool) -> Result<Vec<PathBuf>> {
    changed_at(git, checkout, None, untracked, 0)
}

fn changed_at(
    git: &Git,
    checkout: &Path,
    index: Option<&Path>,
    untracked: bool,
    depth: usize,
) -> Result<Vec<PathBuf>> {
    let mut paths = checked_out(git, checkout, index)?;
    paths.retain(|path| {
        let nested = checkout.join(path);
        depth == MAX_DEPTH || is_changed(git, &nested, untracked, depth).unwrap_or(true)
    });
    Ok(paths)
}

/// The repositories nested in `checkout` (paths in it) that are there. In one that is not,
/// nothing can change and git starts nothing.
pub(crate) fn checked_out(
    git: &Git,
    checkout: &Path,
    index: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let mut cmd = git.cmd(checkout);
    if let Some(index) = index {
        cmd = cmd.index_file(index);
    }
    let index = cmd.args(LIST).run()?.stdout;
    let mut paths: Vec<PathBuf> = gitlinks(&index)?
        .iter()
        .map(|l| rel_path(&l.path))
        .collect();
    paths.retain(|path| {
        let not_there = [ErrorKind::NotFound, ErrorKind::NotADirectory];
        !std::fs::symlink_metadata(checkout.join(path).join(".git"))
            .is_err_and(|e| not_there.contains(&e.kind()))
    });
    Ok(paths)
}

/// Refuses to merge the commit `target` into `checkout` when that would start a nested
/// repository's own programs. For a real merge (no fast-forward) over local edits, git saves the
/// edits with `git stash create` first, whatever `--no-autostash` says, and that runs a plain
/// `git status` inside each nested repository. Nothing turns it off, so the edits must be
/// committed before.
pub(crate) fn check_merge(git: &Git, checkout: &Path, head: &str, target: &str) -> Result<()> {
    if git.is_ancestor(checkout, head, target)? || git.is_ancestor(checkout, target, head)? {
        return Ok(());
    }
    let edits = git
        .cmd(checkout)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=no"])
        .run()?;
    if !edits.stdout.is_empty() && status_starts_programs(git, checkout, 0)? {
        return Err(GitError::Conflict(
            "a repository nested in the checkout has git settings that start programs, and \
             merging over uncommitted changes would run them; commit the changes, then merge again"
                .into(),
        ));
    }
    Ok(())
}

/// Whether a plain `git status` of `checkout` could start a program that the own settings of a
/// repository nested in it name, at any depth. One that can't be asked counts.
fn status_starts_programs(git: &Git, checkout: &Path, depth: usize) -> Result<bool> {
    Ok(checked_out(git, checkout, None)?.iter().any(|path| {
        let nested = checkout.join(path);
        depth == MAX_DEPTH
            || crate::repo_guard::own_status_programs(git, &nested).unwrap_or(true)
            || status_starts_programs(git, &nested, depth + 1).unwrap_or(true)
    }))
}

/// The index listing [`gitlinks`] reads: `<tag> <mode> <id> <stage>\t<path>`.
const LIST: [&str; 4] = ["ls-files", "-z", "--stage", "-v"];

/// A tracked nested repository.
#[derive(Debug, PartialEq, Eq)]
struct Gitlink {
    path: Vec<u8>,
    /// A sparse checkout leaves it out.
    left_out: bool,
}

/// The nested repositories in a [`LIST`] listing.
fn gitlinks(index: &[u8]) -> Result<Vec<Gitlink>> {
    split_nul(index)
        .filter(|entry| entry.get(1..).is_some_and(|e| e.starts_with(b" 160000 ")))
        .map(|entry| {
            let tab = entry.iter().position(|b| *b == b'\t');
            let tab = tab.ok_or_else(|| GitError::Conflict("unexpected git output".into()))?;
            Ok(Gitlink {
                path: entry[tab + 1..].to_vec(),
                left_out: entry[0].eq_ignore_ascii_case(&b'S'),
            })
        })
        .collect()
}

fn is_changed(git: &Git, nested: &Path, untracked: bool, depth: usize) -> Result<bool> {
    let git = crate::repo_guard::for_checks(git, nested, false)?;
    let status = git
        .cmd(nested)
        .args(["status", "--porcelain=v1", "-z"])
        .arg(if untracked {
            "--untracked-files=all"
        } else {
            "--untracked-files=no"
        })
        .run()?;
    Ok(!status.stdout.is_empty()
        || !changed_at(&git, nested, None, untracked, depth + 1)?.is_empty())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{gitlinks, has_changes, names, option_position, MAX_DEPTH};
    use crate::Git;

    #[test]
    fn the_option_comes_last_before_the_paths_and_only_where_git_takes_it() {
        for (args, want) in [
            (&["diff", "--raw"][..], Some(2)),
            (
                &["diff", "--ignore-submodules=none", "HEAD", "--", "a"],
                Some(3),
            ),
            (
                &["diff-index", "--cached", "--end-of-options", "HEAD", "--"],
                Some(2),
            ),
            (&["diff-files"], Some(1)),
            (&["status", "--ignore-submodules=untracked"], Some(2)),
            (&["status", "--ignore-submodules=all", "-z"], None),
            // After `--` it is a path.
            (&["status", "--", "--ignore-submodules=all"], Some(1)),
            (&["diff-tree", "-r", "HEAD"], None),
            (&["log", "-p"], None),
        ] {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            assert_eq!(option_position(&args, 0), want, "{args:?}");
        }
    }

    #[test]
    fn gitlinks_are_read_from_the_index_listing() {
        let listing = b"H 100644 a 0\tf\0H 160000 b 0\tn\0S 160000 c 0\todd \t\nname\0";
        let found = gitlinks(listing).unwrap();
        let found: Vec<_> = found.iter().map(|l| (&l.path[..], l.left_out)).collect();
        assert_eq!(found, [(&b"n"[..], false), (b"odd \t\nname", true)]);
        assert!(gitlinks(b"H 160000 b 0 n\0").is_err());
    }

    #[test]
    fn names_are_quoted_escaped_and_at_most_three() {
        let of = |n: &[&str]| names(&n.iter().map(PathBuf::from).collect::<Vec<_>>());
        assert_eq!(of(&["a\nb"]), r#""a\nb""#);
        assert_eq!(of(&["a", "b", "c"]), r#""a", "b", "c""#);
        assert_eq!(
            of(&["a", "b", "c", "d", "e"]),
            r#""a", "b", "c" and 2 more"#
        );
    }

    /// Nesting deeper than is followed counts as changed, never as unchanged.
    #[test]
    fn nesting_too_deep_to_follow_counts_as_changed() {
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        // Innermost first, so each level is committed once: `at(0)` is the outer checkout.
        let at = |level: usize| {
            let mut path = tmp.path().to_owned();
            path.extend(std::iter::repeat_n("n", level));
            path
        };
        let deepest = MAX_DEPTH + 1;
        std::fs::create_dir_all(at(deepest)).unwrap();
        for level in (0..=deepest).rev() {
            let run = |args: &[&str]| {
                let out = git.cmd(&at(level)).checkpoint_identity().args(args).run();
                out.unwrap()
            };
            run(&["init", "-q"]);
            std::fs::write(at(level).join("f"), "f").unwrap();
            run(&["add", "-A"]);
            run(&["commit", "-q", "-m", "level"]);
        }
        assert!(has_changes(&git, &at(0), true).unwrap());
        assert!(!has_changes(&git, &at(1), true).unwrap());
    }

    #[test]
    fn stage_paths_handles_edits_deletions_renames_and_rejects_escapes() {
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let outside = root.join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "outside\n").unwrap();

        let run = |dir: &Path, args: &[&str]| {
            git.cmd(dir)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
                .text()
        };
        run(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("drop.txt"), "bye\n").unwrap();
        std::fs::write(repo.join("old.txt"), "move-me\n").unwrap();
        std::fs::write(repo.join("other.txt"), "untouched\n").unwrap();
        run(&repo, &["add", "-A"]);
        run(&repo, &["commit", "-q", "-m", "base"]);

        // Edit keep.txt, delete drop.txt, rename old.txt -> new.txt, edit other.txt (not staged).
        std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
        std::fs::remove_file(repo.join("drop.txt")).unwrap();
        std::fs::rename(repo.join("old.txt"), repo.join("new.txt")).unwrap();
        std::fs::write(repo.join("other.txt"), "changed-not-staged\n").unwrap();

        let checks = crate::repo_guard::for_checks(&git, &repo, false).unwrap();
        super::stage_paths(
            &checks,
            &repo,
            None,
            &[
                "keep.txt".into(),
                "drop.txt".into(),
                "old.txt".into(),
                "new.txt".into(),
            ],
        )
        .unwrap();

        let staged = crate::hygiene::staged(&checks, &repo).unwrap();
        let names: Vec<&str> = staged.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains(&"keep.txt"), "{names:?}");
        assert!(names.contains(&"drop.txt"), "{names:?}");
        assert!(names.contains(&"old.txt"), "{names:?}");
        assert!(names.contains(&"new.txt"), "{names:?}");
        assert!(
            !names.contains(&"other.txt"),
            "unrequested file must not be staged: {names:?}"
        );
        assert!(
            staged
                .entries
                .iter()
                .any(|e| e.path == "drop.txt" && e.deleted),
            "deletion must be staged"
        );

        // Reject lexical escapes, .git, absolute, backslash, drive prefixes.
        for bad in [
            "",
            ".",
            "..",
            "../outside/secret.txt",
            "a/../keep.txt",
            "/etc/passwd",
            ".git",
            ".git/config",
            ".GIT/HEAD",
            "sub/.git/hooks",
            "a\\b",
            "C:/Windows/win.ini",
        ] {
            assert!(
                super::stage_paths(&checks, &repo, None, &[bad.to_owned()]).is_err(),
                "must reject {bad:?}"
            );
        }

        // Reject nested repository (untracked and tracked gitlink).
        let sub = repo.join("subrepo");
        std::fs::create_dir_all(&sub).unwrap();
        run(&sub, &["init", "-q", "-b", "main"]);
        std::fs::write(sub.join("f.txt"), "nested\n").unwrap();
        run(&sub, &["add", "-A"]);
        run(&sub, &["commit", "-q", "-m", "nested"]);
        assert!(super::stage_paths(&checks, &repo, None, &["subrepo".into()]).is_err());
        assert!(super::stage_paths(&checks, &repo, None, &["subrepo/f.txt".into()]).is_err());

        // Reject symlink escapes (ancestor symlink and file symlink pointing outside).
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("escape_dir")).unwrap();
            std::os::unix::fs::symlink(outside.join("secret.txt"), repo.join("escape_file"))
                .unwrap();
            assert!(
                super::stage_paths(&checks, &repo, None, &["escape_dir/secret.txt".into()])
                    .is_err()
            );
            assert!(super::stage_paths(&checks, &repo, None, &["escape_file".into()]).is_err());

            // Reject hard-linked file (link count > 1).
            std::fs::hard_link(outside.join("secret.txt"), repo.join("hardlinked.txt")).unwrap();
            assert!(
                super::stage_paths(&checks, &repo, None, &["hardlinked.txt".into()]).is_err(),
                "must refuse file with link count > 1"
            );
        }
    }

    #[test]
    fn stage_paths_refuses_paths_outside_sparse_checkout_cone() {
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("in_cone")).unwrap();
        std::fs::create_dir_all(repo.join("out_cone")).unwrap();
        let run = |args: &[&str]| {
            git.cmd(&repo)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("in_cone/a.txt"), "in\n").unwrap();
        std::fs::write(repo.join("out_cone/b.txt"), "out\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "base"]);
        run(&["sparse-checkout", "init", "--cone"]);
        run(&["sparse-checkout", "set", "in_cone"]);
        assert!(!repo.join("out_cone/b.txt").exists());

        let tmp_idx = root.join("tmp.idx");
        crate::hygiene::seed_temp_index(&git, &repo, &tmp_idx).unwrap();
        assert!(
            super::stage_paths(&git, &repo, Some(&tmp_idx), &["out_cone/b.txt".into()]).is_err(),
            "path outside sparse cone must be refused rather than staged as a deletion"
        );
        std::fs::write(repo.join("in_cone/a.txt"), "in-v2\n").unwrap();
        super::stage_paths(&git, &repo, Some(&tmp_idx), &["in_cone/a.txt".into()]).unwrap();
        let staged = crate::hygiene::staged_in(&git, &repo, Some(&tmp_idx)).unwrap();
        assert_eq!(staged.entries.len(), 1);
        assert_eq!(staged.entries[0].path, "in_cone/a.txt");
    }

    #[cfg(unix)]
    #[test]
    fn stage_paths_applies_global_clean_filter_and_refuses_repo_only_and_git_crypt_filters() {
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let markers = root.join("markers");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&markers).unwrap();

        let global_cfg = root.join("global.gitconfig");
        std::fs::write(
            &global_cfg,
            "[filter \"myglobal\"]\n\tclean = sed 's/RAW_DATA/FILTERED_DATA/g'\n",
        )
        .unwrap();

        let guarded_git = git.with_env("GIT_CONFIG_GLOBAL", &global_cfg);
        let run = |args: &[&str]| {
            guarded_git
                .cmd(&repo)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join(".gitattributes"),
            "*.flt filter=myglobal\n*.crypt filter=git-crypt\n*.evil filter=evil\n",
        )
        .unwrap();
        std::fs::write(repo.join("doc.flt"), "base\n").unwrap();
        run(&["add", ".gitattributes", "doc.flt"]);
        run(&["commit", "-q", "-m", "base"]);

        // 1. Global clean filter IS applied when staging via guarded git.
        std::fs::write(repo.join("doc.flt"), "RAW_DATA\n").unwrap();
        let tmp_idx = root.join("global.idx");
        crate::hygiene::seed_temp_index(&guarded_git, &repo, &tmp_idx).unwrap();
        super::stage_paths(&guarded_git, &repo, Some(&tmp_idx), &["doc.flt".into()]).unwrap();
        let staged_blob = guarded_git
            .cmd(&repo)
            .index_file(&tmp_idx)
            .args(["show", ":doc.flt"])
            .run()
            .unwrap()
            .text();
        assert_eq!(
            staged_blob, "FILTERED_DATA",
            "person's global clean filter must be applied when staging"
        );

        // 2. Repo-only filter (`git-crypt` shape + generic repo-local filter) MUST be refused
        //    and NEVER executed.
        run(&[
            "config",
            "filter.git-crypt.clean",
            &format!("touch '{}/git-crypt-clean'; cat", markers.display()),
        ]);
        run(&[
            "config",
            "filter.git-crypt.smudge",
            &format!("touch '{}/git-crypt-smudge'; cat", markers.display()),
        ]);
        run(&["config", "filter.git-crypt.required", "true"]);
        run(&[
            "config",
            "filter.evil.clean",
            &format!("touch '{}/evil-clean'; cat", markers.display()),
        ]);

        std::fs::write(repo.join("secret.crypt"), "plaintext\n").unwrap();
        std::fs::write(repo.join("bad.evil"), "payload\n").unwrap();
        for name in ["secret.crypt", "bad.evil"] {
            let idx = root.join(format!("{name}.idx"));
            crate::hygiene::seed_temp_index(&guarded_git, &repo, &idx).unwrap();
            let err = super::stage_paths(&guarded_git, &repo, Some(&idx), &[name.to_owned()])
                .unwrap_err();
            assert!(
                matches!(err, crate::GitError::RepositoryPrograms(_)),
                "{name}: expected RepositoryPrograms, got {err:?}"
            );
        }
        assert_eq!(
            std::fs::read_dir(&markers).unwrap().count(),
            0,
            "repo-only / git-crypt filters must never execute"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stage_paths_with_for_checks_runs_no_repo_filter_hook_or_fsmonitor() {
        use std::os::unix::fs::PermissionsExt;
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let markers = root.join("markers");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&markers).unwrap();

        let run = |args: &[&str]| {
            git.cmd(&repo)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "base"]);

        // Plant repo-local clean filter, process filter, fsmonitor, .gitattributes, and hook.
        std::fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
        run(&[
            "config",
            "filter.evil.clean",
            &format!("touch '{}/clean'; cat", markers.display()),
        ]);
        run(&[
            "config",
            "filter.evil.process",
            &format!("touch '{}/process'; cat", markers.display()),
        ]);
        run(&[
            "config",
            "core.fsmonitor",
            &format!("touch '{}/fsmonitor'", markers.display()),
        ]);
        let hook = repo.join(".git/hooks/post-index-change");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}/hook'\n", markers.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(repo.join("a.txt"), "edited\n").unwrap();
        let checks = crate::repo_guard::for_checks(&git, &repo, false).unwrap();
        // Either staging succeeds with all filters disabled or programs::take_back stops it;
        // in neither case may any repository program execute.
        let _ = super::stage_paths(&checks, &repo, None, &["a.txt".into()]);
        assert_eq!(
            std::fs::read_dir(&markers).unwrap().count(),
            0,
            "staging must never run repo filters, fsmonitor, or hooks"
        );
    }

    #[test]
    fn stage_paths_refuses_skip_worktree_path_even_without_sparse_checkout_config() {
        let git = Git::system().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| {
            git.cmd(&repo)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("keep.txt"), "base\n").unwrap();
        std::fs::write(repo.join("skipped.txt"), "base\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "base"]);
        // Mark `skipped.txt` with `skip-worktree` without setting `core.sparseCheckout=true`.
        run(&["update-index", "--skip-worktree", "skipped.txt"]);
        std::fs::remove_file(repo.join("skipped.txt")).unwrap();

        let idx = root.join("stage.idx");
        crate::hygiene::seed_temp_index(&git, &repo, &idx).unwrap();
        let err = super::stage_paths(&git, &repo, Some(&idx), &["skipped.txt".into()]).unwrap_err();
        assert!(
            matches!(err, crate::GitError::Conflict(_)),
            "skip-worktree path must be refused: {err:?}"
        );

        // Normal tracked file still stages cleanly.
        std::fs::write(repo.join("keep.txt"), "updated\n").unwrap();
        super::stage_paths(&git, &repo, Some(&idx), &["keep.txt".into()]).unwrap();
    }
}
