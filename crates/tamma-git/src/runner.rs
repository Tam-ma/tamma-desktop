//! Safe system-Git runner.
//!
//! Every Git invocation is a direct `Cmd::new(git).args(argv)` — never a shell string — with
//! a scrubbed environment, and is recorded as `ACT.PROCESS.STARTED` ([`tamma_core::process`]):
//!
//! * inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, … are removed so a caller's
//!   environment can never redirect a command at another repository or index;
//! * `GIT_LITERAL_PATHSPECS=1` makes every pathspec literal (no glob or `:(magic)`);
//! * `GIT_OPTIONAL_LOCKS=0` keeps read commands such as `status` from rewriting the user's index;
//! * `GIT_TERMINAL_PROMPT=0` and a null editor keep Git from ever blocking on interaction.
//!
//! User-supplied refs go through [`validate_user_ref`] and are then resolved to exactly one full
//! commit OID by [`Git::resolve_commit`], which refuses ambiguous names. Commands that take
//! positional revisions or paths always pass `--end-of-options` / `--` separators.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};

/// Inherited variables that could redirect Git at another repository, index or object store.
const SCRUBBED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_PAGER",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SSH_COMMAND",
    // Programs git would start for a connection (ssh, or a proxy for `git://`).
    "GIT_SSH",
    "GIT_PROXY_COMMAND",
    // Overrides every `protocol.*.allow` setting, `-c` ones included.
    "GIT_ALLOW_PROTOCOL",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    // Another config file (`GIT_CONFIG`), templates (hooks among them) and git's own programs.
    // The person's GIT_CONFIG_GLOBAL / GIT_CONFIG_SYSTEM stay: their identity and credential
    // settings may live there. Commands that must not see them (`init`) set them per command.
    "GIT_CONFIG",
    "GIT_TEMPLATE_DIR",
    "GIT_EXEC_PATH",
];

/// The null device: a folder of hooks or a config file named so is empty.
pub(crate) const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Stderr kept in errors (bounded so a noisy failure cannot bloat logs or responses).
const MAX_STDERR: usize = 4096;

pub const IDENTITY_MISSING_CODE: &str = "PROJECT.GIT_IDENTITY_MISSING";
pub const IDENTITY_FIX: &str = r#"Set your name and email for git first: git config --global user.name "Your Name" and git config --global user.email you@example.com"#;

/// Identity used for daemon-authored snapshot commits (never pushed anywhere).
pub const CHECKPOINT_IDENT_NAME: &str = "Tamma Checkpoint";
pub const CHECKPOINT_IDENT_EMAIL: &str = "checkpoint@tamma.invalid";

/// Set to "" for every command: `--config-env=<key>=TAMMA_GIT_EMPTY` empties a setting (or
/// sets a boolean false) whose name holds `=`, which `-c` (cut at the first `=`) cannot name.
pub(crate) const EMPTY_ENV: &str = "TAMMA_GIT_EMPTY";

/// The system Git binary.
#[derive(Debug, Clone)]
pub struct Git {
    binary: PathBuf,
    version: String,
    /// Options every command from this value starts with (after Tamma's own), for a guarded
    /// repository ([`crate::repo_guard`]).
    defaults: Vec<OsString>,
    /// Environment every command from this value gets (after Tamma's own), for a guarded
    /// repository ([`crate::repo_guard`]).
    default_env: Vec<(OsString, OsString)>,
    /// When every command from this value is stopped ([`GitCmd::timeout`]).
    deadline: Option<Instant>,
    /// The repository every command from this value runs in, as `(GIT_DIR, GIT_COMMON_DIR)`,
    /// set after the inherited Git variables are scrubbed: Git then never looks for the
    /// repository nor reads a `commondir` file ([`Self::pinned_to`]).
    pinned: Option<(PathBuf, PathBuf)>,
}

/// Captured process output.
#[derive(Debug, Clone)]
pub struct GitOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub code: Option<i32>,
}

impl GitOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Stdout as trimmed UTF-8 (lossy).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }
}

/// A builder for one Git invocation.
#[derive(Debug)]
pub struct GitCmd<'a> {
    git: &'a Git,
    cwd: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
    hook_env: Option<HookEnv>,
    stderr_limit: usize,
    action: Option<&'static str>,
}

/// The environment of a command that runs the project's hooks: only [`HOOK_ENV`] (and
/// `SSH_AUTH_SOCK` for a push, which needs the person's SSH agent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEnv {
    Commit,
    Push,
}

/// Inherited variables a hook may see. Everything else (Tamma's tokens, the agent's own
/// variables, anything secret-looking) is dropped.
const HOOK_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TERM",
    "SHELL",
    "TMPDIR",
    // Where the person's own git settings are (identity, signing).
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
];
#[cfg(windows)]
const HOOK_PLATFORM_ENV: &[&str] = &[
    "SystemRoot",
    "ComSpec",
    "PATHEXT",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "APPDATA",
    "LOCALAPPDATA",
];
#[cfg(not(windows))]
const HOOK_PLATFORM_ENV: &[&str] = &[];

