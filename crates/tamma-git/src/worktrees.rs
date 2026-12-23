//! Managed worktree lifecycle: create at an exact base OID, list, remove.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::registry::{validate_workflow_id, CheckoutMode, Ownership, WorktreeRecord};
use crate::repo_lock::{RepoGuard, RepoIdentity};
use crate::runner::{rel_path, split_nul, Git};
use crate::{hygiene, nested};
use crate::{FailPoint, Workspace};

/// Prefix of managed branches.
pub const MANAGED_BRANCH_PREFIX: &str = "tamma/";

/// Prefix older versions gave managed branches; still recognised so their worktrees get cleaned up.
pub const LEGACY_BRANCH_PREFIX: &str = "tamma/wf/";

/// True for a managed branch name (short or `refs/heads/…`), old prefix included.
pub fn is_managed_branch(name: &str) -> bool {
    let short = name.strip_prefix("refs/heads/").unwrap_or(name);
    short.starts_with(MANAGED_BRANCH_PREFIX) || short.starts_with(LEGACY_BRANCH_PREFIX)
}

/// Entry cap when walking a worktree to measure its size on disk (excluding `.git`).
pub const MAX_SIZE_WALK_ENTRIES: usize = 50_000;

/// Result of walking a worktree directory to measure its size on disk (excluding `.git`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorktreeSize {
    pub bytes: u64,
    pub approximate: bool,
}

/// How work reached a local branch. Tamma never writes in a checkout it does not manage, with
/// one exception (#217): [`Workspace::land_local_into_root`] may fast-forward the project root
/// with `git merge --ff-only` when it is clean and on the target branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Landing {
    /// The branch now contains the work.
    Merged,
    /// The branch is checked out somewhere, so the work stays on its `tamma/` branch.
    ReadyToMerge,
}

impl Landing {
    pub fn as_str(self) -> &'static str {
        match self {
            Landing::Merged => "merged",
            Landing::ReadyToMerge => "ready_to_merge",
        }
    }
}

/// What to tell the person when work waits on its branch.
pub fn ready_to_merge_message(branch: &str, base: &str) -> String {
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    let base = base.strip_prefix("refs/heads/").unwrap_or(base);
    format!("Your work is on branch {branch}. Merge it into {base} when ready: git merge {branch}")
}

/// The result of [`Workspace::merge_back`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBack {
    /// The child's committed head.
    pub commit: String,
    pub landing: Landing,
    /// Set when the work waits on its branch.
    pub message: Option<String>,
}

/// A checkout's index file as it was, to put back when a commit doesn't happen.
struct SavedIndex {
    path: PathBuf,
    /// `None`: there was no index yet.
    file: Option<(Vec<u8>, std::fs::Metadata)>,
}

impl SavedIndex {
    fn read(git: &Git, checkout: &Path) -> Result<Self> {
        use std::io::Read;
        let path = git
            .cmd(checkout)
            .args(["rev-parse", "--path-format=absolute", "--git-path", "index"])
            .run()?
            .text();
        let path = PathBuf::from(path);
        let file = match std::fs::File::open(&path) {
            Ok(mut f) => {
                let meta = f.metadata()?;
                let mut bytes = Vec::new();
                f.read_to_end(&mut bytes)?;
                Some((bytes, meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(SavedIndex { path, file })
    }

    /// Replaces the index the way git does: written to `index.lock`, then renamed, so it never
    /// races another git. Its time is kept too: git compares it with the files' times to tell
    /// which it must read again.
    fn restore(&self) -> std::io::Result<()> {
        use std::io::Write;
        let mut lock = self.path.clone().into_os_string();
        lock.push(".lock");
        let mut new = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        let replaced = (|| {
            let Some((bytes, meta)) = &self.file else {
                return match std::fs::remove_file(&self.path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(false),
                };
            };
            new.write_all(bytes)?;
            new.set_modified(meta.modified()?)?;
            new.set_permissions(meta.permissions())?;
            Ok(true)
        })();
        drop(new);
        let cleanup_lock = || {
            #[cfg(windows)]
            if let Ok(m) = std::fs::metadata(&lock) {
                let mut p = m.permissions();
                if p.readonly() {
                    // Windows-only: clears the DOS readonly attribute before unlinking our lockfile.
                    #[allow(clippy::permissions_set_readonly_false)]
                    p.set_readonly(false);
                    let _ = std::fs::set_permissions(&lock, p);
                }
            }
            std::fs::remove_file(&lock)
        };
        match replaced {
            Ok(true) => match std::fs::rename(&lock, &self.path) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = cleanup_lock();
                    Err(e)
                }
            },
            Ok(false) => cleanup_lock(),
            Err(e) => {
                let _ = cleanup_lock();
                Err(e)
            }
        }
    }
}

/// What makes a checkout dirty ([`Workspace::dirt`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dirt {
    /// Changes in the checkout itself.
    Own,
    /// Only in these repositories nested in it (see [`nested::changed`]).
    Nested(Vec<PathBuf>),
}

/// What [`Workspace::land_local_into_root`] did with the project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootUpdate {
    /// The root was on the target branch, clean, and fast-forwarded to the work.
    FastForwarded,
    /// The root was left exactly as it was.
    Blocked(RootBlock),
}

impl RootUpdate {
    /// Event payload: `{"fast_forwarded": bool, "blocked_by"?: code, "reason"?: text}`.
    /// Never names files.
    pub fn to_json(self) -> serde_json::Value {
        match self {
            RootUpdate::FastForwarded => serde_json::json!({"fast_forwarded": true}),
            RootUpdate::Blocked(why) => serde_json::json!({
                "fast_forwarded": false,
                "blocked_by": why.code(),
                "reason": why.reason(),
            }),
        }
    }
}

/// Why the project root was not fast-forwarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootBlock {
    /// Another worktree has the branch checked out (or paused mid-rebase on it).
    CheckedOutElsewhere,
    /// The root's HEAD is detached or on another branch.
    NotOnBranch,
    /// A merge, rebase, cherry-pick, revert or bisect is in progress in the root.
    OperationInProgress,
    /// A tracked file has staged or unstaged changes.
    UncommittedChanges,
    /// A repository nested in the root holds changes, or can't be checked safely.
    NestedChanges,
    /// The branch moved on: it is not an ancestor of the work.
    NotFastForward,
    /// Untracked or ignored files would be overwritten.
    UntrackedInTheWay,
    /// The work adds, removes or changes a submodule, or changes a path's type.
    SubmoduleOrTypeChange,
    /// Git refused for another reason.
    GitRefused,
    /// The repository's own settings define a filter driver: a program the checkout would
    /// start to write files. The person merges it themselves.
    FilterSettings,
}

impl RootBlock {
    pub fn code(self) -> &'static str {
        match self {
            RootBlock::CheckedOutElsewhere => "checked_out_elsewhere",
            RootBlock::NotOnBranch => "not_on_branch",
            RootBlock::OperationInProgress => "operation_in_progress",
            RootBlock::UncommittedChanges | RootBlock::NestedChanges => "uncommitted_changes",
            RootBlock::NotFastForward => "not_fast_forward",
            RootBlock::UntrackedInTheWay => "untracked_in_the_way",
            RootBlock::SubmoduleOrTypeChange => "submodule_or_type_change",
            RootBlock::GitRefused => "git_refused",
            RootBlock::FilterSettings => "filter_settings",
        }
    }

    /// What blocked it. Never names files: it is stored with the run, which events and models
    /// read. Tamma Desktop asks for the names (`workflow.nested_changes`).
    pub fn reason(self) -> &'static str {
        match self {
            RootBlock::CheckedOutElsewhere => "the branch is checked out in another worktree",
            RootBlock::NotOnBranch => "the project folder is not on the target branch",
            RootBlock::OperationInProgress => {
                "a merge, rebase or cherry-pick is in progress in the project folder"
            }
            RootBlock::UncommittedChanges => "the project folder has uncommitted changes",
            RootBlock::NestedChanges => {
                "a repository nested in the project folder has uncommitted changes or can't be \
                 checked safely"
            }
            RootBlock::NotFastForward => "not a fast-forward: the target branch moved on",
            RootBlock::UntrackedInTheWay => {
                "untracked files in the project folder would be overwritten"
            }
            RootBlock::SubmoduleOrTypeChange => {
                "the work changes a submodule or replaces a file with another kind of entry"
            }
            RootBlock::GitRefused => "Git refused to fast-forward the project folder",
            RootBlock::FilterSettings => {
                "the project's own git settings name a filter program to run"
            }
        }
    }
}

/// Live per-worktree status computed for `worktree.list`. Every field is optional so a single
/// failing git or filesystem check degrades to `None` rather than failing the list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatus {
    pub dirty: Option<bool>,
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
    pub size_bytes: Option<u64>,
    pub size_approximate: Option<bool>,
}

/// `worktree.create` input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequest {
    /// Any path inside the source repository (main checkout or a linked worktree).
    pub repo_path: PathBuf,
    pub workflow_id: String,
    /// Local branch, remote-tracking branch, tag, full ref, `HEAD` or commit id.
    pub base_ref: String,
    #[serde(default)]
    pub mode: CheckoutMode,
    /// Fetch the remote's default branch first and start from the fetched commit. Falls back to
    /// `base_ref` when there is no remote or the fetch fails; the record says which happened.
    /// Ignored when `repo_path` is itself a managed worktree: stacked work keeps its local base.
    #[serde(default)]
    pub start_from_origin: bool,
}

/// How [`Workspace::create_with`] makes a checkout.
#[derive(Debug, Clone, Copy, Default)]
pub struct CreateOptions<'a> {
    /// The folder the repository must be inside: its top folder and its Git directory.
    pub inside: Option<&'a Path>,
    /// A new generation (`generation`, verified commit id), as [`Workspace::create_revision`].
    pub revision: Option<(i64, &'a str)>,
    /// The folder the setup command is read from; the checkout's own repository when `None`.
    pub setup_root: Option<&'a Path>,
}

/// A checkout's repository as checked: the Git that runs pinned to it, and the on-disk
/// identity and content it was checked with (its top folder, Git directory and common
/// directory, the Git directory's `commondir` file and `HEAD`).
struct LockedRepo {
    git: Git,
    pins: Vec<crate::registry::DirPin>,
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// The Git directory's `HEAD` as read when checked.
    head: Vec<u8>,
}

