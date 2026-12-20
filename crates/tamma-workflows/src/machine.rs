//! The machine's load and the shared flow `machine.load.check`
//! (`load.read` → `load.judge` → `load.leftovers` → `load.report`), and the Orchestrator's gate
//! before heavy steps (test runs, builds, mutation runs, browser checks).
//!
//! `load.read` (matrix `machine.load.read`, level 0, read-only) reads CPU load, memory, free
//! disk on the volumes the flow names, and the busiest processes. Each busy process is tied to
//! what started it: a process Tamma recorded for a run (its id and start time match the
//! record), an agent process of a turn (id and start time match the registration), the daemon,
//! another project's run, or "not Tamma's". A value the OS cannot give, or a read that hangs
//! past the flow's `read_timeout_ms`, is listed as `unreadable`, never taken as fine.
//!
//! The limits (load per CPU, free memory, free disk, heavy steps at once and per kind, how long
//! a step queues, how often it looks again, what an unreadable value and a timed-out wait do)
//! are the flow's `judge` parameters. The code holds only the ceilings and floors
//! ([`CEILINGS`]): a flow may tighten them, never loosen them. When the flow is off or broken
//! the gate applies the ceilings themselves as its limits and says so
//! ([`crate::shared_flows::DISABLED_EVENT`]).
//!
//! The gate is a first-in, first-out queue: only the oldest waiting step reads and may take a
//! place. A cancelled run or a shutting-down daemon leaves the queue at once. Every hold, a
//! step that goes on with a limit unreadable, and every way out of the queue is an event.
//!
//! Privacy: outputs and events carry counts, sizes, kinds and the asking project's ids; never a
//! process id, a process name, a path, or another project's ids.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::processes::{RecordedRow, Seen};
use crate::shared_flows::{FlowStamp, Loaded, DISABLED_EVENT};
use crate::Workflows;

pub const CHECK_FLOW: &str = "machine.load.check";
/// Recorded by `load.report`.
pub const CHECKED_EVENT: &str = "MACHINE.LOAD.CHECKED";
/// Recorded when the gate holds a heavy step, lets it go, or it leaves the queue.
pub const HELD_EVENT: &str = "MACHINE.LOAD.HELD";
/// The trigger `load.leftovers` starts `project.processes.stop` with.
pub const LEFTOVERS: &str = "load-leftovers";
/// In `load.leftovers`'s `stop_on`: the gate, holding a heavy step, starts
/// `project.processes.stop` for the asking project's leftovers (once per hold).
pub const HEAVY_HOLD: &str = "heavy-hold";

const MB: u64 = 1024 * 1024;

/// The code's ceilings and floors. A flow may ask for less (tighter), never more.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ceilings {
    pub top_processes: usize,
    pub read_timeout_ms: u64,
    /// The shortest read timeout (a floor: a flow cannot make every read time out).
    pub min_read_timeout_ms: u64,
    /// The highest load per CPU a flow may allow.
    pub max_load_per_cpu: f64,
    /// The lowest load per CPU a flow may set (above zero, or every step would wait).
    pub min_load_per_cpu: f64,
    /// The least free memory a flow may accept.
    pub min_free_memory_mb: u64,
    /// The least free disk a flow may accept.
    pub min_free_disk_mb: u64,
    pub max_heavy_steps: u32,
    /// The most heavy steps of one kind at once.
    pub max_heavy_of_kind: u32,
    pub queue_wait_ms: u64,
    pub recheck_ms: u64,
    /// The shortest look-again interval (a floor, so a flow cannot make the gate spin).
    pub min_recheck_ms: u64,
    /// The most open records one read ties busy processes to.
    pub recorded_open: usize,
}

pub const CEILINGS: Ceilings = Ceilings {
    top_processes: 50,
    read_timeout_ms: 10_000,
    min_read_timeout_ms: 100,
    max_load_per_cpu: 8.0,
    min_load_per_cpu: 0.1,
    min_free_memory_mb: 256,
    min_free_disk_mb: 1024,
    max_heavy_steps: 16,
    max_heavy_of_kind: 16,
    queue_wait_ms: 3_600_000,
    recheck_ms: 60_000,
    min_recheck_ms: 250,
    recorded_open: 1_000,
};

/// Which volume a free-space reading is for (never its path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeRole {
    /// The volume holding Tamma's own data.
    TammaHome,
    /// The volume holding the run's project.
    Project,
}

impl VolumeRole {
    fn field(self) -> &'static str {
        match self {
            Self::TammaHome => "disk.tamma_home",
            Self::Project => "disk.project",
        }
    }
}

/// `load.read`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    pub top_processes: usize,
    pub volumes: Vec<VolumeRole>,
    /// How long one read may take before it counts as unreadable.
    pub read_timeout_ms: u64,
}

impl ReadParams {
    pub fn clamped(&self) -> Self {
        Self {
            top_processes: self.top_processes.min(CEILINGS.top_processes),
            // Tamma's own folder is always read: a flow cannot turn the disk check off.
            volumes: {
                let mut v = self.volumes.clone();
                if !v.contains(&VolumeRole::TammaHome) {
                    v.insert(0, VolumeRole::TammaHome);
                }
                v
            },
            read_timeout_ms: self
                .read_timeout_ms
                .clamp(CEILINGS.min_read_timeout_ms, CEILINGS.read_timeout_ms),
        }
    }

    /// What the gate reads with when the flow is off.
    fn ceilings() -> Self {
        Self {
            top_processes: 0,
            volumes: vec![VolumeRole::TammaHome, VolumeRole::Project],
            read_timeout_ms: CEILINGS.read_timeout_ms,
        }
    }
}

/// The heavy steps the gate counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeavyKind {
    TestRun,
    /// A build or a lint run (both compile the project).
    Build,
    MutationRun,
    Browser,
}

impl HeavyKind {
    pub const ALL: [HeavyKind; 4] = [
        HeavyKind::TestRun,
        HeavyKind::Build,
        HeavyKind::MutationRun,
        HeavyKind::Browser,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::TestRun => "test_run",
            Self::Build => "build",
            Self::MutationRun => "mutation_run",
            Self::Browser => "browser",
        }
    }
}

/// One kind's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindLimit {
    pub max: u32,
}

/// How many heavy steps of each kind may run at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeavyLimits {
    pub test_run: KindLimit,
    pub build: KindLimit,
    pub mutation_run: KindLimit,
    pub browser: KindLimit,
}

impl HeavyLimits {
    fn of(&self, kind: HeavyKind) -> u32 {
        match kind {
            HeavyKind::TestRun => self.test_run.max,
            HeavyKind::Build => self.build.max,
            HeavyKind::MutationRun => self.mutation_run.max,
            HeavyKind::Browser => self.browser.max,
        }
    }

    fn clamped(&self) -> Self {
        let c = |l: KindLimit| KindLimit {
            max: l.max.clamp(1, CEILINGS.max_heavy_of_kind),
        };
        Self {
            test_run: c(self.test_run),
            build: c(self.build),
            mutation_run: c(self.mutation_run),
            browser: c(self.browser),
        }
    }
}

/// What a limit whose input is unreadable does at the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnUnknown {
    /// The step goes on, with an event naming what was unreadable.
    Proceed,
    /// Unreadable counts as crossed: the step waits as for a crossed limit.
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnknownRules {
    pub cpu: OnUnknown,
    pub memory: OnUnknown,
    pub disk: OnUnknown,
}

/// What a step does when the flow's longest wait ends with a limit still crossed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeout {
    Proceed,
    /// The step fails (`MACHINE.LOAD.BUSY`).
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeoutRules {
    pub cpu: OnTimeout,
    pub memory: OnTimeout,
    pub disk: OnTimeout,
    /// For the total and for each kind.
    pub heavy_steps: OnTimeout,
}

/// `load.judge`'s parameters: the flow's limits, and how the gate queues.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeParams {
    pub max_load_per_cpu: f64,
    pub min_free_memory_mb: u64,
    pub min_free_disk_mb: u64,
    pub max_heavy_steps: u32,
    pub heavy: HeavyLimits,
    pub queue_wait_ms: u64,
    pub recheck_ms: u64,
    pub on_unknown: UnknownRules,
    pub on_timeout: TimeoutRules,
}

