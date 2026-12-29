//! Process-tree lifecycle management for spawned AI harness CLIs.
//!
//! - **Unix:** Each harness starts in its own process group (`process_group(0)`). Callers can
//!   snapshot live `ppid` descendants (including `setsid()` children) right when cancellation is
//!   requested, before the harness exits. Explicit stop (`kill_tree`) keeps the leader unreaped
//!   while signaling the process group and any identity-verified `(pid, lstart)` descendants with
//!   `SIGTERM` → `SIGKILL`, then reaps the leader and reports any PIDs that could not be ended.
//! - **Windows:** Each harness starts suspended (`CREATE_SUSPENDED`), is assigned to an anonymous
//!   Win32 Job Object without `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and without breakaway flags,
//!   and is then resumed — eliminating any spawn-to-assignment race. Explicit stop calls
//!   `TerminateJobObject`, ending the full process tree even when intermediate parents have exited.
//! - **Normal turn completion:** Dropping [`ManagedChild`] without calling [`ManagedChild::kill_tree`]
//!   never signals the group or terminates the job, so long-lived processes intended to stay running
//!   (such as a project dev server) survive a normal turn end.
#![allow(unsafe_code)]

use std::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use std::time::{Duration, Instant};

use tamma_core::process::Cmd;

/// Configures `cmd` before spawning so explicit stop can terminate its entire process tree.
///
/// Pass `create_no_window = true` when the caller wants `CREATE_NO_WINDOW` on Windows (combined
/// with `CREATE_SUSPENDED` so the child cannot spawn descendants before Job Object assignment).
pub fn configure_command(cmd: &mut Cmd, create_no_window: bool) {
    #[cfg(unix)]
    {
        let _ = create_no_window;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        let mut flags = win_job::CREATE_SUSPENDED;
        if create_no_window {
            flags |= crate::detect::WINDOWS_CREATE_NO_WINDOW;
        }
        cmd.creation_flags(flags);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (cmd, create_no_window);
    }
}

/// A spawned AI harness process paired with its OS process-tree handle.
pub struct ManagedChild {
    child: Child,
    reaped: bool,
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(unix)]
    tracked_descendants: std::collections::HashMap<i32, String>,
    #[cfg(windows)]
    job: Option<win_job::Job>,
}

impl std::fmt::Debug for ManagedChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedChild")
            .field("pid", &self.child.id())
            .field("reaped", &self.reaped)
            .finish_non_exhaustive()
    }
}

