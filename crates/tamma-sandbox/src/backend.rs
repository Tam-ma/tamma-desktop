//! The per-OS backend contract.
//!
//! A backend only builds the OS command that confines the probe. It never spawns and never
//! decides whether a spawn is confined: the probe checks that from inside, and the verifier
//! ([`crate::SandboxedCommand::spawn`]) reads the probe's report. So a backend bug can make a
//! spawn fail, never make an unconfined one count as confined.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use tamma_core::process::Cmd;

use crate::policy::Policy;
use crate::probe::Check;

/// Which OS mechanism confined a command. Closed codes for events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BackendKind {
    /// macOS `sandbox-exec` (Seatbelt).
    Seatbelt,
    /// Linux bubblewrap with Landlock and seccomp.
    LinuxBwrap,
    /// Linux Landlock and seccomp without bubblewrap (no user namespaces).
    LinuxLandlock,
    /// Windows restricted token or AppContainer.
    Windows,
}

impl BackendKind {
    pub fn code(self) -> &'static str {
        match self {
            BackendKind::Seatbelt => "seatbelt",
            BackendKind::LinuxBwrap => "linux_bwrap",
            BackendKind::LinuxLandlock => "linux_landlock",
            BackendKind::Windows => "windows",
        }
    }
}

/// What a policy's local servers ([`crate::Network::local_server`]) reach on a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalServerReach {
    /// The turn has its own network with its own loopback (Linux bwrap's network namespace),
    /// which every command of the turn joins ([`crate::Sandbox::start_run_network`]). A server
    /// one command starts is reachable from the next; nothing outside can reach it, and the
    /// commands still can't reach this computer's loopback, so the sentinel check runs as for
    /// any other spawn. Without the turn's network each command has a private one of its own.
    Private,
    /// The command shares this computer's network (macOS Seatbelt). It may listen on any port
    /// (Seatbelt can't name the port the kernel picks for `listen(0)`, and checks only the port,
    /// never the address, so a server listening on all addresses can be reached from the local
    /// network while it is up) and connect to any port on this computer's loopback (so also to
    /// other services listening there), over TCP and UDP, and use Unix sockets in the run and
    /// scratch folders. The sentinel check, which proves loopback is out of reach, is skipped
    /// for such a spawn; the file checks still run.
    HostLoopback,
    /// The backend can't give local servers (Linux Landlock and seccomp alone, Windows
    /// AppContainer). A policy that asks for them is refused, never run without its limits.
    Unsupported,
}

impl LocalServerReach {
    pub fn code(self) -> &'static str {
        match self {
            LocalServerReach::Private => "private",
            LocalServerReach::HostLoopback => "host_loopback",
            LocalServerReach::Unsupported => "unsupported",
        }
    }
}

/// Why commands cannot be confined (now, or for this policy). Closed codes only: never a path.
/// Any of these means `sandbox_verified` stays false.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Unavailable {
    /// No backend for this OS.
    #[error("sandbox.unsupported_os")]
    UnsupportedOs,
    /// The OS tool or kernel feature the backend needs is missing.
    #[error("sandbox.tool_missing")]
    ToolMissing,
    /// The probe is not an absolute, regular file in a folder only its owner can write.
    #[error("sandbox.probe_untrusted")]
    ProbeUntrusted,
    /// The sandbox folder under the state root could not be prepared.
    #[error("sandbox.state_dir")]
    StateDir,
    /// The Linux sandbox mount-point lock could not be acquired.
    #[error("sandbox.mount_lock")]
    MountLock,
    /// The policy is invalid.
    #[error("sandbox.policy_invalid")]
    PolicyInvalid,
    /// The backend cannot express a rule of this policy.
    #[error("sandbox.policy_not_expressible")]
    PolicyNotExpressible,
    /// A protected checkout entry (`.claude`, `.mcp.json`, or `.tamma`) inside a writable folder
    /// is a symbolic link, which Linux mount namespaces cannot protect from removal or replacement.
    #[error("sandbox.protected_symlink")]
    ProtectedSymlink(&'static str),
    /// A write root contains the sandbox probe binary.
    #[error("sandbox.probe_in_write_root")]
    ProbeInWriteRoot,
    /// The program is not an absolute path, or the working folder is outside the run.
    #[error("sandbox.program_rejected")]
    ProgramRejected,
    /// The caller set a dynamic-loader variable (`DYLD_*`, `LD_*`, …).
    #[error("sandbox.env_rejected")]
    EnvRejected,
    /// The wrapped command could not start.
    #[error("sandbox.spawn_failed")]
    SpawnFailed,
    /// The command ended or closed its output without the probe's report.
    #[error("sandbox.no_report")]
    NoReport,
    /// The probe's report did not arrive in time.
    #[error("sandbox.timeout")]
    Timeout,
    /// The probe's report was malformed or for another spawn.
    #[error("sandbox.bad_report")]
    BadReport,
    /// The probe found a limit not applied.
    #[error("sandbox.check_failed")]
    CheckFailed(Check),
    /// The self-test's command ran but did not succeed.
    #[error("sandbox.self_test_failed")]
    SelfTestFailed,
}

