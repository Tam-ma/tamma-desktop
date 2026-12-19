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
//! run, with an error that names it. Unset, nothing changes.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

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
}

impl WriteRootsError {
    /// A closed code for events and logs.
    pub fn code(&self) -> &'static str {
        match self {
            WriteRootsError::NotAbsolute(_) => "sandbox.write_root_not_absolute",
            WriteRootsError::Missing(_) => "sandbox.write_root_missing",
            WriteRootsError::NotAFolder(_) => "sandbox.write_root_not_a_folder",
        }
    }

    /// The folder at fault, as it was given.
    pub fn path(&self) -> &Path {
        match self {
            WriteRootsError::NotAbsolute(p)
            | WriteRootsError::Missing(p)
            | WriteRootsError::NotAFolder(p) => p,
        }
    }
}

/// The write roots from this process's environment. `Ok(None)` when the variable is unset.
pub fn from_env() -> Result<Option<Vec<PathBuf>>, WriteRootsError> {
    parse(std::env::var_os(ENV).as_deref())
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
}
