//! Daemon bootstrap, accept loop and graceful drain.
//!
//! Startup order (readiness is only advertised once every step succeeded):
//! 1. take the single-instance lock on the canonical state root;
//! 2. open the store (WAL recovery, migrations, blob reconciliation) and runtime subsystems;
//! 3. remove any stale endpoint (safe: we hold the lock) and bind the local listener;
//! 4. publish `daemon.pid` attach metadata and immediately enter the accept loop.
//!
//! Shutdown (signal or `daemon.shutdown`): stop accepting, let connections finish admitted
//! requests within the drain timeout, drain and join the store writer, unlink the endpoint,
//! remove `daemon.pid`, and only then release the lock.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tamma_core::{StateRoot, PROTOCOL_VERSION};
use tamma_store::{Store, StoreConfig, StoreError};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::ipc::codec::{Frame, FrameCodec};
use crate::ipc::router::{serve_connection, ServerState};
use crate::ipc::rpc::{Response, RpcError};
use crate::ipc::transport::Listener;
use crate::lock::{InstanceLock, LockError, PidInfo};

/// Daemon settings.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub decision_engine: Option<Arc<dyn tamma_decide::DecisionEngine>>,
    pub state_root: StateRoot,
    pub store: StoreConfig,
    /// Concurrent client connections; extra connections get `Overloaded` and are closed.
    pub max_connections: usize,
    /// Time allowed for connections to finish admitted work on shutdown.
    pub drain_timeout: Duration,
    /// Time a new connection has to complete `daemon.hello`.
    pub hello_timeout: Duration,
    /// Where managed worktrees and the registry live (default `TAMMA_HOME/worktrees`).
    pub workspace: tamma_git::WorkspaceConfig,
    /// Extra directories terminals may start in besides managed worktrees.
    pub workspace_roots: Vec<PathBuf>,
    /// Terminal supervisor limits.
    pub pty: tamma_pty::SupervisorConfig,
    /// Provider hub settings (default `TAMMA_HOME/providers`, official harness drivers).
    pub providers: tamma_providers::HubConfig,
    /// Workflow runtime settings (default `TAMMA_HOME/workflows`). Its `ports` are used only
    /// when `workflow_ports_injected` is set; otherwise the daemon binds production ports
    /// (provider-backed agents and orchestrator chat when a provider hub is open).
    pub workflows: tamma_workflows::WorkflowsConfig,
    /// Use `workflows.ports` as given (deterministic tests). Unset workspace / hub ports are
    /// still filled from the daemon's own services.
    pub workflow_ports_injected: bool,
    /// Schedule ticker period (`None` disables the background ticker).
    pub schedule_tick: Option<Duration>,
    /// Connector runtime settings (default `TAMMA_HOME/connectors`). The provider transport
    /// uses HTTPS unless TAMMA_CONNECTORS_OFFLINE=1; effects are governed by the D4 Action Catalog whenever the
    /// workflow runtime is open.
    pub connectors: tamma_connectors::ConnectorsConfig,
    /// Record Tamma's own acts (every program it starts) in the store. The recorder is one per
    /// process, so a test binary that starts many daemons leaves it off ([`DaemonConfig::new`])
    /// and a test about own acts turns it on.
    pub record_own_acts: bool,
    /// Where the Fast-decisions (Jev) key is kept when no connectors vault is set; `None` with
    /// neither: the OS keychain. A test binary gets an in-memory store from [`DaemonConfig::new`].
    pub decision_vault: Option<Arc<dyn tamma_connectors::vault::SecretVault>>,
    /// Where the Saqr root key is kept when `saqr.root_key` is unset; `None`: the OS keychain.
    /// Never a file: with no readable keychain, remote access stays off. A test binary gets an
    /// in-memory store from [`DaemonConfig::new`].
    pub saqr_vault: Option<Arc<dyn tamma_connectors::vault::SecretVault>>,
    /// Thread runtime settings (default `TAMMA_HOME/threads`, global catalog layer
    /// `TAMMA_HOME`, trusted import keys from `TAMMA_HOME/import-trust.toml`). The daemon
    /// binds its provider hub, Git workspace and D4 governance when they are open.
    pub threads: tamma_threads::ThreadsConfig,
    /// Native Lawh settings (default `TAMMA_HOME/lawh`). Gate resumes are delivered to the
    /// workflow runtime when it is open.
    pub lawh: tamma_lawh::LawhConfig,
    /// Lawh is only for people signed in with a Tamma account: while signed out every `lawh.*`
    /// call is refused (`LAWH.SIGNED_OUT`). On by default; [`DaemonConfig::new`] turns it off in
    /// test binaries so suites that drive Lawh directly need no seat.
    pub lawh_sign_in_required: bool,
    /// The Orchestrator's gate before heavy steps (`machine.load.check`'s limits). On by
    /// default; [`DaemonConfig::new`] turns it off in test binaries, whose runners' load and
    /// free disk are not the person's.
    pub load_gate: bool,
    /// Hosted Lawh app origin (`TAMMA_LAWH_URL`, https; loopback http for tests). `None`: no
    /// hosted mirror, signed-in people use this computer's Lawh only.
    pub lawh_hosted_origin: Option<String>,
    /// Where the published flow definitions come from ([`crate::flow_store`]). `None` in test
    /// binaries, so no test asks the live store: no flows unless the test provides them.
    pub flow_store: Option<crate::flow_store::FlowStoreConfig>,
    /// Tamma Saqr settings (default `TAMMA_HOME/saqr`). Authorized remote commands commit
    /// to the event store under the device's remote principal.
    pub saqr: tamma_saqr::SaqrConfig,
    /// Native runtime settings (Epic D11; default `TAMMA_HOME/native`, platform backends).
    pub native: tamma_computer_use::RuntimeConfig,
    /// The consent-surface executable (the Desktop app binary). Human approval for native
    /// methods is accepted only from peers running exactly this executable; `None` (default)
    /// disables human consent, so every consent-gated native call is refused.
    pub native_consent_executable: Option<PathBuf>,
    /// Optional per-launch user-session capability secret supplied by Desktop at startup
    /// (via `--user-session-stdin`). When `None`, `start()` mints a fresh secret in memory.
    pub user_session_secret: Option<crate::ipc::UserSessionSecret>,
    /// Launched by Tamma Desktop (`--desktop-child`): reported in `daemon.status` so the app can
    /// tell its own service from one started on the command line. The binary also stops this
    /// daemon when the app that launched it exits ([`crate::parent_watch`]).
    pub desktop_child: bool,
    /// Drain once the process that launched this daemon exits ([`crate::parent_watch`]); the
    /// `tammad` binary sets it for `--desktop-child`. Never for command-line or unattended use.
    pub watch_parent: bool,
    /// The launching app's pid ([`crate::parent_watch::DESKTOP_PID_ENV`]), when it passed one.
    pub expected_parent: Option<u32>,
    /// Keep the state root lock (and `daemon.pid`) after the drain, for
    /// [`RunningDaemon::wait_holding_lock`] to hand over. The `tammad` binary sets it so no
    /// successor starts beside blocking work still winding down; embedders release at once.
    pub hold_lock_after_drain: bool,
    /// D2-6 self-healing thresholds and watchdog period.
    pub health: crate::telemetry::HealthConfig,
    /// Tamma AI remote workflow Brain client (default `TAMMA_HOME/brain`, honouring
    /// `TAMMA_BRAIN_URL`). Free mode (the default) never opens a network connection.
    pub brain: tamma_brain_client::BrainConfig,
    /// Inject the `tamma mcp` control-plane bridge into every provider turn when
    /// `providers.default_mcp_servers` is empty and the `tamma` CLI can be located (Wave 13D).
    pub inject_tamma_mcp: bool,
    /// Secret providers: this computer's keychain (writable) and 1Password (read-only). Shared
    /// by connector credentials, the Fast decisions key, account credentials and secret
    /// requests.
    pub secrets: Arc<tamma_secrets::SecretRegistry>,
    /// The bundled `tamma` CLI that the default-on pre-commit secret check runs in local
    /// projects (default: the `tamma` next to this executable, never `PATH` or
    /// `TAMMA_CLI_BIN`). `None` installs no hook.
    pub secret_hook_cli: Option<PathBuf>,
    /// Executable hosting `tamma-sandbox-probe` / `tamma-sandbox-exec` (`tammad` or `tamma` in
    /// production; `None` by default inside Rust test binaries unless a test sets it explicitly).
    pub sandbox_probe: Option<PathBuf>,
    /// Person's home folder for building OS sandbox deny rules (`~/.ssh`, `~/.claude*`, etc.).
    pub sandbox_home: Option<PathBuf>,
    /// Reaches nothing of this computer's own ([`Self::hermetic`], and every config a test
    /// binary makes): secrets, sign-in tokens and secret-scan keys stay in memory, the login
    /// keychain is never opened, and this computer's identity is never read.
    pub hermetic: bool,
}

/// Environment variable naming the `tamma` CLI used for the injected MCP bridge.
pub const TAMMA_CLI_ENV: &str = "TAMMA_CLI_BIN";

/// Locates the `tamma` CLI: an explicit (non-empty) path first, else a `tamma` executable
/// next to `current_exe` (or `current_exe` itself when it is the CLI).
pub fn resolve_tamma_cli(
    explicit: Option<std::ffi::OsString>,
    current_exe: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = current_exe?;
    let name = if cfg!(windows) { "tamma.exe" } else { "tamma" };
    if exe.file_name().is_some_and(|n| n == name) {
        return Some(exe);
    }
    let sibling = exe.parent()?.join(name);
    sibling.is_file().then_some(sibling)
}

/// The `tamma mcp` stdio server bound to this state root, as injected into provider turns.
///
/// Same argv as `tamma_mcp::tamma_mcp_spec` (which depends on this crate, so it cannot be
/// reused here): attach-only (`--no-bootstrap`), all read-only tools.
///
/// This is the only MCP server a harness is given. The person's added MCP servers are never
/// injected: the agent reaches them through this server's `tamma_mcp_list_servers`,
/// `tamma_mcp_list_tools` and `tamma_mcp_call` tools, and the daemon runs them
/// (`crate::mcp_servers`).
pub fn tamma_mcp_spec(
    cli: &std::path::Path,
    root: &StateRoot,
) -> tamma_providers::driver::McpServerSpec {
    tamma_providers::driver::McpServerSpec::new("tamma", cli.to_string_lossy())
        .arg("--home")
        .arg(root.path().to_string_lossy())
        .arg("--no-bootstrap")
        .arg("mcp")
        .env(tamma_core::AGENT_SESSION_ENV, "1")
}

/// Environment variable naming the consent-surface executable (see
/// [`DaemonConfig::native_consent_executable`]); the `--consent-executable` flag wins over it.
pub const CONSENT_EXECUTABLE_ENV: &str = "TAMMA_CONSENT_EXECUTABLE";

/// Resolves the consent executable from an explicit flag value, then the environment value.
/// Empty values are treated as unset.
pub fn resolve_consent_executable(
    flag: Option<PathBuf>,
    env: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    flag.filter(|p| !p.as_os_str().is_empty())
        .or_else(|| env.filter(|v| !v.is_empty()).map(PathBuf::from))
}

impl DaemonConfig {
    /// The Saqr settings with the root-key store bound: `saqr.root_key` when set, else
    /// `saqr_vault`, else the OS keychain scoped to this state root. Never a file.
    pub(crate) fn saqr_config(&self) -> tamma_saqr::SaqrConfig {
        let mut saqr = self.saqr.clone();
        if saqr.root_key.is_none() {
            let vault = self.saqr_vault.clone().unwrap_or_else(|| {
                Arc::new(crate::decisions::keychain::Keychain::saqr(
                    crate::decisions::keychain::scope(self.state_root.path()),
                ))
            });
            saqr.root_key = Some(Arc::new(crate::saqr_key::VaultRootKey(vault)));
        }
        saqr
    }

    /// Sets the consent-surface executable (canonicalized at start; a missing path disables
    /// human consent rather than failing startup).
    pub fn with_native_consent_executable(mut self, path: Option<PathBuf>) -> Self {
        self.native_consent_executable = path;
        self
    }

    /// Sets the per-launch user-session capability secret supplied by Desktop at startup.
    pub fn with_user_session_secret(
        mut self,
        secret: Option<crate::ipc::UserSessionSecret>,
    ) -> Self {
        self.user_session_secret = secret;
        self
    }

    /// Marks a daemon Tamma Desktop launched (`--desktop-child`).
    pub fn with_desktop_child(mut self, desktop_child: bool) -> Self {
        self.desktop_child = desktop_child;
        self
    }

    /// Stops this daemon once the process that launched it exits; `expected` is that process's
    /// pid when the launcher passed it.
    /// See [`DaemonConfig::hold_lock_after_drain`].
    pub fn with_lock_held_after_drain(mut self) -> Self {
        self.hold_lock_after_drain = true;
        self
    }

    pub fn with_parent_watch(mut self, expected: Option<u32>) -> Self {
        self.watch_parent = true;
        self.expected_parent = expected;
        self
    }

    /// Sets the executable hosting the internal OS sandbox probe and launcher (`#316`).
    pub fn with_sandbox_probe(mut self, probe: Option<PathBuf>) -> Self {
        self.sandbox_probe = probe;
        self
    }

    /// Sets the home directory used when building OS sandbox policies (useful in tests so they
    /// never touch the developer's real home directory).
    pub fn with_sandbox_home(mut self, home: Option<PathBuf>) -> Self {
        self.sandbox_home = home;
        self
    }

    pub fn new(state_root: StateRoot) -> Self {
        // A test binary never reaches the real keychain: its secrets stay in memory.
        Self::for_harness(state_root, tamma_core::os_keychain::is_test_harness())
    }

    /// A daemon on a throwaway home that reaches nothing of this computer's own, as a test
    /// binary's does ([`Self::hermetic`] is set): secrets stay in memory (no keychain, no
    /// 1Password), no flow store, and no machine-load gate. `tammad store-smoke` runs the shipped
    /// binary this way.
    pub fn hermetic(state_root: StateRoot) -> Self {
        Self::for_harness(state_root, true)
    }

