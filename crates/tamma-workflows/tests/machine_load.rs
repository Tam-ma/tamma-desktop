//! `machine.load.check` and the gate before heavy steps: busy processes are tied to what
//! started them (as the asking project may see it), an unreadable value is never taken as fine,
//! the flow's limits hold a heavy step in a first-in, first-out queue until they are met or the
//! flow's wait ends, and leftovers are stopped only on the triggers the flow lists.
//!
//! Every wait here is on an event or the harness clock: the gate reads the harness clock, so a
//! test moves the clock and wakes the gate instead of sleeping.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_core::long_lived::{recording, started, RecordSink, Spawned};
use tamma_workflows::machine::{
    BusyProcess, HeavyKind, LoadReading, LoadSource, Memory, Unreadable, VolumeFree, VolumeRole,
    CEILINGS, CHECKED_EVENT, CHECK_FLOW, HELD_EVENT,
};
use tamma_workflows::processes::{
    ProcessControl, ProcessKind, ProcessOwner, Seen, Signal, Target, ThreadStates, STOPPED_EVENT,
};
use tamma_workflows::shared_flows::{
    load, loaded, primitive, Loaded, DISABLED_EVENT, ENGINE_API_VERSION,
};
use tamma_workflows::Workflows;

const MB: u64 = 1024 * 1024;
/// Process ids no size or count in an output could spell.
const RECORDED: u32 = 4_191_917;
const AGENT: u32 = 4_191_919;
const STRANGER: u32 = 4_191_923;
const OTHERS: u32 = 4_191_929;
const OTHERS_AGENT: u32 = 4_191_931;

/// A scripted machine: what the next read says. A read can be made to hang until let go.
#[derive(Debug)]
struct Machine {
    now: Mutex<LoadReading>,
    /// Told on each read (the volumes it asked for).
    reads: Mutex<Option<Sender<Vec<VolumeRole>>>>,
    count: Mutex<u32>,
    /// While set, a read waits here until the sender is dropped.
    hang: Mutex<Option<Arc<Mutex<Receiver<()>>>>>,
    /// While set, a read panics.
    panics: std::sync::atomic::AtomicBool,
}

impl Machine {
    fn new(reading: LoadReading) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(reading),
            reads: Mutex::new(None),
            count: Mutex::new(0),
            hang: Mutex::new(None),
            panics: std::sync::atomic::AtomicBool::new(false),
        })
    }
    fn on_read(&self) -> Receiver<Vec<VolumeRole>> {
        let (tx, rx) = channel();
        *self.reads.lock().unwrap() = Some(tx);
        rx
    }
    fn set(&self, reading: LoadReading) {
        *self.now.lock().unwrap() = reading;
    }
    fn reads(&self) -> u32 {
        *self.count.lock().unwrap()
    }
    /// Reads hang until the returned sender is dropped.
    fn hang(&self) -> Sender<()> {
        let (tx, rx) = channel();
        *self.hang.lock().unwrap() = Some(Arc::new(Mutex::new(rx)));
        tx
    }
}

impl LoadSource for Machine {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], top: usize) -> LoadReading {
        *self.count.lock().unwrap() += 1;
        if self.panics.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("the machine could not be read");
        }
        let mut r = self.now.lock().unwrap().clone();
        if let Ok(b) = r.busiest.as_mut() {
            b.truncate(top);
        }
        r.volumes = volumes
            .iter()
            .map(|(role, _)| {
                let free = r
                    .volumes
                    .iter()
                    .find(|(rr, _)| rr == role)
                    .map_or(Ok(roomy()), |(_, v)| *v);
                (*role, free)
            })
            .collect();
        if let Some(tx) = self.reads.lock().unwrap().as_ref() {
            let _ = tx.send(volumes.iter().map(|(r, _)| *r).collect());
        }
        let hang = self.hang.lock().unwrap().clone();
        if let Some(rx) = hang {
            let _ = rx.lock().unwrap().recv();
        }
        r
    }
}

fn roomy() -> VolumeFree {
    VolumeFree {
        free_bytes: 100_000 * MB,
        total_bytes: 500_000 * MB,
    }
}

fn calm() -> LoadReading {
    LoadReading {
        cpus: 8,
        load_1m: Ok(1.0),
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: 8_192 * MB,
        }),
        volumes: Vec::new(),
        busiest: Ok(Vec::new()),
    }
}

fn low_memory() -> LoadReading {
    LoadReading {
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: 100 * MB,
        }),
        ..calm()
    }
}

fn full_disk() -> LoadReading {
    LoadReading {
        volumes: vec![(
            VolumeRole::TammaHome,
            Ok(VolumeFree {
                free_bytes: 10 * MB,
                total_bytes: 500_000 * MB,
            }),
        )],
        ..calm()
    }
}

#[derive(Debug, Default)]
struct Os {
    alive: Mutex<std::collections::HashMap<u32, u64>>,
}

