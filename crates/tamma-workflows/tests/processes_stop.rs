//! `project.processes.stop`: the shared flow stops only processes Tamma recorded for the
//! project, matched by their id, start time and boot, after the run that started them has
//! ended. Each stop is an intent event before any signal and an outcome event after, carrying
//! the flow's id and version, never a process id.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use common::{sample_stop as sample, Harness};
use serde_json::{json, Value};
use tamma_core::long_lived::{recording, started, RecordSink, Recorded, Spawned};
use tamma_workflows::processes::{
    ProcessControl, ProcessKind, ProcessOwner, Seen, Signal, Target, AGED_OUT_EVENT, CEILINGS,
    CLOSED_EVENT, NOT_RECORDED_EVENT, RECORDED_EVENT, REPORT_EVENT, STOPPED_EVENT, STOPPING_EVENT,
    STOP_FLOW,
};
use tamma_workflows::shared_flows::{load, primitive, UNAVAILABLE_EVENT};
use tamma_workflows::Workflows;

type Hook = Box<dyn FnMut(u32) + Send>;

/// A scripted OS: what each process id is now, and every signal sent. Every scripted process
/// ends when asked.
#[derive(Default)]
struct Os {
    seen: Mutex<std::collections::HashMap<u32, Seen>>,
    sent: Mutex<Vec<(Target, Signal)>>,
    /// Runs when a `TERM` is sent, with the process id.
    on_term: Mutex<Option<Hook>>,
    /// Runs each time a process is looked at, with its id, before the answer is read.
    on_seen: Mutex<Option<Hook>>,
    /// The OS gives no boot id.
    no_boot: std::sync::atomic::AtomicBool,
    /// Processes go on after a `TERM`.
    ignores_term: std::sync::atomic::AtomicBool,
    /// Told when a wait starts.
    wait_entered: Mutex<Option<mpsc::Sender<()>>>,
    /// A wait goes on until this says so (or a minute has passed: then `wait_timed_out`).
    wait_release: Mutex<Option<mpsc::Receiver<()>>>,
    wait_timed_out: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Os {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Os").finish_non_exhaustive()
    }
}

impl Os {
    fn with(entries: &[(u32, Seen)]) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(entries.iter().copied().collect()),
            ..Self::default()
        })
    }
    fn sent(&self) -> Vec<(Target, Signal)> {
        self.sent.lock().unwrap().clone()
    }
}

/// The session every scripted process is in.
const SESSION: u32 = 1;

impl ProcessControl for Os {
    fn seen(&self, pid: u32) -> Seen {
        if let Some(hook) = self.on_seen.lock().unwrap().as_mut() {
            hook(pid);
        }
        self.seen
            .lock()
            .unwrap()
            .get(&pid)
            .copied()
            .unwrap_or(Seen::Gone)
    }
    fn group_of(&self, pid: u32) -> Option<u32> {
        Some(pid)
    }
    fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()> {
        if self.seen(target.pid) != Seen::Alive(start) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.sent.lock().unwrap().push((target, signal));
        if signal == Signal::Term {
            if let Some(hook) = self.on_term.lock().unwrap().as_mut() {
                hook(target.pid);
            }
        }
        if !(signal == Signal::Term && self.ignores_term.load(std::sync::atomic::Ordering::SeqCst))
        {
            self.seen.lock().unwrap().insert(target.pid, Seen::Gone);
        }
        Ok(())
    }
    fn wait_gone(&self, pid: u32, start: u64, _within: Duration) -> bool {
        if let Some(entered) = self.wait_entered.lock().unwrap().take() {
            entered.send(()).unwrap();
        }
        let release = self.wait_release.lock().unwrap().take();
        if let Some(release) = release {
            if release.recv_timeout(Duration::from_secs(60)).is_err() {
                self.wait_timed_out
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.seen(pid).gone_for(start)
    }
    fn boot_id(&self) -> Option<String> {
        (!self.no_boot.load(std::sync::atomic::Ordering::SeqCst)).then(|| "boot-1".into())
    }
    /// Every scripted process leads a group of its own, with no other member.
    fn group_alive(&self, group: u32) -> Option<bool> {
        Some(matches!(self.seen(group), Seen::Alive(_)))
    }
    fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()> {
        match self.seen(group) {
            Seen::Alive(start) => self.signal(
                Target {
                    pid: group,
                    group: true,
                },
                start,
                signal,
            ),
            _ => Err(std::io::ErrorKind::NotFound.into()),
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

fn open(h: &Harness) -> Workflows {
    let wf = h.open();
    wf.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
    let root = h.base.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf
}

/// Records what a run of `project` starts, as the engine's own recorder would for a run row.
struct ForRun {
    wf: Workflows,
    project: String,
    run: String,
}

impl RecordSink for ForRun {
    fn record(&self, spawned: &Spawned) -> Option<Box<dyn std::any::Any + Send>> {
        self.wf
            .record_process(
                ProcessOwner {
                    project_id: &self.project,
                    workflow_id: &self.run,
                    thread_id: None,
                },
                spawned,
            )
            .unwrap()
            .map(|held| Box::new(held) as Box<dyn std::any::Any + Send>)
    }
}

/// Starts `pid` for run `run` of `project` through the choke point; the hold on its record.
fn record(wf: &Workflows, project: &str, run: &str, kind: ProcessKind, pid: u32) -> Recorded {
    let sink = Arc::new(ForRun {
        wf: wf.clone(),
        project: project.into(),
        run: run.into(),
    });
    recording(sink, || started(kind, pid, true))
}

fn last_record_id(h: &Harness) -> i64 {
    h.events_of(RECORDED_EVENT).last().unwrap()["recordId"]
        .as_i64()
        .unwrap()
}

/// Records a process for `project` as a run that ended without closing it (a crash): the
/// record stays open.
fn left_behind(h: &Harness, wf: &Workflows, project: &str, pid: u32) -> i64 {
    let held = record(wf, project, "run-gone", ProcessKind::Preview, pid);
    assert!(held.is_recorded());
    std::mem::forget(held);
    last_record_id(h)
}

fn stop(wf: &Workflows, trigger: &str) -> Value {
    wf.shared_flow_run(
        json!({"flow_id": STOP_FLOW, "project_id": "proj", "trigger": trigger, "wait": true}),
        "local:test",
    )
    .unwrap()
}

/// Waits for every stop run to settle: a stop that a run's end or a start began runs on a
/// thread of its own, and a drive of a run another thread drives waits for that one. Looks
/// again until no stop run is going (a run's end may start another).
fn settle_stops(h: &Harness, wf: &Workflows) {
    // A stop run that never settles fails the test instead of hanging it. Looked at between
    // drives only: a drive that blocks inside the loop is not bounded by it (enough for a
    // test helper).
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "stop runs did not settle"
        );
        let going: Vec<String> = db(h)
            .prepare(
                "SELECT workflow_id FROM workflows
                 WHERE definition_id = ?1 AND status IN ('running', 'pending')",
            )
            .unwrap()
            .query_map([STOP_FLOW], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        if going.is_empty() {
            return;
        }
        for id in going {
            wf.drive(&id).unwrap();
        }
    }
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap()
}

fn row_end(h: &Harness, id: i64) -> Option<String> {
    db(h)
        .query_row(
            "SELECT end_reason FROM recorded_processes WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_process_a_run_left_behind_is_stopped_and_each_stop_is_an_event() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);

    let out = stop(&wf, "person-request");
    assert_eq!(out["status"], "completed", "{out}");
    let group = Target {
        pid: 4242,
        group: true,
    };
    // Asked first; it ended, so no kill.
    assert_eq!(os.sent(), [(group, Signal::Term)]);
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));

    let intent = h.events_of(STOPPING_EVENT);
    assert_eq!(intent.len(), 1);
    assert_eq!(intent[0]["recordId"], id);
    assert_eq!(intent[0]["group"], true);
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1);
    let e = &stopped[0];
    assert_eq!(e["flowId"], STOP_FLOW);
    assert_eq!(e["flowVersion"], "1.0.0");
    assert_eq!(e["trigger"], "person-request");
    assert_eq!(e["recordId"], id);
    assert_eq!(e["kind"], "preview");
    assert_eq!(e["outcome"], "stopped");
    // Never a process id.
    for e in intent
        .iter()
        .chain(&stopped)
        .chain(&h.events_of(RECORDED_EVENT))
    {
        assert!(!e.to_string().contains("4242"), "{e}");
    }
    let report = h.events_of(REPORT_EVENT);
    assert_eq!(report.len(), 1);
    assert_eq!(report[0]["outcome"], "stopped");
    assert_eq!(report[0]["counts"]["stopped"], 1);
}

#[test]
fn the_intent_is_written_before_the_signal() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    let path = h.config().dir.join("workflows.sqlite");
    let delivered = h.events.clone();
    let seen_first = Arc::new(Mutex::new(None));
    let saw = seen_first.clone();
    *os.on_term.lock().unwrap() = Some(Box::new(move |_| {
        // Committed before any signal: in the outbox, or already delivered from it.
        let queued: i64 = rusqlite::Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE event_type = ?1",
                [STOPPING_EVENT],
                |r| r.get(0),
            )
            .unwrap();
        let sent = delivered
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == STOPPING_EVENT)
            .count();
        *saw.lock().unwrap() = Some(queued > 0 || sent > 0);
    }));
    wf.set_process_control(os.clone());
    left_behind(&h, &wf, "proj", 4242);
    stop(&wf, "person-request");
    assert_eq!(*seen_first.lock().unwrap(), Some(true));
}

