//! [`Cmd`]: the only way Tamma's production code starts a program. It is
//! [`std::process::Command`] with one difference: every run (`spawn`, `output`, `status`, and
//! their `_retrying` forms) first records `ACT.PROCESS.STARTED` ([`crate::act_own`]).
//!
//! The event names the program, its subcommand (`git commit`, `gh pr`), how many arguments it
//! got, the folder it ran in and the action id. Never the arguments themselves: they can carry a
//! prompt, a commit message, a script or a token. Never the environment either.
//!
//! The act is recorded before the program runs, so a program that hangs or is killed is still
//! recorded. Its exit is an outcome, not an act: the caller's own events carry it.
#![allow(clippy::disallowed_types)]

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use serde_json::{json, Map};

use crate::act_events as act;
use crate::act_own::{self, OwnAct};

/// A program to run. Builder methods match [`std::process::Command`]'s.
#[derive(Debug)]
pub struct Cmd {
    inner: Command,
    action: Option<&'static str>,
    fold: bool,
    unrecorded: bool,
    runs: Option<(String, Vec<String>)>,
    /// Started leading a process group of its own (`process_group(0)`).
    leads_group: bool,
}

impl Cmd {
    pub fn new(program: impl AsRef<OsStr>) -> Cmd {
        Cmd {
            inner: Command::new(program),
            action: None,
            fold: false,
            unrecorded: false,
            runs: None,
            leads_group: false,
        }
    }

    /// Marks this run as foldable (a process listing, a port check, a check run repeated in one
    /// folder): its act may be coalesced whatever its action id's level ([`crate::act_own`]).
    pub fn foldable(&mut self) -> &mut Cmd {
        self.fold = true;
        self
    }

    /// Not an act of its own: a read that is part of starting another command, which is recorded
    /// (git's settings, before each git command).
    pub fn part_of_another(&mut self) -> &mut Cmd {
        self.unrecorded = true;
        self
    }

    /// The program this command wraps (a sandbox runner around it): the act names `program`
    /// and its subcommand, not the wrapper's.
    pub fn records_as(&mut self, program: &str, args: &[String]) -> &mut Cmd {
        self.runs = Some((program.to_owned(), args.to_vec()));
        self
    }

    /// The action id this run is recorded as, when it isn't derived from the program (a git
    /// subcommand's own id, else `shell.run.local`).
    pub fn act_as(&mut self, action_id: &'static str) -> &mut Cmd {
        self.action = Some(action_id);
        self
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Cmd {
        self.inner.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Cmd
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.inner.args(args);
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Cmd {
        self.inner.env(key, value);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Cmd
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.inner.envs(vars);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Cmd {
        self.inner.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Cmd {
        self.inner.env_clear();
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Cmd {
        self.inner.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Cmd {
        self.inner.stdin(cfg);
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Cmd {
        self.inner.stdout(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Cmd {
        self.inner.stderr(cfg);
        self
    }

    /// Runs the program in its own process group (`0`: a new group led by the child).
    #[cfg(unix)]
    pub fn process_group(&mut self, pgroup: i32) -> &mut Cmd {
        std::os::unix::process::CommandExt::process_group(&mut self.inner, pgroup);
        self.leads_group = pgroup == 0;
        self
    }

    /// Windows process creation flags (`CREATE_NO_WINDOW`, …).
    #[cfg(windows)]
    pub fn creation_flags(&mut self, flags: u32) -> &mut Cmd {
        std::os::windows::process::CommandExt::creation_flags(&mut self.inner, flags);
        self
    }

    /// A Windows argument passed as written, without quoting.
    #[cfg(windows)]
    pub fn raw_arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Cmd {
        std::os::windows::process::CommandExt::raw_arg(&mut self.inner, arg);
        self
    }

    pub fn get_program(&self) -> &OsStr {
        self.inner.get_program()
    }

    pub fn get_args(&self) -> std::process::CommandArgs<'_> {
        self.inner.get_args()
    }

    pub fn get_envs(&self) -> std::process::CommandEnvs<'_> {
        self.inner.get_envs()
    }

    /// Records the act, then [`Command::spawn`].
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.record();
        self.inner.spawn()
    }

    /// Records the act, then [`Command::output`].
    pub fn output(&mut self) -> io::Result<Output> {
        self.record();
        self.inner.output()
    }

    /// Records the act, then [`Command::status`].
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.record();
        self.inner.status()
    }

    /// Records the act, then [`crate::spawn_retry::SpawnRetry::spawn_retrying`].
    pub fn spawn_retrying(&mut self) -> io::Result<Child> {
        self.record();
        crate::spawn_retry::SpawnRetry::spawn_retrying(&mut self.inner)
    }

    /// [`Self::spawn`] for a program that outlives this call: recorded for the run on this
    /// thread right after it starts ([`crate::long_lived::started`]). Hold the [`Recorded`] as
    /// long as the program runs.
    ///
    /// [`Recorded`]: crate::long_lived::Recorded
    pub fn spawn_long_lived(
        &mut self,
        kind: crate::long_lived::LongLived,
    ) -> io::Result<(Child, crate::long_lived::Recorded)> {
        let child = self.spawn()?;
        let recorded = crate::long_lived::started(kind, child.id(), self.leads_group);
        Ok((child, recorded))
    }

    /// [`Self::spawn_retrying`] for a program that outlives this call, recorded like
    /// [`Self::spawn_long_lived`].
    pub fn spawn_retrying_long_lived(
        &mut self,
        kind: crate::long_lived::LongLived,
    ) -> io::Result<(Child, crate::long_lived::Recorded)> {
        let child = self.spawn_retrying()?;
        let recorded = crate::long_lived::started(kind, child.id(), self.leads_group);
        Ok((child, recorded))
    }

    /// Like [`Self::spawn_retrying_long_lived`], checking `cancelled()` before every spawn
    /// attempt (including retries on `ExecutableFileBusy`) and returning `Ok(None)` if cancelled
    /// before starting.
    pub fn spawn_retrying_long_lived_unless(
        &mut self,
        kind: crate::long_lived::LongLived,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Option<(Child, crate::long_lived::Recorded)>> {
        if cancelled() {
            return Ok(None);
        }
        self.record();
        let Some(child) =
            crate::spawn_retry::SpawnRetry::spawn_retrying_unless(&mut self.inner, cancelled)?
        else {
            return Ok(None);
        };
        let recorded = crate::long_lived::started(kind, child.id(), self.leads_group);
        Ok(Some((child, recorded)))
    }

    /// Records the act, then [`crate::spawn_retry::SpawnRetry::output_retrying`].
    pub fn output_retrying(&mut self) -> io::Result<Output> {
        self.record();
        crate::spawn_retry::SpawnRetry::output_retrying(&mut self.inner)
    }

    /// Records the act, then [`crate::spawn_retry::SpawnRetry::status_retrying`].
    pub fn status_retrying(&mut self) -> io::Result<ExitStatus> {
        self.record();
        crate::spawn_retry::SpawnRetry::status_retrying(&mut self.inner)
    }

    /// Records the act, then hands the underlying command to `spawn`, for the ways of starting
    /// it this type doesn't wrap: a process group from another crate, or a `pre_exec` hook in a
    /// crate that allows `unsafe`. `spawn` must start the program: the act is already recorded.
    pub fn spawn_std<T>(&mut self, spawn: impl FnOnce(&mut Command) -> T) -> T {
        self.record();
        spawn(&mut self.inner)
    }

    /// Records the act and waits for it to reach the store ([`act_own::flush`]): `exec` never
    /// returns, so nothing queued would be written. Then replaces this process with the program
    /// (Unix `exec`). Returns only on failure.
    #[cfg(unix)]
    pub fn exec(&mut self) -> io::Error {
        self.record();
        act_own::flush();
        std::os::unix::process::CommandExt::exec(&mut self.inner)
    }

    fn record(&self) {
        if self.unrecorded {
            return;
        }
        let (program, args) = match &self.runs {
            Some((program, args)) => (program.clone(), args.clone()),
            None => (
                self.inner.get_program().to_string_lossy().into_owned(),
                self.inner
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ),
        };
        let mut act = started(&program, &args, self.inner.get_current_dir(), self.action);
        act.fold |= self.fold;
        act_own::record(act);
    }
}

/// Whether `child` has exited, leaving it unreaped (`WNOWAIT`) so its pid and process-group id
/// remain reserved until the caller explicitly signals the group and reaps it. Returns `None`
/// when `waitid` cannot determine the state.
#[cfg(unix)]
pub fn exited_unreaped(child: &Child) -> Option<bool> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
    let pid = Pid::from_raw(i32::try_from(child.id()).ok()?)?;
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), options) {
            Ok(status) => return Some(status.is_some()),
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
}

/// The `ACT.PROCESS.STARTED` act for a program run: shared by [`Cmd`] and the runners that
/// start programs another way (a terminal's PTY).
pub fn started(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    action: Option<&'static str>,
) -> OwnAct {
    let name = program_name(program);
    let is_git = name.eq_ignore_ascii_case("git");
    let sub = if is_git {
        git_subcommand(args)
    } else {
        args.iter()
            .find(|a| !a.starts_with('-'))
            .and_then(|a| known_subcommand(&name, a))
    };
    let action_id = action.unwrap_or_else(|| {
        if is_git {
            git_action(args)
        } else if elevated(&name, args) {
            "shell.run.elevated"
        } else {
            "shell.run.local"
        }
    });
    let shown_cwd = cwd.map(|c| hostless(&act::shown_path(&c.to_string_lossy(), None)));
    let mut body = Map::new();
    body.insert("program".into(), json!(name));
    body.insert("subcommand".into(), json!(sub));
    body.insert("argc".into(), json!(args.len()));
    body.insert("cwd".into(), json!(shown_cwd));
    OwnAct {
        event_type: act::PROCESS_STARTED,
        action_id,
        // The same act in the same folder: a storm in one checkout never hides acts in another.
        key: format!(
            "{name} {} {action_id} {}",
            sub.unwrap_or(""),
            shown_cwd.as_deref().unwrap_or("")
        ),
        body,
        // `git add` repeats in one checkout as a run stages its work.
        fold: is_git && sub == Some("add"),
    }
}

/// A run as administrator: `sudo` and its kin, or an AppleScript that asks for administrator
/// privileges.
fn elevated(name: &str, args: &[String]) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sudo" | "su" | "doas" | "pkexec" | "runas" | "gsudo"
    ) || (name == "osascript"
        && args.iter().any(|a| {
            a.to_ascii_lowercase()
                .contains("with administrator privileges")
        }))
}

/// The program's bare name (`/usr/bin/git` → `git`, `git.exe` → `git`), or `[REDACTED]` when
/// it looks like a credential, and with any network host shown as `[HOST]`.
fn program_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    // `.exe` in any case (`git.exe`, `SUDO.EXE`, `Sudo.Exe`); the suffix is ASCII, so the cut
    // falls on a character boundary.
    let base = if base.len() > 4 && base.to_ascii_lowercase().ends_with(".exe") {
        &base[..base.len() - 4]
    } else {
        base
    };
    if looks_secret(base) {
        return crate::redact::REDACTED.to_owned();
    }
    act::clip(&hostless(base), act::MAX_NAME_CHARS)
}

/// A known credential shape, or a long run of letters and digits mixed (a key, a hash).
fn looks_secret(text: &str) -> bool {
    if crate::redact::redact_known_tokens(text) != text {
        return true;
    }
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| {
        let hex = run.len() >= 16 && run.chars().all(|c| c.is_ascii_hexdigit());
        let mixed = run.len() >= 20
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic());
        hex || mixed
    })
}

