//! OS sandbox for agent shell commands (issue #316).
//!
//! A [`Backend`] wraps one command so the OS enforces the run's limits while it runs:
//!
//! - writes only in the run folder and its scratch folder;
//! - no reads of secrets, of the state root (`~/.tamma`) or of other apps' folders;
//! - no network.
//!
//! A spawn counts as `sandbox_verified` only when the backend's start-up self-test passed
//! **and** the spawned child confirmed, before the command ran, that the sandbox applied.
//! Anything else is an error: the caller runs the command unconfined through the normal
//! approval path, with `sandbox_verified` false. Fail closed.
//!
//! Only the Linux backend lives here for now ([`linux`]). The policy model and trait are
//! minimal on purpose; they will merge with the macOS Seatbelt PR's model.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

pub mod policy;
pub mod report;

#[cfg(target_os = "linux")]
pub mod linux;

pub use policy::{Network, Policy};
pub use report::{Code, Level, SelfTest, Verification};

/// The command to run inside the sandbox.
#[derive(Debug, Clone)]
pub struct CommandSpec {
    /// The program. A bare name is looked up on `PATH` inside the sandbox.
    pub program: OsString,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// The working folder. Must be the run folder, the scratch folder or below them.
    pub cwd: PathBuf,
}

impl CommandSpec {
    /// A command with no arguments that runs in `cwd`.
    pub fn new(program: impl Into<OsString>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
        }
    }

    /// Adds one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }
}

/// Why a command can't run sandboxed. Every variant carries a closed [`Code`] only, so it is
/// safe to log (no paths, commands or hosts).
#[derive(Debug)]
pub enum SandboxError {
    /// The backend can't sandbox on this machine (missing kernel feature, failed self-test).
    Unavailable(Code),
    /// The policy can't be enforced as asked (bad folder, a folder that would expose a
    /// denied path, secrets the backend can't hide).
    Policy(Code),
    /// The child did not confirm the sandbox applied. It was killed before the command ran.
    NotVerified(Code),
    /// Starting the process failed.
    Spawn(std::io::Error),
}

impl SandboxError {
    /// The closed code for events and logs.
    pub fn code(&self) -> Code {
        match self {
            Self::Unavailable(c) | Self::Policy(c) | Self::NotVerified(c) => *c,
            Self::Spawn(_) => Code::Spawn,
        }
    }
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(c) => write!(f, "sandbox unavailable: {}", c.as_str()),
            Self::Policy(c) => write!(f, "sandbox policy rejected: {}", c.as_str()),
            Self::NotVerified(c) => write!(f, "sandbox not verified: {}", c.as_str()),
            Self::Spawn(e) => write!(f, "sandbox spawn failed: {}", e.kind()),
        }
    }
}

impl std::error::Error for SandboxError {}

/// The per-spawn check that a backend runs between `spawn` and letting the command start.
pub trait SpawnGate: Send + fmt::Debug {
    /// Waits for the child's report, checks it, and releases the child when it passes.
    fn confirm(self: Box<Self>, timeout: Duration) -> Result<Verification, SandboxError>;
}

/// A command ready to spawn inside the sandbox.
#[derive(Debug)]
pub struct Prepared {
    command: Command,
    gate: Box<dyn SpawnGate>,
    timeout: Duration,
}

impl Prepared {
    /// Builds a prepared command. Backends call this.
    pub fn new(command: Command, gate: Box<dyn SpawnGate>) -> Self {
        Self {
            command,
            gate,
            timeout: Duration::from_secs(10),
        }
    }

    /// The outer command, for stdio and extra environment. Don't change its program or
    /// arguments, and don't map file descriptors 3 or 4 (the backend's report channel).
    pub fn command_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    /// How long to wait for the child's report (default 10 s).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Spawns the child and waits for it to confirm the sandbox. The command itself starts
    /// only after the check passed; otherwise the child is killed and reaped.
    pub fn spawn(self) -> Result<Spawned, SandboxError> {
        let Self {
            mut command,
            gate,
            timeout,
        } = self;
        let mut child = command.spawn().map_err(SandboxError::Spawn)?;
        // The command holds the child's ends of the report pipes; drop them so a child that
        // dies early gives end-of-file instead of a timeout.
        drop(command);
        match gate.confirm(timeout) {
            Ok(verification) => Ok(Spawned {
                child,
                verification,
            }),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }
}

/// A child that runs inside a verified sandbox.
#[derive(Debug)]
pub struct Spawned {
    /// The process. On Linux it is `bwrap` or the trampoline, which became the command.
    pub child: Child,
    /// What the child confirmed.
    pub verification: Verification,
}

impl Spawned {
    /// Always `true`: a [`Spawned`] exists only when both the self-test and the per-spawn
    /// check passed. Feed this to `MatchContext::with_sandbox_verified`.
    pub fn sandbox_verified(&self) -> bool {
        true
    }
}

/// One platform's sandbox.
pub trait Backend: Send + Sync + fmt::Debug {
    /// A short closed name, for example `"linux-bwrap"`.
    fn name(&self) -> &'static str;

    /// The start-up self-test result. When it did not pass, [`Backend::prepare`] fails.
    fn self_test(&self) -> &SelfTest;

    /// Wraps `spec` so it runs under `policy`.
    fn prepare(&self, policy: &Policy, spec: &CommandSpec) -> Result<Prepared, SandboxError>;
}