    fn for_harness(state_root: StateRoot, test_harness: bool) -> Self {
        let mut connectors = tamma_connectors::ConnectorsConfig::for_state_root(&state_root);
        if std::env::var("TAMMA_CONNECTORS_OFFLINE").as_deref() != Ok("1") {
            connectors.transport = Arc::new(tamma_connectors::http::HttpsTransport::default());
        }
        // Secret providers (this computer's keychain through `os_store`, and 1Password), shared
        // by connector credentials, the Fast-decisions key, account keys and secret requests.
        let secrets = Arc::new(crate::secret_providers::registry(
            &secret_scope(&state_root),
            test_harness,
        ));
        connectors.secrets = Some(secrets.clone());
        let env_secrets: Arc<dyn tamma_providers::env_secrets::EnvSecretStore> = if test_harness {
            Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default())
        } else {
            // Accounts' secret variables live in the OS keychain, never in a file.
            Arc::new(crate::provider_keychain::ProviderKeychain::for_state_root(
                state_root.path(),
            ))
        };
        let sign_in_keychain: Arc<dyn tamma_providers::sign_ins::KeychainItems> = if test_harness {
            Arc::new(tamma_providers::sign_ins::NoKeychainItems)
        } else {
            // Detecting existing sign-ins only checks that a keychain item exists.
            Arc::new(tamma_providers::sign_ins::SystemKeychainItems)
        };
        // The Juice sign-in lives in the OS credential store, never in a file.
        connectors.juice_vault = Some(if test_harness {
            Arc::new(tamma_connectors::vault::MemoryVault::new())
                as Arc<dyn tamma_connectors::vault::SecretVault>
        } else {
            Arc::new(crate::juice_keychain::JuiceKeychain::for_state_root(
                state_root.path(),
            ))
        });
        let decision_vault = test_harness.then(|| {
            Arc::new(tamma_connectors::vault::MemoryVault::new())
                as Arc<dyn tamma_connectors::vault::SecretVault>
        });
        // The Tamma AI seat sign-in and device key live in the OS keychain, never in a file; a
        // test binary keeps them in memory.
        let mut brain = tamma_brain_client::BrainConfig::for_state_root(state_root.path());
        brain.vault = if test_harness {
            tamma_brain_client::MemorySeatVault::for_dir(&brain.dir)
        } else {
            Arc::new(crate::brain_keychain::BrainKeychain::for_state_root(
                state_root.path(),
            ))
        };
        let saqr_vault = test_harness.then(|| {
            Arc::new(tamma_connectors::vault::MemoryVault::new())
                as Arc<dyn tamma_connectors::vault::SecretVault>
        });
        DaemonConfig {
            decision_engine: None,
            store: StoreConfig::default(),
            max_connections: 64,
            drain_timeout: Duration::from_secs(10),
            hello_timeout: Duration::from_secs(10),
            workspace: tamma_git::WorkspaceConfig::for_state_root(&state_root),
            workspace_roots: Vec::new(),
            pty: tamma_pty::SupervisorConfig::default(),
            providers: tamma_providers::HubConfig {
                env_secrets,
                sign_in_keychain,
                secrets: Some(secrets.clone()),
                ..tamma_providers::HubConfig::for_state_root(&state_root)
            },
            // Placeholder registry on the config template; `tammad::start` always binds
            // `ServerState`'s fresh per-daemon `AgentPidRegistry` in `open_workflows`.
            workflows: tamma_workflows::WorkflowsConfig::for_state_root(
                &state_root,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            workflow_ports_injected: false,
            schedule_tick: Some(Duration::from_secs(30)),
            connectors,
            record_own_acts: !test_harness,
            decision_vault,
            saqr_vault,
            threads: tamma_threads::ThreadsConfig::for_state_root(&state_root),
            lawh: {
                let mut lawh = tamma_lawh::LawhConfig::new(state_root.path().join("lawh"));
                // Hosted uploads never carry context-store content (Store B).
                lawh.hosted_minimizer =
                    tamma_lawh::Minimizer::local(Some(state_root.context_dir()));
                lawh
            },
            lawh_sign_in_required: !test_harness,
            load_gate: !test_harness,
            lawh_hosted_origin: crate::ipc::lawh_hosted::configured_origin(),
            flow_store: (!test_harness).then(|| {
                crate::flow_store::FlowStoreConfig::from_env(
                    std::env::var(crate::flow_store::ADDRESS_ENV).ok(),
                )
            }),
            saqr: tamma_saqr::SaqrConfig::new(state_root.path().join("saqr")),
            native: tamma_computer_use::RuntimeConfig::new(state_root.path().join("native")),
            native_consent_executable: None,
            user_session_secret: None,
            desktop_child: false,
            watch_parent: false,
            expected_parent: None,
            hold_lock_after_drain: false,
            health: crate::telemetry::HealthConfig::default(),
            inject_tamma_mcp: true,
            secret_hook_cli: tamma_git::secret_hook::BundledCli::current()
                .map(tamma_git::secret_hook::BundledCli::into_path),
            sandbox_probe: default_sandbox_probe(),
            sandbox_home: default_sandbox_home(),
            brain,
            secrets,
            hermetic: test_harness,
            state_root,
        }
    }
}

/// Separates Tamma's keychain entries per state folder (a short hash of its path).
pub fn secret_scope(root: &StateRoot) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(root.path().as_os_str().as_encoded_bytes());
    hex::encode(&digest[..8])
}

fn default_sandbox_probe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    (!tamma_core::os_keychain::is_test_binary_path(&exe)).then_some(exe)
}

fn default_sandbox_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                tamma_providers::launch_env::current_account().map(|(_, home)| PathBuf::from(home))
            })
    }
    #[cfg(not(unix))]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Starts the macOS check of this daemon's own keychain items ([`crate::keychain_acl`]) on its
/// own thread, when they are in the keychain; then loads the Fast-decisions key when `load`.
/// Tamma's keychain reads wait for the check (bounded, and not past shutdown). Returns whether
/// the thread started (and so took over the key load).
#[cfg(target_os = "macos")]
fn start_keychain_check(
    config: &DaemonConfig,
    decisions: Option<Arc<crate::decisions::DecisionService>>,
    consent: bool,
    load: bool,
    unattended: bool,
) -> bool {
    let jev = config.connectors.vault.is_none() && config.decision_vault.is_none();
    let env = config.providers.env_secrets.backend() == "os-keychain";
    let saqr = config.saqr.root_key.is_none() && config.saqr_vault.is_none();
    // Entries Tamma's secret providers saved (`tamma_secrets`): only with the OS keychain.
    let secrets = keychain_secret_scope(config);
    if !(jev || env || saqr || secrets.is_some()) {
        return false;
    }
    let scope = crate::decisions::keychain::scope(config.state_root.path());
    let check = move || {
        crate::keychain_acl::sweep_login(
            &scope,
            jev.then_some(consent),
            saqr,
            env,
            secrets.as_deref(),
            unattended,
        );
    };
    let then = move || {
        if let (true, Some(service)) = (load, decisions) {
            service.initialize();
        }
    };
    match crate::keychain_acl::spawn_check(check, then) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "keychain check not started");
            false
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn start_keychain_check(
    _config: &DaemonConfig,
    _decisions: Option<Arc<crate::decisions::DecisionService>>,
    _consent: bool,
    _load: bool,
    _unattended: bool,
) -> bool {
    false
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("tammad is already running for this state root")]
    AlreadyRunning { holder: Option<PidInfo> },
    #[error("instance lock: {0}")]
    Lock(std::io::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("binding the IPC endpoint: {0}")]
    Bind(std::io::Error),
    #[error("publishing daemon metadata: {0}")]
    Publish(std::io::Error),
    #[error("cannot end unattended mode for this data folder: {0}")]
    Unattended(std::io::Error),
}

/// A running daemon.
#[derive(Debug)]
pub struct RunningDaemon {
    #[cfg(test)]
    pub(crate) decision_port: Option<Arc<dyn tamma_decide::DecisionEngine>>,
    #[cfg(test)]
    pub(crate) state: Arc<ServerState>,
    pub info: PidInfo,
    user_session_secret: crate::ipc::UserSessionSecret,
    shutdown: CancellationToken,
    /// Ends once drained, handing back the state root lock when the config holds it.
    task: JoinHandle<Option<InstanceLock>>,
    agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    sandbox_verified: bool,
}

impl RunningDaemon {
    /// Whether the daemon's OS command sandbox startup self-test passed on this host.
    pub fn sandbox_verified(&self) -> bool {
        self.sandbox_verified
    }

    /// The daemon's registry of live agent processes (for embedders and tests).
    pub fn agent_pids(&self) -> &tamma_core::agent_pids::AgentPidRegistry {
        &self.agent_pids
    }

    pub fn endpoint(&self) -> &std::path::Path {
        &self.info.endpoint
    }

    /// Per-launch capability secret for authenticating a Desktop USER session in-process.
    pub fn user_session_secret(&self) -> &str {
        self.user_session_secret.as_str()
    }

    /// Token that triggers a graceful drain when cancelled.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Requests shutdown and waits for the drain to finish.
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        self.wait().await;
    }

    /// Waits until the daemon has fully stopped (after a signal or `daemon.shutdown`), then
    /// unpublishes `daemon.pid` and releases the state root.
    pub async fn wait(self) {
        if let Some(lock) = self.wait_holding_lock().await {
            lock.release();
        }
    }

    /// Waits until the daemon has drained. With [`DaemonConfig::hold_lock_after_drain`] it still
    /// holds the state root lock (and `daemon.pid`), returned here for the caller to release once
    /// nothing of this daemon runs any more. `None` when the drain already released it, or the
    /// daemon task panicked (its lock was then dropped, which frees the state root).
    pub async fn wait_holding_lock(self) -> Option<InstanceLock> {
        match self.task.await {
            Ok(lock) => lock,
            Err(e) => {
                tracing::error!(error = %e, "daemon task panicked");
                None
            }
        }
    }
}