#[test]
fn a_record_and_its_close_are_events() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_process_control(Os::with(&[(4242, Seen::Alive(111))]));
    let held = record(&wf, "proj", "run-1", ProcessKind::Browser, 4242);
    let recorded = h.events_of(RECORDED_EVENT);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["kind"], "browser");
    assert_eq!(recorded[0]["workflowId"], "run-1");
    let id = last_record_id(&h);
    assert!(h.events_of(CLOSED_EVENT).is_empty());
    // The guard ended the program and dropped its record.
    drop(held);
    let closed = h.events_of(CLOSED_EVENT);
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["recordId"], id);
    assert_eq!(closed[0]["end"], "exited");
    assert_eq!(row_end(&h, id).as_deref(), Some("exited"));
}

#[test]
fn a_reused_process_id_is_never_signalled() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    // The recorded process is gone; another one now has its id.
    os.seen.lock().unwrap().insert(4242, Seen::Alive(999));

    stop(&wf, "person-request");
    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert!(h.events_of(STOPPING_EVENT).is_empty());
    assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "reused");
    // The record is closed: the process it named is gone.
    assert_eq!(row_end(&h, id).as_deref(), Some("reused"));
    assert_eq!(h.events_of(REPORT_EVENT)[0]["outcome"], "nothing");
}

#[test]
fn another_projects_processes_are_never_touched() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "other", 4242);

    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(row_end(&h, id), None);
}

#[test]
fn nothing_is_recorded_without_a_start_time_or_a_run_or_for_the_daemon() {
    let h = Harness::new();
    let wf = open(&h);
    let me = std::process::id();
    wf.set_process_control(Os::with(&[
        (4242, Seen::Unknown),
        (me, Seen::Alive(1)),
        (1, Seen::Alive(1)),
        (4343, Seen::Alive(1)),
    ]));
    for pid in [4242, me, 1] {
        assert!(!record(&wf, "proj", "run", ProcessKind::Preview, pid).is_recorded());
    }
    // Outside a run nothing records it.
    assert!(!started(ProcessKind::Preview, 4343, true).is_recorded());
    // A run the engine does not know records nothing.
    let unknown = recording(wf.run_recorder("no-such-run"), || {
        started(ProcessKind::Preview, 4343, true)
    });
    assert!(!unknown.is_recorded());
    assert!(h.events_of(RECORDED_EVENT).is_empty());
}

#[test]
fn without_a_boot_id_nothing_is_recorded_and_that_is_said() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    os.no_boot.store(true, std::sync::atomic::Ordering::SeqCst);
    wf.set_process_control(os);
    assert!(!record(&wf, "proj", "run-1", ProcessKind::Preview, 4242).is_recorded());
    assert!(h.events_of(RECORDED_EVENT).is_empty());
    let skipped = h.events_of(NOT_RECORDED_EVENT);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["reason"], "boot_unknown");
    assert_eq!(skipped[0]["workflowId"], "run-1");
    assert_eq!(skipped[0]["kind"], "preview");
    assert!(!skipped[0].to_string().contains("4242"), "{}", skipped[0]);
}

#[test]
fn a_closed_record_is_not_stopped_again() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    // The guard ended the process and dropped its record.
    drop(record(&wf, "proj", "run", ProcessKind::Preview, 4242));
    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert_eq!(h.events_of(REPORT_EVENT)[0]["listed"], 0);
}

fn run_with(wf: &Workflows, def: &Value) -> Value {
    let text = def.to_string();
    let flows = load(&[(STOP_FLOW, text.as_str())]);
    assert!(flows.broken.is_empty(), "{:?}", flows.broken);
    let out = wf
        .shared_flow_run_in(
            &flows,
            json!({"flow_id": STOP_FLOW, "project_id": "proj", "trigger": "person-request", "wait": true}),
            "local:test",
        )
        .unwrap();
    common::status(wf, out["workflow_id"].as_str().unwrap())
}

#[test]
fn a_flow_asking_for_more_than_the_ceilings_is_refused_and_clamped_at_runtime() {
    let mut def = sample();
    def["stages"][0]["params"]["max_processes"] = json!(100_000);
    def["stages"][1]["params"]["grace_ms"] = json!(3_600_000);
    def["stages"][1]["params"]["kill_confirm_ms"] = json!(3_600_000);
    def["stages"][1]["params"]["unverifiable_max_age_ms"] = json!(u64::MAX);
    let loaded = load(&[(STOP_FLOW, &def.to_string())]);
    assert!(loaded.flow(STOP_FLOW).is_none());
    let why = &loaded.broken(STOP_FLOW).unwrap().reason;
    assert!(why.contains("floor"), "{why}");
    // Defense in depth: the runtime parameter types still clamp to the ceilings.
    let list = tamma_workflows::processes::ListParams {
        kinds: vec![ProcessKind::Preview],
        max_processes: 100_000,
        kept_by_thread: Vec::new(),
    }
    .clamped();
    assert_eq!(list.max_processes, CEILINGS.max_processes);
    let stop = tamma_workflows::processes::StopParams {
        grace_ms: 3_600_000,
        kill_after_grace: true,
        kill_confirm_ms: 3_600_000,
        unverifiable_max_age_ms: u64::MAX,
        max_passes: 99,
        total_wait_ms: u64::MAX,
    }
    .clamped();
    assert_eq!(stop.grace_ms, CEILINGS.grace_ms);
    assert_eq!(stop.kill_confirm_ms, CEILINGS.kill_confirm_ms);
    assert_eq!(
        stop.unverifiable_max_age_ms,
        CEILINGS.unverifiable_max_age_ms
    );
    assert_eq!(stop.max_passes, CEILINGS.passes);
    assert_eq!(stop.total_wait_ms, CEILINGS.total_stop_ms);
}

#[test]
fn a_flow_asking_for_no_grace_is_refused_and_clamped_at_runtime() {
    let mut def = sample();
    def["stages"][1]["params"]["grace_ms"] = json!(0);
    let loaded = load(&[(STOP_FLOW, &def.to_string())]);
    assert!(loaded.flow(STOP_FLOW).is_none());
    let why = &loaded.broken(STOP_FLOW).unwrap().reason;
    assert!(why.contains("/stages/1/params/grace_ms"), "{why}");
    // Defense in depth: runtime clamping still keeps at least MIN_GRACE_MS.
    let stop = tamma_workflows::processes::StopParams {
        grace_ms: 0,
        kill_after_grace: true,
        kill_confirm_ms: 0,
        unverifiable_max_age_ms: 0,
        max_passes: 0,
        total_wait_ms: 0,
    }
    .clamped();
    assert_eq!(stop.grace_ms, tamma_workflows::processes::MIN_GRACE_MS);
    assert_eq!(
        stop.unverifiable_max_age_ms,
        tamma_workflows::processes::MIN_UNVERIFIABLE_AGE_MS
    );
    assert_eq!(stop.max_passes, 1);
    assert_eq!(stop.total_wait_ms, tamma_workflows::processes::MIN_GRACE_MS);
}

