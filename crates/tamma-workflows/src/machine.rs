//! The machine's load and the shared flow `machine.load.check`
//! (`load.read` → `load.judge` → `load.leftovers` → `load.report`), and the gate the engine
//! asks before a heavy step (a test run, a mutation run, a browser check).
//!
//! `load.read` (matrix `machine.load.read`, level 0, read-only) reads CPU load, memory, free
//! disk on Tamma's own volume and the project's, and the busiest processes. Each busy process
//! is tied to what started it: a process Tamma recorded for a run (its id and start time match
//! the record), an agent process of a turn, the daemon itself, or "not Tamma's".
//!
//! The limits (load per CPU, free memory, free disk, heavy steps at once, how long a step
//! queues, how often it looks again) are the flow's `judge` parameters. The code holds only
//! the ceilings ([`CEILINGS`]). The gate is off until the host turns it on
//! ([`Workflows::set_load_gate`]); with it on, a heavy step whose limits are crossed waits
//! for a heavy step to end or for the next look, and goes on after the flow's longest wait.
//! A reading the OS cannot give (load on Windows) never holds a step.
//!
//! Privacy: outputs and events carry counts, sizes, kinds and run ids; never a process id, a
//! process name or a path.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::processes::Seen;
use crate::shared_flows::Loaded;
use crate::Workflows;

pub const CHECK_FLOW: &str = "machine.load.check";
/// Recorded by `load.report`.
pub const CHECKED_EVENT: &str = "MACHINE.LOAD.CHECKED";
/// Recorded when the gate holds a heavy step, and again when it lets it go.
pub const HELD_EVENT: &str = "MACHINE.LOAD.HELD";
/// The trigger `load.leftovers` starts `project.processes.stop` with.
pub const LEFTOVERS: &str = "load-leftovers";

const MB: u64 = 1024 * 1024;

/// The code's caps. A flow may ask for less, never more.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ceilings {
    pub top_processes: usize,
    pub max_heavy_steps: u32,
    pub queue_wait_ms: u64,
    pub recheck_ms: u64,
    /// The shortest look-again interval (a floor, so a flow cannot make the gate spin).
    pub min_recheck_ms: u64,
}

pub const CEILINGS: Ceilings = Ceilings {
    top_processes: 50,
    max_heavy_steps: 16,
    queue_wait_ms: 3_600_000,
    recheck_ms: 60_000,
    min_recheck_ms: 250,
};

/// Which volume a free-space reading is for (never its path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeRole {
    /// The volume holding Tamma's own data.
    TammaHome,
    /// The volume holding the run's project.
    Project,
}

/// `load.read`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    pub top_processes: usize,
    pub volumes: Vec<VolumeRole>,
}

/// `load.judge`'s parameters: the flow's limits, and how the gate queues.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeParams {
    pub max_load_per_cpu: f64,
    pub min_free_memory_mb: u64,
    pub min_free_disk_mb: u64,
    pub max_heavy_steps: u32,
    pub queue_wait_ms: u64,
    pub recheck_ms: u64,
}

impl JudgeParams {
    pub fn clamped(&self) -> Self {
        Self {
            max_heavy_steps: self.max_heavy_steps.clamp(1, CEILINGS.max_heavy_steps),
            queue_wait_ms: self.queue_wait_ms.min(CEILINGS.queue_wait_ms),
            recheck_ms: self
                .recheck_ms
                .clamp(CEILINGS.min_recheck_ms, CEILINGS.recheck_ms),
            ..*self
        }
    }
}

/// `load.leftovers`'s parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftoverParams {
    /// Start `project.processes.stop` when the project has leftovers.
    pub stop: bool,
}

/// `load.report` takes no parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportParams {}

