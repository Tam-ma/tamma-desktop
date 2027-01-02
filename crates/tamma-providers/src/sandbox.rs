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
pub use tamma_sandbox::Unavailable;
use tamma_sandbox::{
    BackendKind, Confined, Policy, PolicyError, Purpose, RunPaths, Sandbox, SandboxConfig,
};

/// Subcommand marker hosted by `tammad` (and `tamma`) to execute one agent shell command inside
/// the verified OS sandbox.
pub const EXEC_MARKER: &str = "tamma-sandbox-exec";

/// Environment variable Claude Code uses to wrap every spawned shell command.
pub const CLAUDE_SHELL_PREFIX_ENV: &str = "CLAUDE_CODE_SHELL_PREFIX";

/// Folder Claude Code uses for its per-command cwd file (`claude-*-cwd`) and its per-session temp
/// files; defaults to `/tmp`. Tamma points it at [`LauncherGuard::claude_tmpdir`], a private folder
/// confined commands can neither read nor write (#474).
pub const CLAUDE_TMPDIR_ENV: &str = "CLAUDE_CODE_TMPDIR";

/// Longest cwd a confined command may relay back for Claude Code's cwd file.
#[cfg(unix)]
const CWD_RELAY_MAX: u64 = 4096;

/// Per-turn random token passed only to Tamma's own injected `tamma mcp` stdio server so the
/// launcher lets that exact control-plane bridge connect to `tammad`'s socket while confining
/// every agent shell command.
pub const MCP_BYPASS_TOKEN_ENV: &str = "TAMMA_SANDBOX_MCP_BYPASS_TOKEN";

/// Subfolder under `<state_root>/sandbox/` holding per-turn wrapper scripts and configs.
#[cfg(unix)]
const LAUNCHERS_DIR: &str = "launchers";

/// `<state_root>/sandbox/launchers/`: where each turn's launcher files live. Part of the
/// test-platform kit's contract (see [`LauncherConfig`]).
#[cfg(unix)]
fn launchers_dir(state_root: &Path) -> PathBuf {
    state_root.join("sandbox").join(LAUNCHERS_DIR)
}

/// `<launchers_dir>/<id>.json`: one turn's [`LauncherConfig`].
#[cfg(unix)]
fn launcher_config_path(launchers_dir: &Path, id: &str) -> PathBuf {
    launchers_dir.join(format!("{id}.json"))
}

/// Under `<state>/sandbox`: the loopback ports Tamma listens on now, for commands to deny.
#[cfg(unix)]
const TAMMA_PORTS_FILE: &str = "tamma-ports.json";

/// Environment variables forwarded (if present and non-empty) from the launcher shell script into
/// `tammad tamma-sandbox-exec` via `/usr/bin/env -i`. Dynamic loader variables (`LD_*`, `DYLD_*`),
/// shell startup hooks (`BASH_ENV`, `ENV`, `ZDOTDIR`, `SHELLOPTS`, `PS4`, `IFS`), `PATH`, and
/// arbitrary repo variables are never forwarded before confinement.
#[cfg(unix)]
const LAUNCHER_ENV_ALLOWLIST: &[&str] = &[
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
    "HOME",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "CLAUDE_CODE_TMPDIR",
    MCP_BYPASS_TOKEN_ENV,
    "TAMMA_AGENT_CONFIG",
    "TAMMA_AGENT_SESSION",
    "TAMMA_AGENT_TOKEN",
    "TAMMA_MCP_HANDSHAKE",
    "TAMMA_MCP_TOOLS",
    "TAMMA_HOME",
];

