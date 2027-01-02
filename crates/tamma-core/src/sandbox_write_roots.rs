//! `TAMMA_SANDBOX_WRITE_ROOTS`: the only folders an agent's commands may write, set by whoever
//! starts Tamma (a benchmark that cannot wrap the agent in a sandbox of its own, because macOS
//! does not nest one `sandbox-exec` inside another).
//!
//! The value is a list of absolute folders, separated as `PATH` is on this OS (`:` on macOS and
//! Linux, `;` on Windows; see [`std::env::split_paths`]). When it is set:
//!
//! * the per-turn OS sandbox behind `CLAUDE_CODE_SHELL_PREFIX` lets commands write only inside
//!   these folders, the turn's own temporary folder (`TMPDIR`) and a few device files in `/dev`
//!   (the run folder stays readable, and writable only when it is inside one of them);
//! * Codex gets them as its `workspace-write` sandbox's writable roots.
//!
//! It fails closed: a folder that is not absolute, does not exist or is not a folder refuses the
//! run, with an error that names it, and so does one so broad it caps nothing: `/` (a drive
//! root), the home folder or a folder holding it, or a folder holding Tamma's state root. The
//! same check runs at run start and before every turn, so every driver gets the same answer.
//! Unset, nothing changes.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The variable's name.
pub const ENV: &str = "TAMMA_SANDBOX_WRITE_ROOTS";

/// Why the variable's value was refused. Each names the folder at fault.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteRootsError {
    #[error("{ENV}: \"{}\" is not an absolute path", .0.display())]
    NotAbsolute(PathBuf),
    #[error("{ENV}: \"{}\" does not exist", .0.display())]
    Missing(PathBuf),
    #[error("{ENV}: \"{}\" is not a folder", .0.display())]
    NotAFolder(PathBuf),
    #[error("{ENV}: \"{}\" is too broad to cap anything (a drive root, the home folder or a folder holding it, or a folder holding Tamma's state)", .0.display())]
    TooBroad(PathBuf),
    #[error("{ENV}: \"{}\" contains the running Tamma binary; pick a narrower write root", .0.display())]
    ContainsProbe(PathBuf),
}

impl WriteRootsError {
    /// A closed code for events and logs.
    pub fn code(&self) -> &'static str {
        match self {
            WriteRootsError::NotAbsolute(_) => "sandbox.write_root_not_absolute",
            WriteRootsError::Missing(_) => "sandbox.write_root_missing",
            WriteRootsError::NotAFolder(_) => "sandbox.write_root_not_a_folder",
            WriteRootsError::TooBroad(_) => "sandbox.write_root_too_broad",
            WriteRootsError::ContainsProbe(_) => "sandbox.write_root_contains_probe",
        }
    }

    /// The folder at fault, as it was given.
    pub fn path(&self) -> &Path {
        match self {
            WriteRootsError::NotAbsolute(p)
            | WriteRootsError::Missing(p)
            | WriteRootsError::NotAFolder(p)
            | WriteRootsError::TooBroad(p)
            | WriteRootsError::ContainsProbe(p) => p,
        }
    }
}

/// The write roots from this process's environment. `Ok(None)` when the variable is unset.
pub fn from_env() -> Result<Option<Vec<PathBuf>>, WriteRootsError> {
    let roots = parse(std::env::var_os(ENV).as_deref())?;
    if let Some(roots) = &roots {
        refuse_too_broad(roots, &protected_folders())?;
        if let Some(probe) = running_binary() {
            refuse_containing_probe(roots, probe)?;
        }
    }
    Ok(roots)
}

/// Canonical path of this running binary, resolved once.
fn running_binary() -> Option<&'static Path> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| crate::paths::canonicalize(&p).ok())
    })
    .as_deref()
}

/// Refuses a write root that holds the running binary (allowing confined commands to overwrite
/// the sandbox probe/daemon).
pub fn refuse_containing_probe(roots: &[PathBuf], probe: &Path) -> Result<(), WriteRootsError> {
    for root in roots {
        if probe.starts_with(root) {
            return Err(WriteRootsError::ContainsProbe(root.clone()));
        }
    }
    Ok(())
}

/// Folders a write root may not be or hold: this computer's home folders and Tamma's state
/// root, resolved as the roots are (those that do not exist are skipped).
fn protected_folders() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = crate::homes::local_homes()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let state = std::env::var_os(crate::paths::TAMMA_HOME_ENV)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| crate::paths::default_root().ok());
    out.extend(state);
    out.into_iter()
        .filter_map(|p| crate::paths::canonicalize(&p).ok())
        .collect()
}

/// Refuses a root that caps nothing: one with no parent (`/`, `C:\`), or one that is or holds
/// any of `protected` (the home folder, the state root).
pub fn refuse_too_broad(roots: &[PathBuf], protected: &[PathBuf]) -> Result<(), WriteRootsError> {
    for root in roots {
        if root.parent().is_none() || protected.iter().any(|p| p.starts_with(root)) {
            return Err(WriteRootsError::TooBroad(root.clone()));
        }
    }
    Ok(())
}

