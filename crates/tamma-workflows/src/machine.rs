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
//! ([`CEILINGS`]): a flow may tighten them, never loosen them. With no definition provided, or
//! one that did not load, the gate applies only those, so work goes on, and says so
//! ([`crate::shared_flows::UNAVAILABLE_EVENT`], [`crate::shared_flows::DISABLED_EVENT`]).
//!
//! The gate is a first-in, first-out queue: only the oldest waiting step reads and may take a
//! place. A cancelled run or a shutting-down daemon leaves the queue at once. Every hold, a
//! step that goes on with a limit unreadable, and every way out of the queue is an event.
//!
//! Privacy: outputs and events carry counts, sizes, kinds and the asking project's ids; never a
//! process id, a process name, a path, or another project's ids.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::processes::{RecordedRow, Seen};
use crate::shared_flows::{
    trigger, FlowRange, FlowStamp, Loaded, SharedFlow, DISABLED, DISABLED_EVENT, UNAVAILABLE,
};
use crate::Workflows;

pub const CHECK_FLOW: &str = "machine.load.check";
/// Recorded by `load.report`.
pub const CHECKED_EVENT: &str = "MACHINE.LOAD.CHECKED";
/// Recorded when the gate holds a heavy step, lets it go, or it leaves the queue.
pub const HELD_EVENT: &str = "MACHINE.LOAD.HELD";
/// The gate could not read a volume's free space while it applied only the code's disk floor:
/// the step went on. Said once per volume until a read of it works again. The volume's role and
/// why, never its path.
pub const DISK_UNKNOWN_EVENT: &str = "MACHINE.LOAD.DISK_UNKNOWN";
/// What asked for the check, in the event that says the gate has none.
const HEAVY_STEP: &str = "heavy-step";

/// Every `outcome` the `load.*` steps give.
pub mod outcome {
    pub const READ: &str = "read";
    pub const OK: &str = "ok";
    pub const BUSY: &str = "busy";
    pub const UNKNOWN: &str = "unknown";
    /// Nothing the stop flow can act on.
    pub const NONE: &str = "none";
    /// Counted only: the flow does not stop on this trigger.
    pub const REPORTED: &str = "reported";
    /// A new run of the stop flow started.
    pub const STOP_STARTED: &str = "stop_started";
    /// No new run started; `reason` says why.
    pub const STOP_NOT_STARTED: &str = "stop_not_started";
    /// The stop flow is not installed or is off: nothing was counted or stopped.
    pub const UNAVAILABLE: &str = "unavailable";
}

/// `load.read`: the machine now, each busy process tied to what started it.
pub const READ: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "load.read",
    action_key: "platform-task:machine.load.read",
    mutating: false,
    level: 0,
    title: "Read how busy this computer is",
    description: "Reads CPU load, free memory, free disk space on the requested volumes, and the busiest processes. Changes nothing.",
    outcomes: &[outcome::READ],
    after: &[],
    needs_own_run: false,
};

/// `load.judge`: the reading against the flow's limits.
pub const JUDGE: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "load.judge",
    action_key: "platform-task:machine.load.read",
    mutating: false,
    level: 0,
    title: "Judge the reading against the flow's limits",
    description: "Compares the machine reading and running heavy steps against the flow's limits and queue rules. Changes nothing.",
    outcomes: &[outcome::OK, outcome::BUSY, outcome::UNKNOWN],
    after: &["load.read"],
    needs_own_run: false,
};

/// `load.leftovers`: counting, and on the flow's triggers stopping, what ended runs left.
pub const LEFTOVERS: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "load.leftovers",
    action_key: "effect:process.stop.recorded",
    mutating: true,
    level: 0,
    title: "Stop the processes Tamma's ended runs left behind?",
    description: "Counts recorded processes left behind by ended runs and starts the configured stop flow when the trigger allows it.",
    outcomes: &[
        outcome::NONE,
        outcome::REPORTED,
        outcome::STOP_STARTED,
        outcome::STOP_NOT_STARTED,
        outcome::UNAVAILABLE,
    ],
    after: &["load.read"],
    needs_own_run: false,
};

/// `load.report`: the check's result in counts.
pub const REPORT: crate::shared_flows::Primitive = crate::shared_flows::Primitive {
    id: "load.report",
    action_key: "platform-task:machine.load.read",
    mutating: false,
    level: 0,
    title: "Report how busy this computer is",
    description: "Reports the machine load check result in counts and limit names without paths or process ids. Changes nothing.",
    outcomes: &[outcome::OK, outcome::BUSY, outcome::UNKNOWN],
    after: &["load.judge"],
    needs_own_run: false,
};

const MB: u64 = 1024 * 1024;

/// The code's ceilings and floors. A flow may ask for less (tighter), never more.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ceilings {
    pub top_processes: usize,
    pub read_timeout_ms: u64,
    /// The shortest read timeout (a floor: a flow cannot make every read time out). A read is
    /// memory, the load, a statvfs per volume and, when asked, a process scan: on a busy
    /// computer, exactly when it matters, that takes hundreds of milliseconds, so a read gets a
    /// second at least.
    pub min_read_timeout_ms: u64,
    /// The highest load per CPU a flow may allow.
    pub max_load_per_cpu: f64,
    /// The lowest load per CPU a flow may set (above zero, or every step would wait).
    pub min_load_per_cpu: f64,
    /// The highest measured CPU share, in percent, a flow may allow.
    pub max_cpu_percent: f64,
    /// The lowest measured CPU share a flow may set (or every step would wait).
    pub min_cpu_percent: f64,
    /// The least free memory a flow may accept. A floor too: under it no heavy step runs, even
    /// after the flow's wait (it fails, as on a full disk).
    pub min_free_memory_mb: u64,
    /// The least free disk a flow may accept.
    pub min_free_disk_mb: u64,
    pub max_heavy_steps: u32,
    /// The most heavy steps of one kind at once.
    pub max_heavy_of_kind: u32,
    pub queue_wait_ms: u64,
    /// The shortest queue wait (a floor: a flow cannot fail or let a step go at its first look).
    pub min_queue_wait_ms: u64,
    pub recheck_ms: u64,
    /// The shortest look-again interval (a floor, so a flow cannot make the gate spin).
    pub min_recheck_ms: u64,
    /// The most open records one read ties busy processes to.
    pub recorded_open: usize,
    /// The oldest window a CPU share may be measured over: a share since a scan longer ago
    /// than the flow's `cpu_window_ms` is unknown (it would say little about now).
    pub cpu_window_ms: u64,
}

pub const CEILINGS: Ceilings = Ceilings {
    top_processes: 50,
    read_timeout_ms: 10_000,
    min_read_timeout_ms: 1_000,
    max_load_per_cpu: 8.0,
    min_load_per_cpu: 0.1,
    max_cpu_percent: 100.0,
    min_cpu_percent: 10.0,
    min_free_memory_mb: 256,
    min_free_disk_mb: 1024,
    max_heavy_steps: 16,
    max_heavy_of_kind: 16,
    queue_wait_ms: 3_600_000,
    min_queue_wait_ms: 1_000,
    recheck_ms: 60_000,
    min_recheck_ms: 250,
    recorded_open: 1_000,
    cpu_window_ms: 600_000,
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
    /// The oldest window a busy process's CPU share is measured over; a share over an older
    /// one is unknown.
    pub cpu_window_ms: u64,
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
            cpu_window_ms: self
                .cpu_window_ms
                .clamp(MIN_CPU_WINDOW_MS, CEILINGS.cpu_window_ms),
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

    /// The kind's steps as a person reads them.
    fn in_words(self) -> &'static str {
        match self {
            Self::TestRun => "test runs",
            Self::Build => "builds",
            Self::MutationRun => "mutation runs",
            Self::Browser => "browser checks",
        }
    }
}

/// One kind's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindLimit {
    pub max: u32,
}

/// The volumes the gate reads when it has no check: the code's disk floor holds on both.
const FLOOR_VOLUMES: [VolumeRole; 2] = [VolumeRole::TammaHome, VolumeRole::Project];

