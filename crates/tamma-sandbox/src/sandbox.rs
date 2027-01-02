//! The ready sandbox, the self-test that makes one, and the verified spawn.

use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Output, Stdio};
#[cfg(target_os = "macos")]
use std::sync::Mutex;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tamma_core::process::Cmd;

/// On macOS, `pipe2(O_CLOEXEC)` is unavailable so Rust `std` sets close-on-exec via a separate
/// `ioctl(FIOCLEX)` after `pipe()`. Serializing `tamma-sandbox`'s own `Command::spawn` calls
/// prevents another sandbox thread from spawning a child during that window and inheriting the
/// stdout pipe write end (which would keep the pipe open past child exit and turn
/// `Unavailable::NoReport` into `Unavailable::Timeout`). This lock covers only sandbox spawns and
/// is never held across `Cmd` audit recording.
#[cfg(target_os = "macos")]
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

use crate::backend::{Backend, BackendKind, LocalServerReach, ProbeLaunch, Unavailable};
use crate::mounts::MountLease;
use crate::policy::{Policy, Purpose, RunPaths};
use crate::probe::{self, Mode, ProbeArgs};

/// How long a spawn may take to report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the whole self-test command may run.
const SELF_TEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest report line read.
const REPORT_MAX: u64 = 256;
/// The folder under the state root that holds the canary and self-test folders.
const SANDBOX_DIR: &str = "sandbox";

/// Where the sandbox keeps its files and finds the probe.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// The probe binary: absolute, owned by this user or root, in folders nobody else can
    /// write (next to `tammad`). Its first two arguments select probe mode
    /// ([`probe::MARKER`], [`probe::VERSION`]).
    pub probe: PathBuf,
    /// Tamma's state root. The canary lives in `<state_root>/sandbox/`.
    pub state_root: PathBuf,
    /// The person's home folder.
    pub home: PathBuf,
}

/// A backend that passed the self-test on this machine. Holding one is the precondition for
/// treating a command as confined; [`SandboxedCommand::spawn`] then checks each spawn.
#[derive(Debug, Clone)]
pub struct Sandbox {
    backend: Arc<dyn Backend>,
    probe: PathBuf,
    state_root: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    canary: PathBuf,
    report_timeout: Duration,
}