/// A discovery run that waits on the person (so it is live), for `proj`.
fn live_run(wf: &Workflows) -> String {
    wf.ask_person_for_tests("effect:project.repos.record");
    let out = wf
        .shared_flow_run(
            json!({"flow_id": common::SAMPLE_SCAN, "project_id": "proj", "trigger": "person-request", "wait": true}),
            "local:test",
        )
        .unwrap();
    let status = out["status"].as_str().unwrap();
    assert!(status == "waiting" || status == "escalated", "{out}");
    out["workflow_id"].as_str().unwrap().to_owned()
}

#[test]
fn a_live_runs_process_is_kept_and_stopped_once_that_run_ends() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let run = live_run(&wf);
    // What the run starts is recorded for it by the engine's own recorder.
    let held = recording(wf.run_recorder(&run), || {
        started(ProcessKind::TestRunner, 4242, true)
    });
    assert!(held.is_recorded());
    std::mem::forget(held);
    let id = last_record_id(&h);

    // The run is live: its process stays.
    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert_eq!(h.events_of(REPORT_EVENT)[0]["keptLive"], 1);

    // The run ends (cancelled) with the process still recorded open: the flow starts by itself.
    wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
        .unwrap();
    settle_stops(&h, &wf);
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0]["trigger"], "run-ended");
    assert_eq!(stopped[0]["ownerWorkflowId"], run.as_str());
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
}

/// A live run's process recorded for it, then the run ended (its row says so).
fn ended_run_with_process(h: &Harness, wf: &Workflows, pid: u32) -> (String, i64) {
    let run = live_run(wf);
    std::mem::forget(recording(wf.run_recorder(&run), || {
        started(ProcessKind::Preview, pid, true)
    }));
    let id = last_record_id(h);
    set_status(h, &run, "cancelled");
    (run, id)
}

fn set_status(h: &Harness, run: &str, status: &str) {
    db(h)
        .execute(
            "UPDATE workflows SET status = ?2 WHERE workflow_id = ?1",
            [run, status],
        )
        .unwrap();
}

/// #965 review: the list picked a record of an ended run; the run comes back (a retry, a
/// resume) before the stop step runs, here while the stop waits on the person. Read again with
/// the record, its run is live: its process is kept, nothing is sent.
#[test]
fn a_run_that_comes_back_between_the_list_and_the_stop_keeps_its_process() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let (run, id) = ended_run_with_process(&h, &wf, 4242);
    wf.ask_person_for_tests("effect:process.stop.recorded");
    let out = stop(&wf, "person-request");
    let stop_run = out["workflow_id"].as_str().unwrap().to_owned();
    assert_ne!(out["status"], "completed", "{out}");

    set_status(&h, &run, "running");
    let task = common::pending_task(&wf, &stop_run);
    common::respond(&wf, &task, "accept", json!({}));
    settle_stops(&h, &wf);

    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert_eq!(row_end(&h, id), None);
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0]["outcome"], "kept_live");
    let report = &h.events_of(REPORT_EVENT)[0];
    assert_eq!(report["counts"]["kept_live"], 1, "{report}");
    assert_eq!(report["keptLive"], 1, "{report}");
    assert_eq!(report["outcome"], "nothing", "{report}");
}

/// #965 review: the run comes back while the flow waits after the `TERM`: no kill follows.
#[test]
fn a_run_that_comes_back_during_the_wait_is_not_killed() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    os.ignores_term
        .store(true, std::sync::atomic::Ordering::SeqCst);
    wf.set_process_control(os.clone());
    let (run, id) = ended_run_with_process(&h, &wf, 4242);
    let path = h.config().dir.join("workflows.sqlite");
    *os.on_term.lock().unwrap() = Some(Box::new(move |_| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
                [&run],
            )
            .unwrap();
    }));

    stop(&wf, "person-request");
    assert_eq!(
        os.sent(),
        [(
            Target {
                pid: 4242,
                group: true
            },
            Signal::Term
        )]
    );
    assert_eq!(row_end(&h, id), None);
    assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "kept_live");
    assert_eq!(h.events_of(STOPPING_EVENT).len(), 1, "no kill intent");
}

/// #965 review 2: a read of whether the run holds its record that fails counts as held: no
/// kill, and no kill intent.
#[test]
fn a_failed_read_of_the_run_counts_as_live_and_nothing_is_killed() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    os.ignores_term
        .store(true, std::sync::atomic::Ordering::SeqCst);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    let path = h.config().dir.join("workflows.sqlite");
    *os.on_term.lock().unwrap() = Some(Box::new(move |_| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("DROP TABLE dev_runs;")
            .unwrap();
    }));
    let mut once = sample();
    once["stages"][1]["params"]["max_passes"] = json!(1);

    run_with(&wf, &once);
    assert_eq!(os.sent().len(), 1, "{:?}", os.sent());
    assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "kept_live");
    assert_eq!(h.events_of(STOPPING_EVENT).len(), 1, "no kill intent");
    assert_eq!(row_end(&h, id), None);
}

/// #965 review 2: a record a later pass finds held by its run counts once, beside the ones
/// the list found held.
#[test]
fn kept_records_of_every_pass_count_once() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[
        (4242, Seen::Alive(111)),
        (5353, Seen::Alive(222)),
        (6464, Seen::Alive(333)),
    ]);
    wf.set_process_control(os.clone());
    let live = live_run(&wf);
    std::mem::forget(recording(wf.run_recorder(&live), || {
        started(ProcessKind::Preview, 5353, true)
    }));
    left_behind(&h, &wf, "proj", 4242);
    // While the left process is asked to stop, the live run starts another one.
    let (during, run) = (wf.clone(), live.clone());
    *os.on_term.lock().unwrap() = Some(Box::new(move |pid| {
        if pid == 4242 {
            std::mem::forget(recording(during.run_recorder(&run), || {
                started(ProcessKind::Preview, 6464, true)
            }));
        }
    }));

    stop(&wf, "person-request");
    let report = &h.events_of(REPORT_EVENT)[0];
    assert_eq!(report["keptLive"], 2, "{report}");
}

/// #965 review 3: a record kept at the list, picked by a later pass once its run ended, then
/// kept again because the run came back before its `TERM`, counts once.
#[test]
fn a_record_kept_then_picked_then_kept_again_counts_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111)), (5353, Seen::Alive(222))]);
    wf.set_process_control(os.clone());
    let live = live_run(&wf);
    std::mem::forget(recording(wf.run_recorder(&live), || {
        started(ProcessKind::Preview, 5353, true)
    }));
    left_behind(&h, &wf, "proj", 4242);
    let armed = Arc::new(AtomicBool::new(false));
    // The live run ends while the left process is asked to stop...
    let (path, run, arm) = (
        h.config().dir.join("workflows.sqlite"),
        live.clone(),
        armed.clone(),
    );
    *os.on_term.lock().unwrap() = Some(Box::new(move |pid| {
        if pid == 4242 {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute(
                    "UPDATE workflows SET status = 'completed' WHERE workflow_id = ?1",
                    [&run],
                )
                .unwrap();
            arm.store(true, Ordering::SeqCst);
        }
    }));
    // ...and comes back once the next pass picked its process, before its `TERM`.
    let (path, run) = (h.config().dir.join("workflows.sqlite"), live.clone());
    *os.on_seen.lock().unwrap() = Some(Box::new(move |pid| {
        if pid == 5353 && armed.swap(false, Ordering::SeqCst) {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute(
                    "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
                    [&run],
                )
                .unwrap();
        }
    }));

    stop(&wf, "person-request");
    // Only the left process was asked; it leads the group Tamma made for it.
    let left = Target {
        pid: 4242,
        group: true,
    };
    assert_eq!(os.sent(), [(left, Signal::Term)]);
    let report = &h.events_of(REPORT_EVENT)[0];
    assert_eq!(report["keptLive"], 1, "{report}");
}

/// #965 review 3: the run read fails between the list and the `TERM` (here at the look at the
/// process the check before the stop makes). The run counts as live: nothing is sent, and no
/// `STOPPING` says otherwise. The code before review 2 sent the `TERM`.
#[test]
fn a_run_read_that_fails_before_the_term_sends_nothing() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    let path = h.config().dir.join("workflows.sqlite");
    let mut armed = true;
    *os.on_seen.lock().unwrap() = Some(Box::new(move |_| {
        if std::mem::take(&mut armed) {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch("DROP TABLE dev_runs;")
                .unwrap();
        }
    }));
    let mut once = sample();
    once["stages"][1]["params"]["max_passes"] = json!(1);

    run_with(&wf, &once);
    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "kept_live");
    assert!(h.events_of(STOPPING_EVENT).is_empty());
    assert_eq!(row_end(&h, id), None);
}

