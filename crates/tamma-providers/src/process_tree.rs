//! Process-tree lifecycle management for spawned AI harness CLIs.
//!
//! - **Unix:** Each harness starts in its own process group (`process_group(0)`). In-group
//!   descendants are terminated race-free via `killpg` while the leader remains unreaped.
//!   Detached (`setsid`) descendants are snapshotted before protocol interrupt with high-precision
//!   OS start times (`/proc/<pid>/stat` ticks + `pidfd_open`/`pidfd_send_signal` on Linux;
//!   `proc_pidinfo(PROC_PIDTBSDINFO)` microsecond start time on macOS) so recycled PIDs are never
//!   signaled.
//! - **Windows:** Each harness starts suspended (`CREATE_SUSPENDED`), is assigned to an anonymous
//!   Win32 Job Object without `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and without breakaway flags,
//!   and is then resumed — returning `Err` and terminating the suspended child if either job
//!   assignment or `ResumeThread` fails.
//! - **Normal turn completion:** Dropping [`ManagedChild`] without calling [`ManagedChild::kill_tree`]
//!   or [`ManagedChild::cleanup_descendants`] never signals the group or terminates the job, so
//!   long-lived processes intended to stay running (such as a project dev server) survive a normal
//!   turn end.
#![allow(unsafe_code)]

