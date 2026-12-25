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
    BusyProcess, HeavyKind, HeavyStep, LoadReading, LoadSource, Memory, ProcessAsk, TurnOwner,
    Unreadable, VolumeFree, VolumeRole, CEILINGS, CHECKED_EVENT, CHECK_FLOW, DISK_UNKNOWN_EVENT,
    HELD_EVENT,
};
use tamma_workflows::processes::{
    ProcessControl, ProcessKind, ProcessOwner, Seen, Signal, Target, ThreadStates, STOPPED_EVENT,
    STOP_FLOW,
};
use tamma_workflows::shared_flows::{
    load, load_for_engine, primitive, Loaded, DISABLED_EVENT, UNAVAILABLE_EVENT,
};
use tamma_workflows::Workflows;

const MB: u64 = 1024 * 1024;
/// The session every fake process is in.
const SESSION: u32 = 1;
/// Process ids no size or count in an output could spell.
const RECORDED: u32 = 4_191_917;
const AGENT: u32 = 4_191_919;
const STRANGER: u32 = 4_191_923;
const OTHERS: u32 = 4_191_929;
const OTHERS_AGENT: u32 = 4_191_931;
/// The sample check's longest wait, its look-again time and its read timeout.
const WAIT: i64 = 90_000;
const LOOK: i64 = 3_000;
const READ_TIMEOUT: i64 = 1_500;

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
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], processes: ProcessAsk) -> LoadReading {
        *self.count.lock().unwrap() += 1;
        if self.panics.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("the machine could not be read");
        }
        let mut r = self.now.lock().unwrap().clone();
        if let Ok(b) = r.busiest.as_mut() {
            b.truncate(processes.top);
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
        cpu_share: Ok(10.0),
        load_1m: Ok(1.0),
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: 8_192 * MB,
        }),
        volumes: Vec::new(),
        busiest: Ok(Vec::new()),
    }
}

/// Less free memory than the sample flow asks for, more than the code's floor.
fn low_memory() -> LoadReading {
    LoadReading {
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: 500 * MB,
        }),
        ..calm()
    }
}

/// Less free memory than the code's floor.
fn memory_under_the_floor() -> LoadReading {
    LoadReading {
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: (CEILINGS.min_free_memory_mb - 1) * MB,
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
    /// Ids the OS can say nothing about.
    unknown: Mutex<std::collections::HashSet<u32>>,
    /// Whether this is a later boot.
    rebooted: Mutex<bool>,
}

impl Os {
    fn with(entries: &[(u32, u64)]) -> Arc<Self> {
        Arc::new(Self {
            alive: Mutex::new(entries.iter().copied().collect()),
            ..Self::default()
        })
    }
}

impl ProcessControl for Os {
    fn seen(&self, pid: u32) -> Seen {
        if self.unknown.lock().unwrap().contains(&pid) {
            return Seen::Unknown;
        }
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
        let boot = if *self.rebooted.lock().unwrap() {
            "boot-2"
        } else {
            "boot-1"
        };
        Some(boot.into())
    }
    /// Every scripted process leads a group of its own, with no other member.
    fn group_alive(&self, group: u32) -> Option<bool> {
        Some(matches!(self.seen(group), Seen::Alive(_)))
    }
    fn signal_group(&self, group: u32, _signal: Signal) -> std::io::Result<()> {
        match self.alive.lock().unwrap().remove(&group) {
            Some(_) => Ok(()),
            None => Err(std::io::ErrorKind::NotFound.into()),
        }
    }
    fn wait_group_gone(&self, group: u32, _within: Duration) -> bool {
        self.group_alive(group) == Some(false)
    }
    fn group_started_since(&self, _group: u32, _start: u64) -> Option<bool> {
        Some(true)
    }
    fn session_of(&self, _pid: u32) -> Option<u32> {
        Some(SESSION)
    }
    fn group_in_session(&self, _group: u32, session: u32) -> Option<bool> {
        Some(session == SESSION)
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
    wf.set_shared_flows(flows());
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf
}

/// The made-up check and stop flow, as the host provides them.
fn flows() -> Loaded {
    flows_of(&common::sample_check(), &common::sample_stop())
}

fn flows_of(check: &Value, stop: &Value) -> Loaded {
    common::sample_flows(&[(CHECK_FLOW, check), (STOP_FLOW, stop)])
}

/// Turns the gate on over `source`, with `flows` provided.
fn gate(wf: &Workflows, source: Arc<Machine>, flows: Loaded) {
    wf.set_shared_flows(flows);
    wf.set_load_gate(source);
}

fn check(wf: &Workflows, trigger: &str) -> Value {
    let out = wf
        .shared_flow_run(
            json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": trigger, "wait": true}),
            "local:test",
        )
        .unwrap();
    common::status(wf, out["workflow_id"].as_str().unwrap())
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
            json!({"flow_id": common::SAMPLE_SCAN, "project_id": project, "trigger": "person-request", "wait": true}),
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
    gate(
        &wf,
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
        flows(),
    );
    recorded_for(&wf, "proj", &mine, Some("thread-1"), RECORDED);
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
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 0);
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

/// #966 review, nit: an agent turn is tied to the project the turn registry says it is for.
/// Another project's chat, dev-run or requirements turn is `other_project`, nothing of it
/// shown; the asker's own dev-run turn is its own.
#[test]
fn each_agent_turn_is_tied_to_the_project_its_turn_is_for() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[
        (AGENT, 222),
        (OTHERS_AGENT, 333),
        (STRANGER, 444),
        (OTHERS, 555),
    ]);
    use_os(&wf, &os);
    gate(
        &wf,
        Machine::new(LoadReading {
            busiest: Ok(vec![
                busy(AGENT),
                busy(OTHERS_AGENT),
                busy(STRANGER),
                busy(OTHERS),
            ]),
            ..calm()
        }),
        flows(),
    );
    wf.set_turn_owners(Arc::new(|turn: &str| match turn {
        "turn-mine" => Some(TurnOwner {
            workflow_id: "devrun-mine".into(),
            project_id: Some("proj".into()),
        }),
        "turn-theirs" => Some(TurnOwner {
            workflow_id: "thread-theirs".into(),
            project_id: Some("other".into()),
        }),
        _ => None,
    }));
    let agents = &wf.config().ports.agent_pids;
    let _mine = {
        let _turn = tamma_core::agent_pids::enter_turn("turn-mine");
        agents.register(AGENT)
    };
    let _theirs = {
        let _turn = tamma_core::agent_pids::enter_turn("turn-theirs");
        agents.register(OTHERS_AGENT)
    };
    // An agent started outside any turn, and one whose turn neither the registry nor a run
    // knows: agent turns of no known run.
    let _no_turn = agents.register(STRANGER);
    let _gone = {
        let _turn = tamma_core::agent_pids::enter_turn("turn-gone");
        agents.register(OTHERS)
    };
    let run = check(&wf, "person-request");
    let read = &run["outputs"]["read"];
    assert_eq!(
        read["owners"],
        json!({"agent_turn": 3, "other_project": 1}),
        "{read}"
    );
    assert!(read["busiest"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["owner"] == json!({"by": "agent_turn", "workflow_id": "devrun-mine"})));
    let checked = h.events_of(CHECKED_EVENT);
    for text in [run["outputs"].to_string(), checked[0].to_string()] {
        for theirs in ["thread-theirs", "turn-theirs", "\"other\""] {
            assert!(!text.contains(theirs), "{text}");
        }
    }
}

