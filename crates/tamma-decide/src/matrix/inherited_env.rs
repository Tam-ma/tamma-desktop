//! The environment the agent's shell inherits, as far as the caller knows it: the one input of a
//! classification that names variables.
//!
//! A script's own `T=1` is local only when no program it runs can read `T`; a name the shell
//! inherits may be read by any of them, so the reader fails closed on it (see
//! [`super::normalize::assignment_is_local`]). A few rules also read a value (`GIT_CONFIG_GLOBAL`,
//! `RIPGREP_CONFIG_PATH`, `CURL_HOME`, …) to find a file the program will read.
//!
//! The classifier never looks at this process's environment itself: whoever builds the
//! [`super::MatchContext`] says what the shell inherits ([`super::MatchContext::with_inherited_env`]).
//! The desktop gives the agent's launch environment together with its own ([`InheritedEnv::with`]);
//! the SaaS reader, which classifies for another computer, gives none; a test gives its own.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

/// Variables by name, matched by the platform's rule: on Windows a name in any case is the same
/// variable (`T` and `t`), as its environment reads them. Its `Debug` shows names only: a value
/// may be a credential (an agent's API key rides in its launch environment).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct InheritedEnv {
    /// Keyed by [`key`]; each holds the name as given and its value.
    vars: Arc<BTreeMap<OsString, (OsString, OsString)>>,
}

impl std::fmt::Debug for InheritedEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InheritedEnv")
            .field("names", &self.names().collect::<Vec<_>>())
            .finish()
    }
}

/// The name a variable is found by: as written, or on Windows in upper case.
fn key(name: &OsStr) -> OsString {
    if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.to_owned()
    }
}

impl InheritedEnv {
    /// These variables. A name given twice holds its last value, as `env` reads it.
    pub fn from_vars<K, V>(vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<OsString>,
        V: Into<OsString>,
    {
        let vars = vars
            .into_iter()
            .map(|(k, v)| {
                let (k, v) = (k.into(), v.into());
                (key(&k), (k, v))
            })
            .collect();
        Self {
            vars: Arc::new(vars),
        }
    }

    /// This process's environment, which a program it starts inherits; none once the reader
    /// went offline ([`super::host_disk::go_offline`]).
    pub fn of_this_process() -> Self {
        Self::from_vars(super::host_disk::vars_os())
    }

    /// Every name of `self` and of `newer`; where both hold a name, `newer`'s value. A name either
    /// holds is inherited, so the reader is never weaker for knowing two sources.
    #[must_use]
    pub fn with(&self, newer: &InheritedEnv) -> Self {
        let mut vars = (*self.vars).clone();
        vars.extend(newer.vars.iter().map(|(k, v)| (k.clone(), v.clone())));
        Self {
            vars: Arc::new(vars),
        }
    }

    /// The value of `name`, when it is set.
    pub fn var_os(&self, name: impl AsRef<OsStr>) -> Option<&OsStr> {
        self.vars
            .get(&key(name.as_ref()))
            .map(|(_, v)| v.as_os_str())
    }

    /// Whether `name` is set.
    pub fn is_set(&self, name: impl AsRef<OsStr>) -> bool {
        self.var_os(name).is_some()
    }

    /// The names set, as given.
    pub fn names(&self) -> impl Iterator<Item = &OsStr> {
        self.vars.values().map(|(k, _)| k.as_os_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_given_twice_holds_its_last_value() {
        let env = InheritedEnv::from_vars([("A", "1"), ("A", "2")]);
        assert_eq!(env.var_os("A"), Some(OsStr::new("2")));
        assert_eq!(env.names().count(), 1);
    }

    /// Windows names one variable in any case: `T` set means `t` is set.
    #[test]
    fn names_match_by_the_platforms_rule() {
        let env = InheritedEnv::from_vars([("T", "x")]);
        assert!(env.is_set("T"));
        assert_eq!(env.is_set("t"), cfg!(windows));
        assert!(!env.is_set("D"));
        assert!(!InheritedEnv::default().is_set("T"));
    }

    /// The desktop's case: a variable the agent's launch allowlist drops but the desktop has is
    /// still inherited (the agent's shell profile may export it again); where both hold a name,
    /// the launch value is the one the shell gets.
    #[test]
    fn a_union_keeps_every_name_and_the_newer_value() {
        let desktop = InheritedEnv::from_vars([("T", "desktop"), ("HOME", "/d")]);
        let launch = InheritedEnv::from_vars([("HOME", "/l"), ("PATH", "/bin")]);
        let both = desktop.with(&launch);
        assert_eq!(both.var_os("T"), Some(OsStr::new("desktop")));
        assert_eq!(both.var_os("HOME"), Some(OsStr::new("/l")));
        assert_eq!(both.var_os("PATH"), Some(OsStr::new("/bin")));
        let mut names: Vec<_> = both.names().collect();
        names.sort();
        assert_eq!(names, ["HOME", "PATH", "T"]);
    }

    /// A value may be a credential: printing the environment shows its names only.
    #[test]
    fn debug_shows_names_never_values() {
        let env = InheritedEnv::from_vars([("ANTHROPIC_API_KEY", "sk-not-a-real-key")]);
        let shown = format!("{env:?}");
        assert!(shown.contains("ANTHROPIC_API_KEY"), "{shown}");
        assert!(!shown.contains("sk-not-a-real-key"), "{shown}");
    }

    /// `PATH` is set in every process the tests run in.
    #[test]
    fn this_process_environment_is_read_whole() {
        let env = InheritedEnv::of_this_process();
        assert_eq!(env.var_os("PATH"), std::env::var_os("PATH").as_deref());
        assert_eq!(env.names().count(), std::env::vars_os().count());
    }
}