impl JudgeParams {
    pub fn clamped(&self) -> Self {
        let load = if self.max_load_per_cpu.is_finite() {
            self.max_load_per_cpu
                .clamp(CEILINGS.min_load_per_cpu, CEILINGS.max_load_per_cpu)
        } else {
            CEILINGS.max_load_per_cpu
        };
        Self {
            max_load_per_cpu: load,
            min_free_memory_mb: self.min_free_memory_mb.max(CEILINGS.min_free_memory_mb),
            min_free_disk_mb: self.min_free_disk_mb.max(CEILINGS.min_free_disk_mb),
            max_heavy_steps: self.max_heavy_steps.clamp(1, CEILINGS.max_heavy_steps),
            heavy: self.heavy.clamped(),
            queue_wait_ms: self.queue_wait_ms.min(CEILINGS.queue_wait_ms),
            recheck_ms: self
                .recheck_ms
                .clamp(CEILINGS.min_recheck_ms, CEILINGS.recheck_ms),
            ..*self
        }
    }

    /// The limits the gate applies when the flow is off: the code's own bounds.
    pub fn ceilings() -> Self {
        let kind = KindLimit {
            max: CEILINGS.max_heavy_of_kind,
        };
        Self {
            max_load_per_cpu: CEILINGS.max_load_per_cpu,
            min_free_memory_mb: CEILINGS.min_free_memory_mb,
            min_free_disk_mb: CEILINGS.min_free_disk_mb,
            max_heavy_steps: CEILINGS.max_heavy_steps,
            heavy: HeavyLimits {
                test_run: kind,
                build: kind,
                mutation_run: kind,
                browser: kind,
            },
            queue_wait_ms: CEILINGS.queue_wait_ms,
            recheck_ms: CEILINGS.recheck_ms,
            on_unknown: UnknownRules {
                cpu: OnUnknown::Proceed,
                memory: OnUnknown::Proceed,
                disk: OnUnknown::Proceed,
            },
            on_timeout: TimeoutRules {
                cpu: OnTimeout::Proceed,
                memory: OnTimeout::Proceed,
                disk: OnTimeout::Fail,
                heavy_steps: OnTimeout::Proceed,
            },
        }
    }

    fn on_unknown(&self, limit: &str) -> OnUnknown {
        match limit {
            "cpu" => self.on_unknown.cpu,
            "memory" => self.on_unknown.memory,
            _ => self.on_unknown.disk,
        }
    }

    fn on_timeout(&self, limit: &str) -> OnTimeout {
        match limit {
            "cpu" => self.on_timeout.cpu,
            "memory" => self.on_timeout.memory,
            "disk" => self.on_timeout.disk,
            _ => self.on_timeout.heavy_steps,
        }
    }
}

/// `load.leftovers`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftoverParams {
    /// The triggers on which leftovers start `project.processes.stop`. On any other trigger
    /// they are counted and reported, never stopped. [`HEAVY_HOLD`] lets the gate start it
    /// when it holds a heavy step.
    pub stop_on: Vec<String>,
}

/// `load.report` takes no parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportParams {}

/// Why a value is missing from a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unreadable {
    /// This OS has no such value (load on Windows).
    NotOnThisOs,
    /// The OS was asked and did not answer.
    Failed,
    /// The read took longer than the flow's `read_timeout_ms`.
    TimedOut,
    /// No folder to read it for (a project with none registered).
    NoFolder,
}

/// A value of a reading, or why it is missing.
pub type Got<T> = std::result::Result<T, Unreadable>;

/// One busy process, as the OS gave it. Local only.
#[derive(Debug, Clone, PartialEq)]
pub struct BusyProcess {
    pub pid: u32,
    pub memory_bytes: u64,
    /// `None` on the first read: a CPU share is measured between two reads.
    pub cpu_percent: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeFree {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// What the OS says now, each value or why it is missing.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadReading {
    pub cpus: u32,
    pub load_1m: Got<f64>,
    pub memory: Got<Memory>,
    pub volumes: Vec<(VolumeRole, Got<VolumeFree>)>,
    /// The busiest by CPU and by memory, merged.
    pub busiest: Got<Vec<BusyProcess>>,
}

impl LoadReading {
    /// A reading with nothing in it, each value missing for `why`.
    pub fn unreadable(why: Unreadable, roles: &[VolumeRole]) -> Self {
        Self {
            cpus: cpus(),
            load_1m: Err(why),
            memory: Err(why),
            volumes: roles.iter().map(|r| (*r, Err(why))).collect(),
            busiest: Err(why),
        }
    }

    /// The values the OS did not give, by name.
    pub fn unreadable_fields(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.load_1m.is_err() {
            out.push("load");
        }
        if self.memory.is_err() {
            out.push("memory");
        }
        for (role, v) in &self.volumes {
            if v.is_err() {
                out.push(role.field());
            }
        }
        if self.busiest.is_err() {
            out.push("processes");
        }
        out
    }
}

fn cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX))
}

/// Where readings come from (the OS, or a test's script).
pub trait LoadSource: Send + Sync + std::fmt::Debug {
    /// Reads the machine; `top == 0` reads no processes.
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading;
}

/// The OS, through `sysinfo`. One per daemon ([`OsLoad::shared`]): a process's CPU share is
/// measured between two reads of the same `System`, at least [`MIN_CPU_WINDOW_MS`] apart.
#[derive(Debug)]
pub struct OsLoad {
    sys: Mutex<OsState>,
    /// Milliseconds on a clock that only goes forward.
    now: fn() -> u64,
}

/// The shortest time between two process scans that gives a CPU share; a share over a shorter
/// time is mostly noise, and is unknown.
pub const MIN_CPU_WINDOW_MS: u64 = 200;

#[derive(Debug, Default)]
struct OsState {
    sys: sysinfo::System,
    /// When the last process scan ran: the start of the next CPU share's window.
    last_scan: Option<u64>,
}

impl Default for OsLoad {
    fn default() -> Self {
        fn monotonic_ms() -> u64 {
            static START: OnceLock<std::time::Instant> = OnceLock::new();
            let start = START.get_or_init(std::time::Instant::now);
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
        }
        Self::with_clock(monotonic_ms)
    }
}

impl OsLoad {
    /// The one OS source of this process.
    pub fn shared() -> Arc<dyn LoadSource> {
        static ONE: OnceLock<Arc<OsLoad>> = OnceLock::new();
        ONE.get_or_init(Arc::default).clone()
    }

    fn with_clock(now: fn() -> u64) -> Self {
        Self {
            sys: Mutex::default(),
            now,
        }
    }
}

impl LoadSource for OsLoad {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading {
        use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate};
        let mut state = crate::service::lock(&self.sys);
        state.sys.refresh_memory();
        let total = state.sys.total_memory();
        let memory = if total > 0 {
            Ok(Memory {
                total_bytes: total,
                available_bytes: state.sys.available_memory(),
            })
        } else {
            Err(Unreadable::Failed)
        };
        let busiest = if top == 0 {
            Ok(Vec::new())
        } else {
            state.sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_memory().with_cpu(),
            );
            let now = (self.now)();
            let measured = state
                .last_scan
                .replace(now)
                .is_some_and(|then| now.saturating_sub(then) >= MIN_CPU_WINDOW_MS);
            let all: Vec<BusyProcess> = state
                .sys
                .processes()
                .iter()
                .map(|(pid, p)| BusyProcess {
                    pid: pid.as_u32(),
                    memory_bytes: p.memory(),
                    cpu_percent: measured.then(|| p.cpu_usage()),
                })
                .collect();
            Ok(busiest(all, top))
        };
        drop(state);
        let disks = Disks::new_with_refreshed_list();
        let mounts: Vec<String> = disks
            .list()
            .iter()
            .map(|d| d.mount_point().to_string_lossy().into_owned())
            .collect();
        let volumes = volumes
            .iter()
            .map(|(role, path)| {
                let found = mount_for(&path.to_string_lossy(), &mounts).and_then(|i| {
                    disks.list().get(i).map(|d| VolumeFree {
                        free_bytes: d.available_space(),
                        total_bytes: d.total_space(),
                    })
                });
                (*role, found.ok_or(Unreadable::Failed))
            })
            .collect();
        LoadReading {
            cpus: cpus(),
            // Windows has no load average (sysinfo gives zeros there).
            load_1m: if cfg!(windows) {
                Err(Unreadable::NotOnThisOs)
            } else {
                Ok(sysinfo::System::load_average().one)
            },
            memory,
            volumes,
            busiest,
        }
    }
}