/// A source that leaves out every volume it was asked for.
#[derive(Debug)]
struct NoVolumes;

impl LoadSource for NoVolumes {
    fn read(&self, _volumes: &[(VolumeRole, PathBuf)], _processes: ProcessAsk) -> LoadReading {
        calm()
    }
}

/// #966 review, nit: a volume the source's reading leaves out is unreadable, never fine.
#[test]
fn a_volume_the_reading_leaves_out_is_unreadable() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(flows());
    wf.set_load_gate(Arc::new(NoVolumes));
    let run = check(&wf, "person-request");
    let read = &run["outputs"]["read"];
    assert!(
        read["volumes"]
            .as_array()
            .unwrap()
            .contains(&json!({"role": "tamma_home", "unreadable": "failed"})),
        "{read}"
    );
    assert_eq!(run["outputs"]["judge"]["unknown"], json!(["disk"]), "{run}");
}

#[test]
fn a_reused_id_is_tied_to_neither_the_run_nor_the_turn_that_had_it() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111), (AGENT, 222)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    gate(
        &wf,
        Machine::new(LoadReading {
            busiest: Ok(vec![busy(RECORDED), busy(AGENT)]),
            ..calm()
        }),
        flows(),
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
    gate(&wf, Machine::new(calm()), flows());
    recorded(&wf, "proj", "run-gone", RECORDED);

    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 1);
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

/// The flow store turns the stop flow off while a check runs: the check's leftovers step
/// starts nothing and says why, and the next check, which would start it, runs no step at all.
#[test]
fn a_stop_flow_turned_off_mid_run_refuses_at_the_step_and_then_up_front() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    gate(&wf, Machine::new(calm()), flows());
    recorded(&wf, "proj", "run-gone", RECORDED);
    let ask = json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": "person-request",
                     "wait": false});
    let started = wf.shared_flow_run(ask.clone(), "local:test").unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let mut off = flows();
    off.turned_off.insert(STOP_FLOW.to_owned());
    wf.set_shared_flows(off);
    let run = common::drive_to_end(&wf, &id);
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "unavailable");
    assert_eq!(run["outputs"]["leftovers"]["reason"], "flow_turned_off");
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));
    let refused = wf.shared_flow_run(ask, "local:test").unwrap();
    assert_eq!(
        refused,
        json!({"flow_id": CHECK_FLOW, "skipped": true, "reason": "flow_turned_off",
               "turned_off": STOP_FLOW,
               "why": "a flow it starts is turned off in the flow store",
               "workflow_id": null})
    );
    assert_eq!(h.events_of(CHECKED_EVENT).len(), 1);
}

#[test]
fn a_status_or_chat_request_only_reports_leftovers() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    gate(&wf, Machine::new(calm()), flows());
    recorded(&wf, "proj", "run-gone", RECORDED);

    for trigger in ["status-request", "project-opened"] {
        let run = check(&wf, trigger);
        assert_eq!(run["outputs"]["leftovers"]["leftovers"], 1);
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
    gate(&wf, Machine::new(calm()), flows());
    recorded_for(&wf, "proj", "run-gone", Some("thread-1"), RECORDED);
    recorded_for(&wf, "proj", "run-gone", Some("thread-2"), AGENT);

    let run = check(&wf, "status-request");
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 0);
    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 0);
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(os.seen(RECORDED), Seen::Alive(111));

    threads
        .open
        .lock()
        .unwrap()
        .insert("thread-1".into(), false);
    let run = check(&wf, "status-request");
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 1);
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
    assert_eq!(run["outputs"]["leftovers"]["leftovers"], 1);
}

/// The sample check with its steps changed.
fn flows_with(edit: impl FnOnce(&mut Value)) -> Loaded {
    let mut def = common::sample_check();
    edit(&mut def["stages"]);
    flows_of(&def, &common::sample_stop())
}

fn judge_with(edit: impl FnOnce(&mut Value)) -> Loaded {
    flows_with(|stages| edit(&mut stages[1]["params"]))
}

/// The sample check, starting `flow` on leftovers (and declaring it).
fn check_starting(id: &str, flow: &str) -> Value {
    let mut def = common::sample_check();
    def["id"] = json!(id);
    def["requires"]["flows"] = json!({ flow: "^1.0" });
    def["stages"][2]["params"]["flow"] = json!(flow);
    def
}

fn refused(loaded: &Loaded, id: &str) -> String {
    assert!(loaded.flows.iter().all(|f| f.id != id), "{id} loaded");
    loaded
        .broken
        .iter()
        .find(|b| b.id == id)
        .unwrap_or_else(|| panic!("{id} is not refused: {:?}", loaded.broken))
        .reason
        .clone()
}

/// #966 review, item 6: a check whose leftovers would start the check itself is refused.
#[test]
fn a_check_that_stops_leftovers_with_itself_is_refused() {
    let def = check_starting(CHECK_FLOW, CHECK_FLOW);
    let loaded = load(&[(CHECK_FLOW, &def.to_string())]);
    let why = refused(&loaded, CHECK_FLOW);
    assert!(why.contains("starts itself"), "{why}");
}

/// #966 review, item 6: a check whose leftovers would start a workflow built into Tamma is
/// refused: only a provided flow stops leftovers.
#[test]
fn a_check_that_stops_leftovers_with_a_built_in_workflow_is_refused() {
    let built_in = "tamma-ai.issue-to-pr";
    assert!(tamma_workflows::engine::definition(built_in).is_some());
    let def = check_starting(CHECK_FLOW, built_in);
    let loaded = load(&[(CHECK_FLOW, &def.to_string())]);
    let why = refused(&loaded, CHECK_FLOW);
    assert!(why.contains("built into Tamma"), "{why}");
}

/// #966 review, item 6: flows whose leftovers start each other in a cycle are each refused,
/// loaded together or from one folder.
#[test]
fn checks_that_stop_leftovers_with_each_other_are_refused() {
    let other = "sample.other.check";
    let one = check_starting(CHECK_FLOW, other).to_string();
    let two = check_starting(other, CHECK_FLOW).to_string();
    let loaded = load(&[(CHECK_FLOW, &one), (other, &two)]);
    for id in [CHECK_FLOW, other] {
        let why = refused(&loaded, id);
        assert!(why.contains("cycle"), "{why}");
    }
    let dir = tempfile::tempdir().unwrap();
    for (id, text) in [(CHECK_FLOW, &one), (other, &two)] {
        std::fs::create_dir(dir.path().join(id)).unwrap();
        std::fs::write(dir.path().join(id).join("1.0.0.json"), text).unwrap();
    }
    let loaded = tamma_workflows::shared_flows::load_dir(dir.path());
    for id in [CHECK_FLOW, other] {
        let why = refused(&loaded, id);
        assert!(why.contains("cycle"), "{why}");
    }
}

/// #1116 review, L5: no flow that starts another in a cycle gets past loading, so a start's walk
/// of `requires.flows` never meets one. A flow starts at most one other: a second
/// `load.leftovers` step is refused, and so is a `requires.flows` entry no step starts. The
/// cycle through the one step left is refused by `refuse_cycles` (the test above).
#[test]
fn a_flow_cannot_name_a_second_flow_to_start() {
    let other = "sample.other.check";
    // A second leftovers step, starting another flow.
    let mut twice = check_starting(CHECK_FLOW, STOP_FLOW);
    twice["requires"]["flows"][other] = json!("^1.0");
    let mut again = twice["stages"][2].clone();
    again["stage_id"] = json!("leftovers_again");
    again["params"]["flow"] = json!(other);
    twice["stages"].as_array_mut().unwrap().insert(3, again);
    let loaded = load(&[(CHECK_FLOW, &twice.to_string())]);
    let why = refused(&loaded, CHECK_FLOW);
    assert!(why.contains("is already a step of this flow"), "{why}");
    // Listed in `requires.flows`, started by no step.
    let mut unused = check_starting(CHECK_FLOW, STOP_FLOW);
    unused["requires"]["flows"][other] = json!("^1.0");
    let loaded = load(&[(CHECK_FLOW, &unused.to_string())]);
    let why = refused(&loaded, CHECK_FLOW);
    assert!(why.contains("no step starts"), "{why}");
}