/// A step asking the gate for a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeavyStep<'a> {
    Kind(HeavyKind),
    /// A project check of this family (`tests`, `lint`, `build`): the flow's `checks` say
    /// which kind it counts as.
    Check(&'a str),
}

impl HeavyStep<'_> {
    /// The kind a step counts as without a check to map its family: its own, or a build (the
    /// heaviest when nothing says otherwise). Only named in events: without a check nothing is
    /// counted.
    fn without_flow(self) -> HeavyKind {
        match self {
            Self::Kind(kind) => kind,
            Self::Check(_) => HeavyKind::Build,
        }
    }
}

impl From<HeavyKind> for HeavyStep<'_> {
    fn from(kind: HeavyKind) -> Self {
        Self::Kind(kind)
    }
}

/// The kind each family of project checks counts as. A family left out counts as the heaviest
/// kind ([`JudgeParams::kind_of`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckKinds {
    #[serde(default)]
    pub tests: Option<HeavyKind>,
    #[serde(default)]
    pub lint: Option<HeavyKind>,
    #[serde(default)]
    pub build: Option<HeavyKind>,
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

/// A value the gate reads, and the limit on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Measure {
    Cpu,
    Memory,
    Disk,
}

/// One limit of the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Limit {
    Of(Measure),
    /// Heavy steps of every kind together.
    HeavySteps,
    /// Heavy steps of one kind.
    HeavyKind(HeavyKind),
}

impl Limit {
    /// The limit as a person reads it (the app says it in the person's language from the
    /// event's `over`; this is the error's English).
    pub fn in_words(self) -> String {
        match self {
            Self::Of(Measure::Cpu) => "the processor is busy".into(),
            Self::Of(Measure::Memory) => "memory is low".into(),
            Self::Of(Measure::Disk) => "disk space is low".into(),
            Self::HeavySteps => "too many heavy steps are running".into(),
            Self::HeavyKind(kind) => format!("too many {} are running", kind.in_words()),
        }
    }
}

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Of(Measure::Cpu) => f.write_str("cpu"),
            Self::Of(Measure::Memory) => f.write_str("memory"),
            Self::Of(Measure::Disk) => f.write_str("disk"),
            Self::HeavySteps => f.write_str("heavy_steps"),
            Self::HeavyKind(kind) => write!(f, "heavy_steps.{}", kind.as_str()),
        }
    }
}

impl Serialize for Limit {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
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
    /// The busiest all CPUs may be, in percent, where CPU is judged by its measured share (no
    /// load average: Windows).
    pub max_cpu_percent: f64,
    pub min_free_memory_mb: u64,
    pub min_free_disk_mb: u64,
    pub max_heavy_steps: u32,
    pub heavy: HeavyLimits,
    pub checks: CheckKinds,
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
        let cpu_percent = if self.max_cpu_percent.is_finite() {
            self.max_cpu_percent
                .clamp(CEILINGS.min_cpu_percent, CEILINGS.max_cpu_percent)
        } else {
            CEILINGS.max_cpu_percent
        };
        Self {
            max_load_per_cpu: load,
            max_cpu_percent: cpu_percent,
            min_free_memory_mb: self.min_free_memory_mb.max(CEILINGS.min_free_memory_mb),
            min_free_disk_mb: self.min_free_disk_mb.max(CEILINGS.min_free_disk_mb),
            max_heavy_steps: self.max_heavy_steps.clamp(1, CEILINGS.max_heavy_steps),
            heavy: self.heavy.clamped(),
            queue_wait_ms: self
                .queue_wait_ms
                .clamp(CEILINGS.min_queue_wait_ms, CEILINGS.queue_wait_ms),
            recheck_ms: self
                .recheck_ms
                .clamp(CEILINGS.min_recheck_ms, CEILINGS.recheck_ms),
            // A step never writes to a disk that stayed full: no flow can let it go on.
            on_timeout: TimeoutRules {
                disk: OnTimeout::Fail,
                ..self.on_timeout
            },
            ..*self
        }
    }

    /// The kind `step` counts as: its own, or the one the flow gives its family of checks. A
    /// family the flow gives none counts as the kind with the fewest places (a build among
    /// equals): never as a lighter one.
    fn kind_of(&self, step: HeavyStep<'_>) -> HeavyKind {
        let family = match step {
            HeavyStep::Kind(kind) => return kind,
            HeavyStep::Check(family) => family,
        };
        let mapped = match family {
            "tests" => self.checks.tests,
            "lint" => self.checks.lint,
            "build" => self.checks.build,
            _ => None,
        };
        mapped.unwrap_or_else(|| {
            HeavyKind::ALL
                .into_iter()
                .min_by_key(|k| (self.heavy.of(*k), *k != HeavyKind::Build))
                .unwrap_or(HeavyKind::Build)
        })
    }

    fn on_unknown(&self, measure: Measure) -> OnUnknown {
        match measure {
            Measure::Cpu => self.on_unknown.cpu,
            Measure::Memory => self.on_unknown.memory,
            Measure::Disk => self.on_unknown.disk,
        }
    }

    fn on_timeout(&self, limit: Limit) -> OnTimeout {
        match limit {
            Limit::Of(Measure::Cpu) => self.on_timeout.cpu,
            Limit::Of(Measure::Memory) => self.on_timeout.memory,
            Limit::Of(Measure::Disk) => self.on_timeout.disk,
            Limit::HeavySteps | Limit::HeavyKind(_) => self.on_timeout.heavy_steps,
        }
    }
}

/// `load.leftovers`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftoverParams {
    /// The flow that stops leftovers (started on [`trigger::LOAD_LEFTOVERS`]). What it lists is what
    /// counts as left over.
    pub flow: String,
    /// The triggers on which leftovers start `flow`. On any other trigger they are counted and
    /// reported, never stopped. [`trigger::HEAVY_HOLD`] lets the gate start it when it holds a heavy
    /// step. Each other entry is one of the check's own triggers.
    pub stop_on: Vec<String>,
}

/// Refuses a definition whose `load.leftovers` starts the flow itself or a workflow built into
/// Tamma, or stops on a trigger the flow never starts on (a typo would silently never stop).
/// (`requires.flows` declaration is already enforced by `flow_tooling::read_definition`.) A cycle
/// through other flows is refused once they are all loaded ([`leftovers_flow`]).
pub(crate) fn check_leftovers(flow: &SharedFlow) -> std::result::Result<(), String> {
    let Some((stage_idx, ask)) = flow.stages.iter().enumerate().find_map(|(i, s)| match s {
        crate::engine::StageDef::Action { action, params, .. } if action == LEFTOVERS.id => {
            serde_json::from_value::<LeftoverParams>(params.clone())
                .ok()
                .map(|p| (i, p))
        }
        _ => None,
    }) else {
        return Ok(());
    };
    if ask.flow == flow.id {
        return Err("load.leftovers starts itself".into());
    }
    if crate::engine::definition(&ask.flow).is_some() {
        return Err("load.leftovers starts a workflow built into Tamma".into());
    }
    match ask
        .stop_on
        .iter()
        .enumerate()
        .find(|(_, t)| *t != trigger::HEAVY_HOLD && !flow.triggers.contains_key(*t))
    {
        Some((idx, _)) => Err(format!(
            "load.leftovers at /stages/{stage_idx}/params/stop_on/{idx} is neither {} nor a trigger of the flow",
            trigger::HEAVY_HOLD
        )),
        None => Ok(()),
    }
}

/// The flow `flow`'s `load.leftovers` starts, when it has that step.
pub(crate) fn leftovers_flow(flow: &SharedFlow) -> Option<String> {
    stage_params::<LeftoverParams>(&flow.stages, LEFTOVERS.id).map(|p| p.flow)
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
    /// The read was not asked for it (the disk floor asks for no CPU share).
    NotAsked,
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
    /// How busy all CPUs were, in percent, over the window since the last read: what CPU is
    /// judged by where there is no load average (Windows).
    pub cpu_share: Got<f64>,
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
            cpu_share: Err(Unreadable::Failed),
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
    /// Reads the machine; `processes.top == 0` reads no processes.
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], processes: ProcessAsk) -> LoadReading;
}