/// Boots the daemon and starts serving in the background.
pub async fn start(config: DaemonConfig) -> Result<RunningDaemon, StartError> {
    let mut config = config;
    let root = config.state_root.clone();
    let mut lock = match InstanceLock::acquire(&root) {
        Ok(lock) => lock,
        Err(LockError::Held { holder }) => return Err(StartError::AlreadyRunning { holder }),
        Err(LockError::Io(e)) => return Err(StartError::Lock(e)),
    };
    // Before any state is opened: a Desktop launch that cannot end unattended mode stops here.
    let unattended = unattended_folder(&config).map_err(StartError::Unattended)?;

    let store = {
        let root = root.clone();
        let store_config = config.store.clone();
        tokio::task::spawn_blocking(move || Store::open(&root, store_config))
            .await
            .map_err(|e| StartError::Lock(std::io::Error::other(e.to_string())))??
    };
    // From here on, every program Tamma starts is an act event in the store. A start that fails
    // early drops the guard, which writes out what was recorded; a late one closes it before the
    // store shuts down (`cleanup_failed_start`).
    let mut act_sink = config
        .record_own_acts
        .then(|| crate::act_sink::install(store.clone()));
    let reconcile = store.reconcile_report();
    if reconcile.orphans_removed + reconcile.temp_files_removed > 0
        || !reconcile.required_missing.is_empty()
    {
        tracing::warn!(?reconcile, "blob store reconciled at startup");
    }

    // Store B right after A: its own folder, connections and lock, never ATTACHed to A. When it
    // cannot open the daemon still runs; B writes answer Unavailable and health warns.
    let context = {
        let dir = root.context_dir();
        open_context(move || {
            tamma_context::ContextHandle::open(&dir, tamma_context::ContextConfig::default())
        })
        .await
    };

    // Before the first git command: what the person said about projects' own programs.
    tamma_git::program_answers::keep_in(root.path().join("git-programs"));
    // Before the first Claude turn: per-project approvals for repository MCP servers and plugins.
    tamma_providers::project_claude::keep_in(root.path().join("claude-project-approvals"));
    let workspace = open_workspace(&store, config.workspace.clone()).await;
    let shutdown = CancellationToken::new();
    #[cfg(target_os = "macos")]
    {
        // On shutdown, keychain reads waiting for the start-up check give up at once.
        let stopping = shutdown.clone();
        tokio::spawn(async move {
            stopping.cancelled().await;
            crate::keychain_acl::release_waiters();
        });
    }
    let mut server_state = ServerState::new(
        store.clone(),
        root.clone(),
        shutdown.clone(),
        config.hello_timeout,
    );
    let user_session_secret = config
        .user_session_secret
        .clone()
        .unwrap_or_else(crate::ipc::UserSessionSecret::generate);
    server_state.user_session_secret = user_session_secret.clone();
    server_state.context = Some(Arc::new(context));
    // H6 secret scan: keyed HMACs of this computer's secrets and identity. The keychain entry
    // is read on a background thread (the macOS keychain waits for its start-up check).
    let net_digests = open_net_digests(&config, &user_session_secret);
    config.providers.env_secrets = Arc::new(crate::net_digests::DigestingEnvSecrets {
        inner: config.providers.env_secrets.clone(),
        digests: net_digests.clone(),
    });
    config.workflows.net_digests = Some(net_digests.digests());
    server_state.unattended = unattended;
    server_state.desktop_child = config.desktop_child;
    // After a Desktop launch removed marker and seal, so a Desktop folder is never of
    // unattended origin. Computed once here, never re-read per request.
    server_state.unattended_origin = config.user_session_secret.is_none()
        && tamma_core::unattended::origin(config.state_root.path());
    // A registered agent process keeps its start time, so a later process reusing its id is
    // never tied to its turn (machine.load.read).
    server_state.agent_pids.set_start_probe(|pid| {
        use tamma_workflows::processes::{OsProcesses, ProcessControl, Seen};
        match OsProcesses.seen(pid) {
            Seen::Alive(start) => Some(start),
            Seen::Gone | Seen::Unknown => None,
        }
    });
    if unattended {
        // Setup is over before anything runs: the first agent process, terminal or provider
        // turn seals the folder first, and does not start when sealing fails.
        let sealed_root = config.state_root.path().to_path_buf();
        server_state.agent_pids.set_seal_hook(move || {
            tamma_core::unattended::seal(&sealed_root).inspect_err(|e| {
                tracing::error!(error = %e, "cannot seal the unattended data folder; refusing to launch");
            })?;
            tracing::warn!("unattended setup is now closed: an agent or turn is starting");
            Ok(())
        });
    }
    let pty = Arc::new(tamma_pty::PtySupervisor::new(
        config.pty.clone(),
        server_state.agent_pids.clone(),
    ));
    pty.set_event_sink(crate::ipc::terminal_event_sink(store.clone()));
    server_state.pty = pty;
    server_state.workspace = workspace;
    server_state.secret_registry = config.secrets.clone();
    // The added MCP servers' secrets are references through the same providers.
    server_state
        .mcp_servers
        .set_registry(config.secrets.clone());
    {
        let store = store.clone();
        let registry = config.secrets.clone();
        let files = config.state_root.path().join("secrets").join("delivery");
        let secrets = tokio::task::spawn_blocking(move || {
            Arc::new(crate::secrets::SecretRequests::new(
                files,
                store,
                registry,
                Arc::new(crate::secrets::targets::SystemRunner),
            ))
        })
        .await
        .map_err(|e| StartError::Publish(std::io::Error::other(e.to_string())))?;
        server_state.turns.set_tool_observer(secrets.clone());
        let sweeper = secrets.clone();
        let stop = shutdown.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tick.tick() => sweeper.sweep(),
                }
            }
        });
        server_state.secrets = Some(secrets);
    }
    let mut provider_config = config.providers.clone();
    if config.inject_tamma_mcp && provider_config.default_mcp_servers.is_empty() {
        let cli = resolve_tamma_cli(
            std::env::var_os(TAMMA_CLI_ENV),
            std::env::current_exe().ok(),
        );
        if let Some(cli) = cli {
            let mut spec = tamma_mcp_spec(&cli, &config.state_root);
            if let Ok(allowlist) = std::env::var("TAMMA_MCP_TOOLS") {
                spec.env.insert("TAMMA_MCP_TOOLS".into(), allowlist);
            }
            provider_config.default_mcp_servers = vec![spec];
        }
    }
    let decisions = Arc::new(
        crate::decisions::DecisionService::new(&config, store.clone())
            .with_benchmark(server_state.unattended_origin),
    );
    server_state.decisions = Some(decisions.clone());
    let decisions: Arc<dyn tamma_decide::DecisionEngine> =
        config.decision_engine.clone().unwrap_or(decisions);
    let (sandbox, sandbox_unavailable) = open_sandbox(&config).await;
    server_state.sandbox = sandbox.clone();
    let health_notices = crate::provider_health::Notifier::start();
    server_state.providers = open_providers(
        &store,
        health_notices.sender(),
        provider_config,
        decisions.clone(),
        server_state.agent_pids.clone(),
    )
    .await;
    if let Some(hub) = &server_state.providers {
        // Nobody is there to accept an offered account switch: the chat falls back on its own.
        hub.set_unattended(server_state.unattended_origin);
        hub.set_sandbox(sandbox.clone());
        if sandbox.is_none() {
            hub.set_sandbox_unavailable(sandbox_unavailable);
        }
    }
    server_state.native = open_native(&store, &config).await;
    server_state.workflows_use_accounts = !config.workflow_ports_injected;
    let forge_connectors = Arc::new(std::sync::OnceLock::new());
    server_state.workflows = open_workflows(
        &store,
        &config,
        server_state.workspace.clone(),
        server_state.providers.clone(),
        server_state.turns.clone(),
        forge_connectors.clone(),
        decisions,
        server_state.native.clone(),
        server_state.agent_pids.clone(),
    )
    .await;
    if let (Some(hub), Some(wf)) = (&server_state.providers, &server_state.workflows) {
        // Provider problems reach the person as the Orchestrator's chat messages.
        health_notices.attach(hub, wf);
    }
    if let Some(wf) = &server_state.workflows {
        read_chat_queues(wf, shutdown.clone(), server_state.chat_queues.clone());
        // Once the daemon stops, a pass over the kept store flow starts (the flows checked, or
        // remote access opening) makes no more: the rest stay kept for after the restart.
        let stopping = shutdown.clone();
        wf.set_kept_starts_stopping(Arc::new(move || stopping.is_cancelled()));
        // Sub-agents' tool approvals are recorded by their project's Tamma (agent channel).
        server_state
            .turns
            .set_agent_channel(tamma_workflows::orc::agent::AgentChannelBridge::start(wf));
    }
    if let Some(ctx) = &server_state.context {
        let rt = tokio::runtime::Handle::current();
        server_state
            .turns
            .set_on_turn_finished(crate::ipc::context::turn_finished_hook(
                ctx.clone(),
                rt.clone(),
            ));
        if let Some(wf) = &server_state.workflows {
            wf.set_context_source(Arc::new(crate::ipc::context::DaemonContextSource::new(
                ctx.clone(),
                rt,
            )));
        }
    }
    server_state.connectors = open_connectors(
        &store,
        &config,
        server_state.workspace.clone(),
        server_state.workflows.clone(),
    )
    .await;
    if let Some(svc) = &server_state.connectors {
        let _ = forge_connectors.set(Arc::downgrade(svc));
    }
    server_state.threads = open_threads(
        &store,
        &config,
        server_state.workspace.clone(),
        server_state.providers.clone(),
        server_state.turns.clone(),
        server_state.workflows.clone(),
    )
    .await;
    tamma_git::install_proxy::cleanup_stale_proxy_dirs(config.state_root.path());
    if let (Some(ws), Some(threads)) = (&server_state.workspace, &server_state.threads) {
        install_worktree_setup(
            ws,
            threads,
            server_state.workflows.as_ref(),
            server_state.sandbox.as_ref(),
            &store,
        );
    }
    #[cfg(target_os = "linux")]
    spawn_linux_mount_point_cleanup(config.state_root.path().to_path_buf());
    let consent = match (&server_state.decisions, &server_state.threads) {
        (Some(service), Some(catalog)) => {
            service.attach_catalog(catalog);
            service.has_consent()
        }
        _ => false,
    };
    let load = config.decision_engine.is_none() && consent;
    // macOS: the keychain check runs on its own thread (a prompt never holds up start-up),
    // then loads the key; elsewhere the key loads here.
    let checking = start_keychain_check(
        &config,
        server_state.decisions.clone(),
        consent,
        load,
        server_state.unattended_origin,
    );
    if let (false, true, Some(service)) = (checking, load, &server_state.decisions) {
        let svc = service.clone();
        if tokio::task::spawn_blocking(move || svc.initialize())
            .await
            .is_err()
        {
            tracing::warn!("decision key unavailable");
        }
    }
    if let (Some(wf), Some(threads)) = (&server_state.workflows, &server_state.threads) {
        let folder = threads.clone();
        wf.set_project_folder(Arc::new(move |project| {
            folder
                .project_path(project)
                .and_then(|registered| match registered {
                    Some(path) => Ok(Some(path)),
                    None => folder
                        .project_repository(project)
                        .map(|repo| repo.map(|(_, path)| path)),
                })
                .map(|root| root.map(std::path::PathBuf::from))
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }));
        let registered = threads.clone();
        wf.set_registered_project_folder(Arc::new(move |project| {
            registered
                .project_path(project)
                .map(|root| root.map(std::path::PathBuf::from))
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }));
        let repos = threads.clone();
        wf.set_project_repos(Arc::new(move |project| {
            repos
                .project_repos(project)
                .map(|list| list.into_iter().map(std::path::PathBuf::from).collect())
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }));
        wf.set_repo_registry(threads.clone());
        // A program a thread still shows (its preview) is the thread's while the thread goes on.
        wf.set_thread_states(threads.clone());
        // A busy agent process is tied to the project its turn is for.
        wf.set_turn_owners(turn_owners(server_state.turns.clone()));
        // The Orchestrator's gate before heavy steps, with machine.load.check's limits.
        if config.load_gate {
            wf.set_load_gate(tamma_workflows::machine::OsLoad::shared());
        }
        wf.set_thread_switch_source(threads.clone());
        wf.set_project_host(Arc::new(crate::handoff_host::ThreadsHost {
            threads: threads.clone(),
        }));
        wf.set_thread_history_source(Arc::new(crate::handoff_host::ThreadsHost {
            threads: threads.clone(),
        }));
        wf.set_role_prompts(role_prompts(threads.clone()));
        let prompt_threads = threads.clone();
        wf.on_store_prompts(Arc::new(move |loaded| {
            prompt_threads.set_store_prompts(loaded);
        }));
        let config_threads = threads.clone();
        wf.set_project_config(Arc::new(move |repo| {
            config_threads
                .workflow_project_config(repo)
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }));
        // The person's answer to "which command checks work here?", in the same runtime
        // settings a confirmed test command is read from.
        let threads = threads.clone();
        wf.set_test_command_store(Arc::new(move |repo, test, lint| {
            threads
                .set_project_test_command(repo, test, lint)
                .map_err(|e| tamma_workflows::WorkflowError::invalid(e.to_string()))
        }));
    }
    server_state.lawh = open_lawh(&store, &config, server_state.workflows.clone()).await;
    server_state.saqr = open_saqr(&store, &config).await;
    server_state.native_consent_executable = config
        .native_consent_executable
        .as_ref()
        .and_then(|p| std::fs::canonicalize(p).ok());
    if server_state.native.is_some() && server_state.native_consent_executable.is_some() {
        match crate::ipc::ConsentProof::mint(&config.native.state_root) {
            Ok(proof) => server_state.native_consent = proof,
            Err(e) => {
                tracing::warn!(error = %e.kind(), "consent attestation unavailable; native calls stay agent-only")
            }
        }
    }
    server_state.brain = open_brain(&config, &server_state).await;
    server_state.lawh_sign_in_required = config.lawh_sign_in_required;
    server_state.lawh_hosted = match (
        &config.lawh_hosted_origin,
        &server_state.lawh,
        &server_state.brain,
    ) {
        (Some(origin), Some(lawh), Some(brain)) => crate::ipc::lawh_hosted::HostedSync::new(
            origin.clone(),
            lawh.clone(),
            Arc::new(crate::ipc::lawh_hosted::BrainAuth(brain.clone())),
            server_state.workflows.clone(),
        ),
        _ => None,
    };
    // Hosted Lawh online again is a connection back: the flow store is checked at once.
    if let Some(hosted) = &server_state.lawh_hosted {
        let connected = server_state.flow_store_connected.clone();
        let blocks_connected = server_state.blocks_v1_connected.clone();
        hosted.on_online(Arc::new(move || {
            connected.notify_one();
            blocks_connected.notify_one();
        }));
    }
    // The public device id (no keychain read): an installation that has never made one has
    // none to register yet.
    if let Some(device_id) = server_state.brain.as_ref().and_then(|b| b.device_id()) {
        net_digests.register(tamma_decide::netscan::DigestKind::DeviceId, &device_id);
    }
    // Answers and approvals given on this computer record its device id (read live, so a
    // re-registered device is picked up).
    if let Some(brain) = &server_state.brain {
        let brain = Arc::downgrade(brain);
        let local: tamma_core::origin::LocalDeviceId =
            Arc::new(move || brain.upgrade().and_then(|b| b.device_id()));
        if let Some(workflows) = &server_state.workflows {
            workflows.set_local_device(local.clone());
        }
        if let Some(threads) = &server_state.threads {
            threads.set_local_device(local);
        }
    }
    if let Some(brain) = &server_state.brain {
        let host = crate::github_host::DaemonGithubHost::new(
            server_state
                .threads
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
            server_state
                .workflows
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
            forge_connectors.clone(),
            server_state.workspace.clone(),
        );
        server_state.github = Some(tamma_brain_client::GithubApp::new(
            brain.clone(),
            Arc::new(host),
            tamma_brain_client::GithubAppConfig::default(),
        ));
    }
    if let (Some(wf), Some(service)) = (&server_state.workflows, &server_state.brain) {
        wf.set_cloud_planner(Arc::new(crate::brain_exec::ChatPlanner {
            workflows: Arc::downgrade(wf),
            service: service.clone(),
            hub: server_state.providers.clone(),
            runtime: tokio::runtime::Handle::current(),
            agent_pids: server_state.agent_pids.clone(),
            shutdown: shutdown.clone(),
        }));
        // Signed in with a seat, the requirements stage runs on Tamma AI (`desktop-requirements`);
        // otherwise new runs use the local engine. Installed before recovery resumes open runs.
        wf.set_requirements_brain(Arc::new(crate::brain_requirements::BrainRequirements {
            service: service.clone(),
            runtime: tokio::runtime::Handle::current(),
        }));
        // Debugging and test-first coding run on Tamma AI the same way (`desktop-debug`,
        // `desktop-coding`); a run keeps the engine it started on.
        for kind in [
            tamma_workflows::devruns::Kind::Debug,
            tamma_workflows::devruns::Kind::Coding,
        ] {
            wf.set_dev_brain(Arc::new(crate::brain_devruns::BrainDev {
                kind,
                service: service.clone(),
                runtime: tokio::runtime::Handle::current(),
            }));
        }
    }
    if let (Some(wf), Some(saqr_host)) = (&server_state.workflows, &server_state.saqr) {
        wf.set_peer_transport(Arc::new(crate::ipc::SaqrPeerTransport::new(
            saqr_host.clone(),
            server_state.brain.clone(),
            tokio::runtime::Handle::current(),
        )));
        wire_kept_starts(
            wf,
            saqr_host,
            Arc::new(|saqr: &tamma_saqr::Saqr, device: &str| saqr.device_active(device)),
            shutdown.clone(),
            server_state.kept_starts.clone(),
        );
    }
    server_state.health = Arc::new(crate::telemetry::HealthEngine::new(config.health.clone()));
    // Project folders in the spelling config keys, git and tools use: on Windows a plain drive
    // path, not `\\?\C:\…` (dunce; `std::fs::canonicalize` everywhere else).
    server_state.workspace_roots = config
        .workspace_roots
        .iter()
        .filter_map(|p| tamma_core::paths::canonicalize(p).ok())
        .collect();
    server_state.secret_hooks = Some(Arc::new(crate::ipc::SecretHooks::new(
        server_state.state_root.path(),
        config.secret_hook_cli.clone(),
    )));
    // Storage sizes need the workspace and workflows to tell an active run from a finished one.
    server_state.storage = crate::storage::Storage::for_state(&server_state);
    let state = Arc::new(server_state);
    crate::ipc::blocks_v1::spawn_caretaker(state.clone());
    // Bind and publish only once every subsystem is initialized, right before the accept loop
    // starts, so probing clients never connect into a listen backlog before `serve()` runs.
    let listener = match Listener::bind(&root) {
        Ok(l) => l,
        Err(e) => {
            cleanup_failed_start(state, &shutdown, act_sink.take(), config.drain_timeout).await;
            return Err(StartError::Bind(e));
        }
    };
    let info = PidInfo {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: PROTOCOL_VERSION,
        endpoint: PathBuf::from(listener.endpoint()),
        store_id: store.store_id().to_owned(),
        started_at: tamma_core::now_rfc3339(),
    };
    if let Err(e) = lock.publish(&info) {
        listener.cleanup();
        cleanup_failed_start(state, &shutdown, act_sink.take(), config.drain_timeout).await;
        return Err(StartError::Publish(e));
    }
    // Opening the projects: each gets (or loses) the pre-commit secret check, in the background.
    crate::ipc::secret_hooks_open_projects(&state);
    if let Some(host) = &state.saqr {
        let _ = host.state.set(Arc::downgrade(&state));
    }
    let workflow_background = match state.workflows.clone() {
        Some(wf) => {
            let saved = config.state_root.path().join("flows");
            let store = config.flow_store.as_ref().map(|store| (store, saved));
            let stop = shutdown.clone();
            let connected = state.flow_store_connected.clone();
            Some(start_workflow_background(wf, store, config.schedule_tick, connected, stop).await)
        }
        None => None,
    };
    // GitHub App updates run with the other background work (bindings and the event poll; no
    // network at all until the person connects GitHub).
    if let (Some(github), Some(_)) = (&state.github, config.schedule_tick) {
        github.start();
    }
    // The stored Tamma AI seat is renewed before it expires, so an idle app keeps its sign-in
    // (identity portal only, with Tamma AI on; never with `TAMMA_BORROWED_SEAT=1`).
    if let (Some(brain), Some(_)) = (&state.brain, config.schedule_tick) {
        brain.start_seat_refresher();
    }
    // Hosted Lawh: drain the offline queue and follow the hosted feed (no network while signed
    // out or without a configured hosted origin).
    if let (Some(hosted), Some(_)) = (&state.lawh_hosted, config.schedule_tick) {
        hosted.start(shutdown.clone());
    }
    start_watchdog(
        state.clone(),
        config.health.watchdog_interval,
        shutdown.clone(),
    );
    // Keep account limits fresh and resume work that waited for an account to come back.
    start_limits_background(
        state.clone(),
        config.schedule_tick.map(|_| LIMITS_TICK),
        shutdown.clone(),
    );
    tracing::info!(pid = info.pid, endpoint = %info.endpoint.display(), store_id = %info.store_id, "tammad ready");
    #[cfg(test)]
    let decision_port = state.providers.as_ref().map(|hub| hub.decisions.clone());
    #[cfg(test)]
    let test_state = state.clone();
    let agent_pids = state.agent_pids.clone();
    let sandbox_verified = state.sandbox.is_some();
    if config.watch_parent {
        // Before the first connection is served, so `daemon.status` always knows.
        crate::parent_watch::spawn(shutdown.clone(), config.expected_parent);
    }
    let task = tokio::spawn(serve(
        state,
        listener,
        lock,
        act_sink,
        config,
        workflow_background,
    ));
    Ok(RunningDaemon {
        #[cfg(test)]
        decision_port,
        #[cfg(test)]
        state: test_state,
        info,
        user_session_secret,
        shutdown,
        task,
        agent_pids,
        sandbox_verified,
    })
}