#[test]
fn a_flow_that_lists_no_stop_trigger_never_stops() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    gate(&wf, Machine::new(calm()), flows());
    recorded(&wf, "proj", "run-gone", RECORDED);
    wf.set_shared_flows(flows_with(|s| s[2]["params"]["stop_on"] = json!([])));
    let run = check(&wf, "person-request");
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
    gate(
        &wf,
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
        gate(
            &wf,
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

/// #966 review, item 3: a step held only by its own kind's count does not hold up a step of
/// another kind with room; within a kind, steps keep their order.
#[test]
fn a_step_held_only_by_its_kinds_count_does_not_hold_up_another_kind() {
    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
        Machine::new(calm()),
        judge_with(|p| {
            p["max_heavy_steps"] = json!(16);
            p["heavy"]["build"]["max"] = json!(1);
        }),
    );
    let (inside, go, first) = hold_a_place(&wf, None, HeavyKind::Build);
    inside.recv().unwrap();
    let order = Arc::new(Mutex::new(Vec::<&str>::new()));
    let build = |name: &'static str| {
        let (wf, order) = (wf.clone(), order.clone());
        std::thread::spawn(move || {
            wf.heavy_step(None, HeavyKind::Build, || order.lock().unwrap().push(name))
        })
    };
    let second = build("second");
    assert_eq!(wait_for(&h, "held")["over"], json!(["heavy_steps.build"]));
    // A test run has room: it goes at once, past the build that waits for a build's place.
    let test_run = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 3))
    };
    assert_eq!(join_within(test_run).unwrap(), 3);
    // Another build waits behind the first build that waits.
    let third = build("third");
    wait_for(&h, "queued");
    drop(go);
    first.join().unwrap();
    join_within(second).unwrap();
    join_within(third).unwrap();
    assert_eq!(*order.lock().unwrap(), ["second", "third"]);
}

/// #966 review, item 4: a count the gate keeps (here builds) is never relaxed by an earlier
/// wait-out: one look after a wait-out is for measured limits only.
#[test]
fn a_count_waited_out_once_is_waited_out_in_full_again() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    gate(
        &wf,
        machine.clone(),
        judge_with(|p| {
            p["max_heavy_steps"] = json!(16);
            p["heavy"]["build"]["max"] = json!(1);
        }),
    );
    let (inside, go, first) = hold_a_place(&wf, None, HeavyKind::Build);
    inside.recv().unwrap();
    let (second_inside, second_go, second) = hold_a_place(&wf, None, HeavyKind::Build);
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
    second_inside.recv().unwrap();
    assert_eq!(
        wait_for(&h, "waited_out")["over"],
        json!(["heavy_steps.build"])
    );
    // What the third build does next, in order: each look reads the machine; running is the
    // step itself.
    let (said, next) = channel::<&str>();
    let reads = machine.on_read();
    {
        let said = said.clone();
        std::thread::spawn(move || {
            for _ in reads {
                if said.send("look").is_err() {
                    break;
                }
            }
        });
    }
    let third = {
        let wf = wf.clone();
        std::thread::spawn(move || {
            wf.heavy_step(None, HeavyKind::Build, || {
                let _ = said.send("ran");
            })
        })
    };
    wait_for_nth(&h, "held", 2);
    // One look on, the third build looks and still waits for a build's place; a second look
    // comes only to a step that still waits.
    later(&h, &wf, LOOK);
    assert_eq!(next.recv().unwrap(), "look");
    later(&h, &wf, LOOK);
    assert_eq!(next.recv().unwrap(), "look");
    drop(go);
    drop(second_go);
    first.join().unwrap();
    second.join().unwrap();
    join_within(third).unwrap();
    let outcomes: Vec<Value> = h
        .events_of(HELD_EVENT)
        .iter()
        .map(|e| e["outcome"].clone())
        .filter(|o| o == "waited_out" || o == "released")
        .collect();
    assert_eq!(outcomes, [json!("waited_out"), json!("released")]);
}

#[test]
fn a_step_inside_a_heavy_step_of_the_same_run_uses_its_place() {
    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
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
    gate(&wf, machine.clone(), flows());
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
    later(&h, &wf, LOOK);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    let released = wait_for(&h, "released");
    assert_eq!(released["waitedMs"], LOOK);
    assert_eq!(released["over"], json!(["memory"]));
}