impl Git {
    /// The system `git`, resolved once to an absolute path from the `PATH` entries a tool may
    /// come from ([`tamma_core::tool_path::usable_entry`]): never a relative entry, a project's
    /// `node_modules`, a folder others can write to, or Tamma's own worktrees. The path is kept
    /// while that program is still there.
    pub fn system() -> Result<Git> {
        use std::sync::Mutex;
        static RESOLVED: Mutex<Option<PathBuf>> = Mutex::new(None);
        Self::system_with_cache(&RESOLVED)
    }

    fn system_with_cache(resolved: &std::sync::Mutex<Option<PathBuf>>) -> Result<Git> {
        let cached = resolved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|p| p.is_file());
        let binary = match cached {
            Some(p) => p,
            None => {
                let found = find_git()
                    .ok_or_else(|| GitError::GitUnavailable("git was not found on PATH".into()))?;
                *resolved.lock().unwrap_or_else(|e| e.into_inner()) = Some(found.clone());
                found
            }
        };
        Self::with_binary(binary)
    }

    /// Uses an explicit binary (verified with `git --version`).
    pub fn with_binary(binary: PathBuf) -> Result<Git> {
        let mut cmd = Cmd::new(&binary);
        cmd.arg("--version").env("LC_ALL", "C").stdin(Stdio::null());
        // On Windows, programs git starts by name are never taken from the working folder.
        if cfg!(windows) {
            cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
        }
        let out = cmd
            .output_retrying()
            .map_err(|e| GitError::GitUnavailable(e.to_string()))?;
        if !out.status.success() {
            return Err(GitError::GitUnavailable(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ));
        }
        let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok(Git {
            binary,
            version,
            defaults: Vec::new(),
            default_env: Vec::new(),
            deadline: None,
            pinned: None,
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The program every command runs.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// The same git, with `options` before every command's own arguments: `-c key=value`
    /// pairs for a guarded repository, or `--git-dir=` and `--work-tree=` for a repository
    /// checked once and pinned.
    pub fn with_defaults<I, S>(&self, options: I) -> Git
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut git = self.clone();
        git.defaults
            .extend(options.into_iter().map(|o| o.as_ref().to_owned()));
        git
    }

    /// The same git, with `key=value` in every command's environment.
    pub fn with_env(&self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Git {
        let mut git = self.clone();
        git.default_env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        git
    }

    /// The same git, whose commands are all stopped (and fail) at `deadline`.
    pub fn with_deadline(&self, deadline: Option<Instant>) -> Git {
        let mut git = self.clone();
        git.deadline = deadline;
        git
    }

    /// The same git, run in the repository whose Git directory is `git_dir` and common
    /// directory `common_dir`: every command has `GIT_DIR` and `GIT_COMMON_DIR` set to them, so
    /// Git neither searches for a repository nor follows a `commondir` file. Git joins names
    /// to them with `/`, which a Windows `\\?\` path does not take as a separator, so they are
    /// given in their plain form.
    pub fn pinned_to(&self, git_dir: &Path, common_dir: &Path) -> Git {
        let plain = |p: &Path| tamma_core::paths::simplified(p).to_owned();
        let mut git = self.clone();
        git.pinned = Some((plain(git_dir), plain(common_dir)));
        git
    }

    /// Starts a command running in `cwd`.
    pub fn cmd(&self, cwd: &Path) -> GitCmd<'_> {
        GitCmd {
            git: self,
            cwd: tamma_core::paths::simplified(cwd).to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
            timeout: self
                .deadline
                .map(|d| d.saturating_duration_since(Instant::now())),
            hook_env: None,
            stderr_limit: MAX_STDERR,
            action: None,
        }
    }

    /// Resolves a validated user ref to exactly one commit.
    ///
    /// Accepts `HEAD`, a fully qualified `refs/...` name, a short name that matches exactly one
    /// of `refs/heads/`, `refs/remotes/` or `refs/tags/`, or an unambiguous hex commit id.
    /// Anything matching more than one of those is refused as ambiguous, even when every
    /// candidate happens to point at the same commit today.
    pub fn resolve_commit(&self, repo: &Path, user_ref: &str) -> Result<ResolvedRef> {
        validate_user_ref(user_ref)?;
        let invalid = |reason: &str| GitError::InvalidRef {
            reference: user_ref.to_owned(),
            reason: reason.to_owned(),
        };
        let mut candidates: Vec<(String, RefKind)> = Vec::new();
        if user_ref == "HEAD" {
            candidates.push(("HEAD".into(), RefKind::Head));
        } else if user_ref.starts_with("refs/") {
            if self.ref_exists(repo, user_ref)? {
                candidates.push((user_ref.to_owned(), RefKind::FullRef));
            }
        } else {
            let names = [
                (format!("refs/heads/{user_ref}"), RefKind::LocalBranch),
                (format!("refs/remotes/{user_ref}"), RefKind::RemoteTracking),
                (format!("refs/tags/{user_ref}"), RefKind::Tag),
            ];
            let out = self
                .cmd(repo)
                .args(["for-each-ref", "--format=%(refname)", "--"])
                .args(names.iter().map(|(n, _)| n.as_str()))
                .run()?;
            let existing: Vec<String> = out.text().lines().map(str::to_owned).collect();
            for (name, kind) in names {
                if existing.contains(&name) {
                    candidates.push((name, kind));
                }
            }
            if is_hex_oid_prefix(user_ref) {
                let probe = self
                    .cmd(repo)
                    .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                    .arg(format!("{user_ref}^{{commit}}"))
                    .run_allow_fail()?;
                if probe.success() {
                    let oid = probe.text();
                    if oid.starts_with(&user_ref.to_ascii_lowercase()) {
                        candidates.push((oid, RefKind::Commit));
                    }
                } else if probe.stderr.contains("ambiguous") {
                    return Err(GitError::AmbiguousRef {
                        reference: user_ref.to_owned(),
                        candidates: vec![format!("multiple objects share prefix {user_ref}")],
                    });
                }
            }
        }
        match candidates.len() {
            0 => Err(invalid(
                "does not name a local branch, remote-tracking branch, tag or commit",
            )),
            1 => {
                let (name, kind) = candidates.remove(0);
                let out = self
                    .cmd(repo)
                    .args(["rev-parse", "--verify", "--end-of-options"])
                    .arg(format!("{name}^{{commit}}"))
                    .run_allow_fail()?;
                if !out.success() {
                    // With Git's own words: a repository it cannot read fails here too.
                    return Err(invalid(&format!(
                        "does not resolve to a commit ({})",
                        out.stderr.trim()
                    )));
                }
                let oid = out.text();
                if !is_full_oid(&oid) {
                    return Err(invalid("resolved to an unexpected object id"));
                }
                Ok(ResolvedRef {
                    requested: user_ref.to_owned(),
                    full_ref: (kind != RefKind::Commit).then_some(name),
                    kind,
                    oid,
                })
            }
            _ => Err(GitError::AmbiguousRef {
                reference: user_ref.to_owned(),
                candidates: candidates.into_iter().map(|(n, _)| n).collect(),
            }),
        }
    }

    fn ref_exists(&self, repo: &Path, full: &str) -> Result<bool> {
        let out = self
            .cmd(repo)
            .args(["for-each-ref", "--format=%(refname)", "--", full])
            .run()?;
        Ok(out.text().lines().any(|l| l == full))
    }

    /// `HEAD` as a full OID, or `None` on an unborn branch.
    pub fn head(&self, worktree: &Path) -> Result<Option<String>> {
        let out = self
            .cmd(worktree)
            .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .run_allow_fail()?;
        Ok(out.success().then(|| out.text()))
    }

    /// `true` when `ancestor` is an ancestor of (or equal to) `descendant`.
    pub fn is_ancestor(&self, repo: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        let out = self
            .cmd(repo)
            .args([
                "merge-base",
                "--is-ancestor",
                "--end-of-options",
                ancestor,
                descendant,
            ])
            .run_allow_fail()?;
        match out.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(command_error(&["merge-base"], &out)),
        }
    }

    /// Identity used for reviewed commits, including global, system, and repository settings.
    pub fn configured_identity(&self, repo: &Path) -> Result<Option<(String, String)>> {
        let setting = |key| {
            let out = self
                .cmd(repo)
                .args(["config", "--get", key])
                .run_allow_fail()?;
            match out.code {
                Some(0) => Ok((!out.text().is_empty()).then(|| out.text())),
                Some(1) => Ok(None),
                _ => Err(command_error(&["config", "--get", key], &out)),
            }
        };
        Ok(setting("user.name")?.zip(setting("user.email")?))
    }

    /// The programs the settings of the repository at `folder` name for Tamma's steps, and
    /// what the person said about them ([`crate::program_answers`]).
    pub fn programs_standing(&self, folder: &Path) -> Result<crate::program_answers::Standing> {
        self.standing(folder, None)
    }

    /// Stops, before any work is made in the repository at `folder`, when its settings name
    /// programs the person didn't say yes to.
    pub fn programs_ready(&self, folder: &Path) -> Result<()> {
        let cmd = self.cmd(folder);
        let at = cmd.args.len();
        crate::programs::ready(folder, &|args| cmd.beside(at, args), &|| find_lfs(folder))
    }

    /// Records the person's answer to the question with this `fingerprint`.
    pub fn answer_programs(
        &self,
        folder: &Path,
        fingerprint: &str,
        answer: crate::program_answers::Answer,
    ) -> Result<crate::program_answers::Standing> {
        self.standing(folder, Some((fingerprint, answer)))
    }

    fn standing(
        &self,
        folder: &Path,
        answer: Option<(&str, crate::program_answers::Answer)>,
    ) -> Result<crate::program_answers::Standing> {
        let cmd = self.cmd(folder);
        let at = cmd.args.len();
        crate::programs::standing(
            folder,
            &|args| cmd.beside(at, args),
            &|| find_lfs(folder),
            answer,
        )
    }

    /// Fails unless the repository can create commits (used to supply a fallback identity).
    pub fn has_identity(&self, repo: &Path) -> Result<bool> {
        Ok(self
            .cmd(repo)
            .args(["var", "GIT_COMMITTER_IDENT"])
            .run_allow_fail()?
            .success())
    }
}