/// The ids of every run of the stop flow, oldest first.
fn stop_runs(h: &Harness) -> Vec<String> {
    db(h)
        .prepare("SELECT workflow_id FROM workflows WHERE definition_id = ?1 ORDER BY rowid")
        .unwrap()
        .query_map([STOP_FLOW], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// #965 review 3: when no thread can be started to drive a stop run, the run is failed and the
/// start sweep's mark cleared, so a later trigger starts a run of its own rather than joining
/// one nobody drives.
#[test]
fn a_stop_run_no_thread_can_drive_is_failed_and_not_joined() {
    let (h, _repo) = Harness::new().with_git();
    let before = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    before.set_process_control(os.clone());
    let id = left_behind(&h, &before, "proj", 4242);
    drop(before);

    let after = open(&h);
    after.set_process_control(os.clone());
    let cannot_start = |_: Box<dyn FnOnce() + Send>| -> std::io::Result<()> {
        Err(std::io::ErrorKind::WouldBlock.into())
    };
    after.set_stop_spawner_for_tests(Some(Arc::new(cannot_start)));
    after.ask_person_for_tests("effect:project.repos.record");
    after.recover().unwrap();
    let runs = stop_runs(&h);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(common::status(&after, &runs[0])["status"], "failed");
    assert!(!after.start_sweep_marked_for_tests("proj"));
    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert_eq!(row_end(&h, id), None);

    after.set_stop_spawner_for_tests(None);
    // `run-gone` has no run row, so its drive fails; the run counts as ended and its end
    // starts the stop.
    after.drive("run-gone").unwrap_err();
    settle_stops(&h, &after);
    assert_eq!(
        stop_runs(&h).len(),
        2,
        "a run of its own, not the failed one"
    );
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
}

/// #965 review 3: a record keeps the session its process was in, which the group-by-id path
/// checks every running process of the group against.
#[test]
fn a_record_keeps_the_session_its_process_was_in() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    let session: Option<i64> = db(&h)
        .query_row(
            "SELECT session_id FROM recorded_processes WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(session, Some(i64::from(SESSION)));
}

/// #965 review: with no host driver, the stop a run's end starts runs on a thread of its own.
/// The call that ended the run returns while the stop still waits for its process.
#[test]
fn a_call_that_ends_a_run_returns_before_the_stop_has_waited() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    let (entered, waiting) = mpsc::channel();
    let (release, held) = mpsc::channel();
    *os.wait_entered.lock().unwrap() = Some(entered);
    *os.wait_release.lock().unwrap() = Some(held);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);

    // `run-gone` has no run row: the drive fails, the run counts as ended, the stop starts.
    assert!(wf.drive("run-gone").is_err());
    // Back while the stop has not finished its wait: the stop waits elsewhere.
    release.send(()).unwrap();
    waiting.recv_timeout(Duration::from_secs(60)).unwrap();
    settle_stops(&h, &wf);
    assert!(
        !os.wait_timed_out.load(std::sync::atomic::Ordering::SeqCst),
        "the call waited for the stop"
    );
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
}

#[test]
fn a_run_that_ends_while_the_flow_stops_is_picked_up_by_the_same_run() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111)), (5353, Seen::Alive(222))]);
    wf.set_process_control(os.clone());
    let live = live_run(&wf);
    let held = recording(wf.run_recorder(&live), || {
        started(ProcessKind::Preview, 5353, true)
    });
    std::mem::forget(held);
    let kept = last_record_id(&h);
    let gone = left_behind(&h, &wf, "proj", 4242);
    // While the flow asks the left process to stop, the live run ends: its run-ended trigger
    // would join this run of the flow, after its list.
    let path = h.config().dir.join("workflows.sqlite");
    let ended = live.clone();
    *os.on_term.lock().unwrap() = Some(Box::new(move |pid| {
        if pid == 4242 {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute(
                    "UPDATE workflows SET status = 'cancelled' WHERE workflow_id = ?1",
                    [&ended],
                )
                .unwrap();
        }
    }));

    stop(&wf, "person-request");
    assert_eq!(row_end(&h, gone).as_deref(), Some("stopped"));
    assert_eq!(row_end(&h, kept).as_deref(), Some("stopped"));
    let report = &h.events_of(REPORT_EVENT)[0];
    assert_eq!(report["passes"], 2, "{report}");
    assert_eq!(report["counts"]["stopped"], 2, "{report}");
}

/// Runs end while a stop run that lists only once goes on: their triggers join it after its
/// list, so one follow-up run (one, however many triggers) picks their processes up.
#[test]
fn triggers_that_join_a_stop_run_get_one_follow_up_once_it_ends() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let kicked = Arc::new(Mutex::new(Vec::new()));
    let log = kicked.clone();
    wf.set_kicker(Arc::new(move |id| log.lock().unwrap().push(id)));
    let os = Os::with(&[(4242, Seen::Alive(111)), (5353, Seen::Alive(222))]);
    wf.set_process_control(os.clone());
    let live = live_run(&wf);
    std::mem::forget(recording(wf.run_recorder(&live), || {
        started(ProcessKind::Preview, 5353, true)
    }));
    let kept = last_record_id(&h);
    let gone = left_behind(&h, &wf, "proj", 4242);
    let (ending, run) = (wf.clone(), live.clone());
    *os.on_term.lock().unwrap() = Some(Box::new(move |pid| {
        if pid == 4242 {
            ending
                .workflow_cancel(json!({"workflow_id": run}), "local:test")
                .unwrap();
            // A second run's end, with no run row: its drive fails and still triggers.
            ending.drive("run-gone").unwrap_err();
        }
    }));
    let mut once = sample();
    once["stages"][1]["params"]["max_passes"] = json!(1);
    kicked.lock().unwrap().clear();

    let first = run_with(&wf, &once);
    assert_eq!(row_end(&h, gone).as_deref(), Some("stopped"));
    assert_eq!(row_end(&h, kept), None, "ended after this run's only list");

    // Every stop run kicked, but the first one, which its own start kicked too.
    let follow_ups = || -> Vec<String> {
        let kicked = kicked.lock().unwrap().clone();
        kicked
            .into_iter()
            .filter(|id| first["workflow_id"] != id.as_str())
            .filter(|id| common::status(&wf, id)["definition_id"] == STOP_FLOW)
            .collect()
    };
    let follow_up = follow_ups();
    assert_eq!(follow_up.len(), 1, "{follow_up:?}");
    wf.drive(&follow_up[0]).unwrap();
    assert_eq!(row_end(&h, kept).as_deref(), Some("stopped"));
    let triggers: Vec<Value> = h
        .events_of(REPORT_EVENT)
        .iter()
        .map(|e| e["trigger"].clone())
        .collect();
    assert_eq!(triggers, ["person-request", "run-ended"]);
    assert_eq!(follow_ups(), follow_up, "the follow-up starts no other");
}

#[test]
fn a_drive_that_fails_still_stops_what_its_ended_run_left() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    // `run-gone` has no run row: the drive fails reading it.
    assert!(wf.drive("run-gone").is_err());
    settle_stops(&h, &wf);
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0]["trigger"], "run-ended");
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
    assert_eq!(os.sent()[0].1, Signal::Term);
}

/// A debug or coding run driven in the call that kicked it is followed by the stop like any
/// other drive, whatever its id looks like.
#[test]
fn a_kicked_debug_run_that_ended_has_its_leftovers_stopped() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    db(&h)
        .execute(
            "INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,project_id,thread_id,
                wire_thread_id,origin,status,phase,stage,waiting_for,started_at_ms,updated_at_ms)
             VALUES ('ended-debug','debug','adl.debug','local','work','proj','t','wire',
                'chat','cancelled','step','intake','none',0,0)",
            [],
        )
        .unwrap();
    db(&h)
        .execute(
            "INSERT INTO dev_run_data(run_id,request) VALUES ('ended-debug','Totals are off')",
            [],
        )
        .unwrap();
    std::mem::forget(record(
        &wf,
        "proj",
        "ended-debug",
        ProcessKind::Preview,
        4242,
    ));
    let id = last_record_id(&h);
    wf.devrun_kick("ended-debug");
    settle_stops(&h, &wf);
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
    assert_eq!(h.events_of(REPORT_EVENT).len(), 1);
}