impl Os {
    fn with(entries: &[(u32, u64)]) -> Arc<Self> {
        Arc::new(Self {
            alive: Mutex::new(entries.iter().copied().collect()),
        })
    }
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
    fn signal(&self, target: Target, start: u64, _signal: Signal) -> std::io::Result<()> {
        if self.seen(target.pid) != Seen::Alive(start) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.alive.lock().unwrap().remove(&target.pid);
        Ok(())
    }
    fn wait_gone(&self, pid: u32, start: u64, _within: Duration) -> bool {
        self.seen(pid).gone_for(start)
    }
    fn boot_id(&self) -> Option<String> {
        Some("boot-1".into())
    }
}

/// Installs `os` as the OS and as how agent registrations read start times.
fn use_os(wf: &Workflows, os: &Arc<Os>) {
    wf.set_process_control(os.clone());
    let probe = os.clone();
    wf.config()
        .ports
        .agent_pids
        .set_start_probe(move |pid| match probe.seen(pid) {
            Seen::Alive(start) => Some(start),
            _ => None,
        });
}

fn open(h: &Harness) -> Workflows {
    let wf = h.open();
    let root = h.base.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf
}

fn check_in(wf: &Workflows, flows: &Loaded, trigger: &str) -> Value {
    let out = wf
        .shared_flow_run_in(
            flows,
            json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": trigger, "wait": true}),
            "local:test",
        )
        .unwrap();
    common::status(wf, out["workflow_id"].as_str().unwrap())
}

fn check(wf: &Workflows, trigger: &str) -> Value {
    check_in(wf, loaded(), trigger)
}

struct ForRun {
    wf: Workflows,
    project: String,
    run: String,
    thread: Option<String>,
}

impl RecordSink for ForRun {
    fn record(&self, spawned: &Spawned) -> Option<Box<dyn std::any::Any + Send>> {
        self.wf
            .record_process(
                ProcessOwner {
                    project_id: &self.project,
                    workflow_id: &self.run,
                    thread_id: self.thread.as_deref(),
                },
                spawned,
            )
            .unwrap()
            .map(|held| Box::new(held) as Box<dyn std::any::Any + Send>)
    }
}

/// Records `pid` as a preview of `run` of `project`, left open (as a crash leaves it).
fn recorded(wf: &Workflows, project: &str, run: &str, pid: u32) {
    recorded_for(wf, project, run, None, pid);
}

/// As [`recorded`], also owned by `thread`.
fn recorded_for(wf: &Workflows, project: &str, run: &str, thread: Option<&str>, pid: u32) {
    let sink = Arc::new(ForRun {
        wf: wf.clone(),
        project: project.into(),
        run: run.into(),
        thread: thread.map(str::to_owned),
    });
    let held = recording(sink, || started(ProcessKind::Preview, pid, true));
    assert!(held.is_recorded());
    std::mem::forget(held);
}

/// A discovery run of `project` that waits on the person, so it is live.
fn live_run(wf: &Workflows, project: &str) -> String {
    wf.ask_person_for_tests("effect:project.repos.record");
    let out = wf
        .shared_flow_run(
            json!({"flow_id": "project.repos.discover", "project_id": project, "trigger": "person-request", "wait": true}),
            "local:test",
        )
        .unwrap();
    let status = out["status"].as_str().unwrap();
    assert!(status == "waiting" || status == "escalated", "{out}");
    out["workflow_id"].as_str().unwrap().to_owned()
}

fn busy(pid: u32) -> BusyProcess {
    BusyProcess {
        pid,
        memory_bytes: 512 * MB,
        cpu_percent: Some(12.5),
    }
}

#[test]
fn each_busy_process_is_tied_to_what_started_it_as_this_project_may_see_it() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[
        (RECORDED, 111),
        (AGENT, 222),
        (STRANGER, 333),
        (OTHERS, 444),
        (OTHERS_AGENT, 555),
    ]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    let theirs = live_run(&wf, "other");
    wf.set_load_gate(
        Machine::new(LoadReading {
            busiest: Ok(vec![
                busy(RECORDED),
                busy(AGENT),
                busy(std::process::id()),
                busy(STRANGER),
                busy(OTHERS),
                busy(OTHERS_AGENT),
            ]),
            ..calm()
        }),
        loaded().clone(),
    );
    recorded(&wf, "proj", &mine, RECORDED);
    recorded(&wf, "other", &theirs, OTHERS);
    let agents = &wf.config().ports.agent_pids;
    let _agent = {
        let _turn = tamma_core::agent_pids::enter_turn(&mine);
        agents.register(AGENT)
    };
    let _others_agent = {
        let _turn = tamma_core::agent_pids::enter_turn(&theirs);
        agents.register(OTHERS_AGENT)
    };

    let run = check(&wf, "person-request");
    let read = &run["outputs"]["read"];
    assert_eq!(
        read["owners"],
        json!({"recorded": 1, "agent_turn": 1, "tamma": 1, "not_tammas": 1, "other_project": 2}),
        "{read}"
    );
    let owners: Vec<&Value> = read["busiest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| &b["owner"])
        .collect();
    assert!(owners.contains(&&json!({
        "by": "recorded", "kind": "preview", "project_id": "proj", "workflow_id": mine,
        "thread_id": "thread-1",
    })));
    assert!(owners.contains(&&json!({"by": "agent_turn", "workflow_id": mine})));
    // Both runs are live: nothing is left over, nothing stopped.
    assert_eq!(read["leftovers"], 0);
    assert_eq!(run["outputs"]["judge"]["outcome"], "ok");
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "none");
    // No process id, and nothing of the other project, leaves the step or its event.
    let checked = h.events_of(CHECKED_EVENT);
    for text in [run["outputs"].to_string(), checked[0].to_string()] {
        for pid in [RECORDED, AGENT, STRANGER, OTHERS, OTHERS_AGENT] {
            assert!(!text.contains(&pid.to_string()), "{text}");
        }
        assert!(!text.contains(&theirs), "{text}");
        assert!(!text.contains("\"other\""), "{text}");
    }
}