impl Sandbox {
    /// Runs the self-test with this OS's backends, best first, and keeps the first that
    /// passes. When none passes, the error is the best backend's.
    pub fn start(config: &SandboxConfig) -> Result<Sandbox, Unavailable> {
        let mut first_err = None;
        for backend in crate::backend::platform_backends() {
            match Self::start_with(backend, config) {
                Ok(sandbox) => return Ok(sandbox),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        Err(first_err.unwrap_or(Unavailable::UnsupportedOs))
    }

    /// Runs the self-test with `backend`: prepares the canary, confines the probe under a
    /// fresh test policy and requires every check to pass and writing in the run and scratch
    /// folders to work.
    pub fn start_with(
        backend: Arc<dyn Backend>,
        config: &SandboxConfig,
    ) -> Result<Sandbox, Unavailable> {
        backend.check_available()?;
        let probe = trusted_probe(&config.probe)?;
        let state_root =
            std::fs::canonicalize(&config.state_root).map_err(|_| Unavailable::StateDir)?;
        owned_not_shared(&state_root)?;
        let dir = state_root.join(SANDBOX_DIR);
        private_dir(&dir)?;
        let canary = dir.join("canary");
        ensure_canary(&canary)?;
        let sandbox = Sandbox {
            backend,
            probe,
            state_root: state_root.clone(),
            home: config.home.clone(),
            dir: dir.clone(),
            canary,
            report_timeout: REPORT_TIMEOUT,
        };

        let test_dir = dir.join(format!("self-test-{}", nonce()?));
        let run = test_dir.join("run");
        let tmp = test_dir.join("tmp");
        let result = (|| {
            private_dir(&test_dir)?;
            private_dir(&run)?;
            private_dir(&tmp)?;
            let policy = Policy::builder(
                Purpose::AgentCommand,
                RunPaths {
                    run_root: run.clone(),
                    scratch: tmp.clone(),
                    home: config.home.clone(),
                    state_root: state_root.clone(),
                },
            )
            .for_self_test(sandbox.probe.clone())
            .build()
            .map_err(|_| Unavailable::PolicyInvalid)?;
            let dirs = vec![
                policy.run_root().to_path_buf(),
                policy.scratch().to_path_buf(),
            ];
            let checked = (|| {
                let mut cmd = sandbox.prepare(&policy, Mode::Noop(dirs))?;
                cmd.current_dir(policy.run_root());
                #[cfg(windows)]
                let diagnostic = if sandbox.kind() == BackendKind::Windows {
                    // Give the launcher a file handle even if the daemon has no stderr
                    // or its stderr is a console handle the AppContainer cannot inherit.
                    let path = test_dir.join("launcher.stderr");
                    let file = std::fs::File::options()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .map_err(|_| Unavailable::StateDir)?;
                    cmd.stderr(Stdio::from(file));
                    Some(path)
                } else {
                    None
                };
                let child = cmd.spawn();
                #[cfg(windows)]
                if child.is_err() {
                    if let Some(path) = diagnostic {
                        crate::windows::launcher::log_startup_failure(&path);
                    }
                }
                let out = wait_bounded(child?, SELF_TEST_TIMEOUT)?;
                if !out.status.success() || !out.stdout.is_empty() {
                    return Err(Unavailable::SelfTestFailed);
                }
                Ok(())
            })();
            // Every self-test has a new run folder: what the backend made for it goes too.
            sandbox.backend.release(&policy);
            checked
        })();
        let _ = std::fs::remove_dir_all(&test_dir);
        result.map(|()| sandbox)
    }

    pub fn kind(&self) -> BackendKind {
        self.backend.kind()
    }

    /// What local servers reach under this sandbox's backend.
    pub fn local_server(&self) -> LocalServerReach {
        self.backend.local_server()
    }

    /// Starts a turn's own network ([`LocalServerReach::Private`]): every command whose policy
    /// names it ([`crate::PolicyBuilder::run_network`]) joins it, so a server one command starts
    /// is reachable from the next. It lasts until the returned value is dropped.
    #[cfg(target_os = "linux")]
    pub fn start_run_network(&self) -> Result<crate::linux::RunNetwork, Unavailable> {
        if self.backend.local_server() != LocalServerReach::Private {
            return Err(Unavailable::PolicyNotExpressible);
        }
        crate::linux::RunNetwork::start(&self.probe)
    }

    /// Starts a private network namespace with a loopback TCP-to-Unix proxy bridge to `unix_sock`
    /// for a sandboxed dependency install (Linux bwrap full). Lasts until the returned
    /// [`crate::linux::RunNetwork`] is dropped.
    #[cfg(target_os = "linux")]
    pub fn start_proxy_network(
        &self,
        unix_sock: &Path,
    ) -> Result<(crate::linux::RunNetwork, u16), Unavailable> {
        if !self.backend.supports_proxy() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        crate::linux::RunNetwork::start_proxy_bridge(&self.probe, unix_sock)
    }

    /// Whether this sandbox supports confined dependency installs (`Purpose::DependencyInstall`
    /// routed exclusively through Tamma's local host-filtering proxy).
    pub fn supports_deps_install(&self) -> bool {
        self.backend.supports_proxy()
    }

    /// Whether confined dependency installs keep host localhost/loopback blocked on this backend
    /// (true on both macOS Seatbelt and Linux bwrap full when routed through the install proxy).
    pub fn deps_install_blocks_loopback(&self) -> bool {
        self.backend.supports_proxy()
    }

    /// Tamma's canonical state root configured for this sandbox.
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// The user's home folder configured for this sandbox.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// A command that runs `program args` confined by `policy`. `program` must be absolute.
    pub fn command<I, S>(
        &self,
        policy: &Policy,
        program: &Path,
        args: I,
    ) -> Result<SandboxedCommand, Unavailable>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        if !program.is_absolute() {
            return Err(Unavailable::ProgramRejected);
        }
        let mut cmd = vec![program.as_os_str().to_owned()];
        cmd.extend(args.into_iter().map(Into::into));
        self.prepare(policy, Mode::Run(cmd))
    }

    fn prepare(&self, policy: &Policy, mode: Mode) -> Result<SandboxedCommand, Unavailable> {
        if policy.state_root() != self.state_root {
            return Err(Unavailable::PolicyInvalid);
        }
        // Local servers need a backend that can give them (the backend checks the details).
        let reach = self.backend.local_server();
        if policy.network().local_server && reach == LocalServerReach::Unsupported {
            return Err(Unavailable::PolicyNotExpressible);
        }
        // Write roots and read-only run roots narrow what the command may write; a backend that
        // would drop them refuses.
        if policy.write_roots().is_some() && !self.backend.write_roots() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if policy.is_read_only_run_root() && !self.backend.read_only_run_root() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if policy.network().proxy.is_some() && !self.backend.supports_proxy() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if policy.network().outbound_internet
            && (policy.purpose() != Purpose::DependencyInstall || !self.backend.outbound_internet())
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        // Recorded canonical directories must still resolve to themselves (no component replaced
        // by a symlink or deleted since the policy was built), and an active write root must
        // never contain the sandbox probe binary. (When the run folder itself holds a dev probe
        // binary with no write roots, the backend keeps the binary read-only and pins its
        // parent folders instead of refusing.)
        if !crate::policy::resolves_to_self(policy.run_root())
            || !crate::policy::resolves_to_self(policy.scratch())
            || policy
                .write_roots()
                .is_some_and(|roots| !roots.iter().all(|r| crate::policy::resolves_to_self(r)))
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if !policy.is_read_only_run_root()
            && policy
                .write_roots()
                .is_some_and(|roots| roots.iter().any(|r| crate::policy::within(&self.probe, r)))
        {
            return Err(Unavailable::ProbeInWriteRoot);
        }
        let nonce = nonce()?;
        let write_canary = self.dir.join(format!("write-{nonce}"));
        // The checks prove nothing unless, from out here, the canary is readable and the
        // write canary's folder is ours and the file is not there yet.
        private_dir(&self.dir)?;
        ensure_canary(&self.canary)?;
        if std::fs::symlink_metadata(&write_canary).is_ok() {
            return Err(Unavailable::StateDir);
        }
        // The verifier's own listener: reachable from here, must be unreachable from inside.
        // Retry briefly if the ephemeral port happens to equal an allowed port (e.g. a Linux
        // private-netns proxy bridge port).
        let allowed = policy.network().allowed_ports();
        let (sentinel, sentinel_port) = {
            let mut found = None;
            for _ in 0..8 {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .map_err(|_| Unavailable::SpawnFailed)?;
                let port = listener
                    .local_addr()
                    .map_err(|_| Unavailable::SpawnFailed)?
                    .port();
                if !allowed.contains(&port) {
                    found = Some((listener, port));
                    break;
                }
            }
            found.ok_or(Unavailable::SpawnFailed)?
        };
        // The act names the program the sandbox runs, not the runner around it.
        let runs = match &mode {
            Mode::Run(cmd) => cmd.split_first().map(|(program, rest)| {
                let rest: Vec<String> = rest
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                (program.to_string_lossy().into_owned(), rest)
            }),
            Mode::Noop(_) => None,
        };
        let args = ProbeArgs {
            nonce: nonce.clone(),
            canary: self.canary.clone(),
            write_canary,
            sentinel_port,
            // Only where local servers really open this computer's loopback, or where
            // `outbound_internet` shares host netns (Linux bwrap); on macOS Seatbelt the
            // sentinel check still proves localhost is blocked even during dependency installs.
            loopback_open: (policy.network().local_server
                && reach == LocalServerReach::HostLoopback)
                || (policy.network().outbound_internet
                    && !self.backend.outbound_internet_blocks_loopback()),
            backend_args: Vec::new(),
            mode,
        };
        // On Linux bwrap, acquire SHARED mount-point locks BEFORE `self.backend.wrap` inspects
        // which `deny_write` paths exist on disk, preventing races with another command's `rmdir`
        // cleanup and keeping mount points protected until `bwrap` itself is waited for.
        #[cfg(target_os = "linux")]
        let mount_lease = if self.backend.kind() == BackendKind::LinuxBwrap {
            let folders = crate::mounts::mount_lock_folders(policy);
            MountLease::acquire(&self.state_root, &folders)?
        } else {
            MountLease::empty()
        };
        #[cfg(not(target_os = "linux"))]
        let mount_lease = MountLease::empty();

        let launch = ProbeLaunch::new(self.probe.clone(), probe::build_args(&args));
        let mut command = self.backend.wrap(policy, launch)?;
        command.act_as("shell.run.sandboxed");
        if let Some((program, rest)) = &runs {
            command.records_as(program, rest);
        }
        command.env_clear();
        // Never tammad's own stdin (its parent pipe) or stderr (its log): the caller opts in.
        command.stdin(Stdio::null()).stderr(Stdio::null());
        Ok(SandboxedCommand {
            command,
            env: Vec::new(),
            policy_env: policy.env().to_vec(),
            run_root: policy.run_root().to_path_buf(),
            scratch: policy.scratch().to_path_buf(),
            cwd: None,
            nonce,
            sentinel,
            kind: self.backend.kind(),
            report_timeout: self.report_timeout,
            inherit_process_group: false,
            on_spawn: None,
            mount_lease,
        })
    }
}

type OnSpawnHook = Box<dyn FnOnce(u32) -> Result<(), Unavailable>>;

/// A command ready to spawn confined. Starts from an empty environment: add what the command
/// needs with [`Self::env`]; the policy's variables (`TMPDIR`, proxy, caches) are set last.
/// stdin and stderr start as null; stdout is always piped (the probe's report comes first).
pub struct SandboxedCommand {
    command: Cmd,
    env: Vec<(OsString, OsString)>,
    policy_env: Vec<(String, String)>,
    run_root: PathBuf,
    scratch: PathBuf,
    cwd: Option<PathBuf>,
    nonce: String,
    sentinel: TcpListener,
    kind: BackendKind,
    report_timeout: Duration,
    inherit_process_group: bool,
    on_spawn: Option<OnSpawnHook>,
    mount_lease: MountLease,
}

impl std::fmt::Debug for SandboxedCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxedCommand")
            .field("command", &self.command)
            .field("run_root", &self.run_root)
            .field("scratch", &self.scratch)
            .field("cwd", &self.cwd)
            .field("kind", &self.kind)
            .field("report_timeout", &self.report_timeout)
            .field("inherit_process_group", &self.inherit_process_group)
            .field("has_on_spawn", &self.on_spawn.is_some())
            .finish_non_exhaustive()
    }
}

