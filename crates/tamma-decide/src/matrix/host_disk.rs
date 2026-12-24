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
    super::read_meter::count_disk_call();
    tamma_core::paths::canonicalize(path)
}

/// `std::fs::metadata`; offline, no path exists.
pub fn metadata(path: impl AsRef<Path>) -> io::Result<std::fs::Metadata> {
    if offline() {
        return absent();
    }
    super::read_meter::count_disk_call();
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
        super::read_meter::count_disk_call();
        std::fs::symlink_metadata(path).map_err(|e| (e.kind(), e.to_string()))
    })
    .map_err(|(kind, text)| io::Error::new(kind, text))
}

/// `std::fs::read_dir`; offline, no folder exists.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<std::fs::ReadDir> {
    if offline() {
        return absent();
    }
    super::read_meter::count_disk_call();
    std::fs::read_dir(path)
}

/// `std::fs::read_link`; offline, no link exists.
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if offline() {
        return absent();
    }
    super::read_meter::count_disk_call();
    std::fs::read_link(path)
}

/// `std::fs::read`; offline, no file exists.
pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    if offline() {
        return absent();
    }
    super::read_meter::count_disk_call();
    std::fs::read(path)
}

/// The first `n` bytes of a file (fewer when it is shorter); offline, no file exists.
pub fn read_head(path: impl AsRef<Path>, n: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    if offline() {
        return absent();
    }
    let mut head = Vec::with_capacity(n);
    std::fs::File::open(path)?
        .take(u64::try_from(n).unwrap_or(u64::MAX))
        .read_to_end(&mut head)?;
    Ok(head)
}

/// `std::fs::read_to_string`; offline, no file exists.
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    if offline() {
        return absent();
    }
    super::read_meter::count_disk_call();
    std::fs::read_to_string(path)
}

/// `Path::exists`; offline, false.
pub fn exists(path: impl AsRef<Path>) -> bool {
    if offline() {
        return false;
    }
    super::read_meter::count_disk_call();
    path.as_ref().exists()
}

/// `Path::is_dir`; offline, false.
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    if offline() {
        return false;
    }
    super::read_meter::count_disk_call();
    path.as_ref().is_dir()
}

/// `Path::is_file`; offline, false.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    if offline() {
        return false;
    }
    super::read_meter::count_disk_call();
    path.as_ref().is_file()
}

