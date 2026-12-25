//! What removing a checkout would take with it: changed and new files, commits that are nowhere
//! else, and files git ignores (a local `.env`) that no build makes again.
//!
//! Everything here only reads. Whatever can't be read counts as unsaved.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{GitError, Result};
use crate::nested;
use crate::registry::WorktreeRecord;
use crate::repo_lock::RepoIdentity;
use crate::runner::{rel_path, split_nul, Git};
use crate::worktrees::same_path;
use crate::Workspace;

/// Folders looked through for secret files and repositories inside build output, at most. A
/// checkout with more counts as one that can't be read.
const MAX_ENTRIES: usize = 500_000;

/// Files inside an ignored folder or a nested repository that a checkout's state looks at, at
/// most: a folder with more is named all the same.
const MAX_STAMPED: usize = 50_000;

/// Ignored files an answer names, at most.
pub const MAX_NAMED: usize = 100;

/// Files the system leaves in any folder it showed. They are nobody's work.
const JUNK: &[&str] = &[".DS_Store", "Thumbs.db"];

/// What a checkout holds that is not kept anywhere else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsaved {
    /// Files with uncommitted changes, and new files git doesn't track.
    pub files: u64,
    /// Commits on no other branch and on no remote. The checkout's own branch keeps them.
    pub commits: u64,
    /// Commits made or checked out here that no branch, tag or checkpoint holds, and changes a
    /// rebase or merge here put aside: they go with the checkout.
    pub loose_commits: u64,
    /// Repositories inside the checkout: their own commits go with it.
    pub repositories: u64,
    /// Files and folders git ignores that no build makes again, relative to the checkout.
    pub ignored: Vec<PathBuf>,
    /// The checkout could not be read, so nobody can say what it holds.
    pub unreadable: bool,
    /// Names this state: a checkout that changed since has another one.
    state: String,
}

impl Unsaved {
    /// Nothing in the checkout is only there.
    pub fn is_none(&self) -> bool {
        self.files == 0
            && self.commits == 0
            && self.loose_commits == 0
            && self.repositories == 0
            && self.ignored.is_empty()
            && !self.unreadable
    }

    /// Something goes with the checkout. (`commits` alone stay on its branch.)
    pub fn takes_work(&self) -> bool {
        self.files > 0
            || self.loose_commits > 0
            || self.repositories > 0
            || !self.ignored.is_empty()
            || self.unreadable
    }

    /// The first ignored files, for an answer that also gives how many there are.
    pub fn named_ignored(&self) -> Vec<String> {
        let first = self.ignored.iter().take(MAX_NAMED);
        first.map(|p| p.display().to_string()).collect()
    }

    /// Names what was found, for a caller that comes back to say it saw it. `None` when it
    /// could not be read: nobody saw what is there.
    pub fn token(&self) -> Option<&str> {
        (!self.unreadable && !self.state.is_empty()).then_some(self.state.as_str())
    }

    fn unreadable() -> Unsaved {
        Unsaved {
            unreadable: true,
            ..Unsaved::default()
        }
    }

    /// Refuses a removal decided on `self` when the checkout holds `now`, unless nothing is
    /// unsaved or nothing changed. One that can't be read is never the same as before.
    pub(crate) fn check(&self, now: &Unsaved) -> Result<()> {
        if !self.unreadable && (now.is_none() || (!now.unreadable && self == now)) {
            Ok(())
        } else {
            Err(GitError::ChangedSince)
        }
    }
}

impl Workspace {
    /// What removing `rec`'s checkout would take with it.
    pub fn unsaved(&self, rec: &WorktreeRecord) -> Unsaved {
        let linked = self.linked_dep_entries_for(&rec.worktree_path);
        read(
            self.git(),
            &rec.worktree_path,
            rec.branch.as_deref(),
            &linked,
        )
        .unwrap_or_else(|_| Unsaved::unreadable())
    }

    /// What removing the checkout at `path`, which Tamma does not manage, would take with it.
    pub fn unsaved_at(&self, path: &Path) -> Unsaved {
        read(self.git(), path, None, &[]).unwrap_or_else(|_| Unsaved::unreadable())
    }

    /// The managed worktree whose checkout is exactly `path`.
    pub fn managed_at(&self, path: &Path) -> Option<WorktreeRecord> {
        self.list(None)
            .ok()?
            .into_iter()
            .find(|rec| same_path(&rec.worktree_path, path))
    }

    /// Whether `path` is a checkout linked to `repo` (`git worktree add`), not the main one.
    pub fn is_linked_worktree(&self, repo: &Path, path: &Path) -> Result<bool> {
        let entries = self.git_worktrees(repo)?;
        Ok(entries.iter().skip(1).any(|e| same_path(&e.path, path)))
    }