/// Opens store B off the async threads. B never blocks A: even a panic while opening it leaves
/// the daemon starting, with B unavailable and the reason in health.
async fn open_context(
    open: impl FnOnce() -> tamma_context::ContextHandle + Send + 'static,
) -> tamma_context::ContextHandle {
    tokio::task::spawn_blocking(open).await.unwrap_or_else(|e| {
        tracing::error!(error = %e, "opening the context store panicked; the daemon runs without it");
        tamma_context::ContextHandle::unavailable(format!("opening the context store failed: {e}"))
    })
}

/// Flushes and closes subsystems opened before a late `Listener::bind` or `lock.publish` error,
/// mirroring `serve()`'s shutdown sequence so turns started during recovery are cancelled too.
async fn cleanup_failed_start(
    state: Arc<ServerState>,
    shutdown: &CancellationToken,
    act_sink: Option<tamma_core::act_own::SinkGuard>,
    drain_timeout: Duration,
) {
    shutdown.cancel();
    state.turns.cancel_all();
    // Heavy steps queued at the load gate leave the queue now.
    if let Some(wf) = &state.workflows {
        wf.close_load_gate();
    }
    if let Some(g) = state.github.clone() {
        g.shutdown(drain_timeout).await;
    }
    if let Some(b) = state.brain.clone() {
        b.shutdown(drain_timeout).await;
    }
    let pty = state.pty.clone();
    let _ = tokio::task::spawn_blocking(move || pty.shutdown()).await;
    let mcp = state.mcp_servers.clone();
    let _ = tokio::task::spawn_blocking(move || mcp.shutdown()).await;
    if let Some(wf) = state.workflows.clone() {
        let _ = tokio::task::spawn_blocking(move || wf.flush()).await;
    }
    if let Some(c) = state.connectors.clone() {
        let _ = tokio::task::spawn_blocking(move || c.flush()).await;
    }
    if let Some(t) = state.threads.clone() {
        let _ = tokio::task::spawn_blocking(move || t.flush()).await;
    }
    if let Some(l) = state.lawh.clone() {
        let _ = tokio::task::spawn_blocking(move || l.flush()).await;
    }
    if let Some(host) = state.saqr.as_ref() {
        host.wait_warm(drain_timeout).await;
    }
    if let Some(s) = state.saqr.as_ref().and_then(|h| h.opened()) {
        let _ = tokio::task::spawn_blocking(move || s.flush()).await;
    }
    if let Some(context) = state.context.clone() {
        let _ = tokio::task::spawn_blocking(move || context.shutdown()).await;
    }
    close_act_sink(act_sink).await;
    close_store(&state).await;
}

/// Closes the store, after the answered approvals' records still queued are written to it
/// (what it refuses stays in the journal for the next start).
async fn close_store(state: &Arc<ServerState>) {
    let turns = state.turns.clone();
    let _ = tokio::task::spawn_blocking(move || turns.close_store()).await;
    let store = state.store.clone();
    let _ = tokio::task::spawn_blocking(move || store.shutdown()).await;
}

/// Writes out every act recorded so far, coalesced counts included, and closes the sink: called
/// before the store shuts down, so nothing still queued is lost to a closed store.
async fn close_act_sink(act_sink: Option<tamma_core::act_own::SinkGuard>) {
    let closed = tokio::task::spawn_blocking(move || act_sink.map(|g| g.close())).await;
    if let Ok(Some(Err(lost))) = closed {
        tracing::warn!(
            lost,
            "act events still queued when the store closed were lost"
        );
    }
}

/// Sweeps any empty Linux bwrap mount-point folders (`.git`, `.claude`, `.mcp.json`, `.tamma`)
/// left behind after a crash, ONLY in folders that already have a verified lock file under
/// `<state_root>/sandbox-mounts/`. Runs off the startup path so it never delays daemon readiness,
/// the approval journal writer, or shutdown.
#[cfg(target_os = "linux")]
fn spawn_linux_mount_point_cleanup(state_root: PathBuf) {
    tokio::task::spawn_blocking(move || {
        tamma_sandbox::cleanup_recorded_mount_points(&state_root);
    });
}

/// Runs `tamma-sandbox`'s startup self-test on this host (`Sandbox::start`). Fails closed
/// cleanly on unsupported OSes (e.g. Windows) or whenever the probe/self-test fails, leaving
/// `sandbox_verified` false.
async fn open_sandbox(
    config: &DaemonConfig,
) -> (
    Option<Arc<tamma_providers::sandbox::CommandSandbox>>,
    Option<tamma_providers::sandbox::NoSandboxReason>,
) {
    // Folders turns that name none were given (`own_turn_folder`) and left when Tamma last
    // stopped mid-turn. Here, under the single-instance lock and before the hub opens, no turn
    // can hold one.
    let root = config.state_root.path().to_path_buf();
    let _ =
        tokio::task::spawn_blocking(move || tamma_providers::hub::sweep_own_turn_folders(&root))
            .await;
    let default_unavailable = if cfg!(unix) {
        tamma_providers::sandbox::NoSandboxReason::StartupFailed
    } else {
        tamma_providers::sandbox::NoSandboxReason::UnsupportedOs
    };
    let (Some(probe), Some(home)) = (config.sandbox_probe.clone(), config.sandbox_home.clone())
    else {
        return (None, Some(default_unavailable));
    };
    let state_root = config.state_root.path().to_path_buf();
    let started = tokio::task::spawn_blocking(move || {
        tamma_providers::sandbox::CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe,
            state_root,
            home,
        })
    })
    .await;
    match started {
        Ok(Ok(sb)) => {
            tracing::info!(
                backend = sb.kind().code(),
                "command sandbox self-test passed"
            );
            (Some(Arc::new(sb)), None)
        }
        Ok(Err(err)) => {
            let reason = if matches!(err, tamma_sandbox::Unavailable::UnsupportedOs) {
                tamma_providers::sandbox::NoSandboxReason::UnsupportedOs
            } else {
                tamma_providers::sandbox::NoSandboxReason::StartupFailed
            };
            tracing::warn!(
                code = err.code(),
                "command sandbox unavailable; running fail-closed"
            );
            (None, Some(reason))
        }
        Err(_) => {
            tracing::warn!("command sandbox startup task failed; running fail-closed");
            (
                None,
                Some(tamma_providers::sandbox::NoSandboxReason::StartupFailed),
            )
        }
    }
}

fn role_prompts(
    prompts: Arc<tamma_threads::Threads>,
) -> tamma_workflows::role_prompts::RolePromptSource {
    Arc::new(move |repo, role, action| {
        prompts.role_prompt(repo, role, action).map_err(|e| {
            let code = e
                .stable_code()
                .unwrap_or(tamma_threads::error::codes::PROMPT_NOT_FOUND)
                .to_owned();
            // The code stays, and what else the error carries (the keys a download wait is
            // for). Only a download wait keeps its class (a conflict, which waits); any other
            // lookup failure is an internal error, as it always was.
            let class = if code == tamma_threads::error::codes::PROMPT_DOWNLOADING {
                e.code
            } else {
                tamma_core::ErrorCode::Internal
            };
            let mut data = e.data.unwrap_or_else(|| serde_json::json!({}));
            data["code"] = serde_json::json!(code);
            tamma_workflows::WorkflowError::new(class, e.message).with_data(data)
        })
    })
}

fn setup_payload(
    worktree_id: &str,
    status: tamma_git::SetupStatus,
    deps: Option<&tamma_git::DepsRecord>,
) -> serde_json::Value {
    let deps = deps
        .map(tamma_git::DepsRecord::event_summary)
        .unwrap_or_else(|| {
            tamma_git::DepsRecord::not_needed(tamma_git::Ecosystem::None).event_summary()
        });
    let mut payload = serde_json::json!({
        "worktree_id": worktree_id,
        "status": status,
        "deps": deps.deps,
        "ecosystem": deps.ecosystem,
        "outcome": deps.outcome,
    });
    if let Some(action_id) = deps.action_id {
        payload["action_id"] = serde_json::json!(action_id);
    }
    if let Some(action_level) = deps.action_level {
        payload["action_level"] = serde_json::json!(action_level);
    }
    if deps.script_packages > 0 {
        payload["script_packages"] = serde_json::json!(deps.script_packages);
    }
    if deps.blocked_hosts_count > 0 {
        payload["blocked_hosts_count"] = serde_json::json!(deps.blocked_hosts_count);
    }
    payload
}

/// Resolves the project id for a worktree dependency install using the run's own `workflow_id`
/// first, then the thread linked to `worktree_id`/`workflow_id`, and only as a last resort the
/// most specific (longest-matching canonical) registered project folder.
pub(crate) fn resolve_install_project_id(
    wf: &tamma_workflows::Workflows,
    threads: Option<&tamma_threads::Threads>,
    worktree_id: &str,
    workflow_id: &str,
    project_root: &std::path::Path,
) -> Option<String> {
    if !workflow_id.is_empty() {
        if let Ok(pid) = wf.workflow_project_id(workflow_id) {
            if !pid.trim().is_empty() {
                return Some(pid);
            }
        }
    }
    if let Some(t) = threads {
        if let Ok(Some(link)) = t.worktree_link(worktree_id, workflow_id) {
            if let Some(pid) = link.project_id.filter(|s| !s.trim().is_empty()) {
                return Some(pid);
            }
        }
        let canonical_root = tamma_core::paths::canonicalize(project_root)
            .unwrap_or_else(|_| project_root.to_path_buf());
        if let Ok(folders) = t.project_folders() {
            return folders
                .into_iter()
                .filter_map(|(id, _name, folder)| {
                    let p = PathBuf::from(&folder);
                    let canon = tamma_core::paths::canonicalize(&p).unwrap_or(p);
                    (canonical_root == canon || canonical_root.starts_with(&canon))
                        .then_some((id, canon.components().count()))
                })
                .max_by_key(|(_, depth)| *depth)
                .map(|(id, _)| id);
        }
    }
    None
}