/// The busy processes a read lists: the `top` busiest, each with its CPU share when it was
/// measured over a window of [`MIN_CPU_WINDOW_MS`] to `cpu_window_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessAsk {
    pub top: usize,
    /// The longest window a CPU share may be measured over; [`NO_CPU`] asks for none.
    pub cpu_window_ms: u64,
}

/// A `cpu_window_ms` that asks for no CPU share: the read takes no CPU sample and no pause.
pub const NO_CPU: u64 = 0;

/// The OS, through `sysinfo`. One per daemon ([`OsLoad::shared`]): a process's CPU share is
/// measured between two reads of the same `System`, at least [`MIN_CPU_WINDOW_MS`] apart.
#[derive(Debug)]
pub struct OsLoad {
    sys: Mutex<OsState>,
    /// Milliseconds on a clock that only goes forward.
    now: fn() -> u64,
    /// Waits this many milliseconds on that clock.
    pause: fn(u64),
}

/// The shortest time between two process scans that gives a CPU share; a share over a shorter
/// time is mostly noise, and is unknown.
pub const MIN_CPU_WINDOW_MS: u64 = 200;

#[derive(Debug, Default)]
struct OsState {
    sys: sysinfo::System,
    /// When the last process scan ran: the start of the next CPU share's window.
    last_scan: Option<u64>,
    /// When the CPUs' use was last refreshed: the start of the next machine share's window.
    last_cpu: Option<u64>,
}

impl Default for OsLoad {
    fn default() -> Self {
        fn monotonic_ms() -> u64 {
            static START: OnceLock<std::time::Instant> = OnceLock::new();
            let start = START.get_or_init(std::time::Instant::now);
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
        }
        Self::with_clock(monotonic_ms, |ms| {
            std::thread::sleep(Duration::from_millis(ms))
        })
    }
}

impl OsLoad {
    /// The one OS source of this process.
    pub fn shared() -> Arc<dyn LoadSource> {
        static ONE: OnceLock<Arc<OsLoad>> = OnceLock::new();
        ONE.get_or_init(Arc::default).clone()
    }

    fn with_clock(now: fn() -> u64, pause: fn(u64)) -> Self {
        Self {
            sys: Mutex::default(),
            now,
            pause,
        }
    }
}

impl LoadSource for OsLoad {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], processes: ProcessAsk) -> LoadReading {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        let top = processes.top;
        let mut state = crate::service::lock(&self.sys);
        let now = (self.now)();
        // A share over too short a window is noise; over one longer than the flow's, it says
        // little about now: both are unknown, and the window starts again.
        let in_window = |then: u64| {
            (MIN_CPU_WINDOW_MS..=processes.cpu_window_ms).contains(&now.saturating_sub(then))
        };
        let cpu_share = if processes.cpu_window_ms == NO_CPU {
            Err(Unreadable::NotAsked)
        } else {
            state.sys.refresh_cpu_usage();
            // With no sample in the window (the first read, or one after an idle gap), a
            // second sample the shortest window later: a burst's first step is not judged on
            // unknown.
            let mut sampled = now;
            if !state.last_cpu.is_some_and(in_window) {
                (self.pause)(MIN_CPU_WINDOW_MS);
                state.sys.refresh_cpu_usage();
                sampled = (self.now)();
            }
            state.last_cpu = Some(sampled);
            Ok(f64::from(state.sys.global_cpu_usage()))
        };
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
            // Timed when it runs, after any pause for the CPU sample.
            let scanned = (self.now)();
            let measured = state.last_scan.replace(scanned).is_some_and(|then| {
                (MIN_CPU_WINDOW_MS..=processes.cpu_window_ms)
                    .contains(&scanned.saturating_sub(then))
            });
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
        // Only the volume holding each folder is read, never every mount (a network one can
        // hang).
        let volumes = volumes
            .iter()
            .map(|(role, path)| (*role, folder_volume(path).map_err(|_| Unreadable::Failed)))
            .collect();
        LoadReading {
            cpus: cpus(),
            // Windows has no load average (sysinfo gives zeros there).
            cpu_share,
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

/// The size and free space (for this user) of the volume holding `path`, its links resolved
/// first (a link's own folder may be on another volume than what it points at).
fn folder_volume(path: &Path) -> std::io::Result<VolumeFree> {
    let path = tamma_core::paths::canonicalize(path)?;
    let (free_bytes, total_bytes) = volume_space(&path)?;
    Ok(VolumeFree {
        free_bytes,
        total_bytes,
    })
}

/// `(free for this user, total)` bytes of the volume holding `path`.
#[cfg(unix)]
fn volume_space(path: &Path) -> std::io::Result<(u64, u64)> {
    let st = rustix::fs::statvfs(path)?;
    // Block counts are in fragment-size units; a system that leaves that 0 means the block size.
    let unit = if st.f_frsize == 0 {
        st.f_bsize
    } else {
        st.f_frsize
    };
    Ok((
        st.f_bavail.saturating_mul(unit),
        st.f_blocks.saturating_mul(unit),
    ))
}

/// `(free for this user, total)` bytes of the volume holding `path`.
#[cfg(windows)]
fn volume_space(path: &Path) -> std::io::Result<(u64, u64)> {
    tamma_providers::volume_space::of(path)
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

/// How a reading stands against the limits: the limits crossed, the limits whose input is
/// unreadable (never "fine"), and what was unreadable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Judged {
    pub over: Vec<Limit>,
    pub unknown: Vec<Measure>,
    pub unreadable: Vec<String>,
}

impl Judged {
    pub fn outcome(&self) -> &'static str {
        if !self.over.is_empty() {
            outcome::BUSY
        } else if !self.unknown.is_empty() {
            outcome::UNKNOWN
        } else {
            outcome::OK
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
        j.over.push(Limit::HeavySteps);
    }
    if let Some((kind, n)) = running.of_kind {
        if n >= limits.heavy.of(kind) {
            j.over.push(Limit::HeavyKind(kind));
        }
    }
    // The load average where the OS has one; else (Windows) how busy all CPUs were.
    match (reading.load_1m, reading.cpu_share) {
        (Ok(load), _) if load > limits.max_load_per_cpu * f64::from(reading.cpus.max(1)) => {
            j.over.push(Limit::Of(Measure::Cpu));
        }
        (Ok(_), _) => {}
        (Err(_), Ok(share)) if share > limits.max_cpu_percent => {
            j.over.push(Limit::Of(Measure::Cpu));
        }
        (Err(_), Ok(_)) => {}
        (Err(_), Err(_)) => j.unknown.push(Measure::Cpu),
    }
    match reading.memory {
        Ok(m) if m.available_bytes < limits.min_free_memory_mb.saturating_mul(MB) => {
            j.over.push(Limit::Of(Measure::Memory));
        }
        Ok(_) => {}
        Err(_) => j.unknown.push(Measure::Memory),
    }
    let min_disk = limits.min_free_disk_mb.saturating_mul(MB);
    if reading
        .volumes
        .iter()
        .any(|(_, v)| v.is_ok_and(|v| v.free_bytes < min_disk))
    {
        j.over.push(Limit::Of(Measure::Disk));
    } else if reading.volumes.iter().any(|(_, v)| v.is_err()) {
        j.unknown.push(Measure::Disk);
    }
    j
}

/// Who a provider turn is for, as the daemon's turn registry has it: its run (a work run, a
/// dev run, a requirements run, or a chat's) and its project, when the turn names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOwner {
    pub workflow_id: String,
    pub project_id: Option<String>,
}

/// Looks up who a running provider turn is for (the daemon's turn registry).
pub type TurnOwners = Arc<dyn Fn(&str) -> Option<TurnOwner> + Send + Sync>;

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
    state: Mutex<GateState>,
    changed: Condvar,
    reader: Reader,
    /// That the gate applies only the code's disk floor was said; unset once the flow is there.
    said_off: AtomicBool,
    /// The volumes whose free space the disk floor could not read, said once each until a read
    /// of it works again.
    disk_unknown: Mutex<BTreeSet<VolumeRole>>,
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
    /// Waiting steps and their kinds, oldest first. A step may read and take a place once every
    /// step before it is of another kind and held only by its own kind's count: steps of one
    /// kind keep their order, and a kind with no room holds up no other kind.
    queue: VecDeque<(u64, HeavyKind)>,
    /// The waiting steps whose last look found only their own kind's count crossed.
    kind_only: BTreeSet<u64>,
    next_ticket: u64,
    /// The last reading, what it was asked for and when it was taken (clock ms): reused until
    /// the flow's next look, for the same volumes and process count only (another project's
    /// disk is another reading).
    last: Option<(GateKey, i64, Arc<LoadReading>)>,
    /// Measured limits a step already waited out: a later step crossing only these waits one
    /// look, not the whole wait again, until a reading shows them met. A count is never here:
    /// every step waits out a count in full.
    exhausted: BTreeSet<Limit>,
    /// The daemon is shutting down: nothing more is let in.
    closed: bool,
}

