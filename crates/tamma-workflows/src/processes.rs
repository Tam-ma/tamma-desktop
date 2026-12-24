//! The recorded-process registry and the primitives of the shared flow
//! `project.processes.stop` (`processes.list` → `processes.stop` → `processes.report`).
//!
//! A program Tamma starts for a run and that outlives the call that started it is recorded
//! right after it starts ([`tamma_core::long_lived`]): the run's [`RunRecorder`] writes its
//! kind, its owner (project, run, thread), its process id, the start time the OS gave it and
//! this boot's id to `recorded_processes`, with `PROJECT.PROCESS.RECORDED`. Without a start time
//! nothing is recorded, so nothing can be stopped later. The program's own guard still ends it
//! as before; the record closes when the guard drops it (`PROJECT.PROCESS.CLOSED`). A record
//! still open after its run ended is a leftover (a crash, a guard that never ran), and the flow
//! stops it.
//!
//! Floors that hold whatever the flow asks:
//! - a process is signalled only when its id, its start time **and** the boot both match the
//!   record, checked again right before each signal: a reused id, or an id from another boot,
//!   never matches (a record from another boot is closed as gone only when no process with its
//!   id and start time runs); on Linux the signal goes through a pidfd opened before that check;
//! - only a record of the run's own project, never a process Tamma did not record (there is no
//!   way to name a process except by its record);
//! - never process 0 or 1, and never the daemon itself;
//! - a group is signalled only when Tamma created it at the start (the record says so) and the
//!   recorded process, verified as above, still leads it. Processes the group's leader left
//!   behind after it ended are not reached: their group has no leader to verify;
//! - the stop is asked first (`TERM`) and the wait before a kill is at least [`MIN_GRACE_MS`];
//!   every wait, and all of them together, are capped ([`CEILINGS`]);
//! - a process the OS cannot see (no start time, a probe that failed, Windows today) is never
//!   signalled and its record stays open; a zombie counts as gone;
//! - `PROJECT.PROCESS.STOPPING` is written before any signal: when it cannot be, nothing is
//!   signalled.
//!
//! Privacy: events and step outputs carry record ids, kinds and counts; never a process id, a
//! command or a path.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::long_lived::{RecordSink, Spawned};

use crate::engine::{Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::shared_flows::{trigger, FlowStamp};
use crate::Workflows;

pub use tamma_core::long_lived::LongLived as ProcessKind;

/// The flow that stops leftover processes.
pub const STOP_FLOW: &str = "project.processes.stop";
/// Recorded when a program Tamma started for a run is recorded.
pub const RECORDED_EVENT: &str = "PROJECT.PROCESS.RECORDED";
/// Recorded when a record closes because its guard ended the program.
pub const CLOSED_EVENT: &str = "PROJECT.PROCESS.CLOSED";
/// Recorded before `processes.stop` signals a process: the intent, written first.
pub const STOPPING_EVENT: &str = "PROJECT.PROCESS.STOPPING";
/// A program Tamma started that it could not record (no boot id to match it by later).
pub const NOT_RECORDED_EVENT: &str = "PROJECT.PROCESS.NOT_RECORDED";
/// Recorded once per process the `processes.stop` step acted on.
pub const STOPPED_EVENT: &str = "PROJECT.PROCESS.STOPPED";
/// Recorded by `processes.report`: what the run did, in counts.
pub const REPORT_EVENT: &str = "PROJECT.PROCESSES.STOPPED";
/// A record whose process stayed unverifiable past the flow's age, closed unsignalled.
pub const AGED_OUT_EVENT: &str = "PROJECT.PROCESS.AGED_OUT";
/// The outcomes the stop flow's steps give: each step and its primitive share them.
pub mod outcome {
    pub const LISTED: &str = "listed";
    pub const DONE: &str = "done";
    pub const STOPPED: &str = "stopped";
    pub const PARTIAL: &str = "partial";
    pub const NOTHING: &str = "nothing";
}

/// `processes.list`: a read of Tamma's own registry.
pub const LIST: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "processes.list",
    action_key: "platform-task:project.processes.list",
    mutating: false,
    level: 0,
    title: "List the processes Tamma recorded for the project",
    description: "Lists the long-lived processes Tamma recorded for this project whose runs have ended. Reads Tamma's own registry and changes nothing.",
    outcomes: &[outcome::LISTED],
    after: &[],
    needs_own_run: false,
};

/// `processes.stop`: stopping Tamma's own recorded processes (owner dial: never asks).
pub const STOP: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "processes.stop",
    action_key: "effect:process.stop.recorded",
    mutating: true,
    level: 0,
    title: "Stop the processes Tamma's runs left behind?",
    description: "Asks each recorded leftover process to end, waits through the grace period, and ends any that remain after verifying process identity and boot.",
    outcomes: &[outcome::DONE],
    after: &["processes.list"],
    needs_own_run: false,
};

/// `processes.report`: the run's result in counts.
pub const REPORT: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "processes.report",
    action_key: "platform-task:project.processes.list",
    mutating: false,
    level: 0,
    title: "Report the processes Tamma stopped",
    description: "Reports counts of the leftover processes stopped, still running, or already gone. Changes nothing.",
    outcomes: &[outcome::STOPPED, outcome::PARTIAL, outcome::NOTHING],
    after: &["processes.stop"],
    needs_own_run: false,
};

/// The code's caps. A flow may ask for less, never more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ceilings {
    pub max_processes: u32,
    pub grace_ms: u64,
    pub kill_confirm_ms: u64,
    /// Every wait of one `processes.stop` step together.
    pub total_stop_ms: u64,
    /// How many times one step lists again for records a run that ended meanwhile left open.
    pub passes: u32,
    /// The longest a record may stay open while its process cannot be verified.
    pub unverifiable_max_age_ms: u64,
}

pub const CEILINGS: Ceilings = Ceilings {
    max_processes: 200,
    grace_ms: 30_000,
    kill_confirm_ms: 5_000,
    total_stop_ms: 40_000,
    passes: 3,
    unverifiable_max_age_ms: 7 * 24 * 3_600_000,
};

/// The shortest wait between asking a process to end and ending it: a flow cannot skip it.
pub const MIN_GRACE_MS: u64 = 100;

/// The youngest an unverifiable record may be closed at: a read the OS fails once never
/// drops a record.
pub const MIN_UNVERIFIABLE_AGE_MS: u64 = 3_600_000;

/// `processes.list`'s parameters. Only records whose run has ended are listed: a live run
/// keeps its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub kinds: Vec<ProcessKind>,
    pub max_processes: u32,
    /// The kinds a thread keeps after its run ended, while the thread goes on (a preview it
    /// still shows). A program of any other kind is left once its run ends.
    pub kept_by_thread: Vec<ProcessKind>,
}

impl ListParams {
    pub fn clamped(&self) -> Self {
        Self {
            max_processes: self.max_processes.min(CEILINGS.max_processes),
            ..self.clone()
        }
    }
}

/// `processes.stop`'s parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopParams {
    /// How long a process has to end after it was asked to.
    pub grace_ms: u64,
    /// End a process still running after the wait (else it is reported still running).
    pub kill_after_grace: bool,
    /// How long to wait for the kill to show.
    pub kill_confirm_ms: u64,
    /// A record whose process this step cannot verify (the OS cannot say whether it is still
    /// the one Tamma started) is closed, unsignalled, once it has been unverifiable this long.
    pub unverifiable_max_age_ms: u64,
    /// How many times one step lists, the first included: later passes pick up records a run
    /// that ended meanwhile left open.
    pub max_passes: u32,
    /// Every wait of one step together.
    pub total_wait_ms: u64,
}

impl StopParams {
    pub fn clamped(&self) -> Self {
        Self {
            grace_ms: self.grace_ms.clamp(MIN_GRACE_MS, CEILINGS.grace_ms),
            kill_confirm_ms: self.kill_confirm_ms.min(CEILINGS.kill_confirm_ms),
            unverifiable_max_age_ms: self
                .unverifiable_max_age_ms
                .clamp(MIN_UNVERIFIABLE_AGE_MS, CEILINGS.unverifiable_max_age_ms),
            max_passes: self.max_passes.clamp(1, CEILINGS.passes),
            total_wait_ms: self
                .total_wait_ms
                .clamp(MIN_GRACE_MS, CEILINGS.total_stop_ms),
            ..*self
        }
    }
}

/// `processes.report` takes no parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportParams {}

/// What the OS says about a process id now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// A process with this id runs, started at this time (the probe's own units).
    Alive(u64),
    /// No process has this id, or it has ended and waits to be collected (a zombie).
    Gone,
    /// The OS could not say (no start time, a probe that failed): never signalled.
    Unknown,
}

impl Seen {
    /// Whether the process started at `start` is known to be gone: no process has its id, or
    /// another one does. [`Seen::Unknown`] is not gone.
    pub fn gone_for(self, start: u64) -> bool {
        match self {
            Seen::Gone => true,
            Seen::Alive(now) => now != start,
            Seen::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Ask the process to end.
    Term,
    /// End it.
    Kill,
}

/// Who receives a signal: the process alone, or the process group it leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub pid: u32,
    pub group: bool,
}

/// The thread runtime's threads, as a recorded program's owner: a program whose run ended but
/// whose thread goes on (a preview the thread still shows) is the thread's, not a leftover.
pub trait ThreadStates: Send + Sync + std::fmt::Debug {
    /// `Some(true)` while thread `thread_id` goes on, `Some(false)` once it is closed, `None`
    /// when there is no such thread.
    fn is_open(&self, thread_id: &str) -> std::result::Result<Option<bool>, String>;
}

/// The OS calls the primitives make. The floors are in the primitives, not here: this only
/// reports and sends.
pub trait ProcessControl: Send + Sync + std::fmt::Debug {
    fn seen(&self, pid: u32) -> Seen;
    /// The process group `pid` is in, when the OS says.
    fn group_of(&self, pid: u32) -> Option<u32>;
    /// Sends `signal` to `target` while `target.pid` is still the process started at `start`;
    /// an error, and nothing sent, otherwise.
    fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()>;
    /// Waits up to `within` until the process started at `start` is known to be gone
    /// ([`Seen::gone_for`]); whether it is.
    fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool;
    /// This boot's id, when the OS says.
    fn boot_id(&self) -> Option<String>;
    /// Whether process group `group` still has a process that runs (zombies only wait to be
    /// collected); `None` when the OS cannot say.
    fn group_alive(&self, group: u32) -> Option<bool>;
    /// Sends `signal` to process group `group` while it has a process that runs; an error, and
    /// nothing sent, otherwise. While a group has a member, no new process or group takes its id.
    fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()>;
    /// Waits up to `within` until process group `group` has no process that runs; whether so.
    fn wait_group_gone(&self, group: u32, within: Duration) -> bool;
    /// Whether every process of group `group` that runs started at or after `start` (the
    /// probe's own units); `None` when the OS cannot say for one of them.
    fn group_started_since(&self, group: u32, start: u64) -> Option<bool>;
    /// The session `pid` is in, when the OS says.
    fn session_of(&self, pid: u32) -> Option<u32>;
    /// Whether every process of group `group` that runs is in session `session`; `None` when
    /// the OS cannot say for one of them.
    fn group_in_session(&self, group: u32, session: u32) -> Option<bool>;
}

/// The OS's own processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsProcesses;

impl ProcessControl for OsProcesses {
    fn seen(&self, pid: u32) -> Seen {
        use tamma_providers::run_ports::{
            process_is_zombie, ListenerProbe, OsListenerProbe, NATIVE_PROBE_BUDGET,
        };
        // A zombie has ended: its id stays only until its parent collects it.
        if process_is_zombie(pid) == Some(true) {
            return Seen::Gone;
        }
        match OsListenerProbe.process_info(pid, NATIVE_PROBE_BUDGET) {
            Some(info) => info.start_time.map_or(Seen::Unknown, |t| Seen::Alive(t.0)),
            None => os_gone(pid),
        }
    }

