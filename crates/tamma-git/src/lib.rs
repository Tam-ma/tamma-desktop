//! `tamma-git` — daemon-owned Git workspaces.
//!
//! * [`runner`] — the safe system-Git runner (argv only, scrubbed env, literal pathspecs,
//!   unambiguous ref resolution).
//! * [`repo_lock`] — repository identity by canonical common dir and per-repo mutation locks.
//! * [`registry`] — the durable worktree/checkpoint manifest under `TAMMA_HOME/worktrees`.
//! * [`worktrees`] — create / list / remove managed worktrees at an exact base OID.
//! * [`setup`] — the per-project setup command run once in each new worktree.
//! * [`reconcile`] — restart reconciliation that never deletes dirty or foreign paths.
//! * [`checkpoint`] — turn snapshots via a private index (the user's index is never touched),
//!   pinned by daemon-owned refs, plus managed incoming integrations.
//! * [`attribution`] — authored segments around integrations and uncertainty detection.
//! * [`diff`] — bounded, paged, normalized turn diff hunks shared by unified and split views.
//! * [`restore`] — guarded rollback that refuses before writing.
//! * [`hygiene`] — a name-only scan for files that should not be in git (never opens a file).
//! * [`secret_hook`] — the default-on pre-commit hook that blocks secret files in the person's
//!   own commits (names only).
//! * [`repo_guard`] — what an agent's checkout may make git run (its git folders and own
//!   settings), for `git-commit-push`.
//! * [`nested`] — repositories nested in a checkout: read and staged without running theirs.
//! * [`hook_setup`] — the project's hooks, and whether an agent changed them.
//! * [`unsaved`] — what removing a checkout would take with it.
//! * [`init`] — `git init` in a folder the person asked to make a repository (never on its own).
//! * [`repos`] — `repos.find`, the bounded search for a project's repositories (flow parameters,
//!   code floors).
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod attribution;
pub mod checkpoint;
pub mod deps;
pub mod diff;
pub mod error;
pub mod hook_setup;
pub mod hygiene;
pub mod init;
pub mod install_proxy;
pub mod nested;
pub mod observe;
pub mod program_answers;
pub mod programs;
pub mod reconcile;
pub mod registry;
pub mod repo_guard;
pub mod repo_lock;
pub mod repos;
pub mod restore;
pub mod runner;
pub mod secret_guard;
pub mod secret_hook;
pub mod setup;
pub mod sync;
pub mod unsaved;
pub mod worktrees;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub use attribution::{Attribution, AttributionStatus};
pub use checkpoint::{IncomingBoundary, IntegrationMode, Snapshot, TurnCheckpoint};
pub use deps::{
    CowSupport, DepsAction, DepsEventSummary, DepsHooks, DepsInstallPlan, DepsInstallRun, DepsMode,
    DepsOutcome, DepsRecheck, DepsRecord, DetectedProject, Ecosystem, InstallHostsProvider,
    MatchEvaluation, NoMatchReason, RuntimeIdentity, RuntimeProbe, ShareBackend, SharePlan,
    SystemRuntimeProbe, SystemShareBackend,
};
pub use diff::{DiffCursor, DiffPage, DiffRequest, FileDiff, Hunk, RowKind};
pub use error::{GitError, RestoreRefusal, Result};
pub use install_proxy::{AllowedInstallHost, BlockedInstallHost, BlockedReason, InstallProxy};
pub use reconcile::ReconcileReport;
pub use registry::{CheckoutMode, DirPin, Ownership, WorktreeRecord};
pub use repo_lock::{RepoIdentity, RepoLocks};
pub use restore::{RestoreOutcome, RestoreRequest};
pub use runner::{Git, ResolvedRef};
pub use setup::{
    port_base, DepsRetryPrepare, DepsRetryResult, PreparedDepsRetry, SetupNotifier, SetupPlan,
    SetupResolver, SetupStatus,
};
pub use sync::{BaseUnread, BranchSyncOutcome, LandsOn};
pub use unsaved::{Unsaved, MAX_NAMED};
pub use worktrees::{
    dir_size_excluding_git, ready_to_merge_message, CreateOptions, CreateRequest, Dirt, Landing,
    MergeBack, RemoveOptions, RemoveOutcome, RootBlock, RootUpdate, WorktreeSize, WorktreeStatus,
    MAX_SIZE_WALK_ENTRIES,
};

use registry::{Layout, Manifest};

