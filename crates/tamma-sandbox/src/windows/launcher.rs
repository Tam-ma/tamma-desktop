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

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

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

/// Fails unless `path` is a real entry (never a link) of the expected kind.
fn check_real(path: &Path, dir: bool) -> Result<(), OsError> {
    let m = std::fs::symlink_metadata(path).map_err(OsError::from)?;
    if is_reparse(&m) {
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
    check_real(dir, true)
}

/// Holds the place of a missing deny-write path the container could otherwise create (a fresh
/// `.git`): an empty file the container can't change. An existing entry is kept; either way it
/// must not be a link.
fn placeholder(path: &Path) -> Result<(), OsError> {
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    check_real(path, false)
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
    let (run_root, scratch) =
        checked_targets(&a.state_root, &a.home, &a.run_root, &a.scratch).map_err(OsError::new)?;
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
        placeholder(&path)?;
        zones.push(path);
    }
    let plan = acl::Plan::new(&[&run_root, &scratch], &zones)?;
    let probe_copy = probe_copy(&me, &zone_dir)?;

    let sid = ContainerSid::open(&name, a.profile)?;
    // A root is marked after everything under it: marked means a complete grant.
    for root in [&run_root, &scratch] {
        if acl::our_aces(root, sid.psid())? != plan.expect(root, true)? {
            acl::apply(root, sid.psid(), &plan)?;
        }
    }
    // Zones are walked every time: git rewrites `.git`, and the walk is what keeps everything in
    // it denied. The walk skips links and hard-linked files, so a zone top it could not mark
    // fails closed.
    for z in &zones {
        acl::mark_zone(z, sid.psid(), &plan)?;
        let is_dir = std::fs::symlink_metadata(z)
            .map_err(OsError::from)?
            .is_dir();
        if acl::our_aces(z, sid.psid())? != plan.expect(z, is_dir)? {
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
    // Winsock needs `SystemRoot`: without it (the environment is cleared) or with a wrong one, the
    // probe's loopback check would fail for the wrong reason and pass. Always the OS's own value;
    // the probe and the command inherit this environment.
    let windows = windows_dir()?;
    std::env::set_var("SystemRoot", &windows);
    std::env::set_var("windir", &windows);
    let job = Job::new()?;
    let exe = plain(&p.probe_copy);
    let program = wide(exe.as_os_str());
    let args: Vec<Vec<u16>> = a.probe[1..].iter().map(|s| wide(s)).collect();
    let line = winplan::command_line(&program, &args).map_err(OsError::new)?;
    let application = wide_z(exe.as_os_str())?;
    let cwd = std::env::current_dir().map_err(OsError::from)?;
    let cwd = wide_z(plain(&cwd).as_os_str())?;
    let process = spawn::create(&p.sid, &job, &application, line, &cwd, std_handles())?;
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
    let p = match prepare(&a) {
        Ok(p) => p,
        Err(_) => return EXIT_LAUNCH_FAILED,
    };
    // The profile, grants and probe copy stay for the run's other spawns; `revoke_run` removes
    // them when the run ends.
    run(&p, &a).unwrap_or(EXIT_LAUNCH_FAILED)
}