impl LockedRepo {
    /// The repository discovered again from its canonical top folder: it must be the one
    /// first checked (same top folder, common directory and id) and inside `root`, Git
    /// directory included. Run before the origin fetch and again under the repository lock,
    /// before any write. Every later Git call runs with `--git-dir` and `--work-tree` set to
    /// what was checked, and with `GIT_DIR` and `GIT_COMMON_DIR` set to the checked Git and
    /// common directories, so Git neither looks for a repository again nor reads a
    /// `commondir` file.
    fn discover(git: &Git, first: &RepoIdentity, root: &Path) -> Result<LockedRepo> {
        let refuse = |why: &str| {
            GitError::UnsafePath(format!(
                "the repository changed after it was checked: {why}"
            ))
        };
        let (again, git_dir) = RepoIdentity::discover_with_git_dir(git, &first.toplevel)
            .map_err(|_| refuse("it is no longer a Git checkout"))?;
        if again.toplevel != first.toplevel
            || again.common_dir != first.common_dir
            || again.repo_id != first.repo_id
        {
            return Err(refuse("Git resolves it to another repository"));
        }
        repository_inside(&again, root)?;
        path_inside(&git_dir, root)?;
        let pins = [&again.toplevel, &git_dir, &again.common_dir]
            .into_iter()
            .map(|p| crate::registry::DirPin::capture(p))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refuse("a link or a file is in its path"))?;
        let head = plain_file(&git_dir.join("HEAD"))
            .ok_or_else(|| refuse("its HEAD is not a plain file"))?;
        let flag = |name: &str, p: &Path| {
            let mut s = std::ffi::OsString::from(name);
            s.push(tamma_core::paths::simplified(p));
            s
        };
        let locked = LockedRepo {
            git: git
                .with_defaults([
                    flag("--git-dir=", &git_dir),
                    flag("--work-tree=", &again.toplevel),
                ])
                .pinned_to(&git_dir, &again.common_dir),
            pins,
            git_dir,
            common_dir: again.common_dir,
            head,
        };
        locked.still_pinned()?;
        Ok(locked)
    }

    /// The checked folders are still the same directories, at the same symlink-free paths,
    /// and the Git directory still names the checked common directory: its `commondir` file
    /// (absent when the two are one folder) resolves to it, and its `HEAD` is unchanged. A
    /// folder or `.git` swapped since, or a `commondir` written into it, is refused.
    ///
    /// Git itself never reads `commondir` here (`GIT_COMMON_DIR` is set). What remains is a
    /// folder swapped at the same path between this check and Git opening it, which the Git
    /// command line cannot close: it takes paths, not open directories. On Unix the pins are
    /// the folders' device and inode; elsewhere they are the canonical paths only (TAM-129).
    fn still_pinned(&self) -> Result<()> {
        let refuse = |why: &str| {
            GitError::UnsafePath(format!(
                "the repository changed after it was checked: {why}"
            ))
        };
        if !self.pins.iter().all(|p| p.verify().is_some()) {
            return Err(refuse("a folder was replaced"));
        }
        let commondir = self.git_dir.join("commondir");
        let named = match std::fs::symlink_metadata(&commondir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(self.git_dir.clone()),
            Err(_) => None,
            Ok(_) => plain_file(&commondir).and_then(|text| {
                let text = String::from_utf8(text).ok()?;
                let named = Path::new(text.trim_end_matches(['\n', '\r']));
                std::fs::canonicalize(self.git_dir.join(named)).ok()
            }),
        };
        if named.as_deref() != Some(self.common_dir.as_path()) {
            return Err(refuse("its Git directory names another common directory"));
        }
        if plain_file(&self.git_dir.join("HEAD")).as_deref() != Some(self.head.as_slice()) {
            return Err(refuse("its HEAD changed"));
        }
        Ok(())
    }
}

/// The bytes of `path` when it is a plain file (not a link).
fn plain_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    std::fs::read(path).ok()
}

fn path_inside(path: &Path, root: &Path) -> Result<()> {
    let refuse = || GitError::UnsafePath("the repository is not inside the project folder".into());
    let canonical = |p: &Path| tamma_core::paths::canonicalize(p).map_err(|_| refuse());
    if canonical(path)?.starts_with(canonical(root)?) {
        Ok(())
    } else {
        Err(refuse())
    }
}

/// Refuses a repository whose top folder or common directory is not inside `root`. A folder
/// swapped for a link, or a `.git` file pointing elsewhere, is seen here: the identity is what
/// Git resolved, canonicalized again.
fn repository_inside(repo: &RepoIdentity, root: &Path) -> Result<()> {
    let refuse = || GitError::UnsafePath("the repository is not inside the project folder".into());
    let canonical = |p: &Path| tamma_core::paths::canonicalize(p).map_err(|_| refuse());
    let root = canonical(root)?;
    if canonical(&repo.toplevel)?.starts_with(&root)
        && canonical(&repo.common_dir)?.starts_with(&root)
    {
        Ok(())
    } else {
        Err(refuse())
    }
}

/// `worktree.remove` options.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoveOptions {
    /// Discard uncommitted changes in a registered managed worktree.
    #[serde(default)]
    pub force: bool,
    /// Optional generation fence; the removal is refused if the record moved on.
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveOutcome {
    pub worktree_id: String,
    pub removed_path: PathBuf,
    /// Set when the managed branch carried commits beyond its base and was kept.
    pub branch_retained: Option<String>,
}

/// One entry of `git worktree list --porcelain -z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitWorktreeEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
}

impl Workspace {
    /// Creates a managed worktree for `workflow_id` at exactly the commit `base_ref` resolves
    /// to (resolved under the repository lock), then starts the project's setup command in
    /// the background (see [`crate::setup`]).
    pub fn create(&self, req: &CreateRequest) -> Result<WorktreeRecord> {
        let (rec, project_root) = self.create_checkout(req, &req.workflow_id, None)?;
        self.start_setup(rec, &project_root)
    }

    /// Gives a new generation its own branch and path at a verified commit. The workflow
    /// owner and integration branch stay the same. Remove the previous checkout first.
    pub fn create_revision(
        &self,
        req: &CreateRequest,
        generation: i64,
        revision: &str,
    ) -> Result<WorktreeRecord> {
        let name = format!("{}-g{generation}", req.workflow_id);
        let (rec, project_root) = self.create_checkout(req, &name, Some(revision))?;
        self.start_setup(rec, &project_root)
    }

    /// [`Self::create`], with the setup plan resolved from `setup_root` (the project folder)
    /// rather than from the checkout it was made from (another worktree, for stacked work).
    pub fn create_with_setup_root(
        &self,
        req: &CreateRequest,
        setup_root: &Path,
    ) -> Result<WorktreeRecord> {
        let (rec, _) = self.create_checkout(req, &req.workflow_id, None)?;
        self.start_setup(rec, setup_root)
    }

    /// The one entry point for a checkout made by the worktree flow: [`Self::create`],
    /// [`Self::create_revision`] or [`Self::create_with_setup_root`] as `opts` say, and, when
    /// `opts.inside` is set, refused with [`GitError::UnsafePath`] unless the repository's top
    /// folder, common directory and Git directory are all inside that folder (canonical,
    /// checked on the identity Git reports, before the origin fetch and again under the
    /// repository lock). Nothing is written before the first check; the fetch and every Git
    /// call after it run pinned to the checked directories.
    pub fn create_with(
        &self,
        req: &CreateRequest,
        opts: CreateOptions<'_>,
    ) -> Result<WorktreeRecord> {
        let name = match opts.revision {
            Some((generation, _)) => format!("{}-g{generation}", req.workflow_id),
            None => req.workflow_id.clone(),
        };
        let (rec, project_root) =
            self.create_checkout_inside(req, &name, opts.revision.map(|r| r.1), opts.inside)?;
        self.start_setup(rec, opts.setup_root.unwrap_or(&project_root))
    }

    /// Lands `new` on the local branch `base` without writing in any checkout. When no working
    /// tree has `base` checked out, the ref fast-forwards with a compare-and-swap; otherwise it
    /// is left alone and the work waits on its own branch.
    pub fn land_local(&self, repo: &Path, base: &str, new: &str) -> Result<Landing> {
        Ok(self.land(repo, base, new, false)?.0)
    }

    /// [`Self::land_local`], except that when only the project root (the checkout at `repo`)
    /// has `base` checked out, the root is fast-forwarded with `git merge --ff-only`. This is
    /// the one place Tamma writes in the person's checkout (#217), and only once the merge
    /// gate allowed the local merge (the automation level, or a person's approval). Every
    /// condition is checked right before the merge: the root's HEAD is on `base` with no
    /// merge, rebase, cherry-pick, revert or bisect in progress; no tracked file is changed;
    /// and `base` is an ancestor of `new`.
    /// Nothing is stashed, reset, checked out, cleaned or forced: when Git refuses (an
    /// untracked file in the way), the work waits on its branch as with [`Self::land_local`].
    ///
    /// The second value is set when the root was considered: whether it moved, or why not.
    pub fn land_local_into_root(
        &self,
        repo: &Path,
        base: &str,
        new: &str,
    ) -> Result<(Landing, Option<RootUpdate>)> {
        self.land(repo, base, new, true)
    }

    fn land(
        &self,
        repo: &Path,
        base: &str,
        new: &str,
        into_root: bool,
    ) -> Result<(Landing, Option<RootUpdate>)> {
        let short = base.strip_prefix("refs/heads/").unwrap_or(base);
        let full = format!("refs/heads/{short}");
        let git = self
            .git
            .with_defaults(crate::repo_guard::SAFE_OPTIONS)
            .with_defaults(self.no_hooks_option()?);
        let holders: Vec<GitWorktreeEntry> = self
            .git_worktrees(repo)?
            .into_iter()
            .filter(|e| {
                e.branch.as_deref() == Some(full.as_str())
                    || (e.detached && !e.bare && self.paused_on(&e.path, short, &full))
            })
            .collect();
        if !holders.is_empty() {
            let tip = git.resolve_commit(repo, &full)?.oid;
            Self::guard_landing(&git, repo, &tip, new)?;
            if !into_root {
                return Ok((Landing::ReadyToMerge, None));
            }
            let root = RepoIdentity::discover(&self.git, repo)?.toplevel;
            let update = match holders.as_slice() {
                [only] if same_path(&only.path, &root) => {
                    self.fast_forward_root(&root, &full, new)?
                }
                _ => RootUpdate::Blocked(RootBlock::CheckedOutElsewhere),
            };
            let landing = match update {
                RootUpdate::FastForwarded => Landing::Merged,
                RootUpdate::Blocked(_) => Landing::ReadyToMerge,
            };
            return Ok((landing, Some(update)));
        }
        let old = git.resolve_commit(repo, &full)?.oid;
        if !git.is_ancestor(repo, &old, new)? {
            return Err(GitError::Conflict(format!(
                "{short} moved on and cannot fast-forward to this work"
            )));
        }
        if old != new {
            Self::guard_landing(&git, repo, &old, new)?;
            git.cmd(repo)
                .args(["update-ref", "--end-of-options", &full, new, &old])
                .run()?;
        }
        Ok((Landing::Merged, None))
    }

    /// The staged-secret guard over every commit in `old..new`, commit by commit, before a
    /// branch is moved to `new`: a secret file stops the landing with
    /// [`GitError::SecretBlocked`].
    fn guard_landing(git: &Git, repo: &Path, old: &str, new: &str) -> Result<()> {
        hygiene::guard(
            &hygiene::range_changes(git, repo, Some(old), new)?,
            hygiene::Guarded::Commit,
        )?;
        Ok(())
    }