/// A restart loses the follow-ups that waited, and no later run may end in the project: the
/// next start stops what ended runs left, once per project. What the earlier instance started
/// for a run still waiting is a leftover too: no process of the old daemon belongs to a live
/// turn after a restart.
#[test]
fn a_start_stops_what_ended_runs_left_before_it_once_per_project() {
    let (h, _repo) = Harness::new().with_git();
    let before = open(&h);
    let pids = [4242, 4343, 5353, 6464];
    let os = Os::with(&pids.map(|pid| (pid, Seen::Alive(111))));
    before.set_process_control(os.clone());
    let left = [
        left_behind(&h, &before, "one", 4242),
        left_behind(&h, &before, "one", 4343),
        left_behind(&h, &before, "two", 5353),
    ];
    let live = live_run(&before);
    std::mem::forget(recording(before.run_recorder(&live), || {
        started(ProcessKind::Preview, 6464, true)
    }));
    let kept = last_record_id(&h);
    drop(before);
    assert!(os.sent().is_empty());

    let after = open(&h);
    after.set_process_control(os.clone());
    // The live run still waits on the person after the restart (the hook is not stored).
    after.ask_person_for_tests("effect:project.repos.record");
    after.recover().unwrap();
    settle_stops(&h, &after);
    for id in left {
        assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
    }
    assert_eq!(row_end(&h, kept).as_deref(), Some("stopped"));
    // Each project's stop runs on its own, so their reports come in any order: once each.
    let mut runs: Vec<(String, String)> = h
        .events_of(REPORT_EVENT)
        .iter()
        .map(|e| {
            (
                e["projectId"].as_str().unwrap_or_default().to_owned(),
                e["trigger"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    runs.sort();
    let runs: Vec<(Value, Value)> = runs
        .into_iter()
        .map(|(p, t)| (json!(p), json!(t)))
        .collect();
    assert_eq!(
        runs,
        [
            (json!("one"), json!("run-ended")),
            (json!("proj"), json!("run-ended")),
            (json!("two"), json!("run-ended"))
        ]
    );
    // The next start finds nothing left.
    let again = open(&h);
    again.set_process_control(os);
    again.ask_person_for_tests("effect:project.repos.record");
    again.recover().unwrap();
    settle_stops(&h, &again);
    assert_eq!(h.events_of(REPORT_EVENT).len(), 3);
}

/// #965 review, item 4: after a restart no process of the old daemon belongs to a live turn.
/// At start, a record an earlier instance made is a leftover whatever its run's row says, and
/// stopped under the same identity checks.
#[test]
fn a_start_stops_what_an_earlier_instance_left_even_for_a_run_that_says_running() {
    let (h, _repo) = Harness::new().with_git();
    let before = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    before.set_process_control(os.clone());
    let run = live_run(&before);
    std::mem::forget(recording(before.run_recorder(&run), || {
        started(ProcessKind::Preview, 4242, true)
    }));
    let id = last_record_id(&h);
    drop(before);
    set_status(&h, &run, "running");

    let after = open(&h);
    after.set_process_control(os.clone());
    after.ask_person_for_tests("effect:project.repos.record");
    after.recover().unwrap();
    settle_stops(&h, &after);
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
    assert_eq!(os.sent().len(), 1, "{:?}", os.sent());
}

/// Records this instance made for a live run are kept at its start, and a second `Workflows`
/// on the same file (a CLI, the tray, a test) never takes them for leftovers when it lists or
/// stops.
#[test]
fn this_instances_records_of_a_live_run_are_kept_at_start_and_by_a_second_opener() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let run = live_run(&wf);
    std::mem::forget(recording(wf.run_recorder(&run), || {
        started(ProcessKind::Preview, 4242, true)
    }));
    let id = last_record_id(&h);
    wf.recover().unwrap();
    settle_stops(&h, &wf);
    assert_eq!(row_end(&h, id), None);

    let second = open(&h);
    second.set_process_control(os.clone());
    stop(&second, "person-request");
    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert_eq!(row_end(&h, id), None);
    let report = h.events_of(REPORT_EVENT);
    assert_eq!(report.last().unwrap()["keptLive"], 1, "{report:?}");
}

/// A start sweep that starts no run (here the project's folder is not there, so the start is
/// skipped) leaves no mark: a later run-end stop of the project goes by the run alone, and a
/// live run of another opener of the same file keeps its process.
#[test]
fn a_start_sweep_that_starts_no_run_leaves_no_mark_behind() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (h, _repo) = Harness::new().with_git();
    let daemon = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111)), (5353, Seen::Alive(222))]);
    daemon.set_process_control(os.clone());
    let no_folder = Arc::new(AtomicBool::new(true));
    let root = h.base.join("shop");
    let gone = no_folder.clone();
    daemon.set_registered_project_folder(Arc::new(move |_| {
        Ok((!gone.load(Ordering::SeqCst)).then(|| root.clone()))
    }));
    let second = open(&h);
    second.set_process_control(os.clone());
    let run = live_run(&second);
    std::mem::forget(recording(second.run_recorder(&run), || {
        started(ProcessKind::Preview, 4242, true)
    }));
    let kept = last_record_id(&h);

    daemon.ask_person_for_tests("effect:project.repos.record");
    daemon.recover().unwrap();
    settle_stops(&h, &daemon);
    assert_eq!(row_end(&h, kept), None, "the sweep's start was skipped");

    no_folder.store(false, Ordering::SeqCst);
    let left = left_behind(&h, &daemon, "proj", 5353);
    daemon.drive("run-gone").unwrap_err();
    settle_stops(&h, &daemon);
    assert_eq!(row_end(&h, left).as_deref(), Some("stopped"));
    assert_eq!(
        row_end(&h, kept),
        None,
        "a live run of another opener keeps its process"
    );
}

/// The first start has no definitions yet: nothing is stopped and that is said. When the host
/// provides the stop flow, what ended runs left is stopped once, also what a run left between
/// the start and then. Definitions without the stop flow do not use that up.
#[test]
fn flows_that_come_after_the_start_stop_what_was_left_once() {
    let (h, _repo) = Harness::new().with_git();
    let before = open(&h);
    let os = Os::with(&[4242, 4343, 5353].map(|pid| (pid, Seen::Alive(111))));
    before.set_process_control(os.clone());
    let at_start = left_behind(&h, &before, "one", 4242);
    drop(before);

    let wf = open(&h);
    wf.set_shared_flows(Default::default());
    wf.set_process_control(os.clone());
    wf.recover().unwrap();
    assert_eq!(h.events_of(UNAVAILABLE_EVENT).len(), 1);
    let after_start = left_behind(&h, &wf, "two", 4343);
    wf.set_shared_flows(Default::default());
    assert!(os.sent().is_empty());
    assert_eq!(row_end(&h, at_start), None);

    let provide = || wf.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
    provide();
    settle_stops(&h, &wf);
    assert_eq!(row_end(&h, at_start).as_deref(), Some("stopped"));
    assert_eq!(row_end(&h, after_start).as_deref(), Some("stopped"));
    assert_eq!(h.events_of(REPORT_EVENT).len(), 2);

    // An update of the definitions later is not a start.
    let later = left_behind(&h, &wf, "one", 5353);
    provide();
    settle_stops(&h, &wf);
    assert_eq!(row_end(&h, later), None);
    assert_eq!(h.events_of(REPORT_EVENT).len(), 2);
}

/// Providing the flows before any start of Tamma's engine stops nothing: no start owes it.
#[test]
fn providing_flows_without_a_start_stops_nothing() {
    let h = Harness::new();
    let before = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    before.set_process_control(os.clone());
    let id = left_behind(&h, &before, "proj", 4242);
    before.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
    assert!(os.sent().is_empty());
    assert_eq!(row_end(&h, id), None);
}

