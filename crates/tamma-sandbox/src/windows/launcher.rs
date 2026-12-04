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

use super::ffi::{wide, wide_z, OsError};
use super::job::Job;
use super::sid::{ContainerSid, ProfileMode};
use super::{acl, checked_targets, plain, run_container_name, spawn, PROBE_ZONE};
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

/// A real folder (not a link) at `dir`, created if missing.
fn real_dir(dir: &Path) -> Result<(), OsError> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
            use std::os::windows::fs::MetadataExt;
            const REPARSE: u32 = 0x400;
            if m.file_attributes() & REPARSE != 0 {
                return Err(OsError::new("zone_is_link"));
            }
            Ok(())
        }
        Ok(_) => Err(OsError::new("zone_not_a_folder")),
        Err(_) => std::fs::create_dir(dir).map_err(OsError::from),
    }
}

/// Everything the launcher prepared for one spawn.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub sid: ContainerSid,
    pub scratch: PathBuf,
    /// The probe's copy, in the write-denied zone inside scratch.
    pub probe_copy: PathBuf,
}

impl Prepared {
    /// Deletes this spawn's probe copy, and older copies no longer running.
    pub(crate) fn tidy(&self) {
        let _ = std::fs::remove_file(&self.probe_copy);
        if let Ok(entries) = std::fs::read_dir(self.scratch.join(PROBE_ZONE)) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("probe-") {
                    // Fails for copies still running, which is what we want.
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

/// Steps 1–4: guard, container, grants (with deny zones), probe copy.
pub(crate) fn prepare(a: &LaunchArgs) -> Result<Prepared, OsError> {
    let (run_root, scratch) =
        checked_targets(&a.state_root, &a.home, &a.run_root, &a.scratch).map_err(OsError::new)?;
    let me = std::env::current_exe().map_err(OsError::from)?;
    if !same_file(Path::new(&a.probe[0]), &me) {
        return Err(OsError::new("probe_not_self"));
    }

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
        let Some(name) = d.file_name() else {
            return Err(OsError::new("deny_write_shape"));
        };
        let path = parent.join(name);
        if std::fs::symlink_metadata(&path).is_err() {
            // A missing path the container could create (a fresh `.git`): hold its place with an
            // empty file the container can't change.
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(OsError::from)?;
        }
        zones.push(path);
    }
    let folded_zones: Vec<String> = zones
        .iter()
        .filter_map(|z| z.to_str().and_then(winplan::fold_path))
        .collect();
    if folded_zones.len() != zones.len() {
        return Err(OsError::new("zone_shape"));
    }

    let sid = ContainerSid::open(&run_container_name(&run_root)?, a.profile)?;
    let root_wanted = acl::wanted(false, true);
    for root in [&run_root, &scratch] {
        if acl::our_aces(root, sid.psid())? != root_wanted {
            acl::apply(root, sid.psid(), &folded_zones)?;
        }
    }
    // A zone replaced since the last grant (git rewrites `.git`) gets its deny again.
    for z in &zones {
        let meta = std::fs::symlink_metadata(z).map_err(OsError::from)?;
        let want = acl::wanted(true, meta.is_dir());
        if acl::our_aces(z, sid.psid())? != want {
            acl::apply(z, sid.psid(), &folded_zones)?;
            // The walk skips links and hard-linked files: a zone it could not mark fails closed.
            if acl::our_aces(z, sid.psid())? != want {
                return Err(OsError::new("zone_not_marked"));
            }
        }
    }

    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| OsError::new("getrandom"))?;
    let probe_copy = zone_dir.join(format!("probe-{}.exe", hex::encode(nonce)));
    let mut src = std::fs::File::open(&me).map_err(OsError::from)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_copy)
        .map_err(OsError::from)?;
    std::io::copy(&mut src, &mut dst).map_err(OsError::from)?;
    dst.flush().map_err(OsError::from)?;
    drop(dst);
    Ok(Prepared {
        sid,
        scratch,
        probe_copy,
    })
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
    // Winsock needs `SystemRoot`; without it the probe's loopback check would fail for the wrong
    // reason and pass. The probe and the command inherit this environment.
    if std::env::var_os("SystemRoot").is_none() {
        if let Some(windir) = std::env::var_os("windir") {
            std::env::set_var("SystemRoot", windir);
        } else {
            return Err(OsError::new("no_system_root"));
        }
    }
    let job = Job::new()?;
    let program = wide(p.probe_copy.as_os_str());
    let args: Vec<Vec<u16>> = a.probe[1..].iter().map(|s| wide(s)).collect();
    let line = winplan::command_line(&program, &args).map_err(OsError::new)?;
    let application = wide_z(p.probe_copy.as_os_str())?;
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
    let code = run(&p, &a).unwrap_or(EXIT_LAUNCH_FAILED);
    p.tidy();
    // Dropping the SID deletes a registered profile: the next spawn creates it again (same SID,
    // same grants), so no profile outlives its commands.
    drop(p);
    code
}