/// A command whose settings couldn't be read before its time was up ended like any other that
/// ran out of time.
fn stopped_in_time(error: GitError) -> Result<GitOutput> {
    match error {
        GitError::Command {
            code: None, stderr, ..
        } => Ok(GitOutput {
            stdout: Vec::new(),
            stderr,
            code: None,
        }),
        other => Err(other),
    }
}

/// The first `git` program in a usable `PATH` entry, as an absolute path.
fn find_git() -> Option<PathBuf> {
    find_program(if cfg!(windows) { "git.exe" } else { "git" }, Path::new(""))
}

/// The first program called `name` in a usable `PATH` entry outside the checkout `cwd` is in
/// (empty: anywhere).
fn find_program(name: &str, cwd: &Path) -> Option<PathBuf> {
    let checkout = cwd
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .unwrap_or(cwd);
    // However either is spelled: through a link, in other letter case.
    let real = |dir: &Path| tamma_core::paths::canonicalize(dir).ok();
    let real_checkout = real(checkout);
    let inside = |dir: &Path| {
        dir.starts_with(checkout)
            || matches!((real(dir), &real_checkout), (Some(d), Some(c)) if d.starts_with(c))
    };
    let path = tamma_core::tool_path::current_path()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let excluded = tamma_core::tool_path::excluded_roots();
    std::env::split_paths(&path)
        .filter(|dir| tamma_core::tool_path::usable_entry(dir, &excluded))
        .filter(|dir| cwd.as_os_str().is_empty() || !inside(dir))
        .map(|dir| dir.join(name))
        .find(|p| p.is_file() && tamma_core::tool_path::usable_program(p))
}