impl GateState {
    fn leave_line(&mut self, ticket: u64) {
        self.queue.retain(|(t, _)| *t != ticket);
        self.kind_only.remove(&ticket);
    }

    /// Whether `ticket` (of `kind`) may look now: every step before it is of another kind and
    /// was held only by its own kind's count.
    fn may_look(&self, ticket: u64, kind: HeavyKind) -> bool {
        self.queue
            .iter()
            .take_while(|(t, _)| *t != ticket)
            .all(|(t, k)| *k != kind && self.kind_only.contains(t))
    }
}

/// The volumes (with none for a folder not known) and the process count a gate reading is of.
type GateKey = (Vec<(VolumeRole, Option<PathBuf>)>, ProcessAsk);

/// What a gate reading asks of processes: it lists none (it judges no process), and measures
/// how busy the CPUs were over the flow's window at most.
fn gate_processes(cpu_window_ms: u64) -> ProcessAsk {
    ProcessAsk {
        top: 0,
        cpu_window_ms,
    }
}

/// What the gate applies now: the check's limits, or, without a check, only the code's disk
/// floor.
enum Policy {
    Flow(FlowLimits),
    /// Why there is no check.
    Off(Off),
}

/// The loaded check's limits.
struct FlowLimits {
    read: ReadParams,
    judge: JudgeParams,
    /// The flow a hold starts for the asking project's leftovers, when the check says so.
    stop_on_hold: Option<StopFlow>,
    version: String,
}

/// Why the gate has no flow.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Off {
    /// No definition is provided, with the absent reason (`flow_unavailable`,
    /// `flows_not_fetched`, or `flow_downloading`).
    Missing(&'static str),
    /// The definition did not load, for this reason.
    Broken(String),
}

/// The flow that stops leftovers, as the check declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StopFlow {
    id: String,
    /// The versions the check takes.
    range: FlowRange,
}

/// A stop flow of no version in the check's range is as good as none.
const OUT_OF_RANGE: &str = "flow_version_out_of_range";

impl StopFlow {
    /// What `check`'s `load.leftovers` step starts; `None` without one.
    fn of(check: &SharedFlow) -> Option<(Self, LeftoverParams)> {
        let ask = stage_params::<LeftoverParams>(&check.stages, LEFTOVERS.id)?;
        let range = *check.requires.flows.get(&ask.flow)?;
        Some((
            Self {
                id: ask.flow.clone(),
                range,
            },
            ask,
        ))
    }

    /// What the flow a start would use lists, or why it cannot be used.
    fn lists(
        &self,
        flows: &Loaded,
    ) -> std::result::Result<crate::processes::ListParams, &'static str> {
        if flows.broken(&self.id).is_some() {
            return Err(DISABLED);
        }
        // Turned off in the flow store, also after the run that asks started: nothing new
        // starts on it (nor on a flow it starts).
        if let Some(refused) = flows.start_refused(&self.id) {
            return Err(refused.reason());
        }
        let flow = flows.flow(&self.id).ok_or_else(|| flows.absent(&self.id))?;
        if !self.range.matches(flow.version) {
            return Err(OUT_OF_RANGE);
        }
        stage_params(&flow.stages, crate::processes::LIST.id).ok_or(DISABLED)
    }
}

impl LoadGate {
    pub fn new(source: Arc<dyn LoadSource>) -> Self {
        Self {
            source,
            state: Mutex::default(),
            changed: Condvar::new(),
            reader: Reader::default(),
            said_off: AtomicBool::new(false),
            disk_unknown: Mutex::default(),
        }
    }