impl SandboxedCommand {
    /// When `true`, skips calling `setpgid(0, 0)` on the confined child so it inherits the
    /// caller's already-registered dedicated process group with zero spawn-to-registration gap.
    /// Defaults to `false` (each spawn gets its own process group).
    pub fn inherit_process_group(&mut self, inherit: bool) -> &mut Self {
        self.inherit_process_group = inherit;
        self
    }

    /// Registers a hook invoked immediately after the OS spawns the confined process (in its own
    /// process group `child_pid` on Unix unless [`Self::inherit_process_group`] is set) and
    /// **before** waiting for the probe's report. If the hook returns `Err(err)`, the spawned
    /// process is killed immediately and [`Self::spawn`] fails closed with `err`.
    pub fn on_spawn<F>(&mut self, hook: F) -> &mut Self
    where
        F: FnOnce(u32) -> Result<(), Unavailable> + 'static,
    {
        self.on_spawn = Some(Box::new(hook));
        self
    }
    /// Adds a variable. Dynamic-loader variables (`DYLD_*`, `LD_*`, …) make
    /// [`Self::spawn`] fail: they would load code into the probe before its checks.
    pub fn env(&mut self, key: impl AsRef<OsStr>, val: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .push((key.as_ref().to_owned(), val.as_ref().to_owned()));
        self
    }

    /// The working folder: the run or scratch folder, or a folder inside one.
    pub fn current_dir(&mut self, dir: &Path) -> &mut Self {
        self.cwd = Some(dir.to_path_buf());
        self
    }