/// One busy process, as the OS gave it. Local only.
#[derive(Debug, Clone, PartialEq)]
pub struct BusyProcess {
    pub pid: u32,
    pub memory_bytes: u64,
    pub cpu_percent: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VolumeFree {
    pub role: VolumeRole,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// What the OS says now. A value it cannot give is `None` and never holds a step.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LoadReading {
    pub cpus: u32,
    pub load_1m: Option<f64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub volumes: Vec<VolumeFree>,
    /// Busiest first (memory, then CPU).
    pub busiest: Vec<BusyProcess>,
}

/// Where readings come from (the OS, or a test's script).
pub trait LoadSource: Send + Sync + std::fmt::Debug {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading;
}

/// The OS, through `sysinfo`. Keeps one `System` so a process's CPU share is measured
/// between two reads.
#[derive(Debug)]
pub struct OsLoad {
    sys: Mutex<sysinfo::System>,
}

impl Default for OsLoad {
    fn default() -> Self {
        Self {
            sys: Mutex::new(sysinfo::System::new()),
        }
    }
}

impl LoadSource for OsLoad {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading {
        use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate};
        let mut sys = crate::service::lock(&self.sys);
        sys.refresh_memory();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory().with_cpu(),
        );
        let mut busiest: Vec<BusyProcess> = sys
            .processes()
            .iter()
            .map(|(pid, p)| BusyProcess {
                pid: pid.as_u32(),
                memory_bytes: p.memory(),
                cpu_percent: p.cpu_usage(),
            })
            .collect();
        busiest.sort_by(|a, b| {
            b.memory_bytes
                .cmp(&a.memory_bytes)
                .then(b.cpu_percent.total_cmp(&a.cpu_percent))
        });
        busiest.truncate(top);
        let disks = Disks::new_with_refreshed_list();
        let volumes = volumes
            .iter()
            .filter_map(|(role, path)| {
                // The disk whose mount point holds the path most closely.
                disks
                    .list()
                    .iter()
                    .filter(|d| path.starts_with(d.mount_point()))
                    .max_by_key(|d| d.mount_point().as_os_str().len())
                    .map(|d| VolumeFree {
                        role: *role,
                        free_bytes: d.available_space(),
                        total_bytes: d.total_space(),
                    })
            })
            .collect();
        let total = sys.total_memory();
        LoadReading {
            cpus: std::thread::available_parallelism()
                .map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX)),
            // Windows has no load average (sysinfo gives zeros there).
            load_1m: (!cfg!(windows)).then(|| sysinfo::System::load_average().one),
            memory_total_bytes: (total > 0).then_some(total),
            memory_available_bytes: (total > 0).then(|| sys.available_memory()),
            volumes,
            busiest,
        }
    }
}

/// Why a reading crosses the flow's limits.
pub fn over_limits(
    reading: &LoadReading,
    limits: &JudgeParams,
    heavy_running: u32,
) -> Vec<&'static str> {
    let limits = limits.clamped();
    let mut over = Vec::new();
    if heavy_running >= limits.max_heavy_steps {
        over.push("heavy_steps");
    }
    if let Some(load) = reading.load_1m {
        if load > limits.max_load_per_cpu * f64::from(reading.cpus.max(1)) {
            over.push("cpu");
        }
    }
    if reading
        .memory_available_bytes
        .is_some_and(|free| free < limits.min_free_memory_mb * MB)
    {
        over.push("memory");
    }
    if reading
        .volumes
        .iter()
        .any(|v| v.free_bytes < limits.min_free_disk_mb * MB)
    {
        over.push("disk");
    }
    over
}

/// What started a busy process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Owner {
    /// A process Tamma recorded for a run: its id and start time match the record.
    Recorded {
        kind: crate::processes::ProcessKind,
        project_id: String,
        workflow_id: Option<String>,
        thread_id: Option<String>,
    },
    /// An agent process of a provider turn (the run, when the turn is one).
    AgentTurn {
        workflow_id: Option<String>,
    },
    /// The daemon itself.
    Tamma,
    NotTammas,
}