fn find_lfs(cwd: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "git-lfs.exe"
    } else {
        "git-lfs"
    };
    find_program(name, cwd)
}

/// Ends `child` and every process it started (its process group on Unix).
pub(crate) fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{killpg, Signal};
        use nix::unistd::Pid;
        if let Ok(pgid) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Cmd::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl<'a> GitCmd<'a> {
    /// Runs with a time limit: past it, the command and everything it started are stopped and
    /// the run fails (no exit code).
    pub fn timeout(mut self, limit: Duration) -> Self {
        self.timeout = Some(self.timeout.map_or(limit, |t| t.min(limit)));
        self
    }

    /// For a command that runs the project's hooks: the environment is only [`HOOK_ENV`] (and
    /// the SSH agent for a push).
    pub fn hook_env(mut self, kind: HookEnv) -> Self {
        self.hook_env = Some(kind);
        self
    }

    /// Keeps up to `limit` bytes of stderr (default 4 KiB).
    pub fn keep_stderr(mut self, limit: usize) -> Self {
        self.stderr_limit = limit;
        self
    }

    /// The action id this run is recorded as, when it isn't the subcommand's own.
    pub fn act_as(mut self, action: &'static str) -> Self {
        self.action = Some(action);
        self
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Uses a private index file instead of the worktree's real index.
    pub fn index_file(self, path: &Path) -> Self {
        self.env("GIT_INDEX_FILE", tamma_core::paths::simplified(path))
    }

    /// Set author and committer from the effective repository config, even if the
    /// daemon inherited identity variables from its parent process.
    pub fn repository_identity(self) -> Result<Self> {
        let (name, email) = self
            .git
            .configured_identity(&self.cwd)?
            .ok_or_else(|| GitError::Conflict(IDENTITY_FIX.into()))?;
        Ok(self
            .env("GIT_AUTHOR_NAME", &name)
            .env("GIT_AUTHOR_EMAIL", &email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email))
    }

    /// Supplies the fixed checkpoint identity (author and committer).
    pub fn checkpoint_identity(self) -> Self {
        self.env("GIT_AUTHOR_NAME", CHECKPOINT_IDENT_NAME)
            .env("GIT_AUTHOR_EMAIL", CHECKPOINT_IDENT_EMAIL)
            .env("GIT_COMMITTER_NAME", CHECKPOINT_IDENT_NAME)
            .env("GIT_COMMITTER_EMAIL", CHECKPOINT_IDENT_EMAIL)
    }

    pub fn stdin(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }

    /// The command line. Running it records `ACT.PROCESS.STARTED` with the subcommand's action
    /// id ([`Cmd`]), so every git run Tamma makes is an act event.
    /// What keeps the repository's own programs from starting ([`crate::programs`]), read now.
    fn programs_off(&self) -> Result<crate::programs::Off> {
        let Some(at) = self.subcommand_at() else {
            return Ok(crate::programs::Off::default());
        };
        crate::programs::take_back(
            &self.args[at..],
            &self.cwd,
            self.hook_env.is_some(),
            &|args| self.beside(at, args),
            &|| find_lfs(&self.cwd),
        )
    }

    /// The output of git started with `args`, in this command's folder and with its options
    /// (`at` of its arguments), where it starts no program and fetches nothing.
    fn beside(&self, at: usize, args: &[OsString]) -> Result<Vec<u8>> {
        let beside = GitCmd {
            git: self.git,
            cwd: self.cwd.clone(),
            args: [&self.args[..at], args].concat(),
            env: self.env.clone(),
            stdin: None,
            timeout: self.timeout,
            hook_env: self.hook_env,
            stderr_limit: MAX_STDERR,
            action: None,
        };
        let mut cmd = beside.build(&crate::programs::Off::no_fetch());
        cmd.part_of_another();
        let out = beside.run_built(cmd)?;
        if !out.success() {
            let name = args.first().map(|a| a.to_string_lossy());
            return Err(command_error(&[name.as_deref().unwrap_or_default()], &out));
        }
        Ok(out.stdout)
    }

    fn build(&self, off: &crate::programs::Off) -> Cmd {
        let mut cmd = Cmd::new(&self.git.binary);
        cmd.current_dir(&self.cwd);
        if let Some(action) = self.action {
            cmd.act_as(action);
        }
        if let Some(kind) = self.hook_env {
            cmd.env_clear();
            let ssh: &[&str] = match kind {
                HookEnv::Push => &["SSH_AUTH_SOCK"],
                HookEnv::Commit => &[],
            };
            for key in HOOK_ENV.iter().chain(HOOK_PLATFORM_ENV).chain(ssh) {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        // The latest tool PATH (refreshed since start when a tool moved).
        if let Some(path) = tamma_core::tool_path::current_path() {
            cmd.env("PATH", path);
        }
        for key in SCRUBBED_ENV {
            cmd.env_remove(key);
        }
        if let Some((git_dir, common_dir)) = &self.git.pinned {
            cmd.env("GIT_DIR", git_dir)
                .env("GIT_COMMON_DIR", common_dir);
        }
        // On Windows, programs git starts by name (hooks' tools, ssh, credential helpers) are
        // never taken from the working folder (a worktree).
        if cfg!(windows) {
            cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
        }
        cmd.env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env(EMPTY_ENV, "");
        for (k, v) in &off.env {
            cmd.env(k, v);
        }
        for (k, v) in &self.git.default_env {
            cmd.env(k, v);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd.args([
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
        ]);
        // Before the caller's own options, which may switch off more.
        cmd.args(&off.args);
        cmd.args(&self.git.defaults);
        let command = self.subcommand_at().map_or(self.args.len(), |at| at + 1);
        let nested = self
            .subcommand_at()
            .and_then(|at| crate::nested::option_position(&self.args, at));
        let (before, after) = self.args.split_at(nested.unwrap_or(self.args.len()));
        let (before, options) = before.split_at(command.min(before.len()));
        cmd.args(before);
        cmd.args(&off.command_args);
        cmd.args(options);
        if nested.is_some() {
            cmd.arg(crate::nested::OPTION);
        }
        cmd.args(after);
        cmd.stdin(if self.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        cmd
    }

    /// Where the git subcommand is in the arguments: the first one that is no option, skipping
    /// `-c k=v` / `-C dir`.
    fn subcommand_at(&self) -> Option<usize> {
        let mut it = self.args.iter().enumerate();
        while let Some((at, a)) = it.next() {
            if a == "-c" || a == "-C" {
                it.next();
            } else if !a.to_string_lossy().starts_with('-') {
                return Some(at);
            }
        }
        None
    }

    fn subcommand(&self) -> Option<String> {
        let at = self.subcommand_at()?;
        Some(self.args[at].to_string_lossy().into_owned())
    }

    /// Every commit and push Tamma runs passes the secret commit guard first.
    fn guard_secrets(&self) -> Result<()> {
        let flag = |f: &str| self.args.iter().any(|a| a == f);
        match self.subcommand().as_deref() {
            Some("commit") if !flag("--dry-run") => {
                let args: Vec<String> = self
                    .args
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                crate::secret_guard::guard_staged(self.git, &self.cwd, commits_all(&args))
            }
            Some("push") if !flag("--dry-run") => {
                crate::secret_guard::guard_range(self.git, &self.cwd, None, "HEAD")
            }
            _ => Ok(()),
        }
    }

    /// Runs and returns output regardless of exit status.
    pub fn run_allow_fail(self) -> Result<GitOutput> {
        self.guard_secrets()?;
        let off = match self.programs_off() {
            Ok(off) => off,
            Err(e) => return stopped_in_time(e),
        };
        let cmd = self.build(&off);
        self.run_built(cmd)
    }

    fn run_built(self, mut cmd: Cmd) -> Result<GitOutput> {
        #[cfg(unix)]
        if self.timeout.is_some() {
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn_retrying()
            .map_err(|e| GitError::GitUnavailable(e.to_string()))?;
        // Feed stdin from a thread so a large input cannot deadlock against a full stdout pipe.
        let writer = match (self.stdin, child.stdin.take()) {
            (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            })),
            _ => None,
        };
        let (stdout, stderr, code) = match self.timeout {
            None => {
                let out = child.wait_with_output()?;
                (out.stdout, out.stderr, out.status.code())
            }
            Some(limit) => {
                let done_signal =
                    std::sync::Arc::new((std::sync::Mutex::new(0usize), std::sync::Condvar::new()));
                let read = |pipe: Option<Box<dyn std::io::Read + Send>>,
                            sig: std::sync::Arc<(
                                std::sync::Mutex<usize>,
                                std::sync::Condvar,
                            )>| {
                    std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        if let Some(mut p) = pipe {
                            let _ = p.read_to_end(&mut buf);
                        }
                        let (lock, cvar) = &*sig;
                        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                        *count += 1;
                        cvar.notify_all();
                        buf
                    })
                };
                let out_reader = read(
                    child
                        .stdout
                        .take()
                        .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
                    done_signal.clone(),
                );
                let err_reader = read(
                    child
                        .stderr
                        .take()
                        .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
                    done_signal.clone(),
                );
                let deadline = Instant::now() + limit;
                let mut eof_poll = Duration::from_millis(1);
                let code = loop {
                    if let Some(status) = child.try_wait()? {
                        break status.code();
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        kill_tree(&mut child);
                        break None;
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    let (lock, cvar) = &*done_signal;
                    let count = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *count >= 2 {
                        drop(count);
                        std::thread::sleep(eof_poll.min(remaining));
                        eof_poll = (eof_poll * 2).min(Duration::from_millis(10));
                    } else {
                        let _ = cvar.wait_timeout(count, Duration::from_millis(25).min(remaining));
                    }
                };
                let mut stderr = err_reader.join().unwrap_or_default();
                if code.is_none() {
                    stderr.extend_from_slice(b"\nTimed out.");
                }
                (out_reader.join().unwrap_or_default(), stderr, code)
            }
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let mut stderr = String::from_utf8_lossy(&stderr).trim().to_owned();
        truncate_utf8(&mut stderr, self.stderr_limit);
        Ok(GitOutput {
            stdout,
            stderr,
            code,
        })
    }

    /// Runs regardless of exit status, reading at most `max_stdout` bytes of stdout. Once the
    /// cap is exceeded, closes the pipe and terminates the child so arbitrarily large outputs
    /// (such as huge generated diffs) are never buffered in memory. Honors [`Self::timeout`]:
    /// past it the child's process tree is killed and the exit code is `None`. Returns
    /// `(output, truncated)`.
    pub fn run_allow_fail_bounded(self, max_stdout: usize) -> Result<(GitOutput, bool)> {
        use std::io::Read;

        let off = match self.programs_off() {
            Ok(off) => off,
            Err(e) => return stopped_in_time(e).map(|out| (out, false)),
        };
        let mut cmd = self.build(&off);
        #[cfg(unix)]
        if self.timeout.is_some() {
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn_retrying()
            .map_err(|e| GitError::GitUnavailable(e.to_string()))?;
        let writer = match (self.stdin, child.stdin.take()) {
            (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            })),
            _ => None,
        };
        let done_signal =
            std::sync::Arc::new((std::sync::Mutex::new(0usize), std::sync::Condvar::new()));
        let stderr_reader = child.stderr.take().map(|pipe| {
            let sig = done_signal.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.take((MAX_STDERR + 1) as u64).read_to_end(&mut buf);
                let (lock, cvar) = &*sig;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                *count += 1;
                cvar.notify_all();
                buf
            })
        });
        let limit = max_stdout.saturating_add(1) as u64;
        let hit_cap = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stdout_reader = child.stdout.take().map(|pipe| {
            let hit_cap = hit_cap.clone();
            let sig = done_signal.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.take(limit).read_to_end(&mut buf);
                if buf.len() > max_stdout {
                    hit_cap.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let (lock, cvar) = &*sig;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                *count += 1;
                cvar.notify_all();
                buf
            })
        });
        let expected_readers =
            usize::from(stdout_reader.is_some()) + usize::from(stderr_reader.is_some());
        let deadline = self.timeout.map(|t| Instant::now() + t);
        let mut over_cap = false;
        let mut timed_out = false;
        let mut eof_poll = Duration::from_millis(1);
        let code = loop {
            if let Some(status) = child.try_wait()? {
                break status.code();
            }
            // The reader stops at the cap while git still writes: stop git.
            if !over_cap && hit_cap.load(std::sync::atomic::Ordering::SeqCst) {
                over_cap = true;
                kill_tree(&mut child);
            }
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                timed_out = true;
                kill_tree(&mut child);
                let _ = child.wait();
                break None;
            }
            let remaining = deadline
                .map(|d| d.saturating_duration_since(now))
                .unwrap_or(Duration::from_millis(25));
            let (lock, cvar) = &*done_signal;
            let count = lock.lock().unwrap_or_else(|e| e.into_inner());
            if *count >= expected_readers || over_cap {
                drop(count);
                std::thread::sleep(eof_poll.min(remaining));
                eof_poll = (eof_poll * 2).min(Duration::from_millis(10));
            } else {
                let _ = cvar.wait_timeout(count, Duration::from_millis(5).min(remaining));
            }
        };
        let mut stdout_buf = stdout_reader
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        let mut truncated = false;
        if stdout_buf.len() > max_stdout {
            stdout_buf.truncate(max_stdout);
            truncated = true;
        }
        if let Some(w) = writer {
            let _ = w.join();
        }
        let stderr_bytes = stderr_reader
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        let mut stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        truncate_utf8(&mut stderr, MAX_STDERR);
        if timed_out {
            stderr.push_str("\nTimed out.");
        }
        Ok((
            GitOutput {
                stdout: stdout_buf,
                stderr,
                code,
            },
            truncated,
        ))
    }

    /// Runs and fails on a non-zero exit.
    pub fn run(self) -> Result<GitOutput> {
        let summary: Vec<String> = self
            .args
            .iter()
            .take(2)
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let out = self.run_allow_fail()?;
        if out.success() {
            Ok(out)
        } else {
            let refs: Vec<&str> = summary.iter().map(String::as_str).collect();
            Err(command_error(&refs, &out))
        }
    }
}

