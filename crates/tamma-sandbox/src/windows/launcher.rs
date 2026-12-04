//! The launcher: runs unconfined, puts the probe in the run's AppContainer and a new job, checks
//! it, and waits. See the module docs of [`super`] for the steps.
//!
//! ```text
//! <probe> tamma-sandbox-probe v1 win-launch --profile registered|derived
//!         --state-root <dir> --home <dir> --run-root <dir> --scratch <dir>
//!         [--deny-write <path>]... -- <probe> tamma-sandbox-probe v1 run|noop ...
//! ```
//!
//! It only ever starts the probe (its own binary, in `run` or `noop` mode), never another
//! program, and never writes to stdout: the first line there is the probe's report, or nothing.
//! Windows profile bootstrap variables belong to the launcher. The probe receives a separate
//! Unicode environment block assembled from the policy and caller's command environment.

#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};

use super::ffi::{wide, wide_z, windows_dir, HeldMutex, OsError};
use super::job::Job;
use super::sid::{ContainerSid, ProfileMode};
use super::{acl, checked_targets, is_reparse, plain, run_container_name, spawn, PROBE_ZONE};
use crate::probe::{EXIT_USAGE, MARKER, VERSION};
use crate::winplan;
use crate::Unavailable;

const CHILD_ENV_PREFIX: &str = "TAMMA_SANDBOX_CHILD_";
const CHILD_CWD: &str = "TAMMA_SANDBOX_CWD";
const DIAGNOSTIC_PREFIX: &str = "windows sandbox launcher: ";
const PROFILE_ENV: &[&str] = &[
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramData",
    "ALLUSERSPROFILE",
    "TMP",
    "TEMP",
];

/// Supply Windows shell and Userenv with their normal bootstrap paths. Scope all
/// caller-provided variables to the child and start the unconfined launcher in System32.
pub(crate) fn configure<'a>(
    command: &mut Command,
    cwd: &Path,
    env: impl Iterator<Item = (&'a OsStr, &'a OsStr)>,
) -> Result<(), Unavailable> {
    let windows = windows_dir().map_err(|_| Unavailable::SpawnFailed)?;
    let system32 = windows.join("System32");
    let path = std::env::join_paths([&system32, &windows]).map_err(|_| Unavailable::SpawnFailed)?;
    command
        .current_dir(&system32)
        .env("SystemRoot", &windows)
        .env("windir", &windows)
        .env("ComSpec", system32.join("cmd.exe"))
        .env("PATH", path)
        .env(CHILD_CWD, cwd);
    if let Some(drive) = windows.components().next() {
        command.env("SystemDrive", drive.as_os_str());
    }
    for &key in PROFILE_ENV {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in env {
        let key = key.to_str().ok_or(Unavailable::EnvRejected)?;
        if key.is_empty() || key.contains(['=', '\0']) || wide(value).contains(&0) {
            return Err(Unavailable::EnvRejected);
        }
        command.env(format!("{CHILD_ENV_PREFIX}{key}"), value);
    }
    Ok(())
}

/// Build the sorted, double-NUL-terminated UTF-16 block for CreateProcessW.
pub(crate) fn child_environment(
    scratch: &Path,
    env: impl IntoIterator<Item = (String, OsString)>,
) -> Result<Vec<u16>, OsError> {
    let mut vars: BTreeMap<_, _> = env
        .into_iter()
        .map(|(key, value)| (key.to_uppercase(), value))
        .collect();
    // Use the OS's value for Winsock, so a wrong SystemRoot cannot make the loopback
    // check pass just because the network stack failed to initialize.
    let windows = windows_dir()?;
    let system_path = std::env::join_paths([windows.join("System32"), windows.clone()])
        .map_err(|_| OsError::new("system_path"))?;
    vars.entry("PATH".to_owned()).or_insert(system_path);
    if let Some(drive) = windows.components().next() {
        vars.insert("SYSTEMDRIVE".to_owned(), drive.as_os_str().to_os_string());
    }
    vars.insert("SYSTEMROOT".to_owned(), windows.as_os_str().to_os_string());
    vars.insert("WINDIR".to_owned(), windows.into_os_string());
    for key in ["TMP", "TEMP"] {
        vars.entry(key.to_owned())
            .or_insert_with(|| scratch.as_os_str().to_os_string());
    }
    // CreateProcessW needs LOCALAPPDATA in the explicit block to resolve the registered
    // AppContainer profile. Windows remaps it for the probe, and the probe uses the run's
    // scratch directory when handing the environment to the workload.
    let local = super::ffi::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)
        .map_err(|err| OsError {
            op: "child_local_app_data",
            ..err
        })?;
    vars.insert("LOCALAPPDATA".to_owned(), local.into_os_string());
    let mut block = Vec::new();
    for (key, value) in vars {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(wide_z(&value)?);
    }
    block.push(0);
    Ok(block)
}