#[test]
fn a_held_step_waits_out_the_flows_wait_and_names_every_crossed_limit() {
    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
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
    gate(
        &wf,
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
    gate(&wf, Machine::new(full_disk()), flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
    assert_eq!(wait_for(&h, "failed")["over"], json!(["disk"]));
}

/// #966 review, item 10: memory under the code's floor never runs a heavy step, whatever the
/// flow says after the wait: the step fails and says why, as a full disk does. Over the flow's
/// limit only, the flow's `proceed` lets it go.
#[test]
fn memory_under_the_codes_floor_fails_the_step_after_the_wait() {
    let h = Harness::new();
    let wf = open(&h);
    gate(&wf, Machine::new(memory_under_the_floor()), flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
    assert!(err.message.contains("memory"), "{}", err.message);
    assert_eq!(wait_for(&h, "failed")["over"], json!(["memory"]));

    let h = Harness::new();
    let wf = open(&h);
    gate(&wf, Machine::new(low_memory()), flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    assert_eq!(wait_for(&h, "waited_out")["over"], json!(["memory"]));
}

#[test]
fn an_unreadable_value_goes_on_with_an_event_or_holds_as_the_flow_says() {
    let h = Harness::new();
    let wf = open(&h);
    let no_load = LoadReading {
        load_1m: Err(Unreadable::NotOnThisOs),
        cpu_share: Err(Unreadable::Failed),
        ..calm()
    };
    let machine = Machine::new(no_load);
    gate(&wf, machine.clone(), flows());
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu"]));
    assert_eq!(went["unreadable"], json!(["load"]));

    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
        machine,
        judge_with(|p| p["on_unknown"]["cpu"] = json!("hold")),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 3))
    };
    assert_eq!(wait_for(&h, "held")["over"], json!(["cpu"]));
    later(&h, &wf, WAIT);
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
    gate(&wf, machine.clone(), flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    started.recv().unwrap();
    // The flow's read_timeout_ms passes with the read still hanging.
    later(&h, &wf, READ_TIMEOUT);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu", "memory", "disk"]));
    assert_eq!(went["waitedMs"], READ_TIMEOUT);
    // The next look (past the flow's recheck_ms) joins the read still in flight instead of
    // starting a second one; it times out on its own deadline.
    h.clock.advance(LOOK);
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
        later(&h, &wf, READ_TIMEOUT);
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
    gate(
        &wf,
        machine,
        judge_with(|p| p["queue_wait_ms"] = json!(1_000)),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    started.recv().unwrap();
    // Not the read's own timeout: the step decides when the queue's 1 s is up.
    later(&h, &wf, 1_000);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    assert_eq!(wait_for(&h, "proceeded_unknown")["waitedMs"], 1_000);
    drop(hold);
}

#[test]
fn the_gate_reads_the_volumes_the_flow_names() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let reads = machine.on_read();
    gate(
        &wf,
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
    gate(&wf, Machine::new(low_memory()), flows());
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
    // The same as any step the shutdown stops: left for the restart, never failed.
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    wait_for(&h, "closed");
    // Nothing more is let in.
    let err = wf.heavy_step(None, HeavyKind::TestRun, || 1).unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
}

#[test]
fn a_flow_asking_past_the_ceilings_is_refused_and_clamped_at_runtime() {
    let mut def = common::sample_check();
    def["stages"][1]["params"]["max_heavy_steps"] = json!(0);
    def["stages"][1]["params"]["recheck_ms"] = json!(1);
    let loaded = load(&[(CHECK_FLOW, &def.to_string())]);
    assert!(loaded.flow(CHECK_FLOW).is_none());
    let why = &loaded.broken(CHECK_FLOW).unwrap().reason;
    assert!(why.contains("/stages/1/params/max_heavy_steps"), "{why}");
    assert!(why.contains("/stages/1/params/recheck_ms"), "{why}");
    // Defense in depth: runtime clamping enforces the floors when parameters are evaluated directly.
    let mut ask: tamma_workflows::machine::JudgeParams =
        serde_json::from_value(common::sample_check()["stages"][1]["params"].clone()).unwrap();
    ask.max_heavy_steps = 0;
    ask.recheck_ms = 1;
    let clamped = ask.clamped();
    assert_eq!(clamped.max_heavy_steps, 1);
    assert_eq!(clamped.recheck_ms, CEILINGS.min_recheck_ms);

    // At the floor itself, the gate allows one place and reuses readings across the recheck floor.
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(calm());
    let flows = judge_with(|p| {
        p["max_heavy_steps"] = json!(1);
        p["recheck_ms"] = json!(CEILINGS.min_recheck_ms);
    });
    gate(&wf, machine.clone(), flows);
    let (inside, go, first) = hold_a_place(&wf, None, HeavyKind::TestRun);
    inside.recv().unwrap();
    let second = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
    };
    assert_eq!(wait_for(&h, "held")["over"], json!(["heavy_steps"]));
    let reads = machine.reads();
    later(&h, &wf, 1);
    later(&h, &wf, 248);
    drop(go);
    first.join().unwrap();
    assert_eq!(second.join().unwrap().unwrap(), 2);
    assert_eq!(machine.reads(), reads, "no new read inside 250 ms");
    let run = check(&wf, "person-request");
    let applied = &run["outputs"]["judge"]["applied"];
    assert_eq!(applied["max_heavy_steps"], 1);
    assert_eq!(applied["recheck_ms"], CEILINGS.min_recheck_ms);
}

/// #966 review, blocker 2: without a loaded check (none provided, or one that did not load)
/// the gate holds nothing: no queue, no count, no CPU or memory limit. It says once that the
/// flow is off.
#[test]
fn without_a_check_flow_the_gate_holds_nothing_and_says_so() {
    let h = Harness::new();
    let wf = open(&h);
    // Off the host's choice: no gate, nothing held.
    assert_eq!(wf.heavy_step(None, HeavyKind::TestRun, || 1).unwrap(), 1);
    let busy = Machine::new(LoadReading {
        load_1m: Ok(1_000.0),
        ..low_memory()
    });
    gate(&wf, busy.clone(), load(&[(CHECK_FLOW, "{\"id\": ")]));
    let (inside, go, first) = hold_a_place(&wf, None, HeavyKind::TestRun);
    inside.recv().unwrap();
    // A second of the same kind, with the machine as busy as it gets: at once.
    let second = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
    };
    assert_eq!(join_within(second).unwrap(), 2);
    drop(go);
    first.join().unwrap();
    assert!(
        h.events_of(HELD_EVENT).is_empty(),
        "nothing is held or queued"
    );
    let disabled = h.events_of(DISABLED_EVENT);
    assert_eq!(disabled.len(), 1);
    assert_eq!(disabled[0]["flowId"], CHECK_FLOW);
    assert_eq!(disabled[0]["gate"], "disk_floor");
    // Said once per gate.
    wf.heavy_step(None, HeavyKind::Build, || ()).unwrap();
    assert_eq!(h.events_of(DISABLED_EVENT).len(), 1);
}

/// #966 review, blocker 2: without a check flow the code's disk floor still holds: a step
/// fails at once, never waits, with a plain reason.
#[test]
fn without_a_check_flow_a_full_disk_fails_the_step_at_once() {
    let h = Harness::new();
    let wf = open(&h);
    gate(&wf, Machine::new(full_disk()), load(&[]));
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    let err = join_within(step).unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.DISK_FULL"));
    assert!(
        err.message.contains("disk") && !err.message.contains("min_free"),
        "{}",
        err.message
    );
    let failed = wait_for(&h, "failed");
    assert_eq!(failed["over"], json!(["disk"]));
    assert_eq!(failed["waitedMs"], 0);
}

/// #966 review of the blockers: without a check, a volume the floor cannot read lets the step
/// go, but never silently: one event per volume, its role and why, never its path, until a
/// read of it works again.
#[test]
fn without_a_check_flow_an_unreadable_disk_lets_the_step_go_and_is_said_once() {
    let h = Harness::new();
    let wf = open(&h);
    let unreadable = LoadReading {
        volumes: vec![(VolumeRole::TammaHome, Err(Unreadable::Failed))],
        ..calm()
    };
    let machine = Machine::new(unreadable.clone());
    gate(&wf, machine.clone(), load(&[]));
    assert_eq!(wf.heavy_step(None, HeavyKind::TestRun, || 1).unwrap(), 1);
    assert_eq!(wf.heavy_step(None, HeavyKind::Build, || 2).unwrap(), 2);
    let said = h.events_of(DISK_UNKNOWN_EVENT);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["volume"], "tamma_home");
    assert_eq!(said[0]["reason"], "failed");
    let home = h.config().dir.to_string_lossy().into_owned();
    assert!(!said[0].to_string().contains(&home), "no path: {}", said[0]);
    // Read again, then lost again: said again.
    machine.set(calm());
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    machine.set(unreadable);
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    assert_eq!(h.events_of(DISK_UNKNOWN_EVENT).len(), 2);
}

/// A calm machine that keeps what each read asked for.
#[derive(Debug, Default)]
struct Asked(Mutex<Vec<ProcessAsk>>);

impl LoadSource for Asked {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], processes: ProcessAsk) -> LoadReading {
        self.0.lock().unwrap().push(processes);
        let mut r = calm();
        r.volumes = volumes
            .iter()
            .map(|(role, _)| (*role, Ok(roomy())))
            .collect();
        r
    }
}

/// #966 re-review: without a check, the gate reads only the disk: it asks for no CPU share, so
/// the OS takes no CPU sample and no pause.
#[test]
fn without_a_check_flow_the_gate_asks_for_no_cpu() {
    let h = Harness::new();
    let wf = open(&h);
    let asked = Arc::new(Asked::default());
    wf.set_load_gate(asked.clone());
    wf.set_shared_flows(load(&[]));
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    let asks = asked.0.lock().unwrap().clone();
    assert_eq!(
        asks,
        [ProcessAsk {
            top: 0,
            cpu_window_ms: tamma_workflows::machine::NO_CPU
        }]
    );
}

