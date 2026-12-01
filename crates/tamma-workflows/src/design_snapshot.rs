//! A disposable, disconnected copy of the project for the design turn.
//!
//! The design turn only reads the project, but no provider can be trusted to honour that on its
//! own. So the turn runs in a standalone copy made with `git archive` and given its own fresh
//! `.git`: there is no `gitdir:` file, no shared common directory, no alternates and no remote
//! that points back at the live repository.
//!
//! Before the turn, and again as soon as it returns (before its reply is validated or stored),
//! both the copy and the live repository are fingerprinted: `HEAD`, every ref, linked worktrees,
//! `git status` (untracked and ignored entries included), and hashes of the hooks, `config` and
//! `info/` directories. Any difference fails the step. Because the check runs before the reply is
//! committed, resuming the workflow runs the design turn again instead of accepting the reply.
//!
//! Each copy gets a unique folder, so a copy that could not be removed (a crash, a locked file)
//! never blocks the next attempt. Copies are removed when the stage finishes (`Drop`), when the
//! workflow is cancelled, and on startup.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tamma_git::{Git, RepoIdentity, Workspace};

use crate::engine::WorkflowRow;
use crate::error::{Result, WorkflowError};
use crate::lifecycle::TurnIntegrity;

/// Files hashed per directory before the fingerprint gives up (and the check fails closed).
const MAX_HASHED_FILES: usize = 512;
/// Bytes read per hashed file.
const MAX_HASHED_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) const UNAVAILABLE: &str = "UX_DESIGN.SNAPSHOT_UNAVAILABLE";
pub(crate) const SNAPSHOT_MODIFIED: &str = "UX_DESIGN.SNAPSHOT_MODIFIED";
pub(crate) const LIVE_REPO_MODIFIED: &str = "UX_DESIGN.LIVE_REPO_MODIFIED";

pub(crate) fn unavailable() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        UNAVAILABLE,
        "A temporary project snapshot could not be prepared for the design step.",
    )
}

/// The Git locations whose contents are part of a fingerprint.
#[derive(Debug, Clone)]
struct RepoPaths {
    toplevel: PathBuf,
    common_dir: PathBuf,
    hooks: PathBuf,
}

impl RepoPaths {
    fn discover(git: &Git, dir: &Path) -> Option<Self> {
        let identity = RepoIdentity::discover(git, dir).ok()?;
        let hooks = git
            .cmd(&identity.toplevel)
            .args(["rev-parse", "--path-format=absolute", "--git-path", "hooks"])
            .run()
            .ok()?
            .text();
        Some(RepoPaths {
            toplevel: identity.toplevel,
            common_dir: identity.common_dir,
            hooks: PathBuf::from(hooks),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoFingerprint {
    head: Vec<u8>,
    head_ref: Vec<u8>,
    refs: Vec<u8>,
    worktrees: Vec<u8>,
    status: Vec<u8>,
    config: String,
    hooks: String,
    info: String,
}

impl RepoFingerprint {
    /// `None` when Git or the file system could not answer, which callers treat as a change.
    fn capture(git: &Git, repo: &RepoPaths) -> Option<Self> {
        let root = &repo.toplevel;
        let stdout = |args: &[&str]| git.cmd(root).args(args).run().ok().map(|out| out.stdout);
        let head = git
            .cmd(root)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .run_allow_fail()
            .ok()?
            .stdout;
        let head_ref = git
            .cmd(root)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .run_allow_fail()
            .ok()?
            .stdout;
        Some(RepoFingerprint {
            head,
            head_ref,
            refs: stdout(&["for-each-ref", "--format=%(objectname) %(refname)"])?,
            worktrees: stdout(&["worktree", "list", "--porcelain"])?,
            status: stdout(&[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
            ])?,
            config: hash_path(&repo.common_dir.join("config"))?,
            hooks: hash_path(&repo.hooks)?,
            info: hash_path(&repo.common_dir.join("info"))?,
        })
    }
}

fn hash_path(path: &Path) -> Option<String> {
    let mut digest = Sha256::new();
    let mut files = 0;
    hash_into(path, "", &mut digest, &mut files)?;
    Some(hex::encode(digest.finalize()))
}

fn hash_into(path: &Path, relative: &str, digest: &mut Sha256, files: &mut usize) -> Option<()> {
    digest.update(relative.as_bytes());
    digest.update([0]);
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            digest.update(b"missing");
            return Some(());
        }
        Err(_) => return None,
    };
    let kind = metadata.file_type();
    if kind.is_symlink() {
        digest.update(b"symlink");
        digest.update(std::fs::read_link(path).ok()?.to_string_lossy().as_bytes());
    } else if kind.is_file() {
        *files += 1;
        if *files > MAX_HASHED_FILES {
            return None;
        }
        digest.update(b"file");
        digest.update(metadata.len().to_le_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            digest.update(metadata.permissions().mode().to_le_bytes());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_HASHED_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        digest.update(bytes);
    } else if kind.is_dir() {
        digest.update(b"directory");
        let mut entries = std::fs::read_dir(path)
            .ok()?
            .collect::<std::io::Result<Vec<_>>>()
            .ok()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            hash_into(&entry.path(), &child, digest, files)?;
        }
    }
    Some(())
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

fn snapshot_root(workflows_dir: &Path) -> PathBuf {
    workflows_dir.join("design-snapshots")
}

/// Folder-name prefix shared by every snapshot of one workflow.
fn workflow_prefix(workflow_id: &str) -> String {
    let safe: String = workflow_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.")
}

fn unique_name(workflow_id: &str) -> String {
    format!(
        "{}{}",
        workflow_prefix(workflow_id),
        uuid::Uuid::new_v4().simple()
    )
}

/// Removes every snapshot (and leftover export) of one workflow. Best effort.
pub(crate) fn remove_for_workflow(workflows_dir: &Path, workflow_id: &str) {
    let prefix = workflow_prefix(workflow_id);
    if let Ok(entries) = std::fs::read_dir(snapshot_root(workflows_dir)) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = remove_path(&entry.path());
            }
        }
    }
}

