//! Verified OS command sandbox runtime, per-turn confinement tracking, and shell wrapper
//! launcher for provider agents (`#316`).
//!
//! * [`CommandSandbox`] holds a [`tamma_sandbox::Sandbox`] that passed the startup self-test.
//!   Without one, `sandbox_verified` stays `false` (strict fail-closed).
//! * [`TurnSandboxController`] bridges [`crate::hub::ProviderHub`], the selected driver (such as
//!   [`crate::drivers::claude::ClaudeDriver`]), and [`crate::turns::ActiveTurnRegistry`]'s
//!   approval policy evaluation. `sandbox_verified` becomes `true` **only** while a driver that
//!   actively wraps shell execution has verified this turn's policy (`Confined` receipt) and
//!   mounted its wrapper; any failover or confinement failure latches it back to `false`.
//! * [`exec_main`] implements `tammad tamma-sandbox-exec --config <file> -- <cmd...>`, invoked by
//!   the per-turn `CLAUDE_CODE_SHELL_PREFIX` launcher script outside the sandbox.

use std::ffi::OsString;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tamma_sandbox::{
    BackendKind, Confined, Policy, PolicyError, Purpose, RunPaths, Sandbox, SandboxConfig,
    Unavailable,
};

/// Subcommand marker hosted by `tammad` (and `tamma`) to execute one agent shell command inside
/// the verified OS sandbox.
pub const EXEC_MARKER: &str = "tamma-sandbox-exec";

/// Environment variable Claude Code uses to wrap every spawned shell command.
pub const CLAUDE_SHELL_PREFIX_ENV: &str = "CLAUDE_CODE_SHELL_PREFIX";

/// Per-turn random token passed only to Tamma's own injected `tamma mcp` stdio server so the
/// launcher lets that exact control-plane bridge connect to `tammad`'s socket while confining
/// every agent shell command.
pub const MCP_BYPASS_TOKEN_ENV: &str = "TAMMA_SANDBOX_MCP_BYPASS_TOKEN";

/// Subfolder under `<state_root>/sandbox/` holding per-turn wrapper scripts and configs.
#[cfg(unix)]
const LAUNCHERS_DIR: &str = "launchers";

/// Environment variables forwarded (if present) from the launcher into a confined command.
/// Credentials, `CLAUDE_CODE_SHELL_PREFIX`, `LD_*`/`DYLD_*` and Tamma session secrets are never
/// forwarded.
#[cfg(unix)]
const CONFINED_ENV_ALLOWLIST: &[&str] = &[
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TERM",
    "COLORTERM",
    "TZ",
    "SHELL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOCACHE",
    "NPM_CONFIG_PREFIX",
];

/// A startup-verified OS command sandbox owned by the daemon and shared with `ProviderHub`.
#[derive(Debug, Clone)]
pub struct CommandSandbox {
    sandbox: Sandbox,
    probe: PathBuf,
    state_root: PathBuf,
    home: PathBuf,
}

impl CommandSandbox {
    /// Runs `tamma-sandbox`'s startup self-test on this host. Fails closed on unsupported OSes
    /// (e.g. Windows until its backend lands) or whenever the self-test fails.
    pub fn start(config: SandboxConfig) -> Result<Self, Unavailable> {
        let sandbox = Sandbox::start(&config)?;
        let probe =
            std::fs::canonicalize(&config.probe).map_err(|_| Unavailable::ProbeUntrusted)?;
        let state_root =
            std::fs::canonicalize(&config.state_root).map_err(|_| Unavailable::StateDir)?;
        let home = std::fs::canonicalize(&config.home).map_err(|_| Unavailable::PolicyInvalid)?;
        Ok(Self {
            sandbox,
            probe,
            state_root,
            home,
        })
    }

    /// Which OS confinement backend passed the self-test.
    pub fn kind(&self) -> BackendKind {
        self.sandbox.kind()
    }