pub(crate) fn command_error(args: &[&str], out: &GitOutput) -> GitError {
    GitError::Command {
        command: args.join(" "),
        code: out.code,
        stderr: out.stderr.clone(),
    }
}

fn truncate_utf8(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push('…');
    }
}

/// How a user ref was interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Head,
    LocalBranch,
    RemoteTracking,
    Tag,
    FullRef,
    Commit,
}

/// A user ref resolved to one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedRef {
    pub requested: String,
    pub full_ref: Option<String>,
    pub kind: RefKind,
    pub oid: String,
}

/// Rejects ref expressions and anything that could be parsed as an option.
///
/// Only plain names (`main`, `origin/main`, `refs/tags/v1`, `HEAD`) and hex commit ids are
/// accepted: revision operators (`~ ^ : @{ ..`), globs, whitespace, control characters and a
/// leading `-` are refused up front, before Git ever sees the string.
pub fn validate_user_ref(reference: &str) -> Result<()> {
    let fail = |reason: &str| {
        Err(GitError::InvalidRef {
            reference: reference.chars().take(128).collect(),
            reason: reason.to_owned(),
        })
    };
    if reference.is_empty() || reference.len() > 255 {
        return fail("must be 1-255 bytes");
    }
    if reference.starts_with('-') {
        return fail("must not start with `-`");
    }
    if reference
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return fail("must not contain whitespace or control characters");
    }
    if reference.contains("..") || reference.contains("@{") || reference.contains("//") {
        return fail("revision expressions are not accepted");
    }
    if reference
        .chars()
        .any(|c| matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    {
        return fail("revision operators and globs are not accepted");
    }
    if reference.starts_with('/')
        || reference.ends_with('/')
        || reference.ends_with('.')
        || reference.ends_with(".lock")
        || reference == "@"
        || reference.split('/').any(|c| c.starts_with('.'))
    {
        return fail("is not a valid ref name");
    }
    Ok(())
}

