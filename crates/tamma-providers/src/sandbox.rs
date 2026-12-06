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

/// `<launcher> tamma-sandbox-exec --forward-stderr <refused marker>`: copies stdin (a watched
/// command's stderr) to stderr, and at its end records a refused listen. A process, not a thread,
/// so a background child that outlives the command keeps its stderr after the launcher returns.
#[cfg(unix)]
const FORWARD_STDERR_FLAG: &str = "--forward-stderr";

/// The stderr forwarder's exit code when it saw (and recorded) a refused listen.
#[cfg(unix)]
const FORWARD_SAW_REFUSAL: i32 = 10;

/// How long the launcher waits, after its command ended, for the stderr forwarder to finish. A
/// background child that still holds the command's stderr keeps the forwarder going after that.
#[cfg(unix)]
const FORWARD_DRAIN: std::time::Duration = std::time::Duration::from_millis(250);

/// Environment variable Claude Code uses to wrap every spawned shell command.
pub const CLAUDE_SHELL_PREFIX_ENV: &str = "CLAUDE_CODE_SHELL_PREFIX";

/// Folder Claude Code uses for its per-command cwd file (`claude-*-cwd`); defaults to `/tmp`.
pub const CLAUDE_TMPDIR_ENV: &str = "CLAUDE_CODE_TMPDIR";

/// Per-turn random token passed only to Tamma's own injected `tamma mcp` stdio server so the
/// launcher lets that exact control-plane bridge connect to `tammad`'s socket while confining
/// every agent shell command.
pub const MCP_BYPASS_TOKEN_ENV: &str = "TAMMA_SANDBOX_MCP_BYPASS_TOKEN";

/// The variable Tamma puts in front of an approved run of the project's confirmed test command
/// when the person allowed a local test server (`net.listen.local`) for the run. Its value is a
/// one-use ticket the launcher redeems: that one command runs with the allowance.
pub const LOCAL_SERVER_TICKET_ENV: &str = "TAMMA_LOCAL_SERVER_TICKET";

/// How long a ticket stays good after Tamma wrote it (the command starts right after approval).
#[cfg(unix)]
const LOCAL_SERVER_TICKET_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// What the launcher tells the agent after a listen was refused in a turn where the person may
/// allow a local test server. Agent-facing, plain English.
pub const LOCAL_SERVER_REFUSED_NOTE: &str = "tamma: the sandbox refused to let this command open \
a local server (listen or bind). That is why it failed. This run is not allowed to run a local \
test server yet. Run the project's confirmed test command again, exactly as confirmed and from \
the run folder: Tamma then asks the person once whether the test command may run a local test \
server, and if they allow it, the test command runs with one for the rest of the run. If they \
already said no, tests that need a server can't run in this run. Don't write a shim or another \
workaround for this.";