use std::io;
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
    cancel_pending: bool,
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(unix)]
    tracked_detached: std::collections::HashMap<i32, unix_tree::ProcIdentity>,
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
    ///
    /// On Windows, assigns the suspended child to a new Job Object and resumes its primary
    /// thread; if either step fails, terminates and reaps the child and returns `Err`.
    pub fn new(mut child: Child) -> io::Result<Self> {
        #[cfg(unix)]
        let pgid = {
            let me = nix::unistd::getpgrp().as_raw();
            i32::try_from(child.id()).ok().filter(|&p| p > 1 && p != me)
        };
        #[cfg(windows)]
        let job = {
            let job = match win_job::Job::new().and_then(|j| {
                j.assign(&child)?;
                Ok(j)
            }) {
                Ok(job) => job,
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(err);
                }
            };
            if let Err(err) = win_job::resume_process_threads(child.id()) {
                job.terminate();
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
            Some(job)
        };
        #[cfg(not(windows))]
        let _ = &mut child;
        Ok(Self {
            child,
            reaped: false,
            #[cfg(unix)]
            cancel_pending: false,
            #[cfg(unix)]
            pgid,
            #[cfg(unix)]
            tracked_detached: std::collections::HashMap::new(),
            #[cfg(windows)]
            job,
        })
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

    /// Captures live detached descendants (e.g. `setsid()` children) with their OS start-time
    /// identities while the harness is still alive, before sending a protocol interrupt frame.
    ///
    /// On Unix this also switches [`Self::wait_for`] to observe exit without reaping (`WNOWAIT`),
    /// keeping the process group id reserved until [`Self::cleanup_descendants`] or
    /// [`Self::kill_tree`] terminates the group and reaps the leader.
    pub fn snapshot_descendants(&mut self) {
        #[cfg(unix)]
        {
            self.cancel_pending = true;
            if self.reaped {
                return;
            }
            if let Ok(leader) = i32::try_from(self.child.id()) {
                unix_tree::snapshot_detached(leader, self.pgid, &mut self.tracked_detached);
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
            #[cfg(unix)]
            if self.cancel_pending {
                match tamma_core::process::exited_unreaped(&self.child) {
                    Some(true) => return true,
                    Some(false) if Instant::now() >= deadline => return false,
                    Some(false) => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    // Never fall through to `try_wait()` while `cancel_pending`: reaping here
                    // would release the PGID before `kill_tree()` signals the group. Returning
                    // `false` lets the caller run `kill()` / `kill_tree()` while unreaped.
                    None => return false,
                }
            }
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

    /// Terminates any surviving descendants of a still-running persistent peer (such as
    /// `codex app-server` or an ACP server) after a graceful protocol interrupt.
    ///
    /// Returns `true` if the peer itself had to be terminated (or was already reaped) and must
    /// not be returned to the idle pool; returns `false` when the peer remains alive and reusable.
    pub fn cleanup_live_descendants(&mut self) -> bool {
        #[cfg(unix)]
        {
            self.cancel_pending = false;
            if self.reaped {
                let _ = self.cleanup_descendants();
                return true;
            }
            if let Ok(leader) = i32::try_from(self.child.id()) {
                unix_tree::snapshot_all_descendants(leader, self.pgid, &mut self.tracked_detached);
                let tracked = std::mem::take(&mut self.tracked_detached);
                if !tracked.is_empty() {
                    let survivors = unix_tree::kill_live_descendants(leader, self.pgid, tracked);
                    if !survivors.is_empty() {
                        let _ = self.kill_tree();
                        return true;
                    }
                }
            }
            false
        }
        #[cfg(windows)]
        {
            if self.reaped {
                return true;
            }
            if self
                .job
                .as_ref()
                .is_some_and(|job| job.has_other_processes(self.child.id()))
            {
                let _ = self.kill_tree();
                return true;
            }
            false
        }
        #[cfg(not(any(unix, windows)))]
        {
            self.reaped
        }
    }

    /// Terminates any surviving descendants after the direct child already exited cleanly in
    /// response to a graceful protocol interrupt.
    pub fn cleanup_descendants(&mut self) -> Vec<u32> {
        #[cfg(unix)]
        if !self.reaped {
            // Leader exited unreaped (`WNOWAIT`): its PGID is still reserved, so kill the full
            // process group and any detached descendants, then reap the leader.
            return self.kill_tree();
        }
        #[cfg(windows)]
        {
            if let Some(job) = self.job.take() {
                job.terminate();
            }
            Vec::new()
        }
        #[cfg(unix)]
        {
            let tracked = std::mem::take(&mut self.tracked_detached);
            if tracked.is_empty() {
                return Vec::new();
            }
            unix_tree::kill_detached_only(self.child.id(), tracked)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Vec::new()
        }
    }

    /// Explicitly terminates the child and its entire process tree.
    ///
    /// Idempotent: calling this after the tree has already been terminated is a no-op.
    /// Returns any identity-verified descendant PIDs still observed alive after hard termination
    /// so callers can surface them instead of hiding surviving processes.
    pub fn kill_tree(&mut self) -> Vec<u32> {
        if self.reaped {
            return self.cleanup_descendants();
        }

        self.reaped = true;
        #[cfg(unix)]
        {
            let tracked = std::mem::take(&mut self.tracked_detached);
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

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.reaped {
            // Reap if the child already exited (e.g. observed unreaped via `WNOWAIT`),
            // without signaling its process group or Job Object.
            let _ = self.child.try_wait();
        }
    }
}

#[cfg(unix)]
mod unix_tree {
    use std::collections::{HashMap, HashSet};
    use std::process::Child;
    use std::time::{Duration, Instant};

    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::{getpgrp, Pid};
    use tamma_core::process::Cmd;

    const TERM_GRACE: Duration = Duration::from_millis(500);
    const KILL_WAIT: Duration = Duration::from_millis(2000);
    const POLL: Duration = Duration::from_millis(20);

    /// High-precision OS start-time identity for a detached Unix process.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct ProcIdentity {
        /// Linux: `/proc/<pid>/stat` field 22 (`starttime` in clock ticks since boot).
        /// macOS: `pbi_start_tvsec`.
        start_hi: u64,
        /// Linux: 0. macOS: `pbi_start_tvusec`.
        start_lo: u64,
    }

    #[cfg(target_os = "macos")]
    fn process_identity(pid: i32) -> Option<ProcIdentity> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is a properly sized `proc_bsdinfo` struct for `PROC_PIDTBSDINFO`.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if n != size {
            return None;
        }
        // `SZOMB == 5` on Darwin; treat zombies as gone.
        if info.pbi_status == 5 {
            return None;
        }
        Some(ProcIdentity {
            start_hi: info.pbi_start_tvsec,
            start_lo: info.pbi_start_tvusec,
        })
    }

    #[cfg(target_os = "linux")]
    fn process_identity(pid: i32) -> Option<ProcIdentity> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = stat.rfind(')')?;
        let rest = stat.get(close + 2..)?;
        let mut fields = rest.split_whitespace();
        let state = fields.next()?;
        if state == "Z" || state == "X" {
            return None;
        }
        // After `state` (field 3), `starttime` is field 22 => 19th remaining token (0-indexed: 18).
        let starttime: u64 = fields.nth(18)?.parse().ok()?;
        Some(ProcIdentity {
            start_hi: starttime,
            start_lo: 0,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn process_identity(_pid: i32) -> Option<ProcIdentity> {
        None
    }

    /// Signals a single detached PID only after verifying its high-precision start time.
    /// On Linux, opens a `pidfd` BEFORE checking `/proc/<pid>/stat` and sends the signal through
    /// `pidfd_send_signal`, eliminating any PID-reuse TOCTOU window.
    fn signal_verified(pid: i32, expected: ProcIdentity, sig: Signal) {
        let me = std::process::id() as i32;
        if pid <= 1 || pid == me {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `SYS_pidfd_open` with flags=0 opens a race-free handle to `pid`.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0u32) };
            if fd < 0 {
                return;
            }
            let fd = fd as libc::c_int;
            let matches = process_identity(pid).is_some_and(|cur| cur == expected);
            if matches {
                // SAFETY: `fd` is a valid pidfd whose identity we verified after opening it.
                let _ = unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd,
                        sig as libc::c_int,
                        std::ptr::null::<libc::c_void>(),
                        0u32,
                    )
                };
            }
            // SAFETY: closes the pidfd we opened above.
            unsafe { libc::close(fd) };
        }
        #[cfg(target_os = "macos")]
        {
            if process_identity(pid).is_some_and(|cur| cur == expected) {
                let _ = nix::sys::signal::kill(Pid::from_raw(pid), sig);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (expected, sig);
        }
    }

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
            .args([
                "-A", "-o", "pid=", "-o", "ppid=", "-o", "pgid=", "-o", "stat=",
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
                Some(ProcEntry {
                    pid,
                    ppid,
                    pgid,
                    zombie,
                })
            })
            .collect()
    }

    /// Discovers transitive `ppid` descendants of `leader` (and any `pgid` members) that have
    /// detached from `pgid` (e.g. via `setsid()`), recording their high-precision OS identity.
    /// In-group processes are NOT added here because `killpg` handles them race-free while
    /// `leader` is unreaped.
    pub(super) fn snapshot_detached(
        leader: i32,
        pgid: Option<i32>,
        tracked: &mut HashMap<i32, ProcIdentity>,
    ) {
        snapshot_descendants_inner(leader, pgid, tracked, false);
    }

    /// Discovers all live descendants of `leader` (both in-group and detached, never `leader`
    /// itself) so a persistent server that acknowledged a graceful interrupt can stay pooled
    /// while any surviving child processes are terminated.
    pub(super) fn snapshot_all_descendants(
        leader: i32,
        pgid: Option<i32>,
        tracked: &mut HashMap<i32, ProcIdentity>,
    ) {
        snapshot_descendants_inner(leader, pgid, tracked, true);
    }

    fn snapshot_descendants_inner(
        leader: i32,
        pgid: Option<i32>,
        tracked: &mut HashMap<i32, ProcIdentity>,
        include_in_group: bool,
    ) {
        // Validate previously tracked roots BEFORE traversing their children so a recycled PID
        // can never pull an unrelated process's descendants into `tracked`.
        tracked.retain(|&pid, expected| process_identity(pid).is_some_and(|cur| cur == *expected));

        let me = std::process::id() as i32;
        let table = process_table();
        let mut by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut entry_by_pid: HashMap<i32, ProcEntry> = HashMap::new();
        for entry in table {
            by_ppid.entry(entry.ppid).or_default().push(entry.pid);
            entry_by_pid.insert(entry.pid, entry);
        }

        let mut seen = HashSet::new();
        let mut stack = vec![leader];
        if let Some(pg) = pgid {
            for entry in entry_by_pid.values() {
                if !entry.zombie
                    && entry.pgid == pg
                    && entry.pid > 1
                    && entry.pid != me
                    && seen.insert(entry.pid)
                {
                    stack.push(entry.pid);
                }
            }
        }
        // Only traverse previously tracked detached roots whose OS identity STILL matches AFTER
        // `process_table()` completed: if a PID matches both before and after `ps`, it could not
        // have been recycled during `ps`, so its `by_ppid` children genuinely belong to it.
        tracked.retain(|&pid, expected| process_identity(pid).is_some_and(|cur| cur == *expected));
        for &pid in tracked.keys() {
            if seen.insert(pid) {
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

        for pid in seen {
            if pid == leader || pid <= 1 || pid == me {
                continue;
            }
            let Some(entry) = entry_by_pid.get(&pid) else {
                continue;
            };
            if entry.zombie {
                continue;
            }
            // Only track processes outside `pgid` (detached / setsid) unless `include_in_group`
            // is requested (persistent server cleanup without signaling `leader`'s group).
            let should_track = include_in_group || pgid.is_none_or(|pg| entry.pgid != pg);
            if should_track && !tracked.contains_key(&pid) {
                if let Some(id) = process_identity(pid) {
                    tracked.insert(pid, id);
                }
            }
        }

        // Retain only tracked entries whose OS identity still matches.
        tracked.retain(|&pid, expected| process_identity(pid).is_some_and(|cur| cur == *expected));
    }

    fn has_live_group_members(pgid: Option<i32>, leader: i32) -> bool {
        let Some(pg) = pgid else {
            return false;
        };
        let me = std::process::id() as i32;
        process_table()
            .into_iter()
            .any(|e| !e.zombie && e.pgid == pg && e.pid != me && e.pid != leader)
    }

    fn signal_group(pgid: Option<i32>, sig: Signal) {
        let my_pgrp = getpgrp().as_raw();
        if let Some(pg) = pgid {
            if pg > 1 && pg != my_pgrp {
                let _ = killpg(Pid::from_raw(pg), sig);
            }
        }
    }

    fn signal_detached(tracked: &mut HashMap<i32, ProcIdentity>, sig: Signal) {
        tracked.retain(|&pid, expected| process_identity(pid).is_some_and(|cur| cur == *expected));
        let targets: Vec<(i32, ProcIdentity)> = tracked.iter().map(|(&p, &id)| (p, id)).collect();
        for (pid, id) in targets {
            signal_verified(pid, id, sig);
        }
    }

    fn verified_survivors(tracked: &HashMap<i32, ProcIdentity>) -> Vec<u32> {
        let mut survivors: Vec<u32> = tracked
            .iter()
            .filter(|(&pid, &expected)| process_identity(pid).is_some_and(|cur| cur == expected))
            .filter_map(|(&pid, _)| u32::try_from(pid).ok())
            .collect();
        survivors.sort_unstable();
        survivors
    }

    /// Terminates previously snapshotted detached descendants after the direct child already
    /// exited cleanly (e.g. responded to a protocol interrupt). Never calls `killpg` on a reaped
    /// leader's PGID.
    pub(super) fn kill_detached_only(
        leader_u32: u32,
        mut tracked: HashMap<i32, ProcIdentity>,
    ) -> Vec<u32> {
        let leader = i32::try_from(leader_u32).unwrap_or(-1);
        tracked.remove(&leader);
        signal_detached(&mut tracked, Signal::SIGTERM);
        let term_deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < term_deadline {
            tracked
                .retain(|&pid, expected| process_identity(pid).is_some_and(|cur| cur == *expected));
            if tracked.is_empty() {
                break;
            }
            std::thread::sleep(POLL);
        }
        if !tracked.is_empty() {
            signal_detached(&mut tracked, Signal::SIGKILL);
            let kill_deadline = Instant::now() + KILL_WAIT;
            while Instant::now() < kill_deadline {
                tracked.retain(|&pid, expected| {
                    process_identity(pid).is_some_and(|cur| cur == *expected)
                });
                if tracked.is_empty() {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        let survivors = verified_survivors(&tracked);
        if !survivors.is_empty() {
            tracing::warn!(
                leader = leader_u32,
                survivors = ?survivors,
                "descendant processes survived hard termination"
            );
        }
        survivors
    }

    /// Terminates all descendants of a still-running persistent peer (never signaling `leader`
    /// itself), rescanning during both the SIGTERM grace period and SIGKILL escalation so a child
    /// that spawns a replacement on SIGTERM is caught too. Returns any verified survivors.
    pub(super) fn kill_live_descendants(
        leader: i32,
        pgid: Option<i32>,
        mut tracked: HashMap<i32, ProcIdentity>,
    ) -> Vec<u32> {
        tracked.remove(&leader);
        let mut signaled_term = tracked.clone();
        signal_detached(&mut tracked, Signal::SIGTERM);
        let term_deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < term_deadline {
            snapshot_all_descendants(leader, pgid, &mut tracked);
            tracked.remove(&leader);
            if tracked.is_empty() {
                return Vec::new();
            }
            if tracked
                .iter()
                .any(|(p, id)| signaled_term.get(p) != Some(id))
            {
                signaled_term.extend(tracked.iter().map(|(&p, &id)| (p, id)));
                signal_detached(&mut tracked, Signal::SIGTERM);
            }
            std::thread::sleep(POLL);
        }
        snapshot_all_descendants(leader, pgid, &mut tracked);
        tracked.remove(&leader);
        if !tracked.is_empty() {
            let mut signaled_kill = tracked.clone();
            signal_detached(&mut tracked, Signal::SIGKILL);
            let kill_deadline = Instant::now() + KILL_WAIT;
            while Instant::now() < kill_deadline {
                snapshot_all_descendants(leader, pgid, &mut tracked);
                tracked.remove(&leader);
                if tracked.is_empty() {
                    return Vec::new();
                }
                if tracked
                    .iter()
                    .any(|(p, id)| signaled_kill.get(p) != Some(id))
                {
                    signaled_kill.extend(tracked.iter().map(|(&p, &id)| (p, id)));
                    signal_detached(&mut tracked, Signal::SIGKILL);
                }
                std::thread::sleep(POLL);
            }
            snapshot_all_descendants(leader, pgid, &mut tracked);
            tracked.remove(&leader);
        }
        let survivors = verified_survivors(&tracked);
        if !survivors.is_empty() {
            tracing::warn!(
                leader,
                survivors = ?survivors,
                "descendant processes survived hard termination"
            );
        }
        survivors
    }

    pub(super) fn kill_tree(
        child: &mut Child,
        pgid: Option<i32>,
        mut tracked: HashMap<i32, ProcIdentity>,
    ) -> Vec<u32> {
        let Ok(leader) = i32::try_from(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        };

        // Keep `child` unreaped while signaling so its PID and PGID stay reserved by the OS.
        snapshot_detached(leader, pgid, &mut tracked);
        signal_group(pgid, Signal::SIGTERM);
        signal_detached(&mut tracked, Signal::SIGTERM);

        let term_deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < term_deadline {
            snapshot_detached(leader, pgid, &mut tracked);
            if tracked.is_empty()
                && !has_live_group_members(pgid, leader)
                && tamma_core::process::exited_unreaped(child).unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(POLL);
        }

        // Escalate to SIGKILL for any surviving group members or identity-verified detached children.
        snapshot_detached(leader, pgid, &mut tracked);
        if !tracked.is_empty()
            || has_live_group_members(pgid, leader)
            || !tamma_core::process::exited_unreaped(child).unwrap_or(false)
        {
            signal_group(pgid, Signal::SIGKILL);
            signal_detached(&mut tracked, Signal::SIGKILL);
            let kill_deadline = Instant::now() + KILL_WAIT;
            while Instant::now() < kill_deadline {
                snapshot_detached(leader, pgid, &mut tracked);
                if tracked.is_empty() && !has_live_group_members(pgid, leader) {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }

        // Now reap the direct child.
        let _ = child.kill();
        let _ = child.wait();

        let survivors = verified_survivors(&tracked);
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
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList,
        QueryInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST,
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

        pub(super) fn has_other_processes(&self, leader_pid: u32) -> bool {
            let mut buf = [0u64; 8];
            let mut returned: u32 = 0;
            // SAFETY: `self.0` is a valid Job handle and `buf` is aligned for
            // `JOBOBJECT_BASIC_PROCESS_ID_LIST`.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&buf) as u32,
                    &mut returned,
                )
            };
            if ok == 0 {
                // ERROR_MORE_DATA (234) means more processes than fit in `buf`.
                return io::Error::last_os_error().raw_os_error() == Some(234);
            }
            // SAFETY: `ok != 0` initialized the `JOBOBJECT_BASIC_PROCESS_ID_LIST` header.
            let header = unsafe { &*(buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()) };
            if header.NumberOfAssignedProcesses > 1 {
                return true;
            }
            if header.NumberOfProcessIdsInList == 0 {
                return false;
            }
            header.ProcessIdList[0] != leader_pid as usize
        }
    }

    /// Resumes the suspended primary thread(s) of `pid` after Job Object assignment.
    /// Fails if any `ResumeThread` call returns `u32::MAX` or no thread could be resumed.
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
        let mut first_err: Option<io::Error> = None;
        // SAFETY: `snap` is valid and `entry.dwSize` is initialized.
        let mut ok = unsafe { Thread32First(snap, &mut entry) };
        while ok != 0 {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: opens the thread we just observed owned by `pid`.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if thread.is_null() {
                    if first_err.is_none() {
                        first_err = Some(io::Error::last_os_error());
                    }
                } else {
                    // SAFETY: valid thread handle with `THREAD_SUSPEND_RESUME`.
                    let prev = unsafe { ResumeThread(thread) };
                    let err = (prev == u32::MAX).then(io::Error::last_os_error);
                    // SAFETY: closes the thread handle we opened above.
                    unsafe { CloseHandle(thread) };
                    if let Some(e) = err {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    } else {
                        resumed_any = true;
                    }
                }
            }
            // SAFETY: iterates the open snapshot.
            ok = unsafe { Thread32Next(snap, &mut entry) };
        }
        // SAFETY: closes the valid snapshot handle.
        unsafe { CloseHandle(snap) };
        if let Some(err) = first_err {
            return Err(err);
        }
        if resumed_any {
            Ok(())
        } else {
            Err(io::Error::other("no threads found to resume"))
        }
    }
}
