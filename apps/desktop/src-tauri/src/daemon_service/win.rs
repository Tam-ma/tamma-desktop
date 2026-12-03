//! Windows: identifying the background service by process handle and, as a last resort, ending
//! it through that same handle.
//!
//! Every check reads the process through one handle, opened once: a handle keeps the process
//! object (and so its pid) reserved until it is closed, so nothing can be checked on one process
//! and then terminated on another that reused its pid. Typed Win32 APIs only:
//! `QueryFullProcessImageNameW` for the image, `NtQueryInformationProcess`
//! (`ProcessCommandLineInformation`) and `CommandLineToArgvW` for the command line,
//! `GetProcessTimes` for the creation time, a Toolhelp snapshot for the parent pid.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_INVALID_PARAMETER, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE, UNICODE_STRING, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

use super::{launched_by_desktop_for, parent_gone, ParentFacts};

/// Exit code given to a service that had to be terminated.
const TERMINATED: u32 = 1;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
/// No command line is anywhere near this long (Windows caps it at 32 767 UTF-16 units).
const MAX_COMMAND_LINE_BYTES: usize = 1 << 20;

/// A kernel handle owned by this value alone, closed on drop.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// Takes ownership of `handle`; `None` (and nothing to close) when it is not a handle.
    fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(OwnedHandle(handle))
        }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: a valid handle owned by this value alone.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

// SAFETY: a kernel handle is a reference to a kernel object; every call made on one here
// (`GetProcessTimes`, `QueryFullProcessImageNameW`, `NtQueryInformationProcess`,
// `WaitForSingleObject`, `TerminateProcess`, the snapshot walk, `CloseHandle`) is safe from any
// thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; none of them mutate Rust-visible state.
unsafe impl Sync for OwnedHandle {}

/// An open process handle.
pub(crate) struct Process {
    handle: OwnedHandle,
    pid: u32,
}

/// What opening a pid found.
pub(crate) enum Opened {
    Process(Process),
    /// No process has that pid.
    NoSuchProcess,
    /// It exists but cannot be opened (another user's, protected, …).
    Unknown,
}