/// Per-turn files for the local test server (`net.listen.local`): where Tamma leaves one-use
/// tickets for approved test commands, and the marker the launcher writes when the sandbox
/// refused a listen. Both under the launchers folder, which confined commands can't reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalServerFiles {
    pub tickets_dir: PathBuf,
    pub refused_marker: PathBuf,
}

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

    /// What a local test server reaches under this backend.
    pub fn local_server(&self) -> tamma_sandbox::LocalServerReach {
        self.sandbox.local_server()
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
    ///
    /// With `local_server`, the turn also gets [`LocalServerFiles`]: the confirmed test command
    /// may then run with a local test server once the person allowed it for the run.
    pub fn prepare_launcher(
        &self,
        policy: &Policy,
        read_only: &[PathBuf],
        mcp_bypass: Option<McpBypass>,
        local_server: bool,
    ) -> Result<LauncherGuard, Unavailable> {
        #[cfg(not(unix))]
        {
            let _ = (policy, read_only, mcp_bypass, local_server);
            Err(Unavailable::UnsupportedOs)
        }
        #[cfg(unix)]
        {
            let launchers_dir = self.state_root.join("sandbox").join(LAUNCHERS_DIR);
            ensure_private_dir(&launchers_dir)?;
            let id = random_hex(16)?;
            let seen_nonce = random_hex(32)?;
            let config_path = launchers_dir.join(format!("{id}.json"));
            let script_path = launchers_dir.join(format!("{id}.sh"));
            let failure_marker = launchers_dir.join(format!("{id}.failed"));
            let seen_marker = launchers_dir.join(format!("{id}.seen"));
            let pgids_dir = launchers_dir.join(format!("{id}.pgids"));

            // Pre-create both the failure marker and the wrapper-seen marker as empty owner-only
            // (`0o600`) files and capture their exact `(dev, ino)` identities so both controller
            // and launcher verify the exact file inodes without following symlinks or blocking.
            let marker_meta = write_private_file(&failure_marker, b"", 0o600)?;
            let failure_marker_id = marker_identity(&marker_meta);
            let seen_meta = match write_private_file(&seen_marker, b"", 0o600) {
                Ok(m) => m,
                Err(e) => {
                    let _ = std::fs::remove_file(&failure_marker);
                    return Err(e);
                }
            };
            let seen_marker_id = marker_identity(&seen_meta);
            if let Err(e) = ensure_private_dir(&pgids_dir) {
                let _ = std::fs::remove_file(&failure_marker);
                let _ = std::fs::remove_file(&seen_marker);
                return Err(e);
            }
            let local_server = if local_server {
                let files = LocalServerFiles {
                    tickets_dir: launchers_dir.join(format!("{id}.tickets")),
                    refused_marker: launchers_dir.join(format!("{id}.listen-refused")),
                };
                if let Err(e) = ensure_private_dir(&files.tickets_dir) {
                    // Tamma's own launcher state, not an agent act: undo this setup.
                    let _ = std::fs::remove_file(&failure_marker);
                    let _ = std::fs::remove_file(&seen_marker);
                    let _ = std::fs::remove_dir_all(&pgids_dir);
                    return Err(e);
                }
                Some(files)
            } else {
                None
            };
            let drop_local_server = || {
                if let Some(files) = &local_server {
                    // Tamma's own sandbox ticket files, not an agent act.
                    let _ = std::fs::remove_dir_all(&files.tickets_dir);
                }
            };

            let cfg = LauncherConfig {
                probe: self.probe.clone(),
                state_root: self.state_root.clone(),
                home: self.home.clone(),
                run_root: policy.run_root().to_path_buf(),
                scratch: policy.scratch().to_path_buf(),
                read_only: read_only.to_vec(),
                failure_marker: failure_marker.clone(),
                failure_marker_id,
                seen_marker: seen_marker.clone(),
                seen_marker_id,
                seen_nonce: seen_nonce.clone(),
                pgids_dir: pgids_dir.clone(),
                mcp_bypass,
                local_server: local_server.clone(),
            };
            let cfg_bytes =
                serde_json::to_vec(&cfg).map_err(|_| Unavailable::PolicyNotExpressible)?;
            if let Err(e) = write_private_file(&config_path, &cfg_bytes, 0o600) {
                let _ = std::fs::remove_file(&failure_marker);
                let _ = std::fs::remove_file(&seen_marker);
                let _ = std::fs::remove_dir_all(&pgids_dir);
                drop_local_server();
                return Err(e);
            }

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
            let fail_s = single_quote(
                failure_marker
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let fail_dev = failure_marker_id.dev;
            let fail_ino = failure_marker_id.ino;
            let script = format!(
                "#!/bin/sh\nexec {probe_s} {EXEC_MARKER} --config {cfg_s} --failure-marker {fail_s} --failure-marker-dev {fail_dev} --failure-marker-ino {fail_ino} -- \"$@\"\n"
            );
            if let Err(e) = write_private_file(&script_path, script.as_bytes(), 0o700) {
                let _ = std::fs::remove_file(&config_path);
                let _ = std::fs::remove_file(&failure_marker);
                let _ = std::fs::remove_file(&seen_marker);
                let _ = std::fs::remove_dir_all(&pgids_dir);
                drop_local_server();
                return Err(e);
            }
            Ok(LauncherGuard {
                script_path,
                config_path,
                failure_marker,
                failure_marker_id,
                seen_marker,
                seen_marker_id,
                seen_nonce,
                pgids_dir,
                scratch: policy.scratch().to_path_buf(),
                local_server,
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

/// Platform-independent identity of a pre-created marker file (`(dev, ino)` on Unix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

#[cfg(unix)]
fn marker_identity(meta: &std::fs::Metadata) -> MarkerIdentity {
    use std::os::unix::fs::MetadataExt;
    MarkerIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

#[cfg(not(unix))]
fn marker_identity(_meta: &std::fs::Metadata) -> MarkerIdentity {
    MarkerIdentity {}
}

/// On-disk per-turn files for a `CLAUDE_CODE_SHELL_PREFIX` wrapper. Terminates any lingering
/// confined process groups and removes all per-turn files on drop.
#[derive(Debug)]
pub struct LauncherGuard {
    script_path: PathBuf,
    config_path: PathBuf,
    failure_marker: PathBuf,
    failure_marker_id: MarkerIdentity,
    seen_marker: PathBuf,
    seen_marker_id: MarkerIdentity,
    seen_nonce: String,
    pgids_dir: PathBuf,
    scratch: PathBuf,
    local_server: Option<LocalServerFiles>,
}

impl LauncherGuard {
    /// The turn's local test server files, when the turn may have one.
    pub fn local_server(&self) -> Option<&LocalServerFiles> {
        self.local_server.as_ref()
    }

    pub fn script_path(&self) -> &Path {
        &self.script_path
    }

    /// The turn's sandbox scratch folder, writable by confined commands. Claude Code must use
    /// it as `CLAUDE_CODE_TMPDIR`: every Bash call ends with `pwd -P >| <tmpdir>/claude-*-cwd`,
    /// and a write to the default `/tmp` is denied inside the sandbox, failing every command.
    pub fn scratch(&self) -> &Path {
        &self.scratch
    }

    pub fn failure_marker(&self) -> &Path {
        &self.failure_marker
    }

    pub fn failure_marker_id(&self) -> MarkerIdentity {
        self.failure_marker_id
    }

    pub fn seen_marker(&self) -> &Path {
        &self.seen_marker
    }

    pub fn seen_marker_id(&self) -> MarkerIdentity {
        self.seen_marker_id
    }

    pub fn seen_nonce(&self) -> &str {
        &self.seen_nonce
    }

    pub fn pgids_dir(&self) -> &Path {
        &self.pgids_dir
    }

    /// Terminates any active confined process groups recorded for this turn.
    pub fn terminate_active_pgids(&self) {
        terminate_active_pgids_in(&self.pgids_dir);
    }

    /// Returns a cloneable cleanup callback that terminates all active confined process groups
    /// for this turn (used when cancelling or killing the provider peer).
    pub fn pgid_cleanup_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        let dir = self.pgids_dir.clone();
        Arc::new(move || terminate_active_pgids_in(&dir))
    }
}

impl Drop for LauncherGuard {
    fn drop(&mut self) {
        self.terminate_active_pgids();
        let _ = std::fs::remove_file(&self.script_path);
        let _ = std::fs::remove_file(&self.config_path);
        let _ = std::fs::remove_file(&self.failure_marker);
        let _ = std::fs::remove_file(&self.seen_marker);
        let _ = std::fs::remove_dir_all(&self.pgids_dir);
        if let Some(files) = &self.local_server {
            // Tamma's own sandbox ticket files and marker, not an agent act.
            let _ = std::fs::remove_dir_all(&files.tickets_dir);
            let _ = std::fs::remove_file(&files.refused_marker);
        }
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
    /// The turn may run the confirmed test command with a local test server once the person
    /// allows it: the setting is on and the backend shares this computer's loopback.
    pub local_server: bool,
}

/// The first word of a value's debug form: an enum's variant name without its fields.
fn variant_name(debug: &str) -> String {
    debug
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn sandbox_profile(prepared: &PreparedTurnSandbox) -> serde_json::Value {
    let policy = &prepared.policy;
    serde_json::json!({
        "backend": variant_name(&format!("{:?}", prepared.receipt.backend())),
        "purpose": variant_name(&format!("{:?}", policy.purpose())),
        "network": variant_name(&format!("{:?}", policy.network())),
        "writes": ["run folder", "scratch folder"],
        "extraReadRoots": policy.read_roots().len() + prepared.read_only.len(),
        "writableFiles": policy.write_files().len(),
    })
}

#[derive(Debug, Default)]
struct ControllerInner {
    profile: Option<serde_json::Value>,
    attempt_gen: u64,
    prepared: Option<PreparedTurnSandbox>,
    receipt: Option<Confined>,
    failure_marker: Option<PathBuf>,
    failure_marker_id: Option<MarkerIdentity>,
    seen_marker: Option<PathBuf>,
    seen_marker_id: Option<MarkerIdentity>,
    seen_nonce: Option<String>,
    /// The armed turn's local test server files ([`TurnSandboxController::arm_local_server`]).
    local_server: Option<LocalServerFiles>,
    /// Tickets minted for approved requests, by request id, until the driver takes them: the
    /// command to send back (with the ticket in front) and the ticket's file.
    tickets: std::collections::HashMap<String, (String, PathBuf)>,
    /// Tickets the driver put in an approved command, by request id, until the call's act event
    /// asks whether the launcher spent it ([`TurnSandboxController::local_server_ticket_spent`]).
    handed: std::collections::HashMap<String, PathBuf>,
}

/// Shared per-turn confinement state between `ProviderHub`, the running driver, and `LiveTurn`'s
/// approval evaluator. Strictly fail-closed (`is_verified() == false`) unless a driver actively
/// holds an [`ActiveSandboxGuard`] with a verified [`Confined`] receipt, the provider binary has
/// proven it honors the sandbox wrapper via the per-turn handshake marker, and no failure latched.
#[derive(Debug, Default)]
pub struct TurnSandboxController {
    active: AtomicBool,
    wrapper_seen: AtomicBool,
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
        let mut inner = self.lock();
        inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
        self.active.store(false, Ordering::SeqCst);
        self.wrapper_seen.store(false, Ordering::SeqCst);
        inner.prepared = None;
        inner.receipt = None;
        inner.failure_marker = None;
        inner.failure_marker_id = None;
        inner.seen_marker = None;
        inner.seen_marker_id = None;
        inner.seen_nonce = None;
        inner.local_server = None;
        inner.tickets.clear();
        inner.handed.clear();
    }

    /// Hands a verified turn policy to the driver about to run. Does **not** set
    /// `sandbox_verified` until the driver calls [`Self::activate`] AND the live wrapper handshake
    /// confirms the provider binary actually routes shell execution through the wrapper.
    pub fn set_prepared(&self, prepared: PreparedTurnSandbox) {
        if self.latched_failed.load(Ordering::SeqCst) {
            return;
        }
        let profile = sandbox_profile(&prepared);
        let mut inner = self.lock();
        inner.profile = Some(profile);
        inner.prepared = Some(prepared);
    }

    /// What the turn's sandbox allows, for its act event: backend, purpose, network rule and
    /// counts of extra read roots and writable files. The run folder and scratch folder are
    /// named by role only; no path, environment value or secret.
    pub fn profile(&self) -> Option<serde_json::Value> {
        self.lock().profile.clone()
    }

    /// Takes the prepared turn sandbox for this dispatch, if any.
    pub fn take_prepared(&self) -> Option<PreparedTurnSandbox> {
        if self.latched_failed.load(Ordering::SeqCst) {
            return None;
        }
        self.lock().prepared.take()
    }

    /// Arms the turn's sandbox with `receipt`, `failure_marker` (and its expected `(dev, ino)`
    /// identity when known), and the per-turn wrapper-seen handshake `(seen_marker, seen_nonce)`
    /// until the returned guard drops. `is_verified()` stays `false` until `seen_marker` carries
    /// `seen_nonce`, proving the configured provider binary actually invokes the sandbox wrapper.
    pub fn activate(
        self: &Arc<Self>,
        receipt: Confined,
        failure_marker: PathBuf,
        failure_marker_id: Option<MarkerIdentity>,
        seen_marker: PathBuf,
        seen_marker_id: Option<MarkerIdentity>,
        seen_nonce: String,
    ) -> ActiveSandboxGuard {
        let verified_fail_id = match inspect_failure_marker(&failure_marker, failure_marker_id) {
            MarkerCheck::Clean(id) => Some(id),
            MarkerCheck::Tripped(_) => None,
        };
        let verified_seen_id = inspect_seen_marker_identity(&seen_marker, seen_marker_id);
        let mut inner = self.lock();
        inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
        self.wrapper_seen.store(false, Ordering::SeqCst);
        if !self.latched_failed.load(Ordering::SeqCst) {
            if let (Some(fail_id), Some(seen_id)) = (verified_fail_id, verified_seen_id) {
                inner.receipt = Some(receipt);
                inner.failure_marker = Some(failure_marker);
                inner.failure_marker_id = Some(fail_id);
                inner.seen_marker = Some(seen_marker);
                inner.seen_marker_id = Some(seen_id);
                inner.seen_nonce = Some(seen_nonce);
                self.active.store(true, Ordering::SeqCst);
            } else {
                self.latched_failed.store(true, Ordering::SeqCst);
                self.active.store(false, Ordering::SeqCst);
            }
        }
        drop(inner);
        ActiveSandboxGuard {
            controller: Arc::clone(self),
        }
    }

    /// Latches this turn permanently unverified (e.g. if a command failed confinement).
    pub fn latch_failed(&self) {
        let mut inner = self.lock();
        inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
        self.latched_failed.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        self.wrapper_seen.store(false, Ordering::SeqCst);
    }

    /// Checks whether the failure marker was populated, deleted, replaced, chmodded, or swapped
    /// with a non-regular file (e.g. symlink/FIFO), and latches `latched_failed` if so. Never
    /// opens or reads a rejected path by pathname.
    fn poll_failure_marker(&self) {
        let (marker, expected_id) = {
            let inner = self.lock();
            (inner.failure_marker.clone(), inner.failure_marker_id)
        };
        if let Some(path) = marker {
            if let MarkerCheck::Tripped(code) = inspect_failure_marker(&path, expected_id) {
                let mut inner = self.lock();
                inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
                if !self.latched_failed.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        code = code.as_str(),
                        "sandbox confinement failed during turn; latching sandbox_verified=false"
                    );
                }
                self.active.store(false, Ordering::SeqCst);
                self.wrapper_seen.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Captures `(attempt_gen, seen_marker, seen_marker_id, seen_nonce)` under the lock for a
    /// handshake poll.
    fn snapshot_seen_poll(&self) -> Option<(u64, PathBuf, Option<MarkerIdentity>, String)> {
        let inner = self.lock();
        if self.latched_failed.load(Ordering::SeqCst) || !self.active.load(Ordering::SeqCst) {
            return None;
        }
        match (&inner.seen_marker, &inner.seen_nonce) {
            (Some(p), Some(n)) if !n.is_empty() => Some((
                inner.attempt_gen,
                p.clone(),
                inner.seen_marker_id,
                n.clone(),
            )),
            _ => None,
        }
    }

    /// Commits a successful handshake poll only if `attempt_gen` still matches (preventing a
    /// concurrent reset/reactivation from caching a stale handshake result).
    fn commit_seen_poll(&self, captured_gen: u64) -> bool {
        let inner = self.lock();
        if inner.attempt_gen == captured_gen
            && self.active.load(Ordering::SeqCst)
            && !self.latched_failed.load(Ordering::SeqCst)
        {
            self.wrapper_seen.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Checks whether the per-turn wrapper-seen marker has been written with the exact expected
    /// nonce, proving the running provider binary invoked our sandbox wrapper for a confined
    /// command.
    fn poll_seen_marker(&self) -> bool {
        if self.wrapper_seen.load(Ordering::SeqCst) {
            return true;
        }
        let Some((captured_gen, path, expected_id, nonce)) = self.snapshot_seen_poll() else {
            return false;
        };
        if verify_seen_marker_file(&path, expected_id, &nonce) {
            self.commit_seen_poll(captured_gen)
        } else {
            false
        }
    }

    /// `true` only while a verified `Confined` sandbox wrapper is actively armed for the current
    /// dispatch, the provider binary has completed the live wrapper handshake, and no failure
    /// has latched.
    pub fn is_verified(&self) -> bool {
        self.poll_failure_marker();
        if self.latched_failed.load(Ordering::SeqCst) || !self.active.load(Ordering::SeqCst) {
            return false;
        }
        self.poll_seen_marker()
    }

    /// Arms the controller as a verified, handshaken sandbox, for tests that replay a run
    /// whose shell ran confined.
    #[cfg(test)]
    pub(crate) fn arm_verified_for_test(&self) {
        self.active.store(true, Ordering::SeqCst);
        self.wrapper_seen.store(true, Ordering::SeqCst);
    }

    /// Lets the armed turn give the confirmed test command a local test server (`files` from
    /// [`LauncherGuard::local_server`]). Cleared when the turn's sandbox guard drops.
    pub fn arm_local_server(&self, files: LocalServerFiles) {
        if self.active.load(Ordering::SeqCst) && !self.latched_failed.load(Ordering::SeqCst) {
            self.lock().local_server = Some(files);
        }
    }

    /// A verified, armed turn for tests of the approval side, which can't run a real wrapper.
    #[cfg(test)]
    pub(crate) fn arm_for_tests(&self, files: LocalServerFiles) {
        self.active.store(true, Ordering::SeqCst);
        self.wrapper_seen.store(true, Ordering::SeqCst);
        self.lock().local_server = Some(files);
    }

    /// Whether this turn may give the confirmed test command a local test server: its sandbox
    /// is verified and was prepared with [`LocalServerFiles`].
    pub fn local_server_armed(&self) -> bool {
        self.is_verified() && self.lock().local_server.is_some()
    }

    /// Whether the launcher saw the sandbox refuse a listen in this turn.
    pub fn listen_refused_seen(&self) -> bool {
        let marker = self
            .lock()
            .local_server
            .as_ref()
            .map(|f| f.refused_marker.clone());
        // Tamma creates the launchers folder owner-only: no one else can put a marker there.
        marker.is_some_and(|m| std::fs::symlink_metadata(&m).is_ok_and(|meta| meta.is_file()))
    }

    /// Writes a one-use ticket for `request_id`'s `command` (once; later calls keep the first).
    /// `false` when the turn has no local test server files or the ticket could not be written.
    pub fn mint_local_server_ticket(&self, request_id: &str, command: &str) -> bool {
        let mut inner = self.lock();
        if inner.tickets.contains_key(request_id) {
            return true;
        }
        let Some(dir) = inner.local_server.as_ref().map(|f| f.tickets_dir.clone()) else {
            return false;
        };
        let Ok(nonce) = random_hex(16) else {
            return false;
        };
        let path = dir.join(&nonce);
        if write_ticket(&path, &command_digest(command)).is_err() {
            return false;
        }
        inner.tickets.insert(
            request_id.to_owned(),
            (with_local_server_ticket(command, &nonce), path),
        );
        true
    }

    /// Takes `request_id`'s ticketed command, which the driver sends back in place of the
    /// approved one: the same command with its ticket in front. When the request was not
    /// allowed, the ticket is destroyed instead and `None` comes back.
    pub fn take_local_server_ticket(&self, request_id: &str, allowed: bool) -> Option<String> {
        let mut inner = self.lock();
        let (ticketed, path) = inner.tickets.remove(request_id)?;
        if allowed {
            inner.handed.insert(request_id.to_owned(), path);
            return Some(ticketed);
        }
        // Tamma's own sandbox ticket file, not an agent act: a refused request's ticket must
        // never work.
        let _ = std::fs::remove_file(path);
        None
    }

    /// Whether the launcher spent the ticket handed out for `request_id` (its file is gone),
    /// once: `None` when no ticket went out with that request. A spent ticket gave the command
    /// the allowance only when it was the ticket's command, run from the run root. Reads only.
    pub fn local_server_ticket_spent(&self, request_id: &str) -> Option<bool> {
        let path = self.lock().handed.remove(request_id)?;
        Some(std::fs::symlink_metadata(path).is_err())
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
        let mut inner = self.controller.lock();
        inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
        self.controller.active.store(false, Ordering::SeqCst);
        self.controller.wrapper_seen.store(false, Ordering::SeqCst);
        inner.receipt = None;
        inner.failure_marker = None;
        inner.failure_marker_id = None;
        inner.seen_marker = None;
        inner.seen_marker_id = None;
        inner.seen_nonce = None;
        inner.local_server = None;
        inner.tickets.clear();
        inner.handed.clear();
    }
}

/// The command an approved request runs with when it carries a local test server ticket:
/// the ticket in front of the confirmed test command, which is otherwise unchanged.
pub fn with_local_server_ticket(command: &str, ticket: &str) -> String {
    format!("{LOCAL_SERVER_TICKET_ENV}={ticket} {command}")
}

/// What a ticket holds: the SHA-256 (hex) of the one command it was minted for.
fn command_digest(command: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(command.as_bytes()))
}

/// Creates an owner-only ticket file holding `digest`; never replaces one.
fn write_ticket(path: &Path, digest: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    // Tamma's own sandbox ticket file, not an agent act: the act is the approved call
    // (`ACT.TOOL.*`, then `ACT.SANDBOX.LOOSENED`).
    opts.open(path)?.write_all(digest.as_bytes())
}

/// The text of the first `eval '…'` in a command line, up to its first `'`. Claude Code runs the
/// approved command as `eval '<command>'` and writes each `'` in it as `'"'"'`, so the agent's
/// own text can never hold a raw `eval '`: the first one is Claude Code's. A confirmed test
/// command has no quote ([`crate::approvals::ReadPolicy::confirmed_test_command`]), so a command
/// cut short at an embedded one simply fails its ticket's digest.
#[cfg(unix)]
fn evaluated(line: &str) -> Option<&str> {
    const OPEN: &str = "eval '";
    let rest = &line[line.find(OPEN)? + OPEN.len()..];
    rest.split('\'').next()
}

/// The ticket a command carries and the command it carries it for: Claude Code's evaluated
/// text must be exactly `TAMMA_LOCAL_SERVER_TICKET=<32 hex> <command>`.
#[cfg(unix)]
fn ticket_in(cmd_args: &[OsString]) -> Option<(String, String)> {
    let prefix = format!("{LOCAL_SERVER_TICKET_ENV}=");
    cmd_args.iter().find_map(|arg| {
        let text = evaluated(arg.to_str()?)?;
        let (hex, command) = text.strip_prefix(&prefix)?.split_at_checked(32)?;
        let command = command.strip_prefix(' ')?;
        hex.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            .then(|| (hex.to_owned(), command.to_owned()))
    })
}

/// Redeems the command's ticket: `true` once, for a fresh ticket Tamma wrote in this turn's
/// tickets folder for exactly this command. The file is claimed and removed whatever it holds,
/// so a ticket never works twice.
#[cfg(unix)]
fn redeem_ticket(files: &LocalServerFiles, cmd_args: &[OsString]) -> bool {
    static CLAIMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some((nonce, command)) = ticket_in(cmd_args) else {
        return false;
    };
    // Claiming is renaming the ticket to a name only this launcher uses: of two commands with
    // the same ticket, one rename wins. Not removing it: APFS lets two `unlink`s of one file
    // both succeed. Every check below reads the claimed file, which no one else can reach.
    // Tamma's own sandbox ticket file, not an agent act.
    let claimed = files.tickets_dir.join(format!(
        "{nonce}.{}.{}.spent",
        std::process::id(),
        CLAIMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if std::fs::rename(files.tickets_dir.join(nonce), &claimed).is_err() {
        return false;
    }
    // No owner check: Tamma creates the tickets folder owner-only, inside the owner-only
    // launchers folder, so only this user (or root, whom no check stops) can put a file there.
    let fresh = std::fs::symlink_metadata(&claimed).is_ok_and(|m| {
        m.is_file()
            && m.modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age <= LOCAL_SERVER_TICKET_TTL)
    });
    let for_this_command = fresh
        && std::fs::read(&claimed).is_ok_and(|held| held == command_digest(&command).as_bytes());
    // Tamma's own sandbox ticket file, not an agent act: the spent ticket, gone with the
    // turn's tickets folder if this fails.
    let _ = std::fs::remove_file(&claimed);
    for_this_command
}

/// The stderr forwarder ([`FORWARD_STDERR_FLAG`]): stdin to stderr unchanged; at the end, a
/// refused listen seen in it is recorded for Tamma (`refused_marker`) and told to the agent.
#[cfg(unix)]
fn forward_stderr(refused_marker: &Path) -> i32 {
    use std::io::{Read, Write};
    let mut refusal = ListenRefusal::default();
    let mut input = std::io::stdin().lock();
    let mut sink = std::io::stderr().lock();
    let mut buf = [0u8; 4096];
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                refusal.feed(&buf[..n]);
                let _ = sink.write_all(&buf[..n]);
                let _ = sink.flush();
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if !refusal.finish() {
        return 0;
    }
    // Tamma asks the person on the next run of the confirmed test command.
    let _ = write_private_file_atomic(refused_marker, b"1", 0o600);
    let _ = writeln!(sink, "{LOCAL_SERVER_REFUSED_NOTE}");
    FORWARD_SAW_REFUSAL
}

/// Spots a listen or bind the sandbox refused, in a command's output, one line at a time.
/// Node: `listen EPERM: operation not permitted`; Go: `bind: operation not permitted`;
/// Python: a `PermissionError: [Errno 1] Operation not permitted` with no path after it.
#[cfg(unix)]
#[derive(Debug, Default)]
struct ListenRefusal {
    line: Vec<u8>,
    seen: bool,
}

#[cfg(unix)]
impl ListenRefusal {
    const MAX_LINE: usize = 4096;

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                self.end_line();
            } else if self.line.len() < Self::MAX_LINE {
                self.line.push(b);
            }
        }
    }

    fn end_line(&mut self) {
        let line = String::from_utf8_lossy(&self.line);
        let line = line.trim_end_matches('\r');
        self.seen |= line.contains("listen EPERM")
            || line.contains("bind EPERM")
            || line.contains("bind: operation not permitted")
            || line.contains("listen: operation not permitted")
            || line.ends_with("[Errno 1] Operation not permitted");
        self.line.clear();
    }

    fn finish(mut self) -> bool {
        self.end_line();
        self.seen
    }
}

enum MarkerCheck {
    Clean(MarkerIdentity),
    Tripped(String),
}

/// Opens `path` with `O_RDONLY | O_NOFOLLOW | O_NONBLOCK`, verifies via `fstat` that it is an
/// owner-only (`0o600`) regular file with matching `(dev, ino)` (when `expected_id` is given),
/// and reads any failure code strictly from that verified fd. Never blocks on a FIFO and never
/// reads a rejected file by pathname.
fn inspect_failure_marker(path: &Path, expected_id: Option<MarkerIdentity>) -> MarkerCheck {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    let Ok(mut file) = opts.open(path) else {
        return MarkerCheck::Tripped("sandbox.marker_unusable".to_owned());
    };
    let Ok(meta) = file.metadata() else {
        return MarkerCheck::Tripped("sandbox.marker_unusable".to_owned());
    };
    if !meta.is_file() || !owned_by_current_user(&meta) || !is_exact_mode_0600(&meta) {
        return MarkerCheck::Tripped("sandbox.marker_tampered".to_owned());
    }
    let id = marker_identity(&meta);
    if expected_id.is_some_and(|expected| expected != id) {
        return MarkerCheck::Tripped("sandbox.marker_replaced".to_owned());
    }
    if meta.len() == 0 {
        return MarkerCheck::Clean(id);
    }
    let mut buf = String::new();
    let _ = std::io::Read::take(&mut file, 256).read_to_string(&mut buf);
    let code = buf.trim();
    MarkerCheck::Tripped(if code.is_empty() {
        "sandbox.marker_unusable".to_owned()
    } else {
        code.to_owned()
    })
}

/// Verifies that the pre-created `seen_marker` exists, is a regular `0o600` file owned by the
/// current user, and matches `expected_id` when given. Returns its verified [`MarkerIdentity`].
fn inspect_seen_marker_identity(
    path: &Path,
    expected_id: Option<MarkerIdentity>,
) -> Option<MarkerIdentity> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !owned_by_current_user(&meta) || !is_exact_mode_0600(&meta) {
        return None;
    }
    let id = marker_identity(&meta);
    if expected_id.is_some_and(|expected| expected != id) {
        return None;
    }
    Some(id)
}

fn verify_seen_marker_file(
    path: &Path,
    expected_id: Option<MarkerIdentity>,
    expected_nonce: &str,
) -> bool {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    let Ok(mut file) = opts.open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || !owned_by_current_user(&meta) || !is_exact_mode_0600(&meta) {
        return false;
    }
    if expected_id.is_some_and(|expected| expected != marker_identity(&meta)) {
        return false;
    }
    let mut contents = String::new();
    if std::io::Read::take(&mut file, 256)
        .read_to_string(&mut contents)
        .is_err()
    {
        return false;
    }
    constant_time_eq(contents.trim(), expected_nonce)
}

/// Opens the pre-created `seen_marker` with `O_WRONLY | O_NOFOLLOW | O_NONBLOCK`, verifies via
/// `fstat` that it is the exact `0o600` regular file owned by us matching `expected_id`, and
/// writes `nonce` in place (preserving `(dev, ino)`). If already non-empty from a prior command
/// in this turn, leaves it intact so concurrent reads never see a truncated file.
#[cfg(unix)]
fn write_verified_seen_marker(
    path: &Path,
    expected_id: MarkerIdentity,
    nonce: &str,
) -> Result<(), Unavailable> {
    use nix::fcntl::OFlag;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .map_err(|_| Unavailable::StateDir)?;
    let meta = file.metadata().map_err(|_| Unavailable::StateDir)?;
    if !meta.is_file()
        || !owned_by_current_user(&meta)
        || !is_exact_mode_0600(&meta)
        || marker_identity(&meta) != expected_id
    {
        return Err(Unavailable::StateDir);
    }
    if meta.len() == 0 {
        file.write_all(nonce.as_bytes())
            .map_err(|_| Unavailable::StateDir)?;
        file.sync_all().map_err(|_| Unavailable::StateDir)?;
    }
    Ok(())
}

#[cfg(unix)]
fn is_exact_mode_0600(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    (meta.permissions().mode() & 0o7777) == 0o600
}

#[cfg(not(unix))]
fn is_exact_mode_0600(_meta: &std::fs::Metadata) -> bool {
    true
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
    failure_marker_id: MarkerIdentity,
    seen_marker: PathBuf,
    seen_marker_id: MarkerIdentity,
    seen_nonce: String,
    pgids_dir: PathBuf,
    #[serde(default)]
    mcp_bypass: Option<McpBypass>,
    #[serde(default)]
    local_server: Option<LocalServerFiles>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(not(unix), allow(dead_code))]
struct ActivePgidRecord {
    pgid: u32,
    uid: u32,
    ppid: u32,
    start_token: String,
    wrapper_pid: u32,
    #[serde(default)]
    wrapper_start_token: Option<String>,
}

/// Entry point for
/// `tammad tamma-sandbox-exec --config <file> --failure-marker <file> --failure-marker-dev <dev> --failure-marker-ino <ino> -- <cmd...>`.
pub fn exec_main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    exec_main_with(&args)
}

/// Testable entry point taking `argv[1..]`.
pub fn exec_main_with(args: &[OsString]) -> i32 {
    #[cfg(unix)]
    if let [marker, flag, refused_marker] = args {
        if marker == EXEC_MARKER && flag == FORWARD_STDERR_FLAG {
            return forward_stderr(Path::new(refused_marker));
        }
    }
    let parsed = match parse_exec_args(args) {
        Ok(p) => p,
        Err((maybe_marker, maybe_id)) => {
            if let Some(marker) = maybe_marker {
                if let Ok(mut f) = open_failure_marker(&marker, maybe_id) {
                    record_failure(&mut f, "sandbox.usage");
                }
            }
            return tamma_sandbox::probe::EXIT_USAGE;
        }
    };

    // Open and verify the pre-created failure marker channel (including exact `(dev, ino)` on
    // Unix) BEFORE reading config or running anything so we fail closed if tampered/unusable.
    let Ok(mut marker_file) = open_failure_marker(&parsed.failure_marker, parsed.failure_marker_id)
    else {
        eprintln!("tamma-sandbox: failure marker channel unavailable");
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    };

    let Ok(bytes) = std::fs::read(&parsed.config_path) else {
        record_failure(&mut marker_file, "sandbox.config_missing");
        eprintln!("tamma-sandbox: launcher config missing");
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    };
    let Ok(cfg) = serde_json::from_slice::<LauncherConfig>(&bytes) else {
        record_failure(&mut marker_file, "sandbox.config_invalid");
        eprintln!("tamma-sandbox: launcher config invalid");
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    };
    if cfg.failure_marker != parsed.failure_marker
        || parsed
            .failure_marker_id
            .is_some_and(|cli_id| cfg.failure_marker_id != cli_id)
    {
        record_failure(&mut marker_file, "sandbox.config_mismatch");
        eprintln!("tamma-sandbox: failure marker identity mismatch");
        return tamma_sandbox::probe::EXIT_CHECK_FAILED;
    }

    if let Some(bypass) = &cfg.mcp_bypass {
        if should_bypass_mcp(&parsed.cmd_args, bypass) {
            // Deliberately do NOT write `seen_marker` on MCP bypass: only a real confined shell
            // command proves the provider binary honors `CLAUDE_CODE_SHELL_PREFIX`.
            drop(marker_file);
            return exec_mcp_bypass(bypass);
        }
    }

    match run_confined(&cfg, &parsed.cmd_args) {
        Ok(code) => code,
        Err(unavail) => {
            record_failure(&mut marker_file, unavail.code());
            eprintln!("tamma-sandbox: command refused ({})", unavail.code());
            tamma_sandbox::probe::EXIT_CHECK_FAILED
        }
    }
}

struct ParsedExecArgs {
    config_path: PathBuf,
    failure_marker: PathBuf,
    failure_marker_id: Option<MarkerIdentity>,
    cmd_args: Vec<OsString>,
}

type ParseExecErr = (Option<PathBuf>, Option<MarkerIdentity>);

/// Parses `tamma-sandbox-exec --config <abs> --failure-marker <abs> [--failure-marker-dev <u64> --failure-marker-ino <u64>] -- <cmd...>`.
/// On Unix, `--failure-marker-dev` and `--failure-marker-ino` are required so `open_failure_marker`
/// enforces exact `(dev, ino)` identity before reading config JSON.
fn parse_exec_args(args: &[OsString]) -> Result<ParsedExecArgs, ParseExecErr> {
    let mut it = args.iter();
    if it.next().is_none_or(|a| a != EXEC_MARKER) {
        return Err((None, None));
    }
    let mut config_path: Option<PathBuf> = None;
    let mut failure_marker: Option<PathBuf> = None;
    let mut fail_dev: Option<u64> = None;
    let mut fail_ino: Option<u64> = None;
    let mut saw_sep = false;

    let current_id = |dev: Option<u64>, ino: Option<u64>| -> Option<MarkerIdentity> {
        #[cfg(unix)]
        {
            Some(MarkerIdentity {
                dev: dev?,
                ino: ino?,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (dev, ino);
            Some(MarkerIdentity {})
        }
    };

    while let Some(arg) = it.next() {
        if arg == "--" {
            saw_sep = true;
            break;
        } else if arg == "--config" {
            let Some(val) = it.next() else {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            };
            let p = PathBuf::from(val);
            if !p.is_absolute() || config_path.is_some() {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            }
            config_path = Some(p);
        } else if arg == "--failure-marker" {
            let Some(val) = it.next() else {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            };
            let p = PathBuf::from(val);
            if !p.is_absolute() || failure_marker.is_some() {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            }
            failure_marker = Some(p);
        } else if arg == "--failure-marker-dev" {
            let Some(val) = it.next().and_then(|v| v.to_str()?.parse::<u64>().ok()) else {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            };
            if fail_dev.is_some() {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            }
            fail_dev = Some(val);
        } else if arg == "--failure-marker-ino" {
            let Some(val) = it.next().and_then(|v| v.to_str()?.parse::<u64>().ok()) else {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            };
            if fail_ino.is_some() {
                return Err((failure_marker, current_id(fail_dev, fail_ino)));
            }
            fail_ino = Some(val);
        } else {
            return Err((failure_marker, current_id(fail_dev, fail_ino)));
        }
    }
    let marker_id = current_id(fail_dev, fail_ino);
    if !saw_sep {
        return Err((failure_marker, marker_id));
    }
    let cmd_args: Vec<OsString> = it.cloned().collect();
    if cmd_args.is_empty() {
        return Err((failure_marker, marker_id));
    }
    #[cfg(unix)]
    if marker_id.is_none() {
        return Err((failure_marker, None));
    }
    match (config_path, failure_marker) {
        (Some(config_path), Some(failure_marker)) => Ok(ParsedExecArgs {
            config_path,
            failure_marker,
            failure_marker_id: marker_id,
            cmd_args,
        }),
        (_, marker) => Err((marker, marker_id)),
    }
}

/// Opens the pre-created owner-only (`0o600`) failure marker file for writing without following
/// symlinks or blocking on a FIFO, verifying via `fstat` that it is a regular `0o600` file owned
/// by the current user and matching `expected_id` (`(dev, ino)` on Unix).
fn open_failure_marker(
    path: &Path,
    expected_id: Option<MarkerIdentity>,
) -> Result<std::fs::File, ()> {
    #[cfg(unix)]
    let expected_id = expected_id.ok_or(())?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    let file = opts.open(path).map_err(|_| ())?;
    let meta = file.metadata().map_err(|_| ())?;
    if !meta.is_file() || !owned_by_current_user(&meta) || !is_exact_mode_0600(&meta) {
        return Err(());
    }
    #[cfg(unix)]
    if marker_identity(&meta) != expected_id {
        return Err(());
    }
    #[cfg(not(unix))]
    let _ = expected_id;
    Ok(file)
}

fn record_failure(file: &mut std::fs::File, code: &str) {
    let _ = file.set_len(0);
    let _ = file.write_all(code.as_bytes());
    let _ = file.sync_all();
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
    let mut cmd = tamma_core::process::Cmd::new(&bypass.program);
    cmd.args(&bypass.args).env_remove(MCP_BYPASS_TOKEN_ENV);
    #[cfg(unix)]
    {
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

/// Shell for a command the provider passed as one string (Claude Code's
/// `CLAUDE_CODE_SHELL_PREFIX` always does). The string is written for the person's zsh or bash:
/// it starts with `source <shell snapshot> 2>/dev/null || true`. POSIX `sh` (macOS `/bin/sh` is
/// bash in POSIX mode) treats a failing `source` as fatal and exits 1 before `|| true` runs, and
/// the snapshot under the real home is unreadable inside the sandbox, so every command died
/// silently. Use the person's zsh/bash from a system folder the sandbox can read, else
/// `/bin/bash`; POSIX `sh` only as a last resort. A zsh elsewhere (e.g. Homebrew) maps to the
/// system zsh, since the command string is zsh-flavoured.
#[cfg_attr(not(unix), allow(dead_code))]
fn single_command_shell(shell_env: Option<&std::ffi::OsStr>) -> PathBuf {
    use std::path::Component;
    let usable = |p: &Path| {
        // `starts_with` compares components without resolving `..`: `/bin/../tmp/zsh` would pass.
        let plain = p.is_absolute()
            && p.components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        let system = p.starts_with("/bin") || p.starts_with("/usr/bin");
        let name_ok = matches!(p.file_name().and_then(|n| n.to_str()), Some("zsh" | "bash"));
        plain && system && name_ok && p.is_file()
    };
    let wanted = shell_env.map(Path::new);
    if let Some(p) = wanted {
        if usable(p) {
            return p.to_path_buf();
        }
    }
    let prefers_zsh = wanted
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == "zsh");
    let order: [&str; 4] = if prefers_zsh {
        ["/bin/zsh", "/usr/bin/zsh", "/bin/bash", "/usr/bin/bash"]
    } else {
        ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/usr/bin/zsh"]
    };
    for candidate in order {
        let p = Path::new(candidate);
        if usable(p) {
            return p.to_path_buf();
        }
    }
    PathBuf::from("/bin/sh")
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
        let cwd = std::env::current_dir()
            .ok()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .ok_or(Unavailable::ProgramRejected)?;
        // A ticket counts only from the run folder itself, where the confirmed test command
        // was approved (in a subfolder it could run a `package.json` the agent wrote there).
        let granted = cfg
            .local_server
            .as_ref()
            .is_some_and(|files| redeem_ticket(files, cmd_args))
            && std::fs::canonicalize(&cfg.run_root).is_ok_and(|root| root == cwd);
        if granted {
            builder = builder.local_test_server();
        }
        let policy = builder.build().map_err(|_| Unavailable::PolicyInvalid)?;
        // Only a turn that could get the allowance watches for a refused listen.
        let watch = (!granted).then_some(cfg.local_server.as_ref()).flatten();

        let (program, args): (PathBuf, Vec<OsString>) = if cmd_args.len() == 1 {
            (
                single_command_shell(std::env::var_os("SHELL").as_deref()),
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

        if !(cwd.starts_with(policy.run_root()) || cwd.starts_with(policy.scratch())) {
            return Err(Unavailable::ProgramRejected);
        }

        let mut cmd = sandbox.command(&policy, &program, args)?;
        cmd.current_dir(&cwd);
        cmd.stdin(Stdio::inherit());
        // A watched command's stderr goes through the forwarder (spawned below, in this
        // launcher's process group); otherwise it is the launcher's own.
        let forward = match watch {
            Some(files) => {
                let (reader, writer) = std::io::pipe().map_err(|_| Unavailable::SpawnFailed)?;
                cmd.stderr(writer.into());
                Some((reader, files))
            }
            None => {
                cmd.stderr(Stdio::inherit());
                None
            }
        };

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

        // Put the launcher itself in its own dedicated process group and synchronously register
        // its PGID BEFORE spawning the confined child. The confined child inherits this
        // already-registered process group (`inherit_process_group(true)`), eliminating any
        // fork-to-registration gap so turn teardown can never orphan a confined process.
        let self_pid = std::process::id();
        let _ = nix::unistd::setpgid(nix::unistd::Pid::from_raw(0), nix::unistd::Pid::from_raw(0));
        let wrapper_pgid =
            u32::try_from(nix::unistd::getpgrp().as_raw()).map_err(|_| Unavailable::StateDir)?;
        if wrapper_pgid != self_pid {
            return Err(Unavailable::StateDir);
        }
        let _wrapper_pgid_guard = register_active_pgid(&cfg.pgids_dir, wrapper_pgid)?;
        cmd.inherit_process_group(true);

        let forwarder = match forward {
            Some((reader, files)) => Some(
                // Tamma's own stderr forwarder: the command it forwards for is the agent's act.
                tamma_core::process::Cmd::new(&cfg.probe)
                    .arg(EXEC_MARKER)
                    .arg(FORWARD_STDERR_FLAG)
                    .arg(&files.refused_marker)
                    .stdin(reader)
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .map_err(|_| Unavailable::SpawnFailed)?,
            ),
            None => None,
        };
        // The pipe's write end went into `cmd`, which spawning consumes: once the command and
        // anything it left running close their stderr, the forwarder sees its end.
        let mut verified = cmd.spawn()?;
        let _receipt = verified.receipt();
        // Record the per-turn wrapper-seen handshake into the pre-created `(dev, ino)`-verified
        // marker AFTER `tamma-sandbox` has confirmed confinement. If the handshake channel was
        // tampered with, immediately kill and reap the confined child before failing closed.
        if let Err(e) =
            write_verified_seen_marker(&cfg.seen_marker, cfg.seen_marker_id, &cfg.seen_nonce)
        {
            let _ = verified.child().kill();
            let _ = verified.child().wait();
            return Err(e);
        }
        let mut stdout_refusal = ListenRefusal::default();
        let mut out = std::io::stdout().lock();
        let mut buf = [0u8; 4096];
        loop {
            match verified.stdout().read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if watch.is_some() {
                        stdout_refusal.feed(&buf[..n]);
                    }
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
        // A short wait for the forwarder; never for a background child that outlives the
        // command and still holds its stderr.
        let forwarder_saw = forwarder.and_then(|mut f| {
            let until = std::time::Instant::now() + FORWARD_DRAIN;
            loop {
                match f.try_wait() {
                    Ok(Some(status)) => return Some(status.code() == Some(FORWARD_SAW_REFUSAL)),
                    Ok(None) if std::time::Instant::now() < until => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    _ => return None,
                }
            }
        });
        if let Some(files) = watch {
            if stdout_refusal.finish() && forwarder_saw != Some(true) {
                // Tamma asks the person on the next run of the confirmed test command.
                let _ = write_private_file_atomic(&files.refused_marker, b"1", 0o600);
                eprintln!("{LOCAL_SERVER_REFUSED_NOTE}");
            }
        }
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
fn owned_by_current_user(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == nix::unistd::geteuid().as_raw()
}

#[cfg(not(unix))]
fn owned_by_current_user(_meta: &std::fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
struct ActivePgidGuard {
    path: PathBuf,
    pgid: u32,
}

#[cfg(unix)]
impl Drop for ActivePgidGuard {
    fn drop(&mut self) {
        // Only remove the process-group record once no other process besides this exiting
        // launcher remains in `self.pgid`. If background descendants (e.g. `sleep 60 &`) outlived
        // the confined command, keep the record so turn teardown sweeps them.
        if !group_has_other_member(self.pgid, std::process::id()) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Returns `true` if any process other than `self_pid` still belongs to process group `pgid`
/// (or fail-safe `true` if inspection fails so teardown still sweeps the group).
#[cfg(target_os = "linux")]
fn group_has_other_member(pgid: u32, self_pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        if let ProcessIdentityLookup::Found {
            pgid: proc_pgid, ..
        } = process_identity(pid)
        {
            if proc_pgid == pgid {
                return true;
            }
        }
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn group_has_other_member(pgid: u32, self_pid: u32) -> bool {
    let Ok(child) = tamma_core::process::Cmd::new("/bin/ps")
        .args(["-g", &pgid.to_string(), "-o", "pid="])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return true;
    };
    let ps_pid = child.id();
    let Ok(out) = child.wait_with_output() else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.parse::<u32>() {
            Ok(pid) if pid == self_pid || pid == ps_pid => {}
            _ => return true,
        }
    }
    false
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProcessIdentityLookup {
    Found {
        uid: u32,
        pgid: u32,
        ppid: u32,
        start_token: String,
    },
    /// Confirmed by the OS kernel (`ESRCH` / missing `/proc/<pid>`) that no process with `pid`
    /// currently exists.
    NotFound,
    /// Lookup itself failed (e.g., spawn/parse error while process still exists). Fail safe.
    Error,
}

#[cfg(unix)]
fn register_active_pgid(pgids_dir: &Path, pgid: u32) -> Result<ActivePgidGuard, Unavailable> {
    let my_uid = nix::unistd::geteuid().as_raw();
    let wrapper_pid = std::process::id();
    let ProcessIdentityLookup::Found {
        uid,
        pgid: current_pgid,
        ppid,
        start_token,
    } = process_identity(pgid)
    else {
        return Err(Unavailable::StateDir);
    };
    if uid != my_uid || current_pgid != pgid || start_token.is_empty() {
        return Err(Unavailable::StateDir);
    }
    let wrapper_start_token = match process_identity(wrapper_pid) {
        ProcessIdentityLookup::Found { start_token, .. } => Some(start_token),
        _ => None,
    };
    let rec = ActivePgidRecord {
        pgid,
        uid: my_uid,
        ppid,
        start_token,
        wrapper_pid,
        wrapper_start_token,
    };
    let bytes = serde_json::to_vec(&rec).map_err(|_| Unavailable::StateDir)?;
    let path = pgids_dir.join(format!("pgid-{pgid}.json"));
    write_private_file_atomic(&path, &bytes, 0o600)?;
    Ok(ActivePgidGuard { path, pgid })
}

#[cfg(unix)]
fn pgid_matches_record(rec: &ActivePgidRecord, my_uid: u32) -> bool {
    pgid_matches_with_lookup(rec, my_uid, process_identity(rec.pgid))
}

#[cfg(unix)]
fn pgid_matches_with_lookup(
    rec: &ActivePgidRecord,
    my_uid: u32,
    lookup: ProcessIdentityLookup,
) -> bool {
    if rec.uid != my_uid || rec.pgid <= 1 || rec.start_token.is_empty() {
        return false;
    }
    let Ok(pgid_i32) = i32::try_from(rec.pgid) else {
        return false;
    };
    match lookup {
        ProcessIdentityLookup::Found {
            uid,
            pgid: current_pgid,
            ppid: current_ppid,
            start_token: current_start,
        } => {
            if uid != my_uid || current_pgid != rec.pgid || current_start != rec.start_token {
                return false;
            }
            if current_ppid == rec.ppid {
                return true;
            }
            // A confined child whose wrapper already exited is reparented to init (PID 1). Only
            // allow `ppid == 1` when the original parent is confirmed absent (`NotFound`).
            current_ppid == 1
                && matches!(process_identity(rec.ppid), ProcessIdentityLookup::NotFound)
        }
        ProcessIdentityLookup::NotFound => {
            // Leader is kernel-confirmed absent (`ESRCH`); a live process group with no leader PID
            // cannot have been recycled to a new process group. Verify the group still exists and
            // every member is owned by our UID.
            nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid_i32), None).is_ok()
                && group_owned_by_uid(rec.pgid, my_uid)
        }
        // Lookup tool failed (non-ESRCH): fail safe and NEVER signal an unverified PGID.
        ProcessIdentityLookup::Error => false,
    }
}

#[cfg(not(unix))]
fn terminate_active_pgids_in(_pgids_dir: &Path) {}

#[cfg(unix)]
fn terminate_active_pgids_in(pgids_dir: &Path) {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;

    let Ok(dir_meta) = std::fs::symlink_metadata(pgids_dir) else {
        return;
    };
    if !dir_meta.is_dir() || dir_meta.file_type().is_symlink() || !owned_by_current_user(&dir_meta)
    {
        return;
    }
    let Ok(entries) = std::fs::read_dir(pgids_dir) else {
        return;
    };
    let my_uid = nix::unistd::geteuid().as_raw();
    let my_pid = std::process::id();
    let my_pgid = nix::unistd::getpgrp().as_raw();

    struct PendingKill {
        pgid: i32,
        rec: ActivePgidRecord,
        path: PathBuf,
        alive: bool,
    }

    let mut targets: Vec<PendingKill> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() || !owned_by_current_user(&meta) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(rec) = serde_json::from_slice::<ActivePgidRecord>(&bytes) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if rec.uid != my_uid || rec.pgid <= 1 || rec.pgid == my_pid || rec.start_token.is_empty() {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let Ok(pgid_i32) = i32::try_from(rec.pgid) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if pgid_i32 == my_pgid {
            let _ = std::fs::remove_file(&path);
            continue;
        }

        // Verify ownership and kernel start token before signaling to avoid killing a recycled PID.
        if pgid_matches_record(&rec, my_uid) {
            let _ = killpg(Pid::from_raw(pgid_i32), Signal::SIGTERM);
            targets.push(PendingKill {
                pgid: pgid_i32,
                rec,
                path,
                alive: true,
            });
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }

    if targets.is_empty() {
        return;
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        for t in &mut targets {
            if t.alive && killpg(Pid::from_raw(t.pgid), None).is_err() {
                t.alive = false;
            }
        }
        if targets.iter().all(|t| !t.alive) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    for t in targets {
        // Re-verify UID + kernel start token immediately before SIGKILL so a PGID that exited
        // and was recycled during the grace period is never signaled.
        if t.alive
            && killpg(Pid::from_raw(t.pgid), None).is_ok()
            && pgid_matches_record(&t.rec, my_uid)
        {
            let _ = killpg(Pid::from_raw(t.pgid), Signal::SIGKILL);
        }
        let _ = std::fs::remove_file(t.path);
    }
}

/// Returns kernel-sourced `(uid, pgid, ppid, start_token)` for `pid`, distinguishing confirmed
/// absence (`NotFound` / `ESRCH`) from lookup failure (`Error`).
#[cfg(target_os = "linux")]
fn process_identity(pid: u32) -> ProcessIdentityLookup {
    use std::os::unix::fs::MetadataExt;
    let uid = match std::fs::symlink_metadata(format!("/proc/{pid}")) {
        Ok(m) => m.uid(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProcessIdentityLookup::NotFound;
        }
        Err(_) => return ProcessIdentityLookup::Error,
    };
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ProcessIdentityLookup::NotFound;
        }
        Err(_) => return ProcessIdentityLookup::Error,
    };
    let Some((_, after_comm)) = stat.rsplit_once(')') else {
        return ProcessIdentityLookup::Error;
    };
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // After `comm)`, field 0 is state, 1 is ppid, 2 is pgrp, ..., 19 is starttime (clock ticks).
    let (Some(ppid), Some(pgid), Some(starttime)) = (
        fields.get(1).and_then(|s| s.parse::<u32>().ok()),
        fields.get(2).and_then(|s| s.parse::<u32>().ok()),
        fields.get(19).map(|s| (*s).to_owned()),
    ) else {
        return ProcessIdentityLookup::Error;
    };
    if starttime.is_empty() {
        return ProcessIdentityLookup::Error;
    }
    ProcessIdentityLookup::Found {
        uid,
        pgid,
        ppid,
        start_token: starttime,
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_identity(pid: u32) -> ProcessIdentityLookup {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return ProcessIdentityLookup::Error;
    };
    if matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid_i32), None),
        Err(nix::errno::Errno::ESRCH)
    ) {
        return ProcessIdentityLookup::NotFound;
    }
    let Ok(out) = tamma_core::process::Cmd::new("/bin/ps")
        .args(["-o", "uid=,pgid=,ppid=,lstart=", "-p", &pid.to_string()])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
    else {
        return ProcessIdentityLookup::Error;
    };
    let confirm_absent_or_err = || {
        if matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid_i32), None),
            Err(nix::errno::Errno::ESRCH)
        ) {
            ProcessIdentityLookup::NotFound
        } else {
            ProcessIdentityLookup::Error
        }
    };
    if !out.status.success() {
        return confirm_absent_or_err();
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return confirm_absent_or_err();
    }
    let mut parts = trimmed.split_whitespace();
    let (Some(uid), Some(pgid), Some(ppid)) = (
        parts.next().and_then(|s| s.parse::<u32>().ok()),
        parts.next().and_then(|s| s.parse::<u32>().ok()),
        parts.next().and_then(|s| s.parse::<u32>().ok()),
    ) else {
        return ProcessIdentityLookup::Error;
    };
    let lstart: Vec<&str> = parts.collect();
    if lstart.is_empty() {
        return ProcessIdentityLookup::Error;
    }
    ProcessIdentityLookup::Found {
        uid,
        pgid,
        ppid,
        start_token: lstart.join(" "),
    }
}

/// Returns `true` iff at least one process belongs to process group `pgid` and every member is
/// owned by `expected_uid`.
#[cfg(target_os = "linux")]
fn group_owned_by_uid(pgid: u32, expected_uid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    let mut saw_member = false;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if let ProcessIdentityLookup::Found {
            uid,
            pgid: proc_pgid,
            ..
        } = process_identity(pid)
        {
            if proc_pgid == pgid {
                if uid != expected_uid {
                    return false;
                }
                saw_member = true;
            }
        }
    }
    saw_member
}

#[cfg(all(unix, not(target_os = "linux")))]
fn group_owned_by_uid(pgid: u32, expected_uid: u32) -> bool {
    let Ok(out) = tamma_core::process::Cmd::new("/bin/ps")
        .args(["-g", &pgid.to_string(), "-o", "uid="])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut saw_member = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(uid) = trimmed.parse::<u32>() else {
            return false;
        };
        if uid != expected_uid {
            return false;
        }
        saw_member = true;
    }
    saw_member
}

#[cfg(unix)]
fn write_private_file_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Unavailable> {
    let parent = path.parent().ok_or(Unavailable::StateDir)?;
    let tmp = parent.join(format!(".tmp-{}", random_hex(12)?));
    if let Err(e) = write_private_file(&tmp, bytes, mode) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Unavailable::StateDir);
    }
    Ok(())
}

#[cfg(unix)]
fn write_private_file(
    path: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<std::fs::Metadata, Unavailable> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|_| Unavailable::StateDir)?;
    f.write_all(bytes).map_err(|_| Unavailable::StateDir)?;
    f.sync_all().map_err(|_| Unavailable::StateDir)?;
    f.metadata().map_err(|_| Unavailable::StateDir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn single_string_commands_never_run_under_posix_sh_when_a_full_shell_exists() {
        use std::ffi::OsStr;
        let fallback = single_command_shell(None);
        if Path::new("/bin/bash").is_file() || Path::new("/bin/zsh").is_file() {
            assert_ne!(fallback, Path::new("/bin/sh"));
        }
        if Path::new("/bin/zsh").is_file() {
            assert_eq!(
                single_command_shell(Some(OsStr::new("/bin/zsh"))),
                Path::new("/bin/zsh")
            );
        }
        // Shells outside system folders may be unreadable in the sandbox; unknown shells may
        // not understand the provider's zsh/bash command string.
        for other in ["/bin/fish", "/bin/sh", "", "/bin/../tmp/bash"] {
            assert_eq!(
                single_command_shell(Some(OsStr::new(other))),
                fallback,
                "{other}"
            );
        }
        // A zsh outside system folders still gets a zsh: the command string is zsh-flavoured.
        if Path::new("/bin/zsh").is_file() {
            for zsh in ["/opt/homebrew/bin/zsh", "zsh", "/bin/../tmp/zsh"] {
                assert_eq!(
                    single_command_shell(Some(OsStr::new(zsh))),
                    Path::new("/bin/zsh"),
                    "{zsh}"
                );
            }
        }
    }

    #[test]
    fn parse_exec_args_validates_shape() {
        let abs = if cfg!(windows) {
            r"C:\state\cfg.json"
        } else {
            "/state/cfg.json"
        };
        let fail_abs = if cfg!(windows) {
            r"C:\state\cfg.failed"
        } else {
            "/state/cfg.failed"
        };
        let good: Vec<OsString> = [
            EXEC_MARKER,
            "--config",
            abs,
            "--failure-marker",
            fail_abs,
            "--failure-marker-dev",
            "42",
            "--failure-marker-ino",
            "99",
            "--",
            "echo hi",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let parsed = parse_exec_args(&good).expect("valid args");
        assert_eq!(parsed.config_path, PathBuf::from(abs));
        assert_eq!(parsed.failure_marker, PathBuf::from(fail_abs));
        assert_eq!(parsed.cmd_args, vec![OsString::from("echo hi")]);

        // Missing --failure-marker is rejected.
        let no_marker: Vec<OsString> = [EXEC_MARKER, "--config", abs, "--", "echo hi"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert!(parse_exec_args(&no_marker).is_err());

        // On Unix, missing --failure-marker-dev / --failure-marker-ino is rejected.
        #[cfg(unix)]
        {
            let no_id: Vec<OsString> = [
                EXEC_MARKER,
                "--config",
                abs,
                "--failure-marker",
                fail_abs,
                "--",
                "echo hi",
            ]
            .into_iter()
            .map(OsString::from)
            .collect();
            assert!(parse_exec_args(&no_id).is_err());
        }

        // Relative config path is rejected, but still surfaces failure marker + identity.
        let rel: Vec<OsString> = [
            EXEC_MARKER,
            "--failure-marker",
            fail_abs,
            "--failure-marker-dev",
            "42",
            "--failure-marker-ino",
            "99",
            "--config",
            "cfg.json",
            "--",
            "echo hi",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let err = parse_exec_args(&rel).err().expect("relative config error");
        assert_eq!(err.0, Some(PathBuf::from(fail_abs)));
        assert!(err.1.is_some());

        // Missing command is rejected and still surfaces failure marker + identity.
        let empty: Vec<OsString> = [
            EXEC_MARKER,
            "--config",
            abs,
            "--failure-marker",
            fail_abs,
            "--failure-marker-dev",
            "42",
            "--failure-marker-ino",
            "99",
            "--",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let err = parse_exec_args(&empty).err().expect("empty cmd error");
        assert_eq!(err.0, Some(PathBuf::from(fail_abs)));
        assert!(err.1.is_some());
    }

    #[test]
    fn early_launcher_failures_write_marker_and_missing_marker_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("turn.failed");
        std::fs::write(&marker, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (dev_s, ino_s) = {
            #[cfg(unix)]
            {
                let id = marker_identity(&std::fs::metadata(&marker).unwrap());
                (id.dev.to_string(), id.ino.to_string())
            }
            #[cfg(not(unix))]
            {
                ("0".to_owned(), "0".to_owned())
            }
        };
        let make_args = |cfg: &Path| -> Vec<OsString> {
            [
                OsString::from(EXEC_MARKER),
                OsString::from("--config"),
                cfg.as_os_str().to_owned(),
                OsString::from("--failure-marker"),
                marker.as_os_str().to_owned(),
                OsString::from("--failure-marker-dev"),
                OsString::from(&dev_s),
                OsString::from("--failure-marker-ino"),
                OsString::from(&ino_s),
                OsString::from("--"),
                OsString::from("echo hi"),
            ]
            .into_iter()
            .collect()
        };

        let missing_cfg = dir.path().join("missing.json");
        assert_eq!(
            exec_main_with(&make_args(&missing_cfg)),
            tamma_sandbox::probe::EXIT_CHECK_FAILED
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "sandbox.config_missing"
        );

        // Malformed JSON config also trips the failure marker.
        std::fs::write(&marker, b"").unwrap();
        let bad_cfg = dir.path().join("bad.json");
        std::fs::write(&bad_cfg, b"{not json").unwrap();
        assert_eq!(
            exec_main_with(&make_args(&bad_cfg)),
            tamma_sandbox::probe::EXIT_CHECK_FAILED
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "sandbox.config_invalid"
        );

        // Replacing the failure marker with a new empty `0o600` file (new inode) causes
        // `open_failure_marker` to refuse before writing anything.
        #[cfg(unix)]
        {
            let repl = dir.path().join("repl.failed");
            write_private_file(&repl, b"", 0o600).unwrap();
            std::fs::rename(&repl, &marker).unwrap();
            assert_eq!(
                exec_main_with(&make_args(&bad_cfg)),
                tamma_sandbox::probe::EXIT_CHECK_FAILED
            );
            assert_eq!(
                std::fs::read_to_string(&marker).unwrap(),
                "",
                "open_failure_marker must refuse a replaced inode without writing to it"
            );
        }

        // Missing failure marker channel fails closed before running anything.
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(
            exec_main_with(&make_args(&bad_cfg)),
            tamma_sandbox::probe::EXIT_CHECK_FAILED
        );
    }

    #[cfg(unix)]
    #[test]
    fn seen_marker_identity_enforced_on_writer_and_reader() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("turn.seen");
        let meta = write_private_file(&seen, b"", 0o600).unwrap();
        let orig_id = marker_identity(&meta);
        let nonce = random_hex(32).unwrap();

        // Writing with exact `(dev, ino)` succeeds and reader verifies exact `(dev, ino)`.
        write_verified_seen_marker(&seen, orig_id, &nonce).unwrap();
        assert!(verify_seen_marker_file(&seen, Some(orig_id), &nonce));

        // Replacing with a new `0o600` file carrying the same nonce fails `(dev, ino)` check on
        // BOTH reader and writer.
        let repl = dir.path().join("repl.seen");
        write_private_file(&repl, nonce.as_bytes(), 0o600).unwrap();
        std::fs::rename(&repl, &seen).unwrap();
        assert!(
            !verify_seen_marker_file(&seen, Some(orig_id), &nonce),
            "reader must reject seen_marker with replaced inode"
        );
        assert!(
            write_verified_seen_marker(&seen, orig_id, &nonce).is_err(),
            "writer must reject seen_marker with replaced inode"
        );
    }

    #[cfg(unix)]
    #[test]
    fn failure_marker_tampering_replacement_chmod_and_fifo_latch_without_blocking() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("turn.failed");
        let meta = write_private_file(&marker, b"", 0o600).unwrap();
        let orig_id = marker_identity(&meta);

        // Clean initial marker matches `(dev, ino)` and exact `0o600`.
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Clean(id) if id == orig_id
        ));

        // Mode change (e.g. `chmod 0644`) must trip tampering.
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Tripped(_)
        ));
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Clean(_)
        ));

        // Replacing with a fresh empty `0o600` file (new inode) must trip `(dev, ino)` check.
        let replacement = dir.path().join("replacement.failed");
        write_private_file(&replacement, b"", 0o600).unwrap();
        std::fs::rename(&replacement, &marker).unwrap();
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Tripped(ref code) if code == "sandbox.marker_replaced"
        ));

        // Replacing with a symlink must trip without following.
        std::fs::remove_file(&marker).unwrap();
        let decoy = dir.path().join("decoy.failed");
        write_private_file(&decoy, b"", 0o600).unwrap();
        std::os::unix::fs::symlink(&decoy, &marker).unwrap();
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Tripped(_)
        ));

        // Replacing with a FIFO must trip immediately WITHOUT blocking.
        std::fs::remove_file(&marker).unwrap();
        nix::unistd::mkfifo(&marker, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let start = std::time::Instant::now();
        assert!(matches!(
            inspect_failure_marker(&marker, Some(orig_id)),
            MarkerCheck::Tripped(_)
        ));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "inspect_failure_marker blocked on FIFO"
        );
    }

    #[test]
    fn stale_attempt_gen_handshake_poll_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen");
        let ctl = Arc::new(TurnSandboxController::new());

        // Simulate attempt 1 armed.
        let nonce_1 = random_hex(32).unwrap();
        let nonce_2 = random_hex(32).unwrap();
        {
            let mut inner = ctl.lock();
            inner.attempt_gen = 1;
            inner.seen_marker = Some(seen.clone());
            inner.seen_nonce = Some(nonce_1);
            ctl.active.store(true, Ordering::SeqCst);
        }
        let (gen1, _p, _id, _n) = ctl.snapshot_seen_poll().expect("attempt 1 snapshot");
        assert_eq!(gen1, 1);

        // Concurrent reset/reactivation advances `attempt_gen` before attempt 1's I/O finishes.
        ctl.reset_for_attempt();
        {
            let mut inner = ctl.lock();
            inner.attempt_gen = inner.attempt_gen.wrapping_add(1);
            inner.seen_marker = Some(seen);
            inner.seen_nonce = Some(nonce_2);
            ctl.active.store(true, Ordering::SeqCst);
        }

        // Committing the stale attempt 1 poll must be ignored and must NOT cache `wrapper_seen`.
        assert!(!ctl.commit_seen_poll(gen1));
        assert!(!ctl.wrapper_seen.load(Ordering::SeqCst));
    }

    #[cfg(unix)]
    #[test]
    fn pgid_cleanup_skips_missing_or_mismatched_start_token() {
        let dir = tempfile::tempdir().unwrap();
        let pgids_dir = dir.path().join("pgids");
        ensure_private_dir(&pgids_dir).unwrap();

        // Spawn a benign child in its own process group.
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let my_uid = nix::unistd::geteuid().as_raw();

        // Record with a mismatched start token (simulating PID reuse) -> must NOT kill child.
        let wrong = ActivePgidRecord {
            pgid: pid,
            uid: my_uid,
            ppid: std::process::id(),
            start_token: "Mon Jan  1 00:00:00 1970".to_owned(),
            wrapper_pid: std::process::id(),
            wrapper_start_token: None,
        };
        write_private_file(
            &pgids_dir.join(format!("child-{pid}.json")),
            &serde_json::to_vec(&wrong).unwrap(),
            0o600,
        )
        .unwrap();
        terminate_active_pgids_in(&pgids_dir);
        assert!(
            child.try_wait().unwrap().is_none(),
            "child with mismatched start_token must NOT be killed"
        );

        // Record with empty start token -> must also NOT kill child.
        let empty = ActivePgidRecord {
            pgid: pid,
            uid: my_uid,
            ppid: std::process::id(),
            start_token: String::new(),
            wrapper_pid: std::process::id(),
            wrapper_start_token: None,
        };
        write_private_file(
            &pgids_dir.join(format!("empty-{pid}.json")),
            &serde_json::to_vec(&empty).unwrap(),
            0o600,
        )
        .unwrap();
        terminate_active_pgids_in(&pgids_dir);
        assert!(
            child.try_wait().unwrap().is_none(),
            "child with empty start_token must NOT be killed"
        );

        // Lookup tool failure (`ProcessIdentityLookup::Error`) must fail safe and NEVER fall
        // back to signaling by group ownership.
        let ProcessIdentityLookup::Found {
            ppid: real_ppid,
            start_token: real_start,
            ..
        } = process_identity(pid)
        else {
            panic!("expected live child identity");
        };
        let valid_rec = ActivePgidRecord {
            pgid: pid,
            uid: my_uid,
            ppid: real_ppid,
            start_token: real_start.clone(),
            wrapper_pid: std::process::id(),
            wrapper_start_token: None,
        };
        assert!(
            !pgid_matches_with_lookup(&valid_rec, my_uid, ProcessIdentityLookup::Error),
            "lookup error must fail safe and never signal"
        );
        // Mismatched ppid while recorded parent is still alive must also fail safe.
        assert!(
            !pgid_matches_with_lookup(
                &valid_rec,
                my_uid,
                ProcessIdentityLookup::Found {
                    uid: my_uid,
                    pgid: pid,
                    ppid: 1,
                    start_token: real_start,
                }
            ),
            "unexpected reparenting while original parent is still alive must not match"
        );

        let _ = child.kill();
        let _ = child.wait();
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

#[cfg(all(test, unix))]
mod launcher_lifetime_tests;