/// `text` with every path segment that looks like a network host (an IP address, or a domain
/// name ending in a common top-level domain) shown as `[HOST]`: no stored event names a host.
fn hostless(text: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(\d{1,3}(\.\d{1,3}){3}|([a-z0-9-]+\.)+(com|org|net|io|dev|ai|co|cloud|app|example|invalid|test|internal|local|lan|gov|edu))$",
        )
        .expect("constant host regex compiles")
    });
    text.split('/')
        .map(|seg| if re.is_match(seg) { "[HOST]" } else { seg })
        .collect::<Vec<_>>()
        .join("/")
}

/// The subcommands shown for each program that has them: a closed set, so a host (`ssh prod-db`),
/// a target (`curl localhost`) or text (`echo …`) never becomes a subcommand. Anything else is
/// `null`.
const SUBCOMMANDS: &[(&[&str], &[&str])] = &[
    (
        &["cargo"],
        &[
            "add",
            "bench",
            "build",
            "check",
            "clean",
            "clippy",
            "doc",
            "fetch",
            "fmt",
            "generate-lockfile",
            "install",
            "metadata",
            "nextest",
            "publish",
            "remove",
            "run",
            "test",
            "tree",
            "update",
        ],
    ),
    (
        &["npm", "pnpm", "yarn", "bun"],
        &[
            "add",
            "audit",
            "build",
            "ci",
            "create",
            "dlx",
            "exec",
            "init",
            "install",
            "link",
            "list",
            "ls",
            "outdated",
            "pack",
            "publish",
            "remove",
            "run",
            "start",
            "test",
            "uninstall",
            "update",
            "upgrade",
            "view",
            "x",
        ],
    ),
    (
        &["go"],
        &[
            "build", "env", "fmt", "generate", "get", "install", "mod", "run", "test", "version",
            "vet", "work",
        ],
    ),
    (
        &["docker", "podman"],
        &[
            "build", "compose", "exec", "images", "info", "inspect", "logs", "ps", "pull", "push",
            "rm", "run", "start", "stop", "version",
        ],
    ),
    (
        &["kubectl"],
        &[
            "apply", "delete", "describe", "exec", "get", "logs", "rollout", "version",
        ],
    ),
    (
        &["gh"],
        &[
            "api", "auth", "browse", "gist", "issue", "label", "pr", "release", "repo", "run",
            "search", "secret", "status", "workflow",
        ],
    ),
    (
        &["pip", "pip3", "uv", "poetry"],
        &[
            "add",
            "build",
            "download",
            "freeze",
            "install",
            "list",
            "lock",
            "pip",
            "publish",
            "remove",
            "run",
            "show",
            "sync",
            "uninstall",
            "update",
            "venv",
        ],
    ),
    (
        &["brew", "apt", "apt-get"],
        &[
            "info",
            "install",
            "list",
            "purge",
            "remove",
            "search",
            "uninstall",
            "update",
            "upgrade",
        ],
    ),
];

/// `word` from `program`'s closed set of subcommands ([`SUBCOMMANDS`]), if it is one.
fn known_subcommand(program: &str, word: &str) -> Option<&'static str> {
    SUBCOMMANDS
        .iter()
        .find(|(programs, _)| programs.contains(&program))
        .and_then(|(_, subs)| subs.iter().copied().find(|s| *s == word))
}

/// Git's subcommands Tamma names ([`git_action`] knows each one). Any other word (an alias, an
/// external `git-*` program) is `null`.
const GIT_SUBCOMMANDS: &[&str] = &[
    "add",
    "am",
    "apply",
    "blame",
    "branch",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-ref-format",
    "checkout",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "commit-tree",
    "config",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "fetch",
    "filter-branch",
    "filter-repo",
    "for-each-ref",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "help",
    "init",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "mktree",
    "mv",
    "name-rev",
    "notes",
    "pack-refs",
    "prune",
    "pull",
    "push",
    "range-diff",
    "read-tree",
    "rebase",
    "reflog",
    "remote",
    "repack",
    "replace",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-ref",
    "sparse-checkout",
    "stash",
    "status",
    "submodule",
    "switch",
    "symbolic-ref",
    "tag",
    "update-index",
    "update-ref",
    "var",
    "verify-commit",
    "version",
    "worktree",
    "write-tree",
];

/// Git's global options that take their value as the next argument.
const GIT_VALUE_OPTIONS: &[&str] = &[
    "-c",
    "-C",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--exec-path",
    "--super-prefix",
    "--attr-source",
    "--list-cmds",
];

/// The index of git's subcommand in `args`: the first word after the global options (`-c k=v`,
/// `-C dir`, `--config-env=k=v`, `--no-pager`).
fn git_subcommand_at(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if GIT_VALUE_OPTIONS.contains(&a) {
            i += 2;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            return Some(i);
        }
    }
    None
}

/// Git's subcommand, when it is one Tamma names ([`GIT_SUBCOMMANDS`]).
fn git_subcommand(args: &[String]) -> Option<&'static str> {
    let at = git_subcommand_at(args)?;
    GIT_SUBCOMMANDS.iter().copied().find(|s| *s == args[at])
}

/// Git's options that only print information (`git --version`).
const GIT_INFO_OPTIONS: &[&str] = &[
    "--version",
    "-v",
    "--help",
    "-h",
    "--exec-path",
    "--html-path",
    "--man-path",
    "--info-path",
];

/// The action id a git run performs, from the shipped matrix. Flags are matched by prefix, by
/// git's own abbreviations (`--del` is `--delete`) and in clusters (`-fu` is `-f -u`). A form it
/// doesn't fully know never maps below `shell.run.local`: an option outside [`KNOWN_LONG`] /
/// [`KNOWN_SHORT`] after the subcommand, or a global option before it that isn't
/// [`known_global`], lifts any lower id to it. Every argument is looked at, past a `--` too: a
/// `--` may be an option's value (`commit -m -- --amend`), so the risky reading wins.
fn git_action(args: &[String]) -> &'static str {
    let id = classify_git(args);
    if !LOW_GIT_IDS.iter().any(|(low, _)| *low == id) {
        return id;
    }
    let Some(at) = git_subcommand_at(args) else {
        return id;
    };
    let sub = args[at].as_str();
    if !known_globals(&args[..at]) || args[at + 1..].iter().any(|a| !known_option(a, sub)) {
        "shell.run.local"
    } else {
        id
    }
}

/// The start of the names of the variables Tamma's git runner gives `--config-env` to switch
/// off what a repository's own settings would start.
pub const GIT_OFF_ENV: &str = "TAMMA_GIT_OFF_";