    pub fn stdin(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stdin(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stderr(cfg);
        self
    }

    /// Spawns and waits for the probe's report. `Ok` only when the probe reported every check
    /// passed for this spawn; the command is running confined. On any error the spawn's whole
    /// process group is killed, and the command never ran unconfined (the probe starts it only
    /// after the checks).
    pub fn spawn(mut self) -> Result<VerifiedChild, Unavailable> {
        if self.env.iter().any(|(k, _)| is_loader_var(k)) {
            return Err(Unavailable::EnvRejected);
        }
        let cwd = match &self.cwd {
            Some(d) => std::fs::canonicalize(d).map_err(|_| Unavailable::ProgramRejected)?,
            None => self.run_root.clone(),
        };
        if !(cwd.starts_with(&self.run_root) || cwd.starts_with(&self.scratch)) {
            return Err(Unavailable::ProgramRejected);
        }
        let env = self
            .env
            .iter()
            .map(|(k, v)| (k.as_os_str(), v.as_os_str()))
            .chain(
                self.policy_env
                    .iter()
                    .map(|(k, v)| (OsStr::new(k), OsStr::new(v))),
            );
        #[cfg(windows)]
        if self.kind == BackendKind::Windows {
            crate::windows::launcher::configure(&mut self.command, &cwd, env)?;
        } else {
            configure_direct(&mut self.command, &cwd, env);
        }
        #[cfg(not(windows))]
        configure_direct(&mut self.command, &cwd, env);
        self.command.stdout(Stdio::piped());
        #[cfg(unix)]
        if !self.inherit_process_group {
            // Its own process group, so a failed spawn takes every descendant with it.
            self.command.process_group(0);
        }
        let inherit_pg = self.inherit_process_group;
        let mount_lease = self.mount_lease;
        let mut child = self
            .command
            .spawn_std(|cmd| {
                #[cfg(target_os = "macos")]
                let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                cmd.spawn()
            })
            .map_err(|_| Unavailable::SpawnFailed)?;
        if let Some(hook) = self.on_spawn.take() {
            if let Err(err) = hook(child.id()) {
                kill_spawned(&mut child, inherit_pg);
                return Err(err);
            }
        }
        let Some(stdout) = child.stdout.take() else {
            kill_spawned(&mut child, inherit_pg);
            return Err(Unavailable::SpawnFailed);
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            let res = (&mut reader).take(REPORT_MAX).read_until(b'\n', &mut line);
            let _ = tx.send((res.map(|_| line), reader));
        });
        let verdict = match rx.recv_timeout(self.report_timeout) {
            Ok((Ok(line), reader)) => match String::from_utf8(line) {
                Ok(line) if line.is_empty() => Err(Unavailable::NoReport),
                Ok(line) => probe::parse_report(&line, &self.nonce).map(|()| reader),
                Err(_) => Err(Unavailable::BadReport),
            },
            Ok((Err(_), _)) => Err(Unavailable::NoReport),
            Err(_) => Err(Unavailable::Timeout),
        };
        drop(self.sentinel);
        match verdict {
            Ok(stdout) => Ok(VerifiedChild {
                inner: Some(VerifiedChildInner {
                    child,
                    stdout,
                    receipt: Confined {
                        spawn_id: self.nonce,
                        backend: self.kind,
                    },
                    inherited_group: inherit_pg,
                    mount_lease,
                }),
            }),
            Err(e) => {
                kill_spawned(&mut child, inherit_pg);
                drop(mount_lease);
                Err(e)
            }
        }
    }
}

fn configure_direct<'a>(
    command: &mut Cmd,
    cwd: &Path,
    env: impl Iterator<Item = (&'a OsStr, &'a OsStr)>,
) {
    command
        .current_dir(cwd)
        .env("PATH", crate::defaults::SYSTEM_PATH)
        .envs(env);
}

/// Variables that make the dynamic loader or libc load or read attacker-chosen files.
fn is_loader_var(key: &OsStr) -> bool {
    let Some(k) = key.to_str() else {
        return true;
    };
    let k = k.to_ascii_uppercase();
    ["DYLD_", "LD_", "_RLD", "MALLOC"]
        .iter()
        .any(|p| k.starts_with(p))
        || [
            "GCONV_PATH",
            "GLIBC_TUNABLES",
            "HOSTALIASES",
            "LOCALDOMAIN",
            "RES_OPTIONS",
            "NLSPATH",
            "LOCPATH",
            // The rest of the list glibc drops for set-uid programs.
            "GETCONF_DIR",
            "NIS_PATH",
            "RESOLV_HOST_CONF",
            "TZDIR",
        ]
        .contains(&k.as_str())
}

/// Kills the spawned child (and its whole process group when it owns one), then reaps it.
fn kill_spawned(child: &mut Child, inherited_group: bool) {
    if !inherited_group {
        kill_group(child.id());
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

/// Waits for `child`'s output for at most `limit`; kills its group after that.
fn wait_bounded(child: VerifiedChild, limit: Duration) -> Result<Output, Unavailable> {
    let pid = child.inner_ref().child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(limit) {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(_)) => Err(Unavailable::SpawnFailed),
        Err(_) => {
            kill_group(pid);
            Err(Unavailable::Timeout)
        }
    }
}

/// Proof that this spawn's probe passed every check inside the sandbox. Only
/// [`SandboxedCommand::spawn`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confined {
    spawn_id: String,
    backend: BackendKind,
}

impl Confined {
    /// Random id of this spawn (the probe's nonce). Safe for events.
    pub fn spawn_id(&self) -> &str {
        &self.spawn_id
    }

    pub fn backend(&self) -> BackendKind {
        self.backend
    }
}

#[derive(Debug)]
struct VerifiedChildInner {
    child: Child,
    stdout: BufReader<ChildStdout>,
    receipt: Confined,
    inherited_group: bool,
    mount_lease: MountLease,
}

/// A running command whose confinement was checked. Its stdout continues after the report.
///
/// Holds the Linux bwrap [`MountLease`] until after `child` (`bwrap` itself) has been waited for.
/// If dropped while `child` is still running, kills and reaps `child` before releasing the lease.
#[derive(Debug)]
pub struct VerifiedChild {
    inner: Option<VerifiedChildInner>,
}

impl VerifiedChild {
    fn inner_ref(&self) -> &VerifiedChildInner {
        self.inner
            .as_ref()
            .expect("VerifiedChild is always populated before Drop or into_parts")
    }

    fn inner_mut(&mut self) -> &mut VerifiedChildInner {
        self.inner
            .as_mut()
            .expect("VerifiedChild is always populated before Drop or into_parts")
    }

