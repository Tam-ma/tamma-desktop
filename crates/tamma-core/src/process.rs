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
    probe: bool,
    runs: Option<(String, Vec<String>)>,
}

impl Cmd {
    pub fn new(program: impl AsRef<OsStr>) -> Cmd {
        Cmd {
            inner: Command::new(program),
            action: None,
            probe: false,
            runs: None,
        }
    }

    /// Marks this run as a probe (a process listing, a port check): its act may be coalesced
    /// whatever its action id's level ([`crate::act_own`]).
    pub fn probe(&mut self) -> &mut Cmd {
        self.probe = true;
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
        act.probe = self.probe;
        act_own::record(act);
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
        probe: false,
    }
}

/// A run as administrator: `sudo` and its kin, or an AppleScript that asks for administrator
/// privileges.
fn elevated(name: &str, args: &[String]) -> bool {
    matches!(name, "sudo" | "doas" | "pkexec" | "runas" | "gsudo")
        || (name == "osascript"
            && args.iter().any(|a| {
                a.to_ascii_lowercase()
                    .contains("with administrator privileges")
            }))
}

/// The program's bare name (`/usr/bin/git` → `git`, `git.exe` → `git`), or `[REDACTED]` when
/// it looks like a credential, and with any network host shown as `[HOST]`.
fn program_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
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

/// The action id a git run performs, from the shipped matrix. Flags are matched by prefix and in
/// clusters (`-fu` is `-f -u`), and a form it doesn't know maps to `shell.run.local`, never to a
/// lower-risk id.
fn git_action(args: &[String]) -> &'static str {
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
        "checkout" if opts.short('b') || opts.long("--orphan") => "git.branch.create",
        "checkout"
            if opts.has("--")
                || opts.long("--force")
                || opts.short('f')
                || opts.long("--patch")
                || opts.short('p')
                || opts.long("--ours")
                || opts.long("--theirs")
                || opts.long("--pathspec-from-file")
                || rest.contains(&".") =>
        {
            "git.restore.file"
        }
        "checkout" => "git.branch.create",
        "switch" if opts.long("--discard-changes") || opts.long("--force") || opts.short('f') => {
            "git.restore.file"
        }
        "switch" if opts.short('C') || opts.long("--force-create") => "git.reset.hard",
        "switch" => "git.branch.create",
        "restore" | "checkout-index" => "git.restore.file",
        "reset" if opts.long("--hard") || opts.long("--merge") || opts.long("--keep") => {
            "git.reset.hard"
        }
        "reset" => "git.restore.file",
        "branch" if opts.short('D') || (opts.long("--delete") && opts.long("--force")) => {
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
                || opts.long("--list")
                || opts.long("--show-current")
                || opts.long("--contains") =>
        {
            "git.read"
        }
        "branch" => "git.branch.create",
        "update-ref" if opts.short('d') => "git.branch.delete.local",
        // Moving a branch Tamma's own refs don't use: may move an existing one.
        "update-ref" if first.is_some_and(|r| r.starts_with("refs/heads/")) => "git.reset.hard",
        "update-ref" | "symbolic-ref" if rest.len() >= 2 => "git.branch.create",
        // `--stdin` and other forms can move or delete any ref.
        "update-ref" => "git.reset.hard",
        "symbolic-ref" => "git.read",
        "tag" if rest.is_empty() || opts.short('l') || opts.long("--list") => "git.read",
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
        "rm" if opts.long("--cached") => "fs.write",
        "rm" => "fs.delete",
        "submodule" if matches!(first, Some("update" | "sync" | "add")) => "git.fetch",
        "submodule" if matches!(first, Some("status" | "summary" | "foreach") | None) => "git.read",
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
    let reads = READS.iter().any(|r| opts.long(r))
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

    /// A long option, alone or with its value or a longer form (`--force`, `--force=…`,
    /// `--force-with-lease=main`).
    fn long(&self, name: &str) -> bool {
        self.0.iter().any(|a| a.starts_with(name))
    }

    /// A short option, alone or in a cluster (`-f`, `-fu`).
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

    #[test]
    fn git_subcommands_map_to_their_action_ids() {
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
        assert_eq!(id(&["checkout", "main"]), "git.branch.create");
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
    fn administrator_runs_are_elevated() {
        let id = |p: &str, a: &[&str]| started(p, &args(a), None, None).action_id;
        assert_eq!(id("sudo", &["ls"]), "shell.run.elevated");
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