/// Whether every global option before git's subcommand is one that runs nothing else: a folder
/// (`-C`, `--git-dir`, `--work-tree`), no pager, and `-c` settings [`known_config`] knows.
fn known_globals(globals: &[String]) -> bool {
    let mut i = 0;
    while i < globals.len() {
        let a = globals[i].as_str();
        let value = globals.get(i + 1).map(String::as_str);
        let (known, used) = match a {
            "-c" => (value.is_some_and(known_config), 2),
            "-C" | "--git-dir" | "--work-tree" | "--namespace" => (value.is_some(), 2),
            _ if a.starts_with("--git-dir=")
                || a.starts_with("--work-tree=")
                || a.starts_with("--namespace=") =>
            {
                (true, 1)
            }
            _ if a.starts_with("--config-env=")
                && a.rsplit_once('=')
                    .is_some_and(|(_, name)| name.starts_with(GIT_OFF_ENV)) =>
            {
                (true, 1)
            }
            "--no-pager"
            | "-P"
            | "--no-replace-objects"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs"
            | "--no-optional-locks"
            | "--bare"
            | "--no-lazy-fetch"
            | "--no-advice" => (true, 1),
            _ => (false, 1),
        };
        if !known {
            return false;
        }
        i += used;
    }
    true
}

/// This platform's null device.
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Tamma's own empty hooks folder: an absolute path ending in `.no-hooks` (the run folder's),
/// or in `.no-hooks/none` (a restack's: a path below a file, so nothing can be there). A
/// relative path resolves inside the checkout, which can ship hooks there, so it isn't one.
fn own_hooks_folder(value: &str) -> bool {
    let path = Path::new(value);
    let mut names = path.components().rev().map(|c| c.as_os_str());
    let last = names.next();
    path.is_absolute()
        && (last == Some(".no-hooks".as_ref())
            || (last == Some("none".as_ref()) && names.next() == Some(".no-hooks".as_ref())))
}

/// A `-c key=value` setting that can't make git run a program it wouldn't run anyway: one of
/// [`KNOWN_CONFIG`] with a value it allows (an "off" value counts only for the key it turns off:
/// `core.fsmonitor=false` is known, `core.pager=false` is not), a filter driver turned off, or
/// `core.hooksPath` at this platform's null device or at Tamma's own empty hooks folder
/// ([`own_hooks_folder`]). Keys are matched without case, as git does.
fn known_config(setting: &str) -> bool {
    let (key, value) = setting.split_once('=').unwrap_or((setting, "true"));
    let key = key.to_ascii_lowercase();
    if key == "core.hookspath" {
        return value == NULL_DEVICE || own_hooks_folder(value);
    }
    if let Some(driver) = key.strip_prefix("filter.") {
        return match driver.rsplit_once('.') {
            Some((_, "clean" | "smudge" | "process")) => value.is_empty(),
            Some((_, "required")) => true,
            _ => false,
        };
    }
    KNOWN_CONFIG
        .iter()
        .find(|(k, _)| *k == key)
        .is_some_and(|(_, values)| values.is_empty() || values.contains(&value))
}

/// Settings that can't name a program, with the values each may take (empty: any value).
/// A program setting is known only turned off.
const KNOWN_CONFIG: &[(&str, &[&str])] = &[
    ("advice.detachedhead", &[]),
    ("color.ui", &[]),
    ("core.alternaterefscommand", &[""]),
    ("core.excludesfile", &[]),
    ("core.fsmonitor", &["false"]),
    ("core.pager", &["cat"]),
    ("core.quotepath", &[]),
    ("core.usereplacerefs", &[]),
    ("diff.external", &[""]),
    ("gc.auto", &[]),
    ("init.defaultbranch", &[]),
    ("init.templatedir", &[""]),
    ("log.showsignature", &[]),
    ("maintenance.auto", &[]),
    ("protocol.allow", &["never"]),
    ("protocol.ext.allow", &["never"]),
    ("protocol.file.allow", &[]),
    ("protocol.git.allow", &[]),
    ("protocol.http.allow", &[]),
    ("protocol.https.allow", &[]),
    ("protocol.ssh.allow", &[]),
    ("user.email", &[]),
    ("user.name", &[]),
];

/// The subcommands where `-u`, `-c` and `--template` name a program, a setting or hooks to copy
/// (`clone -u <upload-pack>`, `clone -c core.sshCommand=…`, `init --template=<hooks>`).
const PROGRAM_OPTION_SUBS: &[&str] = &[
    "clone",
    "fetch",
    "pull",
    "ls-remote",
    "init",
    "submodule",
    "lfs",
];

/// The ids `git_action` gives that sit below `shell.run.local` (40), with their levels in the
/// shipped matrix (a test checks them). Only these are lifted when an option is unknown.
const LOW_GIT_IDS: &[(&str, u8)] = &[
    ("git.read", 0),
    ("git.fetch", 3),
    ("git.branch.create", 20),
    ("git.switch.ref", 20),
    ("worktree.create", 20),
    ("fs.write", 25),
    ("git.stash", 25),
    ("git.init", 25),
    ("fs.delete", 30),
    ("git.commit", 30),
    ("git.branch.delete.local", 35),
    ("git.tag.local", 35),
    ("worktree.remove.clean", 35),
];

/// Long options known not to change what a git run does beyond what [`classify_git`] reads
/// (display, selection, and the forms it classifies). Matched on the name before any `=`.
const KNOWN_LONG: &[&str] = &[
    "abbrev",
    "absolute-git-dir",
    "all",
    "allow-empty",
    "author",
    "bare",
    "batch",
    "batch-check",
    "branches",
    "cached",
    "contains",
    "count",
    "create",
    "date",
    "decorate",
    "depth",
    "detach",
    "diff-filter",
    "end-of-options",
    "exact",
    "exclude",
    "exclude-standard",
    "file",
    "first-parent",
    "format",
    "full-tree",
    "get",
    "get-all",
    "get-regexp",
    "git-common-dir",
    "git-dir",
    "git-path",
    "graph",
    "heads",
    "ignore-missing",
    "ignore-submodules",
    "ignore-unmatch",
    "ignored",
    "init",
    "initial-branch",
    "is-ancestor",
    "is-inside-work-tree",
    "left-right",
    "list",
    "local",
    "lock",
    "max-count",
    "merged",
    "merges",
    "missing",
    "name-only",
    "name-status",
    "no-abbrev",
    "no-checkout",
    "no-color",
    "no-commit-id",
    "no-edit",
    "no-ext-diff",
    "no-merged",
    "no-merges",
    "no-progress",
    "no-relative",
    "no-renames",
    "no-tags",
    "no-textconv",
    "no-track",
    "no-verify",
    "not",
    "null",
    "numstat",
    "oneline",
    "orphan",
    "others",
    "path-format",
    "pathspec-file-nul",
    "pathspec-from-file",
    "points-at",
    "porcelain",
    "pretty",
    "progress",
    "quiet",
    "raw",
    "reason",
    "refs",
    "recurse-submodules",
    "remotes",
    "reverse",
    "root",
    "short",
    "shortstat",
    "show-current",
    "show-origin",
    "show-scope",
    "show-toplevel",
    "since",
    "sort",
    "stat",
    "stdin",
    "symref",
    "tags",
    "topo-order",
    "track",
    "unified",
    "unmerged",
    "until",
    "untracked-files",
    "verify",
    "verbose",
];

/// Short options known in the same way (each letter of a cluster must be one).
/// `-d`, `-D`, `-f`, `-B`, `-C`, `-c` are here because [`classify_git`] reads them where they
/// matter. `-u` and `-c` aren't known on [`PROGRAM_OPTION_SUBS`].
const KNOWN_SHORT: &str = "zqpnsvamuAbltxeirSUFdfDBCcw";

/// An option [`git_action`] knows after the subcommand `sub`: `--`, a known long name, a
/// cluster of known letters, or a count (`-1`, `-U3`). `--template=` with no folder copies no
/// hooks, so it is known too.
fn known_option(arg: &str, sub: &str) -> bool {
    if !arg.starts_with('-') || arg == "-" || arg == "--" || arg == "--template=" {
        return true;
    }
    if let Some(long) = arg.strip_prefix("--") {
        let name = long.split('=').next().unwrap_or(long);
        return KNOWN_LONG.contains(&name);
    }
    let short = &arg[1..];
    let program_option = PROGRAM_OPTION_SUBS.contains(&sub);
    short.chars().all(|c| c.is_ascii_digit())
        || (short.starts_with('U') && short[1..].chars().all(|c| c.is_ascii_digit()))
        || short
            .chars()
            .all(|c| KNOWN_SHORT.contains(c) && !(program_option && matches!(c, 'u' | 'c')))
}