    pub fn probe(&self) -> &Path {
        &self.probe
    }

    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Builds an `AgentCommand` policy scoped to `run_root` (read+write), `scratch` (read+write),
    /// read-only `.git` (including the shared git folder for managed worktrees), read-only system
    /// and toolchain roots, denied `~/.tamma` + sensitive paths, and no outbound network.
    pub fn build_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
    ) -> Result<(Policy, Vec<PathBuf>), PolicyError> {
        let run_canon = std::fs::canonicalize(run_root).map_err(|_| PolicyError::PathMissing)?;
        let extra_ro = worktree_git_read_roots(&run_canon, &self.home, &self.state_root);
        let mut accepted_ro = Vec::new();
        let mut builder = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run_canon,
                scratch: scratch.to_path_buf(),
                home: self.home.clone(),
                state_root: self.state_root.clone(),
            },
        );
        for dir in extra_ro {
            // Only keep extra read-only git roots that pass the policy's own safety check.
            let probe_ok = Policy::builder(
                Purpose::AgentCommand,
                RunPaths {
                    run_root: run_root.to_path_buf(),
                    scratch: scratch.to_path_buf(),
                    home: self.home.clone(),
                    state_root: self.state_root.clone(),
                },
            )
            .read_only(&dir)
            .build()
            .is_ok();
            if probe_ok {
                builder = builder.read_only(&dir);
                accepted_ro.push(dir);
            }
        }
        let policy = builder.build()?;
        Ok((policy, accepted_ro))
    }

    /// Verifies that `policy` compiles and confines a real command on this machine right now,
    /// returning a genuine [`Confined`] receipt.
    pub fn verify_turn(&self, policy: &Policy) -> Result<Confined, Unavailable> {
        #[cfg(unix)]
        {
            let true_bin = [Path::new("/usr/bin/true"), Path::new("/bin/true")]
                .into_iter()
                .find(|p| p.is_file())
                .ok_or(Unavailable::ToolMissing)?;
            let mut cmd = self
                .sandbox
                .command(policy, true_bin, std::iter::empty::<&str>())?;
            cmd.current_dir(policy.run_root());
            let child = cmd.spawn()?;
            let receipt = child.receipt().clone();
            let out = child
                .wait_with_output()
                .map_err(|_| Unavailable::SpawnFailed)?;
            if !out.status.success() {
                return Err(Unavailable::SelfTestFailed);
            }
            Ok(receipt)
        }
        #[cfg(not(unix))]
        {
            let _ = policy;
            Err(Unavailable::UnsupportedOs)
        }
    }

    /// Materializes a per-turn launcher script and JSON config under
    /// `<state_root>/sandbox/launchers/` (owner-only permissions, unreadable from inside the
    /// sandbox). Cleaned up automatically when the returned [`LauncherGuard`] drops.
    pub fn prepare_launcher(
        &self,
        policy: &Policy,
        read_only: &[PathBuf],
        mcp_bypass: Option<McpBypass>,
    ) -> Result<LauncherGuard, Unavailable> {
        #[cfg(not(unix))]
        {
            let _ = (policy, read_only, mcp_bypass);
            return Err(Unavailable::UnsupportedOs);
        }
        #[cfg(unix)]
        {
            let launchers_dir = self.state_root.join("sandbox").join(LAUNCHERS_DIR);
            ensure_private_dir(&launchers_dir)?;
            let id = random_hex(16)?;
            let config_path = launchers_dir.join(format!("{id}.json"));
            let script_path = launchers_dir.join(format!("{id}.sh"));
            let failure_marker = launchers_dir.join(format!("{id}.failed"));

            let cfg = LauncherConfig {
                probe: self.probe.clone(),
                state_root: self.state_root.clone(),
                home: self.home.clone(),
                run_root: policy.run_root().to_path_buf(),
                scratch: policy.scratch().to_path_buf(),
                read_only: read_only.to_vec(),
                failure_marker: failure_marker.clone(),
                mcp_bypass,
            };
            let cfg_bytes =
                serde_json::to_vec(&cfg).map_err(|_| Unavailable::PolicyNotExpressible)?;
            write_private_file(&config_path, &cfg_bytes, 0o600)?;

            let probe_s = single_quote(
                self.probe
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let cfg_s = single_quote(
                config_path
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let script =
                format!("#!/bin/sh\nexec {probe_s} {EXEC_MARKER} --config {cfg_s} -- \"$@\"\n");
            if let Err(e) = write_private_file(&script_path, script.as_bytes(), 0o700) {
                let _ = std::fs::remove_file(&config_path);
                return Err(e);
            }
            Ok(LauncherGuard {
                script_path,
                config_path,
                failure_marker,
            })
        }
    }
}

/// Exact command and per-turn secret token allowing ONLY Tamma's own injected `tamma mcp`
/// stdio bridge to pass through `CLAUDE_CODE_SHELL_PREFIX` unwrapped.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBypass {
    pub program: String,
    pub args: Vec<String>,
    pub token: String,
}