/// Surface the launcher's closed diagnostic after the failed self-test exits.
pub(crate) fn log_startup_failure(path: &Path) {
    let Ok(log) = std::fs::File::open(path) else {
        return;
    };
    let mut bytes = Vec::new();
    if log.take(256).read_to_end(&mut bytes).is_ok() {
        if let Some(line) = String::from_utf8_lossy(&bytes)
            .lines()
            .find(|line| line.starts_with(DIAGNOSTIC_PREFIX))
        {
            let _ = writeln!(std::io::stderr().lock(), "{line}");
        }
    }
}

/// Exit code when the launcher could not set up or check the sandbox (no report was written).
pub const EXIT_LAUNCH_FAILED: i32 = 122;

/// Parsed launcher arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchArgs {
    pub profile: ProfileMode,
    pub state_root: PathBuf,
    pub home: PathBuf,
    pub run_root: PathBuf,
    pub scratch: PathBuf,
    pub deny_write: Vec<PathBuf>,
    /// The probe program and its arguments.
    pub probe: Vec<OsString>,
}

/// Parses the arguments after `MARKER VERSION win-launch`. `None` when malformed, or when the
/// command after `--` is not the probe in `run` or `noop` mode.
pub(crate) fn parse(args: &[OsString]) -> Option<LaunchArgs> {
    let mut it = args.iter();
    let (mut profile, mut state_root, mut home, mut run_root, mut scratch) =
        (None, None, None, None, None);
    let mut deny_write = Vec::new();
    let mut probe = None;
    while let Some(flag) = it.next() {
        let abs = |v: &OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
        match flag.to_str()? {
            "--profile" => profile = ProfileMode::from_code(it.next()?.to_str()?),
            "--state-root" => state_root = abs(it.next()?),
            "--home" => home = abs(it.next()?),
            "--run-root" => run_root = abs(it.next()?),
            "--scratch" => scratch = abs(it.next()?),
            "--deny-write" => deny_write.push(abs(it.next()?)?),
            "--" => {
                probe = Some(it.by_ref().cloned().collect::<Vec<_>>());
                break;
            }
            _ => return None,
        }
    }
    let probe = probe?;
    // The probe, in a checking mode: never the launcher again, never another program.
    if probe.len() < 4
        || probe[1] != MARKER
        || probe[2] != VERSION
        || !(probe[3] == "run" || probe[3] == "noop")
        || !Path::new(&probe[0]).is_absolute()
    {
        return None;
    }
    Some(LaunchArgs {
        profile: profile?,
        state_root: state_root?,
        home: home?,
        run_root: run_root?,
        scratch: scratch?,
        deny_write,
        probe,
    })
}

fn same_file(a: &Path, b: &Path) -> bool {
    let fold = |p: &Path| {
        std::fs::canonicalize(p)
            .ok()
            .and_then(|c| c.to_str().and_then(winplan::fold_path))
    };
    matches!((fold(a), fold(b)), (Some(x), Some(y)) if x == y)
}

/// How long a spawn waits for another spawn of the same run to finish setting up.
const SETUP_WAIT_MS: u32 = 120_000;