/// [`git_action`] before unknown options lift it.
fn classify_git(args: &[String]) -> &'static str {
    let Some(at) = git_subcommand_at(args) else {
        // No subcommand: only `git --version` and the like read; anything else is unknown.
        return if args.iter().all(|a| GIT_INFO_OPTIONS.contains(&a.as_str())) {
            "git.read"
        } else {
            "shell.run.local"
        };
    };
    let sub = args[at].as_str();
    let after = &args[at + 1..];
    let opts = Opts(after);
    // The words after the subcommand, without options.
    let rest: Vec<&str> = after
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let first = rest.first().copied();
    match sub {
        "status" | "diff" | "log" | "show" | "rev-parse" | "cat-file" | "ls-files" | "ls-tree"
        | "for-each-ref" | "merge-base" | "rev-list" | "show-ref" | "describe" | "blame"
        | "grep" | "name-rev" | "count-objects" | "check-ignore" | "check-attr" | "var"
        | "version" | "diff-tree" | "diff-index" | "diff-files" | "shortlog" | "verify-commit"
        | "check-ref-format" | "cherry" | "range-diff" | "help" | "fsck" => "git.read",
        "hash-object" if opts.short('w') => "fs.write",
        "hash-object" => "git.read",
        // A forced update can move a local ref anywhere: `--force`, or a `+src:dst` refspec
        // whose destination isn't a remote-tracking ref.
        "fetch"
            if opts.long("--force")
                || opts.short('f')
                || rest.iter().any(|r| {
                    r.strip_prefix('+').is_some_and(|spec| {
                        spec.split_once(':')
                            .is_some_and(|(_, dst)| !dst.starts_with("refs/remotes/"))
                    })
                }) =>
        {
            "git.reset.hard"
        }
        "fetch" | "ls-remote" | "clone" => "git.fetch",
        "push"
            if opts.long("--delete")
                || opts.short('d')
                || opts.long("--mirror")
                || opts.long("--prune")
                || rest.iter().any(|r| r.starts_with(':')) =>
        {
            "git.branch.delete.remote"
        }
        "push"
            if opts.long("--force")
                || opts.short('f')
                || rest.iter().any(|r| r.starts_with('+')) =>
        {
            "git.push.force.own"
        }
        "push" => "git.push",
        "pull" => "git.pull",
        "commit" if opts.long("--amend") => "git.commit.amend",
        "commit" | "commit-tree" | "revert" => "git.commit",
        "merge" => "git.merge.local",
        "rebase" => "git.rebase",
        "cherry-pick" => "git.cherry_pick",
        "checkout" if opts.short('B') => "git.reset.hard",
        // `-b` with `-f` also discards local changes, so it falls through to the arm below.
        "checkout"
            if (opts.short('b') || opts.exact("--orphan"))
                && !(opts.long("--force")
                    || opts.short('f')
                    || opts.long("--merge")
                    || opts.short('m')) =>
        {
            "git.branch.create"
        }
        // `-m`/`--merge` merges local edits into the files it checks out, conflict markers
        // and all.
        "checkout"
            if opts.has("--")
                || opts.long("--force")
                || opts.short('f')
                || opts.long("--merge")
                || opts.short('m')
                || opts.long("--patch")
                || opts.short('p')
                || opts.long("--ours")
                || opts.long("--theirs")
                || opts.long("--pathspec-from-file") =>
        {
            "git.restore.file"
        }
        // `checkout <tree-ish> <path>…` overwrites files from another commit.
        "checkout" if rest.len() >= 2 => "git.restore.file",
        // Moving HEAD to a commit, or to the previous branch with no path after it.
        "checkout" if opts.exact("--detach") || (opts.has("-") && rest.is_empty()) => {
            "git.switch.ref"
        }
        // One word may be a ref or a path, and nothing on disk tells them apart: a tracked
        // file deleted from the folder is restored. So the riskier reading.
        "checkout" if rest.len() == 1 => "git.restore.file",
        "checkout" => "git.switch.ref",
        // `-C`/`--force-create`, before `--force`. An exact `--force` is git's own option (an
        // exact name wins over an abbreviation); `--force-…` is only `--force-create`, and a
        // shorter prefix (`--f` … `--forc`) is ambiguous, so the riskier reading.
        "switch"
            if opts.short('C')
                || after.iter().any(|a| {
                    a.starts_with("--force-")
                        || (a.len() > 2 && a.len() < 7 && "--force".starts_with(a.as_str()))
                }) =>
        {
            "git.reset.hard"
        }
        // `--orphan` empties the work tree of every tracked file; `-m` merges local edits in.
        "switch"
            if opts.long("--discard-changes")
                || opts.long("--force")
                || opts.short('f')
                || opts.long("--merge")
                || opts.short('m')
                || opts.long("--orphan") =>
        {
            "git.restore.file"
        }
        "switch" if opts.short('c') || opts.long("--create") => "git.branch.create",
        "switch" => "git.switch.ref",
        "restore" | "checkout-index" => "git.restore.file",
        "reset" if opts.long("--hard") || opts.long("--merge") || opts.long("--keep") => {
            "git.reset.hard"
        }
        "reset" => "git.restore.file",
        "branch"
            if opts.short('D')
                || ((opts.short('d') || opts.long("--delete"))
                    && (opts.short('f') || opts.long("--force"))) =>
        {
            "git.branch.delete.local.unmerged"
        }
        "branch" if opts.short('d') || opts.long("--delete") => "git.branch.delete.local",
        "branch"
            if opts.short('f') || opts.long("--force") || opts.short('M') || opts.short('C') =>
        {
            "git.reset.hard"
        }
        "branch"
            if rest.is_empty()
                || opts.exact("--list")
                || opts.exact("--contains")
                || opts.exact("--show-current") =>
        {
            "git.read"
        }
        "branch" => "git.branch.create",
        // Only Tamma's own refs (`refs/tamma/…`) are created or deleted at a low level: any
        // other ref may be an existing branch or `HEAD`, which this moves anywhere or deletes
        // with no merge check. `--stdin` and other forms can move or delete any ref.
        "update-ref" => {
            let own = update_ref_target(after).is_some_and(|r| r.starts_with("refs/tamma/"));
            match (opts.short('d'), own) {
                (true, true) => "git.branch.delete.local",
                (true, false) => "git.branch.delete.local.unmerged",
                (false, true) if rest.len() >= 2 => "git.branch.create",
                _ => "git.reset.hard",
            }
        }
        // Deleting a symbolic ref (`HEAD`) can lose where work was.
        "symbolic-ref" if opts.short('d') || opts.long("--delete") => {
            "git.branch.delete.local.unmerged"
        }
        "symbolic-ref" if rest.len() >= 2 => "git.branch.create",
        "symbolic-ref" => "git.read",
        "tag" if rest.is_empty() || opts.short('l') || opts.exact("--list") => "git.read",
        "tag" => "git.tag.local",
        "stash" if matches!(first, Some("list" | "show")) => "git.read",
        "stash" => "git.stash",
        "worktree" => match first {
            Some("add") => "worktree.create",
            Some("remove") if opts.long("--force") || opts.short('f') => "worktree.remove.dirty",
            Some("remove" | "prune") => "worktree.remove.clean",
            Some("list") | None => "git.read",
            Some(_) => "shell.run.local",
        },
        "init" => "git.init",
        "config" => config_action(&opts, &rest),
        "remote" if rest.is_empty() || matches!(first, Some("get-url" | "show")) => "git.read",
        "remote" if matches!(first, Some("update" | "prune")) => "git.fetch",
        "remote" => "git.config.local",
        "clean" => "fs.delete.untracked",
        "rm" if opts.exact("--cached") => "fs.write",
        "rm" => "fs.delete",
        "submodule" if matches!(first, Some("update" | "sync" | "add")) => "git.fetch",
        "submodule" if matches!(first, Some("status" | "summary") | None) => "git.read",
        "lfs" if matches!(first, Some("push")) => "git.push",
        "lfs" if matches!(first, Some("fetch" | "pull" | "clone")) => "git.fetch",
        "lfs" if matches!(first, Some("ls-files" | "status" | "env" | "version")) => "git.read",
        "reflog" if matches!(first, Some("expire" | "delete")) => "fs.delete.repo_data",
        "reflog" if matches!(first, Some("show" | "exists") | None) => "git.read",
        "gc" if opts.long("--prune") => "fs.delete.repo_data",
        "prune" | "filter-branch" | "filter-repo" | "replace" => "fs.delete.repo_data",
        "add" | "mv" | "apply" | "am" | "read-tree" | "update-index" | "write-tree" | "mktree"
        | "notes" | "sparse-checkout" | "gc" | "repack" | "pack-refs" | "maintenance" => "fs.write",
        _ => "shell.run.local",
    }
}

/// The ref `git update-ref` names: its first word, skipping the `-m <reason>` value.
fn update_ref_target(after: &[String]) -> Option<&str> {
    let mut words = after.iter().map(String::as_str);
    while let Some(w) = words.next() {
        if w == "-m" {
            words.next();
        } else if !w.starts_with('-') {
            return Some(w);
        }
    }
    None
}