    /// Fast-forwards the project root at `root` to `new` when it is safe; see
    /// [`Self::land_local_into_root`]. Never writes anything when a check fails.
    fn fast_forward_root(&self, root: &Path, full: &str, new: &str) -> Result<RootUpdate> {
        let blocked = |why| Ok(RootUpdate::Blocked(why));
        let head = self
            .git
            .cmd(root)
            .args(["symbolic-ref", "-q", "HEAD"])
            .run_allow_fail()?;
        if !head.success() || head.text() != full {
            return blocked(RootBlock::NotOnBranch);
        }
        let dir = PathBuf::from(
            self.git
                .cmd(root)
                .args(["rev-parse", "--absolute-git-dir"])
                .run()?
                .text(),
        );
        if [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "BISECT_START",
            "rebase-merge",
            "rebase-apply",
            "sequencer",
        ]
        .iter()
        .any(|f| std::fs::symlink_metadata(dir.join(f)).is_ok())
        {
            return blocked(RootBlock::OperationInProgress);
        }
        let status = self
            .git
            .cmd(root)
            .args(["status", "--porcelain=v1", "-z", "--untracked-files=no"])
            .run()?;
        // An edit inside a submodule counts too, whatever the `ignore` settings say.
        if !status.stdout.is_empty() {
            return blocked(RootBlock::UncommittedChanges);
        }
        if nested::has_changes(&self.git, root, false)? {
            return blocked(RootBlock::NestedChanges);
        }
        // Edits to assume-unchanged (lowercase tag) or skip-worktree (`S`) files do not show in
        // status, so any such entry counts as uncommitted.
        let flagged = self
            .git
            .cmd(root)
            .args(["ls-files", "-v", "-z"])
            .run()?
            .stdout
            .split(|b| *b == 0)
            .any(|e| {
                e.first()
                    .is_some_and(|t| t.is_ascii_lowercase() || *t == b'S')
            });
        if flagged {
            return blocked(RootBlock::UncommittedChanges);
        }
        let old = self.git.resolve_commit(root, full)?.oid;
        if !self.git.is_ancestor(root, &old, new)? {
            return blocked(RootBlock::NotFastForward);
        }
        // Git overwrites ignored files without asking, so check every path the merge creates.
        if let Some(why) = self.in_the_way(root, &old, new)? {
            return blocked(why);
        }
        // A filter driver in the repository's own settings would run while the files are
        // written; anything in the checkout could have put it there. The person's global
        // settings (Git LFS, say) are theirs.
        if crate::repo_guard::own_filters(&self.git, root)? {
            return blocked(RootBlock::FilterSettings);
        }
        // No hook runs in the person's checkout: `HEAD` is a file, so nothing can exist below
        // it on any platform.
        let no_hooks = dir.join("HEAD").join("no-hooks");
        let out = self
            .git
            .with_defaults(crate::repo_guard::SAFE_OPTIONS)
            .cmd(root)
            .arg("-c")
            .arg({
                let mut v = std::ffi::OsString::from("core.hooksPath=");
                v.push(no_hooks.as_os_str());
                v
            })
            .args([
                "merge",
                "--ff-only",
                "--no-autostash",
                "--no-verify",
                "--quiet",
                "--end-of-options",
                new,
            ])
            .run_allow_fail()?;
        if !out.success() {
            // Git checks the working tree before it writes anything, so a refusal leaves the
            // root as it was. Its message names files, so only the kind of refusal is kept.
            return blocked(if out.stderr.contains("untracked working tree files") {
                RootBlock::UntrackedInTheWay
            } else if out.stderr.contains("local changes to the following files") {
                RootBlock::UncommittedChanges
            } else {
                RootBlock::GitRefused
            });
        }
        Ok(RootUpdate::FastForwarded)
    }

