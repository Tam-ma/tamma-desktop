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
//! 3. Under the run's named mutex (`Local\Tamma.Sandbox.<container>`), so spawns of one run
//!    never set up at once: grants the container SID the run and scratch folders ([`acl`] has
//!    the exact ACEs), with a read/execute-only grant in the deny zones: the policy's `deny_write`
//!    (the run's `.git`) and the folder holding the probe's copy. A root is marked last, so a marked root
//!    means a complete grant and is not walked again; the deny zones are walked on every spawn.
//! 4. Copies the probe into that write-denied folder inside scratch, once per probe build
//!    (`probe-<sha256>.exe`, checked before each use). The AppContainer can't read a per-user
//!    install folder; it can read and run this copy, never change it.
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
mod pipes;
mod sid;
mod spawn;
mod token;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use tamma_core::process::Cmd;

pub use acl::WalkStats;
pub use pipes::{spawn_with_pipes, PipeEnds, PipedChild};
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
    /// Always [`ProfileMode::Registered`] for spawning: Windows starts no process in an
    /// AppContainer whose profile was never registered.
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

    fn wrap(&self, policy: &Policy, probe: ProbeLaunch) -> Result<Cmd, Unavailable> {
        if !policy.network().allowed_ports().is_empty() || !policy.write_files().is_empty() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let mut cmd = Cmd::new(probe.program());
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

    fn release(&self, policy: &Policy) {
        let _ = revoke_run(policy, self.profile);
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
/// Asked from the OS (known folders, `GetSystemWindowsDirectoryW`), never from the environment,
/// which the caller controls (`prepare` clears it). Fails closed when a mandatory one is missing.
fn system_protected() -> Result<Vec<PathBuf>, OsError> {
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles,
        FOLDERID_ProgramFilesX86, FOLDERID_RoamingAppData,
    };
    let mut out = vec![ffi::windows_dir()?];
    for id in [
        &FOLDERID_Profile,
        &FOLDERID_RoamingAppData,
        &FOLDERID_LocalAppData,
        &FOLDERID_ProgramData,
        &FOLDERID_ProgramFiles,
    ] {
        out.push(ffi::known_folder(id)?);
    }
    // Not on every edition.
    out.extend(ffi::known_folder(&FOLDERID_ProgramFilesX86).ok());
    Ok(out)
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
) -> Result<(PathBuf, PathBuf), OsError> {
    let allowed = folded(state_root).ok_or_else(|| OsError::new("state_root_shape"))?;
    let mut protected: Vec<String> = system_protected()?
        .iter()
        .filter_map(|p| folded(p))
        .collect();
    protected.extend(folded(home));
    protected.extend(folded(&state_root.join("sandbox").join("canary")));
    let guard = GrantGuard::new([allowed.as_str()], protected.iter().map(String::as_str));
    let mut out = Vec::new();
    for dir in [run_root, scratch] {
        let canon = std::fs::canonicalize(dir).map_err(|err| OsError {
            op: "grant_path_missing",
            code: OsError::from(err).code,
        })?;
        if !canon.is_dir() {
            return Err(OsError::new("grant_not_a_folder"));
        }
        let s = canon
            .to_str()
            .ok_or_else(|| OsError::new("grant_path_not_utf8"))?;
        guard.check(s).map_err(OsError::new)?;
        out.push(canon);
    }
    let scratch = out
        .pop()
        .ok_or_else(|| OsError::new("grant_path_missing"))?;
    let run = out
        .pop()
        .ok_or_else(|| OsError::new("grant_path_missing"))?;
    // One inside the other would mix two grant plans on the same objects.
    let (r, s) = (folded(&run), folded(&scratch));
    match (r, s) {
        (Some(r), Some(s)) if !winplan::is_within(&r, &s) && !winplan::is_within(&s, &r) => {}
        (Some(_), Some(_)) => return Err(OsError::new("grant_targets_nested")),
        _ => return Err(OsError::new("grant_path_shape")),
    }
    Ok((run, scratch))
}

/// Whether an entry (from `symlink_metadata`) is a reparse point: a symlink, junction or other
/// link.
pub(crate) fn is_reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// The AppContainer name of the run whose folder is `run_root`.
pub(crate) fn run_container_name(run_root: &Path) -> Result<String, OsError> {
    let h = acl::open_object(run_root, false)?;
    let info = acl::file_info(&h)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok(winplan::container_name(info.dwVolumeSerialNumber, index))
}

/// Removes the run SID's ACEs, the probe copies and, in `Registered` mode, the profile.
/// Protected DACLs keep their explicit host ACEs. Call this idempotent cleanup when the
/// run ends or at startup for runs a crash left behind, after their commands have ended.
pub fn revoke_run(policy: &Policy, profile: ProfileMode) -> Result<(), Unavailable> {
    let (run, scratch) = checked_targets(
        policy.state_root(),
        policy.home(),
        policy.run_root(),
        policy.scratch(),
    )
    .map_err(|_| Unavailable::PolicyInvalid)?;
    let name = run_container_name(&run).map_err(|_| Unavailable::StateDir)?;
    // Never while a spawn of the same run is setting up.
    let _setup = launcher::run_mutex(&name).map_err(|_| Unavailable::StateDir)?;
    let sid = ContainerSid::for_cleanup(&name, profile).map_err(|_| Unavailable::StateDir)?;
    let mut failed = false;
    for dir in [&run, &scratch] {
        failed |= acl::revoke(dir, sid.psid()).is_err();
    }
    // Only a real folder: never follow a link the container may have planted in its place.
    let zone = scratch.join(PROBE_ZONE);
    match std::fs::symlink_metadata(&zone) {
        Ok(m) if m.is_dir() && !is_reparse(&m) => failed |= std::fs::remove_dir_all(&zone).is_err(),
        Ok(_) => failed = true,
        Err(_) => {}
    }
    drop(sid);
    if failed {
        Err(Unavailable::StateDir)
    } else {
        Ok(())
    }
}