    fn group_of(&self, pid: u32) -> Option<u32> {
        #[cfg(unix)]
        {
            let pid = i32::try_from(pid).ok()?;
            let group = nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid))).ok()?;
            u32::try_from(group.as_raw()).ok()
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            None
        }
    }

    fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(fd) = pidfd::open(target.pid) {
            // The pidfd names this very process from here on: checked once it is open, the
            // signal cannot reach a process that took the id meanwhile.
            if self.seen(target.pid) != Seen::Alive(start) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            if !target.group {
                return pidfd::send(&fd, signal);
            }
            // A group is signalled by its id, which is its leader's: while the leader has not
            // ended (its pidfd says so right before), that id names no other process or group.
            if pidfd::wait_exit(&fd, Duration::ZERO) != Some(false) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            return os_signal(target, signal);
        }
        if self.seen(target.pid) != Seen::Alive(start) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        os_signal(target, signal)
    }

    fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(fd) = pidfd::open(pid) {
            if self.seen(pid).gone_for(start) {
                return true;
            }
            // Readable once the process has ended.
            if let Some(ended) = pidfd::wait_exit(&fd, within) {
                return ended || self.seen(pid).gone_for(start);
            }
        }
        // A process Tamma does not parent sends no exit notice here: look again until it is
        // gone or the wait (capped by the flow and the code) is over.
        let deadline = Instant::now() + within;
        loop {
            if self.seen(pid).gone_for(start) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
    }

    fn boot_id(&self) -> Option<String> {
        tamma_providers::run_ports::boot_id()
    }

    fn group_alive(&self, group: u32) -> Option<bool> {
        let mut unknown = false;
        for pid in tamma_providers::run_ports::process_group_members(group)? {
            match self.seen(pid) {
                Seen::Alive(_) => return Some(true),
                Seen::Unknown => unknown = true,
                Seen::Gone => {}
            }
        }
        (!unknown).then_some(false)
    }

    fn session_of(&self, pid: u32) -> Option<u32> {
        #[cfg(unix)]
        {
            let pid = i32::try_from(pid).ok()?;
            let session = nix::unistd::getsid(Some(nix::unistd::Pid::from_raw(pid))).ok()?;
            u32::try_from(session.as_raw()).ok()
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            None
        }
    }

    fn group_in_session(&self, group: u32, session: u32) -> Option<bool> {
        for pid in tamma_providers::run_ports::process_group_members(group)? {
            match self.session_of(pid) {
                Some(s) if s == session => {}
                Some(_) => return Some(false),
                // Ended since it was listed: no longer a member. Otherwise the OS did not say.
                None if self.seen(pid) == Seen::Gone => {}
                None => return None,
            }
        }
        Some(true)
    }

    fn group_started_since(&self, group: u32, start: u64) -> Option<bool> {
        for pid in tamma_providers::run_ports::process_group_members(group)? {
            match self.seen(pid) {
                Seen::Alive(began) if began < start => return Some(false),
                Seen::Alive(_) | Seen::Gone => {}
                Seen::Unknown => return None,
            }
        }
        Some(true)
    }

    fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()> {
        if self.group_alive(group) != Some(true) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        os_signal(
            Target {
                pid: group,
                group: true,
            },
            signal,
        )
    }

    fn wait_group_gone(&self, group: u32, within: Duration) -> bool {
        // No exit notice comes for a group: look again until it is gone or the wait is over.
        let deadline = Instant::now() + within;
        loop {
            if self.group_alive(group) == Some(false) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
    }
}

fn os_signal(target: Target, signal: Signal) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use nix::sys::signal::{kill, killpg, Signal as S};
        use nix::unistd::Pid;
        let raw = i32::try_from(target.pid)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let sig = match signal {
            Signal::Term => S::SIGTERM,
            Signal::Kill => S::SIGKILL,
        };
        let sent = if target.group {
            killpg(Pid::from_raw(raw), sig)
        } else {
            kill(Pid::from_raw(raw), sig)
        };
        sent.map_err(std::io::Error::from)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, signal);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Whether this kernel gives pidfds (Linux 5.3 and later), which [`OsProcesses`] signals and
/// waits through.
pub fn pidfd_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        pidfd::open(std::process::id()).is_some()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
mod pidfd {
    use std::os::fd::OwnedFd;
    use std::time::Duration;

    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags};

    /// A pidfd for `pid`; `None` when the kernel has none or the process is gone.
    pub(super) fn open(pid: u32) -> Option<OwnedFd> {
        let pid = Pid::from_raw(i32::try_from(pid).ok()?)?;
        pidfd_open(pid, PidfdFlags::empty()).ok()
    }

    pub(super) fn send(fd: &OwnedFd, signal: super::Signal) -> std::io::Result<()> {
        let sig = match signal {
            super::Signal::Term => rustix::process::Signal::TERM,
            super::Signal::Kill => rustix::process::Signal::KILL,
        };
        pidfd_send_signal(fd, sig).map_err(std::io::Error::from)
    }

    /// Whether the process ended within `within`; `None` when the wait itself failed.
    pub(super) fn wait_exit(fd: &OwnedFd, within: Duration) -> Option<bool> {
        let timeout = Timespec {
            tv_sec: i64::try_from(within.as_secs()).ok()?,
            tv_nsec: within.subsec_nanos().into(),
        };
        let mut fds = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(_) => Some(fds[0].revents().contains(PollFlags::IN)),
            Err(_) => None,
        }
    }
}

/// No process info for `pid`: gone only when the OS says no such process; anything else is
/// unknown.
fn os_gone(pid: u32) -> Seen {
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return Seen::Unknown;
        };
        match nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None) {
            Err(nix::errno::Errno::ESRCH) => Seen::Gone,
            _ => Seen::Unknown,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Seen::Unknown
    }
}

/// How one recorded process ended up, as `PROJECT.PROCESS.STOPPED` says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stopped {
    /// It ended when asked, within the wait.
    Stopped,
    /// It was still running after the wait and was ended.
    Killed,
    /// It had already ended (or was recorded under another boot and is not running).
    AlreadyGone,
    /// Another process now has its id (a different start time): left alone.
    Reused,
    /// The OS could not say whether it is the recorded process (no start time, no boot id):
    /// left alone, its record open.
    Unverifiable,
    /// The record names a process Tamma never signals (0, 1 or the daemon): left alone.
    Refused,
    /// The OS refused the signal.
    SignalFailed,
    /// Still running after the wait (the flow does not kill, or the kill did not show), or a
    /// process of its group still runs.
    StillRunning,
    /// Its run came back (a retry, a resume) after the list: left alone, its record open.
    KeptLive,
}

impl Stopped {
    /// The record's `end` once the process is known to be gone or not ours; `None` keeps it
    /// open.
    fn end(self) -> Option<&'static str> {
        match self {
            Self::Stopped => Some("stopped"),
            Self::Killed => Some("killed"),
            Self::AlreadyGone => Some("gone"),
            Self::Reused => Some("reused"),
            Self::Refused => Some("refused"),
            Self::Unverifiable | Self::SignalFailed | Self::StillRunning | Self::KeptLive => None,
        }
    }

    const ALL: [Stopped; 9] = [
        Self::Stopped,
        Self::Killed,
        Self::AlreadyGone,
        Self::Reused,
        Self::Unverifiable,
        Self::Refused,
        Self::SignalFailed,
        Self::StillRunning,
        Self::KeptLive,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Killed => "killed",
            Self::AlreadyGone => "already_gone",
            Self::Reused => "reused",
            Self::Unverifiable => "unverifiable",
            Self::Refused => "refused",
            Self::SignalFailed => "signal_failed",
            Self::StillRunning => "still_running",
            Self::KeptLive => "kept_live",
        }
    }
}

/// Who a recorded process was started for: always a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessOwner<'a> {
    pub project_id: &'a str,
    /// The run that started it: while that run is live the flow leaves it alone.
    pub workflow_id: &'a str,
    pub thread_id: Option<&'a str>,
}

/// One open record of `recorded_processes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRow {
    pub id: i64,
    pub project_id: String,
    pub workflow_id: String,
    pub thread_id: Option<String>,
    pub kind: ProcessKind,
    pub pid: u32,
    pub start_time: u64,
    /// The boot it was recorded in; `None` when it could not be read then.
    pub boot_id: Option<String>,
    /// Tamma started it leading a process group of its own.
    pub group: bool,
    /// The session it was in when recorded; `None` when the OS did not say.
    pub session: Option<u32>,
}

/// An open record: dropping it closes the record (`exited`, `PROJECT.PROCESS.CLOSED`), so the
/// guard that ends the program holds it and drops it after the program is gone.
#[derive(Debug)]
pub struct RecordedProcess {
    wf: Workflows,
    id: i64,
    project_id: String,
    workflow_id: String,
    kind: ProcessKind,
}

impl Drop for RecordedProcess {
    fn drop(&mut self) {
        let now = self.wf.now();
        if let Err(e) = self.wf.tx(|tx| {
            let closed = tx.execute(
                "UPDATE recorded_processes SET ended_at = ?2, end_reason = 'exited'
                 WHERE id = ?1 AND ended_at IS NULL",
                params![self.id, now],
            )?;
            // A record the flow already closed has its own event.
            if closed == 1 {
                ev(
                    CLOSED_EVENT,
                    json!({
                        "project_id": self.project_id,
                        "projectId": self.project_id,
                        "workflowId": self.workflow_id,
                        "recordId": self.id,
                        "kind": self.kind,
                        "end": "exited",
                    }),
                )
                .tag("projectId", &self.project_id)
                .tag("workflowId", &self.workflow_id)
                .emit(tx)?;
            }
            Ok(())
        }) {
            // The record stays open: the flow finds the process gone and closes it then.
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "recorded process not closed"
            );
        }
    }
}

/// Records what a run starts: the [`RecordSink`] the engine installs while it drives a run.
#[derive(Debug, Clone)]
pub struct RunRecorder {
    wf: Workflows,
    workflow_id: String,
}

impl RecordSink for RunRecorder {
    fn record(&self, spawned: &Spawned) -> Option<Box<dyn std::any::Any + Send>> {
        let recorded = self
            .wf
            .owner_of_run(&self.workflow_id)
            .and_then(|owner| match owner {
                Some((project_id, thread_id)) => self.wf.record_process(
                    ProcessOwner {
                        project_id: &project_id,
                        workflow_id: &self.workflow_id,
                        thread_id: thread_id.as_deref(),
                    },
                    spawned,
                ),
                None => Ok(None),
            });
        match recorded {
            Ok(held) => held.map(|h| Box::new(h) as Box<dyn std::any::Any + Send>),
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "started process not recorded"
                );
                None
            }
        }
    }
}

/// Whether a process id is one Tamma never records or signals.
fn never_signalled(pid: u32) -> bool {
    pid <= 1 || pid == std::process::id()
}

fn as_db(n: u64) -> Option<i64> {
    i64::try_from(n).ok()
}

/// Whether a run is going, whichever engine runs it: SQL over a row's `workflow_id` (`p`).
const RUN_LIVE: &str = "(EXISTS (SELECT 1 FROM workflows w WHERE w.workflow_id = p.workflow_id
       AND w.status IN ('running', 'waiting', 'escalated', 'pending'))
   OR EXISTS (SELECT 1 FROM dev_runs d WHERE d.run_id = p.workflow_id AND d.status = 'active')
   OR EXISTS (SELECT 1 FROM requirements_runs r WHERE r.run_id = p.workflow_id
       AND r.status = 'active'))";

/// Whether a record's run still holds it, over a row `p`, with `:sweep` and `:instance` bound:
/// its run is live ([`RUN_LIVE`]); in a run of the start sweep, only when this instance made the
/// record. After a restart no process of the old daemon belongs to a live turn. Only the daemon
/// calls `recover`, so only the daemon sweeps.
const HELD: &str = "((:sweep = 0 OR p.instance_id IS :instance) AND {RUN_LIVE})";

fn held() -> String {
    HELD.replace("{RUN_LIVE}", RUN_LIVE)
}

const ROW_COLUMNS: &str = "p.id, p.project_id, p.workflow_id, p.thread_id, p.kind, p.pid,
     p.start_time, p.boot_id, p.process_group, p.session_id";