#[test]
fn a_reused_id_is_tied_to_neither_the_run_nor_the_turn_that_had_it() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111), (AGENT, 222)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    wf.set_load_gate(
        Machine::new(LoadReading {
            busiest: Ok(vec![busy(RECORDED), busy(AGENT)]),
            ..calm()
        }),
        loaded().clone(),
    );
    recorded(&wf, "proj", &mine, RECORDED);
    let _agent = {
        let _turn = tamma_core::agent_pids::enter_turn(&mine);
        wf.config().ports.agent_pids.register(AGENT)
    };
    // Other processes have both ids now.
    os.alive.lock().unwrap().insert(RECORDED, 999);
    os.alive.lock().unwrap().insert(AGENT, 998);
    let run = check(&wf, "person-request");
    assert_eq!(
        run["outputs"]["read"]["owners"],
        json!({"not_tammas": 2}),
        "{}",
        run["outputs"]["read"]
    );
}

#[test]
fn a_person_request_stops_leftovers() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    wf.set_load_gate(Machine::new(calm()), loaded().clone());
    recorded(&wf, "proj", "run-gone", RECORDED);

    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["read"]["leftovers"], 1);
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "stop_started");
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["trigger"], "load-leftovers");
    assert_eq!(stopped[0]["outcome"], "stopped");
    assert!(os.alive.lock().unwrap().is_empty());
    let checked = &h.events_of(CHECKED_EVENT)[0];
    assert_eq!(checked["stop"], "stop_started");
    assert_eq!(checked["flowId"], CHECK_FLOW);
    assert_eq!(checked["flowVersion"], "1.0.0");
    assert_eq!(checked["trigger"], "person-request");
}

#[test]
fn a_status_or_chat_request_only_reports_leftovers() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    wf.set_load_gate(Machine::new(calm()), loaded().clone());
    recorded(&wf, "proj", "run-gone", RECORDED);

    for trigger in ["status-request", "chat-request"] {
        let run = check(&wf, trigger);
        assert_eq!(run["outputs"]["read"]["leftovers"], 1);
        assert_eq!(
            run["outputs"]["leftovers"]["outcome"], "reported",
            "{trigger}"
        );
    }
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));
    let checked = h.events_of(CHECKED_EVENT);
    assert!(!checked.is_empty());
    assert!(checked.iter().all(|e| e["stop"] == "reported"));
}

/// Threads by id: open, closed, or (absent) none. One id's lookup can fail.
#[derive(Debug, Default)]
struct Threads {
    open: Mutex<std::collections::HashMap<String, bool>>,
    failing: Mutex<Option<String>>,
}

impl ThreadStates for Threads {
    fn is_open(&self, thread_id: &str) -> Result<Option<bool>, String> {
        if self.failing.lock().unwrap().as_deref() == Some(thread_id) {
            return Err("the thread store is busy".into());
        }
        Ok(self.open.lock().unwrap().get(thread_id).copied())
    }
}