/// A shutdown or a cancel that comes while the gate reads the machine wins over the reading:
/// the step is left for the restart (or ends with its run), and a volume the cut-short read
/// could not give is not said unreadable.
#[test]
fn a_shutdown_or_cancel_during_the_read_wins_over_the_reading() {
    for with_flow in [false, true] {
        let (h, _repo) = Harness::new().with_git();
        let wf = open(&h);
        let run = live_run(&wf, "proj");
        let flows = if with_flow { flows() } else { load(&[]) };
        let read_once = |run: Option<String>, stop: &dyn Fn()| {
            let machine = Machine::new(calm());
            let started = machine.on_read();
            let hold = machine.hang();
            gate(&wf, machine, flows.clone());
            let step = {
                let wf = wf.clone();
                std::thread::spawn(move || wf.heavy_step(run.as_deref(), HeavyKind::TestRun, || 1))
            };
            started.recv().unwrap();
            stop();
            let out = join_within(step);
            drop(hold);
            out
        };
        let err = read_once(Some(run.clone()), &|| {
            wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
                .unwrap();
        })
        .unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some("MACHINE.LOAD.CANCELLED"),
            "{with_flow}"
        );
        let err = read_once(None, &|| wf.close_load_gate()).unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some(tamma_workflows::ports::DAEMON_STOPPING),
            "{with_flow}"
        );
        assert!(h.events_of(DISK_UNKNOWN_EVENT).is_empty(), "{with_flow}");
        let went = h.events_of(HELD_EVENT);
        assert!(
            !went.iter().any(|e| e["outcome"] == "proceeded_unknown"),
            "{with_flow}: {went:?}"
        );
    }
}

/// The result of a step on its own thread, or a failed test after half a minute (a step that
/// waits on the harness clock would wait forever).
fn join_within<T: Send + 'static>(
    t: std::thread::JoinHandle<tamma_workflows::Result<T>>,
) -> tamma_workflows::Result<T> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(t.join().unwrap());
    });
    rx.recv_timeout(Duration::from_secs(30))
        .expect("the step waited")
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
    gate(&wf, machine.clone(), flows());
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
    later(&h, &wf, LOOK);
    later(&h, &wf, LOOK);
    machine.set(calm());
    later(&h, &wf, LOOK);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    wait_for(&h, "released");
    let starts = h
        .events_of(HELD_EVENT)
        .into_iter()
        .filter(|e| e["outcome"] == "leftovers_stop_started")
        .count();
    assert_eq!(starts, 1);
}

/// #1116 review, L7: the check flow turned off in the store still sets the gate's limits (off
/// refuses new check runs, never the check itself), and a hold still starts its stop flow
/// (`stop_on_hold`), which is not off. 500 MB free is above the code's floor and below the
/// flow's 700 MB: only the flow's limit holds it.
#[test]
fn the_gate_keeps_the_check_flows_limits_and_its_stop_while_the_check_flow_is_off() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    recorded(&wf, "proj", "run-gone", RECORDED);
    let machine = Machine::new(low_memory());
    let mut off = flows();
    off.turned_off.insert(CHECK_FLOW.to_owned());
    gate(&wf, machine.clone(), off);
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    wait_for(&h, "leftovers_stop_started");
    assert_eq!(os.seen(RECORDED), Seen::Gone);
    machine.set(calm());
    later(&h, &wf, LOOK);
    assert_eq!(step.join().unwrap().unwrap(), 1);
    wait_for(&h, "released");
    // And a new check run is refused, as off.
    let refused = wf
        .shared_flow_run(
            json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": "person-request",
                   "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(refused["reason"], "flow_turned_off");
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
    gate(
        &wf,
        machine.clone(),
        flows_with(|s| s[2]["params"]["stop_on"] = json!(["person-request"])),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    machine.set(calm());
    later(&h, &wf, LOOK);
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
    gate(
        &wf,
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
        (flows(), false),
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
        gate(&wf, Machine::new(calm()), flows);
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::Build, || 7))
        };
        let failed = wait_for(&h, "lookup_failed");
        assert_eq!(failed["projectId"], "proj");
        if held {
            assert_eq!(wait_for(&h, "held")["over"], json!(["disk"]));
            // The sample check fails a step whose disk it waited out.
            later(&h, &wf, WAIT);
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
    gate(&wf, machine.clone(), flows());
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    let went = wait_for(&h, "proceeded_unknown");
    assert_eq!(went["unknown"], json!(["cpu", "memory", "disk"]));
    // The gate reads again on the next look.
    machine
        .panics
        .store(false, std::sync::atomic::Ordering::SeqCst);
    h.clock.advance(LOOK);
    wf.heavy_step(None, HeavyKind::TestRun, || ()).unwrap();
    assert_eq!(machine.reads(), 2);
}

/// Each limit's `on_timeout` and `on_unknown` is the flow's: memory waited out can fail the
/// step, and unknown memory or disk can hold it.
#[test]
fn memory_and_disk_follow_the_flows_timeout_and_unknown_rules() {
    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
        Machine::new(low_memory()),
        judge_with(|p| p["on_timeout"]["memory"] = json!("fail")),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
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
        gate(
            &wf,
            Machine::new(reading),
            judge_with(|p| p["on_unknown"][limit] = json!("hold")),
        );
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(None, HeavyKind::TestRun, || 2))
        };
        assert_eq!(wait_for(&h, "held")["over"], json!([limit]), "{limit}");
        later(&h, &wf, WAIT);
        // Waited out, as the sample check says: memory goes on, disk fails.
        let out = step.join().unwrap();
        match limit {
            "memory" => assert_eq!(out.unwrap(), 2),
            _ => assert_eq!(out.unwrap_err().stable_code(), Some("MACHINE.LOAD.BUSY")),
        }
    }
}

/// A check needs the engine that has its primitives: an engine-1 build refuses it by name.
#[test]
fn an_engine_one_build_refuses_a_load_check_by_name() {
    let text = common::sample_check().to_string();
    let flows = load_for_engine(&[(CHECK_FLOW, text.as_str())], 1);
    assert!(flows.flow(CHECK_FLOW).is_none());
    assert_eq!(
        flows.broken[0].reason,
        format!("{CHECK_FLOW} 1.0.0 needs engine >=2; this engine is 1")
    );
}

/// Why the loader refuses the sample check once `edit` changed it.
fn refused_after(edit: impl FnOnce(&mut Value)) -> String {
    let mut def = common::sample_check();
    edit(&mut def);
    let text = def.to_string();
    let flows = load(&[(CHECK_FLOW, text.as_str())]);
    assert!(flows.flow(CHECK_FLOW).is_none(), "{text}");
    flows.broken[0].reason.clone()
}

/// Each step needs the one whose output it reads to come before it.
#[test]
fn a_check_missing_a_step_or_out_of_order_is_refused() {
    let drop_step = |i: usize| {
        refused_after(move |d| {
            d["stages"].as_array_mut().unwrap().remove(i);
        })
    };
    let no_read = drop_step(0);
    assert!(
        no_read.contains("load.judge") && no_read.contains("load.read"),
        "{no_read}"
    );
    let no_judge = drop_step(1);
    assert!(
        no_judge.contains("load.report") && no_judge.contains("load.judge"),
        "{no_judge}"
    );
    let leftovers_first = refused_after(|d| d["stages"].as_array_mut().unwrap().swap(0, 2));
    assert!(
        leftovers_first.contains("load.leftovers"),
        "{leftovers_first}"
    );
    let report_before_judge = refused_after(|d| d["stages"].as_array_mut().unwrap().swap(1, 3));
    assert!(
        report_before_judge.contains("load.report"),
        "{report_before_judge}"
    );
}

