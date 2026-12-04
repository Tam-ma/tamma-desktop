//! Windows backend: an AppContainer with no capabilities, inside a kill-on-close Job Object.
//!
//! - **Isolation.** Each run gets its own AppContainer (`Tamma.Run.<run id>`, created with
//!   `CreateAppContainerProfile`) and every command starts with a `SECURITY_CAPABILITIES`
//!   process attribute carrying that SID and **no capabilities**: no `internetClient`, so no
//!   network, and AppContainers can't reach loopback either.
//! - **Job Object, always.** Each command runs in its own job, placed there at creation
//!   (`PROC_THREAD_ATTRIBUTE_JOB_LIST`), with kill-on-close and no breakaway: every child
//!   process stays in it and dies with it.
//! - **Files.** The container SID gets modify rights on the run folder and its scratch folder
//!   only, and only when both sit inside Tamma's worktrees root ([`acl`] has the exact grant).
//!   Toolchains in `C:\Program Files` are readable through Windows' own `ALL APPLICATION
//!   PACKAGES` ACE; nothing is granted anywhere else.
//! - **Checks.** [`WindowsBackend::self_test`] runs a probe at startup (write outside, read a
//!   canary, connect to loopback: all must fail, with positive controls so a probe that can't
//!   run never passes). Every spawn is created suspended and checked (`TokenIsAppContainer`,
//!   the expected container SID, zero capabilities, `IsProcessInJob`) before it is resumed.
//!   Only both together make a run [`Confinement::Verified`].
//! - **Fallback.** When the AppContainer can't run the toolchain, commands run with a
//!   restricted, low-integrity token in the same kind of job. Low integrity blocks writes
//!   outside the (Low-labelled) run and scratch folders but not reads or the network, so these
//!   runs are always [`UnverifiedReason::FallbackIsolation`].

#![allow(unsafe_code)]

mod acl;
mod ffi;
mod job;
mod probe;
mod sid;
mod spawn;
mod token;

#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

pub use acl::WalkStats;
pub use probe::{ProbeCheck, SelfTestReport};
pub use sid::ProfileMode;

use crate::winplan::{self, GrantGuard};
use crate::{Backend, Command, Confinement, Policy, SandboxError, SandboxRun, UnverifiedReason};
use ffi::{last_error, wide, wide_z};
use job::Job;
use sid::ContainerSid;

/// Which isolation the backend uses for new runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// AppContainer + Job Object. Verified when the self-test passed.
    AppContainer,
    /// Restricted low-integrity token + Job Object. Never verified.
    RestrictedLowIntegrity,
    /// Nothing works: commands run unconfined, outside this crate.
    None,
}

impl Isolation {
    pub fn code(self) -> &'static str {
        match self {
            Isolation::AppContainer => "appcontainer",
            Isolation::RestrictedLowIntegrity => "restricted_low_integrity",
            Isolation::None => "none",
        }
    }
}

/// Backend settings.
#[derive(Debug, Clone)]
pub struct BackendConfig {
    /// Folders inside which grants may land: Tamma's worktrees root (run worktrees and
    /// `scratch/<id>`). Grants land strictly inside, never on the root itself.
    pub allowed_roots: Vec<PathBuf>,
    /// Extra folders a grant may never cover (Tamma's data folder). The profile, `%APPDATA%`,
    /// `%LOCALAPPDATA%`, `%ProgramData%`, Program Files and Windows are always added.
    pub protected: Vec<PathBuf>,
    pub profile_mode: ProfileMode,
}

#[derive(Debug)]
struct State {
    isolation: Isolation,
    confinement: Confinement,
    report: Option<SelfTestReport>,
}

/// The Windows backend. Cheap to share; the self-test result lives inside.
#[derive(Debug)]
pub struct WindowsBackend {
    guard: GrantGuard,
    profile_mode: ProfileMode,
    state: Mutex<State>,
}

/// `std::fs::canonicalize` as a plain string when possible (long names, links resolved).
fn canonical_string(path: &Path) -> Option<String> {
    let canon = std::fs::canonicalize(path).ok()?;
    canon.to_str().map(str::to_string)
}

/// A canonical path in the plain `C:\...` form children understand: `\\?\` is dropped for
/// drive paths (`cmd.exe` refuses a `\\?\` working directory). Other paths are kept.
fn plain(path: &Path) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn root_string(path: &Path) -> Option<String> {
    canonical_string(path).or_else(|| path.to_str().map(str::to_string))
}