    /// The limits of the check in `flows`, or why there are none.
    fn policy(flows: &Loaded) -> Policy {
        if let Some(broken) = flows.broken(CHECK_FLOW) {
            return Policy::Off(Off::Broken(broken.reason.clone()));
        }
        let Some(flow) = flows.flow(CHECK_FLOW) else {
            return Policy::Off(Off::Missing(flows.absent(CHECK_FLOW)));
        };
        match (
            stage_params::<ReadParams>(&flow.stages, READ.id),
            stage_params::<JudgeParams>(&flow.stages, JUDGE.id),
        ) {
            (Some(read), Some(judge)) => Policy::Flow(FlowLimits {
                read: read.clamped(),
                judge: judge.clamped(),
                stop_on_hold: StopFlow::of(flow)
                    .filter(|(_, ask)| ask.stop_on.iter().any(|t| t == trigger::HEAVY_HOLD))
                    .map(|(stop, _)| stop),
                version: flow.version.to_string(),
            }),
            _ => Policy::Off(Off::Broken("no load.read or load.judge step".into())),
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
type ReadKey = (Vec<(VolumeRole, PathBuf)>, ProcessAsk);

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
        crate::service::lock(&self.gate.state).leave_line(self.ticket);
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

/// Why `reply` (of `workflow.shared.run`) started no new run; `None` when it did.
fn not_started(reply: &Value) -> Option<&str> {
    if reply["joined"] == true {
        Some("already_running")
    } else if reply["skipped"] == true {
        Some(reply["reason"].as_str().unwrap_or("skipped"))
    } else {
        None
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
    /// Turns the load gate on with `source`. Its limits are those of the check among the flows
    /// the host provided, looked up for each step. `load.read` reads from the same source.
    pub fn set_load_gate(&self, source: Arc<dyn LoadSource>) {
        let gate = Arc::new(LoadGate::new(source));
        if self
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
        {
            crate::service::lock(&gate.state).closed = true;
        }
        *crate::service::lock(&self.load_gate) = Some(gate);
    }

    /// Shutting down (the gate is closed): a step whose check could not run is left for the
    /// restart ([`shutting_down`]), never recorded as failed or skipped. `Ok` otherwise.
    pub fn unless_shutting_down(&self) -> Result<()> {
        let closed = self
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
            || crate::service::lock(&self.load_gate)
                .as_ref()
                .is_some_and(|gate| crate::service::lock(&gate.state).closed);
        if closed {
            Err(shutting_down())
        } else {
            Ok(())
        }
    }

    /// Shutting down: every step queued at the gate leaves the queue now, and none is let in.
    pub fn close_load_gate(&self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(gate) = crate::service::lock(&self.load_gate).clone() {
            crate::service::lock(&gate.state).closed = true;
            gate.wake();
        }
        self.drive_done.notify_all();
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
        top: ProcessAsk,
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
    pub(crate) fn heavy_permit<'s>(
        &self,
        run: Option<&str>,
        step: impl Into<HeavyStep<'s>>,
    ) -> Result<HeavyPermit> {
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
        let policy = LoadGate::policy(&self.shared_flows());
        let kind = match &policy {
            Policy::Flow(flow) => flow.judge.kind_of(step.into()),
            Policy::Off(_) => step.into().without_flow(),
        };
        match &policy {
            Policy::Flow(_) => gate.said_off.store(false, Ordering::SeqCst),
            Policy::Off(_) if gate.said_off.swap(true, Ordering::SeqCst) => {}
            Policy::Off(Off::Missing(reason)) => {
                self.say_flow_unavailable(CHECK_FLOW, None, HEAVY_STEP, reason)?;
            }
            Policy::Off(Off::Broken(reason)) => self.tx(|tx| {
                ev(
                    DISABLED_EVENT,
                    json!({
                        "flowId": CHECK_FLOW,
                        "flowVersion": null,
                        "reason": reason,
                        // Without the check only the code's disk floor holds.
                        "gate": "disk_floor",
                    }),
                )
                .emit(tx)
            })?,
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
            version: match &policy {
                Policy::Flow(flow) => Some(flow.version.as_str()),
                Policy::Off(_) => None,
            },
        };
        let volumes: &[VolumeRole] = match &policy {
            Policy::Flow(flow) => &flow.read.volumes,
            Policy::Off(_) => &FLOOR_VOLUMES,
        };
        let mut paths = Vec::new();
        for role in volumes {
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
        let mut started = self.clock_ms();
        // Without a loaded check the gate holds nothing: only the code's disk floor applies.
        let flow = match &policy {
            Policy::Flow(flow) => flow,
            Policy::Off(_) => return self.disk_floor_only(&gate, &asking, &paths, started),
        };
        let key: GateKey = (paths, gate_processes(flow.read.cpu_window_ms));
        let limits = flow.judge;
        let mut full = started.saturating_add(ms(limits.queue_wait_ms));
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
            state.queue.push_back((ticket, kind));
            ticket
        };
        // However this ends (a place, a refusal, a panic), the ticket leaves the line.
        let _in_line = InLine {
            gate: gate.clone(),
            ticket,
        };
        let leave = |outcome: &str, judged: &Judged, started: i64| -> Result<HeavyPermit> {
            self.leave_gate(&asking, outcome, judged, started)
        };
        let mut deadline: Option<i64> = None;
        let mut held: Option<Judged> = None;
        let mut queued = false;
        // The clock is the wall clock, and it can be set back. When it is, the start and the
        // deadlines move back with it: time already waited counts, and is not waited again.
        let mut seen = started;
        let mut look = |now: i64, started: &mut i64, full: &mut i64, deadline: &mut Option<i64>| {
            let back = seen.saturating_sub(now).max(0);
            *started = started.saturating_sub(back);
            *full = full.saturating_sub(back);
            *deadline = deadline.map(|d| d.saturating_sub(back));
            seen = now;
            now
        };
        loop {
            if cancelled() {
                return leave(
                    "cancelled",
                    held.as_ref().unwrap_or(&Judged::default()),
                    started,
                );
            }
            let mut state = crate::service::lock(&gate.state);
            if state.closed {
                drop(state);
                return leave(
                    "closed",
                    held.as_ref().unwrap_or(&Judged::default()),
                    started,
                );
            }
            if !state.may_look(ticket, kind) {
                if !queued {
                    drop(state);
                    self.gate_event(&asking, "queued", &Judged::default(), 0);
                    queued = true;
                    continue;
                }
                // Held up by a step before it: any step leaving or ending wakes this.
                let wait = Duration::from_millis(limits.recheck_ms);
                drop(match gate.changed.wait_timeout(state, wait) {
                    Ok((s, _)) => s,
                    Err(poisoned) => poisoned.into_inner().0,
                });
                continue;
            }
            let now = look(self.clock_ms(), &mut started, &mut full, &mut deadline);
            let fresh = state
                .last
                .as_ref()
                // A reading from "after" now (the clock was set back) is stale, not fresh.
                .filter(|(of, at, _)| *of == key && (0..recheck).contains(&now.saturating_sub(*at)))
                .map(|(.., r)| r.clone());
            let reading = match fresh {
                Some(r) => r,
                None => {
                    drop(state);
                    // The read waits no longer than the queue does, and at least its floor.
                    let until = now.saturating_add(ms(flow.read.read_timeout_ms)).min(
                        deadline
                            .unwrap_or(full)
                            .max(now.saturating_add(ms(CEILINGS.min_read_timeout_ms))),
                    );
                    let give_up = || crate::service::lock(&gate.state).closed || cancelled();
                    let r = Arc::new(self.read_load(
                        &gate.reader,
                        &gate.source,
                        &key.0,
                        key.1,
                        until,
                        &give_up,
                    ));
                    // A shutdown or a cancel during the read wins over what the cut-short read
                    // gave: the loop's top leaves the line, and nothing is kept of the read.
                    if give_up() {
                        continue;
                    }
                    state = crate::service::lock(&gate.state);
                    // A reading is as old as when it was taken: stamped after the read, a clock
                    // move during it would keep it fresh, and the next look would never come.
                    state.last = Some((key.clone(), now, r.clone()));
                    r
                }
            };
            let running = Running {
                total: state.running,
                of_kind: Some((kind, state.by_kind.get(&kind).copied().unwrap_or(0))),
            };
            let mut judged = judge(&reading, &limits, running);
            // An unreadable limit the flow holds on counts as crossed.
            let (hold, go): (Vec<Measure>, Vec<Measure>) = judged
                .unknown
                .drain(..)
                .partition(|m| limits.on_unknown(*m) == OnUnknown::Hold);
            judged.over.extend(hold.into_iter().map(Limit::Of));
            judged.unknown = go;
            // A limit met again is no longer waited out.
            state.exhausted.retain(|l| judged.over.contains(l));
            if judged.over == [Limit::HeavyKind(kind)] {
                // Steps of other kinds behind this one may look now.
                if state.kind_only.insert(ticket) {
                    gate.changed.notify_all();
                }
            } else {
                state.kind_only.remove(&ticket);
            }
            let now = look(self.clock_ms(), &mut started, &mut full, &mut deadline);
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
                // Under the code's memory floor no heavy step runs, whatever the flow says.
                let under_the_floor = judged.over.contains(&Limit::Of(Measure::Memory))
                    && reading.memory.is_ok_and(|m| {
                        m.available_bytes < CEILINGS.min_free_memory_mb.saturating_mul(MB)
                    });
                if under_the_floor
                    || judged
                        .over
                        .iter()
                        .any(|l| limits.on_timeout(*l) == OnTimeout::Fail)
                {
                    drop(state);
                    return leave("failed", &judged, started);
                }
                // Counts are never relaxed: only a measured limit is waited out for later steps.
                state.exhausted.extend(
                    judged
                        .over
                        .iter()
                        .copied()
                        .filter(|l| matches!(l, Limit::Of(_))),
                );
                self.admit(&gate, state, ticket, kind, run);
                self.gate_event(&asking, "waited_out", &judged, now - started);
                return Ok(self.permit(gate, kind, run));
            }
            if held.is_none() {
                drop(state);
                self.gate_event(&asking, "held", &judged, now - started);
                if let (Some(flow), Some(p)) = (&flow.stop_on_hold, asking.project) {
                    self.stop_leftovers_on_hold(&asking, flow, p, &judged, now - started);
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
        state.leave_line(ticket);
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

    /// The gate without a loaded check: no queue, no count, no limit of the flow's. A volume
    /// with less free space than the code's floor fails the step at once; one that cannot be
    /// read lets it go (the floor cannot say).
    fn disk_floor_only(
        &self,
        gate: &LoadGate,
        asking: &Asking<'_>,
        volumes: &[(VolumeRole, Option<PathBuf>)],
        started: i64,
    ) -> Result<HeavyPermit> {
        let closed = || crate::service::lock(&gate.state).closed;
        if closed() {
            return self.leave_gate(asking, "closed", &Judged::default(), started);
        }
        let cancelled = || {
            asking
                .run
                .is_some_and(|r| !self.run_is_live(r).unwrap_or(true))
        };
        let until = started.saturating_add(ms(CEILINGS.read_timeout_ms));
        let reading = self.read_load(
            &gate.reader,
            &gate.source,
            volumes,
            gate_processes(NO_CPU),
            until,
            &|| closed() || cancelled(),
        );
        // A shutdown or a cancel during the read wins over what the cut-short read gave.
        if closed() {
            return self.leave_gate(asking, "closed", &Judged::default(), started);
        }
        if cancelled() {
            return self.leave_gate(asking, "cancelled", &Judged::default(), started);
        }
        let floor = CEILINGS.min_free_disk_mb.saturating_mul(1024 * 1024);
        // A volume the floor cannot read lets the step go, never silently.
        for (role, free) in &reading.volumes {
            let first = {
                let mut said = crate::service::lock(&gate.disk_unknown);
                match free {
                    Ok(_) => {
                        said.remove(role);
                        None
                    }
                    Err(why) => said.insert(*role).then_some(*why),
                }
            };
            if let Some(why) = first {
                self.say_disk_unknown(asking, *role, why);
            }
        }
        if reading
            .volumes
            .iter()
            .any(|(_, free)| matches!(free, Ok(v) if v.free_bytes < floor))
        {
            let judged = Judged {
                over: vec![Limit::Of(Measure::Disk)],
                ..Judged::default()
            };
            self.gate_event(asking, "failed", &judged, self.clock_ms() - started);
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::Overloaded,
                "MACHINE.LOAD.DISK_FULL",
                format!(
                    "This computer's disk is almost full: less than {} MB is free, so the step \
                     did not run.",
                    CEILINGS.min_free_disk_mb
                ),
            ));
        }
        Ok(HeavyPermit::free())
    }

    /// [`DISK_UNKNOWN_EVENT`]: the volume's role and why, never its path.
    fn say_disk_unknown(&self, asking: &Asking<'_>, role: VolumeRole, why: Unreadable) {
        let sent = self.tx(|tx| {
            let mut e = ev(
                DISK_UNKNOWN_EVENT,
                json!({
                    "flowId": CHECK_FLOW,
                    "projectId": asking.project,
                    "workflowId": asking.run,
                    "step": asking.kind,
                    "volume": role,
                    "reason": why,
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
                "unreadable disk not recorded"
            );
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
                    "This computer is too busy for this step: {}.",
                    judged
                        .over
                        .iter()
                        .map(|l| l.in_words())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            // The same as any step the shutdown stops: left for the restart, never failed.
            "closed" => return Err(shutting_down()),
            _ => (
                tamma_core::ErrorCode::Conflict,
                "MACHINE.LOAD.CANCELLED",
                "the run was cancelled while its step waited".to_owned(),
            ),
        };
        Err(WorkflowError::coded(code, stable, message))
    }

    /// Runs `work` as a heavy step of `run`: with the gate on, it waits in line while the
    /// flow's limits are crossed, up to the flow's longest wait, then goes on or fails as the
    /// flow says. Each hold and each way out is an event. A step inside a heavy step of the
    /// same run on the same thread uses the outer step's place.
    pub fn heavy_step<'s, T>(
        &self,
        run: Option<&str>,
        step: impl Into<HeavyStep<'s>>,
        work: impl FnOnce() -> T,
    ) -> Result<T> {
        let _place = self.heavy_permit(run, step)?;
        Ok(work())
    }

    /// A held step's project has leftovers: starts `stop` for them, once per hold, and says so
    /// when a new run started. The stop runs on its own; the step keeps waiting.
    fn stop_leftovers_on_hold(
        &self,
        asking: &Asking<'_>,
        stop: &StopFlow,
        project: &str,
        judged: &Judged,
        waited_ms: i64,
    ) {
        let list = match stop.lists(&self.shared_flows()) {
            Ok(list) => list,
            Err(why) => {
                if let Err(e) =
                    self.say_flow_unavailable(&stop.id, Some(project), trigger::HEAVY_HOLD, why)
                {
                    tracing::warn!(
                        code = e.stable_code().unwrap_or("internal"),
                        "that no flow stops leftovers was not recorded"
                    );
                }
                return;
            }
        };
        let started = self.stoppable(project, &list).and_then(|n| {
            if n == 0 {
                return Ok(false);
            }
            let reply = self.start_stop_flow(&stop.id, project, false)?;
            if not_started(&reply).is_some() {
                return Ok(false);
            }
            // The start asked the host's driver to run it; without one it runs here (its waits
            // are capped).
            if let Some(id) = reply["workflow_id"].as_str().filter(|_| !self.has_kicker()) {
                self.drive(id)?;
            }
            Ok(true)
        });
        match started {
            Ok(true) => self.gate_event(asking, "leftovers_stop_started", judged, waited_ms),
            Ok(false) => {}
            Err(e) => tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "a held step's leftovers were not stopped"
            ),
        }
    }

    fn start_stop_flow(&self, flow: &str, project: &str, wait: bool) -> Result<Value> {
        self.shared_flow_run(
            json!({
                "flow_id": flow,
                "project_id": project,
                "trigger": trigger::LOAD_LEFTOVERS,
                "wait": wait,
            }),
            "tamma:machine-load",
        )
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
        let control = self.process_control();
        let Seen::Alive(start) = control.seen(pid) else {
            return Ok(Owner::NotTammas);
        };
        // The boot too: after a restart another process can have the id and the start time.
        let boot = control.boot_id();
        if let Some(row) = recorded
            .iter()
            .find(|r| r.pid == pid && r.start_time == start && boot.is_some() && r.boot_id == boot)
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
        // Whose turn: as the turn registry has it (a work run's, a dev run's, a requirements
        // run's, a chat's), else the run the turn is named for.
        let owners = crate::service::lock(&self.turn_owners).clone();
        let named = turn.map(|turn| {
            owners
                .and_then(|owners| owners(&turn))
                .unwrap_or(TurnOwner {
                    workflow_id: turn,
                    project_id: None,
                })
        });
        let Some(named) = named else {
            return Ok(Owner::AgentTurn { workflow_id: None });
        };
        let project = match named.project_id {
            Some(project) => Some(project),
            None => self.read(|c| {
                Ok(c.query_row(
                    "SELECT project_id FROM workflows WHERE workflow_id = ?1",
                    [&named.workflow_id],
                    |r| r.get::<_, String>(0),
                )
                .ok())
            })?,
        };
        Ok(match project {
            Some(project) if project != project_id => Owner::OtherProject,
            Some(_) => Owner::AgentTurn {
                workflow_id: Some(named.workflow_id),
            },
            None => Owner::AgentTurn { workflow_id: None },
        })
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
        let processes = ProcessAsk {
            top: ask.top_processes,
            cpu_window_ms: ask.cpu_window_ms,
        };
        let reading = self.read_load(reader, &source, &paths, processes, until, &|| false);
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
        Ok(done(json!({
            "outcome": outcome::READ,
            "cpus": reading.cpus,
            "cpu_share": reading.cpu_share.ok().map(|c| (c * 10.0).round() / 10.0),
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
            cpu_share: read["cpu_share"].as_f64().ok_or(Unreadable::Failed),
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

    /// `load.leftovers`: the project's records the stop flow (`flow`) can act on. On a trigger
    /// the check lists in `stop_on` it starts that flow; on any other it only counts them.
    pub(crate) fn load_leftovers(
        &self,
        wf: &WorkflowRow,
        stamp: &FlowStamp,
        ask: &LeftoverParams,
    ) -> Result<Step> {
        let flows = self.shared_flows();
        // The definition this run pinned says which versions of the stop flow it takes.
        let list = flows
            .flows
            .iter()
            .find(|f| f.id == stamp.flow_id && Some(f.version.to_string()) == stamp.flow_version)
            .and_then(StopFlow::of)
            .ok_or(UNAVAILABLE)
            .and_then(|(stop, _)| stop.lists(&flows));
        let list = match list {
            Ok(list) => list,
            Err(why) => {
                return Ok(done(json!({
                    "outcome": outcome::UNAVAILABLE,
                    "leftovers": null,
                    "reason": why,
                })))
            }
        };
        let leftovers = self.stoppable(&wf.project_id, &list)?;
        if leftovers == 0 {
            return Ok(done(json!({"outcome": outcome::NONE, "leftovers": 0})));
        }
        let stops = stamp
            .trigger
            .as_ref()
            .is_some_and(|t| ask.stop_on.contains(t));
        if !stops {
            return Ok(done(
                json!({"outcome": outcome::REPORTED, "leftovers": leftovers}),
            ));
        }
        let reply = self.start_stop_flow(&ask.flow, &wf.project_id, true)?;
        let why_not = not_started(&reply);
        Ok(done(json!({
            "outcome": if why_not.is_none() {
                outcome::STOP_STARTED
            } else {
                outcome::STOP_NOT_STARTED
            },
            "reason": why_not,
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
        // The loader lets no report run without its judge step, which always says one.
        let outcome = &judged["outcome"];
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
                    "leftovers": leftovers["leftovers"],
                    "stop": leftovers["outcome"],
                    "stopReason": leftovers["reason"],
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

/// What a heavy step the gate turned away at shutdown gets: [`crate::ports::DAEMON_STOPPING`],
/// on which every driver leaves the step for the restart.
pub(crate) fn shutting_down() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::ShuttingDown,
        crate::ports::DAEMON_STOPPING,
        "Tamma is stopping; the step runs again after the restart.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> JudgeParams {
        JudgeParams {
            max_load_per_cpu: 1.5,
            max_cpu_percent: 80.0,
            min_free_memory_mb: 1024,
            min_free_disk_mb: 5120,
            max_heavy_steps: 2,
            heavy: HeavyLimits {
                test_run: KindLimit { max: 2 },
                build: KindLimit { max: 1 },
                mutation_run: KindLimit { max: 1 },
                browser: KindLimit { max: 1 },
            },
            checks: CheckKinds::default(),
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
            cpu_share: Ok(10.0),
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
        assert_eq!(judge(&calm(), &limits(), two).over, [Limit::HeavySteps]);
        let one_build = Running {
            total: 1,
            of_kind: Some((HeavyKind::Build, 1)),
        };
        assert_eq!(
            judge(&calm(), &limits(), one_build).over,
            [Limit::HeavyKind(HeavyKind::Build)]
        );
        let busy_cpu = LoadReading {
            load_1m: Ok(12.1),
            ..calm()
        };
        assert_eq!(
            judge(&busy_cpu, &limits(), idle()).over,
            [Limit::Of(Measure::Cpu)]
        );
        let low_memory = LoadReading {
            memory: Ok(Memory {
                total_bytes: 16_384 * MB,
                available_bytes: 512 * MB,
            }),
            ..calm()
        };
        assert_eq!(
            judge(&low_memory, &limits(), idle()).over,
            [Limit::Of(Measure::Memory)]
        );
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
        assert_eq!(
            judge(&full_disk, &limits(), idle()).over,
            [Limit::Of(Measure::Disk)]
        );
    }

    #[test]
    fn a_value_the_os_cannot_give_is_unknown_never_fine() {
        let nothing = LoadReading::unreadable(Unreadable::TimedOut, &[VolumeRole::Project]);
        let judged = judge(&nothing, &limits(), idle());
        assert_eq!(judged.outcome(), "unknown");
        assert!(judged.over.is_empty());
        assert_eq!(
            judged.unknown,
            [Measure::Cpu, Measure::Memory, Measure::Disk]
        );
        assert_eq!(
            judged.unreadable,
            ["load", "memory", "disk.project", "processes"]
        );
        // One unreadable volume of two is still unknown, unless the other is full.
        let mut half = calm();
        half.volumes
            .push((VolumeRole::TammaHome, Err(Unreadable::NoFolder)));
        assert_eq!(judge(&half, &limits(), idle()).unknown, [Measure::Disk]);
    }

    #[test]
    fn a_flow_asking_past_the_ceilings_or_floors_gets_them() {
        let ask = JudgeParams {
            max_load_per_cpu: 1_000.0,
            max_cpu_percent: 1_000.0,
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
        assert_eq!(ask.max_cpu_percent, CEILINGS.max_cpu_percent);
        for (share, clamped) in [
            (0.0, CEILINGS.min_cpu_percent),
            (-1.0, CEILINGS.min_cpu_percent),
            (f64::NAN, CEILINGS.max_cpu_percent),
            (f64::INFINITY, CEILINGS.max_cpu_percent),
        ] {
            let asked = JudgeParams {
                max_cpu_percent: share,
                ..limits()
            };
            assert_eq!(asked.clamped().max_cpu_percent, clamped, "{share}");
        }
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
        assert_eq!(
            judge(&calm(), &huge, idle()).over,
            [Limit::Of(Measure::Memory)]
        );
        let read = ReadParams {
            top_processes: 1_000,
            volumes: vec![],
            read_timeout_ms: 1,
            cpu_window_ms: u64::MAX,
        }
        .clamped();
        assert_eq!(read.top_processes, CEILINGS.top_processes);
        assert_eq!(read.read_timeout_ms, CEILINGS.min_read_timeout_ms);
        // #966 review, item 10: a read gets at least a second.
        const { assert!(CEILINGS.min_read_timeout_ms >= 1_000) };
        assert_eq!(read.cpu_window_ms, CEILINGS.cpu_window_ms);
        let read = ReadParams {
            top_processes: 1,
            volumes: vec![],
            read_timeout_ms: 1,
            cpu_window_ms: 0,
        }
        .clamped();
        assert_eq!(read.cpu_window_ms, MIN_CPU_WINDOW_MS);
    }

    /// A disk that stayed full fails the step whatever the flow asks, and no flow can skip the
    /// wait.
    #[test]
    fn no_flow_loosens_the_disk_floor_or_skips_the_wait() {
        let ask = JudgeParams {
            queue_wait_ms: 0,
            on_timeout: TimeoutRules {
                disk: OnTimeout::Proceed,
                ..limits().on_timeout
            },
            ..limits()
        }
        .clamped();
        assert_eq!(ask.on_timeout.disk, OnTimeout::Fail);
        assert_eq!(ask.queue_wait_ms, CEILINGS.min_queue_wait_ms);
    }

    /// A family of checks counts as the kind the flow gives it; one it gives none, or the code
    /// does not know, as the kind with the fewest places.
    #[test]
    fn an_unmapped_family_of_checks_counts_as_the_heaviest_kind() {
        let mapped = JudgeParams {
            checks: CheckKinds {
                tests: Some(HeavyKind::TestRun),
                lint: Some(HeavyKind::TestRun),
                build: None,
            },
            ..limits()
        };
        let kind = |p: &JudgeParams, family| p.kind_of(HeavyStep::Check(family));
        assert_eq!(kind(&mapped, "tests"), HeavyKind::TestRun);
        assert_eq!(kind(&mapped, "lint"), HeavyKind::TestRun);
        assert_eq!(kind(&mapped, "build"), HeavyKind::Build);
        assert_eq!(kind(&mapped, "audit"), HeavyKind::Build);
        let mut few_tests = mapped;
        few_tests.heavy.build.max = 3;
        few_tests.heavy.mutation_run.max = 3;
        few_tests.heavy.browser.max = 3;
        assert_eq!(kind(&few_tests, "build"), HeavyKind::TestRun);
        assert_eq!(
            mapped.kind_of(HeavyKind::Browser.into()),
            HeavyKind::Browser
        );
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

    static CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn test_clock() -> u64 {
        CLOCK_MS.load(Ordering::SeqCst)
    }

    fn up_to(top: usize) -> ProcessAsk {
        ProcessAsk {
            top,
            cpu_window_ms: CEILINGS.cpu_window_ms,
        }
    }

    /// #966 review, item 9: without a load average (Windows), CPU is judged by its measured
    /// share; with neither, CPU is unknown.
    #[test]
    fn without_a_load_average_cpu_is_judged_by_its_measured_share() {
        let no_load = |share: Got<f64>| LoadReading {
            load_1m: Err(Unreadable::NotOnThisOs),
            cpu_share: share,
            ..calm()
        };
        assert_eq!(
            judge(&no_load(Ok(95.0)), &limits(), idle()).over,
            [Limit::Of(Measure::Cpu)]
        );
        let fine = judge(&no_load(Ok(50.0)), &limits(), idle());
        assert!(fine.over.is_empty() && fine.unknown.is_empty(), "{fine:?}");
        assert_eq!(
            judge(&no_load(Err(Unreadable::Failed)), &limits(), idle()).unknown,
            [Measure::Cpu]
        );
    }

    static SHARE_CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn share_clock() -> u64 {
        SHARE_CLOCK_MS.load(Ordering::SeqCst)
    }

    static NO_CPU_CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn no_cpu_clock() -> u64 {
        NO_CPU_CLOCK_MS.load(Ordering::SeqCst)
    }

    fn no_cpu_pause(ms: u64) {
        NO_CPU_CLOCK_MS.fetch_add(ms, Ordering::SeqCst);
    }

    /// #966 re-review: a read that asks for no CPU share (the disk floor's) takes no sample and
    /// no pause.
    #[test]
    fn a_read_asking_no_cpu_takes_no_pause() {
        let os = OsLoad::with_clock(no_cpu_clock, no_cpu_pause);
        let ask = ProcessAsk {
            top: 0,
            cpu_window_ms: NO_CPU,
        };
        for _ in 0..2 {
            let before = no_cpu_clock();
            let reading = os.read(&[], ask);
            assert_eq!(no_cpu_clock(), before, "it paused");
            assert_eq!(reading.cpu_share, Err(Unreadable::NotAsked));
        }
    }

    static SCAN_CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn scan_clock() -> u64 {
        SCAN_CLOCK_MS.load(Ordering::SeqCst)
    }

    fn scan_pause(ms: u64) {
        SCAN_CLOCK_MS.fetch_add(ms, Ordering::SeqCst);
    }

    /// #966 re-review: a process scan is timed when it runs, after any pause for the CPU
    /// sample, so its window is the time between two scans.
    #[test]
    fn a_process_scan_is_timed_after_the_cpu_samples_pause() {
        let os = OsLoad::with_clock(scan_clock, scan_pause);
        let ask = ProcessAsk {
            top: 3,
            cpu_window_ms: 1_000,
        };
        let shares = |os: &OsLoad| -> Vec<Option<f32>> {
            os.read(&[], ask)
                .busiest
                .unwrap()
                .iter()
                .map(|p| p.cpu_percent)
                .collect()
        };
        // The first read pauses for the CPU's second sample (1000 → 1200); its scan, timed after
        // the pause, starts the window at 1200.
        assert!(shares(&os).iter().all(Option::is_none));
        // 900 ms on, the CPU sample from 1200 is in the window, so this read does not pause. Its
        // scan is 900 ms after the last one (inside the window); timed before the pause, the
        // last one would be at 1000 and this one 1100 ms after it, past the window.
        SCAN_CLOCK_MS.fetch_add(900, Ordering::SeqCst);
        let before = scan_clock();
        let measured = shares(&os);
        assert_eq!(scan_clock(), before, "the second read paused");
        assert!(!measured.is_empty());
        assert!(measured.iter().all(Option::is_some), "{measured:?}");
    }

    /// #966 re-review: the CPU sample's pause is the shortest time `sysinfo` measures over.
    #[test]
    fn the_cpu_samples_pause_is_what_sysinfo_needs() {
        assert_eq!(
            u128::from(MIN_CPU_WINDOW_MS),
            sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.as_millis()
        );
    }

    fn share_pause(ms: u64) {
        SHARE_CLOCK_MS.fetch_add(ms, Ordering::SeqCst);
    }

    /// #966 review, item 9 and its nit: the OS gives how busy all CPUs were over a window of
    /// the flow's length at most. With no sample in that window (the first read, or one after
    /// an idle gap), it takes a second sample the shortest window later, never unknown at the
    /// start of a burst.
    #[test]
    fn the_os_gives_the_cpus_share_over_the_flows_window() {
        let os = OsLoad::with_clock(share_clock, share_pause);
        let ask = ProcessAsk {
            top: 0,
            cpu_window_ms: 1_000,
        };
        let share = |os: &OsLoad| os.read(&[], ask).cpu_share.unwrap();
        let took = |os: &OsLoad| {
            let before = share_clock();
            let s = share(os);
            assert!((0.0..=100.0).contains(&s), "{s}");
            share_clock() - before
        };
        assert_eq!(
            took(&os),
            MIN_CPU_WINDOW_MS,
            "no window yet: a second sample"
        );
        SHARE_CLOCK_MS.fetch_add(500, Ordering::SeqCst);
        assert_eq!(took(&os), 0, "within the window: no wait");
        SHARE_CLOCK_MS.fetch_add(3_600_000, Ordering::SeqCst);
        assert_eq!(
            took(&os),
            MIN_CPU_WINDOW_MS,
            "after an idle gap: a second sample"
        );
    }

    /// #966 review, item 9: the OS reads the volume holding the folder itself, links resolved
    /// first: a folder that is not there is unreadable, never the disk of a mount above it.
    #[test]
    fn the_os_reads_the_volume_holding_the_folder_itself() {
        let dir = tempfile::tempdir().unwrap();
        let os = OsLoad::default();
        let ask = ProcessAsk {
            top: 0,
            cpu_window_ms: 1_000,
        };
        let missing = os.read(&[(VolumeRole::Project, dir.path().join("not-there"))], ask);
        assert!(
            matches!(missing.volumes[0].1, Err(Unreadable::Failed)),
            "{:?}",
            missing.volumes
        );
        let here = os.read(&[(VolumeRole::Project, dir.path().to_path_buf())], ask);
        let here = here.volumes[0].1.unwrap();
        assert!(here.total_bytes > 0 && here.free_bytes <= here.total_bytes);
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path(), &link).unwrap();
            let through = os.read(&[(VolumeRole::Project, link)], ask).volumes[0].1;
            assert_eq!(through.unwrap().total_bytes, here.total_bytes);
        }
    }

    static HOUR_CLOCK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn hour_clock() -> u64 {
        HOUR_CLOCK_MS.load(Ordering::SeqCst)
    }

    /// #966 review, item 8: a CPU share measured since a scan longer ago than the flow's
    /// window is unknown, and the window starts again.
    #[test]
    fn a_cpu_share_over_a_window_older_than_the_flows_is_unknown() {
        let os = OsLoad::with_clock(hour_clock, |_| ());
        let ask = ProcessAsk {
            top: 3,
            cpu_window_ms: 1_000,
        };
        assert!(os
            .read(&[], ask)
            .busiest
            .unwrap()
            .iter()
            .all(|p| p.cpu_percent.is_none()));
        HOUR_CLOCK_MS.fetch_add(500, Ordering::SeqCst);
        assert!(os
            .read(&[], ask)
            .busiest
            .unwrap()
            .iter()
            .all(|p| p.cpu_percent.is_some()));
        HOUR_CLOCK_MS.fetch_add(3_600_000, Ordering::SeqCst);
        let stale = os.read(&[], ask).busiest.unwrap();
        assert!(!stale.is_empty());
        assert!(stale.iter().all(|p| p.cpu_percent.is_none()));
        HOUR_CLOCK_MS.fetch_add(1_000, Ordering::SeqCst);
        assert!(os
            .read(&[], ask)
            .busiest
            .unwrap()
            .iter()
            .all(|p| p.cpu_percent.is_some()));
    }

    #[test]
    fn the_os_gives_a_reading_and_a_cpu_share_only_over_a_long_enough_window() {
        let here = std::env::current_dir().unwrap();
        let os = OsLoad::with_clock(test_clock, |_| ());
        let first = os.read(&[(VolumeRole::Project, here.clone())], up_to(3));
        assert!(first.cpus >= 1);
        assert!(first.memory.is_ok());
        assert!(first.volumes[0].1.is_ok());
        let busy = first.busiest.unwrap();
        assert!(!busy.is_empty() && busy.len() <= 6);
        assert!(busy.iter().all(|p| p.cpu_percent.is_none()));
        // Too soon after the last scan: the share is unknown, and the window starts again.
        CLOCK_MS.fetch_add(MIN_CPU_WINDOW_MS - 1, Ordering::SeqCst);
        let soon = os.read(&[], up_to(3)).busiest.unwrap();
        assert!(!soon.is_empty());
        assert!(soon.iter().all(|p| p.cpu_percent.is_none()));
        CLOCK_MS.fetch_add(MIN_CPU_WINDOW_MS, Ordering::SeqCst);
        let second = os.read(&[], up_to(3)).busiest.unwrap();
        assert!(!second.is_empty());
        assert!(second.iter().all(|p| p.cpu_percent.is_some()));
        // No process scan when none is asked for.
        assert_eq!(os.read(&[], up_to(0)).busiest, Ok(Vec::new()));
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
