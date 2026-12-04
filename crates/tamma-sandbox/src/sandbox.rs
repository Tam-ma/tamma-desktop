//! The ready sandbox, the self-test that makes one, and the verified spawn.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Output, Stdio};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::backend::{Backend, BackendKind, ProbeLaunch, Unavailable};
use crate::policy::{Policy, Purpose, RunPaths};
use crate::probe::{self, Mode, ProbeArgs};

/// How long a spawn may take to report.
const REPORT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest report line read.
const REPORT_MAX: u64 = 256;
/// The folder under the state root that holds the canary and self-test folders.
const SANDBOX_DIR: &str = "sandbox";

/// Where the sandbox keeps its files and finds the probe.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// The probe binary: absolute, in a folder only its owner can write (next to `tammad`).
    /// Its first two arguments select probe mode ([`probe::MARKER`], [`probe::VERSION`]).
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
    dir: PathBuf,
    canary: PathBuf,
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
        let dir = state_root.join(SANDBOX_DIR);
        private_dir(&dir)?;
        let canary = dir.join("canary");
        ensure_canary(&canary)?;
        let sandbox = Sandbox {
            backend,
            probe,
            state_root: state_root.clone(),
            dir: dir.clone(),
            canary,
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
            .build()
            .map_err(|_| Unavailable::PolicyInvalid)?;
            let dirs = vec![
                policy.run_root().to_path_buf(),
                policy.scratch().to_path_buf(),
            ];
            let mut cmd = sandbox.prepare(&policy, Mode::Noop(dirs))?;
            cmd.current_dir(policy.run_root());
            let child = cmd.spawn()?;
            let out = child
                .wait_with_output()
                .map_err(|_| Unavailable::SpawnFailed)?;
            if !out.status.success() || !out.stdout.is_empty() {
                return Err(Unavailable::SelfTestFailed);
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&test_dir);
        result.map(|()| sandbox)
    }

    pub fn kind(&self) -> BackendKind {
        self.backend.kind()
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
        ensure_canary(&self.canary)?;
        let nonce = nonce()?;
        // The verifier's own listener: reachable from here, must be unreachable from inside.
        let sentinel =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| Unavailable::SpawnFailed)?;
        let sentinel_port = sentinel
            .local_addr()
            .map_err(|_| Unavailable::SpawnFailed)?
            .port();
        if policy.network().allowed_ports().contains(&sentinel_port) {
            return Err(Unavailable::SpawnFailed);
        }
        let args = ProbeArgs {
            nonce: nonce.clone(),
            canary: self.canary.clone(),
            write_canary: self.dir.join(format!("write-{nonce}")),
            sentinel_port,
            backend_args: Vec::new(),
            mode,
        };
        let launch = ProbeLaunch::new(self.probe.clone(), probe::build_args(&args));
        let mut command = self.backend.wrap(policy, launch)?;
        command.env_clear();
        // Never tammad's own stdin (its parent pipe) or stderr (its log): the caller opts in.
        command.stdin(Stdio::null()).stderr(Stdio::null());
        Ok(SandboxedCommand {
            command,
            policy_env: policy.env().to_vec(),
            run_root: policy.run_root().to_path_buf(),
            scratch: policy.scratch().to_path_buf(),
            cwd: None,
            nonce,
            sentinel,
            kind: self.backend.kind(),
        })
    }
}

/// A command ready to spawn confined. Starts from an empty environment: add what the command
/// needs with [`Self::env`]; the policy's variables (`TMPDIR`, proxy, caches) are set last.
/// stdin and stderr start as null; stdout is always piped (the probe's report comes first).
#[derive(Debug)]
pub struct SandboxedCommand {
    command: std::process::Command,
    policy_env: Vec<(String, String)>,
    run_root: PathBuf,
    scratch: PathBuf,
    cwd: Option<PathBuf>,
    nonce: String,
    sentinel: TcpListener,
    kind: BackendKind,
}