    /// Removes a checkout of `repo` that Tamma does not manage, decided on `seen`. Its branch
    /// stays. Refused with [`GitError::ChangedSince`] when it holds something else by now.
    pub fn remove_unmanaged(&self, repo: &Path, path: &Path, seen: &Unsaved) -> Result<()> {
        let identity = RepoIdentity::discover(self.git(), repo)?;
        let _guard = self.locks().lock(&identity);
        if !self.is_linked_worktree(repo, path)? {
            return Err(GitError::NotFound(format!("worktree {}", path.display())));
        }
        self.run_before_seen_check();
        seen.check(&self.unsaved_at(path))?;
        remove_junk(self.git(), path)?;
        let mut cmd = self.git().cmd(repo).args(["worktree", "remove"]);
        if !seen.is_none() {
            cmd = cmd.arg("--force");
        }
        cmd.arg("--end-of-options").arg(path).run()?;
        Ok(())
    }
}

pub(crate) fn is_junk(rel: &Path) -> bool {
    rel.file_name()
        .is_some_and(|n| JUNK.iter().any(|junk| n == *junk))
}

/// Removes the untracked [`JUNK`] files of `checkout`: git keeps a checkout that holds any.
pub(crate) fn remove_junk(git: &Git, checkout: &Path) -> Result<()> {
    let others = git
        .cmd(checkout)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .run()?
        .stdout;
    for rel in split_nul(&others).map(rel_path).filter(|rel| is_junk(rel)) {
        std::fs::remove_file(checkout.join(rel))?;
    }
    Ok(())
}

/// Puts what `at` is now into `state`: its size and when it changed, or for a folder the same
/// for the files in it, for at most `left` entries.
fn stamp(at: &Path, left: &mut usize, state: &mut Sha256) -> Result<()> {
    let mut stack = vec![at.to_owned()];
    while let Some(at) = stack.pop() {
        state.update(at.as_os_str().as_encoded_bytes());
        // Gone (a deleted file) is a state too.
        let Ok(meta) = std::fs::symlink_metadata(&at) else {
            state.update([0]);
            continue;
        };
        if !meta.is_dir() {
            let changed = meta
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            state.update([1]);
            state.update(meta.len().to_le_bytes());
            state.update(changed.as_nanos().to_le_bytes());
        } else {
            state.update([2]);
            let mut inside = Vec::new();
            for entry in std::fs::read_dir(&at)? {
                let path = entry?.path();
                // Git writes a repository's index also when it only looks.
                if is_junk(&path) || path.ends_with(".git/index") {
                    continue;
                }
                let Some(less) = left.checked_sub(1) else {
                    break;
                };
                *left = less;
                inside.push(path);
            }
            inside.sort();
            stack.extend(inside);
        }
    }
    Ok(())
}

