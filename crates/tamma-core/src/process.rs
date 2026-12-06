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
}

impl Cmd {
    pub fn new(program: impl AsRef<OsStr>) -> Cmd {
        Cmd {
            inner: Command::new(program),
            action: None,
        }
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

    pub fn get_current_dir(&self) -> Option<&Path> {
        self.inner.get_current_dir()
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

    /// Records the act, then replaces this process with the program (Unix `exec`). Returns only
    /// on failure.
    #[cfg(unix)]
    pub fn exec(&mut self) -> io::Error {
        self.record();
        std::os::unix::process::CommandExt::exec(&mut self.inner)
    }

    fn record(&self) {
        let args: Vec<String> = self
            .inner
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let program = self.inner.get_program().to_string_lossy();
        act_own::record(started(
            &program,
            &args,
            self.inner.get_current_dir(),
            self.action,
        ));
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
        // Only a program whose first word names what it does (`cargo test`, `gh pr`).
        args.first()
            .map(String::as_str)
            .filter(|a| act::SUBCOMMAND_PROGRAMS.contains(&name.as_str()) && is_word(a))
    };
    let action_id = action.unwrap_or_else(|| {
        if is_git {
            git_action(sub.unwrap_or(""), args)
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
    }
}

/// The program's bare name (`/usr/bin/git` → `git`, `git.exe` → `git`).
fn program_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    // No stored event names a network host, even one a program happens to be named after.
    act::clip(&hostless(base), act::MAX_NAME_CHARS)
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

/// A subcommand-shaped word: lower case, short, no paths or values.
fn is_word(arg: &str) -> bool {
    let mut chars = arg.chars();
    arg.len() <= 32
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Git's subcommand: the first word after the global options (`-c k=v`, `-C dir`, `--no-pager`).
fn git_subcommand(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" => {
                it.next();
            }
            s if s.starts_with('-') => {}
            s => return is_word(s).then_some(s),
        }
    }
    None
}

/// The action id a git subcommand performs, from the shipped matrix.
fn git_action(sub: &str, args: &[String]) -> &'static str {
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(&a.as_str()));
    // The words after the subcommand, without options.
    let rest: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .skip_while(|a| *a != sub)
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    match sub {
        // `git --version`, `git --exec-path`.
        "" => "git.read",
        "status" | "diff" | "log" | "show" | "rev-parse" | "cat-file" | "ls-files" | "ls-tree"
        | "for-each-ref" | "merge-base" | "rev-list" | "show-ref" | "describe" | "blame"
        | "grep" | "name-rev" | "count-objects" | "check-ignore" | "check-attr" | "var"
        | "version" | "diff-tree" | "diff-index" | "diff-files" | "shortlog" | "verify-commit"
        | "check-ref-format" | "cherry" | "range-diff" | "help" | "fsck" => "git.read",
        "hash-object" if !has(&["-w"]) => "git.read",
        "fetch" | "ls-remote" | "clone" => "git.fetch",
        "push" if has(&["--delete", "-d"]) => "git.branch.delete.remote",
        "push" if has(&["--force", "-f", "--force-with-lease"]) => "git.push.force.own",
        "push" => "git.push",
        "pull" => "git.pull",
        "commit" if has(&["--amend"]) => "git.commit.amend",
        "commit" | "commit-tree" | "revert" => "git.commit",
        "merge" => "git.merge.local",
        "rebase" => "git.rebase",
        "cherry-pick" => "git.cherry_pick",
        "checkout" if has(&["--"]) => "git.restore.file",
        "checkout" | "switch" => "git.branch.create",
        "restore" | "checkout-index" => "git.restore.file",
        "reset" if has(&["--hard"]) => "git.reset.hard",
        "reset" => "git.restore.file",
        "branch" if has(&["-D"]) => "git.branch.delete.local.unmerged",
        "branch" if has(&["-d", "--delete"]) => "git.branch.delete.local",
        "branch" if rest.is_empty() || has(&["--list", "--show-current", "--contains"]) => {
            "git.read"
        }
        "branch" => "git.branch.create",
        "update-ref" if has(&["-d"]) => "git.branch.delete.local",
        "update-ref" | "symbolic-ref" if rest.len() >= 2 => "git.branch.create",
        "symbolic-ref" => "git.read",
        "tag" if rest.is_empty() || has(&["-l", "--list"]) => "git.read",
        "tag" => "git.tag.local",
        "stash" if rest.first().is_some_and(|w| matches!(*w, "list" | "show")) => "git.read",
        "stash" => "git.stash",
        "worktree" => match rest.first().copied() {
            Some("add") => "worktree.create",
            Some("remove") if has(&["--force", "-f"]) => "worktree.remove.dirty",
            Some("remove" | "prune") => "worktree.remove.clean",
            Some("list") | None => "git.read",
            Some(_) => "worktree.create",
        },
        "init" => "git.init",
        "config" if has(&["--global", "--system"]) && !reads_config(args) => "git.config.global",
        "config" if reads_config(args) || rest.len() <= 1 => "git.read",
        "config" => "git.config.local",
        "remote" if rest.is_empty() || rest.first() == Some(&"get-url") => "git.read",
        "remote" => "git.config.local",
        "clean" => "fs.delete.untracked",
        "add" | "rm" | "mv" | "apply" | "am" | "read-tree" | "update-index" | "write-tree"
        | "mktree" | "hash-object" | "notes" | "sparse-checkout" | "submodule" | "lfs" => {
            "fs.write"
        }
        "gc" | "prune" | "repack" | "pack-refs" | "maintenance" | "reflog" => "fs.write",
        _ => "shell.run.local",
    }
}

