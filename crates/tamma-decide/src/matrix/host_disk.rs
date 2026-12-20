//! Every look the classifier takes at this computer: its disk (a file's kind, a link's target,
//! a folder's entries, a git file's text) and the environment this process passes on.
//!
//! On the desktop the agent runs on this computer, so the classifier looks there. A reader that
//! classifies a call for another computer (`tamma-shell-reader`, which the SaaS runs beside its
//! API, never on the runner) calls [`go_offline`] once at start: from then on, for the whole
//! process, this computer's disk and environment are never consulted. Every probe answers as if
//! nothing were there: no file, folder or link exists, no file can be read, no variable is set.
//! Paths then resolve as written against the call's context, and each rule that needs a fact
//! only the disk could give takes its fail-closed branch, as it does on the desktop for a path
//! that does not exist.
//!
//! The switch only ever turns on, so a classification never sees a mix of the two.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static OFFLINE: AtomicBool = AtomicBool::new(false);

/// Stops every later look at this computer's disk and environment, for the rest of the process.
pub fn go_offline() {
    OFFLINE.store(true, Ordering::SeqCst);
}

/// Whether [`go_offline`] ran.
pub fn offline() -> bool {
    OFFLINE.load(Ordering::SeqCst)
}

fn absent<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "this computer's disk is not consulted",
    ))
}

/// [`tamma_core::paths::canonicalize`]; offline, no path exists.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if offline() {
        return absent();
    }
    tamma_core::paths::canonicalize(path)
}

/// `std::fs::metadata`; offline, no path exists.
pub fn metadata(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    if offline() {
        return absent();
    }
    std::fs::metadata(path)
}

/// `std::fs::symlink_metadata`; offline, no path exists. Looked at once per decision
/// ([`tamma_core::paths::looked_once`]): one approval's checks ask the same few paths many
/// times, and on Windows each look costs far more than the check around it.
pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    if offline() {
        return absent();
    }
    let path = path.as_ref();
    tamma_core::paths::looked_once("symlink_metadata", path, || {
        std::fs::symlink_metadata(path).map_err(|e| (e.kind(), e.to_string()))
    })
    .map_err(|(kind, text)| io::Error::new(kind, text))
}

/// `std::fs::read_dir`; offline, no folder exists.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<std::fs::ReadDir> {
    if offline() {
        return absent();
    }
    std::fs::read_dir(path)
}

/// `std::fs::read_link`; offline, no link exists.
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if offline() {
        return absent();
    }
    std::fs::read_link(path)
}

/// `std::fs::read`; offline, no file exists.
pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    if offline() {
        return absent();
    }
    std::fs::read(path)
}

/// `std::fs::read_to_string`; offline, no file exists.
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    if offline() {
        return absent();
    }
    std::fs::read_to_string(path)
}

/// `Path::exists`; offline, false.
pub fn exists(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().exists()
}

/// `Path::is_dir`; offline, false.
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().is_dir()
}

/// `Path::is_file`; offline, false.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    !offline() && path.as_ref().is_file()
}

/// `std::env::var_os`; offline, nothing is set.
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    if offline() {
        return None;
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(found) = hermetic::lookup(key.as_ref()) {
        return found.map(OsString::from);
    }
    std::env::var_os(key)
}