/// A preview whose run ended belongs to its thread while the thread goes on: no trigger stops
/// it, it is no leftover. Once the thread is closed it is a leftover like any other. A thread
/// that cannot be looked up keeps its preview: nothing is stopped on a guess.
#[test]
fn a_threads_preview_is_a_leftover_only_once_its_thread_is_closed() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111), (AGENT, 222)]);
    use_os(&wf, &os);
    let threads = Arc::new(Threads::default());
    threads.open.lock().unwrap().insert("thread-1".into(), true);
    threads
        .open
        .lock()
        .unwrap()
        .insert("thread-2".into(), false);
    *threads.failing.lock().unwrap() = Some("thread-2".into());
    wf.set_thread_states(threads.clone());
    wf.set_load_gate(Machine::new(calm()), loaded().clone());
    recorded_for(&wf, "proj", "run-gone", Some("thread-1"), RECORDED);
    recorded_for(&wf, "proj", "run-gone", Some("thread-2"), AGENT);

    let run = check(&wf, "status-request");
    assert_eq!(run["outputs"]["read"]["leftovers"], 0);
    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["read"]["leftovers"], 0);
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));

    threads
        .open
        .lock()
        .unwrap()
        .insert("thread-1".into(), false);
    let run = check(&wf, "status-request");
    assert_eq!(run["outputs"]["read"]["leftovers"], 1);
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "reported");
    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "stop_started");
    assert_eq!(os.seen(RECORDED), Seen::Gone);
    // The thread whose state could not be read still has its preview.
    assert_eq!(os.seen(AGENT), Seen::Alive(222));

    // A thread that is gone owns nothing.
    *threads.failing.lock().unwrap() = None;
    threads.open.lock().unwrap().remove("thread-2");
    let run = check(&wf, "status-request");
    assert_eq!(run["outputs"]["read"]["leftovers"], 1);
}

/// The shipped check with the `read` and `judge` parameters changed.
fn flows_with(edit: impl FnOnce(&mut Value)) -> Loaded {
    let mut def: Value =
        serde_json::from_str(include_str!("../flows/machine.load.check/1.0.0.json")).unwrap();
    edit(&mut def["stages"]);
    let text = def.to_string();
    let flows = load(&[(CHECK_FLOW, text.as_str())]);
    assert!(flows.broken.is_empty(), "{:?}", flows.broken);
    flows
}

fn judge_with(edit: impl FnOnce(&mut Value)) -> Loaded {
    flows_with(|stages| edit(&mut stages[1]["params"]))
}

#[test]
fn a_flow_that_lists_no_stop_trigger_never_stops() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    wf.set_load_gate(Machine::new(calm()), loaded().clone());
    recorded(&wf, "proj", "run-gone", RECORDED);
    let flows = flows_with(|s| s[2]["params"]["stop_on"] = json!([]));
    let run = check_in(&wf, &flows, "person-request");
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "reported");
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));
}

/// Waits for the harness to record `ty` with `outcome` (event-based: the sink notifies).
fn wait_for(h: &Harness, outcome: &str) -> Value {
    wait_for_nth(h, outcome, 1)
}

fn wait_for_nth(h: &Harness, outcome: &str, n: usize) -> Value {
    h.wait_for_events(|events| {
        events
            .iter()
            .filter(|e| e.event_type == HELD_EVENT && e.payload["outcome"] == outcome)
            .nth(n - 1)
            .map(|e| e.payload.clone())
    })
}

/// Moves the harness clock and has the gate look again.
fn later(h: &Harness, wf: &Workflows, ms: i64) {
    h.clock.advance(ms);
    wf.wake_load_gate();
}

/// Runs a heavy step of `kind` on its own thread, held inside until `go` is dropped or sent.
fn hold_a_place(
    wf: &Workflows,
    run: Option<String>,
    kind: HeavyKind,
) -> (Receiver<()>, Sender<()>, std::thread::JoinHandle<()>) {
    let (inside, is_inside) = channel();
    let (go, may_end) = channel::<()>();
    let wf = wf.clone();
    let t = std::thread::spawn(move || {
        wf.heavy_step(run.as_deref(), kind, || {
            inside.send(()).unwrap();
            let _ = may_end.recv();
        })
        .unwrap();
    });
    (is_inside, go, t)
}

#[test]
fn steps_take_places_first_in_first_out_up_to_the_flows_count() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(calm()),
        judge_with(|p| p["max_heavy_steps"] = json!(1)),
    );
    let order = Arc::new(Mutex::new(Vec::<&str>::new()));
    let (first_inside, first_go, first) = hold_a_place(&wf, None, HeavyKind::TestRun);
    first_inside.recv().unwrap();
    let spawn = |name: &'static str, kind| {
        let (wf, order) = (wf.clone(), order.clone());
        std::thread::spawn(move || {
            wf.heavy_step(None, kind, || order.lock().unwrap().push(name))
                .unwrap();
        })
    };
    let second = spawn("second", HeavyKind::Build);
    let held = wait_for(&h, "held");
    assert_eq!(held["over"], json!(["heavy_steps"]));
    let third = spawn("third", HeavyKind::Browser);
    wait_for(&h, "queued");
    drop(first_go);
    first.join().unwrap();
    second.join().unwrap();
    third.join().unwrap();
    assert_eq!(*order.lock().unwrap(), ["second", "third"]);
    assert_eq!(wait_for(&h, "released")["step"], "build");
}

