//! Making a folder a Git repository (`git.init`), only when the person asks for it.
//!
//! Tamma never makes a repository on its own. When the person asks (New project's "Make it a
//! Git repo", "Make this a Git repo" on a project, or the orchestrator's `project_create` with
//! `git`), [`init_repository`] runs `git init` in that folder itself and nowhere else:
//!
//! * the folder is an existing, absolute, plain folder (not a link or junction), given by its
//!   real path, and is held open (`O_DIRECTORY | O_NOFOLLOW` on Unix) while git runs;
//! * it has no `.git` of any kind and isn't a bare repository, and no folder above it has a
//!   `.git`; Git must agree that it is inside no repository. An existing `.git` is never
//!   touched: Tamma claims `.git` itself first (`mkdirat` on the held folder, which fails when
//!   anything of that name exists), so a `.git` file or link planted after the checks can't
//!   point git somewhere else;
//! * git runs through the safe [`Git`] runner with no system or global config (so a
//!   `core.bare`, `core.sharedRepository` or template setting there can't change the result),
//!   `--template=` and hooks at the null device, and an explicit `--initial-branch` (the
//!   person's valid `init.defaultBranch`, else `main`);
//! * afterwards the folder must still be the one held, `.git` the folder Tamma made, and Git's
//!   own repository folder `<folder>/.git`; otherwise only the `.git` Tamma made is removed;
//! * it makes the repository only: no commit, no file, no remote.
//!
//! The folder can't be entered by its open handle without `unsafe` (`fchdir` in the child),
//! which this workspace forbids, so git is started by path; a swap in that instant is found by
//! the checks afterwards and the request fails.
//!
//! Errors carry a stable code and a plain message; no path or git output is put in them.

use std::path::{Path, PathBuf};

use crate::runner::{Git, GitCmd};

/// The null device: hooks and config files git gets here are empty.
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The branch a new repository starts on when the person has no valid `init.defaultBranch`.
const DEFAULT_BRANCH: &str = "main";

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

/// Whether `folder` already is a repository by its layout: a `.git` of any kind, or a bare
/// repository. Read from the folder only (no git), so it answers for folders git can't read.
pub fn already_git(folder: &Path) -> bool {
    has_dot_git(folder) || looks_bare(folder)
}

/// A git command for `init` and its checks: no system or global config, no template.
fn isolated<'a>(git: &'a Git, cwd: &Path) -> GitCmd<'a> {
    git.cmd(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("GIT_CONFIG_SYSTEM", NULL_DEVICE)
}

/// Whether `meta` is a plain folder: not a link, and (on Windows) not a junction or other
/// reparse point.
fn plain_dir(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.is_dir() && !meta.file_type().is_symlink()
}

/// Checks `folder` before anything runs: see the module docs.
pub fn check_folder(git: &Git, folder: &Path) -> Result<(), InitError> {
    let meta = std::fs::symlink_metadata(folder).map_err(|_| InitError::NotAFolder)?;
    if !folder.is_absolute() || !plain_dir(&meta) {
        return Err(InitError::NotAFolder);
    }
    // The real path, so "above it" means the folders it really sits in.
    let real = tamma_core::paths::canonicalize(folder).map_err(|_| InitError::NotAFolder)?;
    if real != folder {
        return Err(InitError::NotAFolder);
    }
    if already_git(folder) {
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
    let out = isolated(git, folder)
        .args(["rev-parse", "--absolute-git-dir"])
        .run_allow_fail()
        .map_err(|_| InitError::GitUnavailable)?;
    if out.success()
        || !out
            .stderr
            .to_ascii_lowercase()
            .contains("not a git repository")
    {
        return Err(InitError::InsideRepository);
    }
    Ok(())
}

/// The branch a new repository starts on: the person's `init.defaultBranch` when it is a
/// plain branch name, else `main`.
pub fn initial_branch(git: &Git, folder: &Path) -> String {
    let configured = git
        .cmd(folder)
        .args(["config", "--global", "--get", "init.defaultBranch"])
        .run_allow_fail()
        .ok()
        .filter(|o| o.success())
        .map(|o| o.text());
    match configured {
        Some(name) if plain_branch(&name) => name,
        _ => DEFAULT_BRANCH.to_owned(),
    }
}

/// A branch name git accepts and that can't be read as an option or an expression.
fn plain_branch(name: &str) -> bool {
    name.len() <= 100
        && crate::runner::validate_user_ref(name).is_ok()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        && !name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
        && !name.ends_with(".lock")
        && name != "HEAD"
}

/// The folder held open while git runs, and the `.git` folder Tamma claimed in it.
struct Claim {
    folder: PathBuf,
    #[cfg(unix)]
    _held: std::fs::File,
    #[cfg(unix)]
    folder_id: (u64, u64),
    #[cfg(unix)]
    git_id: (u64, u64),
}

#[cfg(unix)]
fn lstat_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    plain_dir(&meta).then(|| (meta.dev(), meta.ino()))
}