/// Reads a row selected with [`ROW_COLUMNS`] first; `None` for one this build cannot read.
fn row_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<RecordedRow>> {
    let kind: String = r.get(4)?;
    let pid: i64 = r.get(5)?;
    let start: i64 = r.get(6)?;
    let (Some(kind), Ok(pid), Ok(start_time)) = (
        ProcessKind::parse(&kind),
        u32::try_from(pid),
        u64::try_from(start),
    ) else {
        return Ok(None);
    };
    Ok(Some(RecordedRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        workflow_id: r.get(2)?,
        thread_id: r.get(3)?,
        kind,
        pid,
        start_time,
        boot_id: r.get(7)?,
        group: r.get(8)?,
        session: r
            .get::<_, Option<i64>>(9)?
            .and_then(|s| u32::try_from(s).ok()),
    }))
}

/// What `processes.list` picked.
struct Picked {
    ids: Vec<i64>,
    /// The records left alone because their run holds them.
    kept: BTreeSet<i64>,
    limited: bool,
}

/// What may happen to one record, decided before anything is signalled.
enum Check {
    Done(Stopped),
    Signal(Target),
}

/// Checks one record under the floors: the id, the start time and the boot must match.
fn check(control: &dyn ProcessControl, row: &RecordedRow, boot: Option<&str>) -> Check {
    if never_signalled(row.pid) {
        return Check::Done(Stopped::Refused);
    }
    match (row.boot_id.as_deref(), boot) {
        // Recorded under another boot: that process ended with it, unless a process with its
        // id and start time still runs. The boot id then changed under it (macOS derives it
        // from the clock), so it cannot be matched: left alone, its record open.
        (Some(then), Some(now)) if then != now => {
            return Check::Done(if control.seen(row.pid) == Seen::Alive(row.start_time) {
                Stopped::Unverifiable
            } else {
                Stopped::AlreadyGone
            })
        }
        (Some(_), Some(_)) => {}
        _ => return Check::Done(Stopped::Unverifiable),
    }
    match control.seen(row.pid) {
        // The leader of a group Tamma made has ended, but the group may not have: its id names
        // no other group while it has a member, so the group is stopped by its id.
        Seen::Gone if row.group => match control.group_alive(row.pid) {
            Some(false) => Check::Done(Stopped::AlreadyGone),
            Some(true) => match group_by_id(control, row) {
                Ok(()) => Check::Signal(Target {
                    pid: row.pid,
                    group: true,
                }),
                Err(how) => Check::Done(how),
            },
            None => Check::Done(Stopped::StillRunning),
        },
        Seen::Gone => Check::Done(Stopped::AlreadyGone),
        Seen::Unknown => Check::Done(Stopped::Unverifiable),
        Seen::Alive(start) if start != row.start_time => Check::Done(Stopped::Reused),
        // The group only when Tamma created it and the recorded process still leads it.
        Seen::Alive(_) => Check::Signal(Target {
            pid: row.pid,
            group: row.group && control.group_of(row.pid) == Some(row.pid),
        }),
    }
}

/// What one `processes.stop` step may still wait, all waits together ([`Ceilings::total_stop_ms`]).
/// A wait is charged in full when it is granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopBudget {
    left_ms: u64,
}

impl StopBudget {
    pub fn new(total_ms: u64) -> Self {
        Self {
            left_ms: total_ms.min(CEILINGS.total_stop_ms),
        }
    }

    fn take(&mut self, ms: u64) -> Duration {
        let granted = ms.min(self.left_ms);
        self.left_ms -= granted;
        Duration::from_millis(granted)
    }
}

/// When a signal failed because no such process is there any more (`ESRCH`, or the id now
/// names another process), how the recorded process is seen now; `None` for any other failure.
fn exited_meanwhile(
    control: &dyn ProcessControl,
    row: &RecordedRow,
    e: &std::io::Error,
) -> Option<Seen> {
    #[cfg(unix)]
    let no_such = e.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32);
    #[cfg(not(unix))]
    let no_such = false;
    if !(no_such || e.kind() == std::io::ErrorKind::NotFound) {
        return None;
    }
    match control.seen(row.pid) {
        Seen::Alive(start) if start == row.start_time => None,
        Seen::Alive(_) => Some(Seen::Gone),
        seen => Some(seen),
    }
}

/// The floor on the group-by-id path, taken once a group's leader has ended: never the daemon's
/// own group or process, and only a group whose every running process started at or after the
/// record's leader and is in the session the leader was recorded in. Otherwise nothing is sent:
/// `refused` for the daemon's; `unverifiable` for a process older than the leader, one in
/// another session (a `setsid` launcher that ended and left a process in a later group with
/// that id), one whose start or session cannot be read, and a record with no session.
///
/// Not covered: a later group that took the id in the same session, all of whose processes
/// started after the leader. For that, process ids must come round to the leader's again in
/// that session while the record is open.
fn group_by_id(
    control: &dyn ProcessControl,
    row: &RecordedRow,
) -> std::result::Result<(), Stopped> {
    if never_signalled(row.pid) || own_group() == Some(row.pid) {
        return Err(Stopped::Refused);
    }
    let Some(session) = row.session else {
        return Err(Stopped::Unverifiable);
    };
    match (
        control.group_started_since(row.pid, row.start_time),
        control.group_in_session(row.pid, session),
    ) {
        (Some(true), Some(true)) => Ok(()),
        _ => Err(Stopped::Unverifiable),
    }
}

/// The daemon's own process group.
fn own_group() -> Option<u32> {
    #[cfg(unix)]
    {
        u32::try_from(nix::unistd::getpgrp().as_raw()).ok()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// How a signal reaches a cleared target now, looked at right before it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// The recorded process, still the same one ([`ProcessControl::signal`]).
    Leader,
    /// Its group by id: the leader has ended, a process of the group runs, and the group passed
    /// [`group_by_id`].
    GroupById,
}

/// How a signal to `row` goes now, or, when nothing is sent, what the target is. `ended` is
/// what a target found gone is called.
fn route(
    control: &dyn ProcessControl,
    row: &RecordedRow,
    target: Target,
    ended: Stopped,
) -> std::result::Result<Via, Stopped> {
    match control.seen(row.pid) {
        Seen::Alive(start) if start == row.start_time => Ok(Via::Leader),
        Seen::Gone if target.group => match control.group_alive(row.pid) {
            Some(true) => group_by_id(control, row).map(|()| Via::GroupById),
            Some(false) => Err(ended),
            None => Err(Stopped::StillRunning),
        },
        Seen::Unknown => Err(Stopped::Unverifiable),
        // Gone, or its id now names another process: a group that had a member would have
        // kept the id, so nothing of it runs.
        Seen::Alive(_) | Seen::Gone => Err(ended),
    }
}

/// Sends `signal` the way `via` says.
fn send(
    control: &dyn ProcessControl,
    row: &RecordedRow,
    target: Target,
    via: Via,
    signal: Signal,
) -> std::io::Result<()> {
    match via {
        Via::Leader => control.signal(target, row.start_time, signal),
        Via::GroupById => control.signal_group(row.pid, signal),
    }
}

/// What a signal that failed means. `ended` is what a target found gone is called.
fn after_failed_signal(
    control: &dyn ProcessControl,
    row: &RecordedRow,
    target: Target,
    e: &std::io::Error,
    ended: Stopped,
) -> Stopped {
    match exited_meanwhile(control, row, e) {
        Some(Seen::Unknown) => Stopped::Unverifiable,
        Some(_) if target.group && control.group_alive(row.pid) != Some(false) => {
            Stopped::StillRunning
        }
        Some(_) => ended,
        None => Stopped::SignalFailed,
    }
}

/// Whether a target is known to be gone within `within`: the process, and for a group every
/// process of it. A group with a process left is never gone.
fn gone_within(
    control: &dyn ProcessControl,
    row: &RecordedRow,
    target: Target,
    within: Duration,
) -> bool {
    let deadline = Instant::now() + within;
    control.wait_gone(row.pid, row.start_time, within)
        && (!target.group
            || control.wait_group_gone(row.pid, deadline.saturating_duration_since(Instant::now())))
}

/// A recorded process and how it is to be stopped.
pub type StopTarget<'a> = (&'a RecordedRow, Target);