/// Test-only crash injection.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailPoint {
    /// Return right after `git worktree add` succeeded, before the registry is finalized.
    AfterWorktreeAdd,
}

/// A callback a test runs at one moment of a checkout (see [`WorkspaceConfig`]).
#[derive(Clone)]
pub struct TestHook(pub std::sync::Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for TestHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestHook")
    }
}

/// Workspace limits and location.
#[derive(Debug, Clone)]
pub struct WorkspaceConfig {
    /// `TAMMA_HOME/worktrees`.
    pub root: PathBuf,
    /// Untracked files larger than this are left out of snapshots (reported as skipped).
    pub max_snapshot_file_bytes: u64,
    /// Most untracked files a snapshot will add.
    pub max_untracked_files: usize,
    /// Text blobs above this size get a bounded summary instead of hunks.
    pub max_diff_file_bytes: u64,
    /// Rows produced per file before the file is marked truncated.
    pub max_diff_rows_per_file: usize,
    #[doc(hidden)]
    pub fail_point: Option<FailPoint>,
    /// Tests only: runs after the first inside-the-folder check (and the origin fetch), just
    /// before the repository lock and the check made again under it.
    #[doc(hidden)]
    pub before_locked_inside_check: Option<TestHook>,
    /// Tests only: runs after the first inside-the-folder check, just before the origin fetch
    /// is decided (checkouts made with `inside` only).
    #[doc(hidden)]
    pub before_origin_fetch: Option<TestHook>,
    /// Tests only: runs under the lock, after every check, just before `git worktree add`
    /// (checkouts made with `inside` only).
    #[doc(hidden)]
    pub before_worktree_add: Option<TestHook>,
    /// Tests only: runs under the lock, just before a removal looks again at the checkout it
    /// was decided on.
    #[doc(hidden)]
    pub before_seen_check: Option<TestHook>,
}

impl WorkspaceConfig {
    pub fn new(root: PathBuf) -> Self {
        WorkspaceConfig {
            root,
            max_snapshot_file_bytes: 16 * 1024 * 1024,
            max_untracked_files: 20_000,
            max_diff_file_bytes: 2 * 1024 * 1024,
            max_diff_rows_per_file: 50_000,
            fail_point: None,
            before_locked_inside_check: None,
            before_origin_fetch: None,
            before_worktree_add: None,
            before_seen_check: None,
        }
    }

    /// The conventional location under a daemon state root.
    pub fn for_state_root(root: &tamma_core::StateRoot) -> Self {
        Self::new(root.path().join("worktrees"))
    }
}

struct InstallHostsSlot(Option<deps::InstallHostsProvider>);

impl std::fmt::Debug for InstallHostsSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<install_hosts_provider>)"
        } else {
            "None"
        })
    }
}

/// The daemon's Git workspace service.
#[derive(Debug)]
pub struct Workspace {
    git: Git,
    config: WorkspaceConfig,
    layout: Layout,
    locks: RepoLocks,
    /// Serialises remote fetches per repository so concurrent fetches never race on a
    /// remote-tracking ref lock. Separate from `locks`: network I/O never holds the repo lock.
    fetch_locks: RepoLocks,
    manifest: Mutex<Manifest>,
    #[cfg(test)]
    before_transaction: Option<fn(&mut Manifest)>,
    #[cfg(test)]
    watcher_unavailable: bool,
    setup: OnceLock<setup::SetupHooks>,
    running_setups: Mutex<std::collections::HashMap<String, std::process::Child>>,
    deps_hooks: Mutex<deps::DepsHooks>,
    install_hosts_provider: Mutex<InstallHostsSlot>,
    running_deps_installs: Mutex<std::collections::HashMap<String, setup::RunningDepsInstall>>,
    starting_deps_installs: Mutex<std::collections::HashSet<String>>,
    finalizing_deps_installs: Mutex<std::collections::HashMap<String, usize>>,
    deps_install_gen: std::sync::atomic::AtomicU64,
    deps_done: std::sync::Arc<(Mutex<()>, std::sync::Condvar)>,
}

impl Workspace {
    /// Opens (creating if needed) the registry. Call [`Workspace::reconcile`] afterwards on
    /// daemon start.
    pub fn open(config: WorkspaceConfig) -> Result<Workspace> {
        Self::open_with(Git::system()?, config)
    }