impl Process {
    pub(crate) fn open(pid: u32, access: u32) -> Opened {
        if pid == 0 {
            return Opened::NoSuchProcess;
        }
        // SAFETY: `OpenProcess` takes no pointers and returns a handle or NULL.
        let raw = unsafe { OpenProcess(access, 0, pid) };
        // Read at once, before any other call can overwrite it.
        // SAFETY: reads this thread's last error.
        let error = unsafe { GetLastError() };
        match OwnedHandle::new(raw) {
            Some(handle) => Opened::Process(Process { handle, pid }),
            None if error == ERROR_INVALID_PARAMETER => Opened::NoSuchProcess,
            None => Opened::Unknown,
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// Creation time (100 ns ticks since 1601-01-01 UTC).
    pub(crate) fn created(&self) -> Option<u64> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: valid process handle; four valid writable `FILETIME`s.
        let ok = unsafe {
            GetProcessTimes(
                self.handle.0,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        (ok != 0)
            .then(|| (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    /// The executable's full path.
    pub(crate) fn image(&self) -> Option<PathBuf> {
        let mut buf = vec![0u16; 32_768];
        let mut len = u32::try_from(buf.len()).ok()?;
        // SAFETY: valid process handle; `buf` is writable for `len` UTF-16 units and `len` is a
        // valid in/out pointer.
        let ok = unsafe {
            QueryFullProcessImageNameW(
                self.handle.0,
                PROCESS_NAME_WIN32,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        if ok == 0 {
            return None;
        }
        buf.truncate(usize::try_from(len).ok()?);
        Some(PathBuf::from(OsString::from_wide(&buf)))
    }

    /// The process's arguments, as the C runtime would split its command line (`argv[0]`
    /// included).
    pub(crate) fn args(&self) -> Option<Vec<OsString>> {
        // u64 storage keeps the `UNICODE_STRING` header aligned.
        let mut buf = vec![0u64; 512];
        loop {
            let bytes = u32::try_from(buf.len() * 8).ok()?;
            let mut needed = 0u32;
            // SAFETY: valid process handle; `buf` is writable for `bytes` bytes and `needed` is a
            // valid writable `u32`.
            let status = unsafe {
                NtQueryInformationProcess(
                    self.handle.0,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr().cast(),
                    bytes,
                    &mut needed,
                )
            };
            match status {
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL => {
                    let needed = usize::try_from(needed).ok()?;
                    if needed <= buf.len() * 8 || needed > MAX_COMMAND_LINE_BYTES {
                        return None;
                    }
                    buf = vec![0u64; needed.div_ceil(8)];
                }
                s if s < 0 => return None,
                _ => break,
            }
        }
        // SAFETY: on success the buffer starts with a `UNICODE_STRING`; `buf` is 8-byte aligned
        // and larger than the header.
        let header: UNICODE_STRING = unsafe { std::ptr::read(buf.as_ptr().cast()) };
        let start = buf.as_ptr() as usize;
        let end = start + buf.len() * 8;
        let text = header.Buffer as usize;
        let len = usize::from(header.Length);
        // The text must lie inside `buf` (where the kernel writes it); anything else is refused.
        if header.Buffer.is_null()
            || text < start
            || text.checked_add(len).filter(|&e| e <= end).is_none()
            || len & 1 != 0
            || text & 1 != 0
        {
            return None;
        }
        // SAFETY: bounds and alignment checked above; `buf` outlives the slice.
        let wide = unsafe { std::slice::from_raw_parts(header.Buffer.cast_const(), len / 2) };
        split_command_line(wide)
    }

    /// Whether the process has exited (its handle is signaled).
    pub(crate) fn exited(&self) -> bool {
        // SAFETY: valid handle opened with `SYNCHRONIZE`; a zero timeout only polls.
        unsafe { WaitForSingleObject(self.handle.0, 0) == WAIT_OBJECT_0 }
    }

    /// Waits up to `timeout` for the process to exit.
    pub(crate) fn wait_exit(&self, timeout: Duration) -> bool {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: valid handle opened with `SYNCHRONIZE`.
        let r = unsafe { WaitForSingleObject(self.handle.0, ms) };
        r == WAIT_OBJECT_0 || (r != WAIT_TIMEOUT && self.exited())
    }

    fn terminate(&self) -> bool {
        // SAFETY: valid handle opened with `PROCESS_TERMINATE`; terminates exactly the process
        // this handle refers to, whatever has happened to its pid since.
        unsafe { TerminateProcess(self.handle.0, TERMINATED) != 0 }
    }
}

/// `CommandLineToArgvW` over `wide` (no terminator).
fn split_command_line(wide: &[u16]) -> Option<Vec<OsString>> {
    if wide.is_empty() {
        return Some(Vec::new());
    }
    let mut line = wide.to_vec();
    line.push(0);
    let mut count = 0i32;
    // SAFETY: `line` is NUL-terminated; `count` is a valid writable `i32`.
    let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if argv.is_null() {
        return None;
    }
    let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for i in 0..usize::try_from(count).unwrap_or(0) {
        // SAFETY: `argv` holds `count` valid NUL-terminated wide strings.
        let arg = unsafe { *argv.add(i) };
        let mut n = 0;
        // SAFETY: as above; stops at the terminator.
        while unsafe { *arg.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `arg` is valid for `n` units.
        out.push(OsString::from_wide(unsafe {
            std::slice::from_raw_parts(arg, n)
        }));
    }
    // SAFETY: `argv` was allocated by `CommandLineToArgvW`, to be released with `LocalFree`.
    unsafe {
        LocalFree(argv.cast());
    }
    Some(out)
}

/// The parent pid Windows recorded for `pid` (it never changes, even once the parent exits).
pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    // A snapshot can fail transiently while processes come and go.
    (0..5).find_map(|_| snapshot_parent(pid))
}

fn snapshot_parent(pid: u32) -> Option<u32> {
    // SAFETY: takes no pointers; returns a snapshot handle or `INVALID_HANDLE_VALUE`.
    let snap = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).ok()?,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: live snapshot handle; `entry.dwSize` is initialized.
    let mut ok = unsafe { Process32FirstW(snap.0, &mut entry) };
    while ok != 0 {
        if entry.th32ProcessID == pid {
            return Some(entry.th32ParentProcessID);
        }
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.0, &mut entry) };
    }
    None
}

/// The service `status` names, held open by handle, once it is verifiably the `tammad` Desktop
/// launched for `root`. Fixed at open: its pid, creation time and image.
pub(crate) struct ServiceProcess {
    process: Process,
    created: u64,
    image: PathBuf,
}

impl ServiceProcess {
    pub(crate) fn pid(&self) -> u32 {
        self.process.pid()
    }
}

/// Access for identifying a service only.
pub(crate) const QUERY: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
/// Access for identifying a service and, if it will not stop, ending it.
pub(crate) const QUERY_AND_TERMINATE: u32 = QUERY | PROCESS_TERMINATE;

/// Whether `image` is a `tammad` executable in one of `app_dirs` (the installed app's folder).
fn our_tammad(image: &Path, app_dirs: &[PathBuf]) -> bool {
    let named = image
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(super::is_tammad_executable);
    let Some(dir) = image.parent().and_then(|d| std::fs::canonicalize(d).ok()) else {
        return false;
    };
    named && app_dirs.contains(&dir)
}

/// Opens the service that `status` (`daemon.status`) names and checks, through that one
/// handle, that it is the background service Desktop launched for `root`:
///
/// * it holds `root`'s lock and is the pid published in `root`'s `daemon.pid` (only the lock
///   holder writes it), and its own state root is `root`;
/// * its image is a `tammad` executable in the installed app's folder (`app_dirs`);
/// * its command line is a Desktop launch for `root` (`--desktop-child`, `--home <root>`).
///
/// `None` whenever any of it cannot be read or does not hold: such a service is never touched.
pub(crate) fn open_service(
    root: &Path,
    status: &Value,
    app_dirs: &[PathBuf],
    access: u32,
) -> Option<ServiceProcess> {
    let pid = u32::try_from(status["pid"].as_u64()?).ok()?;
    let Opened::Process(process) = Process::open(pid, access) else {
        return None;
    };
    // From here on `pid` cannot be reused while we look: the handle pins this process.
    let created = process.created()?;
    let image = process.image()?;
    if process.exited() || !our_tammad(&image, app_dirs) {
        return None;
    }
    let canonical = std::fs::canonicalize(root).ok()?;
    let args = process.args()?;
    if !launched_by_desktop_for(args.get(1..)?, &canonical) {
        return None;
    }
    if !holds_home(root, &canonical, status, pid) {
        return None;
    }
    Some(ServiceProcess {
        process,
        created,
        image,
    })
}

/// `pid` is the service on `root` right now: the lock is held, `daemon.pid` names `pid`, and
/// `status` (its own report) serves `root`.
fn holds_home(root: &Path, canonical: &Path, status: &Value, pid: u32) -> bool {
    if super::lock_released(root) {
        return false;
    }
    let Some(published) = std::fs::read(root.join("daemon.pid"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    else {
        return false;
    };
    super::published_service_pid(canonical, status, &published) == Some(pid)
}

/// Whether the app that launched `service` is gone. Windows never re-parents a process, so its
/// recorded parent pid stays the app's: the app is gone when no process has that pid, when the
/// one that has it was created after the service (the pid was reused), or when it has exited.
/// An app that cannot be looked at counts as alive.
pub(crate) fn app_gone(service: &ServiceProcess) -> bool {
    let Some(ppid) = parent_pid(service.pid()) else {
        return false;
    };
    let facts = match Process::open(ppid, QUERY) {
        Opened::NoSuchProcess => ParentFacts::NoSuchProcess,
        Opened::Unknown => ParentFacts::Unknown,
        Opened::Process(parent) => match parent.created() {
            Some(created) => ParentFacts::Process {
                created,
                exited: parent.exited(),
                tamma_app: parent
                    .image()
                    .and_then(|i| Some(super::is_tamma_app(i.file_name()?.to_str()?))),
                is_self: ppid == std::process::id(),
            },
            None => ParentFacts::Unknown,
        },
    };
    parent_gone(facts, service.created)
}

/// Ends `service` if it is still, on the handle it was opened with, the process identified then
/// (same creation time and image) and still the holder of `root`. Returns once it has exited
/// (true) or `wait` has passed (false). The pid cannot have been reused in between: the handle
/// has reserved it since the service was identified.
pub(crate) fn terminate(
    root: &Path,
    service: &ServiceProcess,
    status: &Value,
    wait: Duration,
) -> bool {
    let process = &service.process;
    if process.exited() {
        return true;
    }
    if process.created() != Some(service.created)
        || process.image().as_deref() != Some(service.image.as_path())
    {
        return false;
    }
    let Ok(canonical) = std::fs::canonicalize(root) else {
        return false;
    };
    if !holds_home(root, &canonical, status, process.pid()) {
        // It no longer holds this home: either it is gone already, or something else is.
        return super::lock_released(root);
    }
    eprintln!("Tamma: the previous background service did not stop; ending it");
    process.terminate() && process.wait_exit(wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_command_line_as_the_c_runtime_does() {
        let line: Vec<u16> = r#""C:\Program Files\Tamma\tammad.exe" run --desktop-child --home "C:\Users\dev\.tamma""#
            .encode_utf16()
            .collect();
        let args = split_command_line(&line).unwrap();
        assert_eq!(
            args,
            [
                r"C:\Program Files\Tamma\tammad.exe",
                "run",
                "--desktop-child",
                "--home",
                r"C:\Users\dev\.tamma"
            ]
            .map(OsString::from)
        );
        assert_eq!(split_command_line(&[]), Some(Vec::new()));
    }

    #[test]
    fn reads_this_process_through_its_handle() {
        let Opened::Process(me) = Process::open(std::process::id(), QUERY) else {
            panic!("cannot open this process");
        };
        assert!(!me.exited());
        assert!(me.created().is_some());
        assert_eq!(
            me.image().map(|p| std::fs::canonicalize(p).unwrap()),
            Some(std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap())
        );
        let args = me.args().unwrap();
        let ours: Vec<OsString> = std::env::args_os().collect();
        assert_eq!(args.get(1..), ours.get(1..));
        assert!(parent_pid(std::process::id()).is_some());
    }
}

/// Against real processes. A stand-in for a service is this test binary itself, linked or copied
/// as `tammad.exe` into a stand-in app folder and re-run as [`fake_service`] with a service's
/// command line: like a pre-fix service, it holds the lock, publishes its pid and never answers.
#[cfg(test)]
mod process_tests {
    use super::super::{stale_service, StaleService};
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    const HOME_ENV: &str = "TAMMA_FAKE_SERVICE_HOME";
    const MODE_ENV: &str = "TAMMA_FAKE_SERVICE_MODE";

    /// Run by the tests below in a child process; does nothing as an ordinary test.
    // As a launcher it exits without waiting for the service it starts: that is the point.
    #[allow(clippy::zombie_processes)]
    #[test]
    fn fake_service() {
        let Some(home) = std::env::var_os(HOME_ENV).map(PathBuf::from) else {
            return;
        };
        if std::env::var(MODE_ENV).as_deref() == Ok("launcher") {
            // Starts the service as its app would, then exits at once: the app is gone.
            Command::new(std::env::current_exe().unwrap())
                .args(std::env::args_os().skip(1))
                .env(MODE_ENV, "service")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            return;
        }
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.join("daemon.lock"))
            .unwrap();
        #[allow(clippy::incompatible_msrv)]
        lock.try_lock().unwrap();
        let tmp = home.join("daemon.pid.tmp");
        let published = serde_json::json!({"pid": std::process::id(), "version": "0.1.21"});
        std::fs::write(&tmp, published.to_string()).unwrap();
        std::fs::rename(&tmp, home.join("daemon.pid")).unwrap();
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    struct Fixture {
        home: tempfile::TempDir,
        root: PathBuf,
        app: tempfile::TempDir,
        exe: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let me = std::env::current_exe().unwrap();
            // Next to the build output, so a hard link (no copy) usually works.
            let app = tempfile::Builder::new()
                .prefix("fake-app")
                .tempdir_in(me.parent().unwrap().parent().unwrap())
                .unwrap();
            let exe = app.path().join("tammad.exe");
            if std::fs::hard_link(&me, &exe).is_err() {
                std::fs::copy(&me, &exe).unwrap();
            }
            let home = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(home.path()).unwrap();
            Fixture {
                home,
                root,
                app,
                exe,
            }
        }

        fn app_dirs(&self) -> Vec<PathBuf> {
            vec![std::fs::canonicalize(self.app.path()).unwrap()]
        }

        /// Starts a fake service for this home and returns its pid once it holds the lock.
        /// `desktop_child`: launched as Desktop launches it. `orphaned`: through a launcher that
        /// exits at once (otherwise this test process, alive, is its parent).
        fn start(&self, desktop_child: bool, orphaned: bool) -> Ended {
            let helper = module_path!()
                .split_once("::")
                .map_or(module_path!(), |(_, m)| m);
            let mut cmd = Command::new(&self.exe);
            cmd.arg(format!("{helper}::fake_service")).args([
                "--exact",
                "--nocapture",
                "--test-threads=1",
                "--",
                "run",
            ]);
            if desktop_child {
                cmd.args(["--desktop-child", "--user-session-stdin"]);
            }
            cmd.arg("--home")
                .arg(self.home.path())
                .env(HOME_ENV, self.home.path())
                .env(MODE_ENV, if orphaned { "launcher" } else { "service" })
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = cmd.spawn().unwrap();
            // The launcher exits at once; a service started directly is this test's child, ended
            // (and waited for) by `Ended`.
            let mut child = if orphaned {
                assert!(child.wait().unwrap().success(), "the launcher ran");
                None
            } else {
                Some(child)
            };
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let pid = std::fs::read(self.home.path().join("daemon.pid"))
                    .ok()
                    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                    .and_then(|v| v["pid"].as_u64())
                    .and_then(|p| u32::try_from(p).ok());
                if let Some(pid) = pid.filter(|_| !super::super::lock_released(self.home.path())) {
                    let Opened::Process(process) = Process::open(pid, QUERY_AND_TERMINATE) else {
                        panic!("cannot open the fake service");
                    };
                    return Ended(process, child);
                }
                if Instant::now() >= deadline {
                    if let Some(child) = &mut child {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    panic!("the fake service never started");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// What an older service reports in `daemon.status` (no `desktop_child` field).
        fn status(&self, pid: u32) -> Value {
            serde_json::json!({
                "pid": pid,
                "instance_id": "older",
                "version": "0.1.21",
                "state_root": self.root,
            })
        }

        fn lock_released_within(&self, within: Duration) -> bool {
            let deadline = Instant::now() + within;
            while !super::super::lock_released(self.home.path()) {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            true
        }
    }

    /// A fake service, held by handle; ended when the test ends, passed or failed (through the
    /// handle, so never another process that reused its pid).
    struct Ended(Process, Option<std::process::Child>);

    impl Ended {
        fn pid(&self) -> u32 {
            self.0.pid()
        }

        fn running(&self) -> bool {
            !self.0.exited()
        }
    }

    impl Drop for Ended {
        fn drop(&mut self) {
            if self.running() {
                self.0.terminate();
                self.0.wait_exit(Duration::from_secs(10));
            }
            if let Some(child) = &mut self.1 {
                let _ = child.wait();
            }
        }
    }

    /// The owner's case: a pre-fix service Desktop launched, whose app is gone, that never
    /// answers `daemon.shutdown`. It is identified, judged stale, and ended through its handle
    /// only while that handle still shows the process identified; then the lock is free.
    #[test]
    fn an_orphaned_pre_fix_service_is_identified_and_ended() {
        let f = Fixture::new();
        let fake = f.start(true, true);
        let status = f.status(fake.pid());
        let service = open_service(f.home.path(), &status, &f.app_dirs(), QUERY_AND_TERMINATE)
            .expect("this home's Desktop service");
        assert!(app_gone(&service), "its app exited");
        assert_eq!(
            stale_service(&status, false, true, true, "0.1.24", None),
            Some(StaleService::OtherVersion)
        );

        // Never another process: a record that does not match what the held handle shows
        // (another creation time, as a recycled pid would have, or another image) is refused.
        for (created, image) in [
            (service.created + 1, service.image.clone()),
            (
                service.created,
                PathBuf::from(r"C:\Windows\System32\notepad.exe"),
            ),
        ] {
            let Opened::Process(process) = Process::open(fake.pid(), QUERY_AND_TERMINATE) else {
                panic!("reopen");
            };
            let other = ServiceProcess {
                process,
                created,
                image,
            };
            assert!(!terminate(
                f.home.path(),
                &other,
                &status,
                Duration::from_secs(1)
            ));
            assert!(fake.running());
        }
        // Nor once `daemon.pid` names another process (it is no longer this home's holder).
        let published = std::fs::read(f.home.path().join("daemon.pid")).unwrap();
        std::fs::write(f.home.path().join("daemon.pid"), r#"{"pid": 4}"#).unwrap();
        assert!(!terminate(
            f.home.path(),
            &service,
            &status,
            Duration::from_secs(1)
        ));
        assert!(fake.running());
        std::fs::write(f.home.path().join("daemon.pid"), published).unwrap();

        // What `retire` does once the drain times out: ends it through the held handle and waits
        // for the lock, within the attach budget.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let deadline = tokio::time::Instant::now() + super::super::ATTACH_BUDGET;
        assert!(runtime.block_on(super::super::force_stop(
            f.home.path(),
            service,
            &status,
            deadline
        )));
        assert!(!fake.running());
        assert!(f.lock_released_within(Duration::from_secs(1)));
    }

    /// A service started on the command line is never identified as Desktop's, even with its
    /// launcher gone.
    #[test]
    fn a_command_line_service_is_never_touched() {
        let f = Fixture::new();
        let fake = f.start(false, true);
        let status = f.status(fake.pid());
        assert!(open_service(f.home.path(), &status, &f.app_dirs(), QUERY_AND_TERMINATE).is_none());
        assert!(fake.running());
    }

    /// A Desktop service whose app is still running is kept; nor is a service for another home
    /// or from another folder ever identified.
    #[test]
    fn a_service_whose_app_still_runs_is_kept() {
        let f = Fixture::new();
        let fake = f.start(true, false);
        let status = f.status(fake.pid());
        let service = open_service(f.home.path(), &status, &f.app_dirs(), QUERY)
            .expect("this home's Desktop service");
        assert!(
            !app_gone(&service),
            "this test process launched it and still runs"
        );

        let elsewhere = tempfile::tempdir().unwrap();
        let other_home = elsewhere.path().join("home");
        std::fs::create_dir_all(&other_home).unwrap();
        assert!(open_service(&other_home, &status, &f.app_dirs(), QUERY).is_none());
        let mut other_root = status.clone();
        other_root["state_root"] = serde_json::json!(std::fs::canonicalize(&other_home).unwrap());
        assert!(open_service(f.home.path(), &other_root, &f.app_dirs(), QUERY).is_none());
        let other_folder = vec![std::fs::canonicalize(elsewhere.path()).unwrap()];
        assert!(open_service(f.home.path(), &status, &other_folder, QUERY).is_none());
        assert!(fake.running());
    }
}