impl std::fmt::Debug for McpBypass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpBypass")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl McpBypass {
    pub fn new(program: String, args: Vec<String>) -> Result<Self, Unavailable> {
        Ok(Self {
            program,
            args,
            token: random_hex(32)?,
        })
    }
}

/// On-disk per-turn files for a `CLAUDE_CODE_SHELL_PREFIX` wrapper. Removed on drop.
#[derive(Debug)]
pub struct LauncherGuard {
    script_path: PathBuf,
    config_path: PathBuf,
    failure_marker: PathBuf,
}

impl LauncherGuard {
    pub fn script_path(&self) -> &Path {
        &self.script_path
    }

    pub fn failure_marker(&self) -> &Path {
        &self.failure_marker
    }
}

impl Drop for LauncherGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.script_path);
        let _ = std::fs::remove_file(&self.config_path);
        let _ = std::fs::remove_file(&self.failure_marker);
    }
}

/// A verified per-turn sandbox policy prepared by `ProviderHub` for a driver that supports
/// command wrapping.
#[derive(Debug, Clone)]
pub struct PreparedTurnSandbox {
    pub sandbox: Arc<CommandSandbox>,
    pub policy: Policy,
    pub read_only: Vec<PathBuf>,
    pub receipt: Confined,
}

#[derive(Debug, Default)]
struct ControllerInner {
    prepared: Option<PreparedTurnSandbox>,
    receipt: Option<Confined>,
    failure_marker: Option<PathBuf>,
}

/// Shared per-turn confinement state between `ProviderHub`, the running driver, and `LiveTurn`'s
/// approval evaluator. Strictly fail-closed (`is_verified() == false`) unless a driver actively
/// holds an [`ActiveSandboxGuard`] with a verified [`Confined`] receipt and no failure latched.
#[derive(Debug, Default)]
pub struct TurnSandboxController {
    verified: AtomicBool,
    latched_failed: AtomicBool,
    inner: Mutex<ControllerInner>,
}

impl TurnSandboxController {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControllerInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Clears active/prepared state before a new routing or failover attempt. Any prior
    /// confinement failure latch stays set for the remainder of the turn.
    pub fn reset_for_attempt(&self) {
        self.verified.store(false, Ordering::SeqCst);
        let mut inner = self.lock();
        inner.prepared = None;
        inner.receipt = None;
        inner.failure_marker = None;
    }

    /// Hands a verified turn policy to the driver about to run. Does **not** set
    /// `sandbox_verified` until the driver calls [`Self::activate`] after mounting its wrapper.
    pub fn set_prepared(&self, prepared: PreparedTurnSandbox) {
        if self.latched_failed.load(Ordering::SeqCst) {
            return;
        }
        self.lock().prepared = Some(prepared);
    }

    /// Takes the prepared turn sandbox for this dispatch, if any.
    pub fn take_prepared(&self) -> Option<PreparedTurnSandbox> {
        if self.latched_failed.load(Ordering::SeqCst) {
            return None;
        }
        self.lock().prepared.take()
    }

    /// Marks the turn's sandbox as live and verified with `receipt` until the returned guard
    /// drops (or `failure_marker` appears on disk).
    pub fn activate(
        self: &Arc<Self>,
        receipt: Confined,
        failure_marker: PathBuf,
    ) -> ActiveSandboxGuard {
        let mut inner = self.lock();
        if !self.latched_failed.load(Ordering::SeqCst) {
            inner.receipt = Some(receipt);
            inner.failure_marker = Some(failure_marker);
            self.verified.store(true, Ordering::SeqCst);
        }
        drop(inner);
        ActiveSandboxGuard {
            controller: Arc::clone(self),
        }
    }