#[test]
fn each_kind_has_its_own_count() {
    for kind in HeavyKind::ALL {
        let h = Harness::new();
        let wf = open(&h);
        let name = serde_json::to_value(kind).unwrap();
        let name = name.as_str().unwrap().to_owned();
        wf.set_load_gate(
            Machine::new(calm()),
            judge_with(|p| {
                p["max_heavy_steps"] = json!(16);
                p["heavy"][&name]["max"] = json!(1);
            }),
        );
        let (inside, go, first) = hold_a_place(&wf, None, kind);
        inside.recv().unwrap();
        let second = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(None, kind, || 2).unwrap())
        };
        let held = wait_for(&h, "held");
        assert_eq!(held["over"], json!([format!("heavy_steps.{name}")]));
        assert_eq!(held["step"], name.as_str());
        drop(go);
        first.join().unwrap();
        assert_eq!(second.join().unwrap(), 2);
    }
}

#[test]
fn a_step_inside_a_heavy_step_of_the_same_run_uses_its_place() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(calm()),
        judge_with(|p| p["max_heavy_steps"] = json!(1)),
    );
    let inner = wf
        .heavy_step(None, HeavyKind::Browser, || {
            wf.heavy_step(None, HeavyKind::TestRun, || 5).unwrap()
        })
        .unwrap();
    assert_eq!(inner, 5);
    assert!(h.events_of(HELD_EVENT).is_empty());
}

#[test]
fn a_held_step_goes_on_once_the_machine_meets_the_flows_limits() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(low_memory());
    wf.set_load_gate(machine.clone(), loaded().clone());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    let held = wait_for(&h, "held");
    assert_eq!(held["over"], json!(["memory"]));
    assert_eq!(held["flowId"], CHECK_FLOW);
    assert_eq!(held["flowVersion"], "1.0.0");
    // Memory frees up; the next look (the flow's recheck_ms) lets it in.
    machine.set(calm());
    later(&h, &wf, 5_000);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    let released = wait_for(&h, "released");
    assert_eq!(released["waitedMs"], 5_000);
    assert_eq!(released["over"], json!(["memory"]));
}

#[test]
fn a_held_step_waits_out_the_flows_wait_and_names_every_crossed_limit() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(low_memory()),
        judge_with(|p| {
            p["max_heavy_steps"] = json!(1);
            p["queue_wait_ms"] = json!(60_000);
            p["recheck_ms"] = json!(60_000);
        }),
    );
    // A heavy step holds the one place while memory is low.
    let (inside, go, first) = {
        let wf2 = wf.clone();
        let (inside, is_inside) = channel();
        let (go, may_end) = channel::<()>();
        let t = std::thread::spawn(move || {
            // Let in once memory is no limit: this one queues first.
            wf2.heavy_step(None, HeavyKind::TestRun, || {
                inside.send(()).unwrap();
                let _ = may_end.recv();
            })
        });
        (is_inside, go, t)
    };
    wait_for(&h, "held");
    later(&h, &wf, 60_000);
    inside.recv().unwrap();
    let out = wait_for(&h, "waited_out");
    assert_eq!(out["over"], json!(["memory"]));
    assert_eq!(out["waitedMs"], 60_000);
    // The second is over both the count and memory: it names both when it waits out.
    let second = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 2))
    };
    let held = wait_for_nth(&h, "held", 2);
    assert_eq!(held["over"], json!(["heavy_steps", "memory"]));
    later(&h, &wf, 60_000);
    assert_eq!(second.join().unwrap().unwrap(), 2);
    let out = wait_for_nth(&h, "waited_out", 2);
    assert_eq!(out["over"], json!(["heavy_steps", "memory"]));
    assert!(out["waitedMs"].as_i64().unwrap() > 0);
    drop(go);
    first.join().unwrap().unwrap();
}

#[test]
fn after_one_step_waited_a_limit_out_the_next_waits_one_look() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(low_memory()),
        judge_with(|p| {
            p["queue_wait_ms"] = json!(120_000);
            p["recheck_ms"] = json!(1_000);
        }),
    );
    let first = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, 120_000);
    first.join().unwrap().unwrap();
    assert_eq!(wait_for(&h, "waited_out")["waitedMs"], 120_000);
    let second = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
    };
    wait_for_nth(&h, "held", 2);
    later(&h, &wf, 1_000);
    assert_eq!(second.join().unwrap().unwrap(), 2);
    assert_eq!(wait_for_nth(&h, "waited_out", 2)["waitedMs"], 1_000);
}

#[test]
fn a_full_disk_the_flow_waited_out_fails_the_step() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(Machine::new(full_disk()), loaded().clone());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, 600_000);
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
    assert_eq!(wait_for(&h, "failed")["over"], json!(["disk"]));
}

