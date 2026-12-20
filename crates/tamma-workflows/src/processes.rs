//! The recorded-process registry and the primitives of the shared flow
//! `project.processes.stop` (`processes.list` → `processes.stop` → `processes.report`).
//!
//! Tamma records a process it starts for a project's run in `recorded_processes`: its kind, its
//! owner (project, run, thread), its process id and the start time the OS gave it
//! ([`tamma_providers::run_ports::ProcessAnchor`]). Without a start time nothing is recorded,
//! so nothing can be stopped later. The process's own guard still ends it as before; the row
//! is marked ended when the guard has done so. A row still open after its run ended is a
//! leftover (a crash, a guard that never ran), and the flow stops it.
//!
//! Floors that hold whatever the flow asks:
//! - a process is signalled only when its id **and** start time both match the row, checked
//!   again right before each signal: a reused id never matches;
//! - only a row of the run's own project, never one Tamma did not record (there is no way to
//!   name a process except by its row);
//! - never process 0 or 1, and never the daemon itself;
//! - a group is signalled only while the recorded process still leads it;
//! - the stop is asked first (`TERM`); a kill comes only after the flow's wait, and both
//!   waits are capped ([`CEILINGS`]);
//! - where the start time cannot be read (Windows, a probe that failed), nothing is signalled.
//!
//! Privacy: events and step outputs carry row ids, kinds and counts; never a process id, a
//! command or a path.

use std::time::Duration;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{Step, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::Workflows;

/// The flow that stops leftover processes.
pub const STOP_FLOW: &str = "project.processes.stop";
/// Recorded once per process the `processes.stop` step acted on.
pub const STOPPED_EVENT: &str = "PROJECT.PROCESS.STOPPED";
/// Recorded by `processes.report`: what the run did, in counts.
pub const REPORT_EVENT: &str = "PROJECT.PROCESSES.STOPPED";
/// The trigger a run's end starts the flow with.
pub const RUN_ENDED: &str = "run-ended";

/// What kind of process Tamma started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessKind {
    /// The app a screen check started from the project's preview command.
    Preview,
    DevServer,
    TestRunner,
    Browser,
    Emulator,
    Daemon,
}

impl ProcessKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::DevServer => "dev_server",
            Self::TestRunner => "test_runner",
            Self::Browser => "browser",
            Self::Emulator => "emulator",
            Self::Daemon => "daemon",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(json!(s)).ok()
    }
}

/// Whose processes `processes.list` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owners {
    /// Only those whose run has ended (or that no run owns): a live run keeps its own.
    Ended,
    /// Every recorded process of the project, a live run's too.
    Any,
}

/// The code's caps. A flow may ask for less, never more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ceilings {
    pub max_processes: u32,
    pub grace_ms: u64,
    pub kill_confirm_ms: u64,
}

pub const CEILINGS: Ceilings = Ceilings {
    max_processes: 200,
    grace_ms: 30_000,
    kill_confirm_ms: 5_000,
};

/// `processes.list`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub kinds: Vec<ProcessKind>,
    pub owners: Owners,
    pub max_processes: u32,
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
}