impl Claim {
    /// Opens `folder` (never through a link) and makes its `.git` folder, which fails when
    /// anything named `.git` is there.
    fn take(folder: &Path) -> Result<Claim, InitError> {
        #[cfg(unix)]
        {
            use nix::sys::stat::{fstatat, mkdirat, Mode};
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            use std::os::unix::io::AsRawFd;
            let held = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
                .open(folder)
                .map_err(|_| InitError::NotAFolder)?;
            let meta = held.metadata().map_err(|_| InitError::NotAFolder)?;
            let folder_id = (meta.dev(), meta.ino());
            if lstat_id(folder) != Some(folder_id) {
                return Err(InitError::NotAFolder);
            }
            match mkdirat(
                Some(held.as_raw_fd()),
                ".git",
                Mode::from_bits_truncate(0o755),
            ) {
                Ok(()) => {}
                Err(nix::errno::Errno::EEXIST) => return Err(InitError::AlreadyGit),
                Err(_) => return Err(InitError::Failed),
            }
            let st = fstatat(
                Some(held.as_raw_fd()),
                ".git",
                nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
            )
            .map_err(|_| InitError::Failed)?;
            #[allow(clippy::unnecessary_cast)]
            let git_id = (st.st_dev as u64, st.st_ino as u64);
            Ok(Claim {
                folder: folder.to_path_buf(),
                _held: held,
                folder_id,
                git_id,
            })
        }
        #[cfg(not(unix))]
        {
            let meta = std::fs::symlink_metadata(folder).map_err(|_| InitError::NotAFolder)?;
            if !plain_dir(&meta) {
                return Err(InitError::NotAFolder);
            }
            match std::fs::create_dir(folder.join(".git")) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(InitError::AlreadyGit)
                }
                Err(_) => return Err(InitError::Failed),
            }
            Ok(Claim {
                folder: folder.to_path_buf(),
            })
        }
    }

    /// Whether the path still names the held folder, and its `.git` the folder Tamma made.
    fn intact(&self) -> bool {
        let dot_git = self.folder.join(".git");
        #[cfg(unix)]
        {
            lstat_id(&self.folder) == Some(self.folder_id)
                && lstat_id(&dot_git) == Some(self.git_id)
        }
        #[cfg(not(unix))]
        {
            let plain = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| plain_dir(&m));
            plain(&self.folder) && plain(&dot_git)
        }
    }

    /// Removes the `.git` Tamma made, only while it is still that folder.
    fn undo(&self) {
        if self.intact() {
            let _ = std::fs::remove_dir_all(self.folder.join(".git"));
        }
    }
}

/// Whether git's repository folder for `folder` is `<folder>/.git`.
fn git_dir_is_own(git: &Git, folder: &Path) -> bool {
    let Ok(out) = isolated(git, folder)
        .args(["rev-parse", "--absolute-git-dir"])
        .run_allow_fail()
    else {
        return false;
    };
    let own = tamma_core::paths::canonicalize(folder.join(".git")).ok();
    out.success()
        && own.is_some()
        && tamma_core::paths::canonicalize(Path::new(&out.text())).ok() == own
}

/// Makes `folder` (a real, absolute path) a Git repository after [`check_folder`]: see the
/// module docs.
pub fn init_repository(git: &Git, folder: &Path) -> Result<(), InitError> {
    check_folder(git, folder)?;
    let branch = initial_branch(git, folder);
    let claim = Claim::take(folder)?;
    let ran = isolated(git, folder)
        .args([
            "-c",
            &format!("core.hooksPath={NULL_DEVICE}"),
            "-c",
            "init.templateDir=",
            "init",
            "--quiet",
            "--template=",
            &format!("--initial-branch={branch}"),
        ])
        .run_allow_fail()
        .is_ok_and(|o| o.success());
    if ran && claim.intact() && git_dir_is_own(git, folder) && claim.intact() {
        return Ok(());
    }
    claim.undo();
    Err(InitError::Failed)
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn real_tmp() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::Builder::new().prefix("tgc").tempdir().unwrap();
        let real = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        (tmp, real)
    }

    #[test]
    fn the_claim_is_the_folder_tamma_made_and_fails_on_any_existing_dot_git() {
        let (_tmp, base) = real_tmp();
        let dir = base.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        let claim = Claim::take(&dir).unwrap();
        assert!(dir.join(".git").is_dir());
        assert!(claim.intact());
        // A second claim finds the `.git` and stops.
        assert!(matches!(Claim::take(&dir), Err(InitError::AlreadyGit)));
        claim.undo();
        assert!(!dir.join(".git").exists());

        std::fs::write(dir.join(".git"), "gitdir: /elsewhere\n").unwrap();
        assert!(matches!(Claim::take(&dir), Err(InitError::AlreadyGit)));
        assert_eq!(
            std::fs::read_to_string(dir.join(".git")).unwrap(),
            "gitdir: /elsewhere\n"
        );
    }

    #[test]
    fn a_folder_swapped_after_the_claim_is_noticed_and_left_alone() {
        let (_tmp, base) = real_tmp();
        let dir = base.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        let claim = Claim::take(&dir).unwrap();
        // Someone moves the folder away and puts another, with its own `.git`, in its place.
        std::fs::rename(&dir, base.join("moved")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/keep"), "theirs").unwrap();
        #[cfg(unix)]
        assert!(!claim.intact());
        #[cfg(unix)]
        {
            claim.undo();
            assert_eq!(
                std::fs::read_to_string(dir.join(".git/keep")).unwrap(),
                "theirs"
            );
        }
        // And a `.git` replaced by a link after the claim.
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let claim = Claim::take(&other).unwrap();
        std::fs::remove_dir(other.join(".git")).unwrap();
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, other.join(".git")).unwrap();
            assert!(!claim.intact());
            claim.undo();
            assert!(target.is_dir());
        }
    }

    #[test]
    fn only_plain_branch_names_are_used() {
        for ok in ["main", "trunk", "dev/main", "release-1.0"] {
            assert!(plain_branch(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "--upload-pack=x",
            "a..b",
            "a b",
            "HEAD",
            "x.lock",
            ".hidden",
            "a//b",
            "a/",
            "@{u}",
            "a~1",
            "a\nb",
        ] {
            assert!(!plain_branch(bad), "{bad:?}");
        }
    }
}
