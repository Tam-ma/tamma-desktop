//! Windows backend: an AppContainer with no capabilities, inside a kill-on-close Job Object.
//!
//! [`AppContainer::wrap`] does not confine anything itself: it returns a command for the
//! **launcher**, a mode of the same trusted probe binary (`<probe> tamma-sandbox-probe v1
//! win-launch …`), which runs unconfined, for one spawn:
//!
//! 1. Checks the run and scratch folders against the grant guard: strictly inside Tamma's state
//!    root, never covering the person's profile, `%APPDATA%`, `%LOCALAPPDATA%`, Program Files,
//!    Windows or Tamma's sandbox folder (the canary).
//! 2. Opens the run's AppContainer, `Tamma.Run.<volume>-<file id of the run folder>`, with
//!    `CreateAppContainerProfile` and **no capabilities**: no `internetClient`, so no network,
//!    and AppContainers can't reach loopback either.
//! 3. Grants the container SID the run and scratch folders ([`acl`] has the exact ACEs), with
//!    write denied in the deny zones: the policy's `deny_write` (the run's `.git`) and the folder
//!    holding the probe's copy. A run folder already granted is not walked again.
//! 4. Copies the probe into that write-denied folder inside scratch (the AppContainer can't read
//!    a per-user install folder; it can read and run this copy, never change it).
//! 5. Creates the copy in the AppContainer, suspended, inside a new Job Object from creation
//!    (`PROC_THREAD_ATTRIBUTE_JOB_LIST`; kill-on-close, no breakaway, UI limits), with only the
//!    launcher's three standard handles inherited.
//! 6. **Per-spawn check** on the suspended child: `IsProcessInJob`, `TokenIsAppContainer`, the
//!    expected container SID, zero capabilities. A failure kills it before it runs and the
//!    launcher exits without a report, so the spawn is never confined.
//! 7. Resumes it and waits. Killing the launcher closes the job, which kills the whole tree.
//!
//! Inside, the probe runs its own checks (canary read and write, the loopback sentinel) and
//! reports, exactly as on macOS. A spawn is confined only when both the launcher's check and the
//! probe's report passed; the startup self-test is the same path with the probe's `noop` mode.
//!
//! Grants stay for the run's life. [`revoke_run`] removes every ACE for the run's SID and the
//! profile; Tamma calls it when the run ends and, for runs a crash left behind, at startup.
//!
//! Not expressible here (the policy is refused, never weakened): loopback ports or a proxy (an
//! AppContainer can't be opened to single loopback ports) and writable files outside the run.

#![allow(unsafe_code)]

mod acl;
mod ffi;
mod job;
pub(crate) mod launcher;
mod sid;
mod spawn;
mod token;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::process::Command;

pub use acl::WalkStats;
pub use sid::ProfileMode;

use crate::backend::{Backend, BackendKind, ProbeLaunch, Unavailable};
use crate::policy::Policy;
use crate::probe::{MARKER, VERSION};
use crate::winplan::{self, GrantGuard};
use ffi::OsError;
use sid::ContainerSid;

/// The probe mode that runs the launcher.
pub const LAUNCH: &str = "win-launch";

/// The folder inside scratch that holds the probe's copies: write-denied for the container.
pub(crate) const PROBE_ZONE: &str = ".tamma-probe";

/// The Windows backend.
#[derive(Debug, Clone, Copy)]
pub struct AppContainer {
    profile: ProfileMode,
}

impl AppContainer {
    /// [`ProfileMode::Registered`] in the product; tests use [`ProfileMode::Derived`] so they
    /// never write to the registry.
    pub fn new(profile: ProfileMode) -> Self {
        AppContainer { profile }
    }
}

impl Backend for AppContainer {
    fn kind(&self) -> BackendKind {
        BackendKind::Windows
    }

    fn check_available(&self) -> Result<(), Unavailable> {
        Ok(())
    }