    /// Why the fast-forward from `old` to `new` could lose something on disk, if it could:
    /// - a type change or a submodule (old or new) anywhere in the diff;
    /// - an added path that already exists;
    /// - an added path below an existing symlink, or below a file the merge keeps;
    /// - a directory that becomes a file while it still holds files the merge keeps.
    ///
    /// Only checks whether paths exist; never reads them. Known, conservative limits: a
    /// case-only rename on a case-insensitive disk, or a symlink the merge deletes above an
    /// added path, blocks although the merge would be safe.
    fn in_the_way(&self, root: &Path, old: &str, new: &str) -> Result<Option<RootBlock>> {
        // Plumbing, so no `diff.*` or submodule setting can hide an entry.
        let out = self
            .git
            .cmd(root)
            .args([
                "diff-tree",
                "-r",
                "--raw",
                "--no-renames",
                "-z",
                "--ignore-submodules=none",
                "--end-of-options",
                old,
                new,
            ])
            .run()?;
        let mut fields = out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty());
        let mut added = Vec::new();
        let mut deleted = std::collections::HashSet::new();
        // Each entry is `:<old mode> <new mode> <old oid> <new oid> <status>`, then the path.
        while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
            let meta = String::from_utf8_lossy(meta);
            let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            let [old_mode, new_mode, _, _, status] = parts.as_slice() else {
                return Ok(Some(RootBlock::GitRefused));
            };
            if status.starts_with('T') || *old_mode == "160000" || *new_mode == "160000" {
                return Ok(Some(RootBlock::SubmoduleOrTypeChange));
            }
            let path = rel_path(path);
            if status.starts_with('A') {
                added.push(path);
            } else if status.starts_with('D') {
                deleted.insert(path);
            }
        }
        let in_the_way = Some(RootBlock::UntrackedInTheWay);
        for path in &added {
            let mut ancestor = path.parent();
            while let Some(a) = ancestor.filter(|a| !a.as_os_str().is_empty()) {
                if let Ok(meta) = std::fs::symlink_metadata(root.join(a)) {
                    // Never look through a symlink, even one the merge deletes.
                    if meta.file_type().is_symlink() || (!meta.is_dir() && !deleted.contains(a)) {
                        return Ok(in_the_way);
                    }
                }
                ancestor = a.parent();
            }
            let Ok(meta) = std::fs::symlink_metadata(root.join(path)) else {
                continue;
            };
            if !meta.is_dir() || holds_kept_files(root, path, &deleted)? {
                return Ok(in_the_way);
            }
        }
        Ok(None)
    }

    /// True when the checkout at `path` is mid-rebase or mid-bisect on the branch: its HEAD is
    /// detached, but Git writes the branch back when the operation ends.
    fn paused_on(&self, path: &Path, short: &str, full: &str) -> bool {
        let Some(dir) = self
            .git
            .cmd(path)
            .args(["rev-parse", "--absolute-git-dir"])
            .run_allow_fail()
            .ok()
            .filter(|o| o.success())
            .map(|o| PathBuf::from(o.text()))
        else {
            return false;
        };
        let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).unwrap_or_default();
        let bisect = read("BISECT_START");
        ["rebase-merge/head-name", "rebase-apply/head-name"]
            .iter()
            .any(|f| read(f).trim() == full)
            || [short, full].contains(&bisect.trim())
    }

    fn create_checkout(
        &self,
        req: &CreateRequest,
        name: &str,
        revision: Option<&str>,
    ) -> Result<(WorktreeRecord, PathBuf)> {
        self.create_checkout_inside(req, name, revision, None)
    }

    fn create_checkout_inside(
        &self,
        req: &CreateRequest,
        name: &str,
        revision: Option<&str>,
        inside: Option<&Path>,
    ) -> Result<(WorktreeRecord, PathBuf)> {
        validate_workflow_id(&req.workflow_id)?;
        let repo = RepoIdentity::discover(&self.git, &req.repo_path)?;
        // The first check, before any network I/O: top folder, common directory and Git
        // directory inside `root`, and a Git pinned to them for the fetch.
        let checked = match inside {
            Some(root) => Some(LockedRepo::discover(&self.git, &repo, root)?),
            None => None,
        };
        let stacked = self.read(|m| {
            m.worktrees
                .iter()
                .any(|w| same_path(&w.worktree_path, &repo.toplevel))
        });
        if let (Some(hook), Some(_)) = (&self.config.before_origin_fetch, inside) {
            (hook.0)();
        }
        // Network I/O happens before the repository lock is taken, pinned to what was checked:
        // a folder swapped since is refused, and the fetch writes nowhere else.
        let origin = if req.start_from_origin && !stacked && revision.is_none() {
            match &checked {
                Some(checked) => {
                    checked.still_pinned()?;
                    self.fetch_origin_default(&checked.git, &repo.toplevel)
                }
                None => self.fetch_origin_default(&self.git, &repo.toplevel),
            }
        } else {
            None
        };
        if let (Some(hook), Some(_)) = (&self.config.before_locked_inside_check, inside) {
            (hook.0)();
        }
        let _guard = self.locks.lock(&repo);
        // Again under the lock: a folder or `.git` swapped while origin was fetched is refused
        // before any branch or worktree is written, and Git is pinned to what was checked.
        let locked = match inside {
            Some(root) => Some(LockedRepo::discover(&self.git, &repo, root)?),
            None => None,
        };
        let git = locked.as_ref().map_or(&self.git, |l| &l.git);

        if let Some(existing) = self.read(|m| {
            m.worktrees
                .iter()
                .find(|w| w.repo_id == repo.repo_id && w.workflow_id == req.workflow_id)
                .cloned()
        }) {
            return Err(GitError::Conflict(format!(
                "workflow {} already has worktree {} ({})",
                req.workflow_id,
                existing.worktree_id,
                existing.ownership_state.as_str()
            )));
        }

        let fetched = origin.and_then(|(remote, branch)| {
            let remote_ref = format!("refs/remotes/{remote}/{branch}");
            let oid = git.resolve_commit(&repo.toplevel, &remote_ref).ok()?.oid;
            Some((format!("refs/heads/{branch}"), oid))
        });
        let started_from_origin = fetched.is_some();
        // From origin, the base ref names the local default branch (the integration target)
        // while the OID is the fetched remote commit.
        let (resolved_ref, resolved_oid) = match (revision, fetched) {
            (Some(revision), _) => {
                if !crate::runner::is_full_oid(revision) || !req.base_ref.starts_with("refs/heads/")
                {
                    return Err(GitError::Conflict(
                        "A revision needs a commit and a named base branch".into(),
                    ));
                }
                git.cmd(&repo.toplevel)
                    .args(["check-ref-format", &req.base_ref])
                    .run()?;
                let r = git.resolve_commit(&repo.toplevel, revision)?;
                (Some(req.base_ref.clone()), r.oid)
            }
            (None, Some((branch, oid))) => (Some(branch), oid),
            (None, None) => {
                let r = git.resolve_commit(&repo.toplevel, &req.base_ref)?;
                (r.full_ref, r.oid)
            }
        };
        let path = self.layout.worktree_path(&repo.repo_id, name);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(GitError::Conflict(format!(
                "reserved path {} already exists; it is preserved until reconciled",
                path.display()
            )));
        }
        let branch_short = format!("{MANAGED_BRANCH_PREFIX}{name}");
        let branch_full = format!("refs/heads/{branch_short}");
        if req.mode == CheckoutMode::Branch {
            let exists = git
                .cmd(&repo.toplevel)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(&branch_full)
                .run_allow_fail()?
                .success();
            if exists {
                return Err(GitError::Conflict(format!(
                    "managed branch {branch_short} already exists"
                )));
            }
        }
        std::fs::create_dir_all(self.layout.repo_dir(&repo.repo_id))?;

        let common_dir_pin = crate::registry::DirPin::capture(&repo.common_dir);
        // Not pinned: these reads look at the main checkout, a different folder, and keep the
        // pin only when it resolves to this repository's common dir and id; a mismatch drops
        // it, it never writes.
        let original_checkout_pin = common_dir_pin.as_ref().and_then(|cd_pin| {
            let entries = self.git_worktrees(&cd_pin.path).ok()?;
            let main = entries.first()?;
            if main.bare || main.prunable.is_some() {
                return None;
            }
            let main_pin = crate::registry::DirPin::capture(&main.path)?;
            let id = RepoIdentity::discover(&self.git, &main_pin.path).ok()?;
            if tamma_core::paths::simplified(&id.common_dir) != cd_pin.path.as_path()
                || id.repo_id != repo.repo_id
                || id.toplevel != main_pin.path
            {
                return None;
            }
            Some(main_pin)
        });

        let now = tamma_core::now_rfc3339();
        let record = WorktreeRecord {
            worktree_id: uuid::Uuid::now_v7().to_string(),
            repo_id: repo.repo_id.clone(),
            repo_common_dir: repo.common_dir.clone(),
            common_dir_pin,
            original_checkout_pin,
            workflow_id: req.workflow_id.clone(),
            worktree_path: path.clone(),
            mode: req.mode,
            branch: (req.mode == CheckoutMode::Branch).then(|| branch_full.clone()),
            requested_base_ref: req.base_ref.clone(),
            resolved_base_ref: resolved_ref,
            resolved_base_oid: resolved_oid.clone(),
            started_from_origin,
            head: None,
            ownership_state: Ownership::Pending,
            operation_id: uuid::Uuid::now_v7().to_string(),
            generation: 0,
            created_at: now.clone(),
            updated_at: now,
            note: None,
            setup: None,
            deps: None,
        };
        // Durable intent before any Git I/O.
        self.mutate(|m| {
            m.worktrees.push(record.clone());
            Ok(())
        })?;

        let reason = format!("tamma-op:{}", record.operation_id);
        let mut cmd = git.cmd(&repo.toplevel).args([
            "worktree",
            "add",
            "--lock",
            "--reason",
            reason.as_str(),
        ]);
        cmd = match req.mode {
            CheckoutMode::Branch => cmd.args(["-b", branch_short.as_str()]),
            CheckoutMode::Detached => cmd.arg("--detach"),
        };
        let cmd = cmd.arg("--end-of-options").arg(&path).arg(&resolved_oid);
        if let (Some(hook), Some(_)) = (&self.config.before_worktree_add, &locked) {
            (hook.0)();
        }
        let added = match &locked {
            Some(locked) => locked.still_pinned().and_then(|()| cmd.run()),
            None => cmd.run(),
        };
        if let Err(e) = added {
            // Git did not register a checkout; drop the intent. A partially created directory
            // is removed only when it is empty.
            let _ = std::fs::remove_dir(&path);
            self.mutate(|m| {
                m.worktrees.retain(|w| w.worktree_id != record.worktree_id);
                Ok(())
            })?;
            return Err(e);
        }
        if self.config.fail_point == Some(FailPoint::AfterWorktreeAdd) {
            return Err(GitError::FailPoint("after_worktree_add"));
        }

        // The new checkout is read through its own `.git` file (not the pinned Git); the
        // repository's worktree list through the pinned one.
        let head = self.git.head(&path)?;
        // What its commits, merges and pushes are checked against later, taken before any
        // agent works in it. Without it, the checkout must have the plain layout and no
        // guarded settings of its own.
        let repo_state = crate::repo_guard::snapshot(&self.git, &path).ok();
        let entries = parse_worktree_porcelain(
            &git.cmd(&repo.toplevel)
                .args(["worktree", "list", "--porcelain", "-z"])
                .run()?
                .stdout,
        );
        let registered = entries.iter().find(|e| same_path(&e.path, &path));
        let verified = head.as_deref() == Some(resolved_oid.as_str())
            && registered.is_some_and(|e| match req.mode {
                CheckoutMode::Branch => e.branch.as_deref() == Some(branch_full.as_str()),
                CheckoutMode::Detached => e.detached,
            });
        self.mutate(|m| {
            let rec = m
                .worktree_mut(&record.worktree_id)
                .ok_or_else(|| GitError::Registry("intent row vanished".into()))?;
            rec.head = head.clone();
            rec.updated_at = tamma_core::now_rfc3339();
            if verified {
                rec.ownership_state = Ownership::Active;
                rec.generation = 1;
                if let Some(state) = repo_state.clone() {
                    m.repo_states.insert(record.worktree_id.clone(), state);
                }
            } else {
                rec.ownership_state = Ownership::Orphaned;
                rec.note = Some("post-create verification failed".into());
            }
            Ok(())
        })?;
        if !verified {
            return Err(GitError::Conflict(format!(
                "worktree at {} did not verify at {}; preserved as orphaned",
                path.display(),
                resolved_oid
            )));
        }
        Ok((self.get(&record.worktree_id)?, repo.toplevel))
    }

    /// Fetches the remote's default branch: `origin`, else the only remote; the default comes
    /// from `refs/remotes/<remote>/HEAD`, else `main`, else `master`. `None` when there is no
    /// remote or every fetch failed.
    fn fetch_origin_default(&self, git: &Git, repo: &Path) -> Option<(String, String)> {
        let remotes = git.cmd(repo).arg("remote").run().ok()?.text();
        let remotes: Vec<&str> = remotes.lines().filter(|l| !l.is_empty()).collect();
        let remote = match remotes.as_slice() {
            [only] => *only,
            many => *many.iter().find(|r| **r == "origin")?,
        }
        .to_owned();
        let head = git
            .cmd(repo)
            .args(["symbolic-ref", "--quiet"])
            .arg(format!("refs/remotes/{remote}/HEAD"))
            .run_allow_fail()
            .ok()
            .filter(|o| o.success())
            .and_then(|o| {
                o.text()
                    .strip_prefix(&format!("refs/remotes/{remote}/"))
                    .map(str::to_owned)
            });
        let candidates = match head {
            Some(branch) => vec![branch],
            None => vec!["main".to_owned(), "master".to_owned()],
        };
        candidates
            .into_iter()
            .find(|branch| self.fetch_remote_branch(git, repo, &remote, branch).is_ok())
            .map(|branch| (remote, branch))
    }

    /// One record by id.
    pub fn get(&self, worktree_id: &str) -> Result<WorktreeRecord> {
        self.read(|m| m.worktree(worktree_id).cloned())
            .ok_or_else(|| GitError::NotFound(format!("worktree {worktree_id}")))
    }

    /// Managed worktrees, optionally limited to the repository containing `repo_path`.
    pub fn list(&self, repo_path: Option<&Path>) -> Result<Vec<WorktreeRecord>> {
        let repo_id = match repo_path {
            Some(p) => Some(RepoIdentity::discover(&self.git, p)?.repo_id),
            None => None,
        };
        Ok(self.read(|m| {
            m.worktrees
                .iter()
                .filter(|w| repo_id.as_ref().is_none_or(|id| *id == w.repo_id))
                .cloned()
                .collect()
        }))
    }

    /// Removes a managed worktree. Dirty checkouts are refused unless `force`; unregistered
    /// paths (foreign content) are never deleted.
    pub fn remove(&self, worktree_id: &str, opts: &RemoveOptions) -> Result<RemoveOutcome> {
        self.remove_inner(worktree_id, opts, None, None, false, false)
    }

    /// Removes only a clean checkout, to free its space: the run branch is always kept (with
    /// every commit on it, whatever `head` was recorded), and every checkpoint of the worktree
    /// (its pinned refs and its record) is kept, so undo and resume still work. Dirty checkouts
    /// are refused, and so is one whose commit no ref holds (a commit made on a detached HEAD),
    /// which removing the checkout would leave unreachable.
    pub fn remove_checkout_only(&self, worktree_id: &str) -> Result<RemoveOutcome> {
        self.remove_inner(
            worktree_id,
            &RemoveOptions::default(),
            None,
            None,
            true,
            true,
        )
    }

    /// Older runs left their checkpoint commit checked out after local integration.
    pub fn prune_merged(&self, repo: &Path) -> Result<()> {
        let target = self
            .git
            .cmd(repo)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .run_allow_fail()?;
        if !target.success() || is_managed_branch(&target.text()) {
            return Ok(());
        }
        let base = target.text();
        for rec in self.list(Some(repo))? {
            let Some(branch) = &rec.branch else { continue };
            let tip = self
                .git
                .cmd(repo)
                .args(["rev-parse", "--verify", branch])
                .run_allow_fail()?;
            if !tip.success() {
                continue;
            }
            let head = tip.text();
            if self
                .checkpoints(&rec.worktree_id)
                .iter()
                .filter(|cp| cp.run_id == rec.workflow_id && cp.turn_id.starts_with("implement-g"))
                .any(|cp| {
                    cp.after.as_ref().is_some_and(|s| s.commit == head)
                        || self
                            .git
                            .cmd(repo)
                            .args([
                                "rev-parse",
                                "--verify",
                                &crate::checkpoint::pin_ref(&cp.checkpoint_id, "reviewed"),
                            ])
                            .run_allow_fail()
                            .is_ok_and(|r| r.success() && r.text() == head)
                })
                && self.git.is_ancestor(repo, &head, &base)?
            {
                // A dirty or switched checkout remains available to the operator.
                let _ = self.remove_merged(&rec.worktree_id, &base, &head);
            }
        }
        Ok(())
    }

    /// Remove a clean checkout only while its exact reviewed tip is integrated.
    pub fn remove_merged(&self, id: &str, base: &str, head: &str) -> Result<RemoveOutcome> {
        self.remove_inner(
            id,
            &RemoveOptions::default(),
            Some((Some(base), head)),
            None,
            false,
            false,
        )
    }

    /// Remove a clean checkout whose exact reviewed tip was merged remotely on the forge
    /// (without fast-forwarding the local base branch).
    pub fn remove_remotely_merged(&self, id: &str, head: &str) -> Result<RemoveOutcome> {
        self.remove_inner(
            id,
            &RemoveOptions::default(),
            Some((None, head)),
            None,
            false,
            false,
        )
    }

    /// Capture the current checkout, retaining its pins after removal. Refuse
    /// removal when the snapshot cannot represent all eligible working files.
    pub fn capture_failed(&self, id: &str) -> Result<crate::TurnCheckpoint> {
        let rec = self.active(id)?;
        let last = self.checkpoints(id).pop();
        let cp = match last {
            Some(cp) if cp.after.is_none() => cp,
            previous => self.begin_revision(
                id,
                &rec.workflow_id,
                &format!("failure-{}", uuid::Uuid::now_v7()),
                previous.as_ref().map(|p| p.checkpoint_id.as_str()),
            )?,
        };
        self.checkpoint_end(&cp.checkpoint_id)
    }

    /// Remove only the checkout represented by the durable recovery record. `keep_branch`
    /// leaves the run branch in place (it was pushed or has a pull request).
    pub fn remove_failed(
        &self,
        cp: &crate::TurnCheckpoint,
        keep_branch: bool,
    ) -> Result<RemoveOutcome> {
        let opts = RemoveOptions {
            force: true,
            expected_generation: Some(cp.generation),
        };
        self.remove_inner(&cp.worktree_id, &opts, None, Some(cp), keep_branch, false)
    }

    /// Whether the run branch has a remote-tracking ref, i.e. it was pushed.
    pub fn branch_pushed(&self, rec: &WorktreeRecord) -> Result<bool> {
        let Some(short) = rec
            .branch
            .as_deref()
            .map(|b| b.trim_start_matches("refs/heads/"))
        else {
            return Ok(false);
        };
        let out = self
            .git
            .cmd(&rec.repo_common_dir)
            .args(["for-each-ref", "--format=%(refname)", "refs/remotes/"])
            .run()?;
        Ok(out.text().lines().any(|r| {
            r.strip_prefix("refs/remotes/")
                .and_then(|r| r.split_once('/'))
                .is_some_and(|(_, name)| name == short)
        }))
    }

    /// Makes a run's checkout again at its recorded path after it was removed outside Tamma,
    /// from the run's saved change (`head`, its commit, with `tree`, its tree) and the run's
    /// branch. With both, the checkout is on the branch with its files and index set to `tree`
    /// (a saved change is a commit the branch does not have yet); with the branch gone, on a new
    /// branch of that name at `head`; with the change gone, on the branch as it is, which does
    /// not hold the change. Returns the path and whether it holds the change. The record is
    /// active again. Refused, with nothing written, when something is at the path or neither
    /// the change nor the branch is left.
    pub fn recreate_missing(
        &self,
        worktree_id: &str,
        head: &str,
        tree: &str,
    ) -> Result<(PathBuf, bool)> {
        let rec = self.get(worktree_id)?;
        let _guard = self.lock_record(&rec);
        if std::fs::symlink_metadata(&rec.worktree_path).is_ok() {
            return Err(GitError::Conflict(
                "Something is at the run's checkout path".into(),
            ));
        }
        let (branch_ref, branch) = rec
            .branch
            .as_deref()
            .and_then(|reference| {
                reference
                    .strip_prefix("refs/heads/")
                    .map(|branch| (reference, branch))
            })
            .ok_or_else(|| GitError::Conflict("Missing run branch".into()))?;
        let exists = |name: &str| -> Result<bool> {
            Ok(self
                .git
                .cmd(&rec.repo_common_dir)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options", name])
                .run_allow_fail()?
                .success())
        };
        let has_change =
            exists(&format!("{head}^{{commit}}"))? && exists(&format!("{tree}^{{tree}}"))?;
        let from_branch = exists(branch_ref)?;
        if !has_change && !from_branch {
            return Err(GitError::Conflict(
                "Nothing is left to make the run's checkout from".into(),
            ));
        }
        self.forget_stale_entry(&rec)?;
        let add = self.git.cmd(&rec.repo_common_dir).args([
            "worktree",
            "add",
            "--lock",
            "--reason",
            &format!("tamma-op:{}", rec.operation_id),
        ]);
        if from_branch {
            // Git refuses a branch checked out elsewhere. Never force or reset it.
            add.arg("--end-of-options")
                .arg(&rec.worktree_path)
                .arg(branch)
                .run()?;
        } else {
            add.args(["-b", branch, "--end-of-options"])
                .arg(&rec.worktree_path)
                .arg(head)
                .run()?;
        }
        let on_branch = self
            .git
            .cmd(&rec.worktree_path)
            .args(["symbolic-ref", "HEAD"])
            .run_allow_fail()?;
        if !on_branch.success() || on_branch.text() != branch_ref {
            let _ = self
                .git
                .cmd(&rec.repo_common_dir)
                .args(["worktree", "unlock", "--end-of-options"])
                .arg(&rec.worktree_path)
                .run();
            let _ = self
                .git
                .cmd(&rec.repo_common_dir)
                .args(["worktree", "remove", "--end-of-options"])
                .arg(&rec.worktree_path)
                .run();
            return Err(GitError::Conflict(
                "Run branch changed while making its checkout again".into(),
            ));
        }
        if from_branch && has_change {
            self.git
                .cmd(&rec.worktree_path)
                .args(["read-tree", "--reset", "-u", tree])
                .run()?;
        }
        let now_head = self.git.head(&rec.worktree_path)?;
        self.mutate(|m| {
            if let Some(r) = m.worktree_mut(worktree_id) {
                r.ownership_state = Ownership::Active;
                r.head = now_head;
                r.note = Some("made again from the run branch".into());
                r.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })?;
        Ok((rec.worktree_path, has_change))
    }

    /// Forgets a run's checkout record whose folder is gone and that [`Self::recreate_missing`]
    /// could not make again, so the run can make a new checkout. Refused while anything is at
    /// its path.
    pub fn forget_missing(&self, worktree_id: &str) -> Result<()> {
        let rec = self.get(worktree_id)?;
        let _guard = self.lock_record(&rec);
        if std::fs::symlink_metadata(&rec.worktree_path).is_ok() {
            return Err(GitError::Conflict(
                "Something is at the run's checkout path".into(),
            ));
        }
        self.forget_stale_entry(&rec)?;
        self.mutate(|m| {
            m.worktrees.retain(|w| w.worktree_id != worktree_id);
            m.repo_states.remove(worktree_id);
            Ok(())
        })
    }

    /// Git still lists a checkout whose folder was deleted, and Tamma's `tamma-op` lock on it
    /// keeps `git worktree prune` from forgetting it: unlock that one entry (its folder is
    /// gone, checked by the caller), then prune entries whose folders are gone.
    fn forget_stale_entry(&self, rec: &WorktreeRecord) -> Result<()> {
        // Refused when Git lists no such entry, or it is not locked: nothing to unlock then.
        self.git
            .cmd(&rec.repo_common_dir)
            .args(["worktree", "unlock", "--end-of-options"])
            .arg(&rec.worktree_path)
            .run_allow_fail()?;
        self.git
            .cmd(&rec.repo_common_dir)
            .args(["worktree", "prune"])
            .run()?;
        Ok(())
    }

    /// Recreate the same checkout and index when a failed workflow is resumed.
    pub fn resume_archived(&self, rec: &WorktreeRecord, checkpoint: &str) -> Result<()> {
        let _guard = self.lock_record(rec);
        let cp = self.checkpoint(checkpoint)?;
        if cp.worktree_id != rec.worktree_id || cp.generation != rec.generation {
            return Err(GitError::Conflict(
                "The archive does not belong to this checkout".into(),
            ));
        }
        if self.get(&rec.worktree_id).is_ok() {
            return self.mutate(|m| {
                if let Some(stored) = m.checkpoint_mut(checkpoint) {
                    stored.turn_id = format!("failure-{checkpoint}");
                }
                Ok(())
            });
        }
        let snap = cp
            .after
            .as_ref()
            .ok_or_else(|| GitError::Conflict("Missing failure snapshot".into()))?;
        let head = snap
            .head
            .as_deref()
            .ok_or_else(|| GitError::Conflict("Missing failure HEAD".into()))?;
        let index = snap
            .index_tree
            .as_deref()
            .ok_or_else(|| GitError::Conflict("Missing failure index".into()))?;
        let (branch_ref, branch) = rec
            .branch
            .as_deref()
            .and_then(|reference| {
                reference
                    .strip_prefix("refs/heads/")
                    .map(|branch| (reference, branch))
            })
            .ok_or_else(|| GitError::Conflict("Missing run branch".into()))?;
        let tip = self
            .git
            .cmd(&rec.repo_common_dir)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                branch_ref,
            ])
            .run_allow_fail()?;
        if tip.success() && tip.text() != head {
            return Err(GitError::Conflict(
                "The retained run branch moved since the failure was archived".into(),
            ));
        }
        let add = self.git.cmd(&rec.repo_common_dir).args([
            "worktree",
            "add",
            "--no-checkout",
            "--lock",
            "--reason",
            &format!("tamma-op:{}", rec.operation_id),
        ]);
        if tip.success() {
            // Git refuses an existing branch checked out elsewhere. Never force or reset it.
            add.arg("--end-of-options")
                .arg(&rec.worktree_path)
                .arg(branch)
                .run()?;
        } else {
            add.args(["-b", branch, "--end-of-options"])
                .arg(&rec.worktree_path)
                .arg(head)
                .run()?;
        }
        let actual_branch = self
            .git
            .cmd(&rec.worktree_path)
            .args(["symbolic-ref", "HEAD"])
            .run_allow_fail()?;
        let actual_head = self.git.head(&rec.worktree_path)?;
        if !actual_branch.success()
            || actual_branch.text() != branch_ref
            || actual_head.as_deref() != Some(head)
        {
            // An external ref edit can race the check above. Preserve the changed branch.
            let _ = self
                .git
                .cmd(&rec.repo_common_dir)
                .args(["worktree", "unlock", "--end-of-options"])
                .arg(&rec.worktree_path)
                .run();
            let _ = self
                .git
                .cmd(&rec.repo_common_dir)
                .args(["worktree", "remove", "--end-of-options"])
                .arg(&rec.worktree_path)
                .run();
            return Err(GitError::Conflict(
                "Run branch changed while restoring its checkout".into(),
            ));
        }
        self.git
            .cmd(&rec.worktree_path)
            .args(["read-tree", "--reset", "-u", &snap.tree])
            .run()?;
        self.git
            .cmd(&rec.worktree_path)
            .args(["read-tree", index])
            .run()?;
        self.mutate(|m| {
            m.worktrees.push(rec.clone());
            // A resumed implementation must seal its new edits into a fresh
            // checkpoint. Leave the failed attempt visible under its own id.
            if let Some(stored) = m.checkpoint_mut(checkpoint) {
                stored.turn_id = format!("failure-{checkpoint}");
            }
            Ok(())
        })
    }

    /// Refuses when no ref (a branch, tag, remote branch or checkpoint pin) contains the
    /// checkout's HEAD: removing only the checkout would leave that commit unreachable.
    fn ensure_head_is_held(&self, rec: &WorktreeRecord) -> Result<()> {
        // Two read-only queries (`rev-parse`, `for-each-ref`): they change nothing, so they
        // record no act event and are listed as such in docs/spec/act-sites.v1.json.
        let head = self
            .git
            .cmd(&rec.worktree_path)
            .args(["rev-parse", "--verify", "HEAD"])
            .run()?
            .text();
        let holders = self
            .git
            .cmd(&rec.repo_common_dir)
            .args([
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
            ])
            .arg(&head)
            .run()?
            .text();
        if holders.is_empty() {
            return Err(GitError::Conflict(format!(
                "The checkout's commit {head} is on no branch or checkpoint. Checkout kept at {}.",
                rec.worktree_path.display()
            )));
        }
        Ok(())
    }

    fn remove_inner(
        &self,
        worktree_id: &str,
        opts: &RemoveOptions,
        merged: Option<(Option<&str>, &str)>,
        failure: Option<&crate::TurnCheckpoint>,
        keep_branch: bool,
        keep_checkpoints: bool,
    ) -> Result<RemoveOutcome> {
        let rec = self.get(worktree_id)?;
        let _guard = self.lock_record(&rec);
        let rec = self.get(worktree_id)?;
        if let Some(cp) = failure {
            let snap = self.snapshot(&rec.worktree_path)?;
            if !cp.after.as_ref().is_some_and(|after| {
                after.tree == snap.tree
                    && after.index_tree == snap.index_tree
                    && after.head == snap.head
            }) || snap.index_tree.is_none()
                || snap.conflicted
                || !snap.skipped.is_empty()
                || rec.branch.as_deref()
                    != Some(
                        &self
                            .git
                            .cmd(&rec.worktree_path)
                            .args(["symbolic-ref", "HEAD"])
                            .run()?
                            .text(),
                    )
            {
                return Err(GitError::Conflict(
                    "Checkout changed during failure capture".into(),
                ));
            }
            if let Some(index) = snap.index_tree {
                self.git
                    .cmd(&rec.repo_common_dir)
                    .args([
                        "update-ref",
                        &crate::checkpoint::pin_ref(&cp.checkpoint_id, "index"),
                        &index,
                    ])
                    .run()?;
            }
        }
        if let Some((base, head)) = merged {
            let branch = rec
                .branch
                .as_ref()
                .ok_or_else(|| GitError::Conflict("Missing run branch".into()))?;
            let git = self.git();
            let ancestor_ok = match base {
                Some(base) => git.is_ancestor(&rec.repo_common_dir, head, base)?,
                None => true,
            };
            if git
                .cmd(&rec.repo_common_dir)
                .args(["rev-parse", branch])
                .run()?
                .text()
                != head
                || !ancestor_ok
                || (rec.worktree_path.exists()
                    && git
                        .cmd(&rec.worktree_path)
                        .args(["symbolic-ref", "HEAD"])
                        .run()?
                        .text()
                        != *branch)
            {
                return Err(GitError::Conflict(format!(
                    "Run branch changed. Checkout kept at {}.",
                    rec.worktree_path.display()
                )));
            }
        }

        if let Some(expected) = opts.expected_generation {
            if expected != rec.generation {
                return Err(GitError::Conflict(format!(
                    "generation is {}, expected {expected}",
                    rec.generation
                )));
            }
        }
        let repo_dir = &rec.repo_common_dir;
        let entries = self.git_worktrees(repo_dir)?;
        let registered = entries
            .iter()
            .any(|e| same_path(&e.path, &rec.worktree_path));
        if registered {
            if !opts.force {
                if let Some(dirt) = self.dirt(&rec.worktree_path)? {
                    return Err(GitError::Dirty {
                        path: rec.worktree_path.clone(),
                        nested: matches!(dirt, Dirt::Nested(_)),
                    });
                }
            }
            if keep_branch {
                self.ensure_head_is_held(&rec)?;
            }
            // A setup still running in the checkout would keep writing into it.
            self.stop_setup(&rec.worktree_id);
            // Unlink read-only dependency symlinks cleanly before Git removes the worktree so
            // the original checkout's dependencies are never touched. Abort if cleanup fails.
            if let Some(deps) = &rec.deps {
                if deps.mode == crate::deps::DepsMode::Linked {
                    for rel in &deps.dep_entries {
                        crate::deps::remove_worktree_dep_entry(&rec.worktree_path, rel)?;
                    }
                }
            }
            let _ = self
                .git
                .cmd(repo_dir)
                .args(["worktree", "unlock", "--end-of-options"])
                .arg(&rec.worktree_path)
                .run_allow_fail();
            let mut cmd = self.git.cmd(repo_dir).args(["worktree", "remove"]);
            if opts.force {
                cmd = cmd.arg("--force");
            }
            cmd.arg("--end-of-options").arg(&rec.worktree_path).run()?;
        } else if std::fs::symlink_metadata(&rec.worktree_path).is_ok() {
            return Err(GitError::Conflict(format!(
                "{} exists but is not a registered worktree; it is preserved",
                rec.worktree_path.display()
            )));
        }

        let mut branch_retained = None;
        if let Some(branch) = &rec.branch {
            let tip = self
                .git
                .cmd(repo_dir)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(branch)
                .run_allow_fail()?;
            if tip.success() {
                let short = branch.trim_start_matches("refs/heads/");
                let tip_oid = tip.text();
                if keep_branch {
                    branch_retained = Some(short.to_owned());
                } else if let Some(expected) = merged
                    .map(|(_, head)| head)
                    .or_else(|| failure.and_then(|cp| cp.after.as_ref()?.head.as_deref()))
                {
                    self.git
                        .cmd(repo_dir)
                        .args(["update-ref", "-d", branch, expected])
                        .run()?;
                } else if tip_oid == rec.resolved_base_oid
                    || rec.head.as_deref() == Some(tip_oid.as_str())
                {
                    self.git
                        .cmd(repo_dir)
                        .args(["branch", "-D", "--end-of-options", short])
                        .run()?;
                } else {
                    branch_retained = Some(short.to_owned());
                }
            }
        }

        let retain = |cp: &crate::TurnCheckpoint| {
            keep_checkpoints || ((merged.is_some() || failure.is_some()) && cp.after.is_some())
        };
        let pins: Vec<String> = self.read(|m| {
            m.checkpoints
                .iter()
                .filter(|c| c.worktree_id == rec.worktree_id && !retain(c))
                .flat_map(|c| c.pin_refs())
                .collect()
        });
        for pin in pins {
            let _ = self
                .git
                .cmd(repo_dir)
                .args(["update-ref", "-d", "--end-of-options"])
                .arg(&pin)
                .run_allow_fail();
        }
        self.stop_setup(&rec.worktree_id);
        let _ = std::fs::remove_file(self.setup_log_path(&rec.worktree_id));
        self.remove_scratch(&rec.worktree_id);
        self.mutate(|m| {
            m.worktrees.retain(|w| w.worktree_id != rec.worktree_id);
            m.repo_states.remove(&rec.worktree_id);
            m.checkpoints
                .retain(|c| c.worktree_id != rec.worktree_id || retain(c));
            if m.checkpoints
                .iter()
                .any(|c| c.worktree_id == rec.worktree_id)
            {
                m.archived_repos
                    .insert(rec.worktree_id.clone(), rec.repo_common_dir.clone());
            }
            Ok(())
        })?;
        Ok(RemoveOutcome {
            worktree_id: rec.worktree_id.clone(),
            removed_path: rec.worktree_path.clone(),
            branch_retained,
        })
    }

    /// The git a managed worktree's commits, merges and pushes run with
    /// ([`crate::repo_guard::guard`]): its git folders and own settings must be as recorded
    /// when it was made, every filter is off, only the usual transports are allowed, and no
    /// hook runs (`core.hooksPath` is an empty folder). Fails closed.
    pub fn guarded_git(&self, rec: &WorktreeRecord) -> Result<Git> {
        let recorded = self.read(|m| m.repo_states.get(&rec.worktree_id).cloned());
        // `<repo>/.git` → the person's checkout the worktree was made from.
        let original = rec.repo_common_dir.parent();
        let git =
            crate::repo_guard::guard(&self.git, &rec.worktree_path, original, recorded.as_ref())?;
        Ok(git.with_defaults(self.no_hooks_option()?))
    }

    /// `-c core.hooksPath=<an empty folder Tamma owns>`: no hook runs.
    pub(crate) fn no_hooks_option(&self) -> Result<[std::ffi::OsString; 2]> {
        let mut v = std::ffi::OsString::from("core.hooksPath=");
        v.push(self.empty_hooks_dir()?.as_os_str());
        Ok(["-c".into(), v])
    }

    /// Locks the repository a record belongs to.
    pub(crate) fn lock_record(&self, rec: &WorktreeRecord) -> RepoGuard {
        self.locks.lock(&RepoIdentity {
            common_dir: rec.repo_common_dir.clone(),
            repo_id: rec.repo_id.clone(),
            toplevel: rec.repo_common_dir.clone(),
        })
    }

    /// Commit a managed child and merge its head into the parent checkout. A parent Tamma does
    /// not manage (the person's own checkout) is never written: its branch is fast-forwarded
    /// only when nothing has it checked out, else the work waits on the child's branch.
    ///
    /// Everything goes through the staged-secret guard: the commits the child already has over
    /// the parent's branch are checked before anything is committed, and uncommitted work is
    /// committed by [`Workspace::commit_child`]. A secret file stops it with
    /// [`GitError::SecretBlocked`] and nothing is committed or lands. Every git command runs
    /// with [`Workspace::guarded_git`]: no hook runs (there is no one to ask, and #356's rule
    /// asks before any hook runs), no filter, and the checkout's settings as recorded.
    pub fn merge_back(
        &self,
        id: &str,
        parent: &Path,
        expected_branch: Option<&str>,
    ) -> Result<MergeBack> {
        let rec = self.active(id)?;
        let _guard = self.lock_record(&rec);
        let child = rec.worktree_path.as_path();
        let source = RepoIdentity::discover(&self.git, child)?;
        if source.common_dir != rec.repo_common_dir || source.toplevel != child {
            return Err(GitError::Conflict(
                "Child checkout changed since the fork".into(),
            ));
        }
        let target = RepoIdentity::discover(&self.git, parent)?;
        if target.common_dir != rec.repo_common_dir
            || target.toplevel != tamma_core::paths::canonicalize(parent)?
        {
            return Err(GitError::Conflict("Parent checkout changed".into()));
        }
        let branch = |path: &Path| {
            self.git
                .cmd(path)
                .args(["symbolic-ref", "-q", "HEAD"])
                .run()
                .map(|o| o.text())
        };
        let parent_branch = branch(parent)?;
        if rec.branch.as_deref() != Some(branch(child)?.as_str())
            || expected_branch.is_some_and(|b| b != parent_branch)
        {
            return Err(GitError::Conflict(
                "Checkout branch changed since the fork".into(),
            ));
        }
        let child_branch = rec
            .branch
            .as_deref()
            .and_then(|b| b.strip_prefix("refs/heads/"))
            .ok_or_else(|| GitError::Conflict("The child checkout has no branch".into()))?
            .to_owned();
        let parent_rec = self.read(|m| {
            m.worktrees
                .iter()
                .find(|w| {
                    w.ownership_state == crate::Ownership::Active
                        && same_path(&w.worktree_path, parent)
                })
                .cloned()
        });
        let git = self.guarded_git(&rec)?;
        let parent_git = match &parent_rec {
            Some(p) => Some(self.guarded_git(p)?),
            None => None,
        };
        if let Some(pg) = &parent_git {
            if !pg
                .cmd(parent)
                .args(["status", "--porcelain=v1", "--untracked-files=no"])
                .run()?
                .stdout
                .is_empty()
            {
                return Err(GitError::Conflict(
                    "The parent checkout has uncommitted changes. Commit them, then merge again"
                        .into(),
                ));
            }
            let nested = nested::changed(pg, parent, false)?;
            if !nested.is_empty() {
                return Err(GitError::ParentNested(nested));
            }
        }
        let target = if parent_git.is_some() {
            parent_branch.as_str()
        } else {
            expected_branch.unwrap_or(&parent_branch)
        };
        if parent_git.is_none() && target.is_empty() {
            return Err(GitError::Conflict(
                "The parent checkout is not on a branch to merge into".into(),
            ));
        }
        let tip = self
            .git
            .cmd(parent)
            .args([
                "rev-parse",
                "-q",
                "--verify",
                "--end-of-options",
                &format!("{target}^{{commit}}"),
            ])
            .run_allow_fail()?;
        let tip = tip.success().then(|| tip.text()).filter(|t| !t.is_empty());
        // What the child already committed over the parent's branch, commit by commit (a
        // secret committed and deleted again too), before anything is committed on top.
        if let Some(head) = hygiene::head_commit(&git, child)? {
            hygiene::guard(
                &hygiene::range_changes(&git, child, tip.as_deref(), &head)?,
                hygiene::Guarded::Commit,
            )?;
        }
        let dirty = !git
            .cmd(child)
            .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .run()?
            .stdout
            .is_empty();
        if dirty {
            // Checks the commit it makes (before..after); with the range above, that is
            // everything the parent's branch gains.
            self.commit_child(&git, child, &child_branch)?;
        }
        let oid = git.resolve_commit(child, "HEAD")?.oid;
        let Some(pg) = parent_git else {
            let landing = self.land_local(parent, target, &oid)?;
            let message = (landing == Landing::ReadyToMerge)
                .then(|| ready_to_merge_message(rec.branch.as_deref().unwrap_or_default(), target));
            return Ok(MergeBack {
                commit: oid,
                landing,
                message,
            });
        };
        let out = pg
            .cmd(parent)
            .checkpoint_identity()
            .args(["merge", "--no-edit", "--no-autostash", "--no-verify", &oid])
            .run_allow_fail()?;
        if !out.success() {
            let conflicts = pg
                .cmd(parent)
                .args(["diff", "--name-only", "--diff-filter=U", "--"])
                .run()?
                .text();
            if !conflicts.is_empty() {
                pg.cmd(parent).args(["merge", "--abort"]).run()?;
                return Err(GitError::Conflict(format!(
                    "Merge conflicts in {conflicts}"
                )));
            }
            return Err(GitError::Conflict(format!("Merge failed: {}", out.stderr)));
        }
        Ok(MergeBack {
            commit: oid,
            landing: Landing::Merged,
            message: None,
        })
    }

    /// Stages (as `git add -A`) and commits everything in a delegated child's checkout
    /// (on `branch`), through the staged-secret guard, with no hook. What `add -A` would stage is checked by
    /// name before anything is staged (a secret file is never read or hashed), and the staged
    /// set again before the commit: a secret is unstaged again and nothing is committed. The
    /// commit is checked after; a secret then, or a commit that failed after moving the
    /// branch, is taken back, and the index is put back as it was.
    fn commit_child(&self, git: &Git, child: &Path, branch: &str) -> Result<()> {
        let empty = self.empty_hooks_dir()?;
        hygiene::guard(&hygiene::pending(git, child)?, hygiene::Guarded::Commit)?;
        let before = hygiene::head_commit(git, child)?;
        // Whatever stops the commit, the index goes back to what it was, not to `HEAD`: the
        // agent may have staged a version that is nowhere else. Nothing stays committed either
        // way, so this is best effort.
        let index = SavedIndex::read(git, child)?;
        let unstage = || {
            if let Err(error) = index.restore() {
                tracing::warn!(%error, "the index was not put back after a failed commit");
            }
        };
        // A failed `git add` can leave part of the changes staged: the next commit made in the
        // checkout must not record them. After it, exactly what is staged is checked (something
        // may have appeared since).
        let staged = nested::stage(git, child, None, nested::Stage::All)
            .and_then(|()| hygiene::staged(git, child))
            .and_then(|set| hygiene::guard(&set, hygiene::Guarded::Commit));
        if let Err(e) = staged {
            unstage();
            return Err(e);
        }
        // The index goes back even when the commit cannot be taken back; that error is returned.
        let take_back = |now: Option<String>| -> Result<()> {
            let undone = match now.filter(|n| Some(n.as_str()) != before.as_deref()) {
                Some(now) => {
                    hygiene::undo_commit(git, child, branch, &now, before.as_deref(), &empty)
                }
                None => Ok(()),
            };
            unstage();
            undone
        };
        let committed = match hygiene::commit_index_as(
            git,
            child,
            "Commit delegated thread changes",
            hygiene::Hooks::Off { empty_dir: &empty },
            true,
        ) {
            Ok(hygiene::Ran::Done(after)) => Ok(after),
            // Its output can name files: it stays here.
            Ok(hygiene::Ran::Failed(_)) => Err(GitError::Conflict(
                "The delegated thread's changes could not be committed".into(),
            )),
            Err(e) => Err(e),
        };
        let after = match committed {
            Ok(after) => after,
            Err(e) => {
                // Failed or errored, the commit may have been made: it is taken back if `HEAD`
                // can still be read, and the index goes back either way.
                match hygiene::head_commit(git, child) {
                    Ok(now) => take_back(now)?,
                    Err(_) => unstage(),
                }
                return Err(e);
            }
        };
        let checked = hygiene::range_changes(git, child, before.as_deref(), &after)
            .and_then(|set| hygiene::guard(&set, hygiene::Guarded::Commit));
        if let Err(e) = checked {
            take_back(Some(after))?;
            return Err(e);
        }
        Ok(())
    }

    /// Moves a clean, detached managed worktree to the freshly fetched remote default branch.
    /// `Ok(false)` leaves it as it is: it has a branch, holds edits, someone committed in it or
    /// switched it to a branch since it was last placed (noted on the record), or there is no
    /// remote.
    pub fn refresh_detached_from_origin(&self, worktree_id: &str) -> Result<bool> {
        let rec = self.get(worktree_id)?;
        if rec.mode != CheckoutMode::Detached
            || rec.ownership_state != Ownership::Active
            || self.is_dirty(&rec.worktree_path)?
        {
            return Ok(false);
        }
        let repo = RepoIdentity::discover(&self.git, &rec.worktree_path)?;
        // Network I/O happens before the repository lock is taken.
        let Some((remote, branch)) = self.fetch_origin_default(&self.git, &repo.toplevel) else {
            return Ok(false);
        };
        let oid = self
            .git
            .resolve_commit(
                &rec.worktree_path,
                &format!("refs/remotes/{remote}/{branch}"),
            )?
            .oid;
        let _guard = self.locks.lock(&repo);
        // Re-check everything under the lock, right before moving it.
        let rec = self.get(worktree_id)?;
        let head = self.git.head(&rec.worktree_path)?;
        let on_branch = self
            .git
            .cmd(&rec.worktree_path)
            .args(["symbolic-ref", "-q", "HEAD"])
            .run_allow_fail()?
            .success();
        let moved = on_branch || head != rec.head;
        if rec.ownership_state != Ownership::Active || moved || self.is_dirty(&rec.worktree_path)? {
            if moved {
                self.mutate(|m| {
                    if let Some(r) = m.worktree_mut(worktree_id) {
                        r.note = Some("not refreshed: a commit or branch was made in it".into());
                        r.updated_at = tamma_core::now_rfc3339();
                    }
                    Ok(())
                })?;
            }
            return Ok(false);
        }
        if head.as_deref() != Some(oid.as_str()) {
            self.git
                .cmd(&rec.worktree_path)
                .args(["checkout", "--quiet", "--detach", oid.as_str()])
                .run()?;
        }
        self.mutate(|m| {
            if let Some(r) = m.worktree_mut(worktree_id) {
                r.head = Some(oid.clone());
                r.note = None;
                r.updated_at = tamma_core::now_rfc3339();
            }
            Ok(())
        })?;
        Ok(true)
    }

    /// Relative paths of Tamma-managed read-only dependency symlinks in `worktree`, if any.
    /// Git's trailing-slash `.gitignore` rules (e.g. `node_modules/`) do not ignore symlinks,
    /// so Tamma filters its own dependency symlinks out of dirty and snapshot checks.
    pub(crate) fn linked_dep_entries_for(&self, worktree: &Path) -> Vec<String> {
        let Some(rec) = self.worktree_containing(worktree) else {
            return Vec::new();
        };
        if !same_path(&rec.worktree_path, worktree) {
            return Vec::new();
        }
        match &rec.deps {
            Some(d) if d.mode == crate::deps::DepsMode::Linked => d.dep_entries.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether the checkout contains tracked or non-ignored untracked changes, in repositories
    /// nested in it too.
    pub fn is_dirty(&self, worktree: &Path) -> Result<bool> {
        Ok(self.dirt(worktree)?.is_some())
    }

    /// What makes [`Workspace::is_dirty`] true, for a message that can name it.
    pub fn dirt(&self, worktree: &Path) -> Result<Option<Dirt>> {
        let out = self
            .git
            .cmd(worktree)
            .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .run()?;
        let linked = if out.stdout.is_empty() {
            Vec::new()
        } else {
            self.linked_dep_entries_for(worktree)
        };
        for entry in split_nul(&out.stdout) {
            let Some(rest) = entry.strip_prefix(b"?? ") else {
                return Ok(Some(Dirt::Own));
            };
            let rel = String::from_utf8_lossy(rest);
            let is_managed_link = linked.iter().any(|e| e == rel.as_ref())
                && std::fs::symlink_metadata(worktree.join(rel.as_ref()))
                    .is_ok_and(|m| m.file_type().is_symlink());
            if !is_managed_link {
                return Ok(Some(Dirt::Own));
            }
        }
        let nested = nested::changed(&self.git, worktree, true)?;
        Ok((!nested.is_empty()).then_some(Dirt::Nested(nested)))
    }

    /// Commits `(ahead, behind)` of `HEAD` relative to `base_oid`.
    pub fn ahead_behind(&self, worktree: &Path, base_oid: &str) -> Result<(u64, u64)> {
        if !crate::runner::is_full_oid(base_oid) {
            return Err(GitError::InvalidRef {
                reference: base_oid.to_owned(),
                reason: "expected full commit oid".to_owned(),
            });
        }
        let range = format!("{base_oid}...HEAD");
        let out = self
            .git
            .cmd(worktree)
            .args(["rev-list", "--left-right", "--count", &range, "--"])
            .run()?;
        let text = out.text();
        let mut parts = text.split_whitespace();
        let (Some(left), Some(right)) = (parts.next(), parts.next()) else {
            return Err(GitError::Command {
                command: "rev-list --left-right --count".into(),
                code: out.code,
                stderr: format!("unexpected output: {text}"),
            });
        };
        let behind: u64 = left.parse().map_err(|_| GitError::Command {
            command: "rev-list --left-right --count".into(),
            code: out.code,
            stderr: format!("invalid behind count: {left}"),
        })?;
        let ahead: u64 = right.parse().map_err(|_| GitError::Command {
            command: "rev-list --left-right --count".into(),
            code: out.code,
            stderr: format!("invalid ahead count: {right}"),
        })?;
        Ok((ahead, behind))
    }

    /// Best-effort status for one worktree record (dirty, ahead/behind vs recorded base, and
    /// bounded folder size excluding `.git`). Individual probe failures yield `None`.
    pub fn status(&self, rec: &WorktreeRecord) -> WorktreeStatus {
        let dirty = self.is_dirty(&rec.worktree_path).ok();
        let (ahead, behind) = match self.ahead_behind(&rec.worktree_path, &rec.resolved_base_oid) {
            Ok((a, b)) => (Some(a), Some(b)),
            Err(_) => (None, None),
        };
        let (size_bytes, size_approximate) =
            match dir_size_excluding_git(&rec.worktree_path, MAX_SIZE_WALK_ENTRIES) {
                Some(sz) => (Some(sz.bytes), Some(sz.approximate)),
                None => (None, None),
            };
        WorktreeStatus {
            dirty,
            ahead,
            behind,
            size_bytes,
            size_approximate,
        }
    }

    /// Parses `git worktree list --porcelain -z`.
    pub fn git_worktrees(&self, repo_dir: &Path) -> Result<Vec<GitWorktreeEntry>> {
        let out = self
            .git
            .cmd(repo_dir)
            .args(["worktree", "list", "--porcelain", "-z"])
            .run()?;
        Ok(parse_worktree_porcelain(&out.stdout))
    }

    /// The canonical path of the original (main) checkout that owns managed worktree
    /// `worktree_id`, resolved strictly from Tamma's pinned registry identity and Git's own
    /// worktree records.
    ///
    /// Returns `None` (fails closed) when the record is missing or not active, either pinned
    /// directory (`common_dir_pin` or `original_checkout_pin`) is absent or has been replaced
    /// with a symlink/alias or different directory (`dev`/`ino` mismatch on Unix), the checkout
    /// is bare or prunable, does not match the pinned repository common directory and `repo_id`,
    /// resolves inside or contains the worktree or managed worktrees root, or resolves inside or
    /// contains `state_root`.
    pub fn original_checkout(
        &self,
        worktree_id: &str,
        state_root: Option<&Path>,
    ) -> Option<PathBuf> {
        let rec = self.read(|m| m.worktree(worktree_id).cloned())?;
        if rec.ownership_state != Ownership::Active {
            return None;
        }
        // Verify pinned identities (non-symlink canonical path + Unix dev/ino) BEFORE querying Git
        // so replacing `repo_common_dir` or the original checkout with a symlink/different repo
        // can never redirect `git worktree list` or `RepoIdentity::discover`.
        let common_dir = rec.common_dir_pin.as_ref()?.verify()?;
        if tamma_core::paths::simplified(&rec.repo_common_dir) != common_dir.as_path()
            || !crate::registry::has_no_symlink_components(tamma_core::paths::simplified(
                &rec.repo_common_dir,
            ))
        {
            return None;
        }
        let orig = rec.original_checkout_pin.as_ref()?.verify()?;
        let wt = tamma_core::paths::canonicalize(&rec.worktree_path).ok()?;
        if !crate::registry::has_no_symlink_components(&wt) || !wt.is_dir() {
            return None;
        }
        let ws_root = tamma_core::paths::canonicalize(&self.layout.root).ok()?;
        let entries = self.git_worktrees(&common_dir).ok()?;
        let main = entries.first()?;
        if main.bare || main.prunable.is_some() {
            return None;
        }
        // Exact canonical match against the pinned original checkout (never follow symlink aliases
        // via `same_path`).
        let listed_main = tamma_core::paths::canonicalize(&main.path).ok()?;
        if listed_main != orig {
            return None;
        }
        let identity = RepoIdentity::discover(&self.git, &orig).ok()?;
        if tamma_core::paths::simplified(&identity.common_dir) != common_dir.as_path()
            || identity.repo_id != rec.repo_id
            || identity.toplevel != orig
        {
            return None;
        }
        let wt_identity = RepoIdentity::discover(&self.git, &wt).ok()?;
        if tamma_core::paths::simplified(&wt_identity.common_dir) != common_dir.as_path()
            || wt_identity.repo_id != rec.repo_id
            || wt_identity.toplevel != wt
        {
            return None;
        }
        if orig.starts_with(&wt)
            || wt.starts_with(&orig)
            || orig.starts_with(&ws_root)
            || ws_root.starts_with(&orig)
        {
            return None;
        }
        if let Some(sr) = state_root {
            let sr_canon = tamma_core::paths::canonicalize(sr)
                .unwrap_or_else(|_| tamma_core::paths::simplified(sr).to_path_buf());
            if orig.starts_with(&sr_canon) || sr_canon.starts_with(&orig) {
                return None;
            }
        }
        Some(orig)
    }

    /// [`Self::original_checkout`] for the active managed worktree containing `path`.
    pub fn original_checkout_for_path(
        &self,
        path: &Path,
        state_root: Option<&Path>,
    ) -> Option<PathBuf> {
        let rec = self.worktree_containing(path)?;
        self.original_checkout(&rec.worktree_id, state_root)
    }
}

/// Sums regular file sizes under `root`, skipping any `.git` entry and never following symlinks.
/// Stops after `max_entries` visited directory entries and marks the result `approximate`.
pub fn dir_size_excluding_git(root: &Path, max_entries: usize) -> Option<WorktreeSize> {
    if !root.is_dir() {
        return None;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut bytes: u64 = 0;
    let mut entries: usize = 0;
    let mut approximate = false;

    while let Some(dir) = stack.pop() {
        let read = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                if dir == root {
                    return None;
                }
                approximate = true;
                continue;
            }
        };
        for item in read {
            if entries >= max_entries {
                approximate = true;
                return Some(WorktreeSize { bytes, approximate });
            }
            let Ok(entry) = item else {
                approximate = true;
                continue;
            };
            if entry.file_name() == std::ffi::OsStr::new(".git") {
                continue;
            }
            entries += 1;
            let Ok(ft) = entry.file_type() else {
                approximate = true;
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                match entry.metadata() {
                    Ok(meta) => bytes = bytes.saturating_add(meta.len()),
                    Err(_) => approximate = true,
                }
            }
        }
    }

    Some(WorktreeSize { bytes, approximate })
}