impl WindowsBackend {
    pub fn new(config: BackendConfig) -> Self {
        let mut protected: Vec<PathBuf> = config.protected.clone();
        for var in [
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "SystemRoot",
        ] {
            if let Some(v) = std::env::var_os(var) {
                protected.push(PathBuf::from(v));
            }
        }
        let allowed: Vec<String> = config
            .allowed_roots
            .iter()
            .filter_map(|p| canonical_string(p))
            .collect();
        let protected: Vec<String> = protected.iter().filter_map(|p| root_string(p)).collect();
        let guard = GrantGuard::new(
            allowed.iter().map(String::as_str),
            protected.iter().map(String::as_str),
        );
        WindowsBackend {
            guard,
            profile_mode: config.profile_mode,
            state: Mutex::new(State {
                isolation: Isolation::AppContainer,
                confinement: Confinement::Unverified(UnverifiedReason::NotSelfTested),
                report: None,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The isolation new runs get.
    pub fn isolation(&self) -> Isolation {
        self.state().isolation
    }

    /// The last self-test report.
    pub fn last_report(&self) -> Option<SelfTestReport> {
        self.state().report.clone()
    }

    /// Runs the startup self-test in a fresh folder under `probe_parent` (which must be inside
    /// an allowed root; Tamma passes its scratch root) and records the result. `tools` are the
    /// resolved toolchain programs (`node.exe`, `git.exe`) that must run inside the sandbox.
    pub fn self_test(&self, probe_parent: &Path, tools: &[PathBuf]) -> SelfTestReport {
        let report = probe::run(self, probe_parent, tools);
        let mut state = self.state();
        state.isolation = report.isolation;
        state.confinement = report.confinement;
        state.report = Some(report.clone());
        report
    }

    /// Canonicalizes a run folder and checks it against the grant guard.
    fn checked_dir(&self, dir: &Path) -> Result<PathBuf, SandboxError> {
        if !dir.is_dir() {
            return Err(SandboxError::Refused("grant_not_a_folder"));
        }
        let canon = std::fs::canonicalize(dir)?;
        let s = canon
            .to_str()
            .ok_or(SandboxError::Refused("grant_path_not_utf8"))?;
        self.guard.check(s).map_err(SandboxError::Refused)?;
        Ok(canon)
    }

    fn prepare_named(
        &self,
        name: &str,
        policy: &Policy,
        isolation: Isolation,
        confinement: Confinement,
    ) -> Result<WindowsRun, SandboxError> {
        let run_dir = self.checked_dir(&policy.run_dir)?;
        let scratch_dir = self.checked_dir(&policy.scratch_dir)?;
        for sub in SCRATCH_SUBDIRS {
            std::fs::create_dir_all(scratch_dir.join(sub))?;
        }
        let mut run = WindowsRun {
            isolation,
            confinement,
            container: None,
            token: None,
            run_dir,
            scratch_dir,
            jobs: Mutex::new(Vec::new()),
            done: false,
        };
        match isolation {
            Isolation::AppContainer => {
                let sid = ContainerSid::open(name, self.profile_mode)?;
                let grant = acl::Grant::Container(sid.psid());
                run.container = Some(sid);
                // On error `run` drops, which revokes whatever was granted.
                acl::apply(&run.scratch_dir, grant)?;
                acl::apply(&run.run_dir, grant)?;
            }
            Isolation::RestrictedLowIntegrity => {
                run.token = Some(token::restricted_low_token()?);
                acl::apply(&run.scratch_dir, acl::Grant::LowLabel)?;
                acl::apply(&run.run_dir, acl::Grant::LowLabel)?;
            }
            Isolation::None => {
                run.done = true;
                return Err(SandboxError::Unavailable);
            }
        }
        Ok(run)
    }

    /// Removes grants left behind by a run that never cleaned up (Tamma crashed): every ACE for
    /// the run's container SID and any Low label on the two folders, then the profile.
    pub fn revoke_leftovers(&self, run_id: &str, policy: &Policy) -> Result<(), SandboxError> {
        let name =
            winplan::container_name(winplan::RUN_PREFIX, run_id).map_err(SandboxError::Refused)?;
        let run_dir = self.checked_dir(&policy.run_dir)?;
        let scratch_dir = self.checked_dir(&policy.scratch_dir)?;
        let sid = ContainerSid::for_cleanup(&name, self.profile_mode)?;
        let mut first = None;
        for dir in [&run_dir, &scratch_dir] {
            for grant in [acl::Grant::Container(sid.psid()), acl::Grant::LowLabel] {
                if let Err(e) = acl::revoke(dir, grant) {
                    first.get_or_insert(e);
                }
            }
        }
        drop(sid);
        first.map_or(Ok(()), Err)
    }
}

impl Backend for WindowsBackend {
    type Run = WindowsRun;

    fn kind(&self) -> &'static str {
        match self.isolation() {
            Isolation::AppContainer => "windows-appcontainer",
            Isolation::RestrictedLowIntegrity => "windows-restricted-token",
            Isolation::None => "windows-none",
        }
    }

    fn confinement(&self) -> Confinement {
        let state = self.state();
        confinement_for(state.isolation, state.confinement)
    }

    fn prepare(&self, run_id: &str, policy: &Policy) -> Result<WindowsRun, SandboxError> {
        let name =
            winplan::container_name(winplan::RUN_PREFIX, run_id).map_err(SandboxError::Refused)?;
        let (isolation, confinement) = {
            let state = self.state();
            (
                state.isolation,
                confinement_for(state.isolation, state.confinement),
            )
        };
        self.prepare_named(&name, policy, isolation, confinement)
    }
}

/// Only an AppContainer run can carry the self-test's `Verified`.
fn confinement_for(isolation: Isolation, recorded: Confinement) -> Confinement {
    match isolation {
        Isolation::AppContainer => recorded,
        Isolation::RestrictedLowIntegrity => {
            Confinement::Unverified(UnverifiedReason::FallbackIsolation)
        }
        Isolation::None => Confinement::Unverified(UnverifiedReason::SelfTestFailed),
    }
}

/// Folders made inside the scratch folder for the location variables.
const SCRATCH_SUBDIRS: [&str; 4] = ["tmp", "home", "appdata", "localappdata"];

/// Variables copied from Tamma's own environment when the command does not set them: Windows
/// programs (Winsock among them) need these.
const SYSTEM_VARS: [&str; 9] = [
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "PATH",
];

/// One prepared run. Cleanup kills its jobs, removes its grants and its profile.
#[derive(Debug)]
pub struct WindowsRun {
    isolation: Isolation,
    confinement: Confinement,
    container: Option<ContainerSid>,
    token: Option<OwnedHandle>,
    run_dir: PathBuf,
    scratch_dir: PathBuf,
    jobs: Mutex<Vec<Weak<Job>>>,
    done: bool,
}

impl WindowsRun {
    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    fn location_env(&self) -> Vec<(Vec<u16>, Vec<u16>)> {
        let scratch = plain(&self.scratch_dir);
        let at = |sub: &str| wide(scratch.join(sub).as_os_str());
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        vec![
            (w("TEMP"), at("tmp")),
            (w("TMP"), at("tmp")),
            (w("HOME"), at("home")),
            (w("USERPROFILE"), at("home")),
            (w("APPDATA"), at("appdata")),
            (w("LOCALAPPDATA"), at("localappdata")),
            (w("XDG_CONFIG_HOME"), at("appdata")),
            (w("XDG_CACHE_HOME"), at("localappdata")),
        ]
    }

    fn environment(&self, command: &Command) -> Result<Vec<u16>, SandboxError> {
        let mut vars: Vec<(Vec<u16>, Vec<u16>)> = Vec::new();
        let given = |name: &str| {
            command
                .env
                .iter()
                .any(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name))
        };
        for name in SYSTEM_VARS {
            if given(name) {
                continue;
            }
            if let Some(value) = std::env::var_os(name) {
                vars.push((name.encode_utf16().collect(), wide(&value)));
            }
        }
        for (k, v) in &command.env {
            vars.push((wide(k), wide(v)));
        }
        winplan::environment_block(&vars, &self.location_env()).map_err(SandboxError::Refused)
    }

    fn cwd_allowed(&self, cwd: &Path) -> Result<PathBuf, SandboxError> {
        let canon = std::fs::canonicalize(cwd)?;
        let fold = |p: &Path| p.to_str().and_then(winplan::fold_path);
        let c = fold(&canon).ok_or(SandboxError::Refused("cwd_shape"))?;
        let inside = [&self.run_dir, &self.scratch_dir]
            .iter()
            .filter_map(|d| fold(d))
            .any(|d| winplan::is_within(&c, &d));
        if !inside {
            return Err(SandboxError::Refused("cwd_outside_run"));
        }
        Ok(plain(&canon))
    }

    fn finish(&mut self) -> Result<(), SandboxError> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        // Every process first: no grant is removed while a sandboxed process still runs.
        let jobs = std::mem::take(&mut *self.jobs.lock().unwrap_or_else(|p| p.into_inner()));
        for job in jobs.iter().filter_map(Weak::upgrade) {
            job.terminate();
        }
        let mut first = None;
        let grant = match (&self.container, self.isolation) {
            (Some(sid), _) => Some(acl::Grant::Container(sid.psid())),
            (None, Isolation::RestrictedLowIntegrity) => Some(acl::Grant::LowLabel),
            _ => None,
        };
        if let Some(grant) = grant {
            for dir in [&self.run_dir, &self.scratch_dir] {
                if let Err(e) = acl::revoke(dir, grant) {
                    first.get_or_insert(e);
                }
            }
        }
        // Frees the SID and deletes a registered profile.
        self.container = None;
        self.token = None;
        first.map_or(Ok(()), Err)
    }
}

impl SandboxRun for WindowsRun {
    type Child = WindowsChild;