    fn wrap(&self, policy: &Policy, probe: ProbeLaunch) -> Result<Command, Unavailable> {
        if !policy.network().allowed_ports().is_empty() || !policy.write_files().is_empty() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let mut cmd = Command::new(probe.program());
        cmd.args([MARKER, VERSION, LAUNCH, "--profile", self.profile.code()]);
        let pairs: [(&str, &Path); 4] = [
            ("--state-root", policy.state_root()),
            ("--home", policy.home()),
            ("--run-root", policy.run_root()),
            ("--scratch", policy.scratch()),
        ];
        for (flag, path) in pairs {
            cmd.arg(flag).arg(path);
        }
        for d in policy.deny_write() {
            cmd.arg("--deny-write").arg(d);
        }
        cmd.arg("--").arg(probe.program()).args(probe.args());
        Ok(cmd)
    }
}

/// A canonical path in the plain `C:\...` form children understand: `\\?\` is dropped for drive
/// paths (`cmd.exe` refuses a `\\?\` working directory). Other paths are kept.
pub(crate) fn plain(path: &Path) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// The folders a grant may never cover, besides the person's profile and Tamma's sandbox folder.
fn system_protected() -> Vec<PathBuf> {
    [
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemRoot",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .collect()
}

fn folded(path: &Path) -> Option<String> {
    let p = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    p.to_str().and_then(winplan::fold_path)
}

/// The run's grant targets, checked: `(run_root, scratch)`, canonical.
pub(crate) fn checked_targets(
    state_root: &Path,
    home: &Path,
    run_root: &Path,
    scratch: &Path,
) -> Result<(PathBuf, PathBuf), &'static str> {
    let allowed = folded(state_root).ok_or("state_root_shape")?;
    let mut protected: Vec<String> = system_protected()
        .iter()
        .filter_map(|p| folded(p))
        .collect();
    protected.extend(folded(home));
    protected.extend(folded(&state_root.join("sandbox").join("canary")));
    let guard = GrantGuard::new([allowed.as_str()], protected.iter().map(String::as_str));
    let mut out = Vec::new();
    for dir in [run_root, scratch] {
        let canon = std::fs::canonicalize(dir).map_err(|_| "grant_path_missing")?;
        if !canon.is_dir() {
            return Err("grant_not_a_folder");
        }
        let s = canon.to_str().ok_or("grant_path_not_utf8")?;
        guard.check(s)?;
        out.push(canon);
    }
    let scratch = out.pop().ok_or("grant_path_missing")?;
    let run = out.pop().ok_or("grant_path_missing")?;
    Ok((run, scratch))
}

/// The AppContainer name of the run whose folder is `run_root`.
pub(crate) fn run_container_name(run_root: &Path) -> Result<String, OsError> {
    let h = acl::open_object(run_root)?;
    let info = acl::file_info(&h)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(winplan::container_name(info.dwVolumeSerialNumber, index))
}

/// Removes everything a run's sandbox added: every ACE for the run's SID on the run and scratch
/// folders, the probe copies, and (in `Registered` mode) the profile. Idempotent; call it when
/// the run ends, and at startup for runs a crash left behind. Call it only after the run's
/// commands have ended.
pub fn revoke_run(policy: &Policy, profile: ProfileMode) -> Result<(), Unavailable> {
    let (run, scratch) = checked_targets(
        policy.state_root(),
        policy.home(),
        policy.run_root(),
        policy.scratch(),
    )
    .map_err(|_| Unavailable::PolicyInvalid)?;
    let name = run_container_name(&run).map_err(|_| Unavailable::StateDir)?;
    let sid = ContainerSid::for_cleanup(&name, profile).map_err(|_| Unavailable::StateDir)?;
    let mut failed = false;
    for dir in [&run, &scratch] {
        failed |= acl::revoke(dir, sid.psid()).is_err();
    }
    let zone = scratch.join(PROBE_ZONE);
    if zone.is_dir() {
        let _ = std::fs::remove_dir_all(&zone);
    }
    drop(sid);
    if failed {
        Err(Unavailable::StateDir)
    } else {
        Ok(())
    }
}