impl SandboxedCommand {
    pub fn env(
        &mut self,
        key: impl AsRef<std::ffi::OsStr>,
        val: impl AsRef<std::ffi::OsStr>,
    ) -> &mut Self {
        self.command.env(key, val);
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
    /// passed for this spawn; the command is running confined. On any error the child is
    /// killed and the command never ran unconfined (the probe starts it only after the checks).
    pub fn spawn(mut self) -> Result<VerifiedChild, Unavailable> {
        let cwd = match &self.cwd {
            Some(d) => std::fs::canonicalize(d).map_err(|_| Unavailable::ProgramRejected)?,
            None => self.run_root.clone(),
        };
        if !(cwd.starts_with(&self.run_root) || cwd.starts_with(&self.scratch)) {
            return Err(Unavailable::ProgramRejected);
        }
        self.command.current_dir(&cwd);
        if !self.policy_env.iter().any(|(k, _)| k == "PATH")
            && self.command.get_envs().all(|(k, _)| k != "PATH")
        {
            self.command.env("PATH", crate::defaults::SYSTEM_PATH);
        }
        for (k, v) in &self.policy_env {
            self.command.env(k, v);
        }
        // Only the verifier puts variables under the deferred prefix.
        let smuggled: Vec<OsString> = self
            .command
            .get_envs()
            .map(|(k, _)| k.to_owned())
            .filter(|k| {
                k.as_encoded_bytes()
                    .starts_with(probe::DEFERRED_ENV_PREFIX.as_bytes())
            })
            .collect();
        for k in smuggled {
            self.command.env_remove(k);
        }
        // Loader variables would load code into the sandbox tool or the probe before
        // anything is confined. They travel under a prefix; the probe restores them right
        // before it becomes the command.
        let loader: Vec<(OsString, OsString)> = self
            .command
            .get_envs()
            .filter(|(k, _)| probe::is_loader_env(k))
            .filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned())))
            .collect();
        for (k, v) in loader {
            self.command.env_remove(&k);
            let mut deferred = OsString::from(probe::DEFERRED_ENV_PREFIX);
            deferred.push(&k);
            self.command.env(deferred, v);
        }
        self.command.stdout(Stdio::piped());
        let mut child = self.command.spawn().map_err(|_| Unavailable::SpawnFailed)?;
        let Some(stdout) = child.stdout.take() else {
            kill(&mut child);
            return Err(Unavailable::SpawnFailed);
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            let res = (&mut reader).take(REPORT_MAX).read_until(b'\n', &mut line);
            let _ = tx.send((res.map(|_| line), reader));
        });
        let verdict = match rx.recv_timeout(REPORT_TIMEOUT) {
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
                child,
                stdout,
                receipt: Confined {
                    spawn_id: self.nonce,
                    backend: self.kind,
                },
            }),
            Err(e) => {
                kill(&mut child);
                Err(e)
            }
        }
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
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

/// A running command whose confinement was checked. Its stdout continues after the report.
#[derive(Debug)]
pub struct VerifiedChild {
    child: Child,
    stdout: BufReader<ChildStdout>,
    receipt: Confined,
}

impl VerifiedChild {
    pub fn receipt(&self) -> &Confined {
        &self.receipt
    }

    /// The command's stdout, after the report line.
    pub fn stdout(&mut self) -> &mut BufReader<ChildStdout> {
        &mut self.stdout
    }

    /// The process (stdin, stderr, wait, kill). Its stdout is [`Self::stdout`].
    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Reads stdout (and stderr, if piped) to the end and waits.
    pub fn wait_with_output(mut self) -> std::io::Result<Output> {
        let stderr = self.child.stderr.take().map(|mut e| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = e.read_to_end(&mut buf);
                buf
            })
        });
        let mut stdout = Vec::new();
        self.stdout.read_to_end(&mut stdout)?;
        let status = self.child.wait()?;
        let stderr = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

pub(crate) fn nonce() -> Result<String, Unavailable> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).map_err(|_| Unavailable::SpawnFailed)?;
    Ok(hex::encode(b))
}

/// The probe must be an absolute regular file whose folder only its owner can write: a probe
/// anyone could replace would make the checks meaningless.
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
        use std::os::unix::fs::PermissionsExt;
        let parent = real.parent().ok_or(Unavailable::ProbeUntrusted)?;
        let pmeta = std::fs::metadata(parent).map_err(|_| Unavailable::ProbeUntrusted)?;
        if meta.permissions().mode() & 0o022 != 0 || pmeta.permissions().mode() & 0o002 != 0 {
            return Err(Unavailable::ProbeUntrusted);
        }
    }
    Ok(real)
}

/// Creates `dir` (owner-only on Unix) or checks an existing one is a real folder.
fn private_dir(dir: &Path) -> Result<(), Unavailable> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {}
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

/// The canary: a regular, non-empty file (never a link). Created once with random content.
fn ensure_canary(path: &Path) -> Result<(), Unavailable> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() > 0 => Ok(()),
        Ok(_) => Err(Unavailable::StateDir),
        Err(_) => {
            let content = nonce()?;
            std::fs::write(path, content).map_err(|_| Unavailable::StateDir)
        }
    }
}