/// `std::env::var_os`; offline, nothing is set.
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    if offline() {
        return None;
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Some(found) = hermetic::lookup(key.as_ref()) {
        return found;
    }
    std::env::var_os(key)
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
pub use hermetic::{hermetic_env, hermetic_env_os, HermeticEnv};

/// A test's own environment for what still reads this process's: the environment floor
/// (`env_floor`), [`crate::matrix::MatchContext::default`]'s home and config folders, and
/// [`crate::matrix::InheritedEnv::of_this_process`]. The classifier itself reads only the
/// environment its context carries. [`hermetic_env`] makes this thread's lookups see exactly the
/// variables a test lists, and nothing of the process's.
#[cfg(any(test, feature = "test-fixtures"))]
mod hermetic {
    use std::cell::{Cell, RefCell};
    use std::ffi::{OsStr, OsString};
    use std::marker::PhantomData;

    type Vars = Vec<(OsString, OsString)>;

    thread_local! {
        /// This thread's live guards, oldest first, each with its id. The newest one decides.
        static GUARDS: RefCell<Vec<(u64, Vars)>> = const { RefCell::new(Vec::new()) };
        static NEXT_ID: Cell<u64> = const { Cell::new(0) };
    }

    /// While alive, and while no guard made after it on this thread is alive, this thread's
    /// [`super::var_os`] and [`super::vars_os`] see exactly its variables.
    /// Dropping it removes only its own variables, in any order: with no guard left alive the
    /// thread reads the process environment again. Bound to its thread: a classification it
    /// covers must run on the same thread.
    #[must_use = "the environment is the test's own only while the guard is alive"]
    pub struct HermeticEnv {
        id: u64,
        _thread_bound: PhantomData<*const ()>,
    }

    /// Makes this thread's environment lookups see exactly `vars` until the guard drops.
    pub fn hermetic_env(vars: &[(&str, &str)]) -> HermeticEnv {
        hermetic_env_os(vars.iter().copied())
    }

    /// [`hermetic_env`] for names and values that need not be UTF-8. A name listed twice keeps
    /// its last value, and names match by the platform's rule, as the process environment does.
    pub fn hermetic_env_os<K: Into<OsString>, V: Into<OsString>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> HermeticEnv {
        let mut kept: Vars = Vec::new();
        for (name, value) in vars {
            let name = name.into();
            kept.retain(|(old, _)| !same_name(old, &name));
            kept.push((name, value.into()));
        }
        let id = NEXT_ID.with(|next| next.replace(next.get() + 1));
        GUARDS.with(|guards| guards.borrow_mut().push((id, kept)));
        HermeticEnv {
            id,
            _thread_bound: PhantomData,
        }
    }

    /// Windows reads a variable's name in any case, letter by letter beyond ASCII, as its
    /// environment does.
    fn same_name(a: &OsStr, b: &OsStr) -> bool {
        crate::matrix::inherited_env::key(a) == crate::matrix::inherited_env::key(b)
    }

    /// Shows no values: an environment may hold secrets.
    impl std::fmt::Debug for HermeticEnv {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("HermeticEnv").finish_non_exhaustive()
        }
    }

    impl Drop for HermeticEnv {
        fn drop(&mut self) {
            GUARDS.with(|guards| guards.borrow_mut().retain(|(id, _)| *id != self.id));
        }
    }

    /// `None` with no guard alive; otherwise the newest guard's value for `key`.
    pub(super) fn lookup(key: &OsStr) -> Option<Option<OsString>> {
        GUARDS.with(|guards| {
            let guards = guards.borrow();
            let (_, vars) = guards.last()?;
            Some(
                vars.iter()
                    .find(|(name, _)| same_name(name, key))
                    .map(|(_, value)| value.clone()),
            )
        })
    }

    /// `None` with no guard alive; otherwise the newest guard's variables.
    pub(super) fn all() -> Option<Vars> {
        GUARDS.with(|guards| guards.borrow().last().map(|(_, vars)| vars.clone()))
    }

    #[cfg(test)]
    mod tests {
        use super::super::{var_os, vars_os};
        use super::*;

        /// A variable these tests set in the process environment, in a child of their own: a
        /// test runner may start with an empty environment (`env -i`), so no other is assumed.
        const PROCESS: &str = "TAMMA_HERMETIC_PROCESS";

        /// `true` in the child that has [`PROCESS`] set. In the parent, runs `test` again in a
        /// child with it set, fails unless that passes, and returns `false`.
        #[allow(clippy::disallowed_types)]
        fn in_child_with_a_process_variable(test: &str) -> bool {
            if std::env::var_os(PROCESS).is_some() {
                return true;
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--test-threads", "1"])
                .env(PROCESS, "process")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && log.contains("1 passed"),
                "{log}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            false
        }

        #[test]
        fn a_guard_shows_exactly_its_own_variables_and_restores_the_process_ones() {
            if !in_child_with_a_process_variable(
                "matrix::host_disk::hermetic::tests::a_guard_shows_exactly_its_own_variables_and_restores_the_process_ones",
            ) {
                return;
            }
            assert_eq!(var_os(PROCESS), Some("process".into()));
            {
                let _outer = hermetic_env(&[("TAMMA_HERMETIC_A", "a")]);
                assert_eq!(var_os("TAMMA_HERMETIC_A"), Some("a".into()));
                assert_eq!(var_os(PROCESS), None);
                assert_eq!(vars_os(), [("TAMMA_HERMETIC_A".into(), "a".into())]);
                {
                    let _inner = hermetic_env(&[]);
                    assert_eq!(var_os("TAMMA_HERMETIC_A"), None);
                    assert_eq!(vars_os(), []);
                }
                assert_eq!(var_os("TAMMA_HERMETIC_A"), Some("a".into()));
            }
            assert_eq!(var_os(PROCESS), Some("process".into()));
            assert_eq!(vars_os(), std::env::vars_os().collect::<Vec<_>>());
        }

        /// Guards may drop in any order: each takes away only its own variables, and with none
        /// left the process environment shows again.
        #[test]
        fn guards_dropped_out_of_order_leave_the_newest_alive_one_and_then_the_process() {
            if !in_child_with_a_process_variable(
                "matrix::host_disk::hermetic::tests::guards_dropped_out_of_order_leave_the_newest_alive_one_and_then_the_process",
            ) {
                return;
            }
            let a = hermetic_env(&[]);
            let b = hermetic_env(&[("TAMMA_HERMETIC_X", "1")]);
            drop(a);
            assert_eq!(var_os("TAMMA_HERMETIC_X"), Some("1".into()));
            assert_eq!(var_os(PROCESS), None);
            drop(b);
            assert_eq!(var_os("TAMMA_HERMETIC_X"), None);
            assert_eq!(var_os(PROCESS), Some("process".into()));

            let a = hermetic_env(&[("TAMMA_HERMETIC_X", "a")]);
            let b = hermetic_env(&[("TAMMA_HERMETIC_X", "b")]);
            let c = hermetic_env(&[("TAMMA_HERMETIC_X", "c")]);
            drop(b);
            assert_eq!(var_os("TAMMA_HERMETIC_X"), Some("c".into()));
            drop(c);
            assert_eq!(var_os("TAMMA_HERMETIC_X"), Some("a".into()));
            drop(a);
            assert_eq!(var_os(PROCESS), Some("process".into()));
        }

        /// A name listed twice reads as its last value, as `env` and `Command::env` do, and
        /// the whole list agrees with the single lookup.
        #[test]
        fn the_last_of_a_name_listed_twice_wins_in_every_lookup() {
            let _env = hermetic_env(&[("B", "1"), ("B", "2")]);
            assert_eq!(var_os("B"), Some("2".into()));
            assert_eq!(vars_os(), [("B".into(), "2".into())]);
        }

        /// Windows names one variable in any case: `T` set means `t` is set, and `t` listed
        /// after `T` replaces it.
        #[test]
        fn names_match_by_the_platforms_rule() {
            let _env = hermetic_env(&[("T", "x")]);
            assert_eq!(var_os("t").is_some(), cfg!(windows));
            assert_eq!(var_os("T"), Some("x".into()));
            let _both = hermetic_env(&[("T", "x"), ("t", "y")]);
            assert_eq!(vars_os().len(), if cfg!(windows) { 1 } else { 2 });
            assert_eq!(
                var_os("T"),
                Some(if cfg!(windows) { "y" } else { "x" }.into())
            );
        }

        /// Windows compares names letter by letter in upper case, beyond ASCII.
        #[cfg(windows)]
        #[test]
        fn windows_folds_every_letter_of_a_name() {
            let _env = hermetic_env(&[("É", "x")]);
            assert_eq!(var_os("é"), Some("x".into()));
        }

        /// A guard prints no value: an environment may hold secrets.
        #[test]
        fn debug_shows_no_value() {
            let env = hermetic_env(&[("K", "secret")]);
            let shown = format!("{env:?}");
            assert!(!shown.contains("secret"), "{shown}");
        }

        /// A name or value that is not UTF-8 is kept as it is.
        #[cfg(unix)]
        #[test]
        fn names_and_values_need_not_be_utf8() {
            use std::os::unix::ffi::OsStringExt;
            let odd = OsString::from_vec(vec![b'N', 0xff]);
            let _env = hermetic_env_os([
                (odd.clone(), odd.clone()),
                (OsString::from("V"), odd.clone()),
            ]);
            assert_eq!(var_os(&odd), Some(odd.clone()));
            assert_eq!(var_os("V"), Some(odd.clone()));
            assert_eq!(vars_os().len(), 2);
        }

        /// The guard covers only its own thread.
        #[test]
        fn another_thread_reads_the_process_environment() {
            if !in_child_with_a_process_variable(
                "matrix::host_disk::hermetic::tests::another_thread_reads_the_process_environment",
            ) {
                return;
            }
            let _env = hermetic_env(&[]);
            assert_eq!(var_os(PROCESS), None);
            assert!(std::thread::spawn(|| var_os(PROCESS).is_some())
                .join()
                .unwrap());
        }
    }
}