    pub fn receipt(&self) -> &Confined {
        &self.inner_ref().receipt
    }

    /// The command's stdout, after the report line.
    pub fn stdout(&mut self) -> &mut BufReader<ChildStdout> {
        &mut self.inner_mut().stdout
    }

    /// The process (stdin, stderr, wait). Its stdout is [`Self::stdout`]; to stop it use
    /// [`Self::kill`], which also stops its descendants.
    pub fn child(&mut self) -> &mut Child {
        &mut self.inner_mut().child
    }

    /// Kills the command and everything it started (its process group, on Unix, unless it
    /// inherited the caller's process group).
    pub fn kill(&mut self) {
        let inner = self.inner_mut();
        kill_spawned(&mut inner.child, inner.inherited_group);
    }

    /// The process, its stdout after the report, the receipt, and the [`MountLease`], for a
    /// caller that reads and waits itself. Keep the [`MountLease`] alive until after `child` has
    /// been waited for so Linux mount-point cleanup never runs while `bwrap` is still live.
    /// Stopping it is the caller's: on Unix it leads its own process group (unless it inherited
    /// the caller's), so stop that whole group, never the process alone.
    pub fn into_parts(mut self) -> (Child, BufReader<ChildStdout>, Confined, MountLease) {
        let inner = self
            .inner
            .take()
            .expect("VerifiedChild is always populated before into_parts");
        (inner.child, inner.stdout, inner.receipt, inner.mount_lease)
    }

    /// Reads stdout (and stderr, if piped) to the end and waits, releasing [`MountLease`] only
    /// after `child` (`bwrap`) has exited.
    pub fn wait_with_output(mut self) -> std::io::Result<Output> {
        let mut inner = self
            .inner
            .take()
            .expect("VerifiedChild is always populated before wait_with_output");
        let stderr = inner.child.stderr.take().map(|mut e| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = e.read_to_end(&mut buf);
                buf
            })
        });
        let mut stdout = Vec::new();
        let read_res = inner.stdout.read_to_end(&mut stdout);
        let status = match read_res {
            Ok(_) => inner.child.wait(),
            Err(e) => {
                kill_spawned(&mut inner.child, inner.inherited_group);
                drop(inner.mount_lease);
                return Err(e);
            }
        };
        let stderr = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
        // `inner.child` has been waited for; now release `SHARED` lock and clean up if last.
        drop(inner.mount_lease);
        Ok(Output {
            status: status?,
            stdout,
            stderr,
        })
    }
}

impl Drop for VerifiedChild {
    fn drop(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            if matches!(inner.child.try_wait(), Ok(None)) {
                kill_spawned(&mut inner.child, inner.inherited_group);
            }
            drop(inner.child);
            drop(inner.stdout);
            drop(inner.mount_lease);
        }
    }
}

pub(crate) fn nonce() -> Result<String, Unavailable> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).map_err(|_| Unavailable::SpawnFailed)?;
    Ok(hex::encode(b))
}

/// The probe must be an absolute regular file, owned by this user or root and writable by
/// nobody else, under folders that are all owned by this user or root and that nobody else
/// can use to swap it (see [`folder_trusted`]): a probe anyone could replace would make the
/// checks meaningless.
fn trusted_probe(path: &Path) -> Result<PathBuf, Unavailable> {
    if !path.is_absolute() {
        return Err(Unavailable::ProbeUntrusted);
    }
    let real = std::fs::canonicalize(path).map_err(|_| Unavailable::ProbeUntrusted)?;
    let meta = std::fs::metadata(&real).map_err(|_| Unavailable::ProbeUntrusted)?;
    if !meta.is_file() {
        return Err(Unavailable::ProbeUntrusted);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let me = nix::unistd::geteuid().as_raw();
        if !(meta.uid() == me || meta.uid() == 0) || meta.permissions().mode() & 0o022 != 0 {
            return Err(Unavailable::ProbeUntrusted);
        }
        let parent = real.parent().ok_or(Unavailable::ProbeUntrusted)?;
        for (i, dir) in parent.ancestors().enumerate() {
            let m = std::fs::metadata(dir).map_err(|_| Unavailable::ProbeUntrusted)?;
            let folder = Folder {
                uid: m.uid(),
                gid: m.gid(),
                mode: m.permissions().mode(),
            };
            if !folder_trusted(folder, i == 0, me) {
                return Err(Unavailable::ProbeUntrusted);
            }
        }
    }
    Ok(real)
}

/// Owner, group and mode of one folder above the probe.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
struct Folder {
    uid: u32,
    gid: u32,
    mode: u32,
}

/// Whether a folder above the probe is safe. Every folder must be owned by this user or root.
/// The probe's own folder must not be writable by group or others. A folder higher up may be
/// shared only with the sticky bit, or (macOS) when root owns it with group `wheel` or `admin`,
/// as `/Applications` (`root:admin`, `0775`) is on every Mac.
#[cfg(unix)]
fn folder_trusted(f: Folder, own_folder: bool, me: u32) -> bool {
    if !(f.uid == me || f.uid == 0) {
        return false;
    }
    let group_w = f.mode & 0o020 != 0;
    let other_w = f.mode & 0o002 != 0;
    let sticky = f.mode & 0o1000 != 0;
    if own_folder {
        return !group_w && !other_w;
    }
    if other_w && !sticky {
        return false;
    }
    if group_w && !sticky {
        let admin_owned = cfg!(target_os = "macos") && f.uid == 0 && (f.gid == 0 || f.gid == 80);
        return admin_owned;
    }
    true
}