    /// Latches this turn permanently unverified (e.g. if a command failed confinement).
    pub fn latch_failed(&self) {
        self.latched_failed.store(true, Ordering::SeqCst);
        self.verified.store(false, Ordering::SeqCst);
    }

    /// Checks whether a failure marker was written by the launcher subprocess and latches
    /// `latched_failed` if so.
    fn poll_failure_marker(&self) {
        let marker = self.lock().failure_marker.clone();
        if let Some(path) = marker {
            if path.exists() {
                if !self.latched_failed.swap(true, Ordering::SeqCst) {
                    let code = std::fs::read_to_string(&path)
                        .unwrap_or_else(|_| "sandbox.unknown".to_owned());
                    tracing::warn!(
                        code = code.trim(),
                        "sandbox confinement failed during turn; latching sandbox_verified=false"
                    );
                }
                self.verified.store(false, Ordering::SeqCst);
            }
        }
    }

    /// `true` only while a verified `Confined` sandbox wrapper is actively mounted for the
    /// current dispatch and has not latched failed.
    pub fn is_verified(&self) -> bool {
        self.poll_failure_marker();
        !self.latched_failed.load(Ordering::SeqCst) && self.verified.load(Ordering::SeqCst)
    }

    pub fn is_latched_failed(&self) -> bool {
        self.poll_failure_marker();
        self.latched_failed.load(Ordering::SeqCst)
    }

    pub fn receipt(&self) -> Option<Confined> {
        if !self.is_verified() {
            return None;
        }
        self.lock().receipt.clone()
    }
}

/// RAII guard that deactivates [`TurnSandboxController`] as soon as the wrapped driver turn ends.
#[derive(Debug)]
pub struct ActiveSandboxGuard {
    controller: Arc<TurnSandboxController>,
}

impl Drop for ActiveSandboxGuard {
    fn drop(&mut self) {
        self.controller.poll_failure_marker();
        self.controller.verified.store(false, Ordering::SeqCst);
        let mut inner = self.controller.lock();
        inner.receipt = None;
        inner.failure_marker = None;
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(not(unix), allow(dead_code))]
struct LauncherConfig {
    probe: PathBuf,
    state_root: PathBuf,
    home: PathBuf,
    run_root: PathBuf,
    scratch: PathBuf,
    #[serde(default)]
    read_only: Vec<PathBuf>,
    failure_marker: PathBuf,
    #[serde(default)]
    mcp_bypass: Option<McpBypass>,
}

/// Entry point for `tammad tamma-sandbox-exec --config <file> -- <cmd...>`.
pub fn exec_main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    exec_main_with(&args)
}

/// Testable entry point taking `argv[1..]`.
pub fn exec_main_with(args: &[OsString]) -> i32 {
    let Some((config_path, cmd_args)) = parse_exec_args(args) else {
        return tamma_sandbox::probe::EXIT_USAGE;
    };
    let Ok(bytes) = std::fs::read(&config_path) else {
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    };
    let Ok(cfg) = serde_json::from_slice::<LauncherConfig>(&bytes) else {
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    };

    if let Some(bypass) = &cfg.mcp_bypass {
        if should_bypass_mcp(&cmd_args, bypass) {
            return exec_mcp_bypass(bypass);
        }
    }

    match run_confined(&cfg, &cmd_args) {
        Ok(code) => code,
        Err(unavail) => {
            let _ = std::fs::write(&cfg.failure_marker, unavail.code());
            eprintln!("tamma-sandbox: command refused ({})", unavail.code());
            tamma_sandbox::probe::EXIT_CHECK_FAILED
        }
    }
}