/// The `top` busiest by CPU and the `top` busiest by memory, merged (memory first).
pub fn busiest(mut all: Vec<BusyProcess>, top: usize) -> Vec<BusyProcess> {
    all.sort_by(|a, b| {
        b.cpu_percent
            .unwrap_or(0.0)
            .total_cmp(&a.cpu_percent.unwrap_or(0.0))
    });
    let by_cpu: Vec<u32> = all
        .iter()
        .filter(|p| p.cpu_percent.is_some())
        .take(top)
        .map(|p| p.pid)
        .collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
    let mut picked: Vec<BusyProcess> = Vec::new();
    for (i, p) in all.into_iter().enumerate() {
        if i < top || by_cpu.contains(&p.pid) {
            picked.push(p);
        }
    }
    picked
}

/// Which of `mounts` holds `path` most closely, comparing paths as text so Windows paths
/// (`C:\Users\…`, `\\?\C:\…`, any letter case) map the same on every OS.
pub fn mount_for(path: &str, mounts: &[String]) -> Option<usize> {
    fn norm(p: &str) -> String {
        let p = p.replace('\\', "/");
        let p = p.strip_prefix("//?/").unwrap_or(&p).to_owned();
        let windows = p.as_bytes().get(1) == Some(&b':');
        let p = if windows { p.to_lowercase() } else { p };
        match p.trim_end_matches('/') {
            "" => "/".to_owned(),
            t if windows && t.len() == 2 => format!("{t}/"),
            t => t.to_owned(),
        }
    }
    let path = norm(path);
    mounts
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let m = norm(m);
            let holds = path == m
                || (path.starts_with(&m) && (m.ends_with('/') || path[m.len()..].starts_with('/')));
            holds.then_some((i, m.len()))
        })
        .max_by_key(|(_, len)| *len)
        .map(|(i, _)| i)
}

/// How a reading stands against the limits: the limits crossed, the limits whose input is
/// unreadable (never "fine"), and what was unreadable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Judged {
    pub over: Vec<String>,
    pub unknown: Vec<String>,
    pub unreadable: Vec<String>,
}

impl Judged {
    pub fn outcome(&self) -> &'static str {
        if !self.over.is_empty() {
            "busy"
        } else if !self.unknown.is_empty() {
            "unknown"
        } else {
            "ok"
        }
    }
}

/// Heavy steps running now: in all, and of the asking step's kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Running {
    pub total: u32,
    pub of_kind: Option<(HeavyKind, u32)>,
}

/// Judges `reading` against `limits` (clamped here).
pub fn judge(reading: &LoadReading, limits: &JudgeParams, running: Running) -> Judged {
    let limits = limits.clamped();
    let mut j = Judged {
        unreadable: reading
            .unreadable_fields()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ..Judged::default()
    };
    if running.total >= limits.max_heavy_steps {
        j.over.push("heavy_steps".into());
    }
    if let Some((kind, n)) = running.of_kind {
        if n >= limits.heavy.of(kind) {
            j.over.push(format!("heavy_steps.{}", kind.as_str()));
        }
    }
    match reading.load_1m {
        Ok(load) if load > limits.max_load_per_cpu * f64::from(reading.cpus.max(1)) => {
            j.over.push("cpu".into());
        }
        Ok(_) => {}
        Err(_) => j.unknown.push("cpu".into()),
    }
    match reading.memory {
        Ok(m) if m.available_bytes < limits.min_free_memory_mb.saturating_mul(MB) => {
            j.over.push("memory".into());
        }
        Ok(_) => {}
        Err(_) => j.unknown.push("memory".into()),
    }
    let min_disk = limits.min_free_disk_mb.saturating_mul(MB);
    if reading
        .volumes
        .iter()
        .any(|(_, v)| v.is_ok_and(|v| v.free_bytes < min_disk))
    {
        j.over.push("disk".into());
    } else if reading.volumes.iter().any(|(_, v)| v.is_err()) {
        j.unknown.push("disk".into());
    }
    j
}

/// What started a busy process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Owner {
    /// A process Tamma recorded for one of this project's runs: its id and start time match.
    Recorded {
        kind: crate::processes::ProcessKind,
        project_id: String,
        workflow_id: String,
        thread_id: Option<String>,
    },
    /// An agent process of a provider turn (its id and start time match the registration),
    /// with this project's run when the turn is one.
    AgentTurn {
        workflow_id: Option<String>,
    },
    /// A process Tamma started for another project's run: its ids are not this project's to
    /// see.
    OtherProject,
    /// The daemon itself.
    Tamma,
    NotTammas,
}

/// The engine's gate before heavy steps (on once the host installs a source).
pub struct LoadGate {
    source: Arc<dyn LoadSource>,
    flows: Loaded,
    state: Mutex<GateState>,
    changed: Condvar,
    reader: Reader,
    /// `DISABLED` was said for this gate.
    said_disabled: AtomicBool,
}

impl std::fmt::Debug for LoadGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadGate")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct GateState {
    running: u32,
    by_kind: BTreeMap<HeavyKind, u32>,
    /// Waiting steps, oldest first: only the first may read and take a place.
    queue: VecDeque<u64>,
    next_ticket: u64,
    /// The last reading and when it was taken (clock ms): reused until the flow's next look.
    last: Option<(i64, Arc<LoadReading>)>,
    /// Limits a step already waited out: a later step crossing only these waits one look, not
    /// the whole wait again, until a reading shows them met.
    exhausted: BTreeSet<String>,
    /// The daemon is shutting down: nothing more is let in.
    closed: bool,
}

/// The limits the gate applies now.
struct Policy {
    read: ReadParams,
    judge: JudgeParams,
    /// Whether a hold starts the stop of the asking project's leftovers.
    stop_on_hold: bool,
    /// The flow's version; `None` when the gate applies the ceilings.
    version: Option<String>,
    /// Why the flow's own limits are not used.
    off: Option<String>,
}

impl LoadGate {
    pub fn new(source: Arc<dyn LoadSource>, flows: Loaded) -> Self {
        Self {
            source,
            flows,
            state: Mutex::default(),
            changed: Condvar::new(),
            reader: Reader::default(),
            said_disabled: AtomicBool::new(false),
        }
    }

    fn policy(&self) -> Policy {
        let ceilings = |off: String| Policy {
            read: ReadParams::ceilings(),
            judge: JudgeParams::ceilings(),
            // With the flow off, the gate only waits: it stops nothing on its own.
            stop_on_hold: false,
            version: None,
            off: Some(off),
        };
        if let Some(broken) = self.flows.broken(CHECK_FLOW) {
            return ceilings(broken.reason.clone());
        }
        let Some(flow) = self.flows.flow(CHECK_FLOW) else {
            return ceilings("not loaded".into());
        };
        match (
            stage_params::<ReadParams>(&flow.stages, "load.read"),
            stage_params::<JudgeParams>(&flow.stages, "load.judge"),
        ) {
            (Some(read), Some(judge)) => Policy {
                read: read.clamped(),
                judge: judge.clamped(),
                stop_on_hold: stage_params::<LeftoverParams>(&flow.stages, "load.leftovers")
                    .is_some_and(|l| l.stop_on.iter().any(|t| t == HEAVY_HOLD)),
                version: Some(flow.version.to_string()),
                off: None,
            },
            _ => ceilings("no load.read or load.judge step".into()),
        }
    }

    fn wake(&self) {
        // Taking the lock orders the wake after any waiter's check.
        drop(crate::service::lock(&self.state));
        self.changed.notify_all();
        self.reader.wake();
    }
}