#[test]
fn an_unreadable_value_goes_on_with_an_event_or_holds_as_the_flow_says() {
    let h = Harness::new();
    let wf = open(&h);
    let no_load = LoadReading {
        load_1m: Err(Unreadable::NotOnThisOs),
        ..calm()
    };
    let machine = Machine::new(no_load);
    wf.set_load_gate(machine.clone(), loaded().clone());
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu"]));
    assert_eq!(went["unreadable"], json!(["load"]));

    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        machine,
        judge_with(|p| p["on_unknown"]["cpu"] = json!("hold")),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 3))
    };
    assert_eq!(wait_for(&h, "held")["over"], json!(["cpu"]));
    later(&h, &wf, 600_000);
    assert_eq!(step.join().unwrap().unwrap(), 3);
    assert_eq!(wait_for(&h, "waited_out")["over"], json!(["cpu"]));
}

#[test]
fn a_read_that_hangs_times_out_unreadable_off_the_gates_lock_on_one_thread() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let started = machine.on_read();
    let hold = machine.hang();
    wf.set_load_gate(machine.clone(), loaded().clone());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    started.recv().unwrap();
    // The flow's read_timeout_ms passes with the read still hanging.
    later(&h, &wf, 2_000);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu", "memory", "disk"]));
    assert_eq!(went["waitedMs"], 2_000);
    // The next look (past the flow's recheck_ms) joins the read still in flight instead of
    // starting a second one; it times out on its own deadline.
    h.clock.advance(5_000);
    let (done, through) = channel();
    let again = {
        let wf = wf.clone();
        std::thread::spawn(move || {
            let out = wf.heavy_step(None, HeavyKind::TestRun, || 2);
            done.send(()).unwrap();
            out
        })
    };
    // The step takes its deadline when it reads, which this thread cannot see: move the clock
    // past it until the step says it is through (each move wakes the gate).
    loop {
        later(&h, &wf, 2_000);
        if through.recv_timeout(Duration::from_millis(20)).is_ok() {
            break;
        }
    }
    assert_eq!(again.join().unwrap().unwrap(), 2);
    assert_eq!(machine.reads(), 1);
    drop(hold);
}

#[test]
fn the_queues_wait_holds_while_a_read_hangs() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let started = machine.on_read();
    let hold = machine.hang();
    wf.set_load_gate(machine, judge_with(|p| p["queue_wait_ms"] = json!(500)));
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    started.recv().unwrap();
    // Not the read's 2 s: the step decides when the queue's 500 ms are up.
    later(&h, &wf, 500);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    assert_eq!(wait_for(&h, "proceeded_unknown")["waitedMs"], 500);
    drop(hold);
}

#[test]
fn the_gate_reads_the_volumes_the_flow_names() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let reads = machine.on_read();
    wf.set_load_gate(
        machine,
        flows_with(|s| s[0]["params"]["volumes"] = json!(["tamma_home"])),
    );
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    assert_eq!(reads.recv().unwrap(), [VolumeRole::TammaHome]);
}

#[test]
fn a_cancelled_run_and_a_shutdown_leave_the_queue_at_once() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let run = live_run(&wf, "proj");
    wf.set_load_gate(Machine::new(low_memory()), loaded().clone());
    let step = {
        let (wf, run) = (wf.clone(), run.clone());
        std::thread::spawn(move || wf.heavy_step(Some(&run), HeavyKind::Browser, || 1))
    };
    let held = wait_for(&h, "held");
    assert_eq!(held["workflowId"], run.as_str());
    assert_eq!(held["projectId"], "proj");
    wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
        .unwrap();
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.CANCELLED"));
    wait_for(&h, "cancelled");

    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    wait_for_nth(&h, "held", 2);
    wf.close_load_gate();
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.CLOSED"));
    wait_for(&h, "closed");
    // Nothing more is let in.
    let err = wf.heavy_step(None, HeavyKind::TestRun, || 1).unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.CLOSED"));
}

#[test]
fn a_flow_asking_past_the_ceilings_gets_them_at_the_gate() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let flows = judge_with(|p| {
        p["max_heavy_steps"] = json!(0);
        p["recheck_ms"] = json!(1);
    });
    wf.set_load_gate(machine.clone(), flows.clone());
    // Zero places would hold every step forever: the floor is one.
    let (inside, go, first) = hold_a_place(&wf, None, HeavyKind::TestRun);
    inside.recv().unwrap();
    let second = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
    };
    assert_eq!(wait_for(&h, "held")["over"], json!(["heavy_steps"]));
    // A look every 1 ms would spin: the reading is reused for the floor's 250 ms.
    let reads = machine.reads();
    later(&h, &wf, 1);
    later(&h, &wf, 248);
    drop(go);
    first.join().unwrap();
    assert_eq!(second.join().unwrap().unwrap(), 2);
    assert_eq!(machine.reads(), reads, "no new read inside 250 ms");
    let run = check_in(&wf, &flows, "person-request");
    let applied = &run["outputs"]["judge"]["applied"];
    assert_eq!(applied["max_heavy_steps"], 1);
    assert_eq!(applied["recheck_ms"], CEILINGS.min_recheck_ms);
}