fn parse_exec_args(args: &[OsString]) -> Option<(PathBuf, Vec<OsString>)> {
    let mut it = args.iter();
    if it.next()? != EXEC_MARKER {
        return None;
    }
    if it.next()? != "--config" {
        return None;
    }
    let config_path = PathBuf::from(it.next()?);
    if !config_path.is_absolute() {
        return None;
    }
    if it.next()? != "--" {
        return None;
    }
    let cmd: Vec<OsString> = it.cloned().collect();
    if cmd.is_empty() {
        return None;
    }
    Some((config_path, cmd))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn should_bypass_mcp(cmd_args: &[OsString], bypass: &McpBypass) -> bool {
    let Ok(env_token) = std::env::var(MCP_BYPASS_TOKEN_ENV) else {
        return false;
    };
    if bypass.token.is_empty() || !constant_time_eq(&env_token, &bypass.token) {
        return false;
    }
    let mut expected = Vec::with_capacity(1 + bypass.args.len());
    expected.push(bypass.program.clone());
    expected.extend(bypass.args.iter().cloned());

    let provided: Option<Vec<String>> = cmd_args
        .iter()
        .map(|s| s.to_str().map(str::to_owned))
        .collect();
    let Some(provided) = provided else {
        return false;
    };
    if provided == expected {
        return true;
    }
    if provided.len() == 1 {
        if let Some(split) = shlex::split(&provided[0]) {
            return split == expected;
        }
    }
    false
}

fn exec_mcp_bypass(bypass: &McpBypass) -> i32 {
    let mut cmd = std::process::Command::new(&bypass.program);
    cmd.args(&bypass.args).env_remove(MCP_BYPASS_TOKEN_ENV);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let _err = cmd.exec();
        tamma_sandbox::probe::EXIT_EXEC_FAILED
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) => s.code().unwrap_or(tamma_sandbox::probe::EXIT_EXEC_FAILED),
            Err(_) => tamma_sandbox::probe::EXIT_EXEC_FAILED,
        }
    }
}

fn run_confined(cfg: &LauncherConfig, cmd_args: &[OsString]) -> Result<i32, Unavailable> {
    #[cfg(not(unix))]
    {
        let _ = (cfg, cmd_args);
        Err(Unavailable::UnsupportedOs)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        let sandbox = Sandbox::start(&SandboxConfig {
            probe: cfg.probe.clone(),
            state_root: cfg.state_root.clone(),
            home: cfg.home.clone(),
        })?;
        let mut builder = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: cfg.run_root.clone(),
                scratch: cfg.scratch.clone(),
                home: cfg.home.clone(),
                state_root: cfg.state_root.clone(),
            },
        );
        for ro in &cfg.read_only {
            builder = builder.read_only(ro);
        }
        let policy = builder.build().map_err(|_| Unavailable::PolicyInvalid)?;

        let (program, args): (PathBuf, Vec<OsString>) = if cmd_args.len() == 1 {
            (
                PathBuf::from("/bin/sh"),
                vec![OsString::from("-c"), cmd_args[0].clone()],
            )
        } else if Path::new(&cmd_args[0]).is_absolute() {
            (PathBuf::from(&cmd_args[0]), cmd_args[1..].to_vec())
        } else {
            let mut argv = vec![
                OsString::from("-c"),
                OsString::from(r#"exec "$@""#),
                OsString::from("_"),
            ];
            argv.extend(cmd_args.iter().cloned());
            (PathBuf::from("/bin/sh"), argv)
        };

        let cwd = std::env::current_dir()
            .ok()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .ok_or(Unavailable::ProgramRejected)?;
        if !(cwd.starts_with(policy.run_root()) || cwd.starts_with(policy.scratch())) {
            return Err(Unavailable::ProgramRejected);
        }

        let mut cmd = sandbox.command(&policy, &program, args)?;
        cmd.current_dir(&cwd);
        cmd.stdin(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        if let Some(raw_path) = std::env::var_os("PATH").and_then(|v| v.into_string().ok()) {
            let clean = tamma_core::tool_path::sanitize(&raw_path);
            if !clean.is_empty() {
                cmd.env("PATH", clean);
            }
        }
        cmd.env("HOME", policy.home());
        cmd.env(tamma_core::AGENT_SESSION_ENV, "1");
        cmd.env(crate::launch_env::AGENT_GIT_PAGER, "cat");
        cmd.env("PAGER", "cat");
        for key in CONFINED_ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }

        let mut verified = cmd.spawn()?;
        let _receipt = verified.receipt();
        let mut out = std::io::stdout().lock();
        let mut buf = [0u8; 4096];
        loop {
            match verified.stdout().read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = out.write_all(&buf[..n]);
                    let _ = out.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        drop(out);
        let status = verified
            .child()
            .wait()
            .map_err(|_| Unavailable::SpawnFailed)?;
        Ok(match status.code() {
            Some(c) => c,
            None => status.signal().map_or(1, |sig| 128 + sig),
        })
    }
}