/// Parses NUL-delimited porcelain output: fields separated by NUL, records by an empty field.
pub fn parse_worktree_porcelain(bytes: &[u8]) -> Vec<GitWorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<GitWorktreeEntry> = None;
    for field in bytes.split(|b| *b == 0) {
        if field.is_empty() {
            if let Some(e) = current.take() {
                entries.push(e);
            }
            continue;
        }
        let text = String::from_utf8_lossy(field);
        let (key, value) = match text.split_once(' ') {
            Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
            None => (text.into_owned(), None),
        };
        if key == "worktree" {
            if let Some(e) = current.take() {
                entries.push(e);
            }
            current = Some(GitWorktreeEntry {
                path: PathBuf::from(value.unwrap_or_default()),
                ..GitWorktreeEntry::default()
            });
            continue;
        }
        let Some(e) = current.as_mut() else { continue };
        match key.as_str() {
            "HEAD" => e.head = value,
            "branch" => e.branch = value,
            "detached" => e.detached = true,
            "bare" => e.bare = true,
            "locked" => e.locked = Some(value.unwrap_or_default()),
            "prunable" => e.prunable = Some(value.unwrap_or_default()),
            _ => {}
        }
    }
    if let Some(e) = current {
        entries.push(e);
    }
    entries
}

/// True when the directory `rel` under `root` holds a file or symlink, at any depth, that is
/// not in `deleted`.
fn holds_kept_files(
    root: &Path,
    rel: &Path,
    deleted: &std::collections::HashSet<PathBuf>,
) -> Result<bool> {
    for entry in std::fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let child = rel.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if holds_kept_files(root, &child, deleted)? {
                return Ok(true);
            }
        } else if !deleted.contains(&child) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// NUL-separated stdin payload for `--pathspec-from-file=- --pathspec-file-nul`.