/// The write roots `value` names: each one checked and resolved ([`crate::paths::canonicalize`]:
/// links followed, in the spelling command-line tools understand on Windows), in order,
/// without repeats. `Ok(None)` when `value` is `None`. An empty value, or an empty entry (`a::b`),
/// is refused as not absolute: a set variable never means "no limit".
pub fn parse(value: Option<&OsStr>) -> Result<Option<Vec<PathBuf>>, WriteRootsError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for given in std::env::split_paths(value) {
        if !given.is_absolute() {
            return Err(WriteRootsError::NotAbsolute(given));
        }
        let resolved = match crate::paths::canonicalize(&given) {
            Ok(p) => p,
            Err(_) => return Err(WriteRootsError::Missing(given)),
        };
        if !resolved.is_dir() {
            return Err(WriteRootsError::NotAFolder(given));
        }
        if !roots.contains(&resolved) {
            roots.push(resolved);
        }
    }
    if roots.is_empty() {
        // `split_paths` yields at least one entry, so this is never reached; kept fail-closed.
        return Err(WriteRootsError::NotAbsolute(PathBuf::new()));
    }
    Ok(Some(roots))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn joined(paths: &[&Path]) -> OsString {
        std::env::join_paths(paths).unwrap()
    }

    #[test]
    fn a_root_that_caps_nothing_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(dir.path()).unwrap().join("home");
        let inside = home.join("work");
        std::fs::create_dir_all(&inside).unwrap();
        let state = home.join(".tamma");
        let protected = vec![home.clone(), state.clone()];
        let root = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
        for broad in [
            root,
            home.clone(),
            home.parent().unwrap().to_path_buf(),
            state,
        ] {
            let err = refuse_too_broad(std::slice::from_ref(&broad), &protected).unwrap_err();
            assert_eq!(err, WriteRootsError::TooBroad(broad.clone()));
            assert_eq!(err.code(), "sandbox.write_root_too_broad");
        }
        // A folder inside home is a real cap.
        assert_eq!(refuse_too_broad(&[inside], &protected), Ok(()));
    }

    #[test]
    fn links_trailing_separators_and_dot_dot_resolve_before_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(dir.path()).unwrap();
        let real = base.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let mut trailing = real.clone().into_os_string();
        trailing.push(std::path::MAIN_SEPARATOR_STR);
        let dotdot = real.join("sub").join("..");
        for given in [PathBuf::from(&trailing), dotdot] {
            let roots = parse(Some(given.as_os_str())).unwrap().unwrap();
            assert_eq!(roots, vec![real.clone()], "{}", given.display());
        }
        #[cfg(unix)]
        {
            let link = base.join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                parse(Some(link.as_os_str())).unwrap().unwrap(),
                vec![real.clone()]
            );
            // A link to `/` is as broad as `/`.
            let to_root = base.join("to-root");
            std::os::unix::fs::symlink("/", &to_root).unwrap();
            let roots = parse(Some(to_root.as_os_str())).unwrap().unwrap();
            assert!(matches!(
                refuse_too_broad(&roots, &[]),
                Err(WriteRootsError::TooBroad(_))
            ));
        }
    }

    #[test]
    fn unset_means_no_roots() {
        assert_eq!(parse(None), Ok(None));
    }

    #[test]
    fn existing_absolute_folders_are_resolved_in_order_without_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let value = joined(&[&b, &a, &b]);
        let roots = parse(Some(&value)).unwrap().unwrap();
        assert_eq!(
            roots,
            vec![
                crate::paths::canonicalize(&b).unwrap(),
                crate::paths::canonicalize(&a).unwrap()
            ]
        );
    }

    #[test]
    fn a_relative_root_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let value = joined(&[dir.path(), Path::new("relative/out")]);
        let err = parse(Some(&value)).unwrap_err();
        assert_eq!(err, WriteRootsError::NotAbsolute("relative/out".into()));
        assert!(err.to_string().contains("\"relative/out\""), "{err}");
        assert!(err.to_string().contains(ENV), "{err}");
    }

    #[test]
    fn a_missing_root_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-there");
        let value = joined(&[dir.path(), &missing]);
        let err = parse(Some(&value)).unwrap_err();
        assert_eq!(err, WriteRootsError::Missing(missing.clone()));
        assert!(
            err.to_string().contains(&*missing.to_string_lossy()),
            "{err}"
        );
        assert_eq!(err.code(), "sandbox.write_root_missing");
    }

    #[test]
    fn a_file_root_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let value = joined(&[&file]);
        assert_eq!(parse(Some(&value)), Err(WriteRootsError::NotAFolder(file)));
    }

    #[test]
    fn an_empty_value_or_entry_is_refused() {
        assert!(matches!(
            parse(Some(OsStr::new(""))),
            Err(WriteRootsError::NotAbsolute(_))
        ));
        let dir = tempfile::tempdir().unwrap();
        let mut value = dir.path().as_os_str().to_owned();
        value.push(if cfg!(windows) { ";;" } else { "::" });
        value.push(dir.path().as_os_str());
        assert!(matches!(
            parse(Some(&value)),
            Err(WriteRootsError::NotAbsolute(_))
        ));
    }

    #[test]
    fn a_root_containing_the_running_binary_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::paths::canonicalize(dir.path()).unwrap();
        let bin_dir = base.join("target/debug");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let probe = bin_dir.join("tammad");
        let err = refuse_containing_probe(std::slice::from_ref(&base), &probe).unwrap_err();
        assert_eq!(err, WriteRootsError::ContainsProbe(base.clone()));
        assert_eq!(err.code(), "sandbox.write_root_contains_probe");
        assert_eq!(err.path(), base.as_path());
        assert!(
            err.to_string().contains(&*base.to_string_lossy()),
            "message must name the folder: {err}"
        );
        let sibling = base.join("other");
        assert_eq!(refuse_containing_probe(&[sibling], &probe), Ok(()));
    }
}
