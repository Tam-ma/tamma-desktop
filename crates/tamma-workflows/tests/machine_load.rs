//! `machine.load.check` and the gate before heavy steps: busy processes are tied to what
//! started them, the flow's limits hold a heavy step until they are met (or the flow's wait
//! ends), and leftovers start `project.processes.stop`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_providers::run_ports::{ProcStartTime, ProcessAnchor};
use tamma_workflows::machine::{
    BusyProcess, LoadReading, LoadSource, VolumeRole, CHECKED_EVENT, CHECK_FLOW, HELD_EVENT,
};
use tamma_workflows::processes::{
    ProcessControl, ProcessKind, ProcessOwner, Seen, Signal, Target, STOPPED_EVENT,
};
use tamma_workflows::shared_flows::{load, loaded};
use tamma_workflows::Workflows;

const MB: u64 = 1024 * 1024;
/// Process ids no size or count in an output could spell.
const RECORDED: u32 = 4_191_917;
const AGENT: u32 = 4_191_919;
const STRANGER: u32 = 4_191_923;

/// A scripted machine: what the next read says, and a note on each read.
#[derive(Debug)]
struct Machine {
    now: Mutex<LoadReading>,
    reads: Mutex<Option<Sender<()>>>,
}

impl Machine {
    fn new(reading: LoadReading) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(reading),
            reads: Mutex::new(None),
        })
    }
    fn on_read(&self) -> Receiver<()> {
        let (tx, rx) = channel();
        *self.reads.lock().unwrap() = Some(tx);
        rx
    }
    fn set(&self, reading: LoadReading) {
        *self.now.lock().unwrap() = reading;
    }
}

impl LoadSource for Machine {
    fn read(&self, _volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading {
        let mut r = self.now.lock().unwrap().clone();
        r.busiest.truncate(top);
        if let Some(tx) = self.reads.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
        r
    }
}

fn calm() -> LoadReading {
    LoadReading {
        cpus: 8,
        load_1m: Some(1.0),
        memory_total_bytes: Some(16_384 * MB),
        memory_available_bytes: Some(8_192 * MB),
        volumes: Vec::new(),
        busiest: Vec::new(),
    }
}

fn low_memory() -> LoadReading {
    LoadReading {
        memory_available_bytes: Some(100 * MB),
        ..calm()
    }
}

#[derive(Debug, Default)]
struct Os {
    alive: Mutex<std::collections::HashMap<u32, u64>>,
}

impl ProcessControl for Os {
    fn seen(&self, pid: u32) -> Seen {
        self.alive
            .lock()
            .unwrap()
            .get(&pid)
            .map_or(Seen::Gone, |s| Seen::Alive(*s))
    }
    fn group_of(&self, pid: u32) -> Option<u32> {
        Some(pid)
    }
    fn signal(&self, target: Target, _signal: Signal) -> std::io::Result<()> {
        self.alive.lock().unwrap().remove(&target.pid);
        Ok(())
    }
    fn wait_gone(&self, pid: u32, start: u64, _within: Duration) -> bool {
        self.seen(pid) != Seen::Alive(start)
    }
}

fn open(h: &Harness) -> Workflows {
    let wf = h.open();
    let root = h.base.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf
}

fn check(wf: &Workflows) -> Value {
    let out = wf
        .shared_flow_run(
            json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": "person-request", "wait": true}),
            "local:test",
        )
        .unwrap();
    common::status(wf, out["workflow_id"].as_str().unwrap())
}

fn left_behind(wf: &Workflows, pid: u32, start: u64) {
    let owner = ProcessOwner {
        project_id: "proj",
        workflow_id: Some("run-gone"),
        thread_id: Some("thread-1"),
    };
    let anchor = ProcessAnchor::new(pid, Some(ProcStartTime(start)));
    let recorded = wf
        .record_process(owner, ProcessKind::DevServer, anchor, true)
        .unwrap()
        .unwrap();
    std::mem::forget(recorded);
}

fn busy(pid: u32) -> BusyProcess {
    BusyProcess {
        pid,
        memory_bytes: 512 * MB,
        cpu_percent: 12.5,
    }
}

#[test]
fn each_busy_process_is_tied_to_what_started_it_or_marked_not_tammas() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Arc::new(Os::default());
    os.alive.lock().unwrap().insert(RECORDED, 111);
    wf.set_process_control(os);
    // The machine's busiest: a process a run recorded, an agent's, the daemon, a stranger.
    let machine = Machine::new(LoadReading {
        busiest: vec![
            busy(RECORDED),
            busy(AGENT),
            busy(std::process::id()),
            busy(STRANGER),
        ],
        ..calm()
    });
    wf.set_load_gate(machine, loaded().clone());
    // Recorded with no run: the check reads it first, then its leftovers step stops it.
    let owner = ProcessOwner {
        project_id: "proj",
        workflow_id: None,
        thread_id: Some("thread-1"),
    };
    let anchor = ProcessAnchor::new(RECORDED, Some(ProcStartTime(111)));
    let row = wf
        .record_process(owner, ProcessKind::Preview, anchor, true)
        .unwrap()
        .unwrap();
    let _agent = wf.config().ports.agent_pids.register(AGENT);