/// Commits that only this checkout's own records name: those its `HEAD` was on that are not in
/// its branches' records either (these stay with the branch), and changes a rebase or merge
/// that is still going on put aside.
fn only_recorded_here(
    git: &Git,
    checkout: &Path,
    git_dir: &Path,
    own: &BTreeSet<String>,
) -> Result<(Vec<String>, Vec<String>)> {
    let record = |of: &str| -> Result<Vec<String>> {
        let out = git
            .cmd(checkout)
            .args([
                "reflog",
                "show",
                "--format=%H",
                "--end-of-options",
                of,
                "--",
            ])
            .run()?;
        Ok(out.text().lines().map(str::to_owned).collect())
    };
    let mut here = record("HEAD")?;
    for aside in [
        "rebase-merge/autostash",
        "rebase-apply/autostash",
        "MERGE_AUTOSTASH",
    ] {
        match std::fs::read_to_string(git_dir.join(aside)) {
            Ok(oid) => here.push(oid.trim().to_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let mut kept = Vec::new();
    for branch in own {
        // A branch that is gone keeps nothing.
        kept.extend(record(branch).unwrap_or_default());
    }
    here.sort();
    here.dedup();
    here.retain(|oid| !kept.contains(oid));
    Ok((here, kept))
}

fn read(git: &Git, checkout: &Path, branch: Option<&str>, linked: &[String]) -> Result<Unsaved> {
    let mut found = Unsaved::default();
    let mut state = Sha256::new();
    let is_link = |rel: &Path| {
        std::fs::symlink_metadata(checkout.join(rel)).is_ok_and(|m| m.file_type().is_symlink())
    };
    let status = git
        .cmd(checkout)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
            "--no-renames",
        ])
        .run()?
        .stdout;
    let mut stamped = MAX_STAMPED;
    let mut builds = BTreeSet::new();
    for entry in split_nul(&status) {
        let (Some(kind), Some(raw)) = (entry.get(..3), entry.get(3..)) else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        let rel = rel_path(raw.strip_suffix(b"/").unwrap_or(raw));
        // Tamma's own link to the dependencies of the original checkout.
        if matches!(kind, b"?? " | b"!! ")
            && linked.iter().any(|l| Path::new(l) == rel)
            && is_link(&rel)
        {
            continue;
        }
        if matches!(kind, b"?? " | b"!! ") && is_junk(&rel) {
            continue;
        }
        if kind != b"!! " {
            found.files += 1;
            state.update(entry);
            stamp(&checkout.join(&rel), &mut stamped, &mut state)?;
        } else if tamma_secrets::guard::is_secret_file(&rel.to_string_lossy()) {
            found.ignored.push(rel);
        } else if let Some(build) = build_folder(checkout, &rel) {
            builds.insert(build);
        } else {
            found.ignored.push(rel);
        }
    }
    let mut left = MAX_ENTRIES;
    for build in builds {
        look_inside(checkout, &build, &mut left, &mut found)?;
    }
    // Secret files first: a message names only the first few.
    found.ignored.sort_by_key(|rel| {
        let secret = tamma_secrets::guard::is_secret_file(&rel.to_string_lossy());
        (!secret, rel.clone())
    });
    found.ignored.dedup();
    for rel in &found.ignored {
        stamp(&checkout.join(rel), &mut stamped, &mut state)?;
    }

    // Files git was told not to look at: `git status` never shows their changes.
    let listed = git
        .cmd(checkout)
        .args(["ls-files", "-v", "-z"])
        .run()?
        .stdout;
    for entry in split_nul(&listed) {
        let (Some(tag), Some(raw)) = (entry.first(), entry.get(2..)) else {
            continue;
        };
        if (tag.is_ascii_lowercase() || *tag == b'S')
            && std::fs::symlink_metadata(checkout.join(rel_path(raw))).is_ok()
        {
            found.files += 1;
            stamp(&checkout.join(rel_path(raw)), &mut stamped, &mut state)?;
        }
    }
    let nested = nested::checked_out(git, checkout, None)?;
    found.repositories += nested.len() as u64;
    let git_dir = git
        .cmd(checkout)
        .args(["rev-parse", "--absolute-git-dir"])
        .run()?
        .text();
    let git_dir = Path::new(&git_dir);
    // The repositories of submodules stay here when their folders are emptied.
    if nested.is_empty() && git_dir.join("modules").exists() {
        found.repositories += 1;
    }

    let head = git
        .cmd(checkout)
        .args(["rev-parse", "--verify", "HEAD"])
        .run()?
        .text();
    let on = git
        .cmd(checkout)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .run_allow_fail()?;
    let mut own: BTreeSet<String> = branch.map(str::to_owned).into_iter().collect();
    if on.success() {
        own.insert(on.text());
    }
    let mut tips = vec![head];
    for branch in &own {
        let tip = git
            .cmd(checkout)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(branch)
            .run_allow_fail()?;
        if tip.success() {
            tips.push(tip.text());
        }
    }
    let elsewhere = own
        .iter()
        .map(|b| format!("--exclude={}", b.trim_start_matches("refs/heads/")))
        .chain(["--branches".into(), "--remotes".into()]);
    found.commits = count(git, checkout, &tips, elsewhere)?;
    // Refs of this checkout alone (`refs/bisect`, `refs/worktree`) go with it.
    let any_ref = [
        "--exclude=refs/bisect/*",
        "--exclude=refs/worktree/*",
        "--exclude=refs/rewritten/*",
        "--glob=refs/*",
    ];
    found.loose_commits = count(git, checkout, &tips[..1], any_ref.map(String::from))?;
    let (here, kept) = only_recorded_here(git, checkout, git_dir, &own)?;
    if !here.is_empty() {
        let commits: Vec<String> = here
            .iter()
            .cloned()
            .chain(kept.iter().chain(&tips[..1]).map(|oid| format!("^{oid}")))
            .collect();
        // A record can name a commit git has cleaned up since.
        let lost = git
            .cmd(checkout)
            .args(["rev-list", "--ignore-missing", "--stdin", "--not"])
            .args(any_ref)
            .stdin(commits.join("\n").into_bytes())
            .run()?
            .text();
        let lost: BTreeSet<&str> = lost.lines().collect();
        let on_branch = saved_again(git, checkout, &lost, kept.iter().chain(&tips));
        let lost = (lost.len() - on_branch) as u64;
        found.loose_commits += lost;
        found.commits += lost;
        for oid in &here {
            state.update(oid.as_bytes());
        }
    }

    for tip in &tips {
        state.update(tip.as_bytes());
    }
    found.state = hex::encode(state.finalize());
    Ok(found)
}

/// Commits compared with the branch, at most: with more, all of them count as lost.
const MAX_COMPARED: usize = 50;

/// How many of `lost` hold nothing the branch, now or before, doesn't: a rebase that was given
/// up or that squashed leaves such copies behind. One that can't be compared isn't counted here.
fn saved_again<'a>(
    git: &Git,
    checkout: &Path,
    lost: &BTreeSet<&str>,
    branch: impl Iterator<Item = &'a String>,
) -> usize {
    if lost.is_empty() || lost.len() > MAX_COMPARED {
        return 0;
    }
    let lines = |args: &[&str], more: &[&str]| -> Vec<String> {
        let out = git.cmd(checkout).args(args).args(more).run_allow_fail();
        out.ok()
            .filter(|out| out.success())
            .map(|out| out.text().lines().map(str::to_owned).collect())
            .unwrap_or_default()
    };
    // The ends of what the branch holds and held: the other commits are behind them.
    let held: BTreeSet<&str> = branch.map(String::as_str).collect();
    let held: Vec<&str> = held.into_iter().collect();
    let ends = lines(&["merge-base", "--independent"], &held);
    if ends.is_empty() || ends.len() > MAX_COMPARED {
        return 0;
    }
    let ends: Vec<&str> = ends.iter().map(String::as_str).collect();
    let trees: BTreeSet<String> = lines(&["log", "--format=%T", "--max-count=2000"], &ends)
        .into_iter()
        .collect();
    let mut saved = BTreeSet::new();
    for commit in lost {
        // The same files as a commit of the branch, or the same change.
        let same_files = lines(&["log", "--no-walk", "--format=%T"], &[*commit])
            .first()
            .is_some_and(|tree| trees.contains(tree));
        if same_files {
            saved.insert((*commit).to_owned());
        }
    }
    for end in &ends {
        for commit in lost {
            if saved.contains(*commit) {
                continue;
            }
            for line in lines(&["cherry"], &[*end, *commit]) {
                if let Some(same) = line.strip_prefix("- ").filter(|c| lost.contains(c)) {
                    saved.insert(same.to_owned());
                }
            }
        }
    }
    saved.len()
}