/// Names are checked when the definition loads: a typo never becomes a silent default, and the
/// refusal points at the field position without quoting author text.
#[test]
fn a_name_the_code_does_not_know_is_refused_at_load() {
    let sentinel = "person-requst-SENTINEL-NEVER-ECHO";
    let stop_on = refused_after(|d| d["stages"][2]["params"]["stop_on"] = json!([sentinel]));
    assert!(stop_on.contains("/stages/2/params/stop_on/0"), "{stop_on}");
    assert!(
        !stop_on.contains(sentinel),
        "loader reason must never quote definition text: {stop_on}"
    );
    let unknown = refused_after(|d| d["stages"][1]["params"]["on_unknown"]["dsk"] = json!("hold"));
    assert!(unknown.contains("/stages/1/params/on_unknown"), "{unknown}");
    let family = refused_after(|d| d["stages"][1]["params"]["checks"]["lnt"] = json!("build"));
    assert!(family.contains("/stages/1/params/checks"), "{family}");
    // The flow a step starts is one the definition declares.
    let undeclared = refused_after(|d| d["requires"]["flows"] = json!({"sample.other": "^1.0"}));
    assert!(
        undeclared.contains("requires.flows") && undeclared.contains("/stages/2/params/flow"),
        "{undeclared}"
    );
    let range = refused_after(|d| d["requires"]["flows"] = json!({STOP_FLOW: ">=1"}));
    assert!(range.contains("/requires/flows"), "{range}");
}

/// With no check provided, heavy steps go on under the code's own floors: a calm machine runs
/// them all, a full disk still fails one, and an event says once that the flow is missing.
#[test]
fn without_a_check_heavy_steps_go_on_under_the_codes_floors_only() {
    let h = Harness::new();
    let wf = open(&h);
    // Over the sample's limits (and any a flow would set), within the code's.
    let busy_machine = Machine::new(LoadReading {
        load_1m: Ok(8.0 * CEILINGS.max_load_per_cpu),
        memory: Ok(Memory {
            total_bytes: 16_384 * MB,
            available_bytes: CEILINGS.min_free_memory_mb * MB,
        }),
        ..calm()
    });
    gate(&wf, busy_machine.clone(), Loaded::default());
    for n in 0..3 {
        assert_eq!(wf.heavy_step(None, HeavyKind::TestRun, || n).unwrap(), n);
    }
    assert!(h.events_of(HELD_EVENT).is_empty());
    let said = h.events_of(UNAVAILABLE_EVENT);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["flowId"], CHECK_FLOW);
    assert_eq!(said[0]["reason"], "flow_unavailable");
    let out = wf
        .shared_flow_run(
            json!({"flow_id": CHECK_FLOW, "project_id": "proj", "trigger": "person-request"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["reason"], "flow_unavailable");
    // (A full disk without a check: `without_a_check_flow_a_full_disk_fails_the_step_at_once`.)

    // Provided later, the check's own limits hold the next step.
    busy_machine.set(low_memory());
    h.clock.advance(i64::try_from(CEILINGS.recheck_ms).unwrap());
    wf.set_shared_flows(flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    assert_eq!(wait_for(&h, "held")["flowVersion"], "1.0.0");
    later(&h, &wf, WAIT);
    step.join().unwrap().unwrap();
}

/// No flow can let a step go on over a disk that stayed full.
#[test]
fn a_flow_asking_to_go_on_over_a_full_disk_still_fails_the_step() {
    let h = Harness::new();
    let wf = open(&h);
    gate(
        &wf,
        Machine::new(full_disk()),
        judge_with(|p| p["on_timeout"]["disk"] = json!("proceed")),
    );
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(None, HeavyKind::Build, || 1))
    };
    wait_for(&h, "held");
    later(&h, &wf, WAIT);
    let err = step.join().unwrap().unwrap_err();
    assert_eq!(err.stable_code(), Some("MACHINE.LOAD.BUSY"));
}

/// A reading of one project's disk never stands in for another's: the second project's step is
/// held by its own full disk though the first's reading is still fresh.
#[test]
fn a_reading_is_reused_for_the_same_volumes_only() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let base = h.base.clone();
    for project in ["proj", "other"] {
        std::fs::create_dir_all(base.join(project)).unwrap();
    }
    wf.set_registered_project_folder(Arc::new(move |p: &str| Ok(Some(base.join(p)))));
    let (mine, theirs) = (live_run(&wf, "proj"), live_run(&wf, "other"));
    let machine = Machine::new(calm());
    gate(&wf, machine.clone(), flows());
    for _ in 0..2 {
        wf.heavy_step(Some(&mine), HeavyKind::TestRun, || ())
            .unwrap();
    }
    assert_eq!(
        machine.reads(),
        1,
        "the same volumes, inside the look-again time"
    );
    machine.set(LoadReading {
        volumes: vec![(
            VolumeRole::Project,
            Ok(VolumeFree {
                free_bytes: 10 * MB,
                total_bytes: 500_000 * MB,
            }),
        )],
        ..calm()
    });
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&theirs), HeavyKind::TestRun, || ()))
    };
    let held = wait_for(&h, "held");
    assert_eq!(held["projectId"], "other");
    assert_eq!(held["over"], json!(["disk"]));
    machine.set(calm());
    later(&h, &wf, LOOK);
    step.join().unwrap().unwrap();
}

/// A check counts as the kind the flow gives its family; one it gives none, as the kind with
/// the fewest places.
#[test]
fn a_project_check_counts_as_the_kind_the_flow_gives_it() {
    let h = Harness::new();
    let wf = open(&h);
    let no_load = LoadReading {
        load_1m: Err(Unreadable::NotOnThisOs),
        cpu_share: Err(Unreadable::Failed),
        ..calm()
    };
    gate(&wf, Machine::new(no_load), flows());
    for family in ["lint", "build"] {
        wf.heavy_step(None, HeavyStep::Check(family), || ())
            .unwrap();
    }
    let steps: Vec<Value> = h
        .events_of(HELD_EVENT)
        .iter()
        .map(|e| e["step"].clone())
        .collect();
    assert_eq!(steps, ["test_run", "mutation_run"]);
}

/// After a restart another process can have a record's id and start time: it is not that
/// record's.
#[test]
fn a_record_of_another_boot_owns_no_process() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    gate(
        &wf,
        Machine::new(LoadReading {
            busiest: Ok(vec![busy(RECORDED)]),
            ..calm()
        }),
        flows(),
    );
    recorded(&wf, "proj", &mine, RECORDED);
    let owners = |run: Value| run["outputs"]["read"]["owners"].clone();
    assert_eq!(owners(check(&wf, "status-request")), json!({"recorded": 1}));
    *os.rebooted.lock().unwrap() = true;
    assert_eq!(
        owners(check(&wf, "status-request")),
        json!({"not_tammas": 1})
    );
}