/// Runs dependency provisioning and each project's `project.setup` once in every new managed
/// worktree. The event carries closed codes and counts only: no command text, paths, package
/// names or output (those stay in the local setup log).
fn install_worktree_setup(
    ws: &Arc<tamma_git::Workspace>,
    threads: &Arc<tamma_threads::Threads>,
    workflows: Option<&Arc<tamma_workflows::Workflows>>,
    sandbox: Option<&Arc<tamma_providers::sandbox::CommandSandbox>>,
    store: &Store,
) {
    let policy_allows = workflows.map(|wf| {
        let wf = Arc::downgrade(wf);
        Arc::new(move |action_id: &str| {
            wf.upgrade()
                .is_some_and(|w| w.action_auto_allowed(action_id))
        }) as Arc<dyn Fn(&str) -> bool + Send + Sync>
    });
    ws.set_deps_hooks(tamma_git::DepsHooks {
        policy_allows,
        // Keep `sandbox_write_confined = false` until every workflow/test runner executes inside
        // a verified OS write sandbox preventing writes through symlinks into the original checkout.
        sandbox_write_confined: false,
        install_sandbox: sandbox.map(|s| Arc::new(s.raw_sandbox())),
        ..tamma_git::DepsHooks::default()
    });
    if let Some(wf) = workflows {
        let wf = Arc::downgrade(wf);
        let threads_for_hosts = Arc::downgrade(threads);
        ws.set_install_hosts_provider(Some(Arc::new(
            move |worktree_id: &str, workflow_id: &str, project_root: &std::path::Path| {
                let Some(wf) = wf.upgrade() else {
                    return Vec::new();
                };
                let threads_ref = threads_for_hosts.upgrade();
                let project_id = resolve_install_project_id(
                    &wf,
                    threads_ref.as_deref(),
                    worktree_id,
                    workflow_id,
                    project_root,
                );
                wf.install_hosts_for_project(project_id.as_deref())
            },
        )));
    }
    let threads = Arc::downgrade(threads);
    let store = store.clone();
    ws.set_setup_hooks(
        Arc::new(move |root| match threads.upgrade() {
            Some(t) => t.worktree_setup_plan(root),
            None => tamma_git::SetupPlan::Skip,
        }),
        Arc::new(move |rec, status| {
            let payload = setup_payload(&rec.worktree_id, status, rec.deps.as_ref());
            crate::ipc::record_event(
                &store,
                "WORKTREE.SETUP.RESULT",
                payload,
                &[
                    ("repoId", rec.repo_id.as_str()),
                    ("workflowId", rec.workflow_id.as_str()),
                    ("worktreeId", rec.worktree_id.as_str()),
                ],
            );
        }),
    );
}

/// Whether this daemon serves an unattended data folder (`tamma unattended init`). A daemon
/// Tamma Desktop launched (it holds Desktop's session secret) removes the marker instead: a
/// folder Desktop has used is never unattended again.
fn unattended_folder(config: &DaemonConfig) -> std::io::Result<bool> {
    let root = config.state_root.path();
    if config.user_session_secret.is_some() {
        if tamma_core::unattended::revoke(root)? {
            tracing::warn!(
                "Tamma Desktop opened an unattended data folder; it is no longer unattended"
            );
        }
        return Ok(false);
    }
    let unattended = tamma_core::unattended::check(root).is_ok();
    if unattended {
        tracing::warn!(
            "unattended data folder: Fast-decisions key and consent may be set without Tamma Desktop"
        );
    }
    Ok(unattended)
}

/// Opens the Git workspace registry and reconciles it with Git (restart recovery). A missing
/// `git` binary disables `worktree.*` methods instead of failing daemon startup.
async fn open_workspace(
    store: &Store,
    config: tamma_git::WorkspaceConfig,
) -> Option<Arc<tamma_git::Workspace>> {
    let store = store.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let ws = tamma_git::Workspace::open(config)?;
        let report = ws.reconcile();
        Ok::<_, tamma_git::GitError>((ws, report))
    })
    .await;
    match opened {
        Ok(Ok((ws, report))) => {
            let ws = Arc::new(ws);
            // Only a reconciliation that changed or found something is a fact worth recording;
            // a clean boot appends nothing.
            let event = match &report {
                Ok(r) if *r == tamma_git::ReconcileReport::default() => None,
                Ok(r) => {
                    tracing::warn!(report = ?r, "worktree registry reconciled at startup");
                    Some((
                        "WORKTREE.RECONCILE.SUCCEEDED",
                        serde_json::to_value(r).unwrap_or_default(),
                    ))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "worktree reconciliation failed at startup");
                    Some((
                        "WORKTREE.RECONCILE.FAILED",
                        serde_json::json!({"error": e.to_string()}),
                    ))
                }
            };
            if let Some((ty, payload)) = event {
                let _ = tokio::task::spawn_blocking(move || {
                    crate::ipc::record_event(&store, ty, payload, &[]);
                })
                .await;
            }
            Some(ws)
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "Git workspaces disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "Git workspace startup task failed");
            None
        }
    }
}

/// Opens the provider hub. A corrupt or unreadable provider state disables `provider.*`
/// methods instead of failing daemon startup.
async fn open_providers(
    store: &Store,
    health: Option<std::sync::mpsc::Sender<crate::provider_health::Signal>>,
    config: tamma_providers::HubConfig,
    decisions: Arc<dyn tamma_decide::DecisionEngine>,
    agent_pids: tamma_core::agent_pids::AgentPidRegistry,
) -> Option<Arc<tamma_providers::ProviderHub>> {
    let sink = crate::ipc::provider_event_sink(store.clone(), health);
    match tokio::task::spawn_blocking(move || {
        tamma_providers::ProviderHub::open(config, sink, agent_pids)
    })
    .await
    {
        Ok(Ok(mut hub)) => {
            hub.decisions = decisions;
            let hub = Arc::new(hub);
            let refresh = hub.clone();
            tokio::task::spawn_blocking(move || refresh.refresh_stale_catalogs());
            Some(hub)
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "provider accounts disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "provider startup task failed");
            None
        }
    }
}

/// The prefix of the entries Tamma's secret providers saved in the OS keychain
/// (`tamma_secrets`), for the start-up keychain check; none for a hermetic daemon, whose secrets
/// stay in memory. Only the macOS keychain has such a check.
#[cfg(any(target_os = "macos", test))]
fn keychain_secret_scope(config: &DaemonConfig) -> Option<String> {
    (!config.hermetic).then(|| format!("{}:", secret_scope(&config.state_root)))
}

/// Where the secret scan's key and HMACs are kept: the OS keychain, or memory for a hermetic
/// daemon.
fn digest_vault(config: &DaemonConfig) -> Arc<dyn crate::net_digests::DigestVault> {
    use crate::net_digests::{KeychainVault, MemoryVault};
    if config.hermetic {
        Arc::new(MemoryVault::default())
    } else {
        Arc::new(KeychainVault::for_state_root(config.state_root.path()))
    }
}

/// Where the sign-in service keeps its refresh token: the OS keychain, or memory for a
/// hermetic daemon.
fn issuer_vault(config: &DaemonConfig) -> Arc<dyn tamma_brain_client::IssuerVault> {
    if config.hermetic {
        Arc::new(tamma_brain_client::MemoryVault::default())
    } else {
        Arc::new(crate::sign_in_keychain::SignInKeychain::for_state_root(
            config.state_root.path(),
        ))
    }
}

/// The secret scan's HMACs: the session secret now, the stored key and identity values on a
/// background thread. A hermetic daemon keeps them in memory and reads none of this computer's
/// identity.
fn open_net_digests(
    config: &DaemonConfig,
    session: &crate::ipc::UserSessionSecret,
) -> Arc<crate::net_digests::NetDigests> {
    use crate::net_digests::NetDigests;
    let hermetic = config.hermetic;
    let digests = NetDigests::new(digest_vault(config));
    digests.register(
        tamma_decide::netscan::DigestKind::TammaToken,
        session.as_str(),
    );
    let loading = digests.clone();
    let spawned = std::thread::Builder::new()
        .name("tamma-net-digests".into())
        .spawn(move || {
            if !hermetic {
                let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .filter(|h| !h.is_empty())
                    .map(PathBuf::from);
                loading.register_identity(home.as_deref());
            }
            loading.load();
        });
    if spawned.is_err() {
        tracing::warn!("secret-scan HMACs: cannot start the loader; kept in memory only");
    }
    digests
}

/// How the open Saqr runtime says whether paired device `device` is still paired.
pub(crate) type DeviceActive =
    Arc<dyn Fn(&tamma_saqr::Saqr, &str) -> tamma_saqr::Result<bool> + Send + Sync>;

/// Ties kept store flow starts to remote access. A start a paired device asked for, kept while
/// its flow downloads, is made only if that device is still paired (not revoked) when the flow
/// comes (`device_active`). Until remote access opens, or while the device's record cannot be
/// read, that cannot be told: the start stays kept, and is made again when remote access opens
/// and at each check of the flow store. What opening starts runs on a blocking thread in
/// `kept_starts`, which the drain waits for; once `shutdown` is asked for, or the workflows are
/// gone, it makes nothing.
pub(crate) fn wire_kept_starts(
    wf: &Arc<tamma_workflows::Workflows>,
    host: &Arc<crate::ipc::SaqrHost>,
    device_active: DeviceActive,
    shutdown: CancellationToken,
    kept_starts: TaskTracker,
) {
    let opened = host.clone();
    wf.set_principal_check(Arc::new(move |principal: &str| {
        use crate::ipc::{DeviceCheck, RemoteAccess};
        crate::ipc::kept_start_allowed(principal, |device| match opened.remote_access() {
            RemoteAccess::Open(saqr) => DeviceCheck::Answer(device_active(saqr.as_ref(), device)),
            RemoteAccess::Opening => DeviceCheck::Opening,
            RemoteAccess::Off => DeviceCheck::Off,
        })
    }));
    // Weak: the workflows hold the host (the check above), and the host this hook.
    let weak = Arc::downgrade(wf);
    let handle = tokio::runtime::Handle::current();
    host.on_opened(Arc::new(move || {
        let (weak, stopping) = (weak.clone(), shutdown.clone());
        let make = move || {
            if let Some(wf) = weak.upgrade().filter(|_| !stopping.is_cancelled()) {
                wf.make_kept_starts();
            }
        };
        drop(kept_starts.spawn_blocking_on(make, &handle));
    }));
}

/// Reads each project's chat queue on a blocking thread of its own, so Send returns at once and
/// one project's reply never holds another's. Once `shutdown` is asked for, nothing more is
/// picked up; the drain waits for the messages being read to settle (`readers`).
fn read_chat_queues(
    wf: &Arc<tamma_workflows::Workflows>,
    shutdown: CancellationToken,
    readers: TaskTracker,
) {
    wf.set_chat_queue_stopping(Arc::new(move || shutdown.is_cancelled()));
    let handle = tokio::runtime::Handle::current();
    let weak = Arc::downgrade(wf);
    wf.set_chat_queue_runner(Arc::new(move |project_id: String| {
        let weak = weak.clone();
        let read = move || {
            if let Some(wf) = weak.upgrade() {
                if let Err(e) = wf.orc_queue_drain(&project_id) {
                    tracing::warn!(project_id, error = %e, "chat queue drain failed");
                }
            }
        };
        readers.spawn_blocking_on(read, &handle);
    }));
}