pub(crate) fn nul_list<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<u8> {
    let mut buf = Vec::new();
    for p in paths {
        buf.extend_from_slice(p.as_bytes());
        buf.push(0);
    }
    buf
}

/// Lossy UTF-8 paths from NUL-separated output.
pub(crate) fn nul_paths(bytes: &[u8]) -> Vec<String> {
    split_nul(bytes)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resuming_failed_checkout_reuses_the_kept_run_branch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let workspace =
            Workspace::open(crate::WorkspaceConfig::new(dir.path().join("state"))).unwrap();
        let run = |args: &[&str]| {
            workspace
                .git()
                .cmd(&repo)
                .args(args.iter().copied())
                .run()
                .unwrap()
        };
        run(&["init", "-b", "main"]);
        run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        let rec = workspace
            .create(&CreateRequest {
                repo_path: repo.clone(),
                workflow_id: "failed-work".into(),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        std::fs::write(rec.worktree_path.join("saved.txt"), "saved work").unwrap();
        let checkpoint = workspace.capture_failed(&rec.worktree_id).unwrap();
        workspace.remove_failed(&checkpoint, true).unwrap();
        assert!(!rec.worktree_path.exists());
        let branch = rec.branch.as_deref().unwrap();
        let head = run(&["rev-parse", branch]).text();

        workspace
            .resume_archived(&rec, &checkpoint.checkpoint_id)
            .unwrap();

        assert_eq!(run(&["rev-parse", branch]).text(), head);
        assert_eq!(
            workspace
                .git()
                .cmd(&rec.worktree_path)
                .args(["symbolic-ref", "HEAD"])
                .run()
                .unwrap()
                .text(),
            branch
        );
        assert_eq!(
            std::fs::read_to_string(rec.worktree_path.join("saved.txt")).unwrap(),
            "saved work"
        );
    }

    #[test]
    fn parses_porcelain() {
        let raw = b"worktree /r\0HEAD aaaa\0branch refs/heads/main\0\0worktree /w\0HEAD bbbb\0detached\0locked tamma-op:1\0\0";
        let e = parse_worktree_porcelain(raw);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].branch.as_deref(), Some("refs/heads/main"));
        assert!(e[1].detached);
        assert_eq!(e[1].locked.as_deref(), Some("tamma-op:1"));
    }

    #[test]
    fn dir_size_skips_git_and_caps_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/objects"), vec![0u8; 4096]).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/b.txt"), b"world!").unwrap();

        let exact = dir_size_excluding_git(root, MAX_SIZE_WALK_ENTRIES).unwrap();
        assert_eq!(exact.bytes, 11);
        assert!(!exact.approximate);

        let capped = dir_size_excluding_git(root, 1).unwrap();
        assert!(capped.approximate);

        assert!(dir_size_excluding_git(&root.join("missing"), MAX_SIZE_WALK_ENTRIES).is_none());
    }

    #[test]
    fn saved_index_restore_cleans_up_lock_when_rename_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let target_dir = tmp.path().join("index");
        std::fs::create_dir(&target_dir).unwrap();
        std::fs::write(target_dir.join("keep"), b"x").unwrap();
        let sample = tmp.path().join("sample");
        std::fs::write(&sample, b"saved").unwrap();
        let meta = std::fs::metadata(&sample).unwrap();

        let saved = SavedIndex {
            path: target_dir.clone(),
            file: Some((b"saved".to_vec(), meta)),
        };
        assert!(saved.restore().is_err());
        let mut lock = target_dir.into_os_string();
        lock.push(".lock");
        assert!(
            !std::path::Path::new(&lock).exists(),
            "index.lock leaked after rename failure"
        );
    }
}
