//! `tamma-sandbox`: an OS sandbox for agent shell commands (issue #316).
//!
//! The policy is the same on every platform:
//!
//! - Writes only in the run folder and its scratch folder.
//! - No network.
//! - No reads of secrets or of other projects' folders.
//!
//! A backend enforces the policy with the platform's own mechanism and checks that it really
//! applied. A run counts as **verified** only when the backend's startup self-test passed
//! *and* the per-spawn check on that child passed. Anything else is [`Confinement::Unverified`]:
//! the caller treats the command as unconfined, so the approval levels stay where they are and
//! Tamma asks. The matcher's `MatchContext::with_sandbox_verified` takes
//! [`Confinement::is_verified`].
//!
//! Backends:
//!
//! - Windows ([`windows`]): an AppContainer with no capabilities, inside a kill-on-close Job
//!   Object. Falls back to a restricted, low-integrity token (never verified).
//!
//! Events and logs carry only the closed codes in this crate ([`UnverifiedReason`],
//! [`windows::ProbeCheck`]), never paths, commands or hosts.

#![deny(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;

#[cfg(windows)]
pub mod windows;
#[cfg(any(windows, test))]
mod winplan;

/// Where a sandboxed run may write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The run folder (the run's worktree). Read, write and execute.
    pub run_dir: PathBuf,
    /// The run's scratch folder (`TMPDIR`), created by Tamma. Read, write and execute.
    pub scratch_dir: PathBuf,
}

/// One command to run inside the sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Absolute path of the program, already resolved by Tamma's tool lookup. Never resolved
    /// from `PATH`, the project, the worktree or a relative directory here.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Extra environment. The backend sets the location variables (`TEMP`, `TMP`, `HOME`,
    /// `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`) to folders inside the scratch folder itself,
    /// so these names are ignored here.
    pub env: Vec<(OsString, OsString)>,
    /// Working directory. Must be inside the run folder or the scratch folder.
    pub cwd: PathBuf,
}

/// How strongly a spawned child is confined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confinement {
    /// The self-test passed and this child passed the per-spawn check.
    Verified,
    /// Some confinement may apply, but Tamma cannot rely on it.
    Unverified(UnverifiedReason),
}

impl Confinement {
    pub fn is_verified(self) -> bool {
        matches!(self, Confinement::Verified)
    }

    /// A closed code for events and logs.
    pub fn code(self) -> &'static str {
        match self {
            Confinement::Verified => "verified",
            Confinement::Unverified(reason) => reason.code(),
        }
    }
}

/// Why a run is not verified. Closed codes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedReason {
    /// The startup self-test has not run yet.
    NotSelfTested,
    /// The startup self-test found a hole (or could not run its probes).
    SelfTestFailed,
    /// The strong isolation could not run the toolchain, so the backend uses its weaker
    /// fallback, which cannot block reads or the network.
    FallbackIsolation,
}

impl UnverifiedReason {
    pub fn code(self) -> &'static str {
        match self {
            UnverifiedReason::NotSelfTested => "not_self_tested",
            UnverifiedReason::SelfTestFailed => "self_test_failed",
            UnverifiedReason::FallbackIsolation => "fallback_isolation",
        }
    }
}

/// Errors. Each carries only closed codes and OS error numbers, never a path or a command.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// No isolation is available on this machine: run the command unconfined (fail closed:
    /// the levels stay high).
    #[error("sandbox unavailable")]
    Unavailable,
    /// The policy or command was refused before anything ran.
    #[error("sandbox refused: {0}")]
    Refused(&'static str),
    /// A spawned child failed the per-spawn check and was killed before it ran.
    #[error("sandbox check failed: {0}")]
    CheckFailed(&'static str),
    /// An OS call failed.
    #[error("sandbox os error in {op}: {code}")]
    Os { op: &'static str, code: u32 },
    #[error("sandbox io error: {0:?}")]
    Io(std::io::ErrorKind),
}

impl From<std::io::Error> for SandboxError {
    fn from(e: std::io::Error) -> Self {
        SandboxError::Io(e.kind())
    }
}

/// What a platform backend offers. Each backend has its own prepared-run type.
pub trait Backend {
    type Run: SandboxRun;

    /// A closed name for events (`"windows-appcontainer"`, …).
    fn kind(&self) -> &'static str;

    /// What a child spawned now would get, given the last self-test.
    fn confinement(&self) -> Confinement;

    /// Set up the sandbox for one run: grants on the run and scratch folders only.
    fn prepare(&self, run_id: &str, policy: &Policy) -> Result<Self::Run, SandboxError>;
}

/// A prepared run. Dropping it cleans up best-effort; call [`SandboxRun::cleanup`] to see errors.
pub trait SandboxRun {
    type Child;

    fn spawn(&self, command: &Command) -> Result<Self::Child, SandboxError>;

    /// Remove every grant this run added and release the isolation identity.
    fn cleanup(self) -> Result<(), SandboxError>;
}