/// Runs reads off the gate's lock, at most one at a time: a read that hangs holds no lock and
/// no second thread; later reads wait for it up to their own deadline.
#[derive(Debug, Default, Clone)]
struct Reader {
    inner: Arc<ReaderInner>,
}

#[derive(Debug, Default)]
struct ReaderInner {
    state: Mutex<ReaderState>,
    done: Condvar,
}

/// The volumes and the process count a read asks for.
type ReadKey = (Vec<(VolumeRole, PathBuf)>, usize);

#[derive(Debug, Default)]
struct ReaderState {
    /// What the read in flight asks for.
    running: Option<ReadKey>,
    /// Counts finished reads.
    finished: u64,
    last: Option<(ReadKey, LoadReading)>,
}

impl Reader {
    /// The reader `load.read` uses when no gate is installed.
    fn standalone() -> &'static Reader {
        static ONE: OnceLock<Reader> = OnceLock::new();
        ONE.get_or_init(Reader::default)
    }

    fn wake(&self) {
        drop(crate::service::lock(&self.inner.state));
        self.inner.done.notify_all();
    }

    /// Reads `key` from `source`; `None` when no read for it ends before `deadline` (clock
    /// ms), or `give_up` says to stop waiting.
    fn read(
        &self,
        source: &Arc<dyn LoadSource>,
        key: &ReadKey,
        now: &dyn Fn() -> i64,
        deadline: i64,
        give_up: &dyn Fn() -> bool,
    ) -> Option<LoadReading> {
        let mut state = crate::service::lock(&self.inner.state);
        // The count of finished reads when the read this waits for began.
        let mut waiting_since: Option<u64> = None;
        loop {
            if let Some(since) = waiting_since {
                if state.finished > since {
                    match &state.last {
                        Some((k, reading)) if k == key => return Some(reading.clone()),
                        _ => waiting_since = None,
                    }
                }
            }
            if waiting_since.is_none() {
                match &state.running {
                    None => {
                        let (source, ask, inner) =
                            (source.clone(), key.clone(), self.inner.clone());
                        let spawned = std::thread::Builder::new()
                            .name("tamma-load-read".into())
                            .spawn(move || {
                                // A read that panics is a failed read: the next one still runs.
                                let reading =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        source.read(&ask.0, ask.1)
                                    }))
                                    .unwrap_or_else(|_| {
                                        let roles: Vec<VolumeRole> =
                                            ask.0.iter().map(|(r, _)| *r).collect();
                                        LoadReading::unreadable(Unreadable::Failed, &roles)
                                    });
                                let mut state = crate::service::lock(&inner.state);
                                state.running = None;
                                state.finished += 1;
                                state.last = Some((ask, reading));
                                drop(state);
                                inner.done.notify_all();
                            });
                        if spawned.is_err() {
                            return None;
                        }
                        state.running = Some(key.clone());
                        waiting_since = Some(state.finished);
                    }
                    Some(k) if k == key => waiting_since = Some(state.finished),
                    // Another read is in flight: this one starts when it ends.
                    Some(_) => {}
                }
            }
            let left = deadline.saturating_sub(now());
            if left <= 0 || give_up() {
                return None;
            }
            let wait = Duration::from_millis(u64::try_from(left).unwrap_or(0).min(1_000));
            state = match self.inner.done.wait_timeout(state, wait) {
                Ok((s, _)) => s,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

/// A heavy step's ticket in the gate's line: dropping it takes the ticket out and wakes the
/// steps behind it (a step given its place is out already).
struct InLine {
    gate: Arc<LoadGate>,
    ticket: u64,
}

impl Drop for InLine {
    fn drop(&mut self) {
        crate::service::lock(&self.gate.state)
            .queue
            .retain(|t| *t != self.ticket);
        self.gate.changed.notify_all();
    }
}

thread_local! {
    /// The gates (by address) and runs this thread holds a heavy step's place for.
    static HOLDING: RefCell<Vec<(usize, Option<String>)>> = const { RefCell::new(Vec::new()) };
}

/// A heavy step's place: dropping it lets the next one in. Stays on the thread that took it.
#[derive(Debug)]
pub(crate) struct HeavyPermit {
    held: Option<(Arc<LoadGate>, HeavyKind, Option<String>)>,
    _here: std::marker::PhantomData<*const ()>,
}

impl HeavyPermit {
    /// No place taken: the gate is off, or an outer step of the same run holds one.
    fn free() -> Self {
        Self {
            held: None,
            _here: std::marker::PhantomData,
        }
    }
}

impl Drop for HeavyPermit {
    fn drop(&mut self) {
        let Some((gate, kind, run)) = self.held.take() else {
            return;
        };
        let mut state = crate::service::lock(&gate.state);
        state.running = state.running.saturating_sub(1);
        if let Some(n) = state.by_kind.get_mut(&kind) {
            *n = n.saturating_sub(1);
        }
        drop(state);
        gate.changed.notify_all();
        let addr = Arc::as_ptr(&gate) as usize;
        HOLDING.with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().rposition(|(g, r)| *g == addr && *r == run) {
                h.remove(i);
            }
        });
    }
}

fn stage_params<T: serde::de::DeserializeOwned>(stages: &[StageDef], action: &str) -> Option<T> {
    stages.iter().find_map(|s| match s {
        StageDef::Action {
            action: a, params, ..
        } if a == action => serde_json::from_value(params.clone()).ok(),
        _ => None,
    })
}

fn done(output: Value) -> Step {
    Step::Done {
        capture: None,
        document_id: None,
        output: Some(output),
    }
}

fn ms(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Who a gate event is about.
struct Asking<'a> {
    run: Option<&'a str>,
    project: Option<&'a str>,
    kind: HeavyKind,
    version: Option<&'a str>,
}

impl Workflows {
    /// Turns the load gate on with `source` and the flows' limits (the shipped ones in the
    /// daemon). `load.read` reads from the same source.
    pub fn set_load_gate(&self, source: Arc<dyn LoadSource>, flows: Loaded) {
        *crate::service::lock(&self.load_gate) = Some(Arc::new(LoadGate::new(source, flows)));
    }

    /// Shutting down: every step queued at the gate leaves the queue now, and none is let in.
    pub fn close_load_gate(&self) {
        if let Some(gate) = crate::service::lock(&self.load_gate).clone() {
            crate::service::lock(&gate.state).closed = true;
            gate.wake();
        }
    }

    /// Makes the gate's waiting steps look again now (a run was cancelled, the clock moved).
    pub fn wake_load_gate(&self) {
        if let Some(gate) = crate::service::lock(&self.load_gate).clone() {
            gate.wake();
        }
    }

    fn clock_ms(&self) -> i64 {
        self.cfg.clock.now_ms()
    }

    /// The folder each volume role is read at; `None` for a project with no folder. A step of
    /// no project (Tamma's own) has no project volume to read.
    fn volume_paths(
        &self,
        project_id: Option<&str>,
        roles: &[VolumeRole],
    ) -> Result<Vec<(VolumeRole, Option<PathBuf>)>> {
        let mut out = Vec::new();
        for role in roles {
            match (role, project_id) {
                (VolumeRole::TammaHome, _) => out.push((*role, Some(self.cfg.dir.clone()))),
                (VolumeRole::Project, Some(project)) => {
                    out.push((*role, self.hygiene_folder(project)?));
                }
                (VolumeRole::Project, None) => {}
            }
        }
        Ok(out)
    }