/// Environment variables forwarded (if present and non-empty) into the unsandboxed `tamma mcp`
/// process via [`exec_mcp_bypass`]. Never forwards `TAMMA_SANDBOX_MCP_BYPASS_TOKEN`, `LD_*`,
/// `DYLD_*`, `BASH_ENV`, `ENV`, `PATH`, or arbitrary repo/harness variables.
const MCP_BYPASS_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TERM",
    "TZ",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "TAMMA_AGENT_CONFIG",
    "TAMMA_AGENT_SESSION",
    "TAMMA_AGENT_TOKEN",
    "TAMMA_MCP_HANDSHAKE",
    "TAMMA_MCP_TOOLS",
    "TAMMA_HOME",
];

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

    /// What local servers (`net.listen.local`) reach under this backend.
    pub fn local_server(&self) -> tamma_sandbox::LocalServerReach {
        self.sandbox.local_server()
    }

    /// What a turn's commands get for local servers when the setting is `on`, and the turn's
    /// network to keep alive for them (Linux bwrap).
    #[cfg(unix)]
    fn turn_local_servers(&self, on: bool) -> TurnLocalServers {
        use tamma_sandbox::LocalServerReach;
        match self.sandbox.local_server() {
            _ if !on => TurnLocalServers::off(),
            LocalServerReach::HostLoopback => TurnLocalServers {
                local_servers: LocalServers::HostLoopback,
                network: None,
                unavailable: None,
            },
            #[cfg(target_os = "linux")]
            LocalServerReach::Private => {
                TurnLocalServers::own_network_or_off(self.sandbox.start_run_network())
            }
            // Nothing to give (Landlock alone): commands run as without the setting.
            _ => TurnLocalServers::off(),
        }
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

    /// Underlying verified [`tamma_sandbox::Sandbox`] handle for other crates (e.g. `tamma-git`
    /// confined dependency installs).
    pub fn raw_sandbox(&self) -> Sandbox {
        self.sandbox.clone()
    }

    /// Builds an `AgentCommand` policy scoped to `run_root` (read+write), `scratch` (read+write),
    /// read-only `.git` (including the shared git folder for managed worktrees), read-only system
    /// and toolchain roots, denied `~/.tamma` + sensitive paths, and no outbound network.
    pub fn build_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
    ) -> Result<(Policy, Vec<PathBuf>), PolicyError> {
        self.build_turn_policy(run_root, scratch, None)
    }

    /// [`Self::build_policy`] for a turn, with `TAMMA_SANDBOX_WRITE_ROOTS` when it is set
    /// (`write_roots`): commands then write only inside those folders and `scratch`, and the run
    /// folder is read only unless one of them holds it. `None` is [`Self::build_policy`].
    pub fn build_turn_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
        write_roots: Option<&[PathBuf]>,
    ) -> Result<(Policy, Vec<PathBuf>), PolicyError> {
        let (mut builder, accepted_ro) = self.policy_builder(run_root, scratch)?;
        if let Some(roots) = write_roots {
            builder = builder.write_roots(roots.to_vec());
        }
        Ok((builder.build()?, accepted_ro))
    }

    /// [`Self::build_policy`] for a reading-only turn: the run folder stays read-only and only
    /// `scratch` is writable.
    pub fn build_read_only_turn_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
    ) -> Result<(Policy, Vec<PathBuf>), PolicyError> {
        let (builder, accepted_ro) = self.policy_builder(run_root, scratch)?;
        Ok((builder.read_only_run_root().build()?, accepted_ro))
    }

    /// [`Self::build_policy`] before it is built, so a caller may add the network a turn's
    /// commands get (local servers) and nothing else.
    fn policy_builder(
        &self,
        run_root: &Path,
        scratch: &Path,
    ) -> Result<(tamma_sandbox::PolicyBuilder, Vec<PathBuf>), PolicyError> {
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
        Ok((builder, accepted_ro))
    }

    /// The policy one of Tamma's own runs of a confirmed project check gets (TAM-110): the
    /// turn policy of [`Self::build_policy`] for the same folders (writes only in `run_root`
    /// and `scratch`; Tamma's data, the home folder's secrets and `.env` files unreadable; no
    /// outbound network), plus local servers exactly as [`Self::prepare_launcher`] gives a
    /// turn's commands for the person's setting (`local_servers`). The returned guard keeps a
    /// Linux turn network alive; hold it until the check ends.
    #[cfg(unix)]
    pub fn check_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
        local_servers: bool,
    ) -> Result<(Policy, CheckNetwork), Unavailable> {
        let TurnLocalServers {
            local_servers,
            network,
            ..
        } = self.turn_local_servers(local_servers);
        let (builder, _) = self
            .policy_builder(run_root, scratch)
            .map_err(|_| Unavailable::PolicyInvalid)?;
        let builder = match local_servers {
            LocalServers::Off => builder,
            // Tamma's own listeners stay out of reach, as for a turn's commands.
            LocalServers::HostLoopback => builder
                .local_servers()
                .tamma_ports(tamma_core::tamma_ports::registered_tamma_ports()),
            #[cfg(target_os = "linux")]
            LocalServers::RunNetwork(id) => builder.run_network(id),
        };
        let policy = builder.build().map_err(|_| Unavailable::PolicyInvalid)?;
        Ok((policy, CheckNetwork { _network: network }))
    }

    /// Same as [`Self::check_policy`], plus macOS FSEvents file watching (`file_watch`) when
    /// local servers are enabled, so confined preview dev servers (Vite, Next.js, Node
    /// `fs.watch`) can watch files inside the run folder without granting FSEvents to ordinary
    /// project checks or agent shell turns.
    #[cfg(unix)]
    pub fn preview_policy(
        &self,
        run_root: &Path,
        scratch: &Path,
        local_servers: bool,
    ) -> Result<(Policy, CheckNetwork), Unavailable> {
        let TurnLocalServers {
            local_servers,
            network,
            ..
        } = self.turn_local_servers(local_servers);
        let (builder, _) = self
            .policy_builder(run_root, scratch)
            .map_err(|_| Unavailable::PolicyInvalid)?;
        let builder = match local_servers {
            LocalServers::Off => builder,
            LocalServers::HostLoopback => builder
                .local_servers()
                .file_watch()
                .tamma_ports(tamma_core::tamma_ports::registered_tamma_ports()),
            #[cfg(target_os = "linux")]
            LocalServers::RunNetwork(id) => builder.run_network(id),
        };
        let policy = builder.build().map_err(|_| Unavailable::PolicyInvalid)?;
        Ok((policy, CheckNetwork { _network: network }))
    }

    /// One of Tamma's own runs of a confirmed project check (`npm run test`, `cargo test`),
    /// confined as the agent's own shell commands are (TAM-110): [`Self::check_policy`] and the
    /// environment a turn's shell command gets ([`confined_env`]), never the daemon's own
    /// (no tokens, keys or session secrets). `program` must be absolute. The command starts
    /// only after the sandbox's probe confirmed the confinement applied
    /// ([`tamma_sandbox::SandboxedCommand::spawn`]); an error here or at that spawn means it
    /// never ran.
    #[cfg(unix)]
    pub fn check_command(
        &self,
        policy: &Policy,
        program: &Path,
        args: &[String],
    ) -> Result<tamma_sandbox::SandboxedCommand, Unavailable> {
        let mut cmd = self.sandbox.command(policy, program, args.iter())?;
        for (key, value) in confined_env(policy.home(), |k| std::env::var_os(k)) {
            cmd.env(key, value);
        }
        Ok(cmd)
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
    /// With `local_servers` (the person's setting, on by default), every command of the turn may
    /// run local servers and reach them (`net.listen.local`): see
    /// [`tamma_sandbox::LocalServerReach`] for what that is on this backend.
    pub fn prepare_launcher(
        &self,
        policy: &Policy,
        read_only: &[PathBuf],
        mcp_bypass: Option<McpBypass>,
        local_servers: bool,
    ) -> Result<LauncherGuard, Unavailable> {
        #[cfg(not(unix))]
        {
            let _ = (policy, read_only, mcp_bypass, local_servers);
            Err(Unavailable::UnsupportedOs)
        }
        #[cfg(unix)]
        {
            let TurnLocalServers {
                local_servers,
                network,
                unavailable: local_servers_unavailable,
            } = self.turn_local_servers(local_servers);
            let launchers_dir = launchers_dir(&self.state_root);
            ensure_private_dir(&launchers_dir)?;
            // Tamma's own listeners, kept current for every command of a turn on this
            // computer's loopback (each command reads the file when it starts).
            let tamma_ports_path = self.state_root.join("sandbox").join(TAMMA_PORTS_FILE);
            let tamma_ports = match local_servers {
                LocalServers::HostLoopback => Some(
                    tamma_core::tamma_ports::publish_to(&tamma_ports_path)
                        .map_err(|_| Unavailable::StateDir)?,
                ),
                _ => None,
            };
            let id = random_hex(16)?;
            let seen_nonce = random_hex(32)?;
            let script_path = launchers_dir.join(format!("{id}.sh"));
            let config_path = launcher_config_path(&launchers_dir, &id);
            let failure_marker = launchers_dir.join(format!("{id}.failed"));
            let seen_marker = launchers_dir.join(format!("{id}.seen"));
            let pgids_dir = launchers_dir.join(format!("{id}.pgids"));
            // Claude Code's own temp folder (`CLAUDE_CODE_TMPDIR`): under the state root, so no
            // confined command can read or write it. The launcher writes the cwd file there.
            let claude_tmpdir = launchers_dir.join(format!("{id}.tmp"));
            // The guard cleans up a half-made launcher: each path is set only once this call has
            // created it (exclusively), so its `Drop` never removes something that was there.
            let mut guard = LauncherGuard {
                script_path: PathBuf::new(),
                config_path: PathBuf::new(),
                failure_marker: PathBuf::new(),
                failure_marker_id: MarkerIdentity { dev: 0, ino: 0 },
                seen_marker: PathBuf::new(),
                seen_marker_id: MarkerIdentity { dev: 0, ino: 0 },
                seen_nonce,
                pgids_dir: PathBuf::new(),
                scratch: policy.scratch().to_path_buf(),
                claude_tmpdir: PathBuf::new(),
                state_root: self.state_root.clone(),
                mount_cleanup_folders: tamma_sandbox::mount_lock_folders(policy),
                local_servers,
                local_servers_unavailable,
                _tamma_ports: tamma_ports,
                _network: network,
            };

            // Pre-create both the failure marker and the wrapper-seen marker as empty owner-only
            // (`0o600`) files and capture their exact `(dev, ino)` identities so both controller
            // and launcher verify the exact file inodes without following symlinks or blocking.
            let marker_meta = write_private_file(&failure_marker, b"", 0o600)?;
            guard.failure_marker = failure_marker;
            guard.failure_marker_id = marker_identity(&marker_meta);
            let seen_meta = write_private_file(&seen_marker, b"", 0o600)?;
            guard.seen_marker = seen_marker;
            guard.seen_marker_id = marker_identity(&seen_meta);
            create_private_dir_new(&pgids_dir)?;
            guard.pgids_dir = pgids_dir;
            create_private_dir_new(&claude_tmpdir)?;
            guard.claude_tmpdir = claude_tmpdir;

            let cfg = LauncherConfig {
                probe: self.probe.clone(),
                state_root: self.state_root.clone(),
                home: self.home.clone(),
                run_root: policy.run_root().to_path_buf(),
                scratch: policy.scratch().to_path_buf(),
                write_roots: policy.write_roots().map(<[PathBuf]>::to_vec),
                read_only_run_root: policy.is_read_only_run_root(),
                read_only: read_only.to_vec(),
                failure_marker: guard.failure_marker.clone(),
                failure_marker_id: guard.failure_marker_id,
                seen_marker: guard.seen_marker.clone(),
                seen_marker_id: guard.seen_marker_id,
                seen_nonce: guard.seen_nonce.clone(),
                pgids_dir: guard.pgids_dir.clone(),
                claude_tmpdir: Some(guard.claude_tmpdir.clone()),
                confined_path: tamma_core::tool_path::current_path()
                    .or_else(|| std::env::var("PATH").ok())
                    .map(|raw| tamma_core::tool_path::sanitize(&raw))
                    .filter(|p| !p.is_empty()),
                mcp_bypass,
                network: match local_servers {
                    LocalServers::Off => CommandNetwork::Off,
                    LocalServers::HostLoopback => CommandNetwork::HostLoopback {
                        tamma_ports_file: tamma_ports_path.clone(),
                    },
                    #[cfg(target_os = "linux")]
                    LocalServers::RunNetwork(id) => CommandNetwork::RunNetwork(id),
                },
            };
            let cfg_bytes =
                serde_json::to_vec(&cfg).map_err(|_| Unavailable::PolicyNotExpressible)?;
            write_private_file(&config_path, &cfg_bytes, 0o600)?;
            guard.config_path = config_path;

            let probe_s = single_quote(
                self.probe
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let cfg_s = single_quote(
                guard
                    .config_path
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let fail_s = single_quote(
                guard
                    .failure_marker
                    .to_str()
                    .ok_or(Unavailable::PolicyNotExpressible)?,
            )?;
            let fail_dev = guard.failure_marker_id.dev;
            let fail_ino = guard.failure_marker_id.ino;
            let allow_list = LAUNCHER_ENV_ALLOWLIST.join(" ");
            let script = format!(
                "#!/bin/sh\nset -- {probe_s} {EXEC_MARKER} --config {cfg_s} --failure-marker {fail_s} --failure-marker-dev {fail_dev} --failure-marker-ino {fail_ino} -- \"$@\"\nfor _k in {allow_list}; do\n  eval \"_v=\\${{$_k-}}\"\n  if [ -n \"$_v\" ]; then set -- \"$_k=$_v\" \"$@\"; fi\ndone\nexec /usr/bin/env -i PATH=/usr/bin:/bin \"$@\"\n"
            );
            write_private_file(&script_path, script.as_bytes(), 0o700)?;
            guard.script_path = script_path;
            Ok(guard)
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
    claude_tmpdir: PathBuf,
    state_root: PathBuf,
    /// Writable checkout / write-root folders whose Linux bwrap empty mount points should be
    /// swept once this turn ends (no-op on macOS/Windows).
    mount_cleanup_folders: Vec<PathBuf>,
    local_servers: LocalServers,
    /// Why the turn's commands got no local servers although the setting is on.
    local_servers_unavailable: Option<&'static str>,
    /// The turn's network (Linux bwrap): it ends after the turn's process groups, as fields
    /// drop after [`Drop::drop`].
    _network: Option<TurnNetwork>,
    /// Keeps [`TAMMA_PORTS_FILE`] current while the turn's commands may read it.
    _tamma_ports: Option<tamma_core::tamma_ports::PublishedPorts>,
}

/// What the turn's commands get for local servers (`net.listen.local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalServers {
    /// The setting is off, or the backend has nothing to give: today's sandbox, unchanged.
    #[default]
    Off,
    /// macOS Seatbelt: every command may listen on and connect to this computer's loopback.
    HostLoopback,
    /// Linux bwrap: every command joins the turn's own network.
    #[cfg(target_os = "linux")]
    RunNetwork(tamma_sandbox::linux::RunNetworkId),
}

/// A turn's network that the launcher guard keeps alive (Linux bwrap only).
#[cfg(target_os = "linux")]
type TurnNetwork = tamma_sandbox::linux::RunNetwork;
#[cfg(not(target_os = "linux"))]
type TurnNetwork = std::convert::Infallible;

/// What [`CommandSandbox::turn_local_servers`] gives a turn.
#[cfg(unix)]
struct TurnLocalServers {
    local_servers: LocalServers,
    network: Option<TurnNetwork>,
    unavailable: Option<&'static str>,
}

#[cfg(unix)]
impl TurnLocalServers {
    fn off() -> Self {
        Self {
            local_servers: LocalServers::Off,
            network: None,
            unavailable: None,
        }
    }

    /// The turn's own network, or, when it can't start, the plain sandbox (no local servers)
    /// with the reason: the turn's commands stay confined either way.
    #[cfg(target_os = "linux")]
    fn own_network_or_off(started: Result<TurnNetwork, Unavailable>) -> Self {
        match started {
            Ok(network) => Self {
                local_servers: LocalServers::RunNetwork(network.id()),
                network: Some(network),
                unavailable: None,
            },
            Err(e) => {
                tracing::warn!(
                    code = e.code(),
                    "the turn's network could not start; its commands run without local servers"
                );
                Self {
                    unavailable: Some(e.code()),
                    ..Self::off()
                }
            }
        }
    }
}

impl LauncherGuard {
    /// What the turn's commands get for local servers.
    pub fn local_servers(&self) -> LocalServers {
        self.local_servers
    }

    /// Why the turn's commands run without local servers although the setting is on (the turn's
    /// network could not start): its closed code, for the person's notice.
    pub fn local_servers_unavailable(&self) -> Option<&'static str> {
        self.local_servers_unavailable
    }

    pub fn script_path(&self) -> &Path {
        &self.script_path
    }

    /// The turn's sandbox scratch folder, writable by confined commands.
    pub fn scratch(&self) -> &Path {
        &self.scratch
    }

    /// Claude Code's private temp folder for the turn (`CLAUDE_CODE_TMPDIR`, mode `0700`),
    /// removed on drop. Confined commands can neither read nor write it, so nothing they run can
    /// touch Claude Code's session files (`tasks/`, `scratchpad/`, staging files) (#474).
    ///
    /// Every Bash call Claude Code makes ends with `&& pwd -P >| <tmpdir>/claude-*-cwd`. The
    /// launcher rewrites that one write to a relay file in the scratch folder and, after the
    /// confined command exits, copies the validated cwd into this folder itself.
    pub fn claude_tmpdir(&self) -> &Path {
        &self.claude_tmpdir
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
    /// An empty path was never created by this guard (`prepare_launcher` stopped before it).
    fn drop(&mut self) {
        let made = |p: &Path| !p.as_os_str().is_empty();
        if made(&self.pgids_dir) {
            self.terminate_active_pgids();
        }
        if made(&self.script_path) {
            let _ = std::fs::remove_file(&self.script_path);
        }
        if made(&self.config_path) {
            let _ = std::fs::remove_file(&self.config_path);
        }
        if made(&self.failure_marker) {
            let _ = std::fs::remove_file(&self.failure_marker);
        }
        if made(&self.seen_marker) {
            let _ = std::fs::remove_file(&self.seen_marker);
        }
        if made(&self.pgids_dir) {
            let _ = std::fs::remove_dir_all(&self.pgids_dir);
        }
        if made(&self.claude_tmpdir) {
            let _ = std::fs::remove_dir_all(&self.claude_tmpdir);
        }
        // Sweep any empty Linux bwrap mount-point folders left if a launcher was SIGKILLed
        // mid-turn (no-op when another sandbox still holds the shared lock, or off Linux).
        if !self.mount_cleanup_folders.is_empty() && made(&self.state_root) {
            tamma_sandbox::cleanup_mount_points(&self.state_root, &self.mount_cleanup_folders);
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
    /// The person's local-servers setting is on: the turn's commands may run local servers and
    /// reach them, as far as the backend can give them (`net.listen.local`).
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
    let writes: &[&str] = if policy.is_read_only_run_root() {
        &["scratch folder"]
    } else {
        &["run folder", "scratch folder"]
    };
    serde_json::json!({
        "backend": variant_name(&format!("{:?}", prepared.receipt.backend())),
        "purpose": variant_name(&format!("{:?}", policy.purpose())),
        "network": variant_name(&format!("{:?}", policy.network())),
        "writes": writes,
        "extraReadRoots": policy.read_roots().len() + prepared.read_only.len(),
        "writableFiles": policy.write_files().len(),
        // `net.listen.local` for every command of the turn: `host_loopback` (macOS), `private`
        // (the turn's own network, Linux), `unsupported`, or `off` (the setting).
        "localServers": if prepared.local_server {
            prepared.sandbox.local_server().code()
        } else {
            "off"
        },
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
    no_sandbox_reason: Option<NoSandboxReason>,
    no_sandbox_asks: bool,
}

/// Closed reason why a turn's commands run without Tamma's OS command sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoSandboxReason {
    /// This operating system does not provide a Tamma command sandbox backend.
    UnsupportedOs,
    /// Tamma's command sandbox failed to start or pass its startup self-test.
    StartupFailed,
    /// The selected coding tool or transport does not support Tamma's command sandbox.
    ToolUnsupported,
    /// Per-turn command sandbox setup or confinement failed for this turn.
    TurnSetupFailed,
}

impl NoSandboxReason {
    /// Closed wire identifier (`snake_case`).
    pub const fn code(self) -> &'static str {
        match self {
            NoSandboxReason::UnsupportedOs => "unsupported_os",
            NoSandboxReason::StartupFailed => "startup_failed",
            NoSandboxReason::ToolUnsupported => "tool_unsupported",
            NoSandboxReason::TurnSetupFailed => "turn_setup_failed",
        }
    }
}

/// Consistent point-in-time confinement classification returned from a single poll of
/// [`TurnSandboxController::confinement`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnConfinement {
    /// A verified sandbox wrapper is armed, this turn's live wrapper handshake succeeded, and
    /// no failure has latched.
    Verified,
    /// A verified sandbox wrapper is armed and no failure has latched, but no command has
    /// completed the live wrapper handshake in this attempt yet.
    Pending,
    /// Confinement failed or its markers were tampered with during this turn (permanently
    /// latched for the remainder of the turn).
    Failed,
    /// No verified sandbox wrapper is active for this dispatch (unsupported host, failed
    /// startup self-test, or a driver that does not wrap shell commands).
    Unsandboxed,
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
    handshake_retry_used: AtomicBool,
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
        self.handshake_retry_used.store(false, Ordering::SeqCst);
        inner.prepared = None;
        inner.receipt = None;
        inner.failure_marker = None;
        inner.failure_marker_id = None;
        inner.seen_marker = None;
        inner.seen_marker_id = None;
        inner.seen_nonce = None;
        inner.no_sandbox_reason = None;
        inner.no_sandbox_asks = true;
    }

    /// Records why this attempt runs without Tamma's command sandbox, assuming the driver asks
    /// Tamma before running commands (subject to the person's autonomy level).
    pub fn note_no_sandbox(&self, reason: NoSandboxReason) {
        self.note_no_sandbox_with_approval(reason, true);
    }

    /// Records why this attempt runs without Tamma's command sandbox and whether the driver asks
    /// Tamma before running commands (`asks_before_actions`).
    pub fn note_no_sandbox_with_approval(
        &self,
        reason: NoSandboxReason,
        asks_before_actions: bool,
    ) {
        let mut inner = self.lock();
        inner.no_sandbox_reason = Some(reason);
        inner.no_sandbox_asks = asks_before_actions;
    }

    /// Why this attempt's shell commands run without Tamma's command sandbox, together with
    /// whether the driver asks Tamma before running commands (`asks_before_actions`).
    pub fn no_sandbox_notice(&self) -> Option<(NoSandboxReason, bool)> {
        self.poll_failure_marker();
        if self.latched_failed.load(Ordering::SeqCst) {
            return Some((NoSandboxReason::TurnSetupFailed, true));
        }
        if self.active.load(Ordering::SeqCst) {
            return None;
        }
        let inner = self.lock();
        inner.no_sandbox_reason.map(|r| (r, inner.no_sandbox_asks))
    }

    /// Why this attempt's shell commands run without Tamma's command sandbox, if they do.
    /// Returns `None` while a sandbox launcher is actively armed and no confinement failure
    /// has latched.
    pub fn no_sandbox_reason(&self) -> Option<NoSandboxReason> {
        self.no_sandbox_notice().map(|(r, _)| r)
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

    /// The turn's commands run without local servers although the setting is on (`code`: why).
    /// The turn's act event says so, so the person sees it.
    pub fn local_servers_unavailable(&self, code: &'static str) {
        let mut inner = self.lock();
        if let Some(profile) = inner.profile.as_mut().and_then(|p| p.as_object_mut()) {
            profile.insert("localServers".into(), "off".into());
            profile.insert("localServersUnavailable".into(), code.into());
        }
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
        self.handshake_retry_used.store(false, Ordering::SeqCst);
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

    /// Claims the one-time pending-handshake retry nudge for this armed attempt. Returns `true`
    /// only on the first call per armed attempt; subsequent calls return `false` so approval
    /// falls back to asking the person.
    pub fn take_pending_handshake_retry(&self) -> bool {
        !self.handshake_retry_used.swap(true, Ordering::SeqCst)
    }

    /// Returns one consistent point-in-time confinement classification from a single poll of
    /// failure and handshake state so callers never observe mismatched `latched_failed` vs
    /// `verified` readings across separate calls.
    pub fn confinement(&self) -> TurnConfinement {
        self.poll_failure_marker();
        if self.latched_failed.load(Ordering::SeqCst) {
            return TurnConfinement::Failed;
        }
        if !self.active.load(Ordering::SeqCst) {
            return TurnConfinement::Unsandboxed;
        }
        let verified = self.poll_seen_marker();
        // Re-check `latched_failed` after polling so a concurrent failure never degrades into
        // `Verified` or `Pending`.
        if self.latched_failed.load(Ordering::SeqCst) {
            TurnConfinement::Failed
        } else if verified {
            TurnConfinement::Verified
        } else {
            TurnConfinement::Pending
        }
    }

    /// `true` only while a verified `Confined` sandbox wrapper is actively armed for the current
    /// dispatch, the provider binary has completed the live wrapper handshake, and no failure
    /// has latched.
    pub fn is_verified(&self) -> bool {
        self.confinement() == TurnConfinement::Verified
    }

    pub fn is_latched_failed(&self) -> bool {
        self.confinement() == TurnConfinement::Failed
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn arm_for_tests(&self) {
        self.active.store(true, Ordering::SeqCst);
        self.wrapper_seen.store(true, Ordering::SeqCst);
    }

    /// Test-only: an armed wrapper whose live handshake has not happened yet
    /// ([`TurnConfinement::Pending`]), without starting a real sandbox.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn arm_pending_for_tests(&self) {
        self.active.store(true, Ordering::SeqCst);
        self.wrapper_seen.store(false, Ordering::SeqCst);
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

/// The per-turn launcher config, written to `<state_root>/sandbox/launchers/<id>.json`.
///
/// **External contract.** The test-platform benchmark kit (Tam-ma/test-platform) reads this file
/// during a Claude turn and re-runs `tammad tamma-sandbox-exec` with its own copy of it, to prove
/// the write roots hold. It relies on the file's location (`launchers_dir`,
/// `launcher_config_path`), on the fields `probe`, `run_root`, `scratch`, `write_roots`,
/// `failure_marker`, `failure_marker_id`, `seen_marker`, `seen_marker_id`, `seen_nonce` and
/// `pgids_dir`, on every other field staying optional except `state_root` and `home`, on unknown
/// keys being ignored, and on the `tamma-sandbox-exec` arguments ([`parse_exec_args`]).
/// `tests::test_platform_kit_contract_is_unchanged` pins each of these. If
/// that test has to change, tell the test-platform thread too: otherwise the benchmark quietly
/// records every Claude result as "unproven".
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(not(unix), allow(dead_code))]
struct LauncherConfig {
    probe: PathBuf,
    state_root: PathBuf,
    home: PathBuf,
    run_root: PathBuf,
    scratch: PathBuf,
    /// `TAMMA_SANDBOX_WRITE_ROOTS` for the turn ([`Policy::write_roots`]). Left out of the file
    /// when unset, so a turn without it writes the same config as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write_roots: Option<Vec<PathBuf>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    read_only_run_root: bool,
    #[serde(default)]
    read_only: Vec<PathBuf>,
    failure_marker: PathBuf,
    failure_marker_id: MarkerIdentity,
    seen_marker: PathBuf,
    seen_marker_id: MarkerIdentity,
    seen_nonce: String,
    pgids_dir: PathBuf,
    /// Claude Code's private temp folder ([`LauncherGuard::claude_tmpdir`]).
    #[serde(default)]
    claude_tmpdir: Option<PathBuf>,
    /// Daemon-captured sanitized `PATH` for confined commands, so the launcher script can exec
    /// `tammad tamma-sandbox-exec` under `/usr/bin/env -i PATH=/usr/bin:/bin` without dropping
    /// the person's safe toolchains (Homebrew, nvm, cargo) inside the sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confined_path: Option<String>,
    #[serde(default)]
    mcp_bypass: Option<McpBypass>,
    #[serde(default)]
    network: CommandNetwork,
}

/// What each command of the turn gets for local servers, with what that needs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CommandNetwork {
    /// The plain sandbox.
    #[default]
    Off,
    /// This computer's loopback, less Tamma's own listeners: `tamma_ports_file`
    /// ([`TAMMA_PORTS_FILE`]) lists them now, and each command reads it when it starts.
    HostLoopback { tamma_ports_file: PathBuf },
    /// The turn's own network (Linux bwrap).
    #[cfg(target_os = "linux")]
    RunNetwork(tamma_sandbox::linux::RunNetworkId),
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
            if let Some(name) = unavail.protected_symlink_name() {
                eprintln!(
                    "tamma-sandbox: command refused ({}): `{name}` is a symbolic link inside a \
                     writable folder, which Linux cannot protect from removal or replacement",
                    unavail.code()
                );
            } else {
                eprintln!("tamma-sandbox: command refused ({})", unavail.code());
            }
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
///
/// External contract: the test-platform benchmark kit calls this command directly (see
/// [`LauncherConfig`]); `tests::test_platform_kit_contract_is_unchanged` pins the arguments.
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
    cmd.args(&bypass.args).env_clear();
    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin");
    #[cfg(not(unix))]
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    for key in MCP_BYPASS_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            cmd.env(key, val);
        }
    }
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

/// The environment a confined command gets besides the policy's own (`TMPDIR`, caches): the
/// sanitized `PATH`, the policy's `HOME`, Tamma's agent-session marker, a plain pager, and the
/// [`CONFINED_ENV_ALLOWLIST`] variables read through `var`. Nothing else: no credentials,
/// tokens (`NPM_TOKEN`, `GH_TOKEN` ...), loader variables or Tamma session secrets. The agent's
/// shell commands ([`run_confined`]) and Tamma's own runs of the project checks
/// ([`CommandSandbox::check_command`]) both get exactly this.
///
/// `HOME` is the user's real home folder, not a separate one: what protects it is the
/// policy's deny list (`.ssh`, `.aws`, `.config`, `.npmrc`, Cargo credentials, `.tamma`,
/// `.claude*`, `.env` files), not a different path.
#[cfg(unix)]
pub fn confined_env(
    home: &Path,
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    if let Some(raw_path) = var("PATH").and_then(|v| v.into_string().ok()) {
        let clean = tamma_core::tool_path::sanitize(&raw_path);
        if !clean.is_empty() {
            env.push(("PATH".into(), clean.into()));
        }
    }
    env.push(("HOME".into(), home.as_os_str().to_owned()));
    env.push((tamma_core::AGENT_SESSION_ENV.into(), "1".into()));
    env.push((crate::launch_env::AGENT_GIT_PAGER.into(), "cat".into()));
    env.push(("PAGER".into(), "cat".into()));
    for &(key, val) in crate::launch_env::AGENT_GIT_GUARD_ENV {
        env.push((key.into(), val.into()));
    }
    for key in CONFINED_ENV_ALLOWLIST {
        if let Some(val) = var(key) {
            env.push(((*key).into(), val));
        }
    }
    env
}

/// Keeps the network a check's local servers live in (Linux bwrap) until the check ends.
#[cfg(unix)]
pub struct CheckNetwork {
    _network: Option<TurnNetwork>,
}

#[cfg(unix)]
impl std::fmt::Debug for CheckNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckNetwork")
            .field("own_network", &self._network.is_some())
            .finish()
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
        // Refuse if any recorded canonical directory disappeared or was swapped through a
        // symlink (for example, an earlier command replacing an ancestor with a link).
        let resolves_to_self = |p: &Path| {
            std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
                && std::fs::canonicalize(p).is_ok_and(|real| real == p)
        };
        if !resolves_to_self(&cfg.run_root)
            || !resolves_to_self(&cfg.scratch)
            || cfg
                .write_roots
                .as_deref()
                .is_some_and(|roots| !roots.iter().all(|r| resolves_to_self(r)))
        {
            return Err(Unavailable::PolicyInvalid);
        }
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
        if let Some(roots) = &cfg.write_roots {
            builder = builder.write_roots(roots.clone());
        }
        if cfg.read_only_run_root {
            builder = builder.read_only_run_root();
        }
        builder = match &cfg.network {
            CommandNetwork::Off => builder,
            CommandNetwork::HostLoopback { tamma_ports_file } => {
                // Missing or unreadable: the turn is over or its list is stale; refuse.
                let ports = tamma_core::tamma_ports::read_published(tamma_ports_file)
                    .map_err(|_| Unavailable::PolicyInvalid)?;
                builder.local_servers().tamma_ports(ports)
            }
            #[cfg(target_os = "linux")]
            CommandNetwork::RunNetwork(id) => builder.run_network(*id),
        };
        let policy = builder.build().map_err(|_| Unavailable::PolicyInvalid)?;

        // Claude Code's cwd write targets its private temp folder, which the sandbox denies:
        // relay it through the scratch folder instead (see `CwdRelay`).
        let mut cwd_relay: Option<CwdRelay> = None;
        let (program, args): (PathBuf, Vec<OsString>) = if cmd_args.len() == 1 {
            let mut command = cmd_args[0].clone();
            if let Some(tmpdir) = cfg.claude_tmpdir.as_deref() {
                if let Some((rewritten, relay)) =
                    CwdRelay::rewrite(&command, tmpdir, policy.scratch())?
                {
                    command = rewritten;
                    cwd_relay = Some(relay);
                }
            }
            (
                single_command_shell(std::env::var_os("SHELL").as_deref()),
                vec![OsString::from("-c"), command],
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
        // On Linux, block `SIGTERM` BEFORE starting any helper thread (`relay_stdin`,
        // `StderrRelay`) so a `SIGTERM` during turn teardown can never kill the launcher
        // mid-flight and release `MountLease`'s shared lock while `bwrap` is still live.
        // The `sigwait` thread forwards `SIGKILL` to `bwrap`'s PID once spawned, guaranteeing
        // `verified.child().wait()` reaps `bwrap` before `MountLease` drops. The sandbox probe
        // restores an unblocked signal mask right before `exec` so confined commands keep normal
        // signal delivery.
        //
        // Residual `SIGKILL` note: if the launcher itself is hit with uncaught `SIGKILL`, the
        // kernel releases its shared lock immediately while `bwrap` terminates via
        // `--die-with-parent`; `LauncherGuard::drop`, daemon startup cleanup, or the next
        // command sweeps any empty mount-point directories once no other sandbox holds the lock.
        #[cfg(target_os = "linux")]
        let (term_received, bwrap_pid) = {
            use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
            let term_received = Arc::new(AtomicBool::new(false));
            let bwrap_pid = Arc::new(AtomicI32::new(0));
            let mut mask = nix::sys::signal::SigSet::empty();
            mask.add(nix::sys::signal::Signal::SIGTERM);
            if mask.thread_block().is_ok() {
                let term_flag = Arc::clone(&term_received);
                let pid_slot = Arc::clone(&bwrap_pid);
                let _ = std::thread::Builder::new()
                    .name("tamma-sandbox-sigterm".into())
                    .spawn(move || {
                        if mask.wait().is_ok() {
                            term_flag.store(true, Ordering::SeqCst);
                            let pid = pid_slot.load(Ordering::SeqCst);
                            if pid > 0 {
                                let _ = nix::sys::signal::kill(
                                    nix::unistd::Pid::from_raw(pid),
                                    nix::sys::signal::Signal::SIGKILL,
                                );
                            }
                        }
                    });
            }
            (term_received, bwrap_pid)
        };
        // A stdin or stderr naming a file the sandbox hides (Claude Code's FIFOs in its private
        // temp folder) is one the command cannot even `fstat`: node aborts on it. Both reach
        // the command as pipes the launcher relays instead (`confined_stdio`).
        if confined_stdio::stdin_needs_relay(&[policy.run_root(), policy.scratch()]) {
            let relayed = confined_stdio::relay_stdin().map_err(|_| Unavailable::SpawnFailed)?;
            cmd.stdin(Stdio::from(relayed));
        } else {
            cmd.stdin(Stdio::inherit());
        }
        cmd.stderr(Stdio::piped());

        for (key, value) in confined_env(policy.home(), |k| {
            if k == "PATH" {
                cfg.confined_path
                    .as_deref()
                    .map(OsString::from)
                    .or_else(|| std::env::var_os("PATH"))
            } else {
                std::env::var_os(k)
            }
        }) {
            cmd.env(key, value);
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

        #[cfg(target_os = "linux")]
        if term_received.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(128 + 15);
        }
        let mut verified = cmd.spawn()?;
        let _receipt = verified.receipt();
        #[cfg(target_os = "linux")]
        {
            let pid = i32::try_from(verified.child().id()).unwrap_or(0);
            bwrap_pid.store(pid, std::sync::atomic::Ordering::SeqCst);
            if term_received.load(std::sync::atomic::Ordering::SeqCst) && pid > 0 {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
        // Record the per-turn wrapper-seen handshake into the pre-created `(dev, ino)`-verified
        // marker AFTER `tamma-sandbox` has confirmed confinement. If the handshake channel was
        // tampered with, immediately kill and reap the confined child before failing closed.
        if let Err(e) =
            write_verified_seen_marker(&cfg.seen_marker, cfg.seen_marker_id, &cfg.seen_nonce)
        {
            #[cfg(target_os = "linux")]
            bwrap_pid.store(0, std::sync::atomic::Ordering::SeqCst);
            let _ = verified.child().kill();
            let _ = verified.child().wait();
            return Err(e);
        }
        let stderr_relay = verified
            .child()
            .stderr
            .take()
            .map(|e| confined_stdio::StderrRelay::start(std::os::fd::OwnedFd::from(e)));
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
            .map_err(|_| Unavailable::SpawnFailed);
        #[cfg(target_os = "linux")]
        bwrap_pid.store(0, std::sync::atomic::Ordering::SeqCst);
        if let Some(relay) = stderr_relay {
            relay.finish();
        }
        let status = status?;
        if let Some(relay) = cwd_relay {
            relay.deliver();
        }
        // Explicitly drop `verified` after `wait()` so its `MountLease` releases the shared
        // lock and sweeps any empty Linux bwrap mount points before `run_confined` returns.
        drop(verified);
        #[cfg(target_os = "linux")]
        if term_received.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(128 + 15);
        }
        Ok(match status.code() {
            Some(c) => c,
            None => status.signal().map_or(1, |sig| 128 + sig),
        })
    }
}

/// Claude Code ends every Bash command with `&& pwd -P >| <CLAUDE_CODE_TMPDIR>/claude-*-cwd` and
/// reads that file once the command exits. Its temp folder is private (#474), so the launcher
/// rewrites that last write to a fresh relay file in the turn's scratch folder, runs the command,
/// then copies the relayed cwd into the real cwd file itself:
///
/// * only the exact trailing `&& pwd -P >| <file>` (or `>`) is rewritten, where `<file>` is one
///   shell word naming a `claude-*-cwd` file directly inside the private folder; anything else is
///   left untouched (and any write into the private folder stays denied by the sandbox);
/// * the confined shell still runs `pwd -P` itself, so `cd` inside the command is honoured, and
///   the command's exit status is unchanged (no `pwd` runs, and no cwd is written, on failure);
/// * the relay is read without following links, must be one regular, singly-linked file of at
///   most [`CWD_RELAY_MAX`] bytes holding one absolute path to an existing folder.
///
/// The confined command could already write any cwd it liked, so the relay gives it nothing new,
/// while the private folder stays out of its reach entirely.
#[cfg(unix)]
#[derive(Debug)]
struct CwdRelay {
    /// Relay file in the scratch folder the confined shell writes `pwd -P` to.
    relay: PathBuf,
    /// The real cwd file inside Claude Code's private temp folder.
    target: PathBuf,
}

#[cfg(unix)]
impl CwdRelay {
    const SUFFIX: &'static str = " && pwd -P >";

    /// The cwd file a Claude-shaped `command` writes, if it is a `claude-*-cwd` file directly in
    /// `tmpdir`, with the command up to that write.
    fn claude_cwd_target<'a>(command: &'a str, tmpdir: &Path) -> Option<(&'a str, PathBuf)> {
        let idx = command.rfind(Self::SUFFIX)?;
        let head = &command[..idx];
        let rest = &command[idx + Self::SUFFIX.len()..];
        let rest = rest.strip_prefix('|').unwrap_or(rest).trim();
        let mut words = shlex::split(rest)?;
        if words.len() != 1 {
            return None;
        }
        let word = words.pop()?;
        // Spelled plainly: absolute, no `.`/`..`/empty segments, so the file sits directly in
        // the folder, by name.
        let plain = word.starts_with('/')
            && word
                .split('/')
                .skip(1)
                .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
        let target = PathBuf::from(word);
        let name = target.file_name()?.to_str()?;
        let valid_name = name.len() > "claude--cwd".len()
            && name.starts_with("claude-")
            && name.ends_with("-cwd")
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !valid_name || !plain {
            return None;
        }
        // The folder Claude Code names may be spelled differently (`/tmp` vs `/private/tmp`).
        let parent = target.parent()?;
        if parent != tmpdir {
            let canon_parent = std::fs::canonicalize(parent).ok()?;
            let canon_tmpdir = std::fs::canonicalize(tmpdir).ok()?;
            if canon_parent != canon_tmpdir {
                return None;
            }
        }
        Some((head, tmpdir.join(name)))
    }

    /// The command with its cwd write sent to a new relay file in `scratch`, or `None` (command
    /// untouched) when it is not Claude-shaped.
    fn rewrite(
        command: &OsString,
        tmpdir: &Path,
        scratch: &Path,
    ) -> Result<Option<(OsString, Self)>, Unavailable> {
        let Some((head, target)) = command
            .to_str()
            .and_then(|c| Self::claude_cwd_target(c, tmpdir))
        else {
            return Ok(None);
        };
        let relay = scratch.join(format!(".tamma-cwd-{}", random_hex(16)?));
        let relay_s = single_quote(relay.to_str().ok_or(Unavailable::PolicyNotExpressible)?)?;
        let rewritten = format!("{head} && pwd -P >| {relay_s}");
        Ok(Some((OsString::from(rewritten), Self { relay, target })))
    }

    /// The relayed cwd, if the relay holds exactly one absolute path to an existing folder.
    fn read_relay(&self) -> Option<String> {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(&self.relay)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > CWD_RELAY_MAX {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(CWD_RELAY_MAX + 1).read_to_end(&mut bytes).ok()?;
        // Something may have appended after the `fstat` above.
        if bytes.len() as u64 > CWD_RELAY_MAX {
            return None;
        }
        let text = String::from_utf8(bytes).ok()?;
        let cwd = text.strip_suffix('\n').unwrap_or(&text);
        let valid = !cwd.is_empty()
            && !cwd.contains(['\n', '\r', '\0'])
            && Path::new(cwd).is_absolute()
            && Path::new(cwd).is_dir();
        valid.then(|| cwd.to_owned())
    }

    /// After the confined command exits: copies a valid relayed cwd into the real cwd file and
    /// removes the relay. Writes nothing when the command never reached its `pwd -P`.
    fn deliver(self) {
        if let Some(cwd) = self.read_relay() {
            if write_private_file_atomic(&self.target, format!("{cwd}\n").as_bytes(), 0o600)
                .is_err()
            {
                tracing::warn!("could not write Claude Code's cwd file");
            }
        }
    }
}

#[cfg(unix)]
impl Drop for CwdRelay {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.relay);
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

/// Creates `dir` as a new owner-only (`0o700`) folder; fails if anything is already there.
#[cfg(unix)]
fn create_private_dir_new(dir: &Path) -> Result<(), Unavailable> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .map_err(|_| Unavailable::StateDir)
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

    // The launcher config's marker identity is `(dev, ino)`, a Unix-only shape.
    #[cfg(unix)]
    fn launcher_config(write_roots: Option<Vec<PathBuf>>) -> LauncherConfig {
        LauncherConfig {
            probe: "/p/tammad".into(),
            state_root: "/s".into(),
            home: "/h".into(),
            run_root: "/s/run".into(),
            scratch: "/s/tmp".into(),
            write_roots,
            read_only_run_root: false,
            read_only: Vec::new(),
            failure_marker: "/s/l/1.failed".into(),
            failure_marker_id: MarkerIdentity { dev: 1, ino: 2 },
            seen_marker: "/s/l/1.seen".into(),
            seen_marker_id: MarkerIdentity { dev: 1, ino: 3 },
            seen_nonce: "n".into(),
            pgids_dir: "/s/l/1.pgids".into(),
            claude_tmpdir: None,
            confined_path: None,
            mcp_bypass: None,
            network: CommandNetwork::Off,
        }
    }

    /// The test-platform benchmark kit's view of the launcher (see [`LauncherConfig`]): where the
    /// config file lives, the fields it reads and copies, and the `tamma-sandbox-exec` arguments
    /// it passes. A failure here is deliberate: change the kit in Tam-ma/test-platform in step,
    /// and tell its thread, before changing this test.
    #[cfg(unix)]
    #[test]
    fn test_platform_kit_contract_is_unchanged() {
        // Where the kit finds the config: `<state_root>/sandbox/launchers/<id>.json`
        // (`prepare_launcher` builds the path with these two functions).
        assert_eq!(
            launcher_config_path(&launchers_dir(Path::new("/s")), "abc"),
            PathBuf::from("/s/sandbox/launchers/abc.json")
        );
        assert_eq!(EXEC_MARKER, "tamma-sandbox-exec");

        // The fields the kit reads, with their JSON shapes.
        let cfg = launcher_config(Some(vec![PathBuf::from("/bench/out")]));
        let v = serde_json::to_value(&cfg).unwrap();
        for key in [
            "probe",
            "run_root",
            "scratch",
            "failure_marker",
            "seen_marker",
            "seen_nonce",
            "pgids_dir",
        ] {
            assert!(v[key].is_string(), "{key} must stay a string: {v}");
        }
        assert_eq!(v["write_roots"], serde_json::json!(["/bench/out"]));
        for key in ["failure_marker_id", "seen_marker_id"] {
            assert!(
                v[key]["dev"].is_u64() && v[key]["ino"].is_u64(),
                "{key} must stay {{dev, ino}}: {v}"
            );
        }

        // A copy the kit writes back, with its own markers, must still load: the contract fields
        // plus `state_root` and `home` (required today) and nothing else, and an unknown key a
        // newer or older Tamma may carry is ignored, never refused.
        let kit_copy = r#"{"probe":"/p/tammad","state_root":"/s","home":"/h","run_root":"/s/run","scratch":"/s/tmp","write_roots":["/bench/out"],"failure_marker":"/kit/1.failed","failure_marker_id":{"dev":7,"ino":8},"seen_marker":"/kit/1.seen","seen_marker_id":{"dev":7,"ino":9},"seen_nonce":"kit","pgids_dir":"/kit/1.pgids","future_field":1}"#;
        let back: LauncherConfig = serde_json::from_str(kit_copy).unwrap();
        assert_eq!(back.write_roots, Some(vec![PathBuf::from("/bench/out")]));
        assert_eq!(back.failure_marker, PathBuf::from("/kit/1.failed"));
        assert_eq!(back.pgids_dir, PathBuf::from("/kit/1.pgids"));

        // The arguments the kit passes.
        let args: Vec<OsString> = [
            "tamma-sandbox-exec",
            "--config",
            "/kit/1.json",
            "--failure-marker",
            "/kit/1.failed",
            "--failure-marker-dev",
            "7",
            "--failure-marker-ino",
            "8",
            "--",
            "sh",
            "-c",
            "true",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let parsed = parse_exec_args(&args).unwrap_or_else(|_| panic!("kit arguments refused"));
        assert_eq!(parsed.config_path, PathBuf::from("/kit/1.json"));
        assert_eq!(parsed.failure_marker, PathBuf::from("/kit/1.failed"));
        assert_eq!(
            parsed.failure_marker_id,
            Some(MarkerIdentity { dev: 7, ino: 8 })
        );
        assert_eq!(
            parsed.cmd_args,
            vec![OsString::from("sh"), "-c".into(), "true".into()]
        );
    }

    /// `TAMMA_SANDBOX_WRITE_ROOTS` unset: the launcher's config file is what it was before the
    /// variable existed, byte for byte. Set: the launcher reads the roots back.
    #[cfg(unix)]
    #[test]
    fn launcher_config_carries_write_roots_only_when_set() {
        let unset = serde_json::to_string(&launcher_config(None)).unwrap();
        assert_eq!(
            unset,
            r#"{"probe":"/p/tammad","state_root":"/s","home":"/h","run_root":"/s/run","scratch":"/s/tmp","read_only":[],"failure_marker":"/s/l/1.failed","failure_marker_id":{"dev":1,"ino":2},"seen_marker":"/s/l/1.seen","seen_marker_id":{"dev":1,"ino":3},"seen_nonce":"n","pgids_dir":"/s/l/1.pgids","claude_tmpdir":null,"mcp_bypass":null,"network":"off"}"#
        );
        let back: LauncherConfig = serde_json::from_str(&unset).unwrap();
        assert_eq!(back.write_roots, None);

        let roots = vec![PathBuf::from("/bench/a"), PathBuf::from("/bench/b")];
        let set = serde_json::to_string(&launcher_config(Some(roots.clone()))).unwrap();
        assert!(
            set.contains(r#""write_roots":["/bench/a","/bench/b"]"#),
            "{set}"
        );
        let back: LauncherConfig = serde_json::from_str(&set).unwrap();
        assert_eq!(back.write_roots, Some(roots));
    }

    /// A private folder and a scratch folder, canonical, for the cwd relay tests.
    #[cfg(unix)]
    fn relay_dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let tmpdir = base.join("launchers").join("id.tmp");
        let scratch = base.join("scratch");
        std::fs::create_dir_all(&tmpdir).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        (dir, tmpdir, scratch)
    }

    #[cfg(unix)]
    fn claude_shaped(inner: &str, cwd_file: &str) -> String {
        format!(
            "source /x/snapshot.sh 2>/dev/null || true && eval '{inner}' < /dev/null && pwd -P >| {cwd_file}"
        )
    }

    /// #474: only Claude Code's exact trailing cwd write, to a `claude-*-cwd` file directly in
    /// its private folder, is redirected; every other command is left exactly as it was.
    #[cfg(unix)]
    #[test]
    fn cwd_relay_rewrites_only_claude_codes_own_cwd_write() {
        let (_d, tmpdir, scratch) = relay_dirs();
        let t = tmpdir.display().to_string();
        let rewrite = |cmd: &str| {
            CwdRelay::rewrite(&OsString::from(cmd), &tmpdir, &scratch)
                .unwrap()
                .map(|(c, r)| (c.into_string().unwrap(), r))
        };

        for (cwd_file, name) in [
            (format!("{t}/claude-a1b2-cwd"), "claude-a1b2-cwd"),
            (format!("'{t}/claude-a1b2-cwd'"), "claude-a1b2-cwd"),
            (format!("\"{t}/claude-x_y.z-cwd\"  "), "claude-x_y.z-cwd"),
        ] {
            let cmd = claude_shaped("cd sub && echo hi", &cwd_file);
            let (out, relay) = rewrite(&cmd).unwrap_or_else(|| panic!("{cmd}"));
            assert_eq!(relay.target, tmpdir.join(name));
            assert_eq!(relay.relay.parent(), Some(scratch.as_path()));
            assert!(relay
                .relay
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(".tamma-cwd-"));
            assert_eq!(
                out,
                format!(
                    "source /x/snapshot.sh 2>/dev/null || true && eval 'cd sub && echo hi' < /dev/null && pwd -P >| '{}'",
                    relay.relay.display()
                )
            );
            assert!(!out.contains(&t), "{out}");
        }
        // `>` instead of `>|` is the same write.
        let cmd = format!("echo hi && pwd -P > {t}/claude-1-cwd");
        assert!(rewrite(&cmd).is_some());

        // A path with spaces, single-quoted the way a shell needs it.
        let spaced_base = tmpdir.parent().unwrap().join("with space.tmp");
        std::fs::create_dir_all(&spaced_base).unwrap();
        let cmd = claude_shaped(
            "echo hi",
            &format!("'{}/claude-s-cwd'", spaced_base.display()),
        );
        let (_, relay) = CwdRelay::rewrite(&OsString::from(&cmd), &spaced_base, &scratch)
            .unwrap()
            .unwrap();
        assert_eq!(relay.target, spaced_base.join("claude-s-cwd"));

        // Left untouched: the sandbox decides (and denies anything in the private folder).
        let untouched = [
            "echo hi".to_owned(),
            "ls -la && pwd".to_owned(),
            claude_shaped("echo hi", &format!("{t}/evil")),
            claude_shaped("echo hi", &format!("{t}/claude-cwd")),
            claude_shaped("echo hi", &format!("{t}/claude--cwd")),
            claude_shaped("echo hi", &format!("{t}/claude-a/b-cwd")),
            claude_shaped("echo hi", &format!("{t}/tasks/claude-a-cwd")),
            claude_shaped("echo hi", &format!("{t}/../claude-a-cwd")),
            claude_shaped("echo hi", &format!("{t}/./claude-a-cwd")),
            claude_shaped("echo hi", &format!("{t}/sub/../claude-a-cwd")),
            claude_shaped("echo hi", &format!("{t}/claude-$(id)-cwd")),
            claude_shaped("echo hi", &format!("{t}/claude-a-cwd; rm -rf x")),
            claude_shaped("echo hi", &format!("{t}/claude-a-cwd {t}/claude-b-cwd")),
            claude_shaped("echo hi", &format!("'{t}/claude-a-cwd")),
            claude_shaped("echo hi", "claude-a-cwd"),
            claude_shaped("echo hi", &format!("{}/claude-a-cwd", scratch.display())),
            claude_shaped("echo hi", "/tmp/claude-a-cwd"),
            format!("echo hi && pwd -P >> {t}/claude-a-cwd"),
            format!("echo hi; pwd -P >| {t}/claude-a-cwd"),
        ];
        for cmd in untouched {
            assert!(rewrite(&cmd).is_none(), "{cmd}");
        }
        // Not UTF-8: untouched.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut bytes =
                claude_shaped("echo \u{fffd}", &format!("{t}/claude-a-cwd")).into_bytes();
            bytes.push(0xff);
            assert!(
                CwdRelay::rewrite(&OsString::from_vec(bytes), &tmpdir, &scratch)
                    .unwrap()
                    .is_none()
            );
        }
        // A spelling of the private folder through a link still names that folder.
        let link = tmpdir.parent().unwrap().join("alias.tmp");
        std::os::unix::fs::symlink(&tmpdir, &link).unwrap();
        let cmd = claude_shaped("echo hi", &format!("{}/claude-l-cwd", link.display()));
        let (_, relay) = rewrite(&cmd).unwrap();
        assert_eq!(relay.target, tmpdir.join("claude-l-cwd"));
    }

    /// The launcher writes only a valid relayed cwd, never follows a planted link, and removes
    /// the relay either way; nothing is written when the command never ran its `pwd -P`.
    #[cfg(unix)]
    #[test]
    fn cwd_relay_delivers_only_a_valid_cwd_and_always_removes_the_relay() {
        let (_d, tmpdir, scratch) = relay_dirs();
        let relay_for = |name: &str| CwdRelay {
            relay: scratch.join(format!(".tamma-cwd-{name}")),
            target: tmpdir.join(format!("claude-{name}-cwd")),
        };
        let sub = scratch.parent().unwrap().join("project").join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        // A valid cwd (with `pwd`'s newline) is delivered, owner-only.
        let r = relay_for("ok");
        std::fs::write(&r.relay, format!("{}\n", sub.display())).unwrap();
        let (relay, target) = (r.relay.clone(), r.target.clone());
        r.deliver();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            format!("{}\n", sub.display())
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!relay.exists());

        // The command failed before `pwd -P`: no relay, no cwd file, nothing else written.
        let r = relay_for("failed");
        let target = r.target.clone();
        r.deliver();
        assert!(!target.exists());

        // Rejected contents: not delivered, relay removed.
        let secret = scratch.parent().unwrap().join("secret");
        std::fs::write(&secret, "top-secret").unwrap();
        let bad: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("relative", b"project/sub\n".to_vec()),
            ("missing", b"/no/such/folder\n".to_vec()),
            ("file", format!("{}\n", secret.display()).into_bytes()),
            (
                "twolines",
                format!("{0}\n{0}\n", sub.display()).into_bytes(),
            ),
            ("nul", format!("{}\0\n", sub.display()).into_bytes()),
            ("cr", format!("{}\r\n", sub.display()).into_bytes()),
            ("notutf8", vec![b'/', 0xff, b'\n']),
            ("huge", vec![b'/'; (CWD_RELAY_MAX + 1) as usize]),
        ];
        for (name, bytes) in bad {
            let r = relay_for(name);
            std::fs::write(&r.relay, bytes).unwrap();
            let (relay, target) = (r.relay.clone(), r.target.clone());
            r.deliver();
            assert!(!target.exists(), "{name}");
            assert!(!relay.exists(), "{name}");
        }

        // A planted link, a hard link to a file elsewhere, or a FIFO: never read.
        let r = relay_for("symlink");
        std::fs::write(scratch.join("cwd-src"), format!("{}\n", sub.display())).unwrap();
        std::os::unix::fs::symlink(scratch.join("cwd-src"), &r.relay).unwrap();
        let target = r.target.clone();
        r.deliver();
        assert!(!target.exists());

        let r = relay_for("hardlink");
        std::fs::hard_link(scratch.join("cwd-src"), &r.relay).unwrap();
        let target = r.target.clone();
        r.deliver();
        assert!(!target.exists());

        let r = relay_for("fifo");
        nix::unistd::mkfifo(&r.relay, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let target = r.target.clone();
        r.deliver(); // must not block
        assert!(!target.exists());

        // A link where the cwd file goes is replaced, not followed.
        let r = relay_for("swap");
        let outside = scratch.parent().unwrap().join("outside-target");
        std::fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, &r.target).unwrap();
        std::fs::write(&r.relay, format!("{}\n", sub.display())).unwrap();
        let target = r.target.clone();
        r.deliver();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert!(std::fs::symlink_metadata(&target).unwrap().is_file());
    }

    /// Dropping the launcher guard removes Claude Code's private temp folder with everything in
    /// it, along with the turn's other launcher files.
    #[cfg(unix)]
    #[test]
    fn launcher_guard_drop_removes_claude_codes_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let claude_tmpdir = base.join("id.tmp");
        create_private_dir_new(&claude_tmpdir).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&claude_tmpdir)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Never reuses a folder that is already there.
        assert!(create_private_dir_new(&claude_tmpdir).is_err());
        std::fs::create_dir_all(claude_tmpdir.join("claude-501/p/s/tasks")).unwrap();
        std::fs::write(claude_tmpdir.join("claude-501/p/s/tasks/t.output"), "x").unwrap();
        std::fs::write(claude_tmpdir.join("claude-ab-cwd"), "/x\n").unwrap();
        let pgids_dir = base.join("id.pgids");
        std::fs::create_dir_all(&pgids_dir).unwrap();
        let scratch = base.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let guard = LauncherGuard {
            script_path: base.join("id.sh"),
            config_path: base.join("id.json"),
            failure_marker: base.join("id.failed"),
            failure_marker_id: MarkerIdentity { dev: 0, ino: 0 },
            seen_marker: base.join("id.seen"),
            seen_marker_id: MarkerIdentity { dev: 0, ino: 0 },
            seen_nonce: String::new(),
            pgids_dir: pgids_dir.clone(),
            scratch: scratch.clone(),
            claude_tmpdir: claude_tmpdir.clone(),
            state_root: PathBuf::new(),
            mount_cleanup_folders: Vec::new(),
            local_servers: LocalServers::Off,
            local_servers_unavailable: None,
            _network: None,
            _tamma_ports: None,
        };
        assert_eq!(guard.claude_tmpdir(), claude_tmpdir.as_path());
        assert!(!guard.claude_tmpdir().starts_with(guard.scratch()));
        drop(guard);
        assert!(!claude_tmpdir.exists());
        assert!(!pgids_dir.exists());
        assert!(
            scratch.exists(),
            "the scratch folder is not the launcher's to remove"
        );
    }

    /// A half-made launcher (`prepare_launcher` stopped at an `EEXIST`, say) removes only what
    /// it created: a path it never set is left alone, whatever is there.
    #[cfg(unix)]
    #[test]
    fn a_half_made_launcher_removes_only_what_it_created() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let made = base.join("id.failed");
        std::fs::write(&made, b"").unwrap();
        let pgids_dir = base.join("id.pgids");
        std::fs::create_dir(&pgids_dir).unwrap();
        std::fs::write(pgids_dir.join("keep.json"), b"{}").unwrap();
        let claude_tmpdir = base.join("id.tmp");
        std::fs::create_dir(&claude_tmpdir).unwrap();
        std::fs::write(claude_tmpdir.join("keep"), b"x").unwrap();
        // Refuses to reuse what is already there, so `prepare_launcher` stops before setting it.
        assert!(create_private_dir_new(&pgids_dir).is_err());
        let guard = LauncherGuard {
            script_path: PathBuf::new(),
            config_path: PathBuf::new(),
            failure_marker: made.clone(),
            failure_marker_id: MarkerIdentity { dev: 0, ino: 0 },
            seen_marker: PathBuf::new(),
            seen_marker_id: MarkerIdentity { dev: 0, ino: 0 },
            seen_nonce: String::new(),
            pgids_dir: PathBuf::new(),
            scratch: base.join("scratch"),
            claude_tmpdir: PathBuf::new(),
            state_root: PathBuf::new(),
            mount_cleanup_folders: Vec::new(),
            local_servers: LocalServers::Off,
            local_servers_unavailable: None,
            _network: None,
            _tamma_ports: None,
        };
        drop(guard);
        assert!(!made.exists());
        assert!(pgids_dir.join("keep.json").exists());
        assert!(claude_tmpdir.join("keep").exists());
    }

    /// The turn's network failing to start leaves the turn on the plain sandbox, with its reason;
    /// the turn still gets its launcher, so its commands stay confined.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_turn_whose_network_cannot_start_gets_the_plain_sandbox_and_says_why() {
        let given = TurnLocalServers::own_network_or_off(Err(Unavailable::SpawnFailed));
        assert_eq!(given.local_servers, LocalServers::Off);
        assert!(given.network.is_none());
        assert_eq!(given.unavailable, Some(Unavailable::SpawnFailed.code()));
    }

    #[test]
    fn the_turns_act_event_says_its_commands_got_no_local_servers() {
        let controller = TurnSandboxController::new();
        controller.local_servers_unavailable("spawn_failed");
        assert!(
            controller.profile().is_none(),
            "no sandbox, nothing to amend"
        );
        controller.lock().profile = Some(serde_json::json!({"localServers": "private"}));
        controller.local_servers_unavailable("spawn_failed");
        assert_eq!(
            controller.profile(),
            Some(serde_json::json!({
                "localServers": "off",
                "localServersUnavailable": "spawn_failed",
            }))
        );
    }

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
        assert_eq!(ctl.confinement(), TurnConfinement::Unsandboxed);
        assert!(!ctl.is_verified());
        assert!(!ctl.is_latched_failed());
        assert!(ctl.take_pending_handshake_retry());
        assert!(!ctl.take_pending_handshake_retry());
        ctl.reset_for_attempt();
        assert!(ctl.take_pending_handshake_retry());
        ctl.latch_failed();
        assert_eq!(ctl.confinement(), TurnConfinement::Failed);
        assert!(!ctl.is_verified());
        assert!(ctl.is_latched_failed());
    }

    #[test]
    fn read_only_turn_policy_only_allows_scratch_writes_and_round_trips_launcher_flag() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".tamma");
        let run_root = dir.path().join("project");
        let scratch = state.join("scratch");
        std::fs::create_dir_all(&run_root).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();

        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run_root.clone(),
                scratch: scratch.clone(),
                home,
                state_root: state,
            },
        )
        .read_only_run_root()
        .build()
        .expect("read-only turn policy");
        assert!(policy.is_read_only_run_root());
        assert!(policy.write_roots().is_none());
        let _ = run_root;
        let _ = scratch;

        #[cfg(unix)]
        {
            let mut cfg = launcher_config(None);
            let plain = serde_json::to_value(&cfg).unwrap();
            assert!(
                plain.get("read_only_run_root").is_none(),
                "false flag is omitted so existing configs stay unchanged"
            );
            cfg.read_only_run_root = true;
            let encoded = serde_json::to_string(&cfg).unwrap();
            let decoded: LauncherConfig = serde_json::from_str(&encoded).unwrap();
            assert!(decoded.read_only_run_root);
        }
    }
}

#[cfg(all(test, unix))]
mod launcher_lifetime_tests;

#[cfg(unix)]
mod confined_stdio;