/// If `run_root/.git` is a gitdir pointer file (as in a git worktree), returns the canonical
/// gitdir and its `commondir` (if any) so read-only `git status`/`git diff`/`git log` work
/// inside the sandbox without allowing writes there.
fn worktree_git_read_roots(run_root: &Path, home: &Path, state_root: &Path) -> Vec<PathBuf> {
    let dot_git = run_root.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&dot_git) else {
        return Vec::new();
    };
    let Some(raw_gitdir) = text.trim().strip_prefix("gitdir:").map(str::trim) else {
        return Vec::new();
    };
    let gitdir_path = if Path::new(raw_gitdir).is_absolute() {
        PathBuf::from(raw_gitdir)
    } else {
        run_root.join(raw_gitdir)
    };
    let Ok(gitdir) = std::fs::canonicalize(&gitdir_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let usable = |p: &Path| {
        p.is_dir()
            && p.parent().is_some()
            && !home.starts_with(p)
            && !state_root.starts_with(p)
            && !p.starts_with(state_root)
    };
    if usable(&gitdir) {
        out.push(gitdir.clone());
    }
    if let Ok(common_raw) = std::fs::read_to_string(gitdir.join("commondir")) {
        let trimmed = common_raw.trim();
        if !trimmed.is_empty() {
            let common_path = if Path::new(trimmed).is_absolute() {
                PathBuf::from(trimmed)
            } else {
                gitdir.join(trimmed)
            };
            if let Ok(common) = std::fs::canonicalize(&common_path) {
                if usable(&common) && !out.contains(&common) {
                    out.push(common);
                }
            }
        }
    }
    out
}

fn random_hex(bytes: usize) -> Result<String, Unavailable> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|_| Unavailable::SpawnFailed)?;
    Ok(hex::encode(buf))
}

#[cfg(unix)]
fn single_quote(s: &str) -> Result<String, Unavailable> {
    if s.contains('\0') {
        return Err(Unavailable::PolicyNotExpressible);
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

#[cfg(unix)]
fn ensure_private_dir(dir: &Path) -> Result<(), Unavailable> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(Unavailable::StateDir),
        Err(_) => std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|_| Unavailable::StateDir),
    }
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Unavailable> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|_| Unavailable::StateDir)?;
    f.write_all(bytes).map_err(|_| Unavailable::StateDir)?;
    f.sync_all().map_err(|_| Unavailable::StateDir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exec_args_validates_shape() {
        let abs = if cfg!(windows) {
            r"C:\state\cfg.json"
        } else {
            "/state/cfg.json"
        };
        let good: Vec<OsString> = [EXEC_MARKER, "--config", abs, "--", "echo hi"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let (p, cmd) = parse_exec_args(&good).expect("valid args");
        assert_eq!(p, PathBuf::from(abs));
        assert_eq!(cmd, vec![OsString::from("echo hi")]);

        // Relative config path is rejected.
        let rel: Vec<OsString> = [EXEC_MARKER, "--config", "cfg.json", "--", "echo hi"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert!(parse_exec_args(&rel).is_none());

        // Missing command is rejected.
        let empty: Vec<OsString> = [EXEC_MARKER, "--config", abs, "--"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert!(parse_exec_args(&empty).is_none());
    }

    #[test]
    fn controller_defaults_unverified_and_latches_failure() {
        let ctl = Arc::new(TurnSandboxController::new());
        assert!(!ctl.is_verified());
        assert!(!ctl.is_latched_failed());
        ctl.latch_failed();
        assert!(!ctl.is_verified());
        assert!(ctl.is_latched_failed());
    }
}