/// Stops a batch of processes [`check`] cleared: asks each one (`TERM`), waits once for all of
/// them, then ends those still running (`KILL`) when the flow says so and enough of `budget`
/// is left to see the kill land. Right before each signal the target is looked at again
/// ([`route`]) and its run asked again (`run_ended`: a run that came back keeps its process,
/// `kept_live`). Each signal is sent only once `intend` wrote its intent: a `TERM`'s per target,
/// after its run was asked and only when the `TERM` would reach it; a kill's once for the batch,
/// for every target that would get one. A target whose intent cannot be written gets nothing.
/// A group counts as stopped only once no process of it runs. The waits come out of `budget`.
pub fn stop_batch(
    control: &dyn ProcessControl,
    batch: &[StopTarget<'_>],
    ask: &StopParams,
    budget: &mut StopBudget,
    run_ended: &dyn Fn(&RecordedRow) -> bool,
    intend: &mut dyn FnMut(&[StopTarget<'_>], Signal) -> bool,
) -> Vec<Stopped> {
    let ask = ask.clamped();
    let mut out: Vec<Option<Stopped>> = vec![None; batch.len()];
    for (i, (row, target)) in batch.iter().enumerate() {
        if !run_ended(row) {
            out[i] = Some(Stopped::KeptLive);
            continue;
        }
        let via = match route(control, row, *target, Stopped::AlreadyGone) {
            Ok(via) => via,
            Err(how) => {
                out[i] = Some(how);
                continue;
            }
        };
        if !intend(&[(row, *target)], Signal::Term) {
            out[i] = Some(Stopped::StillRunning);
            continue;
        }
        out[i] = match send(control, row, *target, via, Signal::Term) {
            Ok(()) => None,
            Err(e) => Some(after_failed_signal(
                control,
                row,
                *target,
                &e,
                Stopped::AlreadyGone,
            )),
        };
    }
    let deadline = Instant::now() + budget.take(ask.grace_ms);
    for (i, (row, target)) in batch.iter().enumerate() {
        if out[i].is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if gone_within(control, row, *target, left) {
                out[i] = Some(Stopped::Stopped);
            }
        }
    }
    // A kill is confirmed within what is left of the step's waits: with less than the grace
    // floor left, nothing is killed and the process is said to be still running.
    let may_kill = ask.kill_after_grace && budget.left_ms >= MIN_GRACE_MS;
    let mut planned = vec![false; batch.len()];
    for (i, (row, target)) in batch.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        if !run_ended(row) {
            out[i] = Some(Stopped::KeptLive);
        } else if !may_kill {
            out[i] = Some(Stopped::StillRunning);
        } else {
            match route(control, row, *target, Stopped::Stopped) {
                Err(how) => out[i] = Some(how),
                Ok(_) => planned[i] = true,
            }
        }
    }
    // The intent first, for every target a kill would reach: one whose intent cannot be
    // written is not sent.
    let to_kill: Vec<StopTarget<'_>> = batch
        .iter()
        .zip(&planned)
        .filter(|(_, p)| **p)
        .map(|((row, target), _)| (*row, *target))
        .collect();
    if !to_kill.is_empty() && !intend(&to_kill, Signal::Kill) {
        for (i, p) in planned.iter_mut().enumerate() {
            if *p {
                *p = false;
                out[i] = Some(Stopped::StillRunning);
            }
        }
    }
    let mut killed = vec![false; batch.len()];
    for (i, (row, target)) in batch.iter().enumerate() {
        if !planned[i] {
            continue;
        }
        // Looked at again right before the kill: its run, its id and its group.
        if !run_ended(row) {
            out[i] = Some(Stopped::KeptLive);
            continue;
        }
        let via = match route(control, row, *target, Stopped::Stopped) {
            Ok(via) => via,
            Err(how) => {
                out[i] = Some(how);
                continue;
            }
        };
        out[i] = match send(control, row, *target, via, Signal::Kill) {
            Ok(()) => {
                killed[i] = true;
                None
            }
            // It ended on its own after the wait, before the kill reached it.
            Err(e) => Some(after_failed_signal(
                control,
                row,
                *target,
                &e,
                Stopped::Stopped,
            )),
        };
    }
    if !killed.contains(&true) {
        return out
            .into_iter()
            .map(|o| o.unwrap_or(Stopped::StillRunning))
            .collect();
    }
    // Charged only when a kill was sent.
    let deadline = Instant::now() + budget.take(ask.kill_confirm_ms);
    for (i, (row, target)) in batch.iter().enumerate() {
        if !killed[i] {
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        out[i] = Some(if gone_within(control, row, *target, left) {
            Stopped::Killed
        } else if !target.group && control.seen(row.pid) == Seen::Unknown {
            Stopped::Unverifiable
        } else {
            Stopped::StillRunning
        });
    }
    out.into_iter()
        .map(|o| o.unwrap_or(Stopped::StillRunning))
        .collect()
}

impl Workflows {
    /// Installs the OS calls the stop primitives make (tests give their own).
    pub fn set_process_control(&self, control: Arc<dyn ProcessControl>) {
        *crate::service::lock(&self.process_control) = Some(control);
    }

    pub(crate) fn process_control(&self) -> Arc<dyn ProcessControl> {
        crate::service::lock(&self.process_control)
            .clone()
            .unwrap_or_else(|| Arc::new(OsProcesses))
    }

    /// What records the programs run `workflow_id` starts.
    pub fn run_recorder(&self, workflow_id: &str) -> Arc<dyn RecordSink> {
        Arc::new(RunRecorder {
            wf: self.clone(),
            workflow_id: workflow_id.to_owned(),
        })
    }

    /// The project and thread of a run, whichever engine runs it; `None` for no such run.
    pub(crate) fn owner_of_run(
        &self,
        workflow_id: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        self.read(|c| {
            let workflow = c
                .query_row(
                    "SELECT project_id, params FROM workflows WHERE workflow_id = ?1",
                    [workflow_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((project, params)) = workflow {
                let params: Value = serde_json::from_str(&params).unwrap_or_default();
                return Ok(Some((
                    project,
                    params["thread_id"].as_str().map(str::to_owned),
                )));
            }
            for table in ["dev_runs", "requirements_runs"] {
                let run = c
                    .query_row(
                        &format!("SELECT project_id, thread_id FROM {table} WHERE run_id = ?1"),
                        [workflow_id],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                    )
                    .optional()?;
                if run.is_some() {
                    return Ok(run);
                }
            }
            Ok(None)
        })
    }

    /// Whether run `workflow_id` is going, whichever engine runs it.
    pub(crate) fn run_is_live(&self, workflow_id: &str) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT {RUN_LIVE} FROM (SELECT ?1 AS workflow_id) p"),
                [workflow_id],
                |r| r.get(0),
            )?)
        })
    }

    /// Records a program Tamma started for `owner`'s run, with `PROJECT.PROCESS.RECORDED`.
    /// Nothing is recorded (and so nothing can be stopped later) without a start time, or for a
    /// process Tamma never signals.
    pub fn record_process(
        &self,
        owner: ProcessOwner<'_>,
        spawned: &Spawned,
    ) -> Result<Option<RecordedProcess>> {
        let pid = spawned.pid();
        if never_signalled(pid) || owner.project_id.is_empty() || owner.workflow_id.is_empty() {
            return Ok(None);
        }
        let control = self.process_control();
        let Some(start) = (match control.seen(pid) {
            Seen::Alive(start) => as_db(start),
            Seen::Gone | Seen::Unknown => None,
        }) else {
            return Ok(None);
        };
        let kind = spawned.kind();
        // Without this boot's id a later stop could not tell the process from one with the
        // same id and start time after a restart: nothing is recorded, and that is said.
        let Some(boot) = control.boot_id() else {
            self.tx(|tx| {
                ev(
                    NOT_RECORDED_EVENT,
                    json!({
                        "project_id": owner.project_id,
                        "projectId": owner.project_id,
                        "workflowId": owner.workflow_id,
                        "threadId": owner.thread_id,
                        "kind": kind,
                        "reason": "boot_unknown",
                    }),
                )
                .tag("projectId", owner.project_id)
                .tag("workflowId", owner.workflow_id)
                .emit(tx)
            })?;
            return Ok(None);
        };
        // The session it is in: a later stop through its group's id signals only a group whose
        // running processes are all in it ([`group_by_id`]).
        let session = control.session_of(pid);
        let now = self.now();
        let id = self.tx(|tx| {
            tx.execute(
                "INSERT INTO recorded_processes
                   (project_id, workflow_id, thread_id, kind, pid, start_time, boot_id,
                    process_group, recorded_at, instance_id, session_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    owner.project_id,
                    owner.workflow_id,
                    owner.thread_id,
                    kind.as_str(),
                    pid,
                    start,
                    boot,
                    spawned.group(),
                    now,
                    self.instance_id,
                    session
                ],
            )?;
            let id = tx.last_insert_rowid();
            ev(
                RECORDED_EVENT,
                json!({
                    "project_id": owner.project_id,
                    "projectId": owner.project_id,
                    "workflowId": owner.workflow_id,
                    "threadId": owner.thread_id,
                    "recordId": id,
                    "kind": kind,
                    "group": spawned.group(),
                }),
            )
            .tag("projectId", owner.project_id)
            .tag("workflowId", owner.workflow_id)
            .emit(tx)?;
            Ok(id)
        })?;
        Ok(Some(RecordedProcess {
            wf: self.clone(),
            id,
            project_id: owner.project_id.to_owned(),
            workflow_id: owner.workflow_id.to_owned(),
            kind,
        }))
    }

    /// The open records of `project_id`, oldest first, each with whether its run holds it
    /// ([`HELD`]; `sweep` for a run of the start sweep).
    fn open_records(&self, project_id: &str, sweep: bool) -> Result<Vec<(RecordedRow, bool)>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {ROW_COLUMNS}, {} AS held FROM recorded_processes p
                 WHERE p.project_id = :project AND p.ended_at IS NULL ORDER BY p.id",
                held()
            ))?;
            let rows = stmt
                .query_map(
                    rusqlite::named_params! {
                        ":project": project_id,
                        ":sweep": sweep,
                        ":instance": self.instance_id,
                    },
                    |r| Ok((row_of(r)?, r.get::<_, bool>("held")?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(row, live)| Some((row?, live)))
                .collect())
        })
    }

    /// The open records, newest first, at most `cap` of each project's, so one project's
    /// many records never push another's out; whether any project had more.
    pub(crate) fn recorded_open(&self, cap: usize) -> Result<(Vec<RecordedRow>, bool)> {
        let cap = i64::try_from(cap).unwrap_or(i64::MAX);
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {ROW_COLUMNS}, ranked.n AS rank FROM recorded_processes p
                 JOIN (SELECT id, ROW_NUMBER() OVER
                         (PARTITION BY project_id ORDER BY id DESC) AS n
                       FROM recorded_processes WHERE ended_at IS NULL) ranked
                   ON ranked.id = p.id
                 WHERE ranked.n <= ?1 + 1 ORDER BY p.id DESC"
            ))?;
            let rows = stmt
                // By name: the row's columns grow.
                .query_map([cap], |r| Ok((row_of(r)?, r.get::<_, i64>("rank")?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let limited = rows.iter().any(|(_, n)| *n > cap);
            Ok((
                rows.into_iter()
                    .filter(|(_, n)| *n <= cap)
                    .filter_map(|(row, _)| row)
                    .collect(),
                limited,
            ))
        })
    }

    /// Installs the thread runtime's threads (see [`ThreadStates`]).
    pub fn set_thread_states(&self, threads: Arc<dyn ThreadStates>) {
        *crate::service::lock(&self.thread_states) = Some(threads);
    }

    /// Whether an open record still has an owner that goes on: its run is live, or it is of a
    /// kind the flow lets a thread keep (`kept_by_thread`) and its thread goes on. A thread that cannot be looked up (no thread runtime, or
    /// an error) counts as going on: nothing is stopped on a guess.
    fn still_owned(&self, row: &RecordedRow, run_live: bool, ask: &ListParams) -> bool {
        if run_live {
            return true;
        }
        if !ask.kept_by_thread.contains(&row.kind) {
            return false;
        }
        let Some(thread) = row.thread_id.as_deref() else {
            return false;
        };
        let Some(threads) = crate::service::lock(&self.thread_states).clone() else {
            return true;
        };
        match threads.is_open(thread) {
            Ok(Some(open)) => open,
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(error = %e, "whether a recorded program's thread goes on was not read");
                true
            }
        }
    }

    /// One open record of `project_id`, by its id, with whether its run holds it ([`HELD`]),
    /// read together: a run that came back after the list (a retry, a resume) keeps its process.
    fn open_record(
        &self,
        project_id: &str,
        id: i64,
        sweep: bool,
    ) -> Result<Option<(RecordedRow, bool)>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {ROW_COLUMNS}, {} AS held FROM recorded_processes p
                     WHERE p.id = :id AND p.project_id = :project AND p.ended_at IS NULL",
                    held()
                ),
                rusqlite::named_params! {
                    ":id": id,
                    ":project": project_id,
                    ":sweep": sweep,
                    ":instance": self.instance_id,
                },
                |r| {
                    let live: bool = r.get("held")?;
                    Ok(row_of(r)?.map(|row| (row, live)))
                },
            )
            .optional()?
            .flatten())
        })
    }

    /// Whether record `id`'s run still holds it ([`HELD`]); a record no longer open is not held.
    fn record_held(&self, id: i64, sweep: bool) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {} FROM recorded_processes p WHERE p.id = :id",
                    held()
                ),
                rusqlite::named_params! {
                    ":id": id,
                    ":sweep": sweep,
                    ":instance": self.instance_id,
                },
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
        })
    }

    /// Whether `wf`'s stops are the start sweep's ([`Self::start_stop_on_run_end`]).
    fn is_start_sweep(&self, wf: &WorkflowRow) -> bool {
        crate::service::lock(&self.start_sweeps).contains(&wf.project_id)
    }

    /// The open records of `project_id` the flow asks for whose owner has ended (the run, and
    /// the thread for a kind it keeps), leaving out `skip`.
    fn pick(
        &self,
        project_id: &str,
        ask: &ListParams,
        skip: &BTreeSet<i64>,
        sweep: bool,
    ) -> Result<Picked> {
        let ask = ask.clamped();
        let mut picked = Picked {
            ids: Vec::new(),
            kept: BTreeSet::new(),
            limited: false,
        };
        for (row, live) in self.open_records(project_id, sweep)? {
            if !ask.kinds.contains(&row.kind) || skip.contains(&row.id) {
                continue;
            }
            if self.still_owned(&row, live, &ask) {
                picked.kept.insert(row.id);
            } else if picked.ids.len() >= ask.max_processes as usize {
                picked.limited = true;
            } else {
                picked.ids.push(row.id);
            }
        }
        Ok(picked)
    }

    /// How many records a stop listing with `ask` can act on now: the ones it would pick whose
    /// process can be verified. A record it would leave open unsignalled is not one.
    pub(crate) fn stoppable(&self, project_id: &str, ask: &ListParams) -> Result<usize> {
        let control = self.process_control();
        let boot = control.boot_id();
        let mut n = 0;
        for id in self.pick(project_id, ask, &BTreeSet::new(), false)?.ids {
            if let Some((row, _)) = self.open_record(project_id, id, false)? {
                let check = check(&*control, &row, boot.as_deref());
                n += usize::from(!matches!(check, Check::Done(Stopped::Unverifiable)));
            }
        }
        Ok(n)
    }

    /// `processes.list`: the project's open records the flow asks for. A read: nothing changes.
    pub(crate) fn processes_list(&self, wf: &WorkflowRow, ask: &ListParams) -> Result<Step> {
        let ask = ask.clamped();
        let sweep = self.is_start_sweep(wf);
        let picked = self.pick(&wf.project_id, &ask, &BTreeSet::new(), sweep)?;
        Ok(done(json!({
            "outcome": outcome::LISTED,
            "picked": picked.ids,
            "count": picked.ids.len(),
            "kept_live": picked.kept.len(),
            // Which records were kept, so a later pass counts each once.
            "kept": picked.kept,
            "limited": picked.limited,
            // What `processes.stop` lists again with.
            "applied": ask,
        })))
    }

    /// `processes.stop`: stops the records `processes.list` picked (`listed`) under the floors
    /// in this module's header, in one batch. Then it lists again, for records a run that
    /// ended meanwhile left open, until none is new or [`Ceilings::passes`] is reached. Each
    /// process is a `STOPPING` event before any signal and a `STOPPED` event after.
    pub(crate) fn processes_stop(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        stamp: &FlowStamp,
        listed: &Value,
        ask: &StopParams,
    ) -> Result<Step> {
        let ask = ask.clamped();
        let list: ListParams = serde_json::from_value(listed["applied"].clone()).map_err(|_| {
            WorkflowError::invalid("processes.stop needs the output of processes.list before it")
        })?;
        let mut ids: Vec<i64> = listed["picked"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let control = self.process_control();
        let mut budget = StopBudget::new(ask.total_wait_ms);
        let mut tried = BTreeSet::new();
        let mut counts = serde_json::Map::new();
        let mut passes = 0;
        // Records a run held when listed, any a later pass finds held, and any whose run came
        // back before its signal: one set, so each counts once.
        let listed_kept: BTreeSet<i64> = listed["kept"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let mut kept = listed_kept.clone();
        loop {
            passes += 1;
            tried.extend(ids.iter().copied());
            for (id, how) in self.stop_records(
                wf,
                stage_id,
                stamp,
                &ids,
                &list,
                &ask,
                &*control,
                &mut budget,
            )? {
                if how == Stopped::KeptLive {
                    kept.insert(id);
                }
                let n = counts.entry(how.as_str()).or_insert(json!(0));
                *n = json!(n.as_u64().unwrap_or(0) + 1);
            }
            if passes >= ask.max_passes {
                break;
            }
            // A run that ended meanwhile joined this run of the flow: its records are new.
            let again = self.pick(&wf.project_id, &list, &tried, self.is_start_sweep(wf))?;
            kept.extend(again.kept);
            ids = again.ids;
            if ids.is_empty() {
                break;
            }
        }
        Ok(done(json!({
            "outcome": outcome::DONE,
            "counts": counts,
            "passes": passes,
            // Held by their run after the list, not when the list ran: when a later pass listed
            // them, or right before a signal.
            "kept_live_later": kept.difference(&listed_kept).count(),
            "applied": {
                "grace_ms": ask.grace_ms,
                "kill_after_grace": ask.kill_after_grace,
                "kill_confirm_ms": ask.kill_confirm_ms,
                "unverifiable_max_age_ms": ask.unverifiable_max_age_ms,
                "max_passes": ask.max_passes,
                "total_wait_ms": ask.total_wait_ms,
            },
        })))
    }

    /// One pass of `processes.stop` over the records `ids`.
    #[allow(clippy::too_many_arguments)]
    fn stop_records(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        stamp: &FlowStamp,
        ids: &[i64],
        list: &ListParams,
        ask: &StopParams,
        control: &dyn ProcessControl,
        budget: &mut StopBudget,
    ) -> Result<Vec<(i64, Stopped)>> {
        let boot = control.boot_id();
        let sweep = self.is_start_sweep(wf);
        let mut rows = Vec::new();
        for id in ids {
            // Read again: the record must still be open, the run's own project's, and its run
            // still ended.
            if let Some((row, live)) = self.open_record(&wf.project_id, *id, sweep)? {
                let check = if self.still_owned(&row, live, list) {
                    Check::Done(Stopped::KeptLive)
                } else {
                    check(control, &row, boot.as_deref())
                };
                rows.push((row, check));
            }
        }
        let payload = |row: &RecordedRow| {
            json!({
                "project_id": wf.project_id,
                "projectId": wf.project_id,
                "workflowId": wf.workflow_id,
                "stepId": stage_id,
                "flowId": stamp.flow_id,
                "flowVersion": stamp.flow_version,
                "trigger": stamp.trigger,
                "recordId": row.id,
                "kind": row.kind,
                "ownerWorkflowId": row.workflow_id,
            })
        };
        let batch: Vec<StopTarget<'_>> = rows
            .iter()
            .filter_map(|(row, check)| match check {
                Check::Signal(target) => Some((row, *target)),
                Check::Done(_) => None,
            })
            .collect();
        // The intent before each signal ([`stop_batch`]): one that cannot be written is not sent.
        let mut intend = |targets: &[StopTarget<'_>], signal: Signal| {
            let written = self.tx(|tx| {
                for (row, target) in targets {
                    let mut p = payload(row);
                    p["group"] = json!(target.group);
                    p["signal"] = json!(match signal {
                        Signal::Term => "term",
                        Signal::Kill => "kill",
                    });
                    ev(STOPPING_EVENT, p)
                        .tag("projectId", &wf.project_id)
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                }
                Ok(())
            });
            if let Err(e) = &written {
                tracing::warn!(error = %e, "processes.stop could not record a signal, so it sent none");
            }
            written.is_ok()
        };
        // Asked again right before each signal; a read that fails counts as live, and so does
        // a thread that keeps the record.
        let run_ended = |row: &RecordedRow| {
            matches!(self.record_held(row.id, sweep), Ok(false))
                && !self.still_owned(row, false, list)
        };
        let mut signalled =
            stop_batch(control, &batch, ask, budget, &run_ended, &mut intend).into_iter();
        let outcomes: Vec<(&RecordedRow, Stopped)> = rows
            .iter()
            .map(|(row, check)| match check {
                Check::Done(how) => (row, *how),
                Check::Signal(_) => (row, signalled.next().unwrap_or(Stopped::StillRunning)),
            })
            .collect();
        let now_ms = self.now_ms();
        let now = crate::service::rfc3339_ms(now_ms);
        let max_age = i64::try_from(ask.unverifiable_max_age_ms).unwrap_or(i64::MAX);
        let unverifiable_by = crate::service::rfc3339_ms(now_ms.saturating_sub(max_age));
        self.tx(|tx| {
            for (row, how) in &outcomes {
                if let Some(end) = how.end() {
                    tx.execute(
                        "UPDATE recorded_processes SET ended_at = ?2, end_reason = ?3
                         WHERE id = ?1 AND ended_at IS NULL",
                        params![row.id, now, end],
                    )?;
                }
                let mut p = payload(row);
                p["outcome"] = json!(how);
                ev(STOPPED_EVENT, p)
                    .tag("projectId", &wf.project_id)
                    .tag("workflowId", &wf.workflow_id)
                    .emit(tx)?;
                // Unverifiable for longer than the flow allows, counted from the first time
                // it could not be verified: the record is closed, the process left as it is.
                // A read that verifies the process starts the count again. Timestamps are UTC
                // RFC 3339, so text order is time order.
                if *how != Stopped::Unverifiable {
                    tx.execute(
                        "UPDATE recorded_processes SET unverifiable_since = NULL
                         WHERE id = ?1 AND ended_at IS NULL",
                        [row.id],
                    )?;
                    continue;
                }
                tx.execute(
                    "UPDATE recorded_processes
                     SET unverifiable_since = COALESCE(unverifiable_since, ?2)
                     WHERE id = ?1 AND ended_at IS NULL",
                    params![row.id, now],
                )?;
                if tx.execute(
                    "UPDATE recorded_processes SET ended_at = ?2, end_reason = 'aged_out'
                     WHERE id = ?1 AND ended_at IS NULL AND unverifiable_since <= ?3",
                    params![row.id, now, unverifiable_by],
                )? == 1
                {
                    let mut p = payload(row);
                    p["maxAgeMs"] = json!(ask.unverifiable_max_age_ms);
                    ev(AGED_OUT_EVENT, p)
                        .tag("projectId", &wf.project_id)
                        .tag("workflowId", &wf.workflow_id)
                        .emit(tx)?;
                }
            }
            Ok(())
        })?;
        Ok(outcomes
            .into_iter()
            .map(|(row, how)| (row.id, how))
            .collect())
    }

    /// `processes.report`: the run's result in counts, as `PROJECT.PROCESSES.STOPPED`.
    pub(crate) fn processes_report(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        stamp: &FlowStamp,
        listed: &Value,
        stopped: &Value,
    ) -> Result<Step> {
        let n = |how: Stopped| stopped["counts"][how.as_str()].as_u64().unwrap_or(0);
        let left = n(Stopped::Unverifiable) + n(Stopped::SignalFailed) + n(Stopped::StillRunning);
        let ended = n(Stopped::Stopped) + n(Stopped::Killed);
        let outcome = if left > 0 {
            outcome::PARTIAL
        } else if ended > 0 {
            outcome::STOPPED
        } else {
            outcome::NOTHING
        };
        let mut counts = serde_json::Map::new();
        for how in Stopped::ALL {
            counts.insert(how.as_str().into(), json!(n(how)));
        }
        self.tx(|tx| {
            ev(
                REPORT_EVENT,
                json!({
                    "project_id": wf.project_id,
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flowId": stamp.flow_id,
                    "flowVersion": stamp.flow_version,
                    "trigger": stamp.trigger,
                    "outcome": outcome,
                    "listed": listed["count"],
                    // One set of records across the list, the later passes and the signals.
                    "keptLive": listed["kept_live"].as_u64().unwrap_or(0)
                        + stopped["kept_live_later"].as_u64().unwrap_or(0),
                    "limited": listed["limited"],
                    "passes": stopped["passes"],
                    "counts": counts,
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({"outcome": outcome, "counts": counts})))
    }

    /// After a run ends: when it left recorded processes open, the stop flow starts for its
    /// project (`run-ended`). A run that starts none starts nothing.
    pub(crate) fn stop_left_processes(&self, workflow_id: &str) {
        let project: Result<Option<String>> = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id FROM recorded_processes
                 WHERE workflow_id = ?1 AND ended_at IS NULL LIMIT 1",
                [workflow_id],
                |r| r.get(0),
            )
            .optional()?)
        });
        let project = match project {
            Ok(Some(project)) => project,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "left processes not read"
                );
                return;
            }
        };
        self.start_stop_on_run_end(&project, false);
    }

    /// When Tamma starts: the stop flow starts once for each project with a process still
    /// recorded open by a run that ended. Such a process outlived the daemon that would have
    /// stopped it (a crash, or a follow-up of [`StopReruns`], which only memory holds), and no
    /// later run may end in its project. Without the flow nothing is stopped, an event says so,
    /// and the stop happens once when the host provides it.
    pub(crate) fn stop_left_processes_at_start(&self) {
        self.left_processes_due.store(true, Ordering::SeqCst);
        if !self.stop_left_processes_when_provided() {
            self.stop_left_processes_of_ended_runs();
        }
    }

    /// The stop a start still owes, once the stop flow is there; `false` without that flow.
    pub(crate) fn stop_left_processes_when_provided(&self) -> bool {
        if self.shared_flows().startable(STOP_FLOW).is_none() {
            return false;
        }
        if self.left_processes_due.swap(false, Ordering::SeqCst) {
            self.stop_left_processes_of_ended_runs();
        }
        true
    }

    /// The start sweep: projects with a record no run holds, counting a record an earlier
    /// instance made as held by none ([`HELD`]).
    fn stop_left_processes_of_ended_runs(&self) {
        let projects: Result<Vec<String>> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT DISTINCT p.project_id FROM recorded_processes p
                 WHERE p.ended_at IS NULL AND NOT {} ORDER BY p.project_id",
                held()
            ))?;
            let rows = stmt
                .query_map(
                    rusqlite::named_params! {":sweep": true, ":instance": self.instance_id},
                    |r| r.get(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        });
        match projects {
            Ok(projects) => {
                for project in projects {
                    self.start_stop_on_run_end(&project, true);
                }
            }
            Err(e) => tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "processes left before this start not read"
            ),
        }
    }

    /// Starts the stop flow for `project` on `run-ended`. A run of it already going answers
    /// the trigger, but may have listed before this run ended: the trigger then waits for that
    /// run's end, which starts one follow-up for all that wait ([`Self::stop_rerun_after`]).
    /// `sweep`: the start sweep's, whose runs count a record an earlier instance made as held by
    /// none, until a stop run of the project ends. Marked before the start, which a host driver
    /// may begin driving at once.
    fn start_stop_on_run_end(&self, project: &str, sweep: bool) {
        // Marked here only when not marked yet; cleared below unless a run of the flow started
        // or was joined, whose end clears it.
        let marked = sweep && crate::service::lock(&self.start_sweeps).insert(project.to_owned());
        // Waiting before the start looks for a run already going: one that answers it is live
        // after this, so its end finds this trigger.
        let trigger = crate::service::lock(&self.stop_reruns).wait(project);
        let started = self.shared_flow_run(
            json!({
                "flow_id": STOP_FLOW,
                "project_id": project,
                "trigger": trigger::RUN_ENDED,
                "wait": false,
            }),
            "tamma:run-end",
        );
        if started.as_ref().is_ok_and(|r| r["joined"] == true) {
            return;
        }
        // A run of its own (or none, for the reason given) answers it: nothing waits.
        crate::service::lock(&self.stop_reruns).drop_one(trigger);
        let mut going = false;
        let driven = started.and_then(|reply| {
            match (reply["workflow_id"].as_str(), reply["reason"].as_str()) {
                // Absent: nothing stops what the run left, and that is said.
                (_, Some(reason)) if crate::shared_flows::is_absent_reason(reason) => {
                    self.say_flow_unavailable(STOP_FLOW, Some(project), trigger::RUN_ENDED, reason)
                }
                // Present but refused (turned off in the store, or nesting too deep): said too,
                // and the stop is owed: the next flows that can start it sweep once
                // ([`Self::stop_left_processes_when_provided`]).
                (
                    _,
                    Some(
                        reason @ (crate::shared_flows::TURNED_OFF | crate::shared_flows::TOO_DEEP),
                    ),
                ) => {
                    self.left_processes_due.store(true, Ordering::SeqCst);
                    self.say_flow_unavailable(STOP_FLOW, Some(project), trigger::RUN_ENDED, reason)
                }
                (Some(id), _) if reply["skipped"] == false => {
                    // The start asked the host's driver to run it. Without one it runs on a thread
                    // of its own: never on the caller's, whose call a stop's waits would hold up.
                    let driven = if self.has_kicker() {
                        Ok(())
                    } else {
                        self.drive_stop_elsewhere(id)
                    };
                    going = driven.is_ok();
                    driven
                }
                _ => Ok(()),
            }
        });
        if marked && !going {
            crate::service::lock(&self.start_sweeps).remove(project);
        }
        if let Err(e) = driven {
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "process stop did not run"
            );
        }
    }

    /// Test harnesses only: from now on a stop run's driver is started by `spawn` (`None`: on a
    /// thread of its own, as in a shipped build).
    #[cfg(feature = "test-fixtures")]
    pub fn set_stop_spawner_for_tests(&self, spawn: Option<StopSpawner>) {
        *crate::service::lock(&self.stop_spawner_for_tests) = spawn;
    }

    /// Test harnesses only: whether a start sweep of `project` is going (its mark is set).
    #[cfg(feature = "test-fixtures")]
    pub fn start_sweep_marked_for_tests(&self, project: &str) -> bool {
        crate::service::lock(&self.start_sweeps).contains(project)
    }

    /// Drives stop run `id` on a thread of its own ([`Self::drive_stop_with`]).
    fn drive_stop_elsewhere(&self, id: &str) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if let Some(spawn) = crate::service::lock(&self.stop_spawner_for_tests).clone() {
            return self.drive_stop_with(id, &*spawn);
        }
        self.drive_stop_with(id, &on_a_thread_of_its_own)
    }

    /// Drives stop run `id` through what `spawn` starts. When `spawn` cannot start it, the run
    /// is failed: a later trigger must not join a run nobody drives.
    fn drive_stop_with(
        &self,
        id: &str,
        spawn: &dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> Result<()> {
        let (wf, run_id) = (self.clone(), id.to_owned());
        let started = spawn(Box::new(move || {
            if let Err(e) = wf.drive(&run_id) {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "process stop did not run"
                );
            }
        }))
        .map_err(|e| WorkflowError::internal(format!("process stop not started: {e}")));
        if let Err(e) = &started {
            let run = self.read(|c| crate::engine::load_workflow(c, id))?;
            self.fail_workflow(&run, e)?;
        }
        started
    }

    /// After a stop run ends: one follow-up for the triggers that waited for it, if any.
    pub(crate) fn stop_rerun_after(&self, workflow_id: &str) {
        let project: Result<Option<String>> = self.read(|c| {
            Ok(c.query_row(
                "SELECT project_id FROM workflows WHERE workflow_id = ?1 AND definition_id = ?2",
                params![workflow_id, STOP_FLOW],
                |r| r.get(0),
            )
            .optional()?)
        });
        match project {
            Ok(Some(project)) => {
                // The start sweep of the project ends with its run.
                crate::service::lock(&self.start_sweeps).remove(&project);
                if crate::service::lock(&self.stop_reruns).take(&project) {
                    self.start_stop_on_run_end(&project, false);
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "the follow-up of a stop run was not read"
            ),
        }
    }
}