/// Commits reachable from `tips` and from none of `not`.
fn count(
    git: &Git,
    checkout: &Path,
    tips: &[String],
    not: impl IntoIterator<Item = String>,
) -> Result<u64> {
    let out = git
        .cmd(checkout)
        .args(["rev-list", "--count"])
        .args(tips)
        .arg("--not")
        .args(not)
        .arg("--")
        .run()?;
    number(&out.text())
}

fn number(text: &str) -> Result<u64> {
    text.parse()
        .map_err(|_| GitError::Conflict("unexpected git output".into()))
}

/// The build or dependency folder `rel` is, or is in: one the project's tools make again.
fn build_folder(checkout: &Path, rel: &Path) -> Option<PathBuf> {
    let mut at = PathBuf::new();
    for part in rel.components() {
        let parent = checkout.join(&at);
        at.push(part);
        if is_build_folder(&parent, &part.as_os_str().to_string_lossy()) {
            return Some(at);
        }
    }
    None
}

/// Whether `name` in `parent` is a build or dependency folder, by its name and the file beside
/// or in it that says which tool made it.
fn is_build_folder(parent: &Path, name: &str) -> bool {
    let path = parent.join(name);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let beside = |file: &str| parent.join(file).is_file();
    let inside = |file: &str| path.join(file).is_file();
    match name {
        "target" => beside("Cargo.toml") && (inside("CACHEDIR.TAG") || inside(".rustc_info.json")),
        "node_modules" | ".next" | "dist" | "build" | ".svelte-kit" | ".turbo" => {
            beside("package.json")
        }
        "__pycache__" => true,
        ".pytest_cache" | ".mypy_cache" | ".ruff_cache" => inside("CACHEDIR.TAG"),
        ".venv" | "venv" => inside("pyvenv.cfg"),
        _ => false,
    }
}

/// Looks through a build folder for what no build makes again: a secret file, or a repository
/// (`git worktree add dist pages`). Installed packages are not looked through: what is in them
/// came with them.
fn look_inside(checkout: &Path, rel: &Path, left: &mut usize, found: &mut Unsaved) -> Result<()> {
    let packages = |dir: &Path| {
        dir.file_name()
            .is_some_and(|n| n == "node_modules" || n == ".venv" || n == "venv")
    };
    let mut stack = vec![rel.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(checkout.join(&dir))? {
            let entry = entry?;
            *left = left
                .checked_sub(1)
                .ok_or_else(|| GitError::Conflict("too many files to look at".into()))?;
            let name = entry.file_name();
            let at = dir.join(&name);
            if name == ".git" {
                found.repositories += 1;
            } else if entry.file_type()?.is_dir() {
                if !packages(&dir) {
                    stack.push(at);
                }
            } else if tamma_secrets::guard::is_secret_file(&name.to_string_lossy()) {
                found.ignored.push(at);
            }
        }
    }
    Ok(())
}