/// Opens the workflow runtime (documents, lifecycle, orchestrator, governance, schedules). A
/// corrupt workflow database disables the D4 methods instead of failing daemon startup.
#[allow(clippy::too_many_arguments)]
async fn open_workflows(
    store: &Store,
    config: &DaemonConfig,
    workspace: Option<Arc<tamma_git::Workspace>>,
    hub: Option<Arc<tamma_providers::ProviderHub>>,
    turns: Arc<tamma_providers::turns::ActiveTurnRegistry>,
    connectors: Arc<std::sync::OnceLock<std::sync::Weak<tamma_connectors::Connectors>>>,
    decisions: Arc<dyn tamma_decide::DecisionEngine>,
    native: Option<Arc<tamma_computer_use::NativeRuntime>>,
    agent_pids: tamma_core::agent_pids::AgentPidRegistry,
) -> Option<Arc<tamma_workflows::Workflows>> {
    let mut cfg = config.workflows.clone();
    let workspace_for_issues = workspace.clone();
    if !config.workflow_ports_injected {
        cfg.ports = tamma_workflows::Ports::with_agent_pids(agent_pids.clone());
        // The local engine's checks (debug and coding runs, the done checks before merge,
        // mutation proofs) run code an agent wrote: inside the agent's own sandbox wherever
        // the host has one, and never unconfined when it fails there (TAM-110).
        cfg.ports.runner = Arc::new(tamma_workflows::ports::ProcessRunner {
            terminate_tree: Some(tamma_pty::process::terminate_tree),
            agent_pids: agent_pids.clone(),
            confine_with: hub.clone(),
        });
        if let Some(ws) = &workspace {
            cfg.ports.forge = Arc::new(crate::workflow_forge::WorkflowForge {
                workspace: ws.clone(),
                connectors: connectors.clone(),
            });
        }
        if let Some(hub) = &hub {
            let agent = Arc::new(tamma_workflows::ports::HubAgent::new(
                hub.clone(),
                turns.clone(),
            ));
            cfg.ports.implementer = agent.clone();
            cfg.ports.dev_agent = Some(agent.clone());
            cfg.ports.agent = agent;
            cfg.ports.requirements = Arc::new(tamma_workflows::ports::HubRequirements::new(
                hub.clone(),
                turns.clone(),
            ));
            let chat: Arc<dyn tamma_workflows::ports::ChatModel> = Arc::new(
                tamma_workflows::ports::HubChat::new(hub.clone(), turns.clone()),
            );
            // Unclear agent asks go to the Orchestrator's model, each on its own turn key.
            turns.set_approval_judge(
                Arc::new(tamma_workflows::ports::ChatJudge::new(
                    chat.clone(),
                    turns.clone(),
                )),
                tamma_providers::orchestrator_judge::JUDGE_DEADLINE,
            );
            cfg.ports.chat = chat;
        }
    }
    cfg.ports.agent_pids = agent_pids;
    if !config.workflow_ports_injected || config.decision_engine.is_some() {
        cfg.ports.decisions = decisions;
    }
    if cfg.ports.workspace.is_none() {
        cfg.ports.workspace = workspace;
    }
    let hub_for_gate = hub.clone();
    if cfg.ports.hub.is_none() {
        cfg.ports.hub = hub;
    }
    if cfg.ports.native.is_none() {
        cfg.ports.native = native;
    }
    let sink = tamma_workflows::store_sink(store.clone());
    match tokio::task::spawn_blocking(move || tamma_workflows::Workflows::open(cfg, sink)).await {
        Ok(Ok(wf)) => {
            let wf = Arc::new(wf);
            if let Some(hub) = hub_for_gate {
                hub.set_pre_start_gate(workflows_pre_start_gate(Arc::downgrade(&wf)));
            }
            // Background drives for non-waiting starts, responses and scheduled dispatches.
            let handle = tokio::runtime::Handle::current();
            let weak = Arc::downgrade(&wf);
            wf.set_kicker(Arc::new(move |workflow_id: String| {
                let weak = weak.clone();
                handle.spawn_blocking(move || {
                    if let Some(wf) = weak.upgrade() {
                        if let Err(e) = wf.drive(&workflow_id) {
                            tracing::warn!(workflow_id, error = %e, "background workflow drive failed");
                        }
                    }
                });
            }));
            wf.set_delayed_kicker(delayed_kicker(&wf));
            // A coding or debug turn's tool approval raised or resolved: the implement
            // sub-thread says again whether the person is needed, off the turn's thread.
            if let Some(agent) = wf.config().ports.dev_agent.clone() {
                let handle = tokio::runtime::Handle::current();
                let weak = Arc::downgrade(&wf);
                agent.watch_approvals(Arc::new(move |workflow_id: &str| {
                    let weak = weak.clone();
                    let workflow_id = workflow_id.to_owned();
                    handle.spawn_blocking(move || {
                        if let Some(wf) = weak.upgrade() {
                            if let Err(e) = wf.coding_approvals_changed(&workflow_id) {
                                tracing::warn!(workflow_id, error = %e, "sub-thread approval sync failed");
                            }
                        }
                    });
                }));
            }
            // Built-in issue tools reach GitHub and Linear through the connector runtime. The
            // local tracker has no store yet, so it serves no project.
            wf.set_issue_sources(crate::workflow_issues::issue_sources(
                crate::workflow_issues::ConnectorIssues {
                    workspace: workspace_for_issues,
                    connectors,
                },
            ));
            // A fired watcher wakes only its own project's Tamma, off the request path.
            let handle = tokio::runtime::Handle::current();
            let weak = Arc::downgrade(&wf);
            wf.set_waker(Arc::new(move |project_id: String, message_id: String| {
                let weak = weak.clone();
                handle.spawn_blocking(move || {
                    if let Some(wf) = weak.upgrade() {
                        if let Err(e) = wf.orc_wake(&project_id, &message_id) {
                            tracing::warn!(error = %e, "wake-up failed");
                        }
                    }
                });
            }));
            // The Orchestrator's side tasks run on background threads of their own, so its
            // turn never waits for one and a switch or the next message is never held.
            let quest_handle = tokio::runtime::Handle::current();
            let quest_weak = Arc::downgrade(&wf);
            wf.set_side_quest_runner(Arc::new(move |project_id: String, quest_id: String| {
                let weak = quest_weak.clone();
                quest_handle.spawn_blocking(move || {
                    if let Some(wf) = weak.upgrade() {
                        if let Err(e) = wf.run_side_quest(&project_id, &quest_id) {
                            tracing::warn!(project_id, quest_id, error = %e, "background thread failed");
                        }
                    }
                });
            }));
            let wake_handle = tokio::runtime::Handle::current();
            let wake_weak = Arc::downgrade(&wf);
            wf.set_peer_waker(Arc::new(move |project_id: String, message_id: String| {
                let weak = wake_weak.clone();
                wake_handle.spawn_blocking(move || {
                    if let Some(wf) = weak.upgrade() {
                        if let Err(e) = wf.wake_peer_message(&project_id, &message_id) {
                            tracing::warn!(project_id, message_id, error = %e, "background peer wake failed");
                        }
                    }
                });
            }));
            Some(wf)
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "workflows disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "workflow startup task failed");
            None
        }
    }
}

/// A busy agent process is tied to the workflow and project of the running turn it is for.
fn turn_owners(
    turns: Arc<tamma_providers::turns::ActiveTurnRegistry>,
) -> tamma_workflows::machine::TurnOwners {
    Arc::new(move |turn| {
        turns
            .running_identity(turn)
            .map(|t| tamma_workflows::machine::TurnOwner {
                workflow_id: t.workflow_id,
                project_id: t.project_id,
            })
    })
}

fn delayed_kicker(wf: &Arc<tamma_workflows::Workflows>) -> tamma_workflows::service::DelayedKicker {
    let delay_handle = tokio::runtime::Handle::current();
    let delay_weak = Arc::downgrade(wf);
    Arc::new(move |id: String, delay_ms: u64| {
        let weak = delay_weak.clone();
        let blocking_handle = delay_handle.clone();
        delay_handle.spawn(async move {
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            let _ = blocking_handle
                .spawn_blocking(move || {
                    if let Some(wf) = weak.upgrade() {
                        if let Err(e) = wf.resume_backoff(&id) {
                            tracing::warn!(id, error = %e, "delayed backoff wake failed");
                        }
                    }
                })
                .await;
        });
    })
}

/// Opens the connector runtime (accounts, sync cache, stacks, forges, trackers) and runs its
/// restart recovery. A corrupt connector database disables the D8 methods instead of failing
/// daemon startup.
async fn open_connectors(
    store: &Store,
    config: &DaemonConfig,
    workspace: Option<Arc<tamma_git::Workspace>>,
    workflows: Option<Arc<tamma_workflows::Workflows>>,
) -> Option<Arc<tamma_connectors::Connectors>> {
    let mut cfg = config.connectors.clone();
    if cfg.workspace.is_none() {
        cfg.workspace = workspace;
    }
    if let Some(wf) = &workflows {
        cfg.governance = Arc::new(crate::ipc::WorkflowGovernance(Arc::downgrade(wf)));
    }
    let sink = tamma_connectors::store_sink(store.clone());
    let opened = tokio::task::spawn_blocking(move || {
        let svc = tamma_connectors::Connectors::open(cfg, sink)?;
        if let Some(wf) = &workflows {
            svc.set_document_source(crate::ipc::connector_document_source(wf));
            // The designer's Juice tools run through the connector's sign-in.
            wf.set_design_service(svc.juice().clone());
        }
        let report = svc.recover()?;
        // Move older file credentials into the keychain; failures leave them working.
        match svc.migrate_credentials() {
            Ok(0) => {}
            Ok(moved) => tracing::info!(moved, "connector credentials moved to the keychain"),
            Err(e) => tracing::warn!(code = ?e.code, "moving connector credentials to the keychain failed"),
        }
        svc.flush();
        Ok::<_, tamma_connectors::ConnectorError>((svc, report))
    })
    .await;
    match opened {
        Ok(Ok((svc, report))) => {
            tracing::info!(%report, "connector runtime recovered");
            Some(Arc::new(svc))
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "connectors disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "connector startup task failed");
            None
        }
    }
}

/// Binds the Saqr host to the store. When Saqr state already exists (remote access was used
/// before) the runtime opens at start so restart recovery and outbox redelivery run early: in
/// the background when the root key is in the OS keychain (a prompt never holds up start-up;
/// the first call waits on the same open), inline otherwise; otherwise no identity is minted until the first Saqr call. Opening reads the root
/// key from the OS keychain (moving an older `saqr.key` file into it once). A corrupt Saqr state
/// or a keychain that can't be read (locked, headless) is logged and retried on the next call
/// instead of failing the daemon; remote access stays off meanwhile.
async fn open_saqr(store: &Store, config: &DaemonConfig) -> Option<Arc<crate::ipc::SaqrHost>> {
    let host = Arc::new(crate::ipc::SaqrHost::new(
        config.saqr_config(),
        store.clone(),
    ));
    // In the OS keychain the read may wait on the macOS access check or a prompt: open in
    // the background, never holding up start-up (an early call waits on the same open).
    let in_os_keychain = config.saqr.root_key.is_none() && config.saqr_vault.is_none();
    if host.provisioned() && in_os_keychain {
        host.warm_in_background();
    } else if host.provisioned() {
        let h = host.clone();
        match tokio::task::spawn_blocking(move || h.runtime().map(|_| ())).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(code = e.code, "saqr deferred: state failed to open"),
            Err(e) => tracing::warn!(error = %e, "saqr startup task failed"),
        }
    }
    Some(host)
}

/// Opens the Lawh runtime, runs its restart recovery (outbox redelivery, staging reaper) and
/// delivers any gate resumes that were committed before the last shutdown. A corrupt Lawh
/// catalog disables the D10 methods instead of failing daemon startup.
async fn open_lawh(
    store: &Store,
    config: &DaemonConfig,
    workflows: Option<Arc<tamma_workflows::Workflows>>,
) -> Option<Arc<tamma_lawh::Lawh>> {
    let cfg = config.lawh.clone();
    let sink = crate::ipc::lawh_store_sink(store.clone());
    let opened = tokio::task::spawn_blocking(move || {
        let svc = tamma_lawh::Lawh::open(cfg, sink)?;
        svc.recover()?;
        crate::ipc::lawh_drain_gates(&svc, workflows.as_ref());
        svc.flush();
        Ok::<_, tamma_lawh::LawhError>(svc)
    })
    .await;
    match opened {
        Ok(Ok(svc)) => Some(Arc::new(svc)),
        Ok(Err(e)) => {
            tracing::warn!(code = e.code, "lawh disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "lawh startup task failed");
            None
        }
    }
}

/// Opens the thread runtime and runs its restart recovery: in-flight attempts are sealed and
/// re-queued, pending checkouts reconciled, undelivered child notices wake their parents and
/// committed events are redelivered. A corrupt thread database disables the D9 methods
/// instead of failing daemon startup.
async fn open_threads(
    store: &Store,
    config: &DaemonConfig,
    workspace: Option<Arc<tamma_git::Workspace>>,
    providers: Option<Arc<tamma_providers::ProviderHub>>,
    turns: Arc<tamma_providers::turns::ActiveTurnRegistry>,
    workflows: Option<Arc<tamma_workflows::Workflows>>,
) -> Option<Arc<tamma_threads::Threads>> {
    let mut cfg = config.threads.clone();
    if cfg.workspace.is_none() {
        cfg.workspace = workspace;
    }
    if let Some(hub) = providers {
        cfg.providers = Arc::new(tamma_threads::HubProviders::new(hub).with_registry(turns));
    }
    if let Some(wf) = &workflows {
        cfg.governance = Arc::new(crate::ipc::ThreadGovernance(Arc::downgrade(wf)));
    }
    let sink = tamma_threads::store_sink(store.clone());
    let handle = tokio::runtime::Handle::current();
    let opened = tokio::task::spawn_blocking(move || {
        let svc = Arc::new(tamma_threads::Threads::open(cfg, sink)?);
        svc.set_kicker(crate::ipc::thread_kicker(&svc, handle));
        let report = svc.recover()?;
        Ok::<_, tamma_threads::ThreadsError>((svc, report))
    })
    .await;
    match opened {
        Ok(Ok((svc, report))) => {
            tracing::info!(
                interrupted = report["interrupted_attempts"].as_u64().unwrap_or(0),
                woken = report["woken_parents"].as_u64().unwrap_or(0),
                checkouts = report["reconciled_checkouts"].as_u64().unwrap_or(0),
                "thread runtime recovered"
            );
            Some(svc)
        }
        Ok(Err(e)) => {
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "threads disabled"
            );
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "thread startup task failed");
            None
        }
    }
}

/// The saved flows and the checks of their `store` (with the folder they are saved in), then
/// restart recovery (outbox redelivery, resident orc boot, unknown schedule claims, acceptance
/// redelivery, resuming interrupted workflows) and the schedule ticker, all off the request
/// path. The returned task ends once recovery is done and, after shutdown, the ticker and the
/// flow checks have stopped: the drain waits for it, so nothing of this daemon still works on the
/// state root (or sends a run's cancel again) after the lock is released.
pub(crate) async fn start_workflow_background(
    wf: Arc<tamma_workflows::Workflows>,
    store: Option<(&crate::flow_store::FlowStoreConfig, PathBuf)>,
    tick: Option<Duration>,
    connected: Arc<tokio::sync::Notify>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    // The saved flows are in place before the workflows recover: a recovery may start one.
    let flows = match store {
        Some((store, saved)) => crate::flow_store::Flows::open(store, saved, wf.clone()).await,
        None => None,
    };
    // No store, or nothing that checks it: what is saved is all there will be, so no stage
    // waits for a prompt to download (it gets what answers, or `PROMPT.NOT_FOUND`), and no
    // start waits for a flow to download (the starts kept from before end, saying why).
    if flows.is_none() || tick.is_none() {
        let off = wf.clone();
        let mark = move || {
            off.set_shared_flows_off();
            off.set_prompt_store_off();
        };
        if let Err(e) = tokio::task::spawn_blocking(mark).await {
            tracing::warn!(error = %e, "the prompts were not marked as final");
        }
    }
    let recovering = wf.clone();
    let recovery = tokio::task::spawn_blocking(move || match recovering.recover() {
        Ok(report) => tracing::info!(%report, "workflow runtime recovered"),
        Err(e) => tracing::warn!(error = %e, "workflow recovery failed"),
    });
    let Some(period) = tick else {
        return tokio::spawn(async move {
            let _ = recovery.await;
        });
    };
    let checks = flows.map(|flows| flows.start(shutdown.clone(), connected));
    let ticks = async move {
        let _ = recovery.await;
        // A shutdown that came while recovery ran stops here: no tick after it.
        if shutdown.is_cancelled() {
            return;
        }
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                // Shutdown wins over a tick that is due at the same moment.
                biased;
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let wf = wf.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(e) = wf.schedule_tick() {
                            tracing::warn!(error = %e, "schedule tick failed");
                        }
                        if let Err(e) = wf.watch_tick() {
                            tracing::warn!(error = %e, "watcher tick failed");
                        }
                        if let Err(e) = wf.orc_peer_retry_offline(serde_json::Value::Null) {
                            tracing::warn!(error = %e, "offline peer retry tick failed");
                        }
                        if let Err(e) = wf.intake_tick() {
                            tracing::warn!(error = %e, "issue progress tick failed");
                        }
                        if let Err(e) = wf.backoff_tick() {
                            tracing::warn!(error = %e, "backoff wake tick failed");
                        }
                    })
                    .await;
                }
            }
        }
    };
    tokio::spawn(async move {
        ticks.await;
        if let Some(checks) = checks {
            let _ = checks.await;
        }
    })
}