    let run = check(&wf);
    let read = &run["outputs"]["read"];
    assert_eq!(read["owners"]["recorded"], 1, "{read}");
    assert_eq!(read["owners"]["agent_turn"], 1);
    assert_eq!(read["owners"]["tamma"], 1);
    assert_eq!(read["owners"]["not_tammas"], 1);
    let first = &read["busiest"][0]["owner"];
    assert_eq!(first["kind"], "preview");
    assert_eq!(first["project_id"], "proj");
    assert_eq!(first["thread_id"], "thread-1");
    assert_eq!(run["outputs"]["judge"]["outcome"], "ok");
    // No process id leaves the step or its event.
    let checked = h.events_of(CHECKED_EVENT);
    for text in [run["outputs"].to_string(), checked[0].to_string()] {
        for pid in [RECORDED, AGENT, STRANGER] {
            assert!(!text.contains(&pid.to_string()), "{text}");
        }
    }
    drop(row);
}

#[test]
fn a_reused_id_is_not_tied_to_the_run_that_recorded_it() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Arc::new(Os::default());
    // Another process has the recorded id now.
    os.alive.lock().unwrap().insert(RECORDED, 999);
    wf.set_process_control(os);
    wf.set_load_gate(
        Machine::new(LoadReading {
            busiest: vec![busy(RECORDED)],
            ..calm()
        }),
        loaded().clone(),
    );
    left_behind(&wf, RECORDED, 111);
    let run = check(&wf);
    assert_eq!(run["outputs"]["read"]["owners"]["not_tammas"], 1);
}

#[test]
fn leftovers_start_the_stop_flow() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Arc::new(Os::default());
    os.alive.lock().unwrap().insert(RECORDED, 111);
    wf.set_process_control(os.clone());
    wf.set_load_gate(Machine::new(calm()), loaded().clone());
    left_behind(&wf, RECORDED, 111);

    let run = check(&wf);
    assert_eq!(run["outputs"]["read"]["leftovers"], 1);
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "stop_started");
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["trigger"], "load-leftovers");
    assert_eq!(stopped[0]["outcome"], "stopped");
    assert!(os.alive.lock().unwrap().is_empty());
    assert_eq!(h.events_of(CHECKED_EVENT)[0]["stop"], "stop_started");
}

/// The shipped check with `judge` parameters changed.
fn flows_with(edit: impl FnOnce(&mut Value)) -> tamma_workflows::shared_flows::Loaded {
    let mut def: Value =
        serde_json::from_str(include_str!("../flows/machine.load.check.json")).unwrap();
    edit(&mut def["stages"][1]["params"]);
    let text = def.to_string();
    let flows = load(&[(CHECK_FLOW, text.as_str())]);
    assert!(flows.broken.is_empty(), "{:?}", flows.broken);
    flows
}