/// Removes every snapshot left behind by an earlier process. Called on startup, before any
/// workflow is driven, so no live turn can be using one. Best effort.
pub(crate) fn sweep(workflows_dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(snapshot_root(workflows_dir)) {
        for entry in entries.flatten() {
            let _ = remove_path(&entry.path());
        }
    }
}

/// Unpacks a `git archive` tarball. Symlinks the platform cannot create (Windows without the
/// privilege) are skipped rather than failing the copy.
fn unpack(archive: &Path, into: &Path) -> std::io::Result<()> {
    let mut archive = tar::Archive::new(std::fs::File::open(archive)?);
    archive.set_overwrite(false);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let symlink = entry.header().entry_type().is_symlink();
        match entry.unpack_in(into) {
            Ok(_) => {}
            Err(_) if symlink => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Git options for commands run inside the snapshot: no hooks, signing or line-ending rewrites.
fn snapshot_git_options(no_hooks: &Path) -> Vec<std::ffi::OsString> {
    let mut hooks = std::ffi::OsString::from("core.hooksPath=");
    hooks.push(no_hooks);
    [
        "-c".into(),
        hooks,
        "-c".into(),
        "commit.gpgsign=false".into(),
        "-c".into(),
        "core.autocrlf=false".into(),
        "-c".into(),
        "core.safecrlf=false".into(),
    ]
    .into()
}

#[derive(Debug)]
pub(crate) struct DesignSnapshot {
    git: Git,
    path: PathBuf,
    live: RepoPaths,
    copy: RepoPaths,
    before_live: RepoFingerprint,
    before_copy: RepoFingerprint,
}

impl DesignSnapshot {
    pub(crate) fn acquire(
        wf: &WorkflowRow,
        workspace: &Arc<Workspace>,
        workflows_dir: &Path,
    ) -> Result<Arc<Self>> {
        let repo = wf.params["repo_path"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(unavailable)?;
        let git = workspace.git().clone();
        let live = RepoPaths::discover(&git, &repo).ok_or_else(unavailable)?;
        let base_ref = wf.params["base_ref"].as_str().unwrap_or("HEAD");
        let base = git
            .resolve_commit(&live.toplevel, base_ref)
            .map_err(|_| unavailable())?;
        let before_live = RepoFingerprint::capture(&git, &live).ok_or_else(unavailable)?;

        let root = snapshot_root(workflows_dir);
        std::fs::create_dir_all(&root).map_err(|_| unavailable())?;
        let name = unique_name(&wf.workflow_id);
        let path = root.join(&name);
        let tarball = root.join(format!("{name}.tar"));
        // From here on, `Partial` removes whatever was created if a step fails.
        let partial = Partial(vec![path.clone(), tarball.clone()]);
        std::fs::create_dir(&path).map_err(|_| unavailable())?;
        git.cmd(&live.toplevel)
            .args(["archive", "--format=tar", "-o"])
            .arg(&tarball)
            .args(["--end-of-options", &base.oid])
            .run()
            .map_err(|_| unavailable())?;
        unpack(&tarball, &path).map_err(|_| unavailable())?;
        let _ = std::fs::remove_file(&tarball);

        let options = snapshot_git_options(&path.join(".git").join("no-hooks"));
        git.cmd(&path)
            .args(["init", "--quiet", "--template="])
            .run()
            .map_err(|_| unavailable())?;
        git.cmd(&path)
            .args(&options)
            .args(["add", "--all", "--force"])
            .run()
            .map_err(|_| unavailable())?;
        git.cmd(&path)
            .args(&options)
            .args([
                "commit",
                "--quiet",
                "--no-verify",
                "--allow-empty",
                "-m",
                "Design snapshot",
            ])
            .checkpoint_identity()
            .run()
            .map_err(|_| unavailable())?;

        let copy = RepoPaths::discover(&git, &path).ok_or_else(unavailable)?;
        let canonical = std::fs::canonicalize(&path).map_err(|_| unavailable())?;
        if !is_disconnected(&canonical, &copy, &live) {
            return Err(unavailable());
        }
        let before_copy = RepoFingerprint::capture(&git, &copy).ok_or_else(unavailable)?;
        partial.keep();
        let snapshot = Arc::new(DesignSnapshot {
            git,
            path,
            live,
            copy,
            before_live,
            before_copy,
        });
        snapshot.check()?;
        Ok(snapshot)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn modified(code: &'static str) -> WorkflowError {
        let message = if code == LIVE_REPO_MODIFIED {
            "The project folder changed while the design step was running, so its design brief was not used. Check for changes you did not make (files, branches, tags or Git settings), then resume to run the design step again."
        } else {
            "The design step changed its temporary project snapshot, so its design brief was not used. The snapshot was discarded; resume to run the design step again."
        };
        WorkflowError::coded(tamma_core::ErrorCode::Conflict, code, message)
            .with_data(serde_json::json!({ "code": code }))
    }

    /// Fails when the live repository or the copy differs from how it was before the turn.
    fn check(&self) -> Result<()> {
        let live = RepoFingerprint::capture(&self.git, &self.live);
        if live.as_ref() != Some(&self.before_live) {
            return Err(Self::modified(LIVE_REPO_MODIFIED));
        }
        let copy = RepoFingerprint::capture(&self.git, &self.copy);
        if copy.as_ref() != Some(&self.before_copy) {
            return Err(Self::modified(SNAPSHOT_MODIFIED));
        }
        Ok(())
    }
}

/// True when the copy's Git data lives entirely inside the copy and nothing in it names the
/// live repository: no `gitdir:` file, no `commondir`, no alternates, no remote.
fn is_disconnected(canonical: &Path, copy: &RepoPaths, live: &RepoPaths) -> bool {
    let git_dir = canonical.join(".git");
    let config = std::fs::read_to_string(git_dir.join("config")).unwrap_or_default();
    let live_top = live.toplevel.to_string_lossy();
    let live_common = live.common_dir.to_string_lossy();
    git_dir.is_dir()
        && copy.common_dir == git_dir
        && copy.toplevel == canonical
        && !git_dir.join("commondir").exists()
        && !git_dir.join("objects/info/alternates").exists()
        && !config.contains("[remote")
        && !config.contains(live_top.as_ref())
        && !config.contains(live_common.as_ref())
        && !canonical.starts_with(&live.toplevel)
        && !live.toplevel.starts_with(canonical)
}

impl TurnIntegrity for DesignSnapshot {
    fn verify(&self) -> Result<()> {
        self.check()
    }
}

impl Drop for DesignSnapshot {
    fn drop(&mut self) {
        let _ = remove_path(&self.path);
    }
}

/// Paths to remove unless the snapshot was completed.
struct Partial(Vec<PathBuf>);

impl Partial {
    fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = remove_path(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_prefix_cannot_match_another_workflow() {
        assert_eq!(workflow_prefix("wf-1"), "wf-1.");
        assert!(!unique_name("wf-10").starts_with(&workflow_prefix("wf-1")));
        assert_eq!(workflow_prefix("../x"), "___x.");
    }

    #[test]
    fn remove_for_workflow_leaves_other_workflows() {
        let dir = tempfile::tempdir().unwrap();
        let root = snapshot_root(dir.path());
        std::fs::create_dir_all(root.join(unique_name("wf-1"))).unwrap();
        std::fs::write(root.join(format!("{}.tar", unique_name("wf-1"))), b"x").unwrap();
        let other = root.join(unique_name("wf-10"));
        std::fs::create_dir_all(&other).unwrap();
        remove_for_workflow(dir.path(), "wf-1");
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);
        assert!(other.exists());
        sweep(dir.path());
        assert!(!other.exists());
    }
}