/// Opens the Tamma AI Brain client (local state only — no network I/O) and binds the
/// production step executor. A corrupt Brain state disables `brain.*` instead of failing
/// daemon startup; Free mode and every local feature are unaffected either way.
async fn open_brain(
    config: &DaemonConfig,
    state: &ServerState,
) -> Option<Arc<tamma_brain_client::BrainService>> {
    let mut exec = crate::brain_exec::DaemonExecutor::new(
        state.providers.clone(),
        config
            .workspace_roots
            .iter()
            .find_map(|p| tamma_core::paths::canonicalize(p).ok()),
        state
            .workflows
            .as_ref()
            .map(Arc::downgrade)
            .unwrap_or_default(),
        None,
        state.agent_pids.clone(),
    );
    exec.projects = state.threads.as_ref().map(Arc::downgrade);
    let exec = Arc::new(exec);
    let cfg = config.brain.clone();
    match tokio::task::spawn_blocking(move || tamma_brain_client::BrainService::open(cfg, exec))
        .await
    {
        Ok(Ok(svc)) => {
            // The sign-in service's refresh token lives in the OS keychain; a hermetic daemon
            // keeps it in memory.
            svc.set_issuer_vault(issuer_vault(config));
            let workflows = state
                .workflows
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default();
            // The folder a standalone run works in, found as its executor finds it.
            let workspace_root = config
                .workspace_roots
                .iter()
                .find_map(|p| tamma_core::paths::canonicalize(p).ok());
            let projects = state.threads.as_ref().map(Arc::downgrade);
            let engines = workflows.clone();
            let svc = svc.with_engine_observer(Arc::new(move |used| {
                // `TAMMA_AI.RUN.ENGINE`: ids and the engine only, once per run.
                if let Some(workflows) = engines.upgrade() {
                    if let Err(e) = workflows.record_tamma_ai_engine(
                        &used.run_id,
                        &used.workflow_id,
                        used.engine.as_str(),
                        used.requested.as_str(),
                    ) {
                        tracing::warn!(error = %e, "could not record a Tamma AI run's engine");
                    }
                }
            }));
            Some(Arc::new(svc.with_standalone_observer(Arc::new(
                move |id, status| {
                    // Every standalone run gets Tamma's own check when it ends, a run the
                    // server marked completed included: it is shown and reported as done
                    // only if that check passes.
                    if let Some(workflows) = workflows.upgrade() {
                        let folder = workspace_root
                            .clone()
                            .or_else(|| {
                                let projects = projects.as_ref()?.upgrade()?;
                                projects.sole_project_path().ok()?.map(PathBuf::from)
                            })
                            .and_then(|p| tamma_core::paths::canonicalize(p).ok());
                        if let Err(e) =
                            workflows.standalone_completion(id, status, folder.as_deref())
                        {
                            tracing::warn!(error = %e, "could not record local completion check");
                        }
                    }
                },
            ))))
        }
        Ok(Err(e)) => {
            tracing::warn!(code = %e.stable_code(), "tamma ai brain client disabled");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "brain startup task failed");
            None
        }
    }
}

/// Opens the native runtime with a synchronous DCB audit sink, then reconciles GUI effects
/// that were admitted before a crash but never got an outcome.
async fn open_native(
    store: &Store,
    config: &DaemonConfig,
) -> Option<Arc<tamma_computer_use::NativeRuntime>> {
    let cfg = config.native.clone();
    let store = store.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let runtime = tamma_computer_use::NativeRuntime::open(
            cfg,
            crate::ipc::native_store_sink(store.clone()),
        )?;
        crate::ipc::native_reconcile_at_start(&runtime, &store);
        Ok::<_, tamma_computer_use::CuError>(runtime)
    })
    .await;
    match opened {
        Ok(Ok(runtime)) => Some(Arc::new(runtime)),
        Ok(Err(e)) => {
            tracing::warn!(
                code = e.code,
                "native runtime unavailable: state failed to open"
            );
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "native runtime startup task failed");
            None
        }
    }
}

/// How often stale or expired account limits are re-checked and waiting work is resumed
/// (each account is still re-checked at most once per `tamma_providers::limits::RECHECK_MIN_GAP_MS`).
const LIMITS_TICK: Duration = Duration::from_secs(60);

/// Re-checks stale or expired account limits, then resumes workflow runs and threads that
/// waited for an account whose limit has reset. Routing applies the normal rules to resumed work.
fn start_limits_background(
    state: Arc<ServerState>,
    period: Option<Duration>,
    shutdown: CancellationToken,
) {
    let Some(period) = period else {
        return;
    };
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let state = state.clone();
                    let _ = tokio::task::spawn_blocking(move || limits_tick(&state)).await;
                }
            }
        }
    });
}

/// One background limits tick. Fresh readings first; then only work waiting on an account that
/// can run again resumes (the hub decides, per account).
///
/// Until the automation tutorial is finished, only plain account reads run (model lists and
/// limit reads over HTTP, which show accounts and take no action): a re-check that starts the
/// model is skipped, and waiting work is not resumed. Finishing the tutorial resumes it. The
/// person's own chat messages are no automation: a queue of them is looked at on every tick.
pub(crate) fn limits_tick(state: &ServerState) -> LimitsTick {
    let Some(hub) = state.providers.clone() else {
        crate::ipc::providers::read_chat_queues(state);
        return LimitsTick::NoAccounts;
    };
    let automation_on = state
        .workflows
        .as_ref()
        .is_some_and(|w| w.unprompted_work_allowed().unwrap_or(false));
    if !automation_on {
        hub.recheck_stale_without_model();
        crate::ipc::providers::read_chat_queues(state);
        crate::ipc::usage::refresh_widget_snapshot_file(state);
        return LimitsTick::ReadsOnly;
    }
    hub.recheck_stale();
    crate::ipc::providers::resume_waiting_work(state, &hub);
    crate::ipc::usage::refresh_widget_snapshot_file(state);
    LimitsTick::Full
}

/// What a limits tick did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LimitsTick {
    NoAccounts,
    /// The automation tutorial is not finished: plain reads only, nothing resumed.
    ReadsOnly,
    Full,
}

/// The D2-6 watchdog: periodic health checks that heal what is healable.
fn start_watchdog(state: Arc<ServerState>, period: Option<Duration>, shutdown: CancellationToken) {
    let Some(period) = period else {
        return;
    };
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let state = state.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let inputs = crate::telemetry::HealthInputs {
                            store: &state.store,
                            native: state.native.as_deref(),
                            context: state.context.as_deref(),
                        };
                        state.health.watchdog_tick(&inputs);
                    })
                    .await;
                }
            }
        }
    });
}

async fn reject_overloaded(stream: crate::ipc::transport::BoxStream) {
    use futures_util::SinkExt;
    let mut framed = tokio_util::codec::FramedWrite::new(stream, FrameCodec::default());
    let response = Response::err(
        serde_json::Value::Null,
        RpcError::new(
            tamma_core::ErrorCode::Overloaded,
            "connection limit reached",
        ),
    );
    if let Ok(bytes) = serde_json::to_vec(&response) {
        let _ = framed.send(Frame::json(bytes)).await;
    }
}