    /// Reads through `reader`, waiting until `deadline` at most. A timed-out read is a reading
    /// with every value unreadable; a role with no folder is unreadable on its own.
    fn read_load(
        &self,
        reader: &Reader,
        source: &Arc<dyn LoadSource>,
        paths: &[(VolumeRole, Option<PathBuf>)],
        top: usize,
        deadline: i64,
        give_up: &dyn Fn() -> bool,
    ) -> LoadReading {
        let have: Vec<(VolumeRole, PathBuf)> = paths
            .iter()
            .filter_map(|(role, p)| p.clone().map(|p| (*role, p)))
            .collect();
        let roles: Vec<VolumeRole> = paths.iter().map(|(r, _)| *r).collect();
        let key = (have, top);
        let mut reading = reader
            .read(source, &key, &|| self.clock_ms(), deadline, give_up)
            .unwrap_or_else(|| LoadReading::unreadable(Unreadable::TimedOut, &roles));
        let mut got: Vec<(VolumeRole, Got<VolumeFree>)> = std::mem::take(&mut reading.volumes);
        reading.volumes = paths
            .iter()
            .map(|(role, path)| match path {
                None => (*role, Err(Unreadable::NoFolder)),
                Some(_) => match got.iter().position(|(r, _)| r == role) {
                    Some(i) => got.remove(i),
                    None => (*role, Err(Unreadable::Failed)),
                },
            })
            .collect();
        reading
    }

    /// Takes a place for a heavy step of `run` (see [`Self::heavy_step`]); dropping it lets the
    /// next step in.
    pub(crate) fn heavy_permit(&self, run: Option<&str>, kind: HeavyKind) -> Result<HeavyPermit> {
        let Some(gate) = crate::service::lock(&self.load_gate).clone() else {
            return Ok(HeavyPermit::free());
        };
        let addr = Arc::as_ptr(&gate) as usize;
        let owned_run = run.map(str::to_owned);
        if HOLDING.with(|h| {
            h.borrow()
                .iter()
                .any(|(g, r)| *g == addr && *r == owned_run)
        }) {
            // A step inside a heavy step of the same run: the outer place covers it.
            return Ok(HeavyPermit::free());
        }
        let policy = gate.policy();
        if let Some(off) = &policy.off {
            if !gate.said_disabled.swap(true, Ordering::SeqCst) {
                self.tx(|tx| {
                    ev(
                        DISABLED_EVENT,
                        json!({
                            "flowId": CHECK_FLOW,
                            "flowVersion": null,
                            "reason": off,
                            "gate": "ceilings",
                        }),
                    )
                    .emit(tx)
                })?;
            }
        }
        // A lookup that fails leaves the value it serves unknown (said, then judged by
        // `on_unknown`): it never fails the step.
        let mut lookup_failed = false;
        let project = match run.map(|r| self.owner_of_run(r)) {
            Some(Ok(owner)) => owner.map(|(p, _)| p),
            Some(Err(e)) => {
                tracing::warn!(
                    code = e.stable_code().unwrap_or("internal"),
                    "the heavy step's run was not read"
                );
                lookup_failed = true;
                None
            }
            None => None,
        };
        let asking = Asking {
            run,
            project: project.as_deref(),
            kind,
            version: policy.version.as_deref(),
        };
        let mut paths = Vec::new();
        for role in &policy.read.volumes {
            match (role, project.as_deref()) {
                (VolumeRole::TammaHome, _) => paths.push((*role, Some(self.cfg.dir.clone()))),
                (VolumeRole::Project, Some(p)) => match self.hygiene_folder(p) {
                    Ok(folder) => paths.push((*role, folder)),
                    Err(e) => {
                        tracing::warn!(
                            code = e.stable_code().unwrap_or("internal"),
                            "the project's folder was not read"
                        );
                        lookup_failed = true;
                        paths.push((*role, None));
                    }
                },
                // The run's project is not known: its folder's disk is unknown, not skipped.
                (VolumeRole::Project, None) if lookup_failed => paths.push((*role, None)),
                (VolumeRole::Project, None) => {}
            }
        }
        if lookup_failed {
            self.gate_event(&asking, "lookup_failed", &Judged::default(), 0);
        }
        let limits = policy.judge;
        let started = self.clock_ms();
        let full = started.saturating_add(ms(limits.queue_wait_ms));
        let recheck = ms(limits.recheck_ms);
        let cancelled = || run.is_some_and(|r| !self.run_is_live(r).unwrap_or(true));

        let ticket = {
            let mut state = crate::service::lock(&gate.state);
            if state.closed {
                drop(state);
                return self.leave_gate(&asking, "closed", &Judged::default(), started);
            }
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.queue.push_back(ticket);
            ticket
        };
        // However this ends (a place, a refusal, a panic), the ticket leaves the line.
        let _in_line = InLine {
            gate: gate.clone(),
            ticket,
        };
        let leave = |outcome: &str, judged: &Judged| -> Result<HeavyPermit> {
            self.leave_gate(&asking, outcome, judged, started)
        };
        let mut deadline: Option<i64> = None;
        let mut held: Option<Judged> = None;
        let mut queued = false;
        loop {
            if cancelled() {
                return leave("cancelled", held.as_ref().unwrap_or(&Judged::default()));
            }
            let mut state = crate::service::lock(&gate.state);
            if state.closed {
                drop(state);
                return leave("closed", held.as_ref().unwrap_or(&Judged::default()));
            }
            if state.queue.front() != Some(&ticket) {
                if !queued {
                    drop(state);
                    self.gate_event(&asking, "queued", &Judged::default(), 0);
                    queued = true;
                    continue;
                }
                // Not first: any step leaving or ending wakes this.
                let wait = Duration::from_millis(limits.recheck_ms);
                drop(match gate.changed.wait_timeout(state, wait) {
                    Ok((s, _)) => s,
                    Err(poisoned) => poisoned.into_inner().0,
                });
                continue;
            }
            let now = self.clock_ms();
            let fresh = state
                .last
                .as_ref()
                .filter(|(at, _)| now.saturating_sub(*at) < recheck)
                .map(|(_, r)| r.clone());
            let reading = match fresh {
                Some(r) => r,
                None => {
                    drop(state);
                    // The read waits no longer than the queue does, and at least its floor.
                    let until = now.saturating_add(ms(policy.read.read_timeout_ms)).min(
                        deadline
                            .unwrap_or(full)
                            .max(now.saturating_add(ms(CEILINGS.min_read_timeout_ms))),
                    );
                    let give_up = || crate::service::lock(&gate.state).closed || cancelled();
                    let r = Arc::new(self.read_load(
                        &gate.reader,
                        &gate.source,
                        &paths,
                        0,
                        until,
                        &give_up,
                    ));
                    state = crate::service::lock(&gate.state);
                    state.last = Some((self.clock_ms(), r.clone()));
                    r
                }
            };
            let running = Running {
                total: state.running,
                of_kind: Some((kind, state.by_kind.get(&kind).copied().unwrap_or(0))),
            };
            let mut judged = judge(&reading, &limits, running);
            // An unreadable limit the flow holds on counts as crossed.
            let (hold, go): (Vec<String>, Vec<String>) = judged
                .unknown
                .drain(..)
                .partition(|l| limits.on_unknown(l) == OnUnknown::Hold);
            judged.over.extend(hold);
            judged.unknown = go;
            // A limit met again is no longer waited out.
            state.exhausted.retain(|l| judged.over.contains(l));
            let now = self.clock_ms();
            if judged.over.is_empty() {
                self.admit(&gate, state, ticket, kind, run);
                match &held {
                    Some(was) => {
                        let shown = Judged {
                            unknown: judged.unknown,
                            unreadable: judged.unreadable,
                            ..was.clone()
                        };
                        self.gate_event(&asking, "released", &shown, now - started);
                    }
                    None if !judged.unknown.is_empty() => {
                        self.gate_event(&asking, "proceeded_unknown", &judged, now - started);
                    }
                    None => {}
                }
                return Ok(self.permit(gate, kind, run));
            }
            let until = *deadline.get_or_insert_with(|| {
                // Only limits a step already waited out: one look, not the whole wait again.
                if judged.over.iter().all(|l| state.exhausted.contains(l)) {
                    full.min(now.saturating_add(recheck))
                } else {
                    full
                }
            });
            if now >= until {
                if judged
                    .over
                    .iter()
                    .any(|l| limits.on_timeout(l) == OnTimeout::Fail)
                {
                    drop(state);
                    return leave("failed", &judged);
                }
                state.exhausted.extend(judged.over.iter().cloned());
                self.admit(&gate, state, ticket, kind, run);
                self.gate_event(&asking, "waited_out", &judged, now - started);
                return Ok(self.permit(gate, kind, run));
            }
            if held.is_none() {
                drop(state);
                self.gate_event(&asking, "held", &judged, now - started);
                if policy.stop_on_hold {
                    if let Some(p) = asking.project {
                        self.stop_leftovers_on_hold(&asking, p, &judged, now - started);
                    }
                }
                held = Some(judged);
                continue;
            }
            // A step ending or a cancel wakes this at once; a load change is seen at the next
            // look.
            let left = u64::try_from(until.saturating_sub(now)).unwrap_or(0);
            let wait = Duration::from_millis(left.min(limits.recheck_ms));
            drop(match gate.changed.wait_timeout(state, wait) {
                Ok((s, _)) => s,
                Err(poisoned) => poisoned.into_inner().0,
            });
        }
    }