fn reads_config(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--get" | "--get-all" | "--get-regexp" | "--list" | "-l" | "--show-origin"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::act_own::{collect, flush, test_lock};

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn git_subcommands_map_to_their_action_ids() {
        let id = |a: &[&str]| started("git", &args(a), None, None).action_id;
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
        assert_eq!(id(&["stash", "list"]), "git.read");
        assert_eq!(id(&["stash", "push"]), "git.stash");
        assert_eq!(id(&["tag", "v1"]), "git.tag.local");
        assert_eq!(id(&["hash-object", "-w", "f"]), "fs.write");
        assert_eq!(id(&["frobnicate"]), "shell.run.local");
        assert_eq!(id(&["--version"]), "git.read");
    }

    #[test]
    fn every_derived_action_id_is_in_the_shipped_matrix() {
        let matrix = include_str!("../../tamma-decide/src/matrix/action-matrix-v2.toml");
        let ids = [
            "git.read",
            "git.fetch",
            "git.branch.delete.remote",
            "git.push.force.own",
            "git.push",
            "git.pull",
            "git.commit.amend",
            "git.commit",
            "git.merge.local",
            "git.rebase",
            "git.cherry_pick",
            "git.restore.file",
            "git.branch.create",
            "git.reset.hard",
            "git.branch.delete.local.unmerged",
            "git.branch.delete.local",
            "git.tag.local",
            "git.stash",
            "worktree.create",
            "worktree.remove.dirty",
            "worktree.remove.clean",
            "git.init",
            "git.config.global",
            "git.config.local",
            "fs.delete.untracked",
            "fs.write",
            "shell.run.local",
        ];
        for id in ids {
            assert!(
                matrix.contains(&format!("id       = \"{id}\"")),
                "{id} is not an action id"
            );
        }
    }

    #[test]
    fn the_act_names_the_program_never_its_arguments() {
        let a = started(
            "/usr/local/bin/gh",
            &args(&[
                "pr",
                "create",
                "--body",
                "secret plan",
                "--token",
                "ghp_abc",
            ]),
            Some(Path::new("/srv/team/repo")),
            Some("forge.pr.create"),
        );
        assert_eq!(a.action_id, "forge.pr.create");
        assert_eq!(a.body["program"], "gh");
        assert_eq!(a.body["subcommand"], "pr");
        assert_eq!(a.body["argc"], 6);
        let text = serde_json::Value::Object(a.body.clone()).to_string();
        for leaked in ["secret", "ghp_abc", "team", "--body"] {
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