async fn serve(
    state: Arc<ServerState>,
    mut listener: Listener,
    lock: InstanceLock,
    act_sink: Option<tamma_core::act_own::SinkGuard>,
    config: DaemonConfig,
    workflow_background: Option<tokio::task::JoinHandle<()>>,
) -> Option<InstanceLock> {
    // Before the first request: paired devices see the person's label from the start.
    crate::ipc::gateway::load_host_label(&state).await;
    let tracker = TaskTracker::new();
    tracker.spawn(crate::ipc::gateway::supervise(state.clone()));
    let slots = Arc::new(Semaphore::new(config.max_connections));
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => match slots.clone().try_acquire_owned() {
                    Ok(permit) => {
                        let state = state.clone();
                        tracker.spawn(async move {
                            serve_connection(state, stream, peer).await;
                            drop(permit);
                        });
                    }
                    Err(_) => {
                        tracing::warn!("connection limit reached");
                        tracker.spawn(reject_overloaded(stream));
                    }
                },
                Err(e) => {
                    tracing::error!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    tracing::info!("draining connections");
    tracker.close();
    // Live provider turns end now: pending approvals deny (fail closed), workers wind down.
    state.turns.cancel_all();
    // Heavy steps queued at the load gate leave the queue now.
    if let Some(wf) = &state.workflows {
        wf.close_load_gate();
    }
    // A storage measurement still walking folders stops at its next check.
    state.storage.cancel();
    if tokio::time::timeout(config.drain_timeout, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("drain timeout elapsed; closing remaining connections");
    }
    // The kept starts remote access opening made settle before the stores close.
    state.kept_starts.close();
    if tokio::time::timeout(config.drain_timeout, state.kept_starts.wait())
        .await
        .is_err()
    {
        tracing::warn!("kept flow starts were still being made at shutdown");
    }
    // The chat messages whose replies just ended are recorded as cut off before the stores close.
    state.chat_queues.close();
    if tokio::time::timeout(config.drain_timeout, state.chat_queues.wait())
        .await
        .is_err()
    {
        tracing::warn!("a chat reply is still running at shutdown; it shows as cut off next time");
    }
    if let Some(g) = state.github.clone() {
        g.shutdown(config.drain_timeout).await;
    }
    // Remote Brain runs stop at their next await point and record `cancelled`.
    if let Some(b) = state.brain.clone() {
        b.shutdown(config.drain_timeout).await;
    }
    // Stop owned terminals (and record their exits) before the store closes.
    let pty = state.pty.clone();
    let _ = tokio::task::spawn_blocking(move || pty.shutdown()).await;
    // Close the added MCP servers' connections (a command server is stopped) and any browser
    // sign-in still waiting.
    let mcp = state.mcp_servers.clone();
    let _ = tokio::task::spawn_blocking(move || mcp.shutdown()).await;
    // Restart recovery, the schedule ticker and the flow checks finish first (the last two stop
    // at shutdown), so they neither write the stores nor call out once this daemon has stopped.
    if let Some(mut background) = workflow_background {
        if tokio::time::timeout(config.drain_timeout, &mut background)
            .await
            .is_err()
        {
            // Abort rather than detach: the task must not go on into the ticker once the
            // stores are closed (a blocking step already running can't be stopped).
            background.abort();
            tracing::warn!(
                "workflow recovery, a schedule tick or a flow check still running at shutdown"
            );
        }
    }
    // Deliver any committed workflow events before the store closes (the rest redeliver at
    // the next start).
    if let Some(wf) = state.workflows.clone() {
        let _ = tokio::task::spawn_blocking(move || wf.flush()).await;
    }
    if let Some(c) = state.connectors.clone() {
        let _ = tokio::task::spawn_blocking(move || c.flush()).await;
    }
    if let Some(t) = state.threads.clone() {
        let _ = tokio::task::spawn_blocking(move || t.flush()).await;
    }
    if let Some(l) = state.lawh.clone() {
        let _ = tokio::task::spawn_blocking(move || l.flush()).await;
    }
    if let Some(host) = state.saqr.as_ref() {
        host.wait_warm(config.drain_timeout).await;
    }
    if let Some(s) = state.saqr.as_ref().and_then(|h| h.opened()) {
        let _ = tokio::task::spawn_blocking(move || s.flush()).await;
    }
    if let Some(context) = state.context.clone() {
        let _ = tokio::task::spawn_blocking(move || context.shutdown()).await;
    }
    // Last of the drain's work, so nothing above loses a save. The provider hub's model
    // refreshes (started after an account change) finish or are left behind, and the hub stops
    // saving, whatever thread asks: once this daemon releases the folder, the next one owns
    // `state.json`.
    if let Some(hub) = state.providers.clone() {
        let timeout = config.drain_timeout;
        let _ = tokio::task::spawn_blocking(move || hub.close(timeout)).await;
    }
    close_act_sink(act_sink).await;
    close_store(&state).await;
    listener.cleanup();
    tracing::info!("tammad stopped");
    if config.hold_lock_after_drain {
        return Some(lock);
    }
    lock.release();
    None
}

fn workflows_pre_start_gate(
    wf: std::sync::Weak<tamma_workflows::Workflows>,
) -> Arc<dyn tamma_providers::pre_start::PreStartGate> {
    #[derive(Debug)]
    struct WorkflowsPreStartGate(std::sync::Weak<tamma_workflows::Workflows>);
    impl tamma_providers::pre_start::PreStartGate for WorkflowsPreStartGate {
        fn check(
            &self,
            req: &tamma_providers::pre_start::PreStartRequest<'_>,
        ) -> tamma_providers::pre_start::PreStartVerdict {
            if req.is_metered_api && req.spend_over_limit {
                return tamma_providers::pre_start::PreStartVerdict::deny(
                    "spend_over_limit",
                    "Project monthly spending limit reached; approval is required before starting another paid AI turn.",
                );
            }
            let wf_opt = self.0.upgrade();
            let persisted_lowered = match wf_opt.as_ref() {
                Some(wf) => match wf.lowered_dial_for(req.workflow_id) {
                    Ok(v) => v,
                    Err(_) if req.work_level.is_some() => {
                        return tamma_providers::pre_start::PreStartVerdict::deny(
                            "level_check_unavailable",
                            "Unable to read the run's autonomy level; refusing to start a writing turn until it can be checked.",
                        );
                    }
                    Err(_) => None,
                },
                None if req.work_level.is_some() => {
                    return tamma_providers::pre_start::PreStartVerdict::deny(
                        "level_check_unavailable",
                        "Unable to read the run's autonomy level; refusing to start a writing turn until it can be checked.",
                    );
                }
                None => None,
            };
            let effective_lowered = match (req.lowered_dial, persisted_lowered) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if effective_lowered
                .zip(req.work_level)
                .is_some_and(|(dial, min)| dial < min)
            {
                return tamma_providers::pre_start::PreStartVerdict::deny(
                    "level_lowered",
                    "Autonomy level was lowered below this writing turn's required level; refusing to start until the level is raised.",
                );
            }
            if let Some(wf) = wf_opt {
                if wf.is_workflow_cancelled(req.workflow_id) {
                    return tamma_providers::pre_start::PreStartVerdict::deny(
                        "workflow_cancelled",
                        "Workflow is cancelled; refusing to start a new AI attempt.",
                    );
                }
            }
            tamma_providers::pre_start::PreStartVerdict::Allow
        }
    }
    Arc::new(WorkflowsPreStartGate(wf))
}

#[cfg(test)]
mod tests {
    use super::*;
    mod flow_triggers;
    mod prompt_wait;
    mod watchdog;

    /// A daemon that stopped mid-turn left a turn's private folder: the next one clears it at
    /// startup (`open_sandbox`), before any turn can run, and leaves everything else there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_clears_folders_turns_left_behind() {
        let dir = tempfile::Builder::new().prefix("dl").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let folders = root.path().join("turn-scratch");
        let left = folders.join(format!("turn-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(left.join("nested")).unwrap();
        std::fs::write(left.join("nested").join("file"), b"x").unwrap();
        let other = folders.join("keep-me");
        std::fs::create_dir_all(&other).unwrap();
        let mut config = DaemonConfig::new(root);
        config.schedule_tick = None;
        let daemon = crate::start(config).await.unwrap();
        assert!(
            !left.exists(),
            "the leftover turn folder is cleared at startup"
        );
        assert!(other.is_dir(), "only turn folders are touched");
        daemon.shutdown().await;
    }

    /// `tammad store-smoke` runs the shipped binary with [`DaemonConfig::hermetic`]: none of
    /// the keychain's vaults is chosen, and the start-up keychain check has no Tamma entries to
    /// look at. The same home without the flag would use the keychain's (not opened here).
    #[test]
    fn a_hermetic_daemon_never_opens_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let hermetic = DaemonConfig::hermetic(StateRoot::open(dir.path()).unwrap());
        assert!(hermetic.hermetic);
        assert!(format!("{:?}", digest_vault(&hermetic)).starts_with("MemoryVault"));
        assert!(format!("{:?}", issuer_vault(&hermetic)).starts_with("MemoryVault"));
        assert_eq!(keychain_secret_scope(&hermetic), None);
        assert_eq!(hermetic.providers.env_secrets.backend(), "memory");

        // The same home without the flag (as `tammad run` on a person's computer) uses the
        // keychain's. Nothing is opened by building it.
        let own = DaemonConfig::for_harness(StateRoot::open(dir.path()).unwrap(), false);
        assert!(!own.hermetic);
        assert_ne!(own.providers.env_secrets.backend(), "memory");
        assert!(format!("{:?}", digest_vault(&own)).starts_with("KeychainVault"));
        assert!(format!("{:?}", issuer_vault(&own)).starts_with("SignInKeychain"));
        assert!(keychain_secret_scope(&own).is_some());
    }

    /// The drain closes the provider hub: a thread of this daemon still running afterwards (a
    /// model refresh, a sign-in) never writes `state.json`, which the next daemon on the folder
    /// owns once this one has stopped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_drain_closes_the_provider_hub_so_nothing_saves_after_it() {
        let dir = tempfile::Builder::new().prefix("dl").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let mut config = DaemonConfig::new(root);
        config.schedule_tick = None;
        let state_path = config.providers.providers_dir.join("state.json");
        let daemon = crate::start(config).await.unwrap();
        let hub = daemon
            .state
            .providers
            .clone()
            .expect("the provider hub opens");
        assert!(!hub.is_closed());
        daemon.shutdown().await;
        assert!(hub.is_closed(), "the drain left the provider hub open");
        // As the next daemon would: its file stays as it wrote it.
        let next = br#"{"written_by":"the next daemon"}"#;
        std::fs::write(&state_path, next).unwrap();
        tokio::task::spawn_blocking(move || hub.set_local_test_server(false).unwrap())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&state_path).unwrap(), next);
    }

    /// Until the automation tutorial is finished, the background limits tick only reads
    /// accounts: it neither starts a model to re-check a limit nor resumes waiting work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_limits_tick_only_reads_until_the_tutorial_is_finished() {
        let dir = tempfile::Builder::new().prefix("dl").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        let mut config = DaemonConfig::new(root);
        config.schedule_tick = None;
        let daemon = crate::start(config).await.unwrap();
        // Only this test's own calls count: the daemon's startup recovery reads the queues too,
        // on a thread of its own and at a moment of its own.
        thread_local! {
            static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let tick = |state: Arc<ServerState>| async move {
            tokio::task::spawn_blocking(move || {
                OURS.set(true);
                let ticked = limits_tick(&state);
                OURS.set(false);
                ticked
            })
            .await
            .unwrap()
        };
        // The person's own waiting messages are not unprompted work: every tick looks at them.
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let workflows = daemon.state.workflows.clone().unwrap();
        let count = reads.clone();
        workflows.set_chat_queue_runner(Arc::new(move |_| {
            if OURS.get() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }));
        let hello = serde_json::json!({"project_id": "proj", "text": "hello"});
        OURS.set(true);
        workflows
            .orc_queue_enqueue(hello, "local:test", None, true)
            .unwrap();
        OURS.set(false);
        let reads = || reads.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(reads(), 1);
        assert_eq!(tick(daemon.state.clone()).await, LimitsTick::ReadsOnly);
        assert_eq!(reads(), 2);
        let ticks: Vec<serde_json::Value> = tamma_workflows::tutorial::STATEMENTS
            .iter()
            .map(|(screen, statement)| {
                serde_json::json!({"screen": screen, "statement": statement, "at": "2026-12-01T10:00:00Z"})
            })
            .collect();
        daemon
            .state
            .workflows
            .as_ref()
            .unwrap()
            .governance_tutorial_complete(
                serde_json::json!({"version": tamma_workflows::tutorial::TUTORIAL_VERSION, "level": 75, "ticks": ticks}),
                "local:test",
            )
            .unwrap();
        assert_eq!(tick(daemon.state.clone()).await, LimitsTick::Full);
        assert_eq!(reads(), 3);
        daemon.shutdown().await;
    }

    #[test]
    fn tamma_cli_resolution_prefers_explicit_then_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("custom-tamma");
        assert_eq!(
            resolve_tamma_cli(Some(explicit.clone().into_os_string()), None),
            Some(explicit)
        );
        // Empty explicit values are ignored; no sibling means no injection.
        let exe = dir.path().join(if cfg!(windows) {
            "tammad.exe"
        } else {
            "tammad"
        });
        assert_eq!(
            resolve_tamma_cli(Some(std::ffi::OsString::new()), Some(exe.clone())),
            None
        );
        let cli = dir
            .path()
            .join(if cfg!(windows) { "tamma.exe" } else { "tamma" });
        std::fs::write(&cli, b"").unwrap();
        assert_eq!(resolve_tamma_cli(None, Some(exe)), Some(cli.clone()));
        // The CLI itself hosting the daemon resolves to itself.
        assert_eq!(
            resolve_tamma_cli(None, Some(cli.clone())),
            Some(cli.clone())
        );

        let root = StateRoot::open(dir.path()).unwrap();
        let spec = tamma_mcp_spec(&cli, &root);
        assert_eq!(spec.name, "tamma");
        assert_eq!(spec.args.first().map(String::as_str), Some("--home"));
        assert_eq!(spec.args.last().map(String::as_str), Some("mcp"));
        assert!(spec.args.iter().any(|a| a == "--no-bootstrap"));
        assert_eq!(spec.env.len(), 1);
        assert_eq!(
            spec.env
                .get(tamma_core::AGENT_SESSION_ENV)
                .map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn a_running_turn_is_owned_by_its_workflow_and_project() {
        let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(
            tamma_providers::events::null_sink(),
        ));
        let turn = turns
            .register_running_for_tests("wf-owner", Some("proj-owner"))
            .unwrap();
        let owners = turn_owners(turns);
        let owner = owners(&turn).unwrap();
        assert_eq!(owner.workflow_id, "wf-owner");
        assert_eq!(owner.project_id.as_deref(), Some("proj-owner"));
        assert!(owners("no-such-turn").is_none());
    }

    #[test]
    fn pre_start_gate_enforces_persisted_dial_between_turns_across_restart_and_fails_closed() {
        use tamma_providers::clock::SystemClock;
        use tamma_providers::driver::{CollectingSink, TurnExecutionContext};
        use tamma_providers::drivers::ScriptedFactory;
        use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("workflows");
        tamma_workflows::tutorial::testing::seed_finished(&db_dir).unwrap();

        let open_wf = || {
            let cfg = tamma_workflows::WorkflowsConfig::new(
                db_dir.clone(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            );
            Arc::new(
                tamma_workflows::Workflows::open(cfg, tamma_workflows::events::null_sink())
                    .unwrap(),
            )
        };
        let open_hub = |wf: &Arc<tamma_workflows::Workflows>, sub: &str| {
            let factory = ScriptedFactory::new();
            let mut config = HubConfig::new(dir.path().join(sub));
            config.factory = factory.clone();
            config.clock = Arc::new(SystemClock);
            config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
            let hub = Arc::new(
                ProviderHub::open(
                    config,
                    Arc::new(|_| {}),
                    tamma_core::agent_pids::AgentPidRegistry::new(),
                )
                .unwrap(),
            );
            hub.register(
                serde_json::from_value(serde_json::json!({
                    "instance_id": "primary",
                    "driver": "claude",
                    "account": "primary@example.com",
                    "account_home": "isolated",
                    "display_name": "Primary",
                    "billing": "subscription",
                    "models": ["m"],
                }))
                .unwrap(),
            )
            .unwrap();
            hub.set_chain(
                serde_json::from_value(serde_json::json!({"chain": {
                    "id": "coding",
                    "scope": {"role": "coder"},
                    "entries": [{"instance_id": "primary", "model": "m"}],
                }}))
                .unwrap(),
            )
            .unwrap();
            hub.set_chain(
                serde_json::from_value(serde_json::json!({"chain": {
                    "id": "chat",
                    "scope": {"role": "orchestrator"},
                    "entries": [{"instance_id": "primary", "model": "m"}],
                }}))
                .unwrap(),
            )
            .unwrap();
            hub.set_pre_start_gate(workflows_pre_start_gate(Arc::downgrade(wf)));
            (factory, hub)
        };

        // 1) Open workflow, lower dial between turns (no active turn).
        let wf = open_wf();
        wf.governance_dial_set(serde_json::json!({"value": 80}), "desktop")
            .unwrap();
        {
            let conn = rusqlite::Connection::open(db_dir.join("workflows.sqlite")).unwrap();
            conn.execute(
                "INSERT INTO workflows (
                    workflow_id, definition_id, definition_version, issue_id, project_id,
                    correlation_id, status, stage_index, generation, dry_run,
                    params, graph, accepted, outputs, created_at, updated_at
                ) VALUES (
                    'wf-e2e', 'adl.issue-to-pr', 1, 'ISSUE-1', 'proj-1',
                    'corr-1', 'running', 0, 1, 0,
                    '{}', '[]', '{}', '{}', '2026-12-29T00:00:00.000Z', '2026-12-29T00:00:00.000Z'
                )",
                [],
            )
            .unwrap();
        }
        wf.governance_dial_set(serde_json::json!({"value": 20}), "desktop")
            .unwrap();

        let (factory1, hub1) = open_hub(&wf, "hub-1");
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let write_spec = || {
            serde_json::from_value::<tamma_providers::hub::TurnSpec>(serde_json::json!({
                "workflow_id": "wf-e2e",
                "role": "coder",
                "input": "edit code",
            }))
            .unwrap()
        };
        let chat_spec = || {
            serde_json::from_value::<tamma_providers::hub::TurnSpec>(serde_json::json!({
                "workflow_id": "wf-e2e",
                "role": "orchestrator",
                "input": "hello",
            }))
            .unwrap()
        };
        let err = hub1.run_turn_streaming(write_spec(), &exec).unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["reason"].as_str()),
            Some("level_lowered"),
            "{err:?}"
        );
        assert_eq!(factory1.account("primary").counters().turns, 0);
        // Non-writing turn still runs.
        hub1.run_turn_streaming(chat_spec(), &exec).unwrap();
        assert_eq!(factory1.account("primary").counters().turns, 1);

        // 2) Restart both Workflows and ProviderHub (fresh empty in-memory state): still refused.
        drop(hub1);
        drop(wf);
        let wf = open_wf();
        let (factory2, hub2) = open_hub(&wf, "hub-2");
        let err = hub2.run_turn_streaming(write_spec(), &exec).unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["reason"].as_str()),
            Some("level_lowered"),
            "{err:?}"
        );
        assert_eq!(factory2.account("primary").counters().turns, 0);

        // 3) Raise dial back to 60: writing turn now starts.
        wf.governance_dial_set(serde_json::json!({"value": 60}), "desktop")
            .unwrap();
        hub2.run_turn_streaming(write_spec(), &exec).unwrap();
        assert_eq!(factory2.account("primary").counters().turns, 1);

        // 4) Unreadable run_dial_floors table fails closed for writing turns, allows non-writing.
        {
            let conn = rusqlite::Connection::open(db_dir.join("workflows.sqlite")).unwrap();
            conn.execute("DROP TABLE run_dial_floors", []).unwrap();
        }
        let err = hub2.run_turn_streaming(write_spec(), &exec).unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["reason"].as_str()),
            Some("level_check_unavailable"),
            "{err:?}"
        );
        assert_eq!(factory2.account("primary").counters().turns, 1);
        hub2.run_turn_streaming(chat_spec(), &exec).unwrap();
        assert_eq!(factory2.account("primary").counters().turns, 2);

        // 5) Dropped Workflows handle also fails closed for writing turns.
        drop(wf);
        let err = hub2.run_turn_streaming(write_spec(), &exec).unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["reason"].as_str()),
            Some("level_check_unavailable"),
            "{err:?}"
        );
        assert_eq!(factory2.account("primary").counters().turns, 2);
    }
}