#[test]
fn a_broken_or_missing_flow_gates_with_the_codes_ceilings_and_says_so() {
    let h = Harness::new();
    let wf = open(&h);
    // Off the host's choice: no gate, nothing held.
    assert_eq!(wf.heavy_step(None, HeavyKind::TestRun, || 1).unwrap(), 1);
    let below_floor = Machine::new(low_memory());
    wf.set_load_gate(below_floor.clone(), load(&[(CHECK_FLOW, "{\"id\": ")]));
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
    };
    // 100 MB free is under the code's own floor: held even with the flow off.
    let held = wait_for(&h, "held");
    assert_eq!(held["over"], json!(["memory"]));
    assert_eq!(held["flowVersion"], Value::Null);
    let disabled = h.events_of(DISABLED_EVENT);
    assert_eq!(disabled.len(), 1);
    assert_eq!(disabled[0]["flowId"], CHECK_FLOW);
    assert_eq!(disabled[0]["gate"], "ceilings");
    later(&h, &wf, i64::try_from(CEILINGS.queue_wait_ms).unwrap());
    assert_eq!(step.join().unwrap().unwrap(), 2);
    // Said once per gate.
    below_floor.set(calm());
    h.clock.advance(i64::try_from(CEILINGS.recheck_ms).unwrap());
    wf.heavy_step(None, HeavyKind::Build, || ()).unwrap();
    assert_eq!(h.events_of(DISABLED_EVENT).len(), 1);
}

/// A step held while its project has leftovers starts `project.processes.stop` for them, once
/// per hold, and says so; the step goes on waiting for the machine.
#[test]
fn a_held_step_whose_project_has_leftovers_starts_their_stop_once() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    recorded(&wf, "proj", "run-gone", RECORDED);
    let machine = Machine::new(low_memory());
    wf.set_load_gate(machine.clone(), loaded().clone());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || 1))
    };
    let started = wait_for(&h, "leftovers_stop_started");
    assert_eq!(started["projectId"], "proj");
    let stopped = h.wait_for_events(|events| {
        events
            .iter()
            .find(|e| e.event_type == STOPPED_EVENT)
            .map(|e| e.payload.clone())
    });
    assert_eq!(stopped["trigger"], "load-leftovers");
    assert_eq!(stopped["outcome"], "stopped");
    assert_eq!(os.seen(RECORDED), Seen::Gone);
    // Further looks of the same hold start nothing more.
    later(&h, &wf, 5_000);
    later(&h, &wf, 5_000);
    machine.set(calm());
    later(&h, &wf, 5_000);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    wait_for(&h, "released");
    let starts = h
        .events_of(HELD_EVENT)
        .into_iter()
        .filter(|e| e["outcome"] == "leftovers_stop_started")
        .count();
    assert_eq!(starts, 1);
}

/// Without `heavy-hold` in the flow's `stop_on`, a hold starts no stop.
#[test]
fn a_hold_starts_no_stop_unless_the_flow_lists_it() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    recorded(&wf, "proj", "run-gone", RECORDED);
    let machine = Machine::new(low_memory());
    wf.set_load_gate(
        machine.clone(),
        flows_with(|s| s[2]["params"]["stop_on"] = json!(["person-request"])),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    machine.set(calm());
    later(&h, &wf, 5_000);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    assert!(h
        .events_of(HELD_EVENT)
        .iter()
        .all(|e| e["outcome"] != "leftovers_stop_started"));
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));
}

/// A flow naming no volume still has Tamma's own folder read: the disk floor stays on.
#[test]
fn a_flow_naming_no_volume_still_reads_tammas_own() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let reads = machine.on_read();
    wf.set_load_gate(
        machine,
        flows_with(|s| s[0]["params"]["volumes"] = json!([])),
    );
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    assert_eq!(reads.recv().unwrap(), [VolumeRole::TammaHome]);
}

/// The project's folder cannot be looked up: its disk is unknown, said, and judged by the
/// flow's `on_unknown.disk`. The lookup never fails the step itself.
#[test]
fn a_failed_lookup_leaves_the_value_unknown_and_never_fails_the_step() {
    for (flows, held) in [
        (loaded().clone(), false),
        (
            judge_with(|p| p["on_unknown"]["disk"] = json!("hold")),
            true,
        ),
    ] {
        let (h, _repo) = Harness::new().with_git();
        let wf = open(&h);
        let mine = live_run(&wf, "proj");
        wf.set_registered_project_folder(Arc::new(|_| {
            Err(tamma_workflows::WorkflowError::new(
                tamma_core::ErrorCode::Internal,
                "the project store is busy",
            ))
        }));
        wf.set_load_gate(Machine::new(calm()), flows);
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::Build, || 7))
        };
        let failed = wait_for(&h, "lookup_failed");
        assert_eq!(failed["projectId"], "proj");
        if held {
            assert_eq!(wait_for(&h, "held")["over"], json!(["disk"]));
            // The shipped check fails a step whose disk it waited out.
            later(&h, &wf, 600_000);
            let err = step.join().unwrap().unwrap_err();
            assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
        } else {
            assert_eq!(step.join().unwrap().unwrap(), 7);
            assert_eq!(
                wait_for(&h, "proceeded_unknown")["unknown"],
                json!(["disk"])
            );
        }
    }
}