/// Starts the driver of a stop run, off the caller's thread; an error when it cannot.
pub type StopSpawner = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync>;

/// How a stop run's driver starts in a shipped build: on a thread of its own.
fn on_a_thread_of_its_own(drive: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("tamma-process-stop".into())
        .spawn(drive)
        .map(drop)
}

/// `run-ended` triggers that came while a stop run of their project went on, until it ends.
#[derive(Debug, Default)]
pub(crate) struct StopReruns {
    next: u64,
    waiting: Vec<(u64, String)>,
}

impl StopReruns {
    /// Adds one trigger of `project`; its ticket.
    fn wait(&mut self, project: &str) -> u64 {
        self.next += 1;
        self.waiting.push((self.next, project.to_owned()));
        self.next
    }

    fn drop_one(&mut self, ticket: u64) {
        self.waiting.retain(|(t, _)| *t != ticket);
    }

    /// Takes every trigger of `project`; whether there was one.
    fn take(&mut self, project: &str) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|(_, p)| p != project);
        self.waiting.len() != before
    }
}

fn done(output: Value) -> Step {
    Step::Done {
        capture: None,
        document_id: None,
        output: Some(output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A scripted OS: what the process is now, what a signal makes of it, and every signal
    /// and wait.
    #[derive(Debug)]
    struct Fake {
        now: Mutex<Seen>,
        group: Option<u32>,
        /// What the process is after a `TERM` (`None`: unchanged).
        after_term: Option<Seen>,
        /// What the process is after a `KILL` (`None`: unchanged).
        after_kill: Option<Seen>,
        refuse_signals: bool,
        /// The process ends just before any signal reaches it: the signal fails with `ESRCH`.
        ends_before_signal: bool,
        boot: Option<String>,
        /// Whether the process's group has a process that runs (`None`: the OS cannot say).
        group_live: Mutex<Option<bool>>,
        /// What the group is after a `TERM` to it (`None`: unchanged).
        group_after_term: Option<Option<bool>>,
        /// What the group is after a `KILL` to it (`None`: unchanged).
        group_after_kill: Option<Option<bool>>,
        /// Whether every running process of the group started at or after its leader.
        members_since: Option<bool>,
        /// Whether every running process of the group is in the recorded session.
        members_in_session: Option<bool>,
        /// Every signal and wait, in the order they happened.
        log: Mutex<Vec<Op>>,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Op {
        Sent(Target, Signal),
        Waited(Duration),
    }

    impl Fake {
        fn alive(start: u64) -> Self {
            Self {
                now: Mutex::new(Seen::Alive(start)),
                group: None,
                after_term: None,
                after_kill: Some(Seen::Gone),
                refuse_signals: false,
                ends_before_signal: false,
                boot: Some("boot-1".into()),
                group_live: Mutex::new(Some(false)),
                group_after_term: None,
                group_after_kill: Some(Some(false)),
                members_since: Some(true),
                members_in_session: Some(true),
                log: Mutex::new(Vec::new()),
            }
        }
        fn log(&self) -> Vec<Op> {
            self.log.lock().unwrap().clone()
        }
        /// What a signal to the group does to it.
        fn group_gets(&self, signal: Signal) {
            let next = match signal {
                Signal::Term => self.group_after_term,
                Signal::Kill => self.group_after_kill,
            };
            if let Some(next) = next {
                *self.group_live.lock().unwrap() = next;
            }
        }
        /// A process leading a group Tamma made, with a member that goes on after a `TERM`.
        fn leader_with_a_member_that_traps_term(start: u64) -> Self {
            let mut os = Self::alive(start);
            os.group = Some(4242);
            os.after_term = Some(Seen::Gone);
            *os.group_live.lock().unwrap() = Some(true);
            os
        }
        fn sent(&self) -> Vec<(Target, Signal)> {
            self.log()
                .into_iter()
                .filter_map(|op| match op {
                    Op::Sent(t, s) => Some((t, s)),
                    Op::Waited(_) => None,
                })
                .collect()
        }
        fn waits(&self) -> Vec<Duration> {
            self.log()
                .into_iter()
                .filter_map(|op| match op {
                    Op::Waited(d) => Some(d),
                    Op::Sent(..) => None,
                })
                .collect()
        }
    }

    impl ProcessControl for Fake {
        fn seen(&self, _pid: u32) -> Seen {
            *self.now.lock().unwrap()
        }
        fn group_of(&self, _pid: u32) -> Option<u32> {
            self.group
        }
        fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()> {
            if self.ends_before_signal {
                *self.now.lock().unwrap() = Seen::Gone;
                #[cfg(unix)]
                return Err(std::io::Error::from_raw_os_error(
                    nix::errno::Errno::ESRCH as i32,
                ));
                #[cfg(not(unix))]
                return Err(std::io::ErrorKind::NotFound.into());
            }
            if self.refuse_signals || self.seen(target.pid) != Seen::Alive(start) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.log.lock().unwrap().push(Op::Sent(target, signal));
            let next = match signal {
                Signal::Term => self.after_term,
                Signal::Kill => self.after_kill,
            };
            if let Some(next) = next {
                *self.now.lock().unwrap() = next;
            }
            if target.group {
                self.group_gets(signal);
            }
            Ok(())
        }
        fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool {
            self.log.lock().unwrap().push(Op::Waited(within));
            self.seen(pid).gone_for(start)
        }
        fn group_alive(&self, _group: u32) -> Option<bool> {
            *self.group_live.lock().unwrap()
        }
        fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()> {
            if self.group_alive(group) != Some(true) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            let target = Target {
                pid: group,
                group: true,
            };
            self.log.lock().unwrap().push(Op::Sent(target, signal));
            self.group_gets(signal);
            Ok(())
        }
        fn wait_group_gone(&self, group: u32, _within: Duration) -> bool {
            self.group_alive(group) == Some(false)
        }
        fn group_started_since(&self, _group: u32, _start: u64) -> Option<bool> {
            self.members_since
        }
        fn session_of(&self, _pid: u32) -> Option<u32> {
            Some(SESSION)
        }
        fn group_in_session(&self, _group: u32, session: u32) -> Option<bool> {
            self.members_in_session.map(|all| all && session == SESSION)
        }
        fn boot_id(&self) -> Option<String> {
            self.boot.clone()
        }
    }

    const ASK: StopParams = StopParams {
        grace_ms: 5_000,
        kill_after_grace: true,
        kill_confirm_ms: 2_000,
        unverifiable_max_age_ms: 86_400_000,
        max_passes: 3,
        total_wait_ms: 40_000,
    };

    /// The session the scripted processes were recorded in.
    const SESSION: u32 = 7;

    fn row(pid: u32, start: u64, group: bool) -> RecordedRow {
        RecordedRow {
            id: 1,
            project_id: "proj".into(),
            workflow_id: "wf".into(),
            thread_id: None,
            kind: ProcessKind::Preview,
            pid,
            start_time: start,
            boot_id: Some("boot-1".into()),
            group,
            session: Some(SESSION),
        }
    }

    /// The whole stop of one record, as `processes.stop` does it.
    fn stop_one(os: &Fake, row: &RecordedRow, ask: &StopParams) -> Stopped {
        match check(os, row, os.boot.as_deref()) {
            Check::Done(how) => how,
            Check::Signal(target) => stop_batch(
                os,
                &[(row, target)],
                ask,
                &mut StopBudget::new(CEILINGS.total_stop_ms),
                &|_| true,
                &mut |_, _| true,
            )[0],
        }
    }

    #[test]
    fn a_reused_process_id_is_never_signalled() {
        // The id now belongs to a process started at another time.
        let os = Fake::alive(222);
        assert_eq!(stop_one(&os, &row(4242, 111, true), &ASK), Stopped::Reused);
        assert!(os.sent().is_empty());
    }

    #[test]
    fn an_id_whose_start_time_cannot_be_read_is_never_signalled() {
        let os = Fake::alive(1);
        *os.now.lock().unwrap() = Seen::Unknown;
        assert_eq!(
            stop_one(&os, &row(4242, 111, true), &ASK),
            Stopped::Unverifiable
        );
        assert!(os.sent().is_empty());
        assert_eq!(Stopped::Unverifiable.end(), None);
    }

    #[test]
    fn a_record_from_another_boot_is_gone_and_an_unknown_boot_is_never_signalled() {
        // The machine restarted since: a process with the id but another start time, or none,
        // is not the recorded one.
        let mut os = Fake::alive(222);
        os.boot = Some("boot-2".into());
        let old = row(4242, 111, false);
        assert_eq!(stop_one(&os, &old, &ASK), Stopped::AlreadyGone);
        for now in [Seen::Gone, Seen::Unknown] {
            *os.now.lock().unwrap() = now;
            assert_eq!(stop_one(&os, &old, &ASK), Stopped::AlreadyGone, "{now:?}");
        }
        // The same id and start time still run: the boot id changed under the process, so its
        // record is not closed as gone, and nothing is signalled.
        *os.now.lock().unwrap() = Seen::Alive(111);
        assert_eq!(stop_one(&os, &old, &ASK), Stopped::Unverifiable);
        // This boot cannot be read: nothing can be matched.
        os.boot = None;
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::Unverifiable
        );
        // Nor when the record has no boot.
        os.boot = Some("boot-1".into());
        let mut unbooted = row(4242, 111, false);
        unbooted.boot_id = None;
        assert_eq!(stop_one(&os, &unbooted, &ASK), Stopped::Unverifiable);
        assert!(os.sent().is_empty());
    }

    #[test]
    fn the_daemon_and_the_first_processes_are_never_signalled() {
        for pid in [0, 1, std::process::id()] {
            let os = Fake::alive(111);
            assert_eq!(stop_one(&os, &row(pid, 111, true), &ASK), Stopped::Refused);
            assert!(os.sent().is_empty());
        }
    }

    #[test]
    fn a_process_is_asked_first_and_ends_without_a_kill() {
        let mut os = Fake::alive(111);
        os.after_term = Some(Seen::Gone);
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::Stopped
        );
        assert_eq!(
            os.sent(),
            [(
                Target {
                    pid: 4242,
                    group: false
                },
                Signal::Term
            )]
        );
    }

    #[test]
    fn a_process_still_running_after_the_wait_is_killed() {
        let os = Fake::alive(111);
        assert_eq!(stop_one(&os, &row(4242, 111, false), &ASK), Stopped::Killed);
        let signals: Vec<Signal> = os.sent().into_iter().map(|(_, s)| s).collect();
        assert_eq!(signals, [Signal::Term, Signal::Kill]);
    }

    #[test]
    fn without_kill_after_grace_it_is_left_running_and_said_so() {
        let os = Fake::alive(111);
        let ask = StopParams {
            kill_after_grace: false,
            ..ASK
        };
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ask),
            Stopped::StillRunning
        );
        assert_eq!(os.sent().len(), 1);
    }

    #[test]
    fn the_group_is_signalled_only_when_tamma_made_it_and_the_process_leads_it() {
        let mut os = Fake::alive(111);
        os.group = Some(4242);
        stop_one(&os, &row(4242, 111, true), &ASK);
        assert!(os.sent().iter().all(|(t, _)| t.group));
        // It no longer leads its group: the process alone.
        let mut os = Fake::alive(111);
        os.group = Some(99);
        stop_one(&os, &row(4242, 111, true), &ASK);
        assert!(os.sent().iter().all(|(t, _)| !t.group));
        // Tamma did not start it leading a group: the process alone, even if it leads one now.
        let mut os = Fake::alive(111);
        os.group = Some(4242);
        stop_one(&os, &row(4242, 111, false), &ASK);
        assert!(os.sent().iter().all(|(t, _)| !t.group));
    }

    #[test]
    fn an_id_reused_during_the_wait_is_not_killed() {
        // Asked, it ended, and a new process took its id before the check before the kill.
        let mut os = Fake::alive(111);
        os.after_term = Some(Seen::Alive(999));
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::Stopped
        );
        assert_eq!(os.sent().len(), 1, "no kill: {:?}", os.sent());
    }

    #[test]
    fn a_process_the_os_stops_seeing_after_the_term_is_unverifiable_not_gone() {
        // After the `TERM` the OS cannot say: not counted gone, never killed, the record open.
        let mut os = Fake::alive(111);
        os.after_term = Some(Seen::Unknown);
        let how = stop_one(&os, &row(4242, 111, false), &ASK);
        assert_eq!(how, Stopped::Unverifiable);
        assert_eq!(os.sent().len(), 1, "{:?}", os.sent());
        assert_eq!(how.end(), None);
    }

    #[test]
    fn a_process_the_os_stops_seeing_after_the_kill_is_unverifiable_not_killed() {
        let mut os = Fake::alive(111);
        os.after_kill = Some(Seen::Unknown);
        let how = stop_one(&os, &row(4242, 111, false), &ASK);
        assert_eq!(how, Stopped::Unverifiable);
        assert_eq!(how.end(), None);
    }

    #[test]
    fn a_refused_signal_is_said_and_the_row_stays_open() {
        let mut os = Fake::alive(111);
        os.refuse_signals = true;
        let how = stop_one(&os, &row(4242, 111, false), &ASK);
        assert_eq!(how, Stopped::SignalFailed);
        assert_eq!(how.end(), None);
    }

    #[test]
    fn a_batch_is_asked_at_once_and_waited_for_once() {
        let os = Fake::alive(111);
        let (a, b) = (row(4242, 111, false), row(4343, 111, false));
        let target = |pid| Target { pid, group: false };
        let out = stop_batch(
            &os,
            &[(&a, target(4242)), (&b, target(4343))],
            &StopParams {
                kill_after_grace: false,
                ..ASK
            },
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| true,
            &mut |_, _| true,
        );
        assert_eq!(out, [Stopped::StillRunning, Stopped::StillRunning]);
        // Both were asked before any wait: one grace for the batch, not one each.
        let log = os.log();
        let first_wait = log
            .iter()
            .position(|op| matches!(op, Op::Waited(_)))
            .expect("a wait");
        let terms: Vec<usize> = log
            .iter()
            .enumerate()
            .filter(|(_, op)| matches!(op, Op::Sent(_, Signal::Term)))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(terms.len(), 2, "{log:?}");
        assert!(terms.iter().all(|t| *t < first_wait), "{log:?}");
        let waits = os.waits();
        assert_eq!(waits.len(), 2);
        assert!(waits
            .iter()
            .all(|w| *w <= Duration::from_millis(ASK.grace_ms)));
    }

    fn one(pid: u32) -> Target {
        Target { pid, group: false }
    }

    #[test]
    fn every_wait_together_is_capped() {
        // A second is left of the step's waits: the grace gets 600 ms, the kill's wait the rest.
        let os = Fake::alive(111);
        let r = row(4242, 111, false);
        let mut budget = StopBudget::new(1_000);
        let out = stop_batch(
            &os,
            &[(&r, one(4242))],
            &StopParams {
                grace_ms: 600,
                kill_after_grace: true,
                kill_confirm_ms: 5_000,
                ..ASK
            },
            &mut budget,
            &|_| true,
            &mut |_, _| true,
        );
        assert_eq!(out, [Stopped::Killed]);
        let waits = os.waits();
        assert_eq!(waits.len(), 2, "{waits:?}");
        assert!(waits[0] <= Duration::from_millis(600), "{waits:?}");
        assert!(
            waits[1] > Duration::ZERO && waits[1] <= Duration::from_millis(400),
            "{waits:?}"
        );
        assert_eq!(budget.left_ms, 0);
        // The budget itself never grants more than the code's total.
        assert_eq!(
            StopBudget::new(u64::MAX),
            StopBudget::new(CEILINGS.total_stop_ms)
        );
    }

    #[test]
    fn with_less_than_the_grace_floor_left_nothing_is_killed() {
        // The grace takes the whole second: no time is left to see a kill land.
        let os = Fake::alive(111);
        let r = row(4242, 111, false);
        let out = stop_batch(
            &os,
            &[(&r, one(4242))],
            &StopParams {
                grace_ms: 30_000,
                kill_after_grace: true,
                kill_confirm_ms: 5_000,
                ..ASK
            },
            &mut StopBudget::new(1_000),
            &|_| true,
            &mut |_, signal| {
                assert_eq!(signal, Signal::Term, "no kill is intended");
                true
            },
        );
        assert_eq!(out, [Stopped::StillRunning]);
        assert_eq!(out[0].end(), None, "the record stays open");
        assert_eq!(os.sent(), [(one(4242), Signal::Term)]);
        // Less than the floor left, but some: still no kill.
        let os = Fake::alive(111);
        let mut budget = StopBudget::new(MIN_GRACE_MS + MIN_GRACE_MS / 2);
        let out = stop_batch(
            &os,
            &[(&r, one(4242))],
            &StopParams {
                grace_ms: MIN_GRACE_MS,
                ..ASK
            },
            &mut budget,
            &|_| true,
            &mut |_, signal| {
                assert_eq!(signal, Signal::Term, "no kill is intended");
                true
            },
        );
        assert_eq!(out, [Stopped::StillRunning]);
        assert_eq!(budget.left_ms, MIN_GRACE_MS / 2);
    }

    #[test]
    fn the_kills_wait_is_charged_only_when_a_kill_was_sent() {
        let mut os = Fake::alive(111);
        os.after_term = Some(Seen::Gone);
        let mut budget = StopBudget::new(CEILINGS.total_stop_ms);
        let out = stop_batch(
            &os,
            &[(&row(4242, 111, false), one(4242))],
            &ASK,
            &mut budget,
            &|_| true,
            &mut |_, signal| {
                assert_eq!(signal, Signal::Term, "no kill is intended");
                true
            },
        );
        assert_eq!(out, [Stopped::Stopped]);
        assert_eq!(budget.left_ms, CEILINGS.total_stop_ms - ASK.grace_ms);
    }

    #[test]
    fn a_kill_whose_intent_cannot_be_written_is_not_sent() {
        let os = Fake::alive(111);
        let mut intended = Vec::new();
        let out = stop_batch(
            &os,
            &[(&row(4242, 111, false), one(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| true,
            // The `TERM`'s intent is written; the kill's is not.
            &mut |rows, signal| {
                if signal == Signal::Kill {
                    intended.extend(rows.iter().map(|(r, _)| r.id));
                }
                signal == Signal::Term
            },
        );
        assert_eq!(out, [Stopped::StillRunning]);
        assert_eq!(intended, [1]);
        assert_eq!(os.sent(), [(one(4242), Signal::Term)]);
    }

    #[test]
    fn a_process_that_ended_before_the_signal_is_already_gone() {
        let mut os = Fake::alive(111);
        os.ends_before_signal = true;
        let how = stop_one(&os, &row(4242, 111, false), &ASK);
        assert_eq!(how, Stopped::AlreadyGone);
        assert_eq!(how.end(), Some("gone"));
        assert!(os.sent().is_empty());
    }

    #[test]
    fn a_flow_asking_for_more_than_the_ceilings_gets_the_ceilings_and_no_less_than_the_floor() {
        let ask = StopParams {
            grace_ms: u64::MAX,
            kill_after_grace: true,
            kill_confirm_ms: u64::MAX,
            unverifiable_max_age_ms: u64::MAX,
            max_passes: u32::MAX,
            total_wait_ms: u64::MAX,
        }
        .clamped();
        assert_eq!(ask.grace_ms, CEILINGS.grace_ms);
        assert_eq!(ask.kill_confirm_ms, CEILINGS.kill_confirm_ms);
        assert_eq!(
            ask.unverifiable_max_age_ms,
            CEILINGS.unverifiable_max_age_ms
        );
        assert_eq!(ask.max_passes, CEILINGS.passes);
        assert_eq!(ask.total_wait_ms, CEILINGS.total_stop_ms);
        // No grace at all is not a stop that asks first: the floor holds.
        let ask = StopParams { grace_ms: 0, ..ASK }.clamped();
        assert_eq!(ask.grace_ms, MIN_GRACE_MS);
        // A record is never dropped on one failed read.
        let ask = StopParams {
            unverifiable_max_age_ms: 0,
            ..ASK
        }
        .clamped();
        assert_eq!(ask.unverifiable_max_age_ms, MIN_UNVERIFIABLE_AGE_MS);
        // At least one pass, and at least the grace floor to wait in.
        let ask = StopParams {
            max_passes: 0,
            total_wait_ms: 0,
            ..ASK
        }
        .clamped();
        assert_eq!((ask.max_passes, ask.total_wait_ms), (1, MIN_GRACE_MS));
        let list = ListParams {
            kinds: vec![ProcessKind::Preview],
            max_processes: u32::MAX,
            kept_by_thread: Vec::new(),
        }
        .clamped();
        assert_eq!(list.max_processes, CEILINGS.max_processes);
    }

    fn group(pid: u32) -> Target {
        Target { pid, group: true }
    }

    /// #965 review: the leader ends on the `TERM`, a member traps it. The group is not stopped
    /// while the member runs: it is killed through the group's id, and only then counted.
    #[test]
    fn a_group_whose_leader_ends_is_not_stopped_while_a_member_runs() {
        let os = Fake::leader_with_a_member_that_traps_term(111);
        assert_eq!(stop_one(&os, &row(4242, 111, true), &ASK), Stopped::Killed);
        assert_eq!(
            os.sent(),
            [(group(4242), Signal::Term), (group(4242), Signal::Kill)]
        );
        assert_eq!(*os.group_live.lock().unwrap(), Some(false));
    }

    #[test]
    fn without_kill_a_group_with_a_member_left_is_still_running_and_its_record_open() {
        let os = Fake::leader_with_a_member_that_traps_term(111);
        let ask = StopParams {
            kill_after_grace: false,
            ..ASK
        };
        let how = stop_one(&os, &row(4242, 111, true), &ask);
        assert_eq!(how, Stopped::StillRunning);
        assert_eq!(how.end(), None);
        assert_eq!(os.sent(), [(group(4242), Signal::Term)]);
    }

    #[test]
    fn a_group_the_os_cannot_list_is_never_counted_stopped() {
        let mut os = Fake::leader_with_a_member_that_traps_term(111);
        os.group_after_term = Some(None);
        os.group_after_kill = Some(None);
        assert_eq!(
            stop_one(&os, &row(4242, 111, true), &ASK),
            Stopped::StillRunning
        );
        // The leader ended before the flow came: the group cannot be listed, nothing is sent.
        let os = Fake::leader_with_a_member_that_traps_term(111);
        *os.now.lock().unwrap() = Seen::Gone;
        *os.group_live.lock().unwrap() = None;
        assert_eq!(
            stop_one(&os, &row(4242, 111, true), &ASK),
            Stopped::StillRunning
        );
        assert!(os.sent().is_empty());
    }

    /// The leader ended before the flow came, its group did not: stopped through the group's id.
    /// A record that was not a group of Tamma's is gone with its process.
    #[test]
    fn a_group_that_outlived_its_leader_is_stopped_through_its_id() {
        let mut os = Fake::leader_with_a_member_that_traps_term(111);
        *os.now.lock().unwrap() = Seen::Gone;
        os.group_after_term = Some(Some(false));
        assert_eq!(stop_one(&os, &row(4242, 111, true), &ASK), Stopped::Stopped);
        assert_eq!(os.sent(), [(group(4242), Signal::Term)]);
        let os = Fake::leader_with_a_member_that_traps_term(111);
        *os.now.lock().unwrap() = Seen::Gone;
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::AlreadyGone
        );
        assert!(os.sent().is_empty());
    }

    /// #965 review: a run that came back while the flow waited is not killed.
    #[test]
    fn a_target_whose_run_came_back_during_the_wait_is_not_killed() {
        let os = Fake::alive(111);
        let r = row(4242, 111, false);
        let mut intents = 0;
        // Ended when the `TERM` is sent; live again after the wait.
        let asked = std::cell::Cell::new(0);
        let out = stop_batch(
            &os,
            &[(&r, one(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| {
                asked.set(asked.get() + 1);
                asked.get() == 1
            },
            &mut |_, signal| {
                intents += usize::from(signal == Signal::Kill);
                true
            },
        );
        assert_eq!(out, [Stopped::KeptLive]);
        assert_eq!(os.sent(), [(one(4242), Signal::Term)]);
        assert_eq!(intents, 0, "no kill intent either");
        assert_eq!(Stopped::KeptLive.end(), None);
    }

    /// #965 review 2: a run that came back after the list but before the `TERM` is not asked.
    #[test]
    fn a_target_whose_run_is_live_at_the_term_gets_nothing() {
        let os = Fake::alive(111);
        let r = row(4242, 111, false);
        let out = stop_batch(
            &os,
            &[(&r, one(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| false,
            &mut |_, _| true,
        );
        assert_eq!(out, [Stopped::KeptLive]);
        assert!(os.sent().is_empty());
    }

    /// #965 review 2: the group-by-id path never reaches the daemon's own group.
    #[cfg(unix)]
    #[test]
    fn the_daemons_own_group_is_never_signalled_by_its_id() {
        let own = own_group().unwrap();
        let mut os = Fake::leader_with_a_member_that_traps_term(111);
        *os.now.lock().unwrap() = Seen::Gone;
        os.group = Some(own);
        assert_eq!(stop_one(&os, &row(own, 111, true), &ASK), Stopped::Refused);
        assert!(os.sent().is_empty());
    }

    /// #965 review 2: a group with a process older than its recorded leader is not Tamma's
    /// group (its id was taken again): nothing is sent, at the `TERM` or at the kill.
    #[test]
    fn a_group_with_a_process_older_than_its_leader_is_never_signalled_by_its_id() {
        for since in [Some(false), None] {
            let mut os = Fake::leader_with_a_member_that_traps_term(111);
            *os.now.lock().unwrap() = Seen::Gone;
            os.members_since = since;
            assert_eq!(
                stop_one(&os, &row(4242, 111, true), &ASK),
                Stopped::Unverifiable,
                "{since:?}"
            );
            assert!(os.sent().is_empty());
        }
        // The leader ends on the `TERM`; by the kill its group's id names an older process.
        let mut os = Fake::leader_with_a_member_that_traps_term(111);
        os.members_since = Some(false);
        assert_eq!(
            stop_one(&os, &row(4242, 111, true), &ASK),
            Stopped::Unverifiable
        );
        assert_eq!(os.sent(), [(group(4242), Signal::Term)]);
    }

    /// #965 review 2: no kill intent for a target no kill would reach, and the intent says
    /// whether it goes to the group.
    #[test]
    fn a_kill_intent_names_only_targets_a_kill_reaches_and_says_the_group() {
        let mut os = Fake::leader_with_a_member_that_traps_term(111);
        os.group_after_term = Some(None);
        let mut intended = Vec::new();
        let out = stop_batch(
            &os,
            &[(&row(4242, 111, true), group(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| true,
            &mut |rows, signal| {
                if signal == Signal::Kill {
                    intended.extend(rows.iter().map(|(r, t)| (r.id, t.group)));
                }
                true
            },
        );
        assert_eq!(out, [Stopped::StillRunning]);
        assert!(intended.is_empty(), "{intended:?}");
        let os = Fake::leader_with_a_member_that_traps_term(111);
        stop_batch(
            &os,
            &[(&row(4242, 111, true), group(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| true,
            &mut |rows, signal| {
                if signal == Signal::Kill {
                    intended.extend(rows.iter().map(|(r, t)| (r.id, t.group)));
                }
                true
            },
        );
        assert_eq!(intended, [(1, true)]);
    }

    /// #965 review 3: a `TERM`'s intent is written per target, after its run was asked, so no
    /// `STOPPING` exists for a `TERM` that was not sent.
    #[test]
    fn a_term_intent_is_written_per_target_after_its_run_is_asked() {
        let os = Fake::alive(111);
        let ended = row(4242, 111, false);
        let mut live = row(4242, 111, false);
        live.id = 2;
        let trail = std::cell::RefCell::new(Vec::new());
        stop_batch(
            &os,
            &[(&ended, one(4242)), (&live, one(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|r| {
                trail.borrow_mut().push(format!("asked {}", r.id));
                r.id == 1
            },
            &mut |rows, signal| {
                if signal == Signal::Term {
                    for (r, _) in rows {
                        trail.borrow_mut().push(format!("term {}", r.id));
                    }
                }
                true
            },
        );
        let trail = trail.into_inner();
        assert_eq!(trail[..3], ["asked 1", "term 1", "asked 2"], "{trail:?}");
        assert!(!trail.contains(&"term 2".to_owned()), "{trail:?}");
    }

    /// #965 review 3: a target whose `TERM` intent cannot be written gets nothing.
    #[test]
    fn a_term_whose_intent_cannot_be_written_is_not_sent() {
        let os = Fake::alive(111);
        let out = stop_batch(
            &os,
            &[(&row(4242, 111, false), one(4242))],
            &ASK,
            &mut StopBudget::new(CEILINGS.total_stop_ms),
            &|_| true,
            &mut |_, signal| signal == Signal::Kill,
        );
        assert_eq!(out, [Stopped::StillRunning]);
        assert!(os.sent().is_empty(), "{:?}", os.sent());
    }

    /// #965 review 3: a group whose running processes all started after its leader, but in
    /// another session (a `setsid` launcher that ended and left a daemon in a group with the
    /// same id), is not Tamma's: nothing is sent. So is a group whose session cannot be read,
    /// and a record that has none.
    #[test]
    fn a_group_in_another_session_is_never_signalled_by_its_id() {
        for in_session in [Some(false), None] {
            let mut os = Fake::leader_with_a_member_that_traps_term(111);
            *os.now.lock().unwrap() = Seen::Gone;
            os.members_in_session = in_session;
            assert_eq!(
                stop_one(&os, &row(4242, 111, true), &ASK),
                Stopped::Unverifiable,
                "{in_session:?}"
            );
            assert!(os.sent().is_empty());
        }
        let os = Fake::leader_with_a_member_that_traps_term(111);
        *os.now.lock().unwrap() = Seen::Gone;
        let mut unrecorded = row(4242, 111, true);
        unrecorded.session = None;
        assert_eq!(stop_one(&os, &unrecorded, &ASK), Stopped::Unverifiable);
        assert!(os.sent().is_empty());
    }

    #[test]
    fn unknown_is_never_gone() {
        assert!(Seen::Gone.gone_for(1));
        assert!(Seen::Alive(2).gone_for(1));
        assert!(!Seen::Alive(1).gone_for(1));
        assert!(!Seen::Unknown.gone_for(1));
    }

    #[test]
    fn every_outcome_has_its_word_and_only_ended_ones_close_the_row() {
        for how in Stopped::ALL {
            assert_eq!(json!(how), json!(how.as_str()));
        }
        let closing: Vec<_> = Stopped::ALL.into_iter().filter_map(Stopped::end).collect();
        assert_eq!(closing, ["stopped", "killed", "gone", "reused", "refused"]);
        assert_eq!(Stopped::KeptLive.as_str(), "kept_live");
    }
}