/// Leftovers are what the stop flow can act on: its kinds, up to its count, and only processes
/// that can be verified.
#[test]
fn leftovers_are_what_the_stop_flow_can_act_on() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111), (AGENT, 222), (STRANGER, 333)]);
    use_os(&wf, &os);
    wf.set_load_gate(Machine::new(calm()));
    for pid in [RECORDED, AGENT, STRANGER] {
        recorded(&wf, "proj", "run-gone", pid);
    }
    let count = |edit: &dyn Fn(&mut Value)| {
        let mut stop = common::sample_stop();
        edit(&mut stop["stages"][0]["params"]);
        wf.set_shared_flows(flows_of(&common::sample_check(), &stop));
        check(&wf, "status-request")["outputs"]["leftovers"]["leftovers"].clone()
    };
    assert_eq!(count(&|_| ()), 3);
    os.unknown.lock().unwrap().insert(AGENT);
    assert_eq!(count(&|_| ()), 2, "one cannot be verified");
    assert_eq!(count(&|p| p["kinds"] = json!(["browser"])), 0);
    assert_eq!(count(&|p| p["max_processes"] = json!(1)), 1);
}

/// Which kinds a thread keeps is the stop flow's to say.
#[test]
fn a_thread_keeps_only_the_kinds_the_stop_flow_names() {
    let h = Harness::new();
    let wf = open(&h);
    use_os(&wf, &Os::with(&[(RECORDED, 111)]));
    let threads = Arc::new(Threads::default());
    threads.open.lock().unwrap().insert("thread-1".into(), true);
    wf.set_thread_states(threads);
    wf.set_load_gate(Machine::new(calm()));
    recorded_for(&wf, "proj", "run-gone", Some("thread-1"), RECORDED);
    for (kept, left) in [(json!(["preview"]), 0), (json!(["browser"]), 1)] {
        let mut stop = common::sample_stop();
        stop["stages"][0]["params"]["kept_by_thread"] = kept;
        wf.set_shared_flows(flows_of(&common::sample_check(), &stop));
        let run = check(&wf, "status-request");
        assert_eq!(run["outputs"]["leftovers"]["leftovers"], left);
    }
}

/// With no stop flow it can use, the check counts and stops nothing and says why, and a hold
/// says it as an event.
#[test]
fn without_a_usable_stop_flow_leftovers_stay_and_that_is_said() {
    let newer = {
        let mut stop = common::sample_stop();
        stop["version"] = json!("2.0.0");
        stop
    };
    let check_flow = common::sample_check();
    for (provided, reason) in [
        (
            common::sample_flows(&[(CHECK_FLOW, &check_flow)]),
            "flow_unavailable",
        ),
        (flows_of(&check_flow, &newer), "flow_version_out_of_range"),
        (
            {
                let mut flows = flows();
                flows.broken = load(&[(STOP_FLOW, "{")]).broken;
                flows
            },
            "flow_disabled",
        ),
    ] {
        let (h, _repo) = Harness::new().with_git();
        let wf = open(&h);
        let os = Os::with(&[(RECORDED, 111)]);
        use_os(&wf, &os);
        let mine = live_run(&wf, "proj");
        let machine = Machine::new(low_memory());
        gate(&wf, machine.clone(), provided);
        recorded(&wf, "proj", "run-gone", RECORDED);
        let run = check(&wf, "person-request");
        assert_eq!(run["outputs"]["leftovers"]["outcome"], "unavailable");
        assert_eq!(run["outputs"]["leftovers"]["reason"], reason);
        let checked = &h.events_of(CHECKED_EVENT)[0];
        assert_eq!(checked["stop"], "unavailable");
        assert_eq!(checked["stopReason"], reason);
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || ()))
        };
        let said = h.wait_for_events(|events| {
            events
                .iter()
                .find(|e| e.event_type == UNAVAILABLE_EVENT)
                .map(|e| e.payload.clone())
        });
        assert_eq!(
            said,
            json!({"flowId": STOP_FLOW, "projectId": "proj", "trigger": "heavy-hold",
                   "reason": reason})
        );
        machine.set(calm());
        later(&h, &wf, LOOK);
        step.join().unwrap().unwrap();
        assert_eq!(os.seen(RECORDED), Seen::Alive(111));
    }
}

/// #966 review, nit: what a hold says (held, leftovers_stop_started, released, and
/// UNAVAILABLE when no flow stops leftovers) names no process, no folder, nothing of another
/// project, and nothing of another project's turn.
#[test]
fn what_a_hold_says_names_no_process_folder_or_other_project() {
    for stop_provided in [true, false] {
        let (h, repo) = Harness::new().with_git();
        let wf = open(&h);
        let os = Os::with(&[(RECORDED, 111), (OTHERS, 444), (OTHERS_AGENT, 555)]);
        use_os(&wf, &os);
        let mine = live_run(&wf, "proj");
        let theirs = live_run(&wf, "other");
        recorded(&wf, "proj", "run-gone", RECORDED);
        recorded(&wf, "other", &theirs, OTHERS);
        wf.set_turn_owners(Arc::new(|turn: &str| {
            (turn == "turn-theirs").then(|| TurnOwner {
                workflow_id: "devrun-theirs".into(),
                project_id: Some("other".into()),
            })
        }));
        let _theirs_agent = {
            let _turn = tamma_core::agent_pids::enter_turn("turn-theirs");
            wf.config().ports.agent_pids.register(OTHERS_AGENT)
        };
        let machine = Machine::new(LoadReading {
            busiest: Ok(vec![busy(RECORDED), busy(OTHERS), busy(OTHERS_AGENT)]),
            ..low_memory()
        });
        let provided = if stop_provided {
            flows()
        } else {
            common::sample_flows(&[(CHECK_FLOW, &common::sample_check())])
        };
        gate(&wf, machine.clone(), provided);
        let step = {
            let wf = wf.clone();
            std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || ()))
        };
        if stop_provided {
            wait_for(&h, "leftovers_stop_started");
        } else {
            h.wait_for_events(|events| {
                events
                    .iter()
                    .find(|e| e.event_type == UNAVAILABLE_EVENT)
                    .map(|_| ())
            });
        }
        machine.set(calm());
        later(&h, &wf, LOOK);
        step.join().unwrap().unwrap();
        wait_for(&h, "released");
        let said: Vec<String> = [HELD_EVENT, UNAVAILABLE_EVENT]
            .into_iter()
            .flat_map(|ty| h.events_of(ty))
            .map(|e| e.to_string())
            .collect();
        assert!(said.iter().any(|t| t.contains("\"held\"")), "{said:?}");
        assert_eq!(
            said.iter().any(|t| t.contains("heavy-hold")),
            !stop_provided,
            "{said:?}"
        );
        let base = h.base.to_string_lossy().into_owned();
        let repo = repo.to_string_lossy().into_owned();
        for text in &said {
            for pid in [RECORDED, OTHERS, OTHERS_AGENT] {
                assert!(!text.contains(&pid.to_string()), "{text}");
            }
            for theirs in [
                theirs.as_str(),
                "\"other\"",
                "turn-theirs",
                "devrun-theirs",
                base.as_str(),
                repo.as_str(),
            ] {
                assert!(!text.contains(theirs), "{text}");
            }
        }
    }
}

/// A stop run already going answers the start: nothing new started, so nothing says it did.
#[test]
fn a_hold_or_a_check_that_joins_a_running_stop_does_not_say_it_started_one() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(RECORDED, 111)]);
    use_os(&wf, &os);
    let mine = live_run(&wf, "proj");
    recorded(&wf, "proj", "run-gone", RECORDED);
    // A stop run created and not driven yet: the next start joins it.
    let started = wf
        .shared_flow_run(
            json!({"flow_id": STOP_FLOW, "project_id": "proj", "trigger": "person-request", "wait": false}),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "running", "{started}");
    let machine = Machine::new(low_memory());
    gate(&wf, machine.clone(), flows());
    let step = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.heavy_step(Some(&mine), HeavyKind::TestRun, || ()))
    };
    wait_for(&h, "held");
    machine.set(calm());
    later(&h, &wf, LOOK);
    step.join().unwrap().unwrap();
    assert!(h
        .events_of(HELD_EVENT)
        .iter()
        .all(|e| e["outcome"] != "leftovers_stop_started"));
    // A check waits for that run, and says it started none.
    let run = check(&wf, "person-request");
    assert_eq!(run["outputs"]["leftovers"]["outcome"], "stop_not_started");
    assert_eq!(run["outputs"]["leftovers"]["reason"], "already_running");
    assert_eq!(os.seen(RECORDED), Seen::Gone);
}