/// A read that panics is an unreadable reading, never a stuck or failed gate.
#[test]
fn a_read_that_panics_is_unreadable() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    machine
        .panics
        .store(true, std::sync::atomic::Ordering::SeqCst);
    wf.set_load_gate(machine.clone(), loaded().clone());
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu", "memory", "disk"]));
    // The gate reads again on the next look.
    machine
        .panics
        .store(false, std::sync::atomic::Ordering::SeqCst);
    h.clock.advance(5_000);
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    assert_eq!(machine.reads(), 2);
}

/// Each limit's `on_timeout` and `on_unknown` is the flow's: memory waited out can fail the
/// step, and unknown memory or disk can hold it.
#[test]
fn memory_and_disk_follow_the_flows_timeout_and_unknown_rules() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_load_gate(
        Machine::new(low_memory()),
        judge_with(|p| p["on_timeout"]["memory"] = json!("fail")),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, 600_000);
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
    assert_eq!(wait_for(&h, "failed")["over"], json!(["memory"]));

    for (limit, reading) in [
        (
            "memory",
            LoadReading {
                memory: Err(Unreadable::Failed),
                ..calm()
            },
        ),
        (
            "disk",
            LoadReading {
                volumes: vec![(VolumeRole::TammaHome, Err(Unreadable::Failed))],
                ..calm()
            },
        ),
    ] {
        let h = Harness::new();
        let wf = open(&h);
        wf.set_load_gate(
            Machine::new(reading),
            judge_with(|p| p["on_unknown"][limit] = json!("hold")),
        );
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
        };
        assert_eq!(wait_for(&h, "held")["over"], json!([limit]), "{limit}");
        later(&h, &wf, 600_000);
        // Waited out, as the shipped check says: memory goes on, disk fails.
        let out = step.join().unwrap();
        match limit {
            "memory" => assert_eq!(out.unwrap(), 2),
            _ => assert_eq!(out.unwrap_err().stable_code(), Some("MACHINE.LOAD.BUSY")),
        }
    }
}

/// The check is written for this engine: a definition needing a newer one is refused at
/// load, and one needing an older one would not use what this engine gives it.
#[test]
fn the_check_requires_this_engine() {
    let def: Value =
        serde_json::from_str(include_str!("../flows/machine.load.check/1.0.0.json")).unwrap();
    assert_eq!(def["requires"]["engine"], format!(">={ENGINE_API_VERSION}"));
}

/// Each step's `outcome` is one its primitive declares, and the report gives each of its own:
/// within limits, over one, unknown, and `failed` for a flow with no judging step.
#[test]
fn every_step_gives_an_outcome_its_primitive_declares() {
    let no_load = LoadReading {
        load_1m: Err(Unreadable::NotOnThisOs),
        ..calm()
    };
    let no_judge = {
        let mut def: Value =
            serde_json::from_str(include_str!("../flows/machine.load.check/1.0.0.json")).unwrap();
        def["stages"].as_array_mut().unwrap().remove(1);
        let text = def.to_string();
        let flows = load(&[(CHECK_FLOW, text.as_str())]);
        assert!(flows.broken.is_empty(), "{:?}", flows.broken);
        flows
    };
    let mut seen = std::collections::BTreeSet::new();
    for (reading, flows) in [
        (calm(), loaded().clone()),
        (low_memory(), loaded().clone()),
        (no_load, loaded().clone()),
        (calm(), no_judge),
    ] {
        let h = Harness::new();
        let wf = open(&h);
        wf.set_load_gate(Machine::new(reading), loaded().clone());
        let stages = serde_json::to_value(&flows.flow(CHECK_FLOW).unwrap().stages).unwrap();
        let run = check_in(&wf, &flows, "status-request");
        for stage in stages.as_array().unwrap() {
            let (id, action) = (
                stage["stage_id"].as_str().unwrap(),
                stage["action"].as_str().unwrap(),
            );
            let outcome = run["outputs"][id]["outcome"].as_str().unwrap().to_owned();
            assert!(
                primitive(action)
                    .unwrap()
                    .outcomes
                    .contains(&outcome.as_str()),
                "{action}: {outcome}"
            );
            if action == "load.report" {
                seen.insert(outcome);
            }
        }
    }
    let declared: std::collections::BTreeSet<String> = primitive("load.report")
        .unwrap()
        .outcomes
        .iter()
        .map(|o| (*o).to_owned())
        .collect();
    assert_eq!(seen, declared);
}
