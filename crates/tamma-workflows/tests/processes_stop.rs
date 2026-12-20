//! `project.processes.stop`: the shared flow stops only processes Tamma recorded for the
//! project, matched by their id and start time, after the run that started them has ended.
//! Each stop is an event that carries the flow's id and version, never a process id.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_providers::run_ports::{ProcStartTime, ProcessAnchor};
use tamma_workflows::processes::{
    ProcessControl, ProcessKind, ProcessOwner, Seen, Signal, Target, REPORT_EVENT, STOPPED_EVENT,
    STOP_FLOW,
};
use tamma_workflows::shared_flows::load;
use tamma_workflows::Workflows;

/// A scripted OS: what each process id is now, and every signal sent.
#[derive(Debug, Default)]
struct Os {
    seen: Mutex<std::collections::HashMap<u32, Seen>>,
    sent: Mutex<Vec<(Target, Signal)>>,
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

impl ProcessControl for Os {
    fn seen(&self, pid: u32) -> Seen {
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
    fn signal(&self, target: Target, signal: Signal) -> std::io::Result<()> {
        self.sent.lock().unwrap().push((target, signal));
        // Every scripted process ends when asked.
        self.seen.lock().unwrap().insert(target.pid, Seen::Gone);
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

fn owner<'a>(project: &'a str, run: &'a str) -> ProcessOwner<'a> {
    ProcessOwner {
        project_id: project,
        workflow_id: Some(run),
        thread_id: None,
    }
}

fn anchor(pid: u32, start: u64) -> ProcessAnchor {
    ProcessAnchor::new(pid, Some(ProcStartTime(start)))
}

/// Records a process for `project` as a run that ended without closing it (a crash): the
/// row stays open.
fn left_behind(wf: &Workflows, project: &str, pid: u32, start: u64) -> i64 {
    let recorded = wf
        .record_process(
            owner(project, "run-gone"),
            ProcessKind::Preview,
            anchor(pid, start),
            true,
        )
        .unwrap()
        .expect("recorded");
    let id = recorded.id();
    std::mem::forget(recorded);
    id
}

fn stop(wf: &Workflows, trigger: &str) -> Value {
    wf.shared_flow_run(
        json!({"flow_id": STOP_FLOW, "project_id": "proj", "trigger": trigger, "wait": true}),
        "local:test",
    )
    .unwrap()
}

fn row_end(h: &Harness, id: i64) -> Option<String> {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.query_row(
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
    let id = left_behind(&wf, "proj", 4242, 111);

    let out = stop(&wf, "person-request");
    assert_eq!(out["status"], "completed", "{out}");
    let group = Target {
        pid: 4242,
        group: true,
    };
    // Asked first; it ended, so no kill.
    assert_eq!(os.sent(), [(group, Signal::Term)]);
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));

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
    assert!(!e.to_string().contains("4242"), "{e}");
    let report = h.events_of(REPORT_EVENT);
    assert_eq!(report.len(), 1);
    assert_eq!(report[0]["outcome"], "stopped");
    assert_eq!(report[0]["counts"]["stopped"], 1);
}

#[test]
fn a_reused_process_id_is_never_signalled() {
    let h = Harness::new();
    let wf = open(&h);
    // The recorded process is gone; another one now has its id.
    let os = Os::with(&[(4242, Seen::Alive(999))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&wf, "proj", 4242, 111);

    stop(&wf, "person-request");
    assert!(os.sent().is_empty(), "{:?}", os.sent());
    assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "reused");
    // The row is closed: the process it named is gone.
    assert_eq!(row_end(&h, id).as_deref(), Some("reused"));
    assert_eq!(h.events_of(REPORT_EVENT)[0]["outcome"], "nothing");
}

#[test]
fn another_projects_processes_are_never_touched() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    let id = left_behind(&wf, "other", 4242, 111);

    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert!(h.events_of(STOPPED_EVENT).is_empty());
    assert_eq!(row_end(&h, id), None);
}

#[test]
fn nothing_is_recorded_without_a_start_time_or_for_the_daemon() {
    let h = Harness::new();
    let wf = open(&h);
    let no_start = ProcessAnchor::new(4242, None);
    let me = anchor(std::process::id(), 1);
    let init = anchor(1, 1);
    for a in [no_start, me, init] {
        let recorded = wf
            .record_process(owner("proj", "run"), ProcessKind::Preview, a, false)
            .unwrap();
        assert!(recorded.is_none(), "{a:?}");
    }
}

#[test]
fn a_closed_record_is_not_stopped_again() {
    let h = Harness::new();
    let wf = open(&h);
    let os = Os::with(&[(4242, Seen::Alive(111))]);
    wf.set_process_control(os.clone());
    // The guard ended the process and dropped its record.
    drop(
        wf.record_process(
            owner("proj", "run"),
            ProcessKind::Preview,
            anchor(4242, 111),
            true,
        )
        .unwrap(),
    );
    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert_eq!(h.events_of(REPORT_EVENT)[0]["listed"], 0);
}

#[test]
fn a_flow_asking_for_more_than_the_ceilings_gets_the_ceilings() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_process_control(Os::with(&[]));
    let mut def: Value =
        serde_json::from_str(include_str!("../flows/project.processes.stop/1.0.0.json")).unwrap();
    def["stages"][0]["params"]["max_processes"] = json!(100_000);
    def["stages"][1]["params"]["grace_ms"] = json!(3_600_000);
    def["stages"][1]["params"]["kill_confirm_ms"] = json!(3_600_000);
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
    let run = common::status(&wf, out["workflow_id"].as_str().unwrap());
    let outputs = &run["outputs"];
    assert_eq!(
        outputs["list"]["applied"]["max_processes"], 200,
        "{outputs}"
    );
    assert_eq!(outputs["stop"]["applied"]["grace_ms"], 30_000);
    assert_eq!(outputs["stop"]["applied"]["kill_confirm_ms"], 5_000);
}

/// A discovery run that waits on the person (so it is live), for `proj`.
fn live_run(wf: &Workflows) -> String {
    wf.ask_person_for_tests("effect:project.repos.record");
    let out = wf
        .shared_flow_run(
            json!({"flow_id": "project.repos.discover", "project_id": "proj", "trigger": "person-request", "wait": true}),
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
    let recorded = wf
        .record_process(
            owner("proj", &run),
            ProcessKind::DevServer,
            anchor(4242, 111),
            true,
        )
        .unwrap()
        .unwrap();
    let id = recorded.id();
    std::mem::forget(recorded);

    // The run is live: its process stays.
    stop(&wf, "person-request");
    assert!(os.sent().is_empty());
    assert_eq!(h.events_of(REPORT_EVENT)[0]["keptLive"], 1);

    // The run ends (cancelled) with the process still recorded open: the flow starts by itself.
    wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
        .unwrap();
    let stopped = h.events_of(STOPPED_EVENT);
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!(stopped[0]["trigger"], "run-ended");
    assert_eq!(stopped[0]["ownerWorkflowId"], run.as_str());
    assert_eq!(row_end(&h, id).as_deref(), Some("stopped"));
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
    use std::process::{Command, Stdio};

    /// A child that leads its own group, reaped as soon as it exits (so it never lingers as
    /// a zombie the stop would wait on). The receiver says it exited.
    fn sleeper() -> (u32, std::sync::mpsc::Receiver<()>) {
        let child = Command::new("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Dropping the handle neither waits nor ends it: the reaper below waits.
        drop(child);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let raw = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
            let _ = nix::sys::wait::waitpid(raw, None);
            let _ = tx.send(());
        });
        (pid, rx)
    }

    /// Ends a sleeper the test started (by its own id) if it still runs.
    fn end(pid: u32, exited: &std::sync::mpsc::Receiver<()>) {
        let raw = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
        let _ = nix::sys::signal::kill(raw, nix::sys::signal::Signal::SIGKILL);
        exited.recv_timeout(Duration::from_secs(30)).unwrap();
    }

    #[test]
    fn a_recorded_process_is_stopped_on_this_computer() {
        let h = Harness::new();
        let wf = open(&h);
        let (pid, exited) = sleeper();
        let real = ProcessAnchor::capture(pid);
        assert!(real.start_time.is_some(), "no start time on this computer");
        let recorded = wf
            .record_process(
                owner("proj", "run-gone"),
                ProcessKind::DevServer,
                real,
                true,
            )
            .unwrap()
            .unwrap();
        std::mem::forget(recorded);

        stop(&wf, "person-request");
        // It ended when asked: the reaper saw the exit.
        exited.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "stopped");
    }

    #[test]
    fn a_process_whose_start_time_does_not_match_keeps_running() {
        let h = Harness::new();
        let wf = open(&h);
        let (pid, exited) = sleeper();
        let real = ProcessAnchor::capture(pid).start_time.unwrap();
        // The record names this id with another start: as if the id had been reused.
        let recorded = wf
            .record_process(
                owner("proj", "run-gone"),
                ProcessKind::DevServer,
                anchor(pid, real.0 + 1),
                true,
            )
            .unwrap()
            .unwrap();
        std::mem::forget(recorded);

        stop(&wf, "person-request");
        assert_eq!(h.events_of(STOPPED_EVENT)[0]["outcome"], "reused");
        // Still running: no exit was seen.
        assert!(exited.try_recv().is_err());
        assert_eq!(
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
                None
            ),
            Ok(())
        );
        end(pid, &exited);
    }
}