/// Each step's `outcome` is one its primitive declares, and the report gives each of its own:
/// within limits, over one, and unknown.
#[test]
fn every_step_gives_an_outcome_its_primitive_declares() {
    let no_load = LoadReading {
        load_1m: Err(Unreadable::NotOnThisOs),
        cpu_share: Err(Unreadable::Failed),
        ..calm()
    };
    let mut seen = std::collections::BTreeSet::new();
    for reading in [calm(), low_memory(), no_load] {
        let h = Harness::new();
        let wf = open(&h);
        gate(&wf, Machine::new(reading), flows());
        let run = check(&wf, "status-request");
        for stage in common::sample_check()["stages"].as_array().unwrap() {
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

/// A machine whose first read takes a whole look of the harness clock: the clock moves while
/// it is read. Later reads are instant. Low on memory for its first two reads, calm after.
#[derive(Debug)]
struct SlowFirstRead {
    clock: Arc<tamma_providers::clock::ManualClock>,
    count: std::sync::atomic::AtomicU32,
    told: Mutex<Sender<u32>>,
}

impl LoadSource for SlowFirstRead {
    fn read(&self, volumes: &[(VolumeRole, PathBuf)], _processes: ProcessAsk) -> LoadReading {
        let n = self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if n == 1 {
            self.clock.advance(LOOK);
        }
        let mut r = if n <= 2 { low_memory() } else { calm() };
        r.volumes = volumes
            .iter()
            .map(|(role, _)| (*role, Ok(roomy())))
            .collect();
        let _ = self.told.lock().unwrap().send(n);
        r
    }
}

/// How long a test waits for the gate before it says the gate is stuck. A bound, not a pause:
/// each wait ends at the event it waits for.
const STUCK: Duration = Duration::from_secs(20);

/// #966 delta review: a reading is as old as when it was taken. A read during which the clock
/// moves a whole look is stale at the next look, so the held step reads the machine again
/// (stamped when the read ended, it stayed fresh and the step never looked again).
#[test]
fn a_reading_is_as_old_as_when_it_was_taken() {
    let h = Harness::new();
    let wf = open(&h);
    let (told, reads) = channel();
    wf.set_load_gate(Arc::new(SlowFirstRead {
        clock: h.clock.clone(),
        count: std::sync::atomic::AtomicU32::new(0),
        told: Mutex::new(told),
    }));
    let (ended, done) = channel();
    {
        let wf = wf.clone();
        std::thread::spawn(move || {
            let _ = ended.send(wf.heavy_step(None, HeavyKind::TestRun, || 1));
        });
    }
    assert_eq!(reads.recv_timeout(STUCK).unwrap(), 1);
    wait_for(&h, "held");
    assert_eq!(
        reads.recv_timeout(STUCK).ok(),
        Some(2),
        "the held step never read the machine again"
    );
    // The machine is calm by the next look: the step goes on.
    later(&h, &wf, LOOK);
    assert_eq!(done.recv_timeout(STUCK).unwrap().unwrap(), 1);
}

/// #966 delta review: the clock is the wall clock, and it can be set back. A reading from
/// "after" now is stale, not fresh for as long as the clock takes to catch up, and the step's
/// wait is not stretched by the time the clock went back.
#[test]
fn a_clock_set_back_neither_freezes_the_reading_nor_stretches_the_wait() {
    let h = Harness::new();
    let wf = open(&h);
    let machine = Machine::new(low_memory());
    // Memory that cannot be read counts as over, so a read the clock leaves unfinished still
    // holds the step and it waits its time out (the sample flow proceeds on it: #1082).
    gate(
        &wf,
        machine.clone(),
        judge_with(|p| p["on_unknown"]["memory"] = json!("hold")),
    );
    let (ended, done) = channel();
    {
        let wf = wf.clone();
        std::thread::spawn(move || {
            let _ = ended.send(wf.heavy_step(None, HeavyKind::TestRun, || 1));
        });
    }
    wait_for(&h, "held");
    let reads = machine.on_read();
    // The read after the clock goes back is still going when the clock moves on (#1082): the
    // ordering a busy runner can give, made certain here, so the read ends unread.
    let read_held = machine.hang();
    later(&h, &wf, -60_000);
    assert!(
        reads.recv_timeout(STUCK).is_ok(),
        "a reading from after now was taken as fresh"
    );
    // The flow's whole wait from here, not the minute the clock went back on top of it.
    later(&h, &wf, WAIT);
    let ended = done.recv_timeout(STUCK);
    drop(read_held);
    assert!(
        ended.is_ok_and(|r| r.is_ok()),
        "the wait was stretched by the clock going back"
    );
    let out = wait_for(&h, "waited_out");
    assert_eq!(out["over"], json!(["memory"]));
    assert_eq!(out["waitedMs"], json!(WAIT), "{out}");
}

/// #966 delta review: the `load.read` step clamps what its flow asks, as the gate does: a flow
/// naming no volume still reads Tamma's own, and more busy processes than the ceiling get the
/// ceiling.
#[test]
fn the_load_read_step_gets_tammas_own_volume_and_the_ceilings() {
    let over_floor = refused_after(|d| {
        d["stages"][0]["params"]["top_processes"] = json!(CEILINGS.top_processes + 10);
    });
    assert!(
        over_floor.contains("floor") && over_floor.contains("/stages/0/params/top_processes"),
        "{over_floor}"
    );
    let clamped = tamma_workflows::machine::ReadParams {
        top_processes: CEILINGS.top_processes + 10,
        volumes: Vec::new(),
        read_timeout_ms: CEILINGS.read_timeout_ms + 1,
        cpu_window_ms: CEILINGS.cpu_window_ms + 1,
    }
    .clamped();
    assert_eq!(clamped.top_processes, CEILINGS.top_processes);
    assert_eq!(clamped.volumes, vec![VolumeRole::TammaHome]);

    let h = Harness::new();
    let wf = open(&h);
    let mut reading = calm();
    let many = u32::try_from(CEILINGS.top_processes).unwrap() + 10;
    reading.busiest = Ok((0..many).map(|i| busy(STRANGER + 100 + i)).collect());
    gate(
        &wf,
        Machine::new(reading),
        flows_with(|s| {
            s[0]["params"]["volumes"] = json!([]);
            s[0]["params"]["top_processes"] = json!(CEILINGS.top_processes);
        }),
    );
    let run = check(&wf, "status-request");
    let read = &run["outputs"]["read"];
    assert_eq!(
        read["applied"]["top_processes"], CEILINGS.top_processes,
        "{read}"
    );
    assert_eq!(
        read["busiest"].as_array().map(Vec::len),
        Some(CEILINGS.top_processes),
        "{read}"
    );
    let roles: Vec<&Value> = read["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["role"])
        .collect();
    assert!(roles.contains(&&json!("tamma_home")), "{read}");
}