/// `git config`: a read, or a write to the repository's or the user's config.
fn config_action(opts: &Opts<'_>, rest: &[&str]) -> &'static str {
    const READS: &[&str] = &[
        "--get",
        "--get-all",
        "--get-regexp",
        "--get-urlmatch",
        "--get-color",
        "--get-colorbool",
        "--list",
        "--show-origin",
        "--show-scope",
    ];
    const WRITES: &[&str] = &[
        "--unset",
        "--unset-all",
        "--replace-all",
        "--add",
        "--rename-section",
        "--remove-section",
        "--edit",
    ];
    // `git config get|list|set|unset|…` (git 2.46 and later).
    let verb = rest.first().copied();
    let reads = READS.iter().any(|r| opts.exact(r))
        || opts.short('l')
        || matches!(verb, Some("get" | "list"));
    let writes = WRITES.iter().any(|w| opts.long(w))
        || opts.short('e')
        || matches!(
            verb,
            Some("set" | "unset" | "rename-section" | "remove-section" | "edit")
        )
        || (!reads && rest.len() >= 2);
    if !writes && (reads || rest.len() <= 1) {
        "git.read"
    } else if opts.long("--global") || opts.long("--system") {
        "git.config.global"
    } else {
        "git.config.local"
    }
}

/// The options after a git subcommand, matched by prefix and in clusters.
struct Opts<'a>(&'a [String]);