/// Rejects reparse points and, when required, entries other than directories.
fn check_real(m: &std::fs::Metadata, dir: bool) -> Result<(), OsError> {
    if is_reparse(m) {
        return Err(OsError::new("zone_is_link"));
    }
    if dir && !m.is_dir() {
        return Err(OsError::new("zone_not_a_folder"));
    }
    Ok(())
}

/// A real folder (not a link) at `dir`, created if missing. Another spawn creating it first is
/// fine; what is there afterwards is checked either way.
fn real_dir(dir: &Path) -> Result<(), OsError> {
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    check_real(
        &std::fs::symlink_metadata(dir).map_err(OsError::from)?,
        true,
    )
}

/// Keeps an existing deny-zone file or directory, or reserves a missing path with an empty file.
fn ensure_zone(path: &Path) -> Result<(), OsError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // On Windows a file create can fail with access denied on an existing directory.
            // Only use it for missing paths and recheck in case Git created the entry first.
            let created = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path);
            std::fs::symlink_metadata(path).map_err(|err| {
                created.err().map_or_else(
                    || OsError::from(err),
                    |err| OsError {
                        op: "create_zone_placeholder",
                        ..OsError::from(err)
                    },
                )
            })?
        }
        Err(err) => return Err(err.into()),
    };
    check_real(&metadata, false)
}

fn sha256_of(path: &Path) -> Result<[u8; 32], OsError> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).map_err(OsError::from)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(OsError::from)?;
    Ok(h.finalize().into())
}

/// The probe's copy in the zone, one per probe build: `probe-<sha256>.exe`. An existing copy is
/// used only when its content still matches; a mismatch fails closed. Call it holding the run's
/// mutex.
fn probe_copy(me: &Path, zone_dir: &Path) -> Result<PathBuf, OsError> {
    let digest = sha256_of(me)?;
    let copy = zone_dir.join(format!("probe-{}.exe", hex::encode(&digest[..16])));
    if std::fs::symlink_metadata(&copy).is_err() {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).map_err(|_| OsError::new("getrandom"))?;
        let part = zone_dir.join(format!("probe-{}.part", hex::encode(nonce)));
        let written = (|| -> Result<(), OsError> {
            let mut src = std::fs::File::open(me).map_err(OsError::from)?;
            let mut dst = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part)
                .map_err(OsError::from)?;
            std::io::copy(&mut src, &mut dst).map_err(OsError::from)?;
            dst.flush().map_err(OsError::from)?;
            drop(dst);
            std::fs::rename(&part, &copy).map_err(OsError::from)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        written?;
    }
    let m = std::fs::symlink_metadata(&copy).map_err(OsError::from)?;
    if is_reparse(&m) || !m.is_file() {
        return Err(OsError::new("probe_copy_not_a_file"));
    }
    if sha256_of(&copy)? != digest {
        return Err(OsError::new("probe_copy_mismatch"));
    }
    Ok(copy)
}

/// Everything the launcher prepared for one spawn.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub sid: ContainerSid,
    /// The probe's copy, in the write-denied zone inside scratch.
    pub probe_copy: PathBuf,
}

/// The named mutex that serializes one run's sandbox setup and cleanup.
pub(crate) fn run_mutex(container: &str) -> Result<HeldMutex, OsError> {
    HeldMutex::acquire(&format!("Local\\Tamma.Sandbox.{container}"), SETUP_WAIT_MS)
}