fn is_hex_oid_prefix(s: &str) -> bool {
    (4..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A full SHA-1 or SHA-256 object id.
pub fn is_full_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A repository-relative path from Git's `-z` output.
pub(crate) fn rel_path(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}

/// Splits NUL-terminated output.
pub fn split_nul(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == 0).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_all_flag_commits_tracked_changes() {
        let v =
            |args: &[&str]| commits_all(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>());
        for yes in [
            &["commit", "-a", "-m", "x"][..],
            &["commit", "--all", "-m", "x"],
            &["commit", "-am", "x"],
            &["commit", "-qam", "x"],
            &["-c", "user.name=a", "commit", "-a"],
            &["commit", "-m", "x", "-a"],
        ] {
            assert!(v(yes), "{yes:?}");
        }
        for no in [
            &["commit", "-m", "-a"][..],
            &["commit", "-m", "add a thing"],
            &["commit", "-mamend"],
            &["commit", "-F", "-a"],
            &["commit", "-C", "-a"],
            &["commit", "-c", "abc"],
            &["commit", "--author", "Ana <a@example.invalid>", "-m", "x"],
            &["commit", "--message", "-a"],
            &["-c", "alias.x=-a", "commit", "-m", "x"],
            &["-C", "-a", "commit", "-m", "x"],
            &["commit", "-m", "x", "--", "-a"],
            &["commit", "--amend", "--no-edit"],
        ] {
            assert!(!v(no), "{no:?}");
        }
    }

    #[test]
    fn rejects_expressions_and_options() {
        for bad in [
            "",
            "-n",
            "--output=x",
            "main~1",
            "main^",
            "HEAD@{1}",
            "a..b",
            "a...b",
            "main:file",
            "fe*",
            "with space",
            "line\nbreak",
            "/abs",
            "trail/",
            "x.lock",
            ".hidden",
            "a/.b",
            "@",
            "a//b",
            "back\\slash",
        ] {
            assert!(
                validate_user_ref(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        for good in [
            "main",
            "origin/main",
            "refs/tags/v1.0",
            "HEAD",
            "abc123",
            "feature/x-1",
        ] {
            assert!(
                validate_user_ref(good).is_ok(),
                "{good:?} should be accepted"
            );
        }
    }

    #[test]
    fn oid_shapes() {
        assert!(is_full_oid(&"a".repeat(40)));
        assert!(is_full_oid(&"0".repeat(64)));
        assert!(!is_full_oid(&"A".repeat(40)));
        assert!(!is_full_oid("abc"));
    }

    #[test]
    fn bounded_stdout_stops_reading_at_cap() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::system().unwrap();
        git.cmd(dir.path())
            .args(["init", "-q", "-b", "main"])
            .run()
            .unwrap();
        git.cmd(dir.path())
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        git.cmd(dir.path())
            .args(["config", "user.email", "test@example.invalid"])
            .run()
            .unwrap();
        git.cmd(dir.path())
            .args(["config", "commit.gpgsign", "false"])
            .run()
            .unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello\n").unwrap();
        git.cmd(dir.path()).args(["add", "-A"]).run().unwrap();
        git.cmd(dir.path())
            .args(["commit", "-q", "--no-verify", "-m", "first"])
            .run()
            .unwrap();
        let base = git
            .cmd(dir.path())
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .text();
        let big = "0123456789abcdef\n".repeat(4000);
        std::fs::write(dir.path().join("a.txt"), &big).unwrap();
        git.cmd(dir.path()).args(["add", "-A"]).run().unwrap();
        git.cmd(dir.path())
            .args(["commit", "-q", "--no-verify", "-m", "second"])
            .run()
            .unwrap();
        let head = git
            .cmd(dir.path())
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .text();
        let (out, truncated) = git
            .cmd(dir.path())
            .args([
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--end-of-options",
                &base,
                &head,
                "--",
            ])
            .run_allow_fail_bounded(1024)
            .unwrap();
        assert!(truncated, "diff over 1024 bytes must be truncated");
        assert_eq!(out.stdout.len(), 1024);

        let (small, truncated_small) = git
            .cmd(dir.path())
            .args(["rev-parse", "HEAD"])
            .run_allow_fail_bounded(1024)
            .unwrap();
        assert!(!truncated_small);
        assert!(small.success());
        assert_eq!(small.text(), head);
    }

    /// A bounded run honors its timeout: a git that never finishes is stopped, not waited on.
    #[cfg(unix)]
    #[test]
    fn bounded_run_stops_at_its_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("git");
        tamma_core::spawn_retry::write_executable(
            &fake,
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version 2.50.0'; exit 0; fi\nexec sleep 30\n",
        )
        .unwrap();
        let git = Git::with_binary(fake).unwrap();
        let started = Instant::now();
        let (out, truncated) = git
            .cmd(dir.path())
            .args(["status"])
            .timeout(Duration::from_millis(300))
            .run_allow_fail_bounded(1024)
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out.code, None);
        assert!(out.stderr.contains("Timed out."), "{}", out.stderr);
        assert!(!truncated);

        // A deadline for every command; a longer limit of its own does not outlast it.
        let git = git.with_deadline(Some(Instant::now() + Duration::from_millis(300)));
        for own in [None, Some(Duration::from_secs(60))] {
            let cmd = git.cmd(dir.path()).arg("status");
            let cmd = match own {
                Some(limit) => cmd.timeout(limit),
                None => cmd,
            };
            let out = cmd.run_allow_fail().unwrap();
            assert_eq!(out.code, None, "{own:?}");
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }
}

/// Whether `git … commit <args>` also commits tracked changes (`-a`, `--all`, `-am msg`). An
/// option's value is never read as flags: `-m "a b"`, `-C abc`, `--author "Ana <a@x>"`.
pub(crate) fn commits_all(args: &[String]) -> bool {
    /// Short options whose value follows (attached or as the next word).
    const SHORT_VALUE: &[char] = &['m', 'F', 'C', 'c', 't'];
    /// Long options whose value may be the next word.
    const LONG_VALUE: &[&str] = &[
        "--message",
        "--file",
        "--reuse-message",
        "--reedit-message",
        "--author",
        "--date",
        "--template",
        "--cleanup",
        "--fixup",
        "--squash",
        "--trailer",
        "--pathspec-from-file",
    ];
    let mut it = args.iter();
    // Global options before the subcommand.
    while let Some(a) = it.next() {
        if a == "-c" || a == "-C" {
            it.next();
        } else if a == "commit" {
            break;
        }
    }
    while let Some(a) = it.next() {
        if a == "--" {
            return false;
        }
        if a == "--all" {
            return true;
        }
        if a.starts_with("--") {
            if LONG_VALUE.contains(&a.as_str()) {
                it.next();
            }
            continue;
        }
        let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) else {
            continue;
        };
        for (i, c) in cluster.char_indices() {
            if c == 'a' {
                return true;
            }
            if SHORT_VALUE.contains(&c) {
                // The rest of the word is the value; with nothing left, the next word is.
                if i + c.len_utf8() == cluster.len() {
                    it.next();
                }
                break;
            }
        }
    }
    false
}

#[cfg(test)]
#[test]
fn interrupted_discovery_replaces_a_stale_cache_and_runs_the_selected_git() {
    use std::sync::Mutex;
    let dir = tempfile::tempdir().expect("fixture");
    let cache = Mutex::new(Some(dir.path().join("retired")));
    assert!(std::panic::catch_unwind(|| {
        let _guard = cache.lock().expect("cache");
        panic!("interrupted discovery");
    })
    .is_err());
    let git = Git::system_with_cache(&cache).expect("discover git");
    assert_eq!(
        cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref(),
        Some(&git.binary().to_path_buf())
    );
    assert!(git
        .cmd(dir.path())
        .arg("--version")
        .run()
        .expect("version")
        .text()
        .starts_with("git version "));
}