impl StopParams {
    pub fn clamped(&self) -> Self {
        Self {
            grace_ms: self.grace_ms.min(CEILINGS.grace_ms),
            kill_confirm_ms: self.kill_confirm_ms.min(CEILINGS.kill_confirm_ms),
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
    /// No process has this id.
    Gone,
    /// The OS could not say (no start time, a probe that failed): never signalled.
    Unknown,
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

/// The OS calls the primitives make. The floors are in the primitives, not here: this only
/// reports and sends.
pub trait ProcessControl: Send + Sync + std::fmt::Debug {
    fn seen(&self, pid: u32) -> Seen;
    /// The process group `pid` is in, when the OS says.
    fn group_of(&self, pid: u32) -> Option<u32>;
    fn signal(&self, target: Target, signal: Signal) -> std::io::Result<()>;
    /// Waits up to `within` until `pid` is no longer the process started at `start`; whether
    /// it ended.
    fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool;
}

/// The OS's own processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsProcesses;

impl ProcessControl for OsProcesses {
    fn seen(&self, pid: u32) -> Seen {
        use tamma_providers::run_ports::{ListenerProbe, OsListenerProbe, NATIVE_PROBE_BUDGET};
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

    fn signal(&self, target: Target, signal: Signal) -> std::io::Result<()> {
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

    fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool {
        // A process Tamma does not parent sends no exit notice here: look again until it is
        // gone or the wait (capped by the flow and the code) is over.
        let deadline = std::time::Instant::now() + within;
        loop {
            if self.seen(pid) != Seen::Alive(start) {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(25)));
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
    /// It had already ended.
    AlreadyGone,
    /// Another process now has its id (a different start time): left alone.
    Reused,
    /// Its start time could not be read: left alone.
    Unverifiable,
    /// The row names a process Tamma never signals (0, 1 or the daemon): left alone.
    Refused,
    /// The OS refused the signal.
    SignalFailed,
    /// Still running after the wait (the flow does not kill, or the kill did not show).
    StillRunning,
}

impl Stopped {
    /// The row's `end` once the process is known to be gone or not ours; `None` keeps it open.
    fn end(self) -> Option<&'static str> {
        match self {
            Self::Stopped => Some("stopped"),
            Self::Killed => Some("killed"),
            Self::AlreadyGone => Some("gone"),
            Self::Reused => Some("reused"),
            Self::Refused => Some("refused"),
            Self::Unverifiable | Self::SignalFailed | Self::StillRunning => None,
        }
    }

    const ALL: [Stopped; 8] = [
        Self::Stopped,
        Self::Killed,
        Self::AlreadyGone,
        Self::Reused,
        Self::Unverifiable,
        Self::Refused,
        Self::SignalFailed,
        Self::StillRunning,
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
        }
    }
}

/// Who a recorded process was started for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessOwner<'a> {
    pub project_id: &'a str,
    /// The run that started it, if any: while that run is live the flow leaves it alone.
    pub workflow_id: Option<&'a str>,
    pub thread_id: Option<&'a str>,
}

impl<'a> ProcessOwner<'a> {
    /// The run `wf` (and its thread, when it names one).
    pub fn of_run(wf: &'a WorkflowRow) -> Self {
        Self {
            project_id: &wf.project_id,
            workflow_id: Some(&wf.workflow_id),
            thread_id: wf.params["thread_id"].as_str(),
        }
    }
}

/// One row of `recorded_processes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRow {
    pub id: i64,
    pub project_id: String,
    pub workflow_id: Option<String>,
    pub thread_id: Option<String>,
    pub kind: ProcessKind,
    pub pid: u32,
    pub start_time: u64,
    pub group: bool,
}

/// An open row: dropping it marks the process ended (`exited`), so the guard that ends the
/// process holds it and drops it after the process is gone.
#[derive(Debug)]
pub struct RecordedProcess {
    wf: Workflows,
    id: i64,
}

impl RecordedProcess {
    pub fn id(&self) -> i64 {
        self.id
    }
}

impl Drop for RecordedProcess {
    fn drop(&mut self) {
        let now = self.wf.now();
        let id = self.id;
        if let Err(e) = self.wf.tx(|tx| {
            tx.execute(
                "UPDATE recorded_processes SET ended_at = ?2, end_reason = 'exited'
                 WHERE id = ?1 AND ended_at IS NULL",
                params![id, now],
            )?;
            Ok(())
        }) {
            // The row stays open: the flow finds the process gone and closes it then.
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "recorded process not closed"
            );
        }
    }
}

/// Whether a run with this status still runs (and keeps its processes).
fn run_is_live(status: Option<&str>) -> bool {
    status.is_some_and(|s| matches!(s, "running" | "waiting" | "escalated" | "pending"))
}

/// Whether a process id is one Tamma never records or signals.
fn never_signalled(pid: u32) -> bool {
    pid <= 1 || pid == std::process::id()
}

fn as_db(n: u64) -> Option<i64> {
    i64::try_from(n).ok()
}

impl Workflows {
    /// Installs the OS calls the stop primitives make (tests give their own).
    pub fn set_process_control(&self, control: std::sync::Arc<dyn ProcessControl>) {
        *crate::service::lock(&self.process_control) = Some(control);
    }