impl ManagedChild {
    /// Wraps a newly spawned child whose command was prepared with [`configure_command`].
    pub fn new(child: Child) -> Self {
        #[cfg(unix)]
        let pgid = {
            let me = nix::unistd::getpgrp().as_raw();
            i32::try_from(child.id()).ok().filter(|&p| p > 1 && p != me)
        };
        #[cfg(windows)]
        let job = {
            let assigned = match win_job::Job::new() {
                Ok(job) => match job.assign(&child) {
                    Ok(()) => Some(job),
                    Err(err) => {
                        tracing::warn!(pid = child.id(), error = %err, "failed to assign harness child to Job Object");
                        None
                    }
                },
                Err(err) => {
                    tracing::warn!(pid = child.id(), error = %err, "failed to create Job Object for harness child");
                    None
                }
            };
            // Always resume the primary thread started with `CREATE_SUSPENDED`.
            if let Err(err) = win_job::resume_process_threads(child.id()) {
                tracing::warn!(pid = child.id(), error = %err, "failed to resume suspended harness child");
            }
            assigned
        };
        Self {
            child,
            reaped: false,
            #[cfg(unix)]
            pgid,
            #[cfg(unix)]
            tracked_descendants: std::collections::HashMap::new(),
            #[cfg(windows)]
            job,
        }
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Captures live descendants (including `setsid()` children) while the harness is still alive,
    /// e.g. right when cancellation is requested before sending a protocol interrupt frame.
    pub fn snapshot_descendants(&mut self) {
        #[cfg(unix)]
        {
            if self.reaped {
                return;
            }
            if let Ok(leader) = i32::try_from(self.child.id()) {
                unix_tree::snapshot_into(leader, self.pgid, &mut self.tracked_descendants);
            }
        }
    }

    /// Waits up to `timeout` for the direct child process to exit cleanly.
    pub fn wait_for(&mut self, timeout: Duration) -> bool {
        if self.reaped {
            return true;
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    self.reaped = true;
                    return true;
                }
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Terminates only the direct child process (not its process group or Job Object), for
    /// normal teardown / idle pool eviction when a peer refuses to exit after stdin closes.
    pub fn kill_direct_only(&mut self) {
        if self.reaped {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }

    /// Explicitly terminates the child and its entire process tree.
    ///
    /// Idempotent: calling this after the tree has already been terminated is a no-op.
    /// Returns any identity-verified descendant PIDs still observed alive after hard termination
    /// so callers can surface them instead of hiding surviving processes.
    pub fn kill_tree(&mut self) -> Vec<u32> {
        if self.reaped {
            // Even if the direct child already exited cleanly (e.g. responded to protocol
            // interrupt before `kill_tree`), terminate any Job Object / tracked descendants
            // once, then clear them so a second call is strictly a no-op.
            #[cfg(windows)]
            {
                if let Some(job) = self.job.take() {
                    job.terminate();
                }
                return Vec::new();
            }
            #[cfg(unix)]
            {
                let tracked = std::mem::take(&mut self.tracked_descendants);
                if tracked.is_empty() {
                    return Vec::new();
                }
                return unix_tree::kill_tracked_only(self.child.id(), tracked);
            }
            #[cfg(not(any(unix, windows)))]
            {
                return Vec::new();
            }
        }

        self.reaped = true;
        #[cfg(unix)]
        {
            let tracked = std::mem::take(&mut self.tracked_descendants);
            unix_tree::kill_tree(&mut self.child, self.pgid, tracked)
        }
        #[cfg(windows)]
        {
            if let Some(job) = self.job.take() {
                job.terminate();
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            Vec::new()
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
            Vec::new()
        }
    }
}

#[cfg(unix)]
mod unix_tree {
    use std::collections::{HashMap, HashSet};
    use std::process::Child;
    use std::time::{Duration, Instant};

    use nix::sys::signal::{kill, killpg, Signal};
    use nix::unistd::{getpgrp, Pid};
    use tamma_core::process::Cmd;

    const TERM_GRACE: Duration = Duration::from_millis(500);
    const KILL_WAIT: Duration = Duration::from_millis(2000);
    const POLL: Duration = Duration::from_millis(20);

    #[derive(Clone)]
    struct ProcEntry {
        pid: i32,
        ppid: i32,
        pgid: i32,
        zombie: bool,
        lstart: String,
    }

    fn process_table() -> Vec<ProcEntry> {
        let Ok(out) = Cmd::new("ps")
            .foldable()
            .part_of_another()
            .args([
                "-A", "-o", "pid=", "-o", "ppid=", "-o", "pgid=", "-o", "stat=", "-o", "lstart=",
            ])
            .env("LC_ALL", "C")
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let mut it = line.split_whitespace();
                let pid = it.next()?.parse().ok()?;
                let ppid = it.next()?.parse().ok()?;
                let pgid = it.next()?.parse().ok()?;
                let zombie = it.next().is_some_and(|s| s.starts_with('Z'));
                let lstart = it.collect::<Vec<_>>().join(" ");
                if lstart.is_empty() {
                    return None;
                }
                Some(ProcEntry {
                    pid,
                    ppid,
                    pgid,
                    zombie,
                    lstart,
                })
            })
            .collect()
    }

    /// Snapshots live group members and transitive `ppid` descendants into `tracked` (`pid -> lstart`).
    pub(super) fn snapshot_into(
        leader: i32,
        pgid: Option<i32>,
        tracked: &mut HashMap<i32, String>,
    ) {
        let _ = collect_targets(leader, pgid, tracked);
    }

    /// Collects live (non-zombie) members of `pgid`, transitive `ppid` descendants of `leader`,
    /// and previously tracked `(pid, lstart)` entries whose `lstart` STILL matches (preventing
    /// signaling any unrelated process after PID reuse).
    fn collect_targets(
        leader: i32,
        pgid: Option<i32>,
        tracked: &mut HashMap<i32, String>,
    ) -> Vec<i32> {
        let me = std::process::id() as i32;
        let my_pgrp = getpgrp().as_raw();
        let table = process_table();
        let mut by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut live_by_pid: HashMap<i32, ProcEntry> = HashMap::new();
        for entry in table {
            by_ppid.entry(entry.ppid).or_default().push(entry.pid);
            if !entry.zombie {
                live_by_pid.insert(entry.pid, entry);
            }
        }

        // Drop any previously tracked PID that exited or whose start time changed (PID reuse).
        tracked.retain(|pid, expected_lstart| {
            live_by_pid
                .get(pid)
                .is_some_and(|entry| entry.lstart == *expected_lstart)
        });

        let mut seen = HashSet::new();
        let mut stack = vec![leader];
        if let Some(pg) = pgid {
            if pg > 1 && pg != my_pgrp {
                for entry in live_by_pid.values() {
                    if entry.pgid == pg
                        && entry.pid > 1
                        && entry.pid != me
                        && seen.insert(entry.pid)
                    {
                        tracked
                            .entry(entry.pid)
                            .or_insert_with(|| entry.lstart.clone());
                        stack.push(entry.pid);
                    }
                }
            }
        }
        for &pid in tracked.keys() {
            if pid > 1 && pid != me && seen.insert(pid) {
                stack.push(pid);
            }
        }
        while let Some(parent) = stack.pop() {
            if let Some(kids) = by_ppid.get(&parent) {
                for &kid in kids {
                    if kid > 1 && kid != me && seen.insert(kid) {
                        if let Some(entry) = live_by_pid.get(&kid) {
                            tracked.entry(kid).or_insert_with(|| entry.lstart.clone());
                        }
                        stack.push(kid);
                    }
                }
            }
        }

        seen.into_iter()
            .filter(|pid| live_by_pid.contains_key(pid))
            .collect()
    }

    fn signal_group_and_targets(pgid: Option<i32>, targets: &[i32], sig: Signal) {
        let my_pgrp = getpgrp().as_raw();
        let me = std::process::id() as i32;
        if let Some(pg) = pgid {
            if pg > 1 && pg != my_pgrp {
                let _ = killpg(Pid::from_raw(pg), sig);
            }
        }
        for &pid in targets {
            if pid > 1 && pid != me {
                let _ = kill(Pid::from_raw(pid), sig);
            }
        }
    }

    fn verified_survivors(leader: i32, tracked: HashMap<i32, String>) -> Vec<u32> {
        let mut tracked = tracked;
        tracked.remove(&leader);
        if tracked.is_empty() {
            return Vec::new();
        }
        let table = process_table();
        let live_by_pid: HashMap<i32, String> = table
            .into_iter()
            .filter(|e| !e.zombie)
            .map(|e| (e.pid, e.lstart))
            .collect();
        let mut survivors: Vec<u32> = tracked
            .into_iter()
            .filter(|(pid, lstart)| live_by_pid.get(pid).is_some_and(|cur| cur == lstart))
            .filter_map(|(pid, _)| u32::try_from(pid).ok())
            .collect();
        survivors.sort_unstable();
        survivors
    }

    /// Terminates previously snapshotted `(pid, lstart)` descendants after the direct child was
    /// already reaped (e.g. it exited cleanly in response to a protocol interrupt). Never calls
    /// `killpg` on a reaped leader's PGID.
    pub(super) fn kill_tracked_only(
        leader_u32: u32,
        mut tracked: HashMap<i32, String>,
    ) -> Vec<u32> {
        let leader = i32::try_from(leader_u32).unwrap_or(-1);
        tracked.remove(&leader);
        let live = collect_targets(-1, None, &mut tracked);
        if !live.is_empty() {
            signal_group_and_targets(None, &live, Signal::SIGTERM);
            let term_deadline = Instant::now() + TERM_GRACE;
            while Instant::now() < term_deadline {
                if collect_targets(-1, None, &mut tracked).is_empty() {
                    break;
                }
                std::thread::sleep(POLL);
            }
            let remaining = collect_targets(-1, None, &mut tracked);
            if !remaining.is_empty() {
                signal_group_and_targets(None, &remaining, Signal::SIGKILL);
                let kill_deadline = Instant::now() + KILL_WAIT;
                while Instant::now() < kill_deadline {
                    if collect_targets(-1, None, &mut tracked).is_empty() {
                        break;
                    }
                    std::thread::sleep(POLL);
                }
            }
        }
        let survivors = verified_survivors(leader, tracked);
        if !survivors.is_empty() {
            tracing::warn!(
                leader = leader_u32,
                survivors = ?survivors,
                "descendant processes survived hard termination"
            );
        }
        survivors
    }

    pub(super) fn kill_tree(
        child: &mut Child,
        pgid: Option<i32>,
        mut tracked: HashMap<i32, String>,
    ) -> Vec<u32> {
        let Ok(leader) = i32::try_from(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        };

        // Keep `child` unreaped while signaling so its PID and PGID stay reserved by the OS.
        let live = collect_targets(leader, pgid, &mut tracked);
        signal_group_and_targets(pgid, &live, Signal::SIGTERM);

        let term_deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < term_deadline {
            let remaining = collect_targets(leader, pgid, &mut tracked);
            if remaining.is_empty() && tamma_core::process::exited_unreaped(child).unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(POLL);
        }

        // Escalate to SIGKILL for any surviving group members or identity-verified descendants.
        let remaining = collect_targets(leader, pgid, &mut tracked);
        if !remaining.is_empty() || !tamma_core::process::exited_unreaped(child).unwrap_or(false) {
            signal_group_and_targets(pgid, &remaining, Signal::SIGKILL);
            let kill_deadline = Instant::now() + KILL_WAIT;
            while Instant::now() < kill_deadline {
                if collect_targets(leader, pgid, &mut tracked).is_empty() {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }

        // Now reap the direct child.
        let _ = child.kill();
        let _ = child.wait();

        let survivors = verified_survivors(leader, tracked);
        if !survivors.is_empty() {
            tracing::warn!(
                leader = child.id(),
                survivors = ?survivors,
                "descendant processes survived hard termination"
            );
        }
        survivors
    }
}

#[cfg(windows)]
mod win_job {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, CREATE_SUSPENDED as WIN_CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    pub(super) const CREATE_SUSPENDED: u32 = WIN_CREATE_SUSPENDED;

    /// Anonymous Win32 Job Object without `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    ///
    /// Dropping the handle after a normal turn exit leaves processes inside untouched;
    /// calling [`Self::terminate`] terminates the entire process tree immediately.
    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn new() -> io::Result<Self> {
            // SAFETY: null security attributes and null name create an anonymous job object.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` is a newly created, non-null OS handle owned exclusively by us.
            let owned = unsafe { OwnedHandle::from_raw_handle(raw) };
            Ok(Self(owned))
        }

        pub(super) fn assign(&self, child: &Child) -> io::Result<()> {
            let job_handle: HANDLE = self.0.as_raw_handle();
            let proc_handle: HANDLE = child.as_raw_handle();
            // SAFETY: both handles are valid OS handles owned by `self` and `child`.
            let ok = unsafe { AssignProcessToJobObject(job_handle, proc_handle) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn terminate(&self) {
            let job_handle: HANDLE = self.0.as_raw_handle();
            // SAFETY: valid job handle owned by `self`.
            unsafe { TerminateJobObject(job_handle, 1) };
        }
    }

    /// Resumes the suspended primary thread(s) of `pid` after Job Object assignment.
    pub(super) fn resume_process_threads(pid: u32) -> io::Result<()> {
        // SAFETY: standard ToolHelp thread snapshot.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed_any = false;
        // SAFETY: `snap` is valid and `entry.dwSize` is initialized.
        let mut ok = unsafe { Thread32First(snap, &mut entry) };
        while ok != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: opens the thread we just observed owned by `pid`.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    // SAFETY: valid thread handle with `THREAD_SUSPEND_RESUME`.
                    unsafe {
                        ResumeThread(thread);
                        CloseHandle(thread);
                    }
                    resumed_any = true;
                }
            }
            // SAFETY: iterates the open snapshot.
            ok = unsafe { Thread32Next(snap, &mut entry) };
        }
        // SAFETY: closes the valid snapshot handle.
        unsafe { CloseHandle(snap) };
        if resumed_any {
            Ok(())
        } else {
            Err(io::Error::other("no threads found to resume"))
        }
    }
}