/// The state root must be ours and not writable by group or others.
fn owned_not_shared(dir: &Path) -> Result<(), Unavailable> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = std::fs::symlink_metadata(dir).map_err(|_| Unavailable::StateDir)?;
        if !m.is_dir()
            || m.uid() != nix::unistd::geteuid().as_raw()
            || m.permissions().mode() & 0o022 != 0
        {
            return Err(Unavailable::StateDir);
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Creates `dir` owner-only, or checks an existing one is a real folder this user owns (and
/// makes it owner-only again).
fn private_dir(dir: &Path) -> Result<(), Unavailable> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if m.uid() != nix::unistd::geteuid().as_raw() {
                    return Err(Unavailable::StateDir);
                }
                if m.permissions().mode() & 0o777 != 0o700 {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                        .map_err(|_| Unavailable::StateDir)?;
                }
            }
        }
        Ok(_) => return Err(Unavailable::StateDir),
        Err(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(dir)
                    .map_err(|_| Unavailable::StateDir)?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir(dir).map_err(|_| Unavailable::StateDir)?;
        }
    }
    Ok(())
}

/// The canary: a regular, non-empty file this user owns, with one link, owner-only, and
/// readable from out here. Created once with random content.
fn ensure_canary(path: &Path) -> Result<(), Unavailable> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() > 0 => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if m.uid() != nix::unistd::geteuid().as_raw() || m.nlink() != 1 {
                    return Err(Unavailable::StateDir);
                }
                if m.permissions().mode() & 0o777 != 0o600 {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                        .map_err(|_| Unavailable::StateDir)?;
                }
            }
        }
        Ok(_) => return Err(Unavailable::StateDir),
        Err(_) => {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(path).map_err(|_| Unavailable::StateDir)?;
            std::io::Write::write_all(&mut f, nonce()?.as_bytes())
                .map_err(|_| Unavailable::StateDir)?;
        }
    }
    // A read check that passes because the canary is unreadable to everyone proves nothing.
    let mut buf = [0u8; 1];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut buf))
        .map_err(|_| Unavailable::StateDir)?;
    if n == 0 {
        return Err(Unavailable::StateDir);
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tamma_core::process::Cmd as Command;

    /// Runs `/bin/sh -c <script>` in place of the probe.
    #[derive(Debug)]
    struct Script(String);

    impl Backend for Script {
        fn kind(&self) -> BackendKind {
            BackendKind::Seatbelt
        }
        fn check_available(&self) -> Result<(), Unavailable> {
            Ok(())
        }
        fn wrap(&self, _: &Policy, _: ProbeLaunch) -> Result<Command, Unavailable> {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(&self.0);
            Ok(c)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        policy: Policy,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let state = root.join("state");
        let run = state.join("run");
        let tmp = state.join("tmp");
        for d in [&run, &tmp] {
            std::fs::create_dir_all(d).unwrap();
        }
        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run,
                scratch: tmp,
                home: root.clone(),
                state_root: state,
            },
        )
        .without_home_toolchains()
        .build()
        .unwrap();
        Fixture {
            _dir: dir,
            root,
            policy,
        }
    }

    fn sandbox(f: &Fixture, script: String, timeout: Duration) -> Sandbox {
        let state = f.policy.state_root().to_path_buf();
        let dir = state.join(SANDBOX_DIR);
        private_dir(&dir).unwrap();
        let canary = dir.join("canary");
        ensure_canary(&canary).unwrap();
        Sandbox {
            backend: Arc::new(Script(script)),
            probe: PathBuf::from("/bin/sh"),
            state_root: state,
            home: f.policy.home().to_path_buf(),
            dir,
            canary,
            report_timeout: timeout,
        }
    }

    /// Whether the process whose pid is in `file` is gone, within two seconds.
    fn gone(file: &Path) -> bool {
        let pid: i32 = std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..40 {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn self_test_without_a_report_cleans_its_run_directories() {
        let f = fixture();
        let config = SandboxConfig {
            probe: PathBuf::from("/bin/sh"),
            state_root: f.policy.state_root().into(),
            home: f.root.clone(),
        };
        let result = Sandbox::start_with(Arc::new(Script("exit 0".into())), &config);
        assert_eq!(result.err(), Some(Unavailable::NoReport));
        let dir = config.state_root.join(SANDBOX_DIR);
        assert!(dir.join("canary").is_file());
        assert!(std::fs::read_dir(dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("self-test-")));
    }

    #[test]
    fn preparing_a_command_requires_the_policy_state_root_and_readable_canary() {
        let f = fixture();
        let other = fixture();
        let sb = sandbox(&f, "exit 0".into(), Duration::from_secs(5));
        let prepare = |policy: &Policy| sb.command(policy, Path::new("/bin/sh"), [""; 0]);
        assert_eq!(
            prepare(&other.policy).unwrap_err(),
            Unavailable::PolicyInvalid
        );
        std::fs::write(&sb.canary, b"").unwrap();
        assert_eq!(prepare(&f.policy).unwrap_err(), Unavailable::StateDir);
        std::fs::remove_file(&sb.canary).unwrap();
        std::fs::create_dir(&sb.canary).unwrap();
        assert_eq!(prepare(&f.policy).unwrap_err(), Unavailable::StateDir);
        assert!(sb.canary.is_dir());
    }

    #[test]
    fn a_backend_without_a_local_server_refuses_one() {
        let f = fixture();
        let sb = sandbox(&f, "exit 0".into(), Duration::from_secs(5));
        assert_eq!(sb.local_server(), LocalServerReach::Unsupported);
        let state = f.policy.state_root().to_path_buf();
        let p = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: f.policy.run_root().to_path_buf(),
                scratch: f.policy.scratch().to_path_buf(),
                home: f.root.clone(),
                state_root: state,
            },
        )
        .without_home_toolchains()
        .local_servers()
        .build()
        .unwrap();
        assert_eq!(
            sb.command(&p, Path::new("/bin/true"), [""; 0]).unwrap_err(),
            Unavailable::PolicyNotExpressible
        );
        // The same folders without the allowance prepare as before.
        assert!(sb
            .command(&f.policy, Path::new("/bin/true"), [""; 0])
            .is_ok());
    }

    #[test]
    fn a_bad_report_kills_the_whole_group() {
        let f = fixture();
        let pidfile = f.root.join("pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; echo 'TAMMA-SANDBOX v1 ok forged'; exec sleep 30",
            pidfile.display()
        );
        let sb = sandbox(&f, script, Duration::from_secs(10));
        let cmd = sb
            .command(&f.policy, Path::new("/bin/true"), [""; 0])
            .unwrap();
        assert_eq!(cmd.spawn().err(), Some(Unavailable::BadReport));
        assert!(gone(&pidfile), "a descendant outlived the failed spawn");
    }

    #[test]
    fn a_missing_report_times_out_and_kills_the_whole_group() {
        let f = fixture();
        let pidfile = f.root.join("pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; exec sleep 30",
            pidfile.display()
        );
        let sb = sandbox(&f, script, Duration::from_millis(500));
        let cmd = sb
            .command(&f.policy, Path::new("/bin/true"), [""; 0])
            .unwrap();
        assert_eq!(cmd.spawn().err(), Some(Unavailable::Timeout));
        assert!(gone(&pidfile), "a descendant outlived the timeout");
    }

    /// Reports `ok <nonce>` on stdout and then sleeps until killed, keeping any inherited pipe
    /// write FDs open past another thread's `report_timeout`.
    #[derive(Debug)]
    struct ReportAndSleep;

    impl Backend for ReportAndSleep {
        fn kind(&self) -> BackendKind {
            BackendKind::Seatbelt
        }
        fn check_available(&self) -> Result<(), Unavailable> {
            Ok(())
        }
        fn wrap(&self, _: &Policy, launch: ProbeLaunch) -> Result<Command, Unavailable> {
            let nonce = launch
                .args()
                .windows(2)
                .find(|w| w[0] == "--nonce")
                .expect("--nonce in probe args")[1]
                .to_string_lossy()
                .into_owned();
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(format!(
                "printf 'TAMMA-SANDBOX v1 ok {nonce}\\n'; exec sleep 30"
            ));
            Ok(c)
        }
    }

    struct KillOnDrop(VerifiedChild);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            self.0.kill();
        }
    }

    /// Barrier that wakes every waiting thread with `false` if any participant aborts or panics,
    /// preventing test hangs when a worker fails during setup or command preparation.
    struct AbortBarrier {
        total: usize,
        state: std::sync::Mutex<(usize, usize, bool)>,
        cv: std::sync::Condvar,
    }

    impl AbortBarrier {
        fn new(total: usize) -> Self {
            Self {
                total,
                state: std::sync::Mutex::new((0, 0, false)),
                cv: std::sync::Condvar::new(),
            }
        }

        fn abort(&self) {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.2 = true;
            self.cv.notify_all();
        }

        fn wait(&self) -> bool {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.2 {
                return false;
            }
            let generation = s.1;
            s.0 += 1;
            if s.0 == self.total {
                s.0 = 0;
                s.1 += 1;
                self.cv.notify_all();
                return true;
            }
            while s.1 == generation && !s.2 {
                s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            !s.2
        }
    }

    struct AbortOnDrop(Arc<AbortBarrier>, Arc<AbortBarrier>);

    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
            self.1.abort();
        }
    }

    /// Regression test for macOS `pipe()` + `ioctl(FIOCLEX)` FD-inheritance race: synchronized
    /// concurrent sandbox spawns with long-lived `sleep` children held alive past the foreground
    /// deadline must always see `NoReport` (EOF), never `Timeout`.
    #[test]
    fn concurrent_spawns_do_not_turn_no_report_into_timeout() {
        const BG_WORKERS: usize = 4;
        const ITERS: usize = 250;
        let start = Arc::new(AbortBarrier::new(BG_WORKERS + 1));
        let end = Arc::new(AbortBarrier::new(BG_WORKERS + 1));

        let mut handles = Vec::with_capacity(BG_WORKERS);
        for worker in 0..BG_WORKERS {
            let start = Arc::clone(&start);
            let end = Arc::clone(&end);
            handles.push(std::thread::spawn(move || -> Result<(), String> {
                let _abort = AbortOnDrop(Arc::clone(&start), Arc::clone(&end));
                let f = fixture();
                let state = f.policy.state_root().to_path_buf();
                let dir = state.join(SANDBOX_DIR);
                private_dir(&dir).map_err(|e| format!("worker {worker} private_dir: {e:?}"))?;
                let canary = dir.join("canary");
                ensure_canary(&canary)
                    .map_err(|e| format!("worker {worker} ensure_canary: {e:?}"))?;
                let sb = Sandbox {
                    backend: Arc::new(ReportAndSleep),
                    probe: PathBuf::from("/bin/sh"),
                    state_root: state,
                    home: f.policy.home().to_path_buf(),
                    dir,
                    canary,
                    report_timeout: Duration::from_secs(5),
                };
                for i in 0..ITERS {
                    let cmd = sb
                        .command(&f.policy, Path::new("/bin/true"), [""; 0])
                        .map_err(|e| format!("worker {worker} iter {i} prepare: {e:?}"))?;
                    if !start.wait() {
                        break;
                    }
                    let spawn_res = cmd.spawn().map(KillOnDrop);
                    // Hold any sleeping child alive until after the foreground spawn finishes (or
                    // hits its timeout) so any leaked stdout write FD deterministically stalls EOF.
                    let synced = end.wait();
                    match spawn_res {
                        Ok(_child) => {}
                        Err(e) => {
                            return Err(format!("worker {worker} iter {i} spawn: {e:?}"));
                        }
                    }
                    if !synced {
                        break;
                    }
                }
                Ok(())
            }));
        }

        let fg_result: Result<(), String> = (|| {
            let _abort = AbortOnDrop(Arc::clone(&start), Arc::clone(&end));
            let f = fixture();
            let sb = sandbox(&f, "exit 0".into(), Duration::from_millis(300));
            for i in 0..ITERS {
                let cmd = sb
                    .command(&f.policy, Path::new("/bin/true"), [""; 0])
                    .map_err(|e| format!("foreground iter {i} prepare: {e:?}"))?;
                if !start.wait() {
                    break;
                }
                let err = cmd.spawn().err();
                let synced = end.wait();
                if err != Some(Unavailable::NoReport) {
                    return Err(format!(
                        "foreground iter {i} expected Some(NoReport), got {err:?}"
                    ));
                }
                if !synced {
                    break;
                }
            }
            Ok(())
        })();

        let mut bg_errors = Vec::new();
        for (worker, h) in handles.into_iter().enumerate() {
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => bg_errors.push(e),
                Err(_) => bg_errors.push(format!("worker {worker} panicked")),
            }
        }
        assert!(
            bg_errors.is_empty(),
            "background worker failures: {bg_errors:?}"
        );
        assert_eq!(
            fg_result,
            Ok(()),
            "concurrent spawn leaked stdout write FD and stalled instead of seeing EOF"
        );
    }

    #[test]
    fn loader_variables_are_refused_before_anything_starts() {
        let f = fixture();
        let marker = f.root.join("started");
        let sb = sandbox(
            &f,
            format!("touch '{}'", marker.display()),
            Duration::from_secs(5),
        );
        for key in [
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "LD_PRELOAD",
            "ld_preload",
            "GCONV_PATH",
            "MallocStackLogging",
        ] {
            let mut cmd = sb
                .command(&f.policy, Path::new("/bin/true"), [""; 0])
                .unwrap();
            cmd.env(key, "/x");
            assert_eq!(cmd.spawn().err(), Some(Unavailable::EnvRejected), "{key}");
        }
        assert!(!marker.exists());
    }

    #[test]
    fn a_shared_canary_or_one_with_extra_links_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let sb = sandbox(&f, "true".into(), Duration::from_secs(5));
        // Loosened permissions are tightened again.
        std::fs::set_permissions(&sb.canary, std::fs::Permissions::from_mode(0o644)).unwrap();
        ensure_canary(&sb.canary).unwrap();
        let mode = std::fs::metadata(&sb.canary).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // A second link (it could sit inside a run folder) is refused.
        std::fs::hard_link(&sb.canary, f.root.join("link")).unwrap();
        assert_eq!(ensure_canary(&sb.canary), Err(Unavailable::StateDir));
        assert!(sb
            .command(&f.policy, Path::new("/bin/true"), [""; 0])
            .is_err());
    }

    #[test]
    fn folder_rules_for_the_probe() {
        let me = 501;
        let f = |uid, gid, mode| Folder { uid, gid, mode };
        // The probe's own folder: ours or root's, writable by nobody else.
        assert!(folder_trusted(f(me, 20, 0o755), true, me));
        assert!(folder_trusted(f(0, 0, 0o755), true, me));
        assert!(!folder_trusted(f(me, 20, 0o775), true, me));
        assert!(!folder_trusted(f(0, 80, 0o775), true, me));
        assert!(!folder_trusted(f(1234, 20, 0o755), true, me));
        // Higher up: owned by us or root, at every level.
        assert!(!folder_trusted(f(1234, 20, 0o755), false, me));
        assert!(folder_trusted(f(0, 0, 0o1777), false, me));
        assert!(!folder_trusted(f(0, 0, 0o777), false, me));
        assert!(!folder_trusted(f(me, 20, 0o775), false, me));
        // `/Applications` on every Mac: root:admin 0775.
        assert_eq!(
            folder_trusted(f(0, 80, 0o775), false, me),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            folder_trusted(f(0, 0, 0o775), false, me),
            cfg!(target_os = "macos")
        );
        assert!(!folder_trusted(f(0, 20, 0o775), false, me));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_probe_under_applications_would_be_trusted() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let me = nix::unistd::geteuid().as_raw();
        for dir in Path::new("/Applications").ancestors() {
            let m = std::fs::metadata(dir).unwrap();
            let folder = Folder {
                uid: m.uid(),
                gid: m.gid(),
                mode: m.permissions().mode(),
            };
            assert!(folder_trusted(folder, false, me), "{}", dir.display());
        }
    }

    #[test]
    fn owner_only_bits_are_restored_exactly() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let sb = sandbox(&f, "true".into(), Duration::from_secs(5));
        std::fs::set_permissions(&sb.dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        std::fs::set_permissions(&sb.canary, std::fs::Permissions::from_mode(0o400)).unwrap();
        private_dir(&sb.dir).unwrap();
        ensure_canary(&sb.canary).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&sb.dir), 0o700);
        assert_eq!(mode(&sb.canary), 0o600);
    }

    #[test]
    fn a_probe_in_a_shared_folder_is_untrusted() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        let shared = f.root.join("shared");
        std::fs::create_dir(&shared).unwrap();
        let probe = shared.join("probe");
        std::fs::copy("/bin/sh", &probe).unwrap();
        assert!(trusted_probe(&probe).is_ok());
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(trusted_probe(&probe), Err(Unavailable::ProbeUntrusted));
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(trusted_probe(&probe), Err(Unavailable::ProbeUntrusted));
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(trusted_probe(&probe), Err(Unavailable::ProbeUntrusted));
    }
}
