//! Making a folder a Git repository (`git.init`), only when the person asks for it.
//!
//! Tamma never makes a repository on its own. When the person asks (New project's "Make it a
//! Git repo", "Make this a Git repo" on a project, or the orchestrator's `project_create` with
//! `git`), [`init_repository`] runs `git init` in that folder itself and nowhere else:
//!
//! * the folder is an existing, absolute, plain folder (not a link), given by its real path;
//! * it has no `.git` of any kind and isn't a bare repository, and no folder above it has a
//!   `.git`; Git must agree that it is inside no repository. An existing `.git` is never
//!   touched;
//! * git runs through the safe [`Git`] runner (scrubbed environment, no prompts) with
//!   `--template=` and an empty `init.templateDir`, so no template or hook is copied in, and
//!   `core.hooksPath` pointing at the null device;
//! * it makes the repository only: no commit, no file, no remote.
//!
//! Errors carry a stable code and a plain message; no path or git output is put in them.

use std::path::Path;

use crate::runner::Git;

/// The hooks folder git gets: the null device, so no hook can run.
const NULL_HOOKS: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Why a folder wasn't made a Git repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InitError {
    #[error("This folder is already a Git repository.")]
    AlreadyGit,
    #[error("This folder is inside a Git repository, so Tamma won't make another one in it.")]
    InsideRepository,
    #[error("Tamma can only make a Git repository in a project's own folder.")]
    NotAFolder,
    #[error("Git isn't installed on this computer. Install Git and try again.")]
    GitUnavailable,
    #[error("Git couldn't make a repository in this folder.")]
    Failed,
}

impl InitError {
    /// The stable machine code a client branches on.
    pub fn code(self) -> &'static str {
        match self {
            InitError::AlreadyGit => "PROJECT.ALREADY_GIT",
            InitError::InsideRepository => "PROJECT.INSIDE_REPOSITORY",
            InitError::NotAFolder => "PROJECT.FOLDER_REFUSED",
            InitError::GitUnavailable => "GIT.NOT_FOUND",
            InitError::Failed => "PROJECT.GIT_INIT_FAILED",
        }
    }
}

/// Whether `dir` holds a `.git` of any kind (folder, file or link, even a broken one).
fn has_dot_git(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// Whether `dir` looks like a bare repository (or a `.git` folder itself).
fn looks_bare(dir: &Path) -> bool {
    ["HEAD", "objects", "refs"]
        .iter()
        .all(|p| std::fs::symlink_metadata(dir.join(p)).is_ok())
}

/// Checks `folder` before anything runs: see the module docs.
pub fn check_folder(git: &Git, folder: &Path) -> Result<(), InitError> {
    let meta = std::fs::symlink_metadata(folder).map_err(|_| InitError::NotAFolder)?;
    if !folder.is_absolute() || !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(InitError::NotAFolder);
    }
    // The real path, so "above it" means the folders it really sits in.
    let real = tamma_core::paths::canonicalize(folder).map_err(|_| InitError::NotAFolder)?;
    if real != folder {
        return Err(InitError::NotAFolder);
    }
    if has_dot_git(folder) || looks_bare(folder) {
        return Err(InitError::AlreadyGit);
    }
    if folder
        .ancestors()
        .skip(1)
        .any(|a| has_dot_git(a) || a.file_name().is_some_and(|n| n == ".git"))
    {
        return Err(InitError::InsideRepository);
    }
    // Git's own view (a repository named some other way, or one it won't read): anything but
    // "not a git repository" refuses.
    let out = git
        .cmd(folder)
        .args(["rev-parse", "--absolute-git-dir"])
        .run_allow_fail()
        .map_err(|_| InitError::GitUnavailable)?;
    if out.success() {
        return Err(InitError::InsideRepository);
    }
    if !out
        .stderr
        .to_ascii_lowercase()
        .contains("not a git repository")
    {
        return Err(InitError::InsideRepository);
    }
    Ok(())
}

/// Makes `folder` (a real, absolute path) a Git repository after [`check_folder`], and checks
/// that the repository's top folder is `folder` itself.
pub fn init_repository(git: &Git, folder: &Path) -> Result<(), InitError> {
    check_folder(git, folder)?;
    let out = git
        .cmd(folder)
        .env("GIT_TEMPLATE_DIR", "")
        .args([
            "-c",
            &format!("core.hooksPath={NULL_HOOKS}"),
            "-c",
            "init.templateDir=",
            "init",
            "--quiet",
            "--template=",
        ])
        .run_allow_fail()
        .map_err(|_| InitError::GitUnavailable)?;
    if !out.success() {
        return Err(InitError::Failed);
    }
    let top = git
        .cmd(folder)
        .args(["rev-parse", "--show-toplevel"])
        .run_allow_fail()
        .map_err(|_| InitError::Failed)?;
    let made_here = top.success()
        && tamma_core::paths::canonicalize(Path::new(&top.text()))
            .ok()
            .as_deref()
            == Some(folder);
    if made_here {
        Ok(())
    } else {
        Err(InitError::Failed)
    }
}

/// The branch a repository's `HEAD` names, also before its first commit (`None` when detached).
pub fn head_branch(git: &Git, repo: &Path) -> Option<String> {
    let out = git
        .cmd(repo)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .run_allow_fail()
        .ok()?;
    let name = out.text();
    (out.success() && !name.is_empty()).then_some(name)
}