    fn admit(
        &self,
        gate: &LoadGate,
        mut state: std::sync::MutexGuard<'_, GateState>,
        ticket: u64,
        kind: HeavyKind,
        run: Option<&str>,
    ) {
        state.queue.retain(|t| *t != ticket);
        state.running += 1;
        *state.by_kind.entry(kind).or_insert(0) += 1;
        drop(state);
        gate.changed.notify_all();
        let addr = gate as *const LoadGate as usize;
        HOLDING.with(|h| h.borrow_mut().push((addr, run.map(str::to_owned))));
    }

    fn permit(&self, gate: Arc<LoadGate>, kind: HeavyKind, run: Option<&str>) -> HeavyPermit {
        HeavyPermit {
            held: Some((gate, kind, run.map(str::to_owned))),
            _here: std::marker::PhantomData,
        }
    }

    /// A step that leaves the queue without a place: says so, and fails the step.
    fn leave_gate(
        &self,
        asking: &Asking<'_>,
        outcome: &str,
        judged: &Judged,
        started: i64,
    ) -> Result<HeavyPermit> {
        self.gate_event(asking, outcome, judged, self.clock_ms() - started);
        let (code, stable, message) = match outcome {
            "failed" => (
                tamma_core::ErrorCode::Overloaded,
                "MACHINE.LOAD.BUSY",
                format!(
                    "the machine stayed too busy for this step: {}",
                    judged.over.join(", ")
                ),
            ),
            "closed" => (
                tamma_core::ErrorCode::ShuttingDown,
                "MACHINE.LOAD.CLOSED",
                "Tamma is shutting down".to_owned(),
            ),
            _ => (
                tamma_core::ErrorCode::Conflict,
                "MACHINE.LOAD.CANCELLED",
                "the run was cancelled while its step waited".to_owned(),
            ),
        };
        Err(WorkflowError::coded(code, stable, message))
    }

    /// Runs `step` as a heavy step of `run`: with the gate on, it waits in line while the
    /// flow's limits are crossed, up to the flow's longest wait, then goes on or fails as the
    /// flow says. Each hold and each way out is an event. A step inside a heavy step of the
    /// same run on the same thread uses the outer step's place.
    pub fn heavy_step<T>(
        &self,
        run: Option<&str>,
        kind: HeavyKind,
        step: impl FnOnce() -> T,
    ) -> Result<T> {
        let _place = self.heavy_permit(run, kind)?;
        Ok(step())
    }