/// With no stop flow provided, a run that leaves processes stops nothing, and an event says
/// the flow is unavailable; a person's start is answered with the same reason. A run that left
/// nothing says nothing.
#[test]
fn without_a_stop_flow_nothing_is_stopped_and_that_is_said() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(Default::default());
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    wf.drive("run-gone").unwrap_err();
    assert!(h.events_of(UNAVAILABLE_EVENT).is_empty());
    let id = left_behind(&h, &wf, "proj", 4242);
    wf.drive("run-gone").unwrap_err();
    let said = h.events_of(UNAVAILABLE_EVENT);
    assert_eq!(
        said,
        [
            json!({"flowId": STOP_FLOW, "projectId": "proj", "trigger": "run-ended",
                "reason": "flow_unavailable"})
        ]
    );
    let out = stop(&wf, "person-request");
    assert_eq!(out["skipped"], true);
    assert_eq!(out["reason"], "flow_unavailable");
    assert!(os.sent().is_empty());
    assert_eq!(row_end(&h, id), None, "kept for when the flow is there");
}

/// With the stop flow turned off in the flow store, a run that leaves processes stops nothing,
/// and that is said with the reason (`flow_turned_off`): it is never silent.
#[test]
fn with_the_stop_flow_turned_off_nothing_is_stopped_and_that_is_said() {
    let h = Harness::new();
    let wf = open(&h);
    let mut off = common::sample_flows(&[(STOP_FLOW, &sample())]);
    off.turned_off.insert(STOP_FLOW.to_owned());
    wf.set_shared_flows(off);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    wf.drive("run-gone").unwrap_err();
    assert_eq!(
        h.events_of(UNAVAILABLE_EVENT),
        [
            json!({"flowId": STOP_FLOW, "projectId": "proj", "trigger": "run-ended",
                "reason": "flow_turned_off"})
        ]
    );
    assert!(os.sent().is_empty());
    assert_eq!(row_end(&h, id), None, "kept for when the flow is on again");
}