impl Unavailable {
    pub fn code(self) -> &'static str {
        match self {
            Unavailable::UnsupportedOs => "sandbox.unsupported_os",
            Unavailable::ToolMissing => "sandbox.tool_missing",
            Unavailable::ProbeUntrusted => "sandbox.probe_untrusted",
            Unavailable::StateDir => "sandbox.state_dir",
            Unavailable::MountLock => "sandbox.mount_lock",
            Unavailable::PolicyInvalid => "sandbox.policy_invalid",
            Unavailable::PolicyNotExpressible => "sandbox.policy_not_expressible",
            Unavailable::ProtectedSymlink(_) => "sandbox.protected_symlink",
            Unavailable::ProbeInWriteRoot => "sandbox.probe_in_write_root",
            Unavailable::ProgramRejected => "sandbox.program_rejected",
            Unavailable::EnvRejected => "sandbox.env_rejected",
            Unavailable::SpawnFailed => "sandbox.spawn_failed",
            Unavailable::NoReport => "sandbox.no_report",
            Unavailable::Timeout => "sandbox.timeout",
            Unavailable::BadReport => "sandbox.bad_report",
            Unavailable::CheckFailed(c) => c.code(),
            Unavailable::SelfTestFailed => "sandbox.self_test_failed",
        }
    }

    /// When a command was refused on Linux because a protected checkout entry inside a writable
    /// folder is a symbolic link, returns that fixed entry name (`.claude`, `.mcp.json`, or
    /// `.tamma`) for user-facing messages.
    pub fn protected_symlink_name(self) -> Option<&'static str> {
        match self {
            Unavailable::ProtectedSymlink(name) => Some(name),
            _ => None,
        }
    }
}

/// The probe invocation a backend wraps: `program args...`. The arguments already hold the
/// checks and, after `--`, the command to run.
#[derive(Debug, Clone)]
pub struct ProbeLaunch {
    program: PathBuf,
    args: Vec<OsString>,
}

impl ProbeLaunch {
    pub(crate) fn new(program: PathBuf, args: Vec<OsString>) -> Self {
        Self { program, args }
    }

    /// The probe binary: absolute and canonical. The backend must make it readable and
    /// executable inside the sandbox.
    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// Adds `--backend-arg <arg>` before the command, for a backend whose probe confines
    /// itself before the checks (Linux Landlock and seccomp; see `probe::self_confine`).
    pub fn push_backend_arg(&mut self, arg: impl Into<OsString>) {
        let at = self
            .args
            .iter()
            .position(|a| a == "--")
            .unwrap_or(self.args.len());
        self.args.insert(at, arg.into());
        self.args.insert(at, OsString::from("--backend-arg"));
    }
}

/// One OS mechanism. Implementations live in this crate, one module per OS.
pub trait Backend: Send + Sync + fmt::Debug {
    fn kind(&self) -> BackendKind;

    /// Cheap check that this machine can run the backend (tool present, kernel features). No
    /// spawn; the self-test does the real check.
    fn check_available(&self) -> Result<(), Unavailable>;

    /// The OS command that runs `probe` confined by `policy`. Must not spawn. The caller clears
    /// the returned command's environment and then sets it, the working folder and stdio; a
    /// backend that needs a variable inside passes it as an argument (`bwrap --setenv`).
    /// stdout must reach the caller unchanged: the probe's report is its first line.
    fn wrap(&self, policy: &Policy, probe: ProbeLaunch) -> Result<Cmd, Unavailable>;

    /// What local servers ([`crate::Network::local_server`]) reach under this backend.
    fn local_server(&self) -> LocalServerReach {
        LocalServerReach::Unsupported
    }

    /// Whether [`Self::wrap`] honours [`Policy::write_roots`] (the run folder read only, writes
    /// only in the roots and the scratch folder). A backend that does not is never handed such a
    /// policy: [`crate::Sandbox`] refuses it first ([`Unavailable::PolicyNotExpressible`]).
    fn write_roots(&self) -> bool {
        false
    }

    /// Whether [`Self::wrap`] honours [`Policy::is_read_only_run_root`] (the run folder read
    /// only, writes only in the scratch folder). Backends that do not refuse the policy.
    fn read_only_run_root(&self) -> bool {
        false
    }

    /// Whether [`Self::wrap`] supports [`crate::Network::proxy`] for confined dependency installs
    /// while blocking all direct internet, LAN, and other localhost traffic.
    fn supports_proxy(&self) -> bool {
        false
    }

    /// Whether [`Self::wrap`] supports [`crate::Network::outbound_internet`] for
    /// [`crate::Purpose::DependencyInstall`] while keeping filesystem confinement intact.
    fn outbound_internet(&self) -> bool {
        false
    }

    /// Whether [`Self::wrap`] keeps localhost/loopback blocked when
    /// [`crate::Network::outbound_internet`] is active (macOS Seatbelt: true; Linux bwrap: false).
    fn outbound_internet_blocks_loopback(&self) -> bool {
        false
    }

    /// Removes what the backend set up for `policy`'s run, once its commands have ended. The
    /// self-test calls it for its own throwaway run. Default: nothing to remove.
    fn release(&self, _policy: &Policy) {}
}

/// The backend for this OS, or why there is none. On Linux this is the best level; see
/// [`platform_backends`] for the fallbacks.
pub fn platform_backend() -> Result<std::sync::Arc<dyn Backend>, Unavailable> {
    platform_backends()
        .into_iter()
        .next()
        .ok_or(Unavailable::UnsupportedOs)
}

/// This OS's backends, best first. `Sandbox::start` keeps the first that passes the
/// self-test (Linux: bwrap, then Landlock and seccomp alone).
pub fn platform_backends() -> Vec<std::sync::Arc<dyn Backend>> {
    #[cfg(target_os = "macos")]
    {
        vec![std::sync::Arc::new(crate::macos::Seatbelt::system())]
    }
    #[cfg(windows)]
    {
        vec![std::sync::Arc::new(crate::windows::AppContainer::new(
            crate::windows::ProfileMode::Registered,
        ))]
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::LinuxBwrap::candidates()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Vec::new()
    }
}