    /// A held step's project has leftovers: starts `project.processes.stop` for them, once per
    /// hold, and says so. The stop runs on its own; the step keeps waiting.
    fn stop_leftovers_on_hold(
        &self,
        asking: &Asking<'_>,
        project: &str,
        judged: &Judged,
        waited_ms: i64,
    ) {
        match self.leftovers_of(project) {
            Ok(0) => {}
            Ok(_) => {
                let started = self.shared_flow_run(
                    json!({
                        "flow_id": crate::processes::STOP_FLOW,
                        "project_id": project,
                        "trigger": LEFTOVERS,
                        "wait": false,
                    }),
                    "tamma:machine-load",
                );
                match started {
                    Ok(_) => self.gate_event(asking, "leftovers_stop_started", judged, waited_ms),
                    Err(e) => tracing::warn!(
                        code = e.stable_code().unwrap_or("internal"),
                        "the stop of a held step's leftovers did not start"
                    ),
                }
            }
            Err(e) => tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "a held step's leftovers were not read"
            ),
        }
    }

    fn gate_event(&self, asking: &Asking<'_>, outcome: &str, judged: &Judged, waited_ms: i64) {
        let sent = self.tx(|tx| {
            let mut e = ev(
                HELD_EVENT,
                json!({
                    "flowId": CHECK_FLOW,
                    "flowVersion": asking.version,
                    "projectId": asking.project,
                    "workflowId": asking.run,
                    "step": asking.kind,
                    "outcome": outcome,
                    "over": judged.over,
                    "unknown": judged.unknown,
                    "unreadable": judged.unreadable,
                    "waitedMs": waited_ms.max(0),
                }),
            );
            if let Some(p) = asking.project {
                e = e.tag("projectId", p);
            }
            if let Some(r) = asking.run {
                e = e.tag("workflowId", r);
            }
            e.emit(tx)
        });
        if let Err(e) = sent {
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "load gate event not recorded"
            );
        }
    }

    /// What started `pid`, as `project_id` may see it.
    fn owner_of(&self, pid: u32, recorded: &[RecordedRow], project_id: &str) -> Result<Owner> {
        if pid == std::process::id() {
            return Ok(Owner::Tamma);
        }
        let Seen::Alive(start) = self.process_control().seen(pid) else {
            return Ok(Owner::NotTammas);
        };
        if let Some(row) = recorded
            .iter()
            .find(|r| r.pid == pid && r.start_time == start)
        {
            return Ok(if row.project_id == project_id {
                Owner::Recorded {
                    kind: row.kind,
                    project_id: row.project_id.clone(),
                    workflow_id: row.workflow_id.clone(),
                    thread_id: row.thread_id.clone(),
                }
            } else {
                Owner::OtherProject
            });
        }
        let Some(turn) = self.cfg.ports.agent_pids.turn_if_started(pid, start) else {
            return Ok(Owner::NotTammas);
        };
        let run = match turn {
            Some(turn) => self.read(|c| {
                Ok(c.query_row(
                    "SELECT workflow_id, project_id FROM workflows WHERE workflow_id = ?1",
                    [&turn],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .ok())
            })?,
            None => None,
        };
        Ok(match run {
            Some((_, project)) if project != project_id => Owner::OtherProject,
            run => Owner::AgentTurn {
                workflow_id: run.map(|(id, _)| id),
            },
        })
    }

    /// How many of `project_id`'s open records are left over: their run ended, and their
    /// thread, when they have one, too.
    fn leftovers_of(&self, project_id: &str) -> Result<usize> {
        Ok(self
            .open_records(project_id)?
            .into_iter()
            .filter(|(row, live)| !self.still_owned(row, *live))
            .count())
    }

    /// `load.read`: the machine now, each busy process tied to what started it. A read.
    pub(crate) fn load_read(&self, wf: &WorkflowRow, ask: &ReadParams) -> Result<Step> {
        let ask = ask.clamped();
        let paths = self.volume_paths(Some(&wf.project_id), &ask.volumes)?;
        let gate = crate::service::lock(&self.load_gate).clone();
        let (reader, source) = match &gate {
            Some(g) => (&g.reader, g.source.clone()),
            None => (Reader::standalone(), OsLoad::shared()),
        };
        let until = self.clock_ms().saturating_add(ms(ask.read_timeout_ms));
        let reading = self.read_load(reader, &source, &paths, ask.top_processes, until, &|| false);
        let (recorded, recorded_limited) = self.recorded_open(CEILINGS.recorded_open)?;
        let mut busiest = Vec::new();
        let mut owners = serde_json::Map::new();
        for p in reading.busiest.as_deref().unwrap_or_default() {
            let owner = self.owner_of(p.pid, &recorded, &wf.project_id)?;
            let by = serde_json::to_value(&owner)?["by"].clone();
            let key = by.as_str().unwrap_or_default().to_owned();
            let n = owners.entry(key).or_insert(json!(0));
            *n = json!(n.as_u64().unwrap_or(0) + 1);
            busiest.push(json!({
                "memory_mb": p.memory_bytes / MB,
                "cpu_percent": p.cpu_percent.map(|c| (f64::from(c) * 10.0).round() / 10.0),
                "owner": owner,
            }));
        }
        let leftovers = self.leftovers_of(&wf.project_id)?;
        Ok(done(json!({
            "outcome": "read",
            "cpus": reading.cpus,
            "load_1m": reading.load_1m.ok(),
            "memory_total_mb": reading.memory.ok().map(|m| m.total_bytes / MB),
            "memory_available_mb": reading.memory.ok().map(|m| m.available_bytes / MB),
            "volumes": reading.volumes.iter().map(|(role, v)| match v {
                Ok(v) => json!({
                    "role": role, "free_mb": v.free_bytes / MB, "total_mb": v.total_bytes / MB,
                }),
                Err(why) => json!({"role": role, "unreadable": why}),
            }).collect::<Vec<_>>(),
            "busiest": busiest,
            "owners": owners,
            "leftovers": leftovers,
            "recorded_limited": recorded_limited,
            "unreadable": reading.unreadable_fields(),
            "applied": ask,
        })))
    }

    /// `load.judge`: how `read` (the `load.read` step's output) stands against the flow's
    /// limits now. A limit whose input was unreadable is `unknown`, never fine.
    pub(crate) fn load_judge(&self, read: &Value, ask: &JudgeParams) -> Result<Step> {
        let limits = ask.clamped();
        let mb = |v: &Value| v.as_u64().map(|m| m.saturating_mul(MB));
        let reading = LoadReading {
            cpus: read["cpus"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(1),
            load_1m: read["load_1m"].as_f64().ok_or(Unreadable::Failed),
            memory: match (
                mb(&read["memory_total_mb"]),
                mb(&read["memory_available_mb"]),
            ) {
                (Some(total_bytes), Some(available_bytes)) => Ok(Memory {
                    total_bytes,
                    available_bytes,
                }),
                _ => Err(Unreadable::Failed),
            },
            volumes: read["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| {
                    let role: VolumeRole = serde_json::from_value(v["role"].clone()).ok()?;
                    let free = match (mb(&v["free_mb"]), mb(&v["total_mb"])) {
                        (Some(free_bytes), Some(total_bytes)) => Ok(VolumeFree {
                            free_bytes,
                            total_bytes,
                        }),
                        _ => Err(Unreadable::Failed),
                    };
                    Some((role, free))
                })
                .collect(),
            busiest: Ok(Vec::new()),
        };
        let (running, by_kind) = match crate::service::lock(&self.load_gate).as_ref() {
            Some(g) => {
                let state = crate::service::lock(&g.state);
                (state.running, state.by_kind.clone())
            }
            None => (0, BTreeMap::new()),
        };
        let mut judged = judge(
            &reading,
            &limits,
            Running {
                total: running,
                of_kind: None,
            },
        );
        judged.unreadable = read["unreadable"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        Ok(done(json!({
            "outcome": judged.outcome(),
            "over": judged.over,
            "unknown": judged.unknown,
            "unreadable": judged.unreadable,
            "heavy_running": running,
            "heavy_running_by_kind": by_kind,
            "applied": limits,
        })))
    }

    /// `load.leftovers`: the project's recorded processes whose run ended. On a trigger the
    /// flow lists in `stop_on` it starts `project.processes.stop` (`load-leftovers`); on any
    /// other it only counts them.
    pub(crate) fn load_leftovers(
        &self,
        wf: &WorkflowRow,
        stamp: &FlowStamp,
        read: &Value,
        ask: &LeftoverParams,
    ) -> Result<Step> {
        let leftovers = read["leftovers"].as_u64().unwrap_or(0);
        if leftovers == 0 {
            return Ok(done(json!({"outcome": "none", "leftovers": 0})));
        }
        let stops = stamp
            .trigger
            .as_ref()
            .is_some_and(|t| ask.stop_on.contains(t));
        if !stops {
            return Ok(done(json!({"outcome": "reported", "leftovers": leftovers})));
        }
        let reply = self.shared_flow_run(
            json!({
                "flow_id": crate::processes::STOP_FLOW,
                "project_id": wf.project_id,
                "trigger": LEFTOVERS,
                "wait": true,
            }),
            "tamma:machine-load",
        )?;
        Ok(done(json!({
            "outcome": "stop_started",
            "leftovers": leftovers,
            "stop_workflow_id": reply["workflow_id"],
            "stop_status": reply["status"],
        })))
    }

    /// `load.report`: the check in counts, as `MACHINE.LOAD.CHECKED`.
    pub(crate) fn load_report(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        stamp: &FlowStamp,
        read: &Value,
        judged: &Value,
        leftovers: &Value,
    ) -> Result<Step> {
        let outcome = judged["outcome"].as_str().unwrap_or("failed").to_owned();
        self.tx(|tx| {
            ev(
                CHECKED_EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flowId": stamp.flow_id,
                    "flowVersion": stamp.flow_version,
                    "trigger": stamp.trigger,
                    "outcome": outcome,
                    "over": judged["over"],
                    "unknown": judged["unknown"],
                    "unreadable": judged["unreadable"],
                    "owners": read["owners"],
                    "leftovers": read["leftovers"],
                    "stop": leftovers["outcome"],
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({
            "outcome": outcome,
            "over": judged["over"],
            "unknown": judged["unknown"],
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> JudgeParams {
        JudgeParams {
            max_load_per_cpu: 1.5,
            min_free_memory_mb: 1024,
            min_free_disk_mb: 5120,
            max_heavy_steps: 2,
            heavy: HeavyLimits {
                test_run: KindLimit { max: 2 },
                build: KindLimit { max: 1 },
                mutation_run: KindLimit { max: 1 },
                browser: KindLimit { max: 1 },
            },
            queue_wait_ms: 600_000,
            recheck_ms: 5_000,
            on_unknown: UnknownRules {
                cpu: OnUnknown::Proceed,
                memory: OnUnknown::Proceed,
                disk: OnUnknown::Proceed,
            },
            on_timeout: TimeoutRules {
                cpu: OnTimeout::Proceed,
                memory: OnTimeout::Proceed,
                disk: OnTimeout::Fail,
                heavy_steps: OnTimeout::Proceed,
            },
        }
    }

    fn calm() -> LoadReading {
        LoadReading {
            cpus: 8,
            load_1m: Ok(2.0),
            memory: Ok(Memory {
                total_bytes: 16_384 * MB,
                available_bytes: 8_192 * MB,
            }),
            volumes: vec![(
                VolumeRole::Project,
                Ok(VolumeFree {
                    free_bytes: 100_000 * MB,
                    total_bytes: 500_000 * MB,
                }),
            )],
            busiest: Ok(Vec::new()),
        }
    }

    fn idle() -> Running {
        Running::default()
    }

    #[test]
    fn each_limit_the_flow_sets_holds_on_its_own() {
        assert_eq!(judge(&calm(), &limits(), idle()), Judged::default());
        let two = Running {
            total: 2,
            of_kind: None,
        };
        assert_eq!(judge(&calm(), &limits(), two).over, ["heavy_steps"]);
        let one_build = Running {
            total: 1,
            of_kind: Some((HeavyKind::Build, 1)),
        };
        assert_eq!(
            judge(&calm(), &limits(), one_build).over,
            ["heavy_steps.build"]
        );
        let busy_cpu = LoadReading {
            load_1m: Ok(12.1),
            ..calm()
        };
        assert_eq!(judge(&busy_cpu, &limits(), idle()).over, ["cpu"]);
        let low_memory = LoadReading {
            memory: Ok(Memory {
                total_bytes: 16_384 * MB,
                available_bytes: 512 * MB,
            }),
            ..calm()
        };
        assert_eq!(judge(&low_memory, &limits(), idle()).over, ["memory"]);
        let full_disk = LoadReading {
            volumes: vec![(
                VolumeRole::TammaHome,
                Ok(VolumeFree {
                    free_bytes: 10 * MB,
                    total_bytes: 500_000 * MB,
                }),
            )],
            ..calm()
        };
        assert_eq!(judge(&full_disk, &limits(), idle()).over, ["disk"]);
    }

    #[test]
    fn a_value_the_os_cannot_give_is_unknown_never_fine() {
        let nothing = LoadReading::unreadable(Unreadable::TimedOut, &[VolumeRole::Project]);
        let judged = judge(&nothing, &limits(), idle());
        assert_eq!(judged.outcome(), "unknown");
        assert!(judged.over.is_empty());
        assert_eq!(judged.unknown, ["cpu", "memory", "disk"]);
        assert_eq!(
            judged.unreadable,
            ["load", "memory", "disk.project", "processes"]
        );
        // One unreadable volume of two is still unknown, unless the other is full.
        let mut half = calm();
        half.volumes
            .push((VolumeRole::TammaHome, Err(Unreadable::NoFolder)));
        assert_eq!(judge(&half, &limits(), idle()).unknown, ["disk"]);
    }

    #[test]
    fn a_flow_asking_past_the_ceilings_or_floors_gets_them() {
        let ask = JudgeParams {
            max_load_per_cpu: 1_000.0,
            min_free_memory_mb: 0,
            min_free_disk_mb: 0,
            max_heavy_steps: 1_000,
            heavy: HeavyLimits {
                test_run: KindLimit { max: 0 },
                build: KindLimit { max: 1_000 },
                ..limits().heavy
            },
            queue_wait_ms: u64::MAX,
            recheck_ms: 1,
            ..limits()
        }
        .clamped();
        assert_eq!(ask.max_load_per_cpu, CEILINGS.max_load_per_cpu);
        assert_eq!(ask.min_free_memory_mb, CEILINGS.min_free_memory_mb);
        assert_eq!(ask.min_free_disk_mb, CEILINGS.min_free_disk_mb);
        assert_eq!(ask.max_heavy_steps, CEILINGS.max_heavy_steps);
        assert_eq!(ask.heavy.test_run.max, 1, "zero would hold every test run");
        assert_eq!(ask.heavy.build.max, CEILINGS.max_heavy_of_kind);
        assert_eq!(ask.queue_wait_ms, CEILINGS.queue_wait_ms);
        assert_eq!(ask.recheck_ms, CEILINGS.min_recheck_ms);
        for load in [0.0, -1.0, f64::NAN] {
            let floor = JudgeParams {
                max_load_per_cpu: load,
                ..limits()
            }
            .clamped();
            assert!(floor.max_load_per_cpu > 0.0, "{load}");
        }
        let none = JudgeParams {
            max_heavy_steps: 0,
            ..limits()
        }
        .clamped();
        assert_eq!(none.max_heavy_steps, 1);
        assert_eq!(limits().clamped(), limits());
        // Sizes past u64 at the MB scale saturate instead of wrapping to a small limit.
        let huge = JudgeParams {
            min_free_memory_mb: u64::MAX,
            ..limits()
        };
        assert_eq!(judge(&calm(), &huge, idle()).over, ["memory"]);
        let read = ReadParams {
            top_processes: 1_000,
            volumes: vec![],
            read_timeout_ms: 1,
        }
        .clamped();
        assert_eq!(read.top_processes, CEILINGS.top_processes);
        assert_eq!(read.read_timeout_ms, CEILINGS.min_read_timeout_ms);
    }

    fn p(pid: u32, memory_mb: u64, cpu: Option<f32>) -> BusyProcess {
        BusyProcess {
            pid,
            memory_bytes: memory_mb * MB,
            cpu_percent: cpu,
        }
    }

    #[test]
    fn the_busiest_are_the_top_by_cpu_and_the_top_by_memory() {
        let all = vec![
            p(1, 10, Some(90.0)),
            p(2, 900, Some(1.0)),
            p(3, 500, Some(50.0)),
            p(4, 20, Some(0.0)),
        ];
        let pids = |v: Vec<BusyProcess>| v.into_iter().map(|p| p.pid).collect::<Vec<_>>();
        // Top 1 by memory (2) and top 1 by CPU (1), memory order.
        assert_eq!(pids(busiest(all.clone(), 1)), [2, 1]);
        assert_eq!(pids(busiest(all.clone(), 2)), [2, 3, 1]);
        assert!(busiest(all, 0).is_empty());
        // On a first read no share is known: memory alone ranks.
        let first = vec![p(1, 10, None), p(2, 900, None)];
        assert_eq!(pids(busiest(first, 1)), [2]);
    }

    #[test]
    fn a_path_maps_to_the_mount_holding_it_on_any_os() {
        let mounts: Vec<String> = ["C:\\", "D:\\", "D:\\Work", "/", "/Volumes/Big"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(mount_for("C:\\Projects\\shop", &mounts), Some(0));
        assert_eq!(mount_for("d:\\work\\shop", &mounts), Some(2), "any case");
        assert_eq!(
            mount_for("D:\\Workshop", &mounts),
            Some(1),
            "whole names only"
        );
        assert_eq!(mount_for("\\\\?\\D:\\Work\\shop", &mounts), Some(2));
        assert_eq!(mount_for("D:", &mounts), Some(1));
        assert_eq!(mount_for("/Volumes/Big/wt", &mounts), Some(4));
        assert_eq!(mount_for("/opt/shop", &mounts), Some(3));
        assert_eq!(mount_for("E:\\x", &mounts[..2]), None);
    }

    static CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn test_clock() -> u64 {
        CLOCK_MS.load(Ordering::SeqCst)
    }

    #[test]
    fn the_os_gives_a_reading_and_a_cpu_share_only_over_a_long_enough_window() {
        let here = std::env::current_dir().unwrap();
        let os = OsLoad::with_clock(test_clock);
        let first = os.read(&[(VolumeRole::Project, here.clone())], 3);
        assert!(first.cpus >= 1);
        assert!(first.memory.is_ok());
        assert!(first.volumes[0].1.is_ok());
        let busy = first.busiest.unwrap();
        assert!(!busy.is_empty() && busy.len() <= 6);
        assert!(busy.iter().all(|p| p.cpu_percent.is_none()));
        // Too soon after the last scan: the share is unknown, and the window starts again.
        CLOCK_MS.fetch_add(MIN_CPU_WINDOW_MS - 1, Ordering::SeqCst);
        let soon = os.read(&[], 3).busiest.unwrap();
        assert!(!soon.is_empty());
        assert!(soon.iter().all(|p| p.cpu_percent.is_none()));
        CLOCK_MS.fetch_add(MIN_CPU_WINDOW_MS, Ordering::SeqCst);
        let second = os.read(&[], 3).busiest.unwrap();
        assert!(!second.is_empty());
        assert!(second.iter().all(|p| p.cpu_percent.is_some()));
        // No process scan when none is asked for.
        assert_eq!(os.read(&[], 0).busiest, Ok(Vec::new()));
    }

    #[test]
    fn a_read_ties_busy_processes_to_each_projects_newest_records_up_to_the_codes_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::WorkflowsConfig::new(
            dir.path().join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();
        wf.tx(|tx| {
            for (project, pid) in [
                ("proj", 4_100_001),
                ("other", 4_100_009),
                ("proj", 4_100_002),
                ("proj", 4_100_003),
            ] {
                tx.execute(
                    "INSERT INTO recorded_processes (project_id, workflow_id, kind, pid,
                       start_time, process_group, recorded_at)
                     VALUES (?1, 'run', 'preview', ?2, 7, 0, '2026-12-20T00:00:00Z')",
                    rusqlite::params![project, pid],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let pids = |rows: &[crate::processes::RecordedRow]| -> Vec<u32> {
            rows.iter().map(|r| r.pid).collect()
        };
        // Each project's newest, up to the cap: the busy project never pushes the other out.
        let (rows, limited) = wf.recorded_open(2).unwrap();
        assert_eq!(pids(&rows), [4_100_003, 4_100_002, 4_100_009]);
        assert!(limited);
        let (rows, limited) = wf.recorded_open(3).unwrap();
        assert_eq!(pids(&rows), [4_100_003, 4_100_002, 4_100_009, 4_100_001]);
        assert!(!limited);
    }
}