/// The heavy steps the engine asks the gate about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HeavyKind {
    TestRun,
    MutationRun,
    Browser,
}

/// The engine's gate before heavy steps (on once the host installs a source).
pub struct LoadGate {
    source: Arc<dyn LoadSource>,
    flows: Loaded,
    state: Mutex<GateState>,
    changed: Condvar,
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
    /// The last reading and when it was taken: reused until the flow's next look.
    last: Option<(Instant, LoadReading)>,
}

impl LoadGate {
    pub fn new(source: Arc<dyn LoadSource>, flows: Loaded) -> Self {
        Self {
            source,
            flows,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    /// The flow's limits, or `None` when the flow is off (then nothing is held).
    fn limits(&self) -> Option<JudgeParams> {
        let flow = self.flows.flow(CHECK_FLOW)?;
        stage_params(&flow.stages, "load.judge")
    }
}

/// A heavy step's place: dropping it lets the next one in.
struct Permit<'a> {
    gate: &'a LoadGate,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = crate::service::lock(&self.gate.state);
        state.running = state.running.saturating_sub(1);
        drop(state);
        self.gate.changed.notify_all();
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

impl Workflows {
    /// Turns the load gate on with `source` and the flows' limits (the shipped ones in the
    /// daemon). `load.read` reads from the same source.
    pub fn set_load_gate(&self, source: Arc<dyn LoadSource>, flows: Loaded) {
        *crate::service::lock(&self.load_gate) = Some(Arc::new(LoadGate::new(source, flows)));
    }

    fn load_source(&self) -> Arc<dyn LoadSource> {
        crate::service::lock(&self.load_gate).as_ref().map_or_else(
            || Arc::new(OsLoad::default()) as Arc<dyn LoadSource>,
            |g| g.source.clone(),
        )
    }

    fn volumes(
        &self,
        project_id: &str,
        roles: &[VolumeRole],
    ) -> Result<Vec<(VolumeRole, PathBuf)>> {
        let mut out = Vec::new();
        for role in roles {
            let path = match role {
                VolumeRole::TammaHome => Some(self.cfg.dir.clone()),
                VolumeRole::Project => self.hygiene_folder(project_id)?,
            };
            if let Some(path) = path {
                out.push((*role, path));
            }
        }
        Ok(out)
    }

    /// Runs `step` as a heavy step: with the gate on, it waits while the flow's limits are
    /// crossed, up to the flow's longest wait, then goes on. Each hold is an event.
    pub(crate) fn heavy_step<T>(
        &self,
        wf: Option<&WorkflowRow>,
        kind: HeavyKind,
        step: impl FnOnce() -> T,
    ) -> T {
        let gate = crate::service::lock(&self.load_gate).clone();
        let Some(gate) = gate else {
            return step();
        };
        let Some(limits) = gate.limits().map(|l| l.clamped()) else {
            return step();
        };
        let project = wf.map(|w| w.project_id.as_str()).unwrap_or_default();
        let volumes = self
            .volumes(project, &[VolumeRole::TammaHome, VolumeRole::Project])
            .unwrap_or_default();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(limits.queue_wait_ms);
        let recheck = Duration::from_millis(limits.recheck_ms);
        let mut held: Option<Vec<&'static str>> = None;
        let mut state = crate::service::lock(&gate.state);
        let waited_out = loop {
            let fresh = state
                .last
                .as_ref()
                .is_some_and(|(at, _)| at.elapsed() < recheck);
            if !fresh {
                state.last = Some((Instant::now(), gate.source.read(&volumes, 0)));
            }
            let reading = state
                .last
                .as_ref()
                .map(|(_, r)| r.clone())
                .unwrap_or_default();
            let over = over_limits(&reading, &limits, state.running);
            if over.is_empty() {
                break false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break true;
            }
            if held.is_none() {
                drop(state);
                self.load_event(wf, kind, "held", &over, 0);
                held = Some(over);
                state = crate::service::lock(&gate.state);
                continue;
            }
            // A heavy step ending wakes this at once; a load change is seen at the next look.
            state = match gate.changed.wait_timeout(state, left.min(recheck)) {
                Ok((s, _)) => s,
                Err(poisoned) => poisoned.into_inner().0,
            };
        };
        state.running += 1;
        drop(state);
        let permit = Permit { gate: &gate };
        if let Some(over) = &held {
            let waited = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let outcome = if waited_out { "waited_out" } else { "released" };
            self.load_event(wf, kind, outcome, over, waited);
        } else if waited_out {
            // The flow allows no wait at all: it goes on, and says so.
            let reading = crate::service::lock(&gate.state)
                .last
                .as_ref()
                .map(|(_, r)| r.clone())
                .unwrap_or_default();
            let over = over_limits(&reading, &limits, 0);
            self.load_event(wf, kind, "waited_out", &over, 0);
        }
        let out = step();
        drop(permit);
        out
    }

    /// Test harnesses only: runs `step` as a heavy step of `wf` (see [`Self::heavy_step`]).
    #[cfg(feature = "test-fixtures")]
    pub fn heavy_step_for_tests<T>(&self, wf: Option<&WorkflowRow>, step: impl FnOnce() -> T) -> T {
        self.heavy_step(wf, HeavyKind::TestRun, step)
    }

    fn load_event(
        &self,
        wf: Option<&WorkflowRow>,
        kind: HeavyKind,
        outcome: &str,
        over: &[&'static str],
        waited_ms: u64,
    ) {
        let project = wf.map(|w| w.project_id.clone()).unwrap_or_default();
        let run = wf.map(|w| w.workflow_id.clone()).unwrap_or_default();
        let sent = self.tx(|tx| {
            ev(
                HELD_EVENT,
                json!({
                    "flow": CHECK_FLOW,
                    "projectId": project,
                    "workflowId": run,
                    "step": kind,
                    "outcome": outcome,
                    "over": over,
                    "waitedMs": waited_ms,
                }),
            )
            .tag("projectId", &project)
            .tag("workflowId", &run)
            .emit(tx)
        });
        if let Err(e) = sent {
            tracing::warn!(
                code = e.stable_code().unwrap_or("internal"),
                "load hold not recorded"
            );
        }
    }

    /// What started `pid`: a recorded process (id and start time match), an agent turn, the
    /// daemon, or not Tamma.
    fn owner_of(&self, pid: u32, recorded: &[crate::processes::RecordedRow]) -> Result<Owner> {
        if pid == std::process::id() {
            return Ok(Owner::Tamma);
        }
        let control = self.process_control();
        for row in recorded.iter().filter(|r| r.pid == pid) {
            if control.seen(pid) == Seen::Alive(row.start_time) {
                return Ok(Owner::Recorded {
                    kind: row.kind,
                    project_id: row.project_id.clone(),
                    workflow_id: row.workflow_id.clone(),
                    thread_id: row.thread_id.clone(),
                });
            }
        }
        if self.cfg.ports.agent_pids.contains(pid) {
            let turn = self.cfg.ports.agent_pids.turn_of(pid);
            let workflow_id = match turn {
                Some(turn) => self.read(|c| {
                    Ok(c.query_row(
                        "SELECT workflow_id FROM workflows WHERE workflow_id = ?1",
                        [&turn],
                        |r| r.get::<_, String>(0),
                    )
                    .ok())
                })?,
                None => None,
            };
            return Ok(Owner::AgentTurn { workflow_id });
        }
        Ok(Owner::NotTammas)
    }

    /// `load.read`: the machine now, each busy process tied to what started it. A read.
    pub(crate) fn load_read(&self, wf: &WorkflowRow, ask: &ReadParams) -> Result<Step> {
        let top = ask.top_processes.min(CEILINGS.top_processes);
        let volumes = self.volumes(&wf.project_id, &ask.volumes)?;
        let reading = self.load_source().read(&volumes, top);
        let recorded = self.recorded_open()?;
        let mut busiest = Vec::new();
        let mut owners = serde_json::Map::new();
        for p in &reading.busiest {
            let owner = self.owner_of(p.pid, &recorded)?;
            let by = serde_json::to_value(&owner)?["by"].clone();
            let key = by.as_str().unwrap_or_default().to_owned();
            let n = owners.entry(key).or_insert(json!(0));
            *n = json!(n.as_u64().unwrap_or(0) + 1);
            busiest.push(json!({
                "memory_mb": p.memory_bytes / MB,
                "cpu_percent": (f64::from(p.cpu_percent) * 10.0).round() / 10.0,
                "owner": owner,
            }));
        }
        let leftovers = self.leftovers_of(&wf.project_id)?;
        Ok(done(json!({
            "outcome": "read",
            "cpus": reading.cpus,
            "load_1m": reading.load_1m,
            "memory_total_mb": reading.memory_total_bytes.map(|b| b / MB),
            "memory_available_mb": reading.memory_available_bytes.map(|b| b / MB),
            "volumes": reading.volumes.iter().map(|v| json!({
                "role": v.role, "free_mb": v.free_bytes / MB, "total_mb": v.total_bytes / MB,
            })).collect::<Vec<_>>(),
            "busiest": busiest,
            "owners": owners,
            "leftovers": leftovers,
            "applied": {"top_processes": top},
        })))
    }

    /// `load.judge`: whether the reading crosses the flow's limits now.
    pub(crate) fn load_judge(&self, wf: &WorkflowRow, ask: &JudgeParams) -> Result<Step> {
        let read = crate::shared_flows::output_of(wf, "load.read");
        let limits = ask.clamped();
        let mb = |v: &Value| v.as_u64().map(|m| m * MB);
        let reading = LoadReading {
            cpus: read["cpus"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(1),
            load_1m: read["load_1m"].as_f64(),
            memory_total_bytes: mb(&read["memory_total_mb"]),
            memory_available_bytes: mb(&read["memory_available_mb"]),
            volumes: read["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| {
                    Some(VolumeFree {
                        role: serde_json::from_value(v["role"].clone()).ok()?,
                        free_bytes: mb(&v["free_mb"])?,
                        total_bytes: mb(&v["total_mb"])?,
                    })
                })
                .collect(),
            busiest: Vec::new(),
        };
        let running = crate::service::lock(&self.load_gate)
            .as_ref()
            .map_or(0, |g| crate::service::lock(&g.state).running);
        let over = over_limits(&reading, &limits, running);
        Ok(done(json!({
            "outcome": if over.is_empty() { "ok" } else { "busy" },
            "over": over,
            "heavy_running": running,
            "applied": {
                "max_load_per_cpu": limits.max_load_per_cpu,
                "min_free_memory_mb": limits.min_free_memory_mb,
                "min_free_disk_mb": limits.min_free_disk_mb,
                "max_heavy_steps": limits.max_heavy_steps,
                "queue_wait_ms": limits.queue_wait_ms,
                "recheck_ms": limits.recheck_ms,
            },
        })))
    }

    /// `load.leftovers`: when the project has recorded processes whose run ended, starts
    /// `project.processes.stop` (`load-leftovers`) and says what it did.
    pub(crate) fn load_leftovers(&self, wf: &WorkflowRow, ask: &LeftoverParams) -> Result<Step> {
        let read = crate::shared_flows::output_of(wf, "load.read");
        let leftovers = read["leftovers"].as_u64().unwrap_or(0);
        if leftovers == 0 || !ask.stop {
            return Ok(done(json!({"outcome": "none", "leftovers": leftovers})));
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
    pub(crate) fn load_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let read = crate::shared_flows::output_of(wf, "load.read");
        let judged = crate::shared_flows::output_of(wf, "load.judge");
        let leftovers = crate::shared_flows::output_of(wf, "load.leftovers");
        let outcome = judged["outcome"].as_str().unwrap_or("failed").to_owned();
        let stamp = crate::shared_flows::stamp(wf);
        self.tx(|tx| {
            ev(
                CHECKED_EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "stepId": stage_id,
                    "flow": stamp.flow,
                    "flowVersion": stamp.flow_version,
                    "trigger": stamp.trigger,
                    "outcome": outcome,
                    "over": judged["over"],
                    "owners": read["owners"],
                    "leftovers": read["leftovers"],
                    "stop": leftovers["outcome"],
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })?;
        Ok(done(json!({"outcome": outcome, "over": judged["over"]})))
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
            queue_wait_ms: 600_000,
            recheck_ms: 5_000,
        }
    }

    fn calm() -> LoadReading {
        LoadReading {
            cpus: 8,
            load_1m: Some(2.0),
            memory_total_bytes: Some(16_384 * MB),
            memory_available_bytes: Some(8_192 * MB),
            volumes: vec![VolumeFree {
                role: VolumeRole::Project,
                free_bytes: 100_000 * MB,
                total_bytes: 500_000 * MB,
            }],
            busiest: Vec::new(),
        }
    }

    #[test]
    fn each_limit_the_flow_sets_holds_on_its_own() {
        assert!(over_limits(&calm(), &limits(), 0).is_empty());
        assert_eq!(over_limits(&calm(), &limits(), 2), ["heavy_steps"]);
        let busy_cpu = LoadReading {
            load_1m: Some(12.1),
            ..calm()
        };
        assert_eq!(over_limits(&busy_cpu, &limits(), 0), ["cpu"]);
        let low_memory = LoadReading {
            memory_available_bytes: Some(512 * MB),
            ..calm()
        };
        assert_eq!(over_limits(&low_memory, &limits(), 0), ["memory"]);
        let full_disk = LoadReading {
            volumes: vec![VolumeFree {
                role: VolumeRole::TammaHome,
                free_bytes: 10 * MB,
                total_bytes: 500_000 * MB,
            }],
            ..calm()
        };
        assert_eq!(over_limits(&full_disk, &limits(), 0), ["disk"]);
    }

    #[test]
    fn a_reading_the_os_cannot_give_never_holds_a_step() {
        let unknown = LoadReading {
            cpus: 1,
            ..LoadReading::default()
        };
        assert!(over_limits(&unknown, &limits(), 0).is_empty());
    }

    #[test]
    fn a_flow_asking_for_more_than_the_ceilings_gets_the_ceilings() {
        let ask = JudgeParams {
            max_heavy_steps: 1_000,
            queue_wait_ms: u64::MAX,
            recheck_ms: 1,
            ..limits()
        }
        .clamped();
        assert_eq!(ask.max_heavy_steps, CEILINGS.max_heavy_steps);
        assert_eq!(ask.queue_wait_ms, CEILINGS.queue_wait_ms);
        // Never a look more often than the floor, nor never at all.
        assert_eq!(ask.recheck_ms, CEILINGS.min_recheck_ms);
        let none = JudgeParams {
            max_heavy_steps: 0,
            ..limits()
        }
        .clamped();
        assert_eq!(
            none.max_heavy_steps, 1,
            "zero would hold every heavy step forever"
        );
        assert_eq!(limits().clamped(), limits());
    }

    #[test]
    fn the_os_gives_a_reading() {
        let here = std::env::current_dir().unwrap();
        let reading = OsLoad::default().read(&[(VolumeRole::Project, here)], 3);
        assert!(reading.cpus >= 1);
        assert!(reading.busiest.len() <= 3);
        assert!(reading.memory_total_bytes.is_some());
        assert_eq!(reading.volumes.len(), 1);
    }
}
