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
//! A context that says nothing knows nothing ([`InheritedEnv::unknown`], the default): every name
//! may be set and no value can be relied on, so each rule takes its fail-closed branch. The
//! desktop gives the agent's launch environment and its own ([`InheritedEnv::launched`]); the
//! SaaS reader, which classifies for another computer, and a test that means "nothing" say so
//! ([`InheritedEnv::empty_known`]).
//!
//! Where two sources are known, a name either holds counts as set, and a rule that reads a value
//! weighs every value the shell may see: the launch environment's (or its absence: the launch
//! environment is built from an allowlist, so it often lacks what the desktop has) and the
//! desktop's, which the agent's own startup may pass on.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

/// Variables by [`key`]: each spelling of the name as given, with its value. On Windows two
/// spellings (`GIT_DIR`, `git_dir`) are one variable there, and which value it ends up with is
/// not known: both are kept.
type Vars = BTreeMap<OsString, BTreeMap<OsString, OsString>>;

/// What a classification knows of the shell's environment. Its `Debug` shows names only: a value
/// may be a credential (an agent's API key rides in its launch environment).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct InheritedEnv {
    /// `None`: nothing is known.
    known: Option<Arc<Sources>>,
    /// Names known not to be set (`env -u NAME`, `unset NAME`), exactly as spelled, whatever
    /// else is known. Empty for a known environment: [`InheritedEnv::without`] removes them
    /// there.
    unset: Arc<BTreeSet<OsString>>,
}

#[derive(PartialEq, Eq)]
struct Sources {
    /// The environment the shell starts from: a name it lacks is unset there.
    launch: Vars,
    /// Values another source may pass on (the desktop's own environment): a name it holds may be
    /// set with its value; one it lacks adds nothing.
    also: Vars,
}

/// The values the shell may see for one name: each `Some(value)`, or `None` for "not set".
pub type Candidates<'a> = Vec<Option<&'a OsStr>>;

impl std::fmt::Debug for InheritedEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = |vars: &Vars| {
            vars.values()
                .flat_map(|v| v.keys())
                .cloned()
                .collect::<Vec<_>>()
        };
        match &self.known {
            None => f
                .debug_struct("InheritedEnv(unknown)")
                .field("unset", &self.unset)
                .finish(),
            Some(s) => f
                .debug_struct("InheritedEnv")
                .field("launch", &names(&s.launch))
                .field("also", &names(&s.also))
                .finish(),
        }
    }
}

/// The name a variable is found by: as written, or on Windows in upper case, letter by letter
/// as its environment compares names (`É` and `é` are one variable there).
pub(crate) fn key(name: &OsStr) -> OsString {
    if !cfg!(windows) {
        return name.to_owned();
    }
    match name.to_str() {
        Some(s) => s
            .chars()
            .map(|c| {
                let mut upper = c.to_uppercase();
                match (upper.next(), upper.next()) {
                    (Some(u), None) => u,
                    // A letter whose upper case is longer (`ß`) is compared as it is.
                    _ => c,
                }
            })
            .collect::<String>()
            .into(),
        None => name.to_ascii_uppercase(),
    }
}

/// Whether two names are one variable in the shell's environment ([`key`]).
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a == b || key(OsStr::new(a)) == key(OsStr::new(b))
}

fn vars<K: Into<OsString>, V: Into<OsString>>(vars: impl IntoIterator<Item = (K, V)>) -> Vars {
    let mut out = Vars::new();
    for (k, v) in vars {
        let (k, v) = (k.into(), v.into());
        out.entry(key(&k)).or_default().insert(k, v);
    }
    out
}

impl InheritedEnv {
    /// Nothing known: every name may be set and no value can be relied on. The default, so a
    /// context its builder never told fails closed.
    pub fn unknown() -> Self {
        Self::default()
    }

    /// Known to be empty: the shell inherits no variable.
    pub fn empty_known() -> Self {
        Self::from_vars(std::iter::empty::<(OsString, OsString)>())
    }