/// `std::env::var`; offline, nothing is set.
pub fn var(key: impl AsRef<OsStr>) -> Result<String, std::env::VarError> {
    if offline() {
        return Err(std::env::VarError::NotPresent);
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(found) = hermetic::lookup(key.as_ref()) {
        return found.ok_or(std::env::VarError::NotPresent);
    }
    std::env::var(key)
}

/// `std::env::vars_os`; offline, nothing is set.
pub fn vars_os() -> Vec<(OsString, OsString)> {
    if offline() {
        return Vec::new();
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(all) = hermetic::all() {
        return all;
    }
    std::env::vars_os().collect()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub use hermetic::{hermetic_env, HermeticEnv};

/// A test's own environment for the classifier, in place of this process's.
///
/// The classifier reads the environment the agent's shell inherits: a script's own `T=1` is not
/// local when `T` is set there, so that rule fails closed. A test run in a process whose
/// environment held `T` (a CI job's `env:`, or on Windows `t`, which names the same variable)
/// read its own sample commands differently. [`hermetic_env`] makes this thread's lookups see
/// exactly the variables a test lists, and nothing of the process's.
#[cfg(any(test, feature = "test-fixtures"))]
mod hermetic {
    use std::cell::RefCell;
    use std::ffi::{OsStr, OsString};
    use std::marker::PhantomData;

    type Vars = Vec<(String, String)>;

    thread_local! {
        static VARS: RefCell<Option<Vars>> = const { RefCell::new(None) };
    }

    /// While alive, this thread's [`super::var_os`], [`super::var`] and [`super::vars_os`] see
    /// exactly the listed variables. Dropping it restores what the thread saw before, so guards
    /// nest. Bound to its thread: a classification it covers must run on the same thread.
    #[must_use = "the environment is the test's own only while the guard is alive"]
    pub struct HermeticEnv {
        previous: Option<Vars>,
        _thread_bound: PhantomData<*const ()>,
    }

    /// Makes this thread's environment lookups see exactly `vars` until the guard drops.
    pub fn hermetic_env(vars: &[(&str, &str)]) -> HermeticEnv {
        let vars = vars
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        HermeticEnv {
            previous: VARS.with(|cell| cell.replace(Some(vars))),
            _thread_bound: PhantomData,
        }
    }

    /// Shows no values: an environment may hold secrets.
    impl std::fmt::Debug for HermeticEnv {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HermeticEnv").finish_non_exhaustive()
        }
    }

    impl Drop for HermeticEnv {
        fn drop(&mut self) {
            let previous = self.previous.take();
            VARS.with(|cell| *cell.borrow_mut() = previous);
        }
    }

    /// `None` with no guard alive; otherwise the guard's value for `key`, matched by the
    /// platform's rule for names (Windows reads them in any case, as its environment does).
    pub(super) fn lookup(key: &OsStr) -> Option<Option<String>> {
        VARS.with(|cell| {
            let vars = cell.borrow();
            let found = vars.as_ref()?.iter().rev().find(|(k, _)| {
                if cfg!(windows) {
                    OsStr::new(k).eq_ignore_ascii_case(key)
                } else {
                    OsStr::new(k) == key
                }
            });
            Some(found.map(|(_, v)| v.clone()))
        })
    }

    /// `None` with no guard alive; otherwise the guard's variables.
    pub(super) fn all() -> Option<Vec<(OsString, OsString)>> {
        VARS.with(|cell| {
            let vars = cell.borrow();
            Some(
                vars.as_ref()?
                    .iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
            )
        })
    }

    #[cfg(test)]
    mod tests {
        use super::super::{var, var_os, vars_os};
        use super::*;

        /// `PATH` is set in every process the tests run in; the guard hides it.
        #[test]
        fn a_guard_shows_exactly_its_own_variables_and_restores_the_process_ones() {
            assert!(var_os("PATH").is_some());
            {
                let _outer = hermetic_env(&[("TAMMA_HERMETIC_A", "a")]);
                assert_eq!(var_os("TAMMA_HERMETIC_A"), Some("a".into()));
                assert_eq!(var("TAMMA_HERMETIC_A").as_deref(), Ok("a"));
                assert_eq!(var_os("PATH"), None);
                assert_eq!(var("PATH"), Err(std::env::VarError::NotPresent));
                assert_eq!(vars_os(), [("TAMMA_HERMETIC_A".into(), "a".into())]);
                {
                    let _inner = hermetic_env(&[]);
                    assert_eq!(var_os("TAMMA_HERMETIC_A"), None);
                    assert_eq!(vars_os(), []);
                }
                assert_eq!(var_os("TAMMA_HERMETIC_A"), Some("a".into()));
            }
            assert!(var_os("PATH").is_some());
            assert_eq!(vars_os(), std::env::vars_os().collect::<Vec<_>>());
        }

        /// A name listed twice reads as its last value, as `env` and `Command::env` do.
        #[test]
        fn the_last_of_a_name_listed_twice_wins() {
            let _env = hermetic_env(&[("TAMMA_HERMETIC_B", "1"), ("TAMMA_HERMETIC_B", "2")]);
            assert_eq!(var_os("TAMMA_HERMETIC_B"), Some("2".into()));
        }

        /// Windows names one variable in any case: `T` set means `t` is set.
        #[test]
        fn names_match_by_the_platforms_rule() {
            let _env = hermetic_env(&[("T", "x")]);
            assert_eq!(var_os("t").is_some(), cfg!(windows));
            assert_eq!(var_os("T"), Some("x".into()));
        }

        /// The guard covers only its own thread.
        #[test]
        fn another_thread_reads_the_process_environment() {
            let _env = hermetic_env(&[]);
            assert_eq!(var_os("PATH"), None);
            assert!(std::thread::spawn(|| var_os("PATH").is_some())
                .join()
                .unwrap());
        }
    }
}