/// #1116 review: what a run left while the stop flow was off is stopped once the store turns
/// it on again: one sweep, and no other for flows published after it, even with a record left
/// open that a second sweep would stop. A live run's process is never stopped by that sweep.
#[test]
fn what_a_run_left_while_the_stop_flow_was_off_is_stopped_once_it_is_on() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let os = Os::with(&[
        (4242, Seen::Alive(111)),
        (4343, Seen::Alive(111)),
        (5353, Seen::Alive(111)),
    ]);
    wf.set_process_control(os.clone());
    // A live run of the same project, with a process of its own.
    let live = live_run(&wf);
    let held = recording(wf.run_recorder(&live), || {
        started(ProcessKind::TestRunner, 5353, true)
    });
    assert!(held.is_recorded());
    std::mem::forget(held);
    let live_id = last_record_id(&h);

    let mut off = common::sample_flows(&[(STOP_FLOW, &sample())]);
    off.turned_off.insert(STOP_FLOW.to_owned());
    wf.set_shared_flows(off);
    let id = left_behind(&h, &wf, "proj", 4242);
    wf.drive("run-gone").unwrap_err();
    assert_eq!(row_end(&h, id), None);
    let stop_runs = || -> i64 {
        db(&h)
            .query_row(
                "SELECT COUNT(*) FROM workflows WHERE definition_id = ?1",
                [STOP_FLOW],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(stop_runs(), 0);

    wf.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
    settle_stops(&h, &wf);
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
    assert_eq!(stop_runs(), 1, "one sweep");
    let signalled: Vec<u32> = os.sent().iter().map(|(t, _)| t.pid).collect();
    assert!(signalled.contains(&4242), "{signalled:?}");
    assert!(
        !signalled.contains(&5353),
        "a live run's process: {signalled:?}"
    );
    assert_eq!(row_end(&h, live_id), None, "kept for its live run");

    // Left open with no run ending to stop it: only a sweep would. None comes again.
    let later = left_behind(&h, &wf, "proj", 4343);
    wf.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
    settle_stops(&h, &wf);
    assert_eq!(stop_runs(), 1, "no second sweep");
    assert_eq!(row_end(&h, later), None);
    assert_eq!(row_end(&h, live_id), None);
}

/// First start with no fetched flow index (`flows_not_fetched`) and while the stop flow is still
/// downloading (`flow_downloading`) must both emit `SHARED_FLOW.DEFINITION.UNAVAILABLE` with the
/// actual absent reason — for both the start sweep and a run ending — and keep the stop owed.
#[test]
fn missing_index_and_downloading_stop_flow_emit_unavailable_event_with_actual_reason() {
    use tamma_workflows::shared_flows::{Loaded, DOWNLOADING, NOT_FETCHED};

    for (label, loaded, expected_reason) in [
        (
            "no_index",
            Loaded {
                no_index: true,
                ..Default::default()
            },
            NOT_FETCHED,
        ),
        (
            "downloading",
            Loaded {
                downloading: [STOP_FLOW.to_owned()].into_iter().collect(),
                ..Default::default()
            },
            DOWNLOADING,
        ),
    ] {
        // 1. Start sweep (`recover()`).
        let (h, _repo) = Harness::new().with_git();
        let before = open(&h);
        let os = Os::with(&[(4242, Seen::Alive(111))]);
        before.set_process_control(os.clone());
        let id = left_behind(&h, &before, "proj", 4242);
        drop(before);

        let wf = open(&h);
        wf.set_shared_flows(loaded.clone());
        wf.set_process_control(os.clone());
        wf.recover().unwrap();
        assert_eq!(
            h.events_of(UNAVAILABLE_EVENT),
            [json!({
                "flowId": STOP_FLOW,
                "projectId": "proj",
                "trigger": "run-ended",
                "reason": expected_reason,
            })],
            "start sweep ({label})"
        );
        assert!(os.sent().is_empty(), "start sweep ({label})");
        assert_eq!(row_end(&h, id), None, "start sweep ({label})");

        // Providing the stop flow after start still runs the owed sweep.
        wf.set_shared_flows(common::sample_flows(&[(STOP_FLOW, &sample())]));
        settle_stops(&h, &wf);
        assert_eq!(
            row_end(&h, id).as_deref(),
            Some("stopped"),
            "start sweep settled ({label})"
        );

        // 2. Run ending while the stop flow is absent.
        let h2 = Harness::new();
        let wf2 = open(&h2);
        wf2.set_shared_flows(loaded);
        let os2 = Os::with(&[(4343, Seen::Alive(111))]);
        wf2.set_process_control(os2.clone());
        let id2 = left_behind(&h2, &wf2, "proj", 4343);
        wf2.drive("run-gone").unwrap_err();
        assert_eq!(
            h2.events_of(UNAVAILABLE_EVENT),
            [json!({
                "flowId": STOP_FLOW,
                "projectId": "proj",
                "trigger": "run-ended",
                "reason": expected_reason,
            })],
            "run ending ({label})"
        );
        assert!(os2.sent().is_empty(), "run ending ({label})");
        assert_eq!(row_end(&h2, id2), None, "run ending ({label})");
    }
}

#[test]
fn a_run_that_ends_with_nothing_left_open_starts_no_stop() {
    let (h, _repo) = Harness::new().with_git();
    let wf = open(&h);
    let run = live_run(&wf);
    wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
        .unwrap();
    assert!(h.events_of(REPORT_EVENT).is_empty());
}

/// The real OS: a process Tamma started and recorded is stopped; one whose start time does not
/// match its record is left running.
#[cfg(unix)]
mod os {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tamma_workflows::processes::OsProcesses;

    /// A child that leads its own group. Nothing reaps it until the test does: once it ends it
    /// is a zombie, which the stop must count as gone.
    fn sleeper() -> Child {
        Command::new("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    /// The OS, but reporting every start time `shift` later: a record taken through it names
    /// the id with another start, as if the id had been reused.
    #[derive(Debug, Default)]
    struct Shifted {
        shift: AtomicU64,
    }

    impl ProcessControl for Shifted {
        fn seen(&self, pid: u32) -> Seen {
            match OsProcesses.seen(pid) {
                Seen::Alive(t) => Seen::Alive(t + self.shift.load(Ordering::SeqCst)),
                other => other,
            }
        }
        fn group_of(&self, pid: u32) -> Option<u32> {
            OsProcesses.group_of(pid)
        }
        fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()> {
            let shift = self.shift.load(Ordering::SeqCst);
            OsProcesses.signal(target, start - shift, signal)
        }
        fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool {
            let shift = self.shift.load(Ordering::SeqCst);
            OsProcesses.wait_gone(pid, start - shift, within)
        }
        fn boot_id(&self) -> Option<String> {
            OsProcesses.boot_id()
        }
        fn group_alive(&self, group: u32) -> Option<bool> {
            OsProcesses.group_alive(group)
        }
        fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()> {
            OsProcesses.signal_group(group, signal)
        }
        fn wait_group_gone(&self, group: u32, within: Duration) -> bool {
            OsProcesses.wait_group_gone(group, within)
        }
        fn group_started_since(&self, group: u32, start: u64) -> Option<bool> {
            OsProcesses.group_started_since(group, start)
        }
        fn session_of(&self, pid: u32) -> Option<u32> {
            OsProcesses.session_of(pid)
        }
        fn group_in_session(&self, group: u32, session: u32) -> Option<bool> {
            OsProcesses.group_in_session(group, session)
        }
    }

    #[test]
    fn this_computer_says_its_boot_and_a_live_process_start() {
        let mut child = sleeper();
        assert!(
            OsProcesses.boot_id().is_some(),
            "no boot id on this computer"
        );
        assert!(matches!(OsProcesses.seen(child.id()), Seen::Alive(_)));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_recorded_process_is_stopped_on_this_computer_and_its_zombie_counts_as_gone() {
        let h = Harness::new();
        let wf = open(&h);
        let mut child = sleeper();
        let held = record(&wf, "proj", "run-gone", ProcessKind::Preview, child.id());
        assert!(held.is_recorded(), "no start time on this computer");
        std::mem::forget(held);

        stop(&wf, "person-request");
        // Asked and ended, though nothing collected it yet: a zombie is gone, not killed.
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "stopped");
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn a_process_whose_start_time_does_not_match_keeps_running() {
        let h = Harness::new();
        let wf = open(&h);
        let mut child = sleeper();
        let os = Arc::new(Shifted::default());
        os.shift.store(1, Ordering::SeqCst);
        wf.set_process_control(os.clone());
        let held = record(&wf, "proj", "run-gone", ProcessKind::Preview, child.id());
        assert!(held.is_recorded());
        std::mem::forget(held);
        // The record names this id with another start.
        os.shift.store(0, Ordering::SeqCst);

        stop(&wf, "person-request");
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "reused");
        // Still running.
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// A group's leader that ends on a `TERM`, with a member that ignores it. The member says
    /// `ready` once it ignores the `TERM`, and holds the pipe until it ends.
    fn leader_and_a_member_that_ignores_term(
    ) -> (Child, std::io::BufReader<std::process::ChildStdout>) {
        use std::io::BufRead;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "(trap '' TERM; echo ready; exec sleep 600) & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        (child, out)
    }

    /// #965 review: the leader ends on the `TERM`; the member goes on. It is killed through
    /// the group, and the stop says `killed`, not `stopped` while it ran.
    #[test]
    fn a_group_member_that_ignores_term_is_killed_on_this_computer() {
        use std::io::Read;
        let h = Harness::new();
        let wf = open(&h);
        let (mut leader, mut member_pipe) = leader_and_a_member_that_ignores_term();
        let held = record(&wf, "proj", "run-gone", ProcessKind::Preview, leader.id());
        assert!(held.is_recorded());
        std::mem::forget(held);
        let id = last_record_id(&h);

        stop(&wf, "person-request");
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "killed");
        assert_eq!(row_end(&h, id).as_deref(), Some("killed"));
        // The member has ended: its end of the pipe is closed.
        let mut rest = Vec::new();
        member_pipe.read_to_end(&mut rest).unwrap();
        leader.wait().unwrap();
        assert_eq!(OsProcesses.group_alive(leader.id()), Some(false));
    }

    /// Without the kill, the group with its member left is still running: its record stays open.
    #[test]
    fn a_group_with_a_member_left_is_still_running_on_this_computer() {
        use std::io::Read;
        let h = Harness::new();
        let wf = open(&h);
        let mut no_kill = sample();
        no_kill["stages"][1]["params"]["kill_after_grace"] = json!(false);
        let (mut leader, mut member_pipe) = leader_and_a_member_that_ignores_term();
        std::mem::forget(record(
            &wf,
            "proj",
            "run-gone",
            ProcessKind::Preview,
            leader.id(),
        ));
        let id = last_record_id(&h);

        run_with(&wf, &no_kill);
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "still_running");
        assert_eq!(row_end(&h, id), None);
        assert_eq!(OsProcesses.group_alive(leader.id()), Some(true));
        // The test started the group: it ends it.
        OsProcesses.signal_group(leader.id(), Signal::Kill).unwrap();
        let mut rest = Vec::new();
        member_pipe.read_to_end(&mut rest).unwrap();
        leader.wait().unwrap();
    }

    /// The OS, but the process `gone` is seen as ended.
    #[derive(Debug)]
    struct LeaderGone {
        gone: u32,
    }

    impl ProcessControl for LeaderGone {
        fn seen(&self, pid: u32) -> Seen {
            if pid == self.gone {
                Seen::Gone
            } else {
                OsProcesses.seen(pid)
            }
        }
        fn group_of(&self, pid: u32) -> Option<u32> {
            OsProcesses.group_of(pid)
        }
        fn signal(&self, target: Target, start: u64, signal: Signal) -> std::io::Result<()> {
            OsProcesses.signal(target, start, signal)
        }
        fn wait_gone(&self, pid: u32, start: u64, within: Duration) -> bool {
            OsProcesses.wait_gone(pid, start, within)
        }
        fn boot_id(&self) -> Option<String> {
            OsProcesses.boot_id()
        }
        fn group_alive(&self, group: u32) -> Option<bool> {
            OsProcesses.group_alive(group)
        }
        fn signal_group(&self, group: u32, signal: Signal) -> std::io::Result<()> {
            OsProcesses.signal_group(group, signal)
        }
        fn wait_group_gone(&self, group: u32, within: Duration) -> bool {
            OsProcesses.wait_group_gone(group, within)
        }
        fn group_started_since(&self, group: u32, start: u64) -> Option<bool> {
            OsProcesses.group_started_since(group, start)
        }
        fn session_of(&self, pid: u32) -> Option<u32> {
            OsProcesses.session_of(pid)
        }
        fn group_in_session(&self, group: u32, session: u32) -> Option<bool> {
            OsProcesses.group_in_session(group, session)
        }
    }

    /// Set in the helper process [`a_record_naming_the_daemons_own_group_is_refused_on_this_computer`]
    /// runs itself in.
    const OWN_GROUP_HELPER: &str = "TAMMA_TEST_OWN_GROUP_HELPER";
    const OWN_GROUP_TEST: &str =
        "os::a_record_naming_the_daemons_own_group_is_refused_on_this_computer";

    /// #965 review 2: a record that names this process's own group, its leader seen as ended,
    /// is refused: the group-by-id path never reaches the daemon's group.
    ///
    /// #965 review 3: the test runs again in a helper process that plays the daemon, in a fresh
    /// process group a sleeper leads, so code without the floor signals only that group (the
    /// helper ends, and the test fails), never the test runner's. The record names the group,
    /// not the helper, so the check reaches the group-by-id floor rather than the one on the
    /// daemon's own process.
    #[test]
    fn a_record_naming_the_daemons_own_group_is_refused_on_this_computer() {
        if std::env::var_os(OWN_GROUP_HELPER).is_some() {
            return refuse_own_group();
        }
        // A fresh group led by a sleeper; the helper joins it without leading it, so the
        // record names a group the daemon is in but whose id is not the daemon's own id.
        let mut leader = sleeper();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                OWN_GROUP_TEST,
                "--exact",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(OWN_GROUP_HELPER, "1")
            .stdin(Stdio::null())
            .process_group(i32::try_from(leader.id()).unwrap())
            .output();
        let _ = leader.kill();
        leader.wait().unwrap();
        let out = out.unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{:?}\n{said}", out.status);
        // The helper ran this one test, not none.
        assert!(said.contains("1 passed"), "{said}");
    }

    /// The body of the test above, in the helper: its group, which the sleeper leads, is the
    /// "daemon's"; the record names it, its leader seen as ended.
    fn refuse_own_group() {
        let own = u32::try_from(nix::unistd::getpgrp().as_raw()).unwrap();
        assert_ne!(
            own,
            std::process::id(),
            "the helper is in a group it does not lead"
        );
        let h = Harness::new();
        let wf = open(&h);
        wf.set_process_control(Arc::new(LeaderGone { gone: own }));
        db(&h)
            .execute(
                "INSERT INTO recorded_processes
                   (project_id, workflow_id, kind, pid, start_time, boot_id, process_group,
                    recorded_at, session_id)
                 VALUES ('proj', 'run-gone', 'preview', ?1, 1, ?2, 1, 'now', ?3)",
                rusqlite::params![
                    own,
                    OsProcesses.boot_id().unwrap(),
                    OsProcesses.session_of(own)
                ],
            )
            .unwrap();

        stop(&wf, "person-request");
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "refused");
        assert!(h.events_of(STOPPING_EVENT).is_empty());
    }

    /// #965 review 3: this computer says the session of a process, and whether every running
    /// process of a group is in a session.
    #[test]
    fn this_computer_says_a_processs_session_and_a_groups() {
        use std::io::BufRead;
        let own = OsProcesses.session_of(std::process::id()).unwrap();
        let mut child = sleeper();
        assert_eq!(OsProcesses.session_of(child.id()), Some(own));
        assert_eq!(OsProcesses.group_in_session(child.id(), own), Some(true));
        // A process that made a session of its own (and with it a group), as a `setsid`
        // launcher does; it says so once it has.
        let mut other = Command::new("perl")
            .args([
                "-e",
                "use POSIX; POSIX::setsid() or die; $| = 1; print qq(ok\\n); sleep 600",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(other.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ok\n");
        assert_eq!(OsProcesses.session_of(other.id()), Some(other.id()));
        assert_eq!(OsProcesses.group_in_session(other.id(), own), Some(false));
        assert_eq!(
            OsProcesses.group_in_session(other.id(), other.id()),
            Some(true)
        );
        for c in [&mut child, &mut other] {
            c.kill().unwrap();
            c.wait().unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_signals_and_waits_through_a_pidfd() {
        assert!(tamma_workflows::processes::pidfd_supported());
        let mut child = sleeper();
        let Seen::Alive(start) = OsProcesses.seen(child.id()) else {
            panic!("not seen");
        };
        let target = Target {
            pid: child.id(),
            group: false,
        };
        // Another start: refused before anything is sent.
        assert!(OsProcesses.signal(target, start + 1, Signal::Term).is_err());
        assert!(child.try_wait().unwrap().is_none());
        OsProcesses.signal(target, start, Signal::Term).unwrap();
        assert!(OsProcesses.wait_gone(child.id(), start, Duration::from_secs(30)));
        child.wait().unwrap();
    }
}

/// A record whose process the OS cannot verify stays open (nothing is signalled on a guess)
/// until it has been unverifiable for the flow's age, counted from the first time it could not
/// be verified, never from when it was recorded. Then it is closed, unsignalled, and said.
#[test]
fn an_unverifiable_record_ages_out_counting_from_its_first_unverifiable_sighting() {
    let age: i64 = 7_200_000; // the sample's unverifiable_max_age_ms
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    // An old record: only now, days later, can its process not be verified.
    let id = left_behind(&h, &wf, "proj", 4242);
    h.clock.advance(3 * 86_400_000);
    os.seen.lock().unwrap().insert(4242, Seen::Unknown);
    run_with(&wf, &sample());
    assert_eq!(
        row_end(&h, id),
        None,
        "first sighting: the count starts now"
    );
    h.clock.advance(age - 1);
    run_with(&wf, &sample());
    assert_eq!(row_end(&h, id), None);
    assert!(h.events_of(AGED_OUT_EVENT).is_empty());
    h.clock.advance(1);
    run_with(&wf, &sample());
    assert_eq!(row_end(&h, id).as_deref(), Some("aged_out"));
    let aged = h.events_of(AGED_OUT_EVENT);
    assert_eq!(aged.len(), 1);
    assert_eq!(aged[0]["recordId"], id);
    assert_eq!(aged[0]["maxAgeMs"], age);
    assert_eq!(aged[0]["flowId"], STOP_FLOW);
    assert!(os.sent().is_empty());
}

/// A read that verifies the process clears the count: the age is unverifiable time only.
#[test]
fn a_verified_read_starts_the_unverifiable_count_again() {
    let age: i64 = 7_200_000;
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    os.ignores_term
        .store(true, std::sync::atomic::Ordering::SeqCst);
    wf.set_process_control(os.clone());
    let id = left_behind(&h, &wf, "proj", 4242);
    // The sample asked not to kill: a verified process that outlives its TERM stays open.
    let mut no_kill = sample();
    no_kill["stages"][1]["params"]["kill_after_grace"] = json!(false);
    os.seen.lock().unwrap().insert(4242, Seen::Unknown);
    run_with(&wf, &no_kill);
    h.clock.advance(age - 1);
    os.seen.lock().unwrap().insert(4242, Seen::Alive(111));
    run_with(&wf, &no_kill);
    assert_eq!(row_end(&h, id), None, "verified and still running");
    os.seen.lock().unwrap().insert(4242, Seen::Unknown);
    h.clock.advance(1);
    run_with(&wf, &no_kill);
    assert_eq!(
        row_end(&h, id),
        None,
        "the count started again at the verified read"
    );
    h.clock.advance(age);
    run_with(&wf, &no_kill);
    assert_eq!(row_end(&h, id).as_deref(), Some("aged_out"));
}

/// A stop flow needs the engine that has its primitives: an engine-1 build refuses it by name.
#[test]
fn an_engine_one_build_refuses_a_stop_flow_by_name() {
    let text = sample().to_string();
    let flows = tamma_workflows::shared_flows::load_for_engine(&[(STOP_FLOW, text.as_str())], 1);
    assert!(flows.flow(STOP_FLOW).is_none());
    assert_eq!(
        flows.broken[0].reason,
        format!("{STOP_FLOW} 1.0.0 needs engine >=2; this engine is 1")
    );
}

/// Each step's `outcome` is one its primitive declares, and the report gives each of its own:
/// nothing to stop, all stopped, and some left (unverifiable).
#[test]
fn every_step_gives_an_outcome_its_primitive_declares() {
    let mut seen = std::collections::BTreeSet::new();
    for alive in [None, Some(Seen::Alive(111)), Some(Seen::Unknown)] {
        let h = Harness::new();
        let wf = open(&h);
        let os = Os::with(&[(4242, Seen::Alive(111))]);
        wf.set_process_control(os.clone());
        if let Some(now) = alive {
            left_behind(&h, &wf, "proj", 4242);
            os.seen.lock().unwrap().insert(4242, now);
        }
        let run = run_with(&wf, &sample());
        for stage in sample()["stages"].as_array().unwrap() {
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
            if action == "processes.report" {
                seen.insert(outcome);
            }
        }
    }
    let declared: std::collections::BTreeSet<String> = primitive("processes.report")
        .unwrap()
        .outcomes
        .iter()
        .map(|o| (*o).to_owned())
        .collect();
    assert_eq!(seen, declared);
}

/// Each stop step reads the step before it: a flow missing one, or with them out of order, is
/// refused when it loads, by name.
#[test]
fn a_stop_flow_missing_a_step_or_out_of_order_is_refused() {
    let broken = |edit: &dyn Fn(&mut Vec<Value>)| {
        let mut def = sample();
        edit(def["stages"].as_array_mut().unwrap());
        let text = def.to_string();
        let flows = load(&[(STOP_FLOW, text.as_str())]);
        assert!(flows.flow(STOP_FLOW).is_none());
        flows.broken[0].reason.clone()
    };
    assert!(load(&[(STOP_FLOW, sample().to_string().as_str())])
        .flow(STOP_FLOW)
        .is_some());
    let no_list = broken(&|s| {
        s.remove(0);
    });
    assert!(
        no_list.contains("processes.stop") && no_list.contains("processes.list"),
        "{no_list}"
    );
    let no_stop = broken(&|s| {
        s.remove(1);
    });
    assert!(
        no_stop.contains("processes.report") && no_stop.contains("processes.stop"),
        "{no_stop}"
    );
    let swapped = broken(&|s| s.swap(1, 2));
    assert!(swapped.contains("processes.report"), "{swapped}");
    let list_last = broken(&|s| s.rotate_left(1));
    assert!(list_last.contains("processes.list"), "{list_last}");
}