    /// Exactly these variables. A name given twice holds its last value, as `env` reads it.
    pub fn from_vars<K, V>(launch: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<OsString>,
        V: Into<OsString>,
    {
        Self::launched(launch, std::iter::empty::<(OsString, OsString)>())
    }

    /// A shell started with `launch`, where `also` (the desktop's own environment) may pass on
    /// any of its variables too.
    pub fn launched<K1, V1, K2, V2>(
        launch: impl IntoIterator<Item = (K1, V1)>,
        also: impl IntoIterator<Item = (K2, V2)>,
    ) -> Self
    where
        K1: Into<OsString>,
        V1: Into<OsString>,
        K2: Into<OsString>,
        V2: Into<OsString>,
    {
        Self {
            known: Some(Arc::new(Sources {
                launch: vars(launch),
                also: vars(also),
            })),
            unset: Arc::default(),
        }
    }

    /// The same environment with `names` unset, as `env -u NAME` and `unset NAME` leave it. A
    /// name is removed only as spelled: the shell's names are case-sensitive, so `unset git_dir`
    /// leaves a `GIT_DIR` on Windows too. On Windows nothing is removed from an environment
    /// that is not known, which may hold the name in another spelling.
    pub fn without<N: AsRef<OsStr>>(&self, names: impl IntoIterator<Item = N>) -> Self {
        let names: BTreeSet<OsString> = names.into_iter().map(|n| n.as_ref().to_owned()).collect();
        if names.is_empty() {
            return self.clone();
        }
        match &self.known {
            Some(s) => {
                let keep = |vars: &Vars| {
                    vars.iter()
                        .map(|(k, spellings)| {
                            let left = spellings
                                .iter()
                                .filter(|(n, _)| !names.contains(*n))
                                .map(|(n, v)| (n.clone(), v.clone()))
                                .collect::<BTreeMap<_, _>>();
                            (k.clone(), left)
                        })
                        .filter(|(_, left)| !left.is_empty())
                        .collect::<Vars>()
                };
                Self {
                    known: Some(Arc::new(Sources {
                        launch: keep(&s.launch),
                        also: keep(&s.also),
                    })),
                    unset: Arc::default(),
                }
            }
            None if cfg!(windows) => self.clone(),
            None => Self {
                known: None,
                unset: Arc::new(self.unset.iter().cloned().chain(names).collect()),
            },
        }
    }

    /// This process's environment, which a program it starts inherits; none once the reader
    /// went offline ([`super::host_disk::go_offline`]).
    pub fn of_this_process() -> Self {
        Self::from_vars(super::host_disk::vars_os())
    }

    /// Whether `name` may be set in the shell: in either source, in any spelling the platform
    /// takes for it, or anywhere when nothing is known.
    pub fn may_be_set(&self, name: impl AsRef<OsStr>) -> bool {
        let Some(s) = &self.known else {
            return !self.unset.contains(name.as_ref());
        };
        let k = key(name.as_ref());
        s.launch.contains_key(&k) || s.also.contains_key(&k)
    }

    /// Whether some name the shell may inherit passes `test`, given in the form names are found
    /// by (upper case on Windows); `true` when nothing is known.
    pub fn any_name(&self, mut test: impl FnMut(&OsStr) -> bool) -> bool {
        let Some(s) = &self.known else { return true };
        s.launch.keys().chain(s.also.keys()).any(|k| test(k))
    }

    /// Every value the shell may see for `name`, `None` among them when it may be unset; `None`
    /// when nothing is known. A rule that reads a value weighs each and keeps the riskiest.
    pub fn candidates(&self, name: impl AsRef<OsStr>) -> Option<Candidates<'_>> {
        if self.known.is_none() && self.unset.contains(name.as_ref()) {
            return Some(vec![None]);
        }
        let s = self.known.as_ref()?;
        let k = key(name.as_ref());
        let mut out: Candidates<'_> = match s.launch.get(&k) {
            None => vec![None],
            Some(spellings) => spellings.values().map(|v| Some(v.as_os_str())).collect(),
        };
        for v in s.also.get(&k).into_iter().flat_map(BTreeMap::values) {
            if !out.contains(&Some(v.as_os_str())) {
                out.push(Some(v.as_os_str()));
            }
        }
        Some(out)
    }

    /// Whether `name` may hold a non-empty value in the shell; `true` when nothing is known.
    pub fn may_be_non_empty(&self, name: impl AsRef<OsStr>) -> bool {
        self.candidates(name)
            .is_none_or(|c| c.iter().any(|v| v.is_some_and(|v| !v.is_empty())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(v: &str) -> Option<&OsStr> {
        Some(OsStr::new(v))
    }

    #[test]
    fn a_name_given_twice_holds_its_last_value() {
        let env = InheritedEnv::from_vars([("A", "1"), ("A", "2")]);
        assert_eq!(env.candidates("A"), Some(vec![some("2")]));
        let mut names = 0;
        env.any_name(|_| {
            names += 1;
            false
        });
        assert_eq!(names, 1);
    }

    /// Windows names one variable in any case: `T` set means `t` is set.
    #[test]
    fn names_match_by_the_platforms_rule() {
        let env = InheritedEnv::from_vars([("T", "x")]);
        assert!(env.may_be_set("T"));
        assert_eq!(env.may_be_set("t"), cfg!(windows));
        assert!(!env.may_be_set("D"));
        assert!(!InheritedEnv::empty_known().may_be_set("T"));
    }

    /// Windows compares names letter by letter in upper case, beyond ASCII.
    #[cfg(windows)]
    #[test]
    fn windows_folds_every_letter_of_a_name() {
        let env = InheritedEnv::from_vars([("É", "x"), ("git_dir", "y")]);
        assert!(env.may_be_set("é"));
        assert_eq!(env.candidates("é"), Some(vec![some("x")]));
        assert!(env.any_name(|k| k == "GIT_DIR"));
    }

    /// Two spellings of one Windows variable: which value it ends up with is not known, so
    /// both are weighed.
    #[cfg(windows)]
    #[test]
    fn windows_keeps_every_spelling_of_a_name() {
        let env =
            InheritedEnv::launched([("GIT_DIR", "/a"), ("git_dir", "/b")], [("Git_Dir", "/c")]);
        assert_eq!(
            env.candidates("GIT_DIR"),
            Some(vec![some("/a"), some("/b"), some("/c")])
        );
        assert_eq!(
            env.without(["git_dir"]).candidates("GIT_DIR"),
            Some(vec![some("/a"), some("/c")])
        );
    }

    /// [`key`]'s other branches: a letter whose upper case is longer stays as it is; a name that
    /// is not Unicode is upper-cased in its ASCII letters only.
    #[cfg(windows)]
    #[test]
    fn windows_key_keeps_long_upper_cases_and_names_that_are_not_unicode() {
        use std::os::windows::ffi::OsStringExt;
        assert_eq!(key(OsStr::new("straße")), OsString::from("STRAßE"));
        let lone = OsString::from_wide(&[0xD800, u16::from(b'a')]);
        assert_eq!(key(&lone), OsString::from_wide(&[0xD800, u16::from(b'A')]));
        assert!(InheritedEnv::from_vars([(lone.clone(), OsString::from("x"))]).may_be_set(&lone));
    }

    /// Nothing known: every name may be set, no value is known, and every name test holds.
    #[test]
    fn an_unknown_environment_fails_closed() {
        let env = InheritedEnv::default();
        assert!(env.may_be_set("T"));
        assert!(env.any_name(|_| false));
        assert_eq!(env.candidates("HOME"), None);
        assert!(env.may_be_non_empty("RIPGREP_CONFIG_PATH"));
        let empty = InheritedEnv::empty_known();
        assert!(!empty.any_name(|_| true));
        assert_eq!(empty.candidates("HOME"), Some(vec![None]));
        assert!(!empty.may_be_non_empty("RIPGREP_CONFIG_PATH"));
    }

    /// The desktop's case: a name either source holds is set. A value reads as the launch
    /// environment's (or unset, when it lacks the name) and as the desktop's, when it has one.
    #[test]
    fn a_launch_with_the_desktop_environment_weighs_both() {
        let env = InheritedEnv::launched(
            [("HOME", "/l"), ("PATH", "/bin")],
            [("T", "desktop"), ("HOME", "/d"), ("PATH", "/bin")],
        );
        assert!(env.may_be_set("T"));
        assert!(env.may_be_set("PATH"));
        assert!(!env.may_be_set("D"));
        assert_eq!(env.candidates("T"), Some(vec![None, some("desktop")]));
        assert_eq!(env.candidates("HOME"), Some(vec![some("/l"), some("/d")]));
        assert_eq!(env.candidates("PATH"), Some(vec![some("/bin")]));
        assert_eq!(env.candidates("D"), Some(vec![None]));
        assert!(env.may_be_non_empty("T"));
    }

    /// `env -u NAME`, `unset NAME`: the name is not set, whatever the sources hold, even when
    /// nothing else is known. Other names keep what they had.
    #[test]
    fn a_name_the_line_removes_is_not_set() {
        let env = InheritedEnv::launched([("GIT_DIR", "/l")], [("GIT_DIR", "/d"), ("T", "x")]);
        let without = env.without(["GIT_DIR"]);
        assert!(!without.may_be_set("GIT_DIR"));
        assert_eq!(without.candidates("GIT_DIR"), Some(vec![None]));
        assert!(!without.any_name(|k| k == "GIT_DIR"));
        assert_eq!(without.candidates("T"), Some(vec![None, some("x")]));
        let unknown = InheritedEnv::unknown().without(["GIT_DIR"]);
        assert!(unknown.may_be_set("T"));
        assert_eq!(unknown.candidates("T"), None);
        // On Windows an unknown environment may hold the name in another spelling.
        assert_eq!(unknown.may_be_set("GIT_DIR"), cfg!(windows));
        assert_eq!(
            unknown.candidates("GIT_DIR"),
            (!cfg!(windows)).then(|| vec![None])
        );
        assert_eq!(unknown.may_be_non_empty("GIT_DIR"), cfg!(windows));
        // Removed only as spelled, on every platform: the shell's names are case-sensitive, so
        // keeping the other spelling fails closed (a changed expectation, by the shepherd's
        // ruling on the #934 review).
        assert!(InheritedEnv::from_vars([("git_dir", "x")])
            .without(["GIT_DIR"])
            .may_be_set("git_dir"));
    }

    /// A value may be a credential: printing the environment shows its names only.
    #[test]
    fn debug_shows_names_never_values() {
        let env = InheritedEnv::launched(
            [("ANTHROPIC_API_KEY", "sk-not-a-real-key")],
            [("OPENAI_API_KEY", "sk-another-fake")],
        );
        let shown = format!("{env:?}");
        assert!(shown.contains("ANTHROPIC_API_KEY"), "{shown}");
        assert!(shown.contains("OPENAI_API_KEY"), "{shown}");
        assert!(!shown.contains("sk-"), "{shown}");
    }

    /// This process's environment, whole: what a guard gives it.
    #[test]
    fn this_process_environment_is_read_whole() {
        let _guard = super::super::host_disk::hermetic_env(&[("TAMMA_ENV_A", "a")]);
        let env = InheritedEnv::of_this_process();
        assert_eq!(env.candidates("TAMMA_ENV_A"), Some(vec![some("a")]));
        assert!(!env.any_name(|k| k != "TAMMA_ENV_A"));
    }
}