    pub(crate) fn process_control(&self) -> std::sync::Arc<dyn ProcessControl> {
        crate::service::lock(&self.process_control)
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(OsProcesses))
    }

    /// Records a process Tamma started for `owner`'s run. `group`: it was started leading its
    /// own process group, so a stop reaches its children too. Nothing is recorded (and so
    /// nothing can be stopped later) without a start time, or for a process Tamma never
    /// signals.
    pub fn record_process(
        &self,
        owner: ProcessOwner<'_>,
        kind: ProcessKind,
        anchor: tamma_providers::run_ports::ProcessAnchor,
        group: bool,
    ) -> Result<Option<RecordedProcess>> {
        let Some(start) = anchor.start_time.and_then(|t| as_db(t.0)) else {
            return Ok(None);
        };
        if never_signalled(anchor.pid) || owner.project_id.is_empty() {
            return Ok(None);
        }
        let now = self.now();
        let id = self.tx(|tx| {
            tx.execute(
                "INSERT INTO recorded_processes
                   (project_id, workflow_id, thread_id, kind, pid, start_time, process_group,
                    recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    owner.project_id,
                    owner.workflow_id,
                    owner.thread_id,
                    kind.as_str(),
                    anchor.pid,
                    start,
                    group,
                    now
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })?;
        Ok(Some(RecordedProcess {
            wf: self.clone(),
            id,
        }))
    }

    /// The open rows of `project_id` (every project's with `None`), oldest first, each with
    /// its run's status.
    fn open_rows(&self, project_id: Option<&str>) -> Result<Vec<(RecordedRow, Option<String>)>> {
        type Raw = (
            i64,
            String,
            Option<String>,
            Option<String>,
            String,
            i64,
            i64,
            bool,
            Option<String>,
        );
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT p.id, p.project_id, p.workflow_id, p.thread_id, p.kind, p.pid,
                        p.start_time, p.process_group, w.status
                 FROM recorded_processes p LEFT JOIN workflows w ON w.workflow_id = p.workflow_id
                 WHERE (?1 IS NULL OR p.project_id = ?1) AND p.ended_at IS NULL ORDER BY p.id",
            )?;
            let rows: Vec<Raw> = stmt
                .query_map([project_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows
                .into_iter()
                .filter_map(
                    |(id, project_id, workflow_id, thread_id, kind, pid, start, group, status)| {
                        Some((
                            RecordedRow {
                                id,
                                project_id,
                                workflow_id,
                                thread_id,
                                kind: ProcessKind::parse(&kind)?,
                                pid: u32::try_from(pid).ok()?,
                                start_time: u64::try_from(start).ok()?,
                                group,
                            },
                            status,
                        ))
                    },
                )
                .collect())
        })
    }

    /// The open rows of `project_id`, oldest first, each with its run's status.
    fn open_processes(&self, project_id: &str) -> Result<Vec<(RecordedRow, Option<String>)>> {
        self.open_rows(Some(project_id))
    }

    /// Every open row, of every project.
    pub(crate) fn recorded_open(&self) -> Result<Vec<RecordedRow>> {
        Ok(self
            .open_rows(None)?
            .into_iter()
            .map(|(row, _)| row)
            .collect())
    }

    /// How many of `project_id`'s open rows belong to a run that is no longer live (or to no
    /// run): what `project.processes.stop` stops with `owners: ended`.
    pub(crate) fn leftovers_of(&self, project_id: &str) -> Result<usize> {
        Ok(self
            .open_processes(project_id)?
            .iter()
            .filter(|(_, status)| !run_is_live(status.as_deref()))
            .count())
    }

    /// One open row of `project_id` by its id.
    fn open_process(&self, project_id: &str, id: i64) -> Result<Option<RecordedRow>> {
        Ok(self
            .open_processes(project_id)?
            .into_iter()
            .map(|(row, _)| row)
            .find(|row| row.id == id))
    }