impl Opts<'_> {
    /// The exact argument (`--`).
    fn has(&self, arg: &str) -> bool {
        self.0.iter().any(|a| a == arg)
    }

    /// A long option that raises the risk: alone, with its value, in a longer form
    /// (`--force`, `--force=…`, `--force-with-lease=main`), or abbreviated as git allows, down
    /// to one letter (`--m` for `--mirror`, `--h` for `--hard`). An abbreviation git would find
    /// ambiguous counts too, and so does one past a `--` (which may be an option's value): the
    /// risky reading wins.
    fn long(&self, name: &str) -> bool {
        self.0.iter().any(|a| {
            let given = a.split('=').next().unwrap_or(a);
            a.starts_with(name)
                || (given.len() > 2 && given.starts_with("--") && name.starts_with(given))
        })
    }

    /// A long option that lowers the risk, only as written in full (`--cached`, `--list=…`):
    /// an abbreviation might be another option, so it never lowers an id.
    fn exact(&self, name: &str) -> bool {
        self.0
            .iter()
            .any(|a| a == name || a.strip_prefix(name).is_some_and(|v| v.starts_with('=')))
    }

    /// A short option, alone or in a cluster (`-f`, `-fu`), past a `--` too.
    fn short(&self, flag: char) -> bool {
        self.0.iter().any(|a| {
            a.len() > 1
                && a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].chars().all(|c| c.is_ascii_alphabetic())
                && a[1..].contains(flag)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act_own::{collect, flush, test_lock};

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    fn id(a: &[&str]) -> &'static str {
        started("git", &args(a), None, None).action_id
    }

    /// `core.hooksPath` at Tamma's own empty hooks folder, an absolute path on this platform.
    fn own_hooks(tail: &str) -> String {
        let root = if cfg!(windows) { "C:\\state" } else { "/state" };
        format!("core.hooksPath={root}{}{tail}", std::path::MAIN_SEPARATOR)
    }

    #[test]
    fn git_subcommands_map_to_their_action_ids() {
        assert_eq!(
            id(&["-c", "core.quotePath=off", "status", "-z"]),
            "git.read"
        );
        // A pager is a program: a setting that names one lifts the id, except the runner's own.
        assert_eq!(id(&["-c", "core.pager=less", "status"]), "shell.run.local");
        assert_eq!(id(&["-c", "core.pager=cat", "status", "-z"]), "git.read");
        assert_eq!(id(&["--no-pager", "commit", "-m", "x"]), "git.commit");
        assert_eq!(id(&["commit", "--amend"]), "git.commit.amend");
        assert_eq!(id(&["worktree", "add", "-b", "b", "/p"]), "worktree.create");
        assert_eq!(
            id(&["worktree", "remove", "--force", "/p"]),
            "worktree.remove.dirty"
        );
        assert_eq!(id(&["worktree", "prune"]), "worktree.remove.clean");
        assert_eq!(id(&["worktree", "list", "--porcelain"]), "git.read");
        assert_eq!(id(&["push", "origin", "b"]), "git.push");
        assert_eq!(
            id(&["push", "--delete", "origin", "b"]),
            "git.branch.delete.remote"
        );
        assert_eq!(id(&["fetch", "origin"]), "git.fetch");
        assert_eq!(id(&["config", "--get", "user.name"]), "git.read");
        assert_eq!(id(&["config", "user.name"]), "git.read");
        assert_eq!(id(&["config", "user.name", "x"]), "git.config.local");
        assert_eq!(
            id(&["config", "--global", "user.name", "x"]),
            "git.config.global"
        );
        assert_eq!(id(&["branch"]), "git.read");
        assert_eq!(id(&["branch", "new"]), "git.branch.create");
        // `--show-current` reads, whatever follows it.
        assert_eq!(id(&["branch", "--show-current", "x"]), "git.read");
        assert_eq!(
            id(&["branch", "-D", "old"]),
            "git.branch.delete.local.unmerged"
        );
        assert_eq!(
            id(&["update-ref", "refs/tamma/x", "abc"]),
            "git.branch.create"
        );
        assert_eq!(
            id(&["update-ref", "-d", "refs/tamma/x"]),
            "git.branch.delete.local"
        );
        assert_eq!(id(&["reset", "--hard", "HEAD"]), "git.reset.hard");
        assert_eq!(id(&["checkout", "--", "a"]), "git.restore.file");
        assert_eq!(id(&["checkout", "-b", "main"]), "git.branch.create");
        assert_eq!(id(&["stash", "list"]), "git.read");
        assert_eq!(id(&["stash", "push"]), "git.stash");
        assert_eq!(id(&["tag", "v1"]), "git.tag.local");
        assert_eq!(id(&["hash-object", "-w", "f"]), "fs.write");
        assert_eq!(id(&["frobnicate"]), "shell.run.local");
        assert_eq!(id(&["--version"]), "git.read");
    }

    #[test]
    fn every_force_push_form_is_a_force_push() {
        for form in [
            &["push", "--force", "origin", "b"][..],
            &["push", "-f", "origin", "b"],
            &["push", "--force-with-lease", "origin", "b"],
            &["push", "--force-with-lease=main", "origin", "main"],
            &["push", "--force-if-includes", "--force-with-lease"],
            &["push", "-fu", "origin", "b"],
            &["push", "-uf", "origin", "b"],
            &["push", "origin", "+main"],
            &["push", "origin", "+HEAD:refs/heads/b"],
        ] {
            assert_eq!(id(form), "git.push.force.own", "{form:?}");
        }
    }

    #[test]
    fn every_push_that_can_delete_a_remote_ref_is_a_remote_delete() {
        for form in [
            &["push", "origin", ":main"][..],
            &["push", "origin", ":refs/tags/v1"],
            &["push", "-d", "origin", "b"],
            &["push", "--delete", "origin", "b"],
            &["push", "--mirror", "origin"],
            &["push", "--prune", "origin", "refs/heads/*"],
        ] {
            assert_eq!(id(form), "git.branch.delete.remote", "{form:?}");
        }
    }

    #[test]
    fn config_writes_are_config_writes() {
        for form in [
            &["config", "--unset", "user.name"][..],
            &["config", "--unset-all", "remote.origin.fetch"],
            &["config", "--replace-all", "k", "v"],
            &["config", "--add", "k", "v"],
            &["config", "--remove-section", "s"],
            &["config", "--edit"],
            &["config", "-e"],
            &["config", "set", "user.name", "x"],
            &["config", "unset", "user.name"],
        ] {
            assert_eq!(id(form), "git.config.local", "{form:?}");
        }
        assert_eq!(
            id(&["config", "--global", "--unset", "k"]),
            "git.config.global"
        );
        assert_eq!(id(&["config", "--list"]), "git.read");
        assert_eq!(id(&["config", "get", "user.name"]), "git.read");
    }

    #[test]
    fn checkouts_and_switches_that_discard_changes_are_restores() {
        for form in [
            &["checkout", "."][..],
            &["checkout", "--", "src/a.rs"],
            &["checkout", "-f", "main"],
            &["checkout", "--force", "main"],
            &["checkout", "-p"],
            &["checkout", "--theirs", "a"],
            &["switch", "--discard-changes", "main"],
            &["switch", "-f", "main"],
        ] {
            assert_eq!(id(form), "git.restore.file", "{form:?}");
        }
        assert_eq!(id(&["checkout", "-B", "b"]), "git.reset.hard");
        assert_eq!(id(&["switch", "-C", "b"]), "git.reset.hard");
        assert_eq!(id(&["switch", "-c", "b"]), "git.branch.create");
        assert_eq!(id(&["checkout", "-b", "b"]), "git.branch.create");
    }

    #[test]
    fn history_deletes_are_repository_deletes() {
        for form in [
            &["reflog", "expire", "--expire=now", "--all"][..],
            &["reflog", "delete", "HEAD@{1}"],
            &["gc", "--prune=now"],
            &["gc", "--prune"],
            &["prune"],
            &["filter-branch", "--tree-filter", "x"],
            &["filter-repo", "--path", "x"],
        ] {
            assert_eq!(id(form), "fs.delete.repo_data", "{form:?}");
        }
        assert_eq!(id(&["gc"]), "fs.write");
        assert_eq!(id(&["reflog"]), "git.read");
    }

    #[test]
    fn git_rm_is_a_delete() {
        assert_eq!(id(&["rm", "-rf", "."]), "fs.delete");
        assert_eq!(id(&["rm", "-r", "dir"]), "fs.delete");
        assert_eq!(id(&["rm", "a.txt"]), "fs.delete");
        assert_eq!(id(&["rm", "--cached", "a.txt"]), "fs.write");
    }

    #[test]
    fn network_subcommands_are_fetches_or_pushes() {
        assert_eq!(id(&["remote", "update"]), "git.fetch");
        assert_eq!(id(&["submodule", "update", "--init"]), "git.fetch");
        assert_eq!(id(&["lfs", "push", "origin"]), "git.push");
        assert_eq!(id(&["lfs", "pull"]), "git.fetch");
        assert_eq!(id(&["remote", "add", "o", "u"]), "git.config.local");
    }

    #[test]
    fn global_options_are_skipped_and_an_unknown_form_maps_up() {
        assert_eq!(id(&["--config-env", "a=B", "push", "o", "b"]), "git.push");
        assert_eq!(
            id(&["--config-env=hook.a=b.enabled=TAMMA_GIT_OFF_0", "status"]),
            "git.read"
        );
        assert_eq!(
            id(&["--config-env=a=B", "push", "-f"]),
            "git.push.force.own"
        );
        assert_eq!(
            id(&["-C", "/repo", "-c", "k=v", "reset", "--hard"]),
            "git.reset.hard"
        );
        assert_eq!(
            id(&["--git-dir", "/g", "--work-tree", "/w", "status"]),
            "git.read"
        );
        // Options with no subcommand after them, or a word Tamma doesn't know: never a read.
        assert_eq!(id(&["--bogus"]), "shell.run.local");
        assert_eq!(id(&["-C", "/repo"]), "shell.run.local");
        assert_eq!(id(&["my-alias"]), "shell.run.local");
        assert_eq!(id(&["update-ref", "--stdin"]), "git.reset.hard");
        assert_eq!(
            id(&["update-ref", "refs/heads/main", "abc"]),
            "git.reset.hard"
        );
        let alias = started("git", &args(&["my-alias", "x"]), None, None);
        assert_eq!(alias.body["subcommand"], serde_json::Value::Null);
    }

    #[test]
    fn deleting_a_symbolic_ref_is_an_unmerged_delete() {
        assert_eq!(
            id(&["symbolic-ref", "-d", "HEAD"]),
            "git.branch.delete.local.unmerged"
        );
        assert_eq!(
            id(&["symbolic-ref", "--delete", "HEAD"]),
            "git.branch.delete.local.unmerged"
        );
        assert_eq!(id(&["symbolic-ref", "HEAD"]), "git.read");
    }

    #[test]
    fn a_forced_branch_delete_is_an_unmerged_delete() {
        for form in [
            &["branch", "-df", "x"][..],
            &["branch", "-fd", "x"],
            &["branch", "-d", "-f", "x"],
            &["branch", "-d", "--force", "x"],
            &["branch", "--delete", "--force", "x"],
            &["branch", "-D", "x"],
        ] {
            assert_eq!(id(form), "git.branch.delete.local.unmerged", "{form:?}");
        }
        assert_eq!(id(&["branch", "-d", "x"]), "git.branch.delete.local");
    }

    #[test]
    fn abbreviated_long_options_count_as_the_option() {
        assert_eq!(
            id(&["push", "--del", "origin", "b"]),
            "git.branch.delete.remote"
        );
        assert_eq!(id(&["push", "--mir", "origin"]), "git.branch.delete.remote");
        assert_eq!(id(&["push", "--forc", "origin", "b"]), "git.push.force.own");
        assert_eq!(id(&["reset", "--ha", "HEAD"]), "git.reset.hard");
        assert_eq!(id(&["commit", "--am"]), "git.commit.amend");
        assert_eq!(id(&["switch", "--discard"]), "git.restore.file");
    }

    #[test]
    fn checking_out_paths_from_a_commit_is_a_restore() {
        assert_eq!(id(&["checkout", "HEAD~1", "src/a.rs"]), "git.restore.file");
        assert_eq!(
            id(&["checkout", "main", "--", "src/a.rs"]),
            "git.restore.file"
        );
        // One word may be a branch or a path: the riskier reading.
        assert_eq!(id(&["checkout", "main"]), "git.restore.file");
        assert_eq!(id(&["checkout", "-b", "x"]), "git.branch.create");
    }

    #[test]
    fn an_unknown_option_never_leaves_an_id_below_shell_run_local() {
        assert_eq!(id(&["status", "--frobnicate"]), "shell.run.local");
        assert_eq!(id(&["diff", "--output=/tmp/x"]), "shell.run.local");
        assert_eq!(
            id(&["branch", "--set-upstream-to=o/b", "b"]),
            "shell.run.local"
        );
        assert_eq!(id(&["commit", "--fixup=abc"]), "shell.run.local");
        assert_eq!(id(&["add", "-N", "a"]), "shell.run.local");
        // An unknown option on an id already at or above 40 keeps that id.
        assert_eq!(id(&["push", "--frobnicate", "o", "b"]), "git.push");
        // A `--` may be an option's value, so what follows it is still read as options: the
        // risky reading wins (a path that looks like an unknown option lifts the id).
        assert_eq!(id(&["diff", "--", "--weird-file"]), "shell.run.local");
        assert_eq!(id(&["commit", "-m", "--", "--amend"]), "git.commit.amend");
        assert_eq!(
            id(&["push", "-o", "--", "--force", "o", "b"]),
            "git.push.force.own"
        );
    }

    /// Options that make git run a program, take a setting or copy hooks never leave a low id.
    #[test]
    fn options_that_run_a_program_lift_a_low_id() {
        for form in [
            &["clone", "-u", "/tmp/x", "/src", "/dst"][..],
            &["clone", "--upload-pack=/tmp/x", "/src", "/dst"],
            &["clone", "-c", "core.sshCommand=/tmp/x", "/src", "/dst"],
            &["fetch", "--upload-pack=/tmp/x", "origin"],
            &["ls-remote", "-u", "/tmp/x", "origin"],
            &["init", "--template=/tmp/hooks"],
            &["submodule", "foreach", "true"],
            // Global settings before the subcommand.
            &["-c", "core.fsmonitor=/tmp/x", "status"],
            &["-c", "core.pager=/tmp/x", "log"],
            &["-c", "alias.st=!/tmp/x", "st"],
            &["-c", "protocol.ext.allow=always", "fetch", "origin"],
            &["--config-env=core.sshCommand=X", "fetch", "origin"],
            &["--exec-path=/tmp", "status"],
            &["-p", "log"],
        ] {
            assert_eq!(id(form), "shell.run.local", "{form:?}");
        }
        // Settings that turn something off, or never name a program, keep the id.
        assert_eq!(id(&["-c", "core.fsmonitor=false", "status"]), "git.read");
        let null = format!("core.hooksPath={NULL_DEVICE}");
        assert_eq!(id(&["-c", &null, "-C", "/p", "status"]), "git.read");
        assert_eq!(
            id(&["-c", "core.quotePath=false", "--no-pager", "diff"]),
            "git.read"
        );
        assert_eq!(
            id(&["-c", "init.templateDir=", "init", "--quiet", "--template="]),
            "git.init"
        );
        // Elsewhere `-u` and `-c` are ordinary flags.
        assert_eq!(id(&["status", "-u"]), "git.read");
    }

    /// The forms Tamma's own runner and checkout reads use stay at their ids.
    #[test]
    fn tammas_own_git_forms_keep_their_ids() {
        let null = format!("core.hooksPath={NULL_DEVICE}");
        let hooks = own_hooks(".no-hooks");
        let restack = own_hooks(&format!(".no-hooks{}none", std::path::MAIN_SEPARATOR));
        for (form, want) in [
            // Back to a checkpoint's commit (`worktrees.rs`).
            (
                &["checkout", "--quiet", "--detach", "1a2b3c4d"][..],
                "git.switch.ref",
            ),
            // A restack's worktree, with its hooks folder below a file (`tamma-connectors`).
            (
                &[
                    "-c",
                    &restack,
                    "worktree",
                    "add",
                    "--detach",
                    "--end-of-options",
                    "/s/r",
                    "HEAD",
                ],
                "worktree.create",
            ),
            (
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
                    "--no-renames",
                ][..],
                "git.read",
            ),
            (
                &["for-each-ref", "--format=%(refname)", "refs/heads"],
                "git.read",
            ),
            (
                &[
                    "diff",
                    "--name-only",
                    "-z",
                    "--no-ext-diff",
                    "--no-textconv",
                    "HEAD",
                ],
                "git.read",
            ),
            (
                &["log", "--format=%H", "-z", "--max-count=50", "--stdin"],
                "git.read",
            ),
            (&["rev-parse", "--verify", "-q", "HEAD"], "git.read"),
            (
                &[
                    "rev-parse",
                    "--show-toplevel",
                    "--path-format=absolute",
                    "--git-common-dir",
                ],
                "git.read",
            ),
            (&["cat-file", "--batch-check"], "git.read"),
            (
                &["ls-files", "--others", "--exclude-standard", "-z"],
                "git.read",
            ),
            (&["merge-base", "--is-ancestor", "a", "b"], "git.read"),
            (
                &[
                    "commit",
                    "-q",
                    "--no-verify",
                    "--allow-empty",
                    "-m",
                    "checkpoint",
                ],
                "git.commit",
            ),
            (&["add", "-A", "--", "."], "fs.write"),
            (
                &["worktree", "add", "--detach", "/p", "HEAD"],
                "worktree.create",
            ),
            (&["fetch", "--no-tags", "-q", "origin"], "git.fetch"),
            (
                &[
                    "--no-pager",
                    "-c",
                    "core.quotePath=false",
                    "-c",
                    "core.fsmonitor=false",
                    "diff",
                    "--cached",
                    "--name-only",
                    "-z",
                ],
                "git.read",
            ),
            (
                &[
                    "-c",
                    &null,
                    "-c",
                    "init.templateDir=",
                    "init",
                    "--quiet",
                    "--template=",
                ],
                "git.init",
            ),
        ] {
            assert_eq!(id(form), want, "{form:?}");
        }
        // A checkpoint restore with the runner's whole prefix (`runner.rs`) in front.
        let runner = [
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-c",
            "core.quotepath=off",
            "-c",
            "color.ui=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "advice.detachedHead=false",
            "-c",
            "diff.external=",
            "-c",
            "core.pager=cat",
            "-c",
            &null,
            "checkout",
            "--quiet",
            "--detach",
            "1a2b3c4d",
        ];
        assert_eq!(id(&runner), "git.switch.ref");
        // The runner's and the repo guard's settings in front of any of them change nothing.
        let guard = [
            "--no-pager",
            "-c",
            "core.quotepath=off",
            "-c",
            "color.ui=false",
            "-c",
            "advice.detachedHead=false",
            "-c",
            "diff.external=",
            "-c",
            "core.pager=cat",
            "-c",
            &hooks,
            "-c",
            "log.showSignature=false",
            "--git-dir=/p/.git",
            "--work-tree=/p",
            "--no-replace-objects",
            "-c",
            "core.useReplaceRefs=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "core.alternateRefsCommand=",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ];
        for (form, want) in [
            (&["status", "--porcelain=v2"][..], "git.read"),
            (&["commit", "-q", "-m", "checkpoint"], "git.commit"),
            (&["fetch", "--no-tags", "origin"], "git.fetch"),
        ] {
            let form: Vec<&str> = guard.iter().chain(form).copied().collect();
            assert_eq!(id(&form), want, "{form:?}");
        }
    }

    /// Forms the round-3 review checked against real git, each at its real risk.
    #[test]
    fn git_forms_land_at_their_real_risk() {
        for (form, want) in [
            // Git takes any unique prefix, one letter included.
            (&["push", "--m", "origin"][..], "git.branch.delete.remote"),
            (&["reset", "--h", "HEAD~3"], "git.reset.hard"),
            // An abbreviation never lowers an id: `--c` may not be `--cached` (and, being no
            // option the map knows, it lifts the id to `shell.run.local`).
            (&["rm", "--c", "a"], "shell.run.local"),
            (&["rm", "--cached", "a"], "fs.write"),
            (&["branch", "--l", "x"], "shell.run.local"),
            // `-f` with `-b` discards local changes too.
            (&["checkout", "-f", "-b", "x"], "git.restore.file"),
            (&["checkout", "-fb", "x"], "git.restore.file"),
            // `update-ref` moving or deleting a ref that may be an existing branch or `HEAD`.
            (
                &["update-ref", "-m", "r", "refs/heads/x", "HEAD~3"],
                "git.reset.hard",
            ),
            (&["update-ref", "HEAD", "HEAD~3"], "git.reset.hard"),
            (
                &["update-ref", "-d", "refs/heads/x"],
                "git.branch.delete.local.unmerged",
            ),
            // Tamma's own refs stay low.
            (
                &[
                    "update-ref",
                    "--end-of-options",
                    "refs/tamma/cp/1/before",
                    "abc",
                ],
                "git.branch.create",
            ),
            (
                &["update-ref", "-m", "pin", "refs/tamma/x", "abc"],
                "git.branch.create",
            ),
            (
                &["update-ref", "-d", "refs/tamma/x"],
                "git.branch.delete.local",
            ),
            // `--force-create` is `-C`, not `--force`.
            (&["switch", "--force-create", "x"], "git.reset.hard"),
            (&["switch", "-C", "x"], "git.reset.hard"),
            (&["switch", "--f", "x"], "git.reset.hard"),
            (&["switch", "--force", "x"], "git.restore.file"),
            // A forced fetch can move a local ref anywhere.
            (&["fetch", "origin", "+main:main"], "git.reset.hard"),
            (
                &["fetch", "origin", "+refs/heads/*:refs/heads/*"],
                "git.reset.hard",
            ),
            (
                &["fetch", "--force", "origin", "main:main"],
                "git.reset.hard",
            ),
            (
                &["fetch", "origin", "+refs/heads/*:refs/remotes/origin/*"],
                "git.fetch",
            ),
            (&["fetch", "origin", "+main"], "git.fetch"),
        ] {
            assert_eq!(id(form), want, "{form:?}");
        }
    }

    /// An "off" value is known only for the key it turns off, and only Tamma's own hooks
    /// folder (absolute) or this platform's null device keeps a low id.
    #[test]
    fn config_settings_are_known_per_key() {
        let other_null = if cfg!(windows) { "/dev/null" } else { "NUL" };
        let lifted = [
            "core.hooksPath=/tmp/evil".to_owned(),
            "core.hooksPath=".to_owned(),
            // Relative: resolves inside the checkout, which can ship hooks there.
            "core.hooksPath=.no-hooks".to_owned(),
            "core.hooksPath=sub/.no-hooks/none".to_owned(),
            format!("core.hooksPath={other_null}"),
            own_hooks("evil"),
            "core.pager=false".to_owned(),
            "core.sshCommand=false".to_owned(),
            "core.editor=0".to_owned(),
            "protocol.allow=always".to_owned(),
            "filter.lfs.clean=/tmp/x".to_owned(),
        ];
        for setting in &lifted {
            assert_eq!(
                id(&["-c", setting, "status"]),
                "shell.run.local",
                "{setting}"
            );
        }
        let sep = std::path::MAIN_SEPARATOR;
        let known = [
            own_hooks(".no-hooks"),
            own_hooks(&format!("root{sep}.no-hooks{sep}")),
            own_hooks(&format!(".no-hooks{sep}none")),
            format!("core.hooksPath={NULL_DEVICE}"),
            "core.fsmonitor=false".to_owned(),
            "filter.lfs.clean=".to_owned(),
            "filter.lfs.required=false".to_owned(),
            "protocol.ext.allow=never".to_owned(),
        ];
        for setting in &known {
            assert_eq!(id(&["-c", setting, "status"]), "git.read", "{setting}");
        }
    }

    /// Moving HEAD to an existing branch or commit is `git.switch.ref`; making a branch, forcing
    /// one, or overwriting files is not. A one-word `checkout` may be a ref or a path, so it is a
    /// restore.
    #[test]
    fn ref_switches_have_their_own_id() {
        for (form, want) in [
            (&["switch", "main"][..], "git.switch.ref"),
            (&["switch", "--detach", "1a2b3c4"], "git.switch.ref"),
            (&["switch", "-"], "git.switch.ref"),
            (&["checkout", "-"], "git.switch.ref"),
            (&["checkout", "--detach", "1a2b3c4"], "git.switch.ref"),
            (&["switch", "-c", "x"], "git.branch.create"),
            (&["switch", "--create", "x"], "git.branch.create"),
            (&["checkout", "-b", "x"], "git.branch.create"),
            (&["checkout", "-B", "x"], "git.reset.hard"),
            (&["switch", "-C", "x"], "git.reset.hard"),
            // One word may be a ref or a path (a tracked file deleted from disk is restored).
            (&["checkout", "main"], "git.restore.file"),
            (&["checkout", "gone.txt"], "git.restore.file"),
            (
                &["checkout", "--end-of-options", "gone.txt"],
                "git.restore.file",
            ),
            (&["checkout", "*.rs"], "git.restore.file"),
            // `-` with a path restores that path from the previous branch.
            (&["checkout", "-", "a.txt"], "git.restore.file"),
            // A merge of local edits into the files, short or long.
            (&["switch", "-m", "main"], "git.restore.file"),
            (&["switch", "--merge", "main"], "git.restore.file"),
            (
                &["checkout", "-m", "--detach", "1a2b3c4"],
                "git.restore.file",
            ),
            (&["checkout", "--merge", "main"], "git.restore.file"),
            (&["checkout", "-m", "-b", "x", "main"], "git.restore.file"),
            (
                &["checkout", "--merge", "--orphan", "x", "main"],
                "git.restore.file",
            ),
            // An orphan switch removes every tracked file from the work tree.
            (&["switch", "--orphan", "x"], "git.restore.file"),
        ] {
            assert_eq!(id(form), want, "{form:?}");
        }
    }

    /// An option that lowers the id counts only written in full: `--get-a` might be another
    /// option than `--get-all`, so `config --get-a k v` stays a config write, where `long`'s
    /// abbreviation matching would have made it a read (and then lifted it).
    #[test]
    fn a_lowering_option_counts_only_in_full() {
        let opts = Opts(&[]);
        assert!(!opts.exact("--cached"));
        let given = args(&["--get-a"]);
        let opts = Opts(&given);
        assert!(opts.long("--get-all") && !opts.exact("--get-all"));
        assert_eq!(
            id(&["config", "--get-a", "user.name", "x"]),
            "git.config.local"
        );
        assert_eq!(id(&["config", "--get-all", "user.name", "x"]), "git.read");
    }

    /// [`LOW_GIT_IDS`] is complete: every id `classify_git` can give whose shipped level is
    /// below 40 is in it, so an unknown option can always lift it.
    #[test]
    fn every_low_git_id_is_listed() {
        let matrix = include_str!("../../tamma-decide/src/matrix/action-matrix-v2.toml");
        let source = include_str!("process.rs");
        let start = source.find("fn classify_git(").unwrap();
        let end = source
            .find("/// The options after a git subcommand")
            .unwrap();
        let ids = regex::Regex::new(r#""((git|fs|shell|worktree)\.[a-z_.]+)""#).unwrap();
        let found: std::collections::BTreeSet<&str> = ids
            .captures_iter(&source[start..end])
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        assert!(found.len() > 20, "{found:?}");
        for id in found {
            let at = matrix.find(&format!("id       = \"{id}\"")).unwrap();
            let block = &matrix[at..];
            let block = &block[..block[1..].find("\n[[").map_or(block.len(), |e| e + 1)];
            let line = block.lines().find(|l| l.starts_with("level")).unwrap();
            let level: u8 = line.split('=').nth(1).unwrap().trim().parse().unwrap();
            assert_eq!(
                level < 40,
                LOW_GIT_IDS.iter().any(|(low, _)| *low == id),
                "{id} (level {level}) and LOW_GIT_IDS disagree"
            );
        }
    }

    /// The levels [`LOW_GIT_IDS`] lists are the shipped matrix's.
    #[test]
    fn the_low_ids_levels_match_the_matrix() {
        let matrix = include_str!("../../tamma-decide/src/matrix/action-matrix-v2.toml");
        for (id, level) in LOW_GIT_IDS {
            let at = matrix.find(&format!("id       = \"{id}\"")).unwrap();
            let block = &matrix[at..];
            let block = &block[..block[1..].find("\n[[").map_or(block.len(), |e| e + 1)];
            let line = block.lines().find(|l| l.starts_with("level")).unwrap();
            let shipped: u8 = line.split('=').nth(1).unwrap().trim().parse().unwrap();
            assert_eq!(shipped, *level, "{id}");
            assert!(*level < 40, "{id}");
        }
    }

    #[test]
    fn administrator_runs_are_elevated() {
        let id = |p: &str, a: &[&str]| started(p, &args(a), None, None).action_id;
        assert_eq!(id("sudo", &["ls"]), "shell.run.elevated");
        assert_eq!(id("su", &["-c", "ls"]), "shell.run.elevated");
        assert_eq!(id("SUDO.EXE", &["ls"]), "shell.run.elevated");
        assert_eq!(id("C:\\Tools\\Sudo.Exe", &["ls"]), "shell.run.elevated");
        assert_eq!(id("gsudo.eXe", &["ls"]), "shell.run.elevated");
        assert_eq!(id("RunAs", &["/user:x", "cmd"]), "shell.run.elevated");
        assert_eq!(id("/usr/bin/doas", &["ls"]), "shell.run.elevated");
        assert_eq!(
            id(
                "osascript",
                &["-e", "do shell script \"x\" with administrator privileges"]
            ),
            "shell.run.elevated"
        );
        assert_eq!(id("osascript", &["-e", "beep"]), "shell.run.local");
    }

    /// Every action id `git_action`, `started` and the sandbox wrapper can give, read from this
    /// file's source so a new arm can't go unchecked.
    #[test]
    fn every_derived_action_id_is_in_the_shipped_matrix() {
        let matrix = include_str!("../../tamma-decide/src/matrix/action-matrix-v2.toml");
        let source = include_str!("process.rs");
        let body = &source[..source.find("#[cfg(test)]").unwrap()];
        let ids = regex::Regex::new(r#""((git|fs|shell|worktree)\.[a-z_.]+)""#).unwrap();
        let found: std::collections::BTreeSet<&str> = ids
            .captures_iter(body)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        assert!(found.len() > 25, "{found:?}");
        for id in found.iter().copied().chain(["shell.run.sandboxed"]) {
            assert!(
                matrix.contains(&format!("id       = \"{id}\"")),
                "{id} is not an action id"
            );
        }
    }

    #[test]
    fn the_act_names_the_program_never_its_arguments() {
        let token = format!("{}_{}", "ghp", "a".repeat(36));
        let a = started(
            "/usr/local/bin/gh",
            &args(&["pr", "create", "--body", "secret plan", "--token", &token]),
            Some(Path::new("/srv/team/repo")),
            Some("forge.pr.create"),
        );
        assert_eq!(a.action_id, "forge.pr.create");
        assert_eq!(a.body["program"], "gh");
        assert_eq!(a.body["subcommand"], "pr");
        assert_eq!(a.body["argc"], 6);
        let text = serde_json::Value::Object(a.body.clone()).to_string();
        for leaked in ["secret", &token, "team", "--body"] {
            assert!(!text.contains(leaked), "{text}");
        }
        let script = started("sh", &args(&["-c", "echo hi"]), None, None);
        assert_eq!(script.body["subcommand"], serde_json::Value::Null);
        assert_eq!(started("git.exe", &[], None, None).body["program"], "git");
        let hosted = started(
            "/opt/api.example.com",
            &[],
            Some(Path::new("/mnt/10.0.0.7")),
            None,
        );
        let text = serde_json::Value::Object(hosted.body).to_string();
        assert!(
            !text.contains("example.com") && !text.contains("10.0.0.7"),
            "{text}"
        );
    }

    #[test]
    fn a_subcommand_is_from_a_closed_set_never_free_text() {
        let sub = |p: &str, a: &[&str]| started(p, &args(a), None, None).body["subcommand"].clone();
        let hex = "a3f9".repeat(8);
        for (program, a) in [
            ("ssh", &["prod-db-1", "ls"][..]),
            ("curl", &["localhost"]),
            ("echo", &["hunter"]),
            ("psql", &[hex.as_str()]),
            ("make", &["deploy-prod"]),
            ("npx", &["some-package"]),
            ("cargo", &["my-plugin"]),
        ] {
            assert_eq!(sub(program, a), serde_json::Value::Null, "{program} {a:?}");
        }
        assert_eq!(sub("cargo", &["test", "-q"]), "test");
        assert_eq!(sub("npm", &["--silent", "install"]), "install");
        assert_eq!(sub("gh", &["pr", "view"]), "pr");
    }

    #[test]
    fn a_program_named_like_a_credential_is_redacted() {
        let token = format!("{}_{}", "ghp", "b".repeat(36));
        let key = format!("deploy-{}", "9f".repeat(12));
        for program in [token.as_str(), &format!("/tmp/{token}"), &key] {
            assert_eq!(
                started(program, &[], None, None).body["program"],
                crate::redact::REDACTED,
                "{program}"
            );
        }
        assert_eq!(
            started("deploy-acme.sh", &[], None, None).body["program"],
            "deploy-acme.sh"
        );
    }

    #[test]
    fn a_sandbox_wrapper_records_the_program_it_runs() {
        let _l = test_lock();
        let (_g, seen) = collect();
        let mut c = Cmd::new("act-test-wrapper");
        c.act_as("shell.run.sandboxed")
            .records_as("act-test-inner", &args(&["--flag"]))
            .arg("--profile");
        let _ = c.status();
        flush();
        let seen = seen.lock().unwrap();
        let e = seen
            .iter()
            .find(|e| e.payload["program"] == "act-test-inner")
            .expect("the inner program is recorded");
        assert_eq!(e.payload["actionId"], "shell.run.sandboxed");
        assert_eq!(e.payload["argc"], 1);
        assert!(!seen
            .iter()
            .any(|e| e.payload["program"] == "act-test-wrapper"));
    }

    #[test]
    fn every_run_records_before_the_program_starts() {
        let _l = test_lock();
        let (_g, seen) = collect();
        // Programs that don't exist: each run is still recorded, before it fails to start.
        let _ = Cmd::new("/nonexistent/act-test-status")
            .arg("--version")
            .status();
        let _ = Cmd::new("act-test-output").output();
        let _ = Cmd::new("act-test-spawn").spawn_std(|c| c.spawn());
        flush();
        // Other tests in this crate start programs too while the sink is in.
        let seen: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                e.payload["program"]
                    .as_str()
                    .is_some_and(|p| p.starts_with("act-test-"))
            })
            .map(|e| (e.payload["program"].clone(), e.payload["argc"].clone()))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("act-test-status".into(), 1.into()),
                ("act-test-output".into(), 0.into()),
                ("act-test-spawn".into(), 0.into()),
            ]
        );
    }
}