    fn spawn(&self, command: &Command) -> Result<WindowsChild, SandboxError> {
        if self.done {
            return Err(SandboxError::Refused("run_cleaned_up"));
        }
        if !command.program.is_absolute() || !command.program.is_file() {
            return Err(SandboxError::Refused("program_not_absolute_file"));
        }
        let cwd = self.cwd_allowed(&command.cwd)?;
        let program = wide(command.program.as_os_str());
        let args: Vec<Vec<u16>> = command.args.iter().map(|a| wide(a)).collect();
        let line = winplan::command_line(&program, &args).map_err(SandboxError::Refused)?;
        let env = self.environment(command)?;
        let application = wide_z(command.program.as_os_str())?;
        let cwd_w = wide_z(cwd.as_os_str())?;

        let identity = match (&self.container, &self.token) {
            (Some(sid), _) => spawn::Identity::Container(sid),
            (None, Some(token)) => spawn::Identity::Token(token),
            (None, None) => return Err(SandboxError::Unavailable),
        };
        let job = Arc::new(Job::new()?);
        let created = spawn::create(identity, &job, &application, line, &env, &cwd_w)?;
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
            jobs.retain(|j| j.strong_count() > 0);
            jobs.push(Arc::downgrade(&job));
        }
        Ok(WindowsChild {
            process: created.process,
            pid: created.pid,
            job,
            stdout: Some(created.stdout),
            stderr: Some(created.stderr),
            confinement: self.confinement,
        })
    }