    /// `processes.list`: the project's open rows the flow asks for. A read: nothing changes.
    pub(crate) fn processes_list(&self, wf: &WorkflowRow, ask: &ListParams) -> Result<Step> {
        let ask = ask.clamped();
        let mut picked: Vec<i64> = Vec::new();
        let mut kept_live = 0u32;
        let mut limited = false;
        for (row, status) in self.open_processes(&wf.project_id)? {
            if !ask.kinds.contains(&row.kind) {
                continue;
            }
            if ask.owners == Owners::Ended && run_is_live(status.as_deref()) {
                kept_live += 1;
                continue;
            }
            if picked.len() >= ask.max_processes as usize {
                limited = true;
                continue;
            }
            picked.push(row.id);
        }
        Ok(done(json!({
            "outcome": "listed",
            "picked": picked,
            "count": picked.len(),
            "kept_live": kept_live,
            "limited": limited,
            "applied": {
                "kinds": ask.kinds.len(),
                "owners": ask.owners,
                "max_processes": ask.max_processes,
            },
        })))
    }

    /// `processes.stop`: stops each row `processes.list` picked, one at a time, under the
    /// floors in this module's header. Each one is an event.
    pub(crate) fn processes_stop(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        ask: &StopParams,
    ) -> Result<Step> {
        let ask = ask.clamped();
        let listed = crate::shared_flows::output_of(wf, "processes.list");
        let picked: Vec<i64> = listed["picked"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let control = self.process_control();
        let stamp = crate::shared_flows::stamp(wf);
        let mut counts = serde_json::Map::new();
        for id in picked {
            // Read again: the row must still be open and the run's own project's.
            let Some(row) = self.open_process(&wf.project_id, id)? else {
                continue;
            };
            let how = stop_one(control.as_ref(), &row, &ask);
            let now = self.now();
            self.tx(|tx| {
                if let Some(end) = how.end() {
                    tx.execute(
                        "UPDATE recorded_processes SET ended_at = ?2, end_reason = ?3
                         WHERE id = ?1 AND ended_at IS NULL",
                        params![row.id, now, end],
                    )?;
                }
                ev(
                    STOPPED_EVENT,
                    json!({
                        "projectId": wf.project_id,
                        "workflowId": wf.workflow_id,
                        "stepId": stage_id,
                        "flow": stamp.flow,
                        "flowVersion": stamp.flow_version,
                        "trigger": stamp.trigger,
                        "recordId": row.id,
                        "kind": row.kind,
                        "ownerWorkflowId": row.workflow_id,
                        "outcome": how,
                    }),
                )
                .tag("projectId", &wf.project_id)
                .tag("workflowId", &wf.workflow_id)
                .emit(tx)
            })?;
            let n = counts.entry(how.as_str()).or_insert(json!(0));
            *n = json!(n.as_u64().unwrap_or(0) + 1);
        }
        Ok(done(json!({
            "outcome": "done",
            "counts": counts,
            "applied": {
                "grace_ms": ask.grace_ms,
                "kill_after_grace": ask.kill_after_grace,
                "kill_confirm_ms": ask.kill_confirm_ms,
            },
        })))
    }

    /// `processes.report`: the run's result in counts, as `PROJECT.PROCESSES.STOPPED`.
    pub(crate) fn processes_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let listed = crate::shared_flows::output_of(wf, "processes.list");
        let stopped = crate::shared_flows::output_of(wf, "processes.stop");
        let n = |how: Stopped| stopped["counts"][how.as_str()].as_u64().unwrap_or(0);
        let left = n(Stopped::Unverifiable) + n(Stopped::SignalFailed) + n(Stopped::StillRunning);
        let ended = n(Stopped::Stopped) + n(Stopped::Killed);
        let outcome = if stopped["outcome"] != "done" {
            "failed"
        } else if left > 0 {
            "partial"
        } else if ended > 0 {
            "stopped"
        } else {
            "nothing"
        };
        let mut counts = serde_json::Map::new();
        for how in Stopped::ALL {
            counts.insert(how.as_str().into(), json!(n(how)));
        }
        let stamp = crate::shared_flows::stamp(wf);
        self.tx(|tx| {
            ev(
                REPORT_EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flow": stamp.flow,
                    "flowVersion": stamp.flow_version,
                    "trigger": stamp.trigger,
                    "outcome": outcome,
                    "listed": listed["count"],
                    "keptLive": listed["kept_live"],
                    "limited": listed["limited"],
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
    /// project (`run-ended`). A run of a shared flow starts none.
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
        // Driven in the background when the host has a driver; inline otherwise.
        let background = self.has_kicker();
        let started = self.shared_flow_run(
            json!({
                "flow_id": STOP_FLOW,
                "project_id": project,
                "trigger": RUN_ENDED,
                "wait": !background,
            }),
            "tamma:run-end",
        );
        match started {
            Ok(reply) if background => {
                if let Some(id) = reply["workflow_id"].as_str() {
                    self.kick(id);
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "process stop did not start"
                );
            }
        }
    }
}

/// Stops one recorded process under the floors; never touches a process whose id and start
/// time do not both match the row.
pub fn stop_one(control: &dyn ProcessControl, row: &RecordedRow, ask: &StopParams) -> Stopped {
    if never_signalled(row.pid) {
        return Stopped::Refused;
    }
    match control.seen(row.pid) {
        Seen::Gone => return Stopped::AlreadyGone,
        Seen::Unknown => return Stopped::Unverifiable,
        Seen::Alive(start) if start != row.start_time => return Stopped::Reused,
        Seen::Alive(_) => {}
    }
    // The group only while the recorded process still leads it; otherwise the process alone.
    let target = Target {
        pid: row.pid,
        group: row.group && control.group_of(row.pid) == Some(row.pid),
    };
    if control.signal(target, Signal::Term).is_err() {
        return Stopped::SignalFailed;
    }
    if control.wait_gone(row.pid, row.start_time, Duration::from_millis(ask.grace_ms)) {
        return Stopped::Stopped;
    }
    if !ask.kill_after_grace {
        return Stopped::StillRunning;
    }
    // Checked again right before the kill: it may have ended, or its id been reused, meanwhile.
    match control.seen(row.pid) {
        Seen::Alive(start) if start == row.start_time => {}
        Seen::Alive(_) | Seen::Gone => return Stopped::Stopped,
        Seen::Unknown => return Stopped::Unverifiable,
    }
    if control.signal(target, Signal::Kill).is_err() {
        return Stopped::SignalFailed;
    }
    if control.wait_gone(
        row.pid,
        row.start_time,
        Duration::from_millis(ask.kill_confirm_ms),
    ) {
        Stopped::Killed
    } else {
        Stopped::StillRunning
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

    /// A scripted OS: what each id is, and every signal sent.
    #[derive(Debug, Default)]
    struct Fake {
        seen: Mutex<Vec<Seen>>,
        group: Option<u32>,
        /// What a `TERM` does: the process ends.
        ends_on_term: bool,
        refuse_signals: bool,
        /// What the OS says once a wait is over.
        after_wait: Option<Seen>,
        sent: Mutex<Vec<(Target, Signal)>>,
    }

    impl Fake {
        fn alive(start: u64) -> Self {
            Self {
                seen: Mutex::new(vec![Seen::Alive(start)]),
                ..Self::default()
            }
        }
        fn now(&self) -> Seen {
            *self.seen.lock().unwrap().last().unwrap()
        }
        fn sent(&self) -> Vec<(Target, Signal)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl ProcessControl for Fake {
        fn seen(&self, _pid: u32) -> Seen {
            self.now()
        }
        fn group_of(&self, _pid: u32) -> Option<u32> {
            self.group
        }
        fn signal(&self, target: Target, signal: Signal) -> std::io::Result<()> {
            if self.refuse_signals {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.sent.lock().unwrap().push((target, signal));
            if signal == Signal::Kill || self.ends_on_term {
                self.seen.lock().unwrap().push(Seen::Gone);
            }
            Ok(())
        }
        fn wait_gone(&self, _pid: u32, start: u64, _within: Duration) -> bool {
            let gone = self.now() != Seen::Alive(start);
            if let Some(next) = self.after_wait {
                self.seen.lock().unwrap().push(next);
            }
            gone
        }
    }

    const ASK: StopParams = StopParams {
        grace_ms: 5_000,
        kill_after_grace: true,
        kill_confirm_ms: 2_000,
    };

    fn row(pid: u32, start: u64, group: bool) -> RecordedRow {
        RecordedRow {
            id: 1,
            project_id: "proj".into(),
            workflow_id: Some("wf".into()),
            thread_id: None,
            kind: ProcessKind::Preview,
            pid,
            start_time: start,
            group,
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
        let os = Fake {
            seen: Mutex::new(vec![Seen::Unknown]),
            ..Fake::default()
        };
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::Unverifiable
        );
        assert!(os.sent().is_empty());
    }

    #[test]
    fn the_daemon_and_the_first_processes_are_never_signalled() {
        let os = Fake::alive(111);
        for pid in [0, 1, std::process::id()] {
            assert_eq!(stop_one(&os, &row(pid, 111, false), &ASK), Stopped::Refused);
        }
        assert!(os.sent().is_empty());
    }

    #[test]
    fn a_process_is_asked_first_and_ends_without_a_kill() {
        let os = Fake {
            ends_on_term: true,
            group: Some(4242),
            ..Fake::alive(111)
        };
        assert_eq!(stop_one(&os, &row(4242, 111, true), &ASK), Stopped::Stopped);
        let group = Target {
            pid: 4242,
            group: true,
        };
        assert_eq!(os.sent(), [(group, Signal::Term)]);
    }

    #[test]
    fn a_process_still_running_after_the_wait_is_killed() {
        let os = Fake {
            group: Some(4242),
            ..Fake::alive(111)
        };
        assert_eq!(stop_one(&os, &row(4242, 111, true), &ASK), Stopped::Killed);
        let group = Target {
            pid: 4242,
            group: true,
        };
        assert_eq!(os.sent(), [(group, Signal::Term), (group, Signal::Kill)]);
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
    fn the_group_is_signalled_only_while_the_process_leads_it() {
        // It left its group (or never led one): only the process itself is asked.
        let os = Fake {
            ends_on_term: true,
            group: Some(7),
            ..Fake::alive(111)
        };
        stop_one(&os, &row(4242, 111, true), &ASK);
        let alone = Target {
            pid: 4242,
            group: false,
        };
        assert_eq!(os.sent(), [(alone, Signal::Term)]);
    }

    #[test]
    fn an_id_reused_during_the_wait_is_not_killed() {
        // Alive through the TERM and the wait; by the look before the kill, another process
        // has the id.
        let os = Fake {
            after_wait: Some(Seen::Alive(999)),
            ..Fake::alive(111)
        };
        assert_eq!(
            stop_one(&os, &row(4242, 111, false), &ASK),
            Stopped::Stopped
        );
        let alone = Target {
            pid: 4242,
            group: false,
        };
        assert_eq!(os.sent(), [(alone, Signal::Term)], "never a kill");
    }

    #[test]
    fn a_refused_signal_is_said_and_the_row_stays_open() {
        let os = Fake {
            refuse_signals: true,
            ..Fake::alive(111)
        };
        let how = stop_one(&os, &row(4242, 111, false), &ASK);
        assert_eq!(how, Stopped::SignalFailed);
        assert_eq!(how.end(), None);
    }

    #[test]
    fn a_flow_asking_for_more_than_the_ceilings_gets_the_ceilings() {
        let ask = StopParams {
            grace_ms: 600_000,
            kill_after_grace: true,
            kill_confirm_ms: 60_000,
        }
        .clamped();
        assert_eq!(ask.grace_ms, CEILINGS.grace_ms);
        assert_eq!(ask.kill_confirm_ms, CEILINGS.kill_confirm_ms);
        let list = ListParams {
            kinds: vec![ProcessKind::Preview],
            owners: Owners::Ended,
            max_processes: 10_000,
        }
        .clamped();
        assert_eq!(list.max_processes, CEILINGS.max_processes);
        // Less than a ceiling applies as asked.
        assert_eq!(ASK.clamped(), ASK);
    }

    #[test]
    fn every_outcome_has_its_word_and_only_ended_ones_close_the_row() {
        for how in Stopped::ALL {
            assert_eq!(json!(how), json!(how.as_str()));
        }
        let closes: Vec<&str> = Stopped::ALL.iter().filter_map(|h| h.end()).collect();
        assert_eq!(closes, ["stopped", "killed", "gone", "reused", "refused"]);
    }
}