    pub fn open_with(git: Git, mut config: WorkspaceConfig) -> Result<Workspace> {
        std::fs::create_dir_all(&config.root)?;
        config.root = tamma_core::paths::canonicalize(&config.root)?;
        secure_dir(&config.root)?;
        let layout = Layout {
            root: config.root.clone(),
        };
        std::fs::create_dir_all(layout.tmp_dir())?;
        let manifest = Manifest::load(&layout.manifest())?;
        // Seed the monotonic install generation counter past any persisted `install_gen` so a
        // daemon restart never reuses or falls below a pre-crash generation ID.
        let initial_deps_gen = manifest
            .worktrees
            .iter()
            .filter_map(|w| w.deps.as_ref()?.install_gen)
            .max()
            .unwrap_or(0);
        Ok(Workspace {
            git,
            config,
            layout,
            locks: RepoLocks::new(),
            fetch_locks: RepoLocks::new(),
            manifest: Mutex::new(manifest),
            #[cfg(test)]
            before_transaction: None,
            #[cfg(test)]
            watcher_unavailable: false,
            setup: OnceLock::new(),
            running_setups: Mutex::default(),
            deps_hooks: Mutex::new(deps::DepsHooks::default()),
            install_hosts_provider: Mutex::new(InstallHostsSlot(None)),
            running_deps_installs: Mutex::default(),
            starting_deps_installs: Mutex::default(),
            finalizing_deps_installs: Mutex::default(),
            deps_install_gen: std::sync::atomic::AtomicU64::new(initial_deps_gen),
            deps_done: std::sync::Arc::new((Mutex::new(()), std::sync::Condvar::new())),
        })
    }

    pub fn git(&self) -> &Git {
        &self.git
    }

    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    pub fn root(&self) -> &Path {
        &self.layout.root
    }

    /// The per-repository lock set (exposed for coordination tests and callers that batch).
    /// An empty folder Tamma owns, for `core.hooksPath` when no hook may run. Anything found
    /// in it is an error: then no hook-free command runs (fail closed).
    pub fn empty_hooks_dir(&self) -> Result<PathBuf> {
        let dir = self.layout.root.join(".no-hooks");
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if !m.is_dir() || m.file_type().is_symlink() => {
                return Err(GitError::Conflict(
                    "the empty hooks folder is not a folder".into(),
                ))
            }
            Ok(_) => {}
            Err(_) => std::fs::create_dir_all(&dir)?,
        }
        if std::fs::read_dir(&dir)?.next().is_some() {
            return Err(GitError::Conflict(
                "the empty hooks folder is not empty".into(),
            ));
        }
        Ok(dir)
    }

    pub fn locks(&self) -> &RepoLocks {
        &self.locks
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Manifest) -> T) -> T {
        let guard = self
            .manifest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&guard)
    }

    /// Applies `f` to a copy of the manifest and persists it; memory changes only if the write
    /// succeeded.
    pub(crate) fn mutate<T>(&self, f: impl FnOnce(&mut Manifest) -> Result<T>) -> Result<T> {
        let mut guard = self
            .manifest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = guard.clone();
        #[cfg(test)]
        if let Some(inject) = self.before_transaction {
            inject(&mut next);
        }
        let value = f(&mut next)?;
        next.save(&self.layout.manifest())?;
        *guard = next;
        Ok(value)
    }

    /// The canonical path of an active managed worktree.
    pub fn active_path(&self, worktree_id: &str) -> Result<PathBuf> {
        let rec = self.get(worktree_id)?;
        if rec.ownership_state != Ownership::Active {
            return Err(GitError::Conflict(format!(
                "worktree {worktree_id} is {}",
                rec.ownership_state.as_str()
            )));
        }
        Ok(rec.worktree_path)
    }

    /// The active managed worktree containing `path` (canonicalized), if any.
    pub fn worktree_containing(&self, path: &Path) -> Option<WorktreeRecord> {
        let canonical = tamma_core::paths::canonicalize(path).ok()?;
        self.read(|m| {
            m.worktrees
                .iter()
                .find(|w| {
                    w.ownership_state == Ownership::Active
                        && canonical.starts_with(&w.worktree_path)
                })
                .cloned()
        })
    }

    pub(crate) fn temp_path(&self, prefix: &str) -> PathBuf {
        self.layout
            .tmp_dir()
            .join(format!("{prefix}-{}", uuid::Uuid::new_v4()))
    }
}

#[cfg(unix)]
fn secure_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn secure_dir(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[path = "registry_recovery_tests.rs"]
mod registry_recovery_tests;

#[cfg(test)]
mod transaction_failure_tests;