/// Steps 1–4: guard, container, probe copy, grants (with deny zones).
pub(crate) fn prepare(a: &LaunchArgs) -> Result<Prepared, OsError> {
    let (run_root, scratch) = checked_targets(&a.state_root, &a.home, &a.run_root, &a.scratch)?;
    let me = std::env::current_exe().map_err(OsError::from)?;
    if !same_file(Path::new(&a.probe[0]), &me) {
        return Err(OsError::new("probe_not_self"));
    }
    let name = run_container_name(&run_root)?;
    let _setup = run_mutex(&name)?;

    let zone_dir = scratch.join(PROBE_ZONE);
    real_dir(&zone_dir)?;
    let mut zones: Vec<PathBuf> = vec![zone_dir.clone()];
    for d in &a.deny_write {
        let Some(parent) = d.parent() else {
            return Err(OsError::new("deny_write_shape"));
        };
        let parent = std::fs::canonicalize(parent).map_err(OsError::from)?;
        let inside = |root: &Path| {
            let f = |p: &Path| p.to_str().and_then(winplan::fold_path);
            matches!((f(&parent), f(root)), (Some(p), Some(r)) if winplan::is_within(&p, &r))
        };
        if !(inside(&run_root) || inside(&scratch)) {
            // Outside the grants: the container can't write there anyway.
            continue;
        }
        let Some(leaf) = d.file_name() else {
            return Err(OsError::new("deny_write_shape"));
        };
        let path = parent.join(leaf);
        ensure_zone(&path)?;
        zones.push(path);
    }
    let plan = acl::Plan::new(&[&run_root, &scratch], &zones)?;
    let probe_copy = probe_copy(&me, &zone_dir)?;

    let sid = ContainerSid::open(&name, a.profile)?;
    // A root is marked after everything under it: marked means a complete grant.
    for root in [&run_root, &scratch] {
        if !acl::grant_matches(root, sid.psid(), &plan.expect(root, true)?)? {
            acl::apply(root, sid.psid(), &plan)?;
        }
    }
    // Git rewrites `.git`. Refresh each zone's read-only grant before starting the probe.
    for z in &zones {
        acl::mark_zone(z, sid.psid(), &plan)?;
        let is_dir = std::fs::symlink_metadata(z)
            .map_err(OsError::from)?
            .is_dir();
        if !acl::grant_matches(z, sid.psid(), &plan.expect(z, is_dir)?)? {
            return Err(OsError::new("zone_not_marked"));
        }
    }
    Ok(Prepared { sid, probe_copy })
}

fn std_handles() -> [HANDLE; 3] {
    // SAFETY: reads this process's standard handles; they stay owned by the process.
    unsafe {
        [
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        ]
    }
}

/// Steps 5–7: creates the checked probe and waits for it. Returns its exit code.
pub(crate) fn run(p: &Prepared, a: &LaunchArgs) -> Result<i32, OsError> {
    let env = std::env::vars_os().filter_map(|(key, value)| {
        let key = key.to_str()?.strip_prefix(CHILD_ENV_PREFIX)?;
        Some((key.to_owned(), value))
    });
    let environment = child_environment(&a.scratch, env)?;
    let job = Job::new()?;
    let exe = plain(&p.probe_copy);
    let program = wide(exe.as_os_str());
    let args: Vec<Vec<u16>> = a.probe[1..].iter().map(|s| wide(s)).collect();
    let line = winplan::command_line(&program, &args).map_err(OsError::new)?;
    let application = wide_z(exe.as_os_str())?;
    let cwd = PathBuf::from(std::env::var_os(CHILD_CWD).ok_or(OsError::new("child_cwd_missing"))?);
    let cwd = wide_z(plain(&cwd).as_os_str())?;
    let process = spawn::create(
        &p.sid,
        &job,
        &application,
        line,
        &cwd,
        std_handles(),
        Some(&environment),
    )?;
    // SAFETY: a process handle we own.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        job.terminate();
        return Err(super::ffi::last_error("wait_probe"));
    }
    let mut code = 0u32;
    // SAFETY: as above.
    let ok = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) };
    // Anything the command left running goes with the job.
    job.terminate();
    if ok == 0 {
        return Err(super::ffi::last_error("probe_exit_code"));
    }
    Ok(code as i32)
}

/// The launcher's entry point: the arguments after `MARKER VERSION win-launch`.
pub fn main_with(args: &[OsString]) -> i32 {
    let Some(a) = parse(args) else {
        return EXIT_USAGE;
    };
    // The profile, grants and probe copy stay for the run's other spawns; `revoke_run` removes
    // them when the run ends.
    match prepare(&a).and_then(|p| run(&p, &a)) {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "{DIAGNOSTIC_PREFIX}{} (0x{:08x})",
                err.op,
                err.code
            );
            EXIT_LAUNCH_FAILED
        }
    }
}