#[test]
fn a_heavy_step_waits_for_a_place_when_the_flow_allows_one_at_a_time() {
    let h = Harness::new();
    let wf = open(&h);
    let flows = flows_with(|p| p["max_heavy_steps"] = json!(1));
    wf.set_load_gate(Machine::new(calm()), flows);
    let order = Arc::new(Mutex::new(Vec::<&str>::new()));

    let (in_first, first_inside) = channel();
    let (let_first_go, first_may_end) = channel::<()>();
    let first = {
        let (wf, order) = (wf.clone(), order.clone());
        std::thread::spawn(move || {
            wf.heavy_step_for_tests(None, || {
                order.lock().unwrap().push("first in");
                in_first.send(()).unwrap();
                first_may_end.recv().unwrap();
                order.lock().unwrap().push("first out");
            });
        })
    };
    first_inside.recv().unwrap();
    let (in_second, second_inside) = channel();
    let second = {
        let (wf, order) = (wf.clone(), order.clone());
        std::thread::spawn(move || {
            wf.heavy_step_for_tests(None, || {
                order.lock().unwrap().push("second in");
                in_second.send(()).unwrap();
            });
        })
    };
    // The second is held: its hold is recorded before the first ends.
    let held = wait_for_event(&h, HELD_EVENT, "held");
    assert_eq!(held["over"], json!(["heavy_steps"]));
    assert!(second_inside.try_recv().is_err());
    let_first_go.send(()).unwrap();
    second_inside.recv().unwrap();
    first.join().unwrap();
    second.join().unwrap();
    assert_eq!(
        *order.lock().unwrap(),
        ["first in", "first out", "second in"]
    );
    assert_eq!(
        h.events_of(HELD_EVENT).last().unwrap()["outcome"],
        "released"
    );
}

#[test]
fn a_heavy_step_waits_until_the_machine_meets_the_flows_limits() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(low_memory());
    let reads = machine.on_read();
    wf.set_load_gate(
        machine.clone(),
        flows_with(|p| p["recheck_ms"] = json!(250)),
    );
    let (in_step, step_inside) = channel();
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step_for_tests(None, || in_step.send(()).unwrap()))
    };
    // The first look finds too little memory: held.
    reads.recv().unwrap();
    let held = wait_for_event(&h, HELD_EVENT, "held");
    assert_eq!(held["over"], json!(["memory"]));
    assert!(step_inside.try_recv().is_err());
    // Memory frees up; the next look lets it in.
    machine.set(calm());
    step_inside.recv().unwrap();
    step.join().unwrap();
}

#[test]
fn with_no_wait_allowed_a_step_goes_on_and_says_so() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(low_memory()),
        flows_with(|p| p["queue_wait_ms"] = json!(0)),
    );
    assert_eq!(wf.heavy_step_for_tests(None, || 7), 7);
    let said = h.events_of(HELD_EVENT);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0]["outcome"], "waited_out");
    assert_eq!(said[0]["over"], json!(["memory"]));
}

#[test]
fn with_the_gate_off_or_the_flow_off_nothing_is_held() {
    let h = Harness::new();
    let wf = open(&h);
    assert_eq!(wf.heavy_step_for_tests(None, || 1), 1);
    // A broken check turns the gate's limits off with it.
    let broken = load(&[(CHECK_FLOW, "{\"id\": ")]);
    wf.set_load_gate(Machine::new(low_memory()), broken);
    assert_eq!(wf.heavy_step_for_tests(None, || 2), 2);
    assert!(h.events_of(HELD_EVENT).is_empty());
}

/// Waits for the harness to record `ty` with `outcome` (event-based: the sink notifies).
fn wait_for_event(h: &Harness, ty: &str, outcome: &str) -> Value {
    h.wait_for_events(|events| {
        events
            .iter()
            .find(|e| e.event_type == ty && e.payload["outcome"] == outcome)
            .map(|e| e.payload.clone())
    })
}
