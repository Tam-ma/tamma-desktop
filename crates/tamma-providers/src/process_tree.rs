//! Process-tree lifecycle management for spawned AI harness CLIs.
//!
//! - **Unix:** Each harness starts in its own process group (`process_group(0)`). Explicit stop
//!   (`kill_tree`) keeps the leader unreaped while signaling the process group and any observed
//!   `ppid` descendants (including children that detached via `setsid`) with `SIGTERM` → `SIGKILL`,
//!   then reaps the leader and reports any PIDs that could not be ended.
//! - **Windows:** Each harness is assigned to an anonymous Win32 Job Object without
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and without breakaway flags. Explicit stop calls
//!   `TerminateJobObject`, ending the full process tree even when intermediate parents have exited.
//! - **Normal turn completion:** Dropping [`ManagedChild`] without calling [`ManagedChild::kill_tree`]
//!   never signals the group or terminates the job, so long-lived processes intended to stay running
//!   (such as a project dev server) survive a normal turn end.
#![allow(unsafe_code)]

use std::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use std::time::{Duration, Instant};

use tamma_core::process::Cmd;

/// Configures `cmd` before spawning so explicit stop can terminate its entire process tree.
pub fn configure_command(cmd: &mut Cmd) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// A spawned AI harness process paired with its OS process-tree handle.
pub struct ManagedChild {
    child: Child,
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(windows)]
    job: Option<win_job::Job>,
}

impl std::fmt::Debug for ManagedChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedChild")
            .field("pid", &self.child.id())
            .finish_non_exhaustive()
    }
}

impl ManagedChild {
    /// Wraps a newly spawned child whose command was prepared with [`configure_command`].
    pub fn new(child: Child) -> Self {
        #[cfg(unix)]
        let pgid = {
            let me = nix::unistd::getpgrp().as_raw();
            i32::try_from(child.id())
                .ok()
                .filter(|&p| p > 1 && p != me)
        };
        #[cfg(windows)]
        let job = match win_job::Job::new() {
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
        Self {
            child,
            #[cfg(unix)]
            pgid,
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

    /// Waits up to `timeout` for the direct child process to exit cleanly.
    pub fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Explicitly terminates the child and its entire process tree.
    ///
    /// Returns any tracked descendant PIDs that were still observed alive after hard termination
    /// so callers can surface them instead of hiding surviving processes.
    pub fn kill_tree(&mut self) -> Vec<u32> {
        #[cfg(unix)]
        {
            unix_tree::kill_tree(&mut self.child, self.pgid)
        }
        #[cfg(windows)]
        {
            if let Some(job) = &self.job {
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

    #[derive(Clone, Copy)]
    struct ProcEntry {
        pid: i32,
        ppid: i32,
        pgid: i32,
        zombie: bool,
    }

    fn process_table() -> Vec<ProcEntry> {
        let Ok(out) = Cmd::new("ps")
            .foldable()
            .part_of_another()
            .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "pgid=", "-o", "stat="])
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
                Some(ProcEntry {
                    pid,
                    ppid,
                    pgid,
                    zombie,
                })
            })
            .collect()
    }

    /// Collects live (non-zombie) members of `pgid` and transitive `ppid` descendants of `leader`,
    /// excluding this daemon process and PIDs <= 1.
    fn collect_targets(
        leader: i32,
        pgid: Option<i32>,
        extra_tracked: &HashSet<i32>,
    ) -> (Vec<i32>, HashSet<i32>) {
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
                        stack.push(entry.pid);
                    }
                }
            }
        }
        for &pid in extra_tracked {
            if pid > 1 && pid != me && live_by_pid.contains_key(&pid) && seen.insert(pid) {
                stack.push(pid);
            }
        }
        while let Some(parent) = stack.pop() {
            if let Some(kids) = by_ppid.get(&parent) {
                for &kid in kids {
                    if kid > 1 && kid != me && seen.insert(kid) {
                        stack.push(kid);
                    }
                }
            }
        }

        // Only signal live non-zombie processes (and never ourselves).
        let live: Vec<i32> = seen
            .iter()
            .copied()
            .filter(|pid| live_by_pid.contains_key(pid))
            .collect();
        (live, seen)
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

    pub(super) fn kill_tree(child: &mut Child, pgid: Option<i32>) -> Vec<u32> {
        let Ok(leader) = i32::try_from(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        };

        // Keep `child` unreaped while signaling so its PID and PGID stay reserved by the OS.
        let mut tracked = HashSet::new();
        let (live, discovered) = collect_targets(leader, pgid, &tracked);
        tracked.extend(discovered);

        signal_group_and_targets(pgid, &live, Signal::SIGTERM);

        let term_deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < term_deadline {
            let (remaining, more) = collect_targets(leader, pgid, &tracked);
            tracked.extend(more);
            if remaining.is_empty()
                && tamma_core::process::exited_unreaped(child).unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(POLL);
        }

        // Escalate to SIGKILL for any surviving group members or detached descendants.
        let (remaining, more) = collect_targets(leader, pgid, &tracked);
        tracked.extend(more);
        if !remaining.is_empty() || !tamma_core::process::exited_unreaped(child).unwrap_or(false) {
            signal_group_and_targets(pgid, &remaining, Signal::SIGKILL);
            let kill_deadline = Instant::now() + KILL_WAIT;
            while Instant::now() < kill_deadline {
                let (still_live, even_more) = collect_targets(leader, pgid, &tracked);
                tracked.extend(even_more);
                if still_live.is_empty() {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }

        // Now reap the direct child.
        let _ = child.kill();
        let _ = child.wait();

        // Final verification: report any tracked descendant still alive (never hidden).
        tracked.remove(&leader);
        if tracked.is_empty() {
            return Vec::new();
        }
        let table = process_table();
        let live_pids: HashSet<i32> = table
            .into_iter()
            .filter(|e| !e.zombie)
            .map(|e| e.pid)
            .collect();
        let mut survivors: Vec<u32> = tracked
            .into_iter()
            .filter(|pid| live_pids.contains(pid))
            .filter_map(|pid| u32::try_from(pid).ok())
            .collect();
        survivors.sort_unstable();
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

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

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
}