    fn cleanup(mut self) -> Result<(), SandboxError> {
        self.finish()
    }
}

impl Drop for WindowsRun {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// What a finished child left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The exit code, or `None` when the wait timed out and the job was killed.
    pub exit_code: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// A running sandboxed command. Dropping it closes its job, which kills the whole tree.
#[derive(Debug)]
pub struct WindowsChild {
    process: OwnedHandle,
    pid: u32,
    job: Arc<Job>,
    stdout: Option<File>,
    stderr: Option<File>,
    confinement: Confinement,
}

impl WindowsChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// `Verified` only when the backend's self-test passed and this child passed its check.
    pub fn confinement(&self) -> Confinement {
        self.confinement
    }

    pub fn take_stdout(&mut self) -> Option<File> {
        self.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<File> {
        self.stderr.take()
    }

    /// Kills the command and everything it started.
    pub fn kill(&self) {
        self.job.terminate();
    }

    /// Waits up to `timeout` for the main process. `Ok(None)` when it is still running.
    pub fn wait_timeout(&self, timeout: Duration) -> Result<Option<u32>, SandboxError> {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: a process handle we own.
        let waited = unsafe { WaitForSingleObject(self.process.as_raw_handle(), ms) };
        if waited == WAIT_TIMEOUT {
            return Ok(None);
        }
        if waited != WAIT_OBJECT_0 {
            return Err(last_error("wait_process"));
        }
        let mut code = 0u32;
        // SAFETY: as above.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } == 0 {
            return Err(last_error("exit_code"));
        }
        Ok(Some(code))
    }

    /// Reads both pipes while waiting up to `timeout`; then kills whatever is left in the job
    /// (so a grandchild holding a pipe can't hang the read).
    pub fn wait_with_output(mut self, timeout: Duration) -> Result<Output, SandboxError> {
        fn reader(file: Option<File>) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut out = Vec::new();
                if let Some(mut f) = file {
                    let _ = f.read_to_end(&mut out);
                }
                out
            })
        }
        let out = reader(self.stdout.take());
        let err = reader(self.stderr.take());
        let exit_code = self.wait_timeout(timeout)?;
        self.job.terminate();
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        Ok(Output {
            exit_code,
            stdout,
            stderr,
        })
    }
}

/// `%SystemRoot%\System32`, from `GetSystemDirectoryW` (never from `PATH`).
pub(crate) fn system_dir() -> Result<PathBuf, SandboxError> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = vec![0u16; 520];
    // SAFETY: the buffer holds `len` UTF-16 units.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(last_error("system_dir"));
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len])))
}

/// For the probe: `OsStr` arguments from plain strings.
pub(crate) fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(|a| OsStr::new(a).to_os_string()).collect()
}
