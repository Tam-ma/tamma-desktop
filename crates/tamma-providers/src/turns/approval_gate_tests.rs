//! What one tool approval costs: no model, at most one store write and that after the
//! answer, one classification, and at most four `git` processes.
//!
//! How many `git` processes one tool approval starts:
//! On a read-only step with pinned project checks, whether a declared check may run depends on
//! the checkout being clean at its pinned commit, and that check runs `git`. v0.1.46 ran it for
//! every place the approval path asked for the turn's test commands: 44 `git` processes for
//! one Bash approval, about a second each time on a busy machine (g46).
use super::*;
use crate::detect::git_spawns;
use std::path::Path;

fn git(root: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=dev@example.invalid",
            "-c",
            "user.name=dev",
        ])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn rev_parse_head(root: &Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A committed node project, its checks pinned at that commit as a read-only step pins them.
struct PinnedRun {
    _tmp: tempfile::TempDir,
    /// The daemon's state root, outside the project: the journal lives here.
    _state: tempfile::TempDir,
    root: std::path::PathBuf,
    registry: ActiveTurnRegistry,
    /// What the turn sent to the store, by event type. Records go through the journal first,
    /// as the daemon's do, so the timed approvals include its write.
    stored: Arc<Mutex<Vec<String>>>,
    engine: Arc<CountingEngine>,
}

/// The model's side of a decision: counts every call to it, and answers as the rules would.
#[derive(Debug, Default)]
struct CountingEngine {
    calls: std::sync::atomic::AtomicUsize,
}

impl DecisionEngine for CountingEngine {
    fn configure(&self, _point: &mut tamma_decide::DecisionPoint) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        self.calls.fetch_add(1, Ordering::SeqCst);
        tamma_decide::RulesEngine.evaluate(point, state)
    }
}

impl PinnedRun {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("test")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"rb","type":"module","scripts":{"test":"node --test","lint":"node scripts/lint.js"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("src/server.js"), "export {}\n").unwrap();
        std::fs::write(root.join("test/a.test.js"), "export {}\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "--no-verify", "-m", "base"]);
        let stored = Arc::new(Mutex::new(Vec::new()));
        let sink = stored.clone();
        let state = tempfile::tempdir().unwrap();
        let journal = state.path().join("journal/approval-records.jsonl");
        Self {
            _tmp: tmp,
            _state: state,
            root,
            registry: ActiveTurnRegistry::recording_after_answers(
                Arc::new(move |r: &store_writer::StoreRecord| {
                    sink.lock().unwrap().push(r.event_type.clone());
                    Ok(())
                }),
                Some(&journal),
                store_writer::Retry::default(),
            ),
            stored,
            engine: Arc::default(),
        }
    }

    /// A verify step's turn: read-only, its declared checks pinned at the commit.
    fn verify_turn(&self, workflow: &str) -> TurnExecutionContext {
        self.verify_turn_at(workflow, 75)
    }

    /// A verify step's turn at the given dial.
    fn verify_turn_at(&self, workflow: &str, dial: u8) -> TurnExecutionContext {
        let base = rev_parse_head(&self.root);
        let mut pin = crate::project_checks::ProjectChecks::live(&self.root, true).unwrap();
        pin.ignored_baseline =
            crate::project_checks::capture_clean_ignored_baseline(&self.root, &base);
        pin.base_oid = Some(base);
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.cwd = Some(self.root.clone());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial,
            project_checks: Some(pin),
            declared_checks: true,
            worktree_edits: false,
            ..Default::default()
        };
        let (_turn, exec) = self
            .registry
            .register(
                self.engine.clone(),
                &spec,
                None,
                true,
                Duration::from_millis(200),
                None,
                None,
            )
            .unwrap();
        exec
    }

    /// g46's recorded command: the project's tests and lint, in the run folder.
    fn checks_request(&self, id: &str) -> ApprovalRequest {
        // Unquoted in the line, so written with `/`: bash reads a `\` there as an escape.
        let r = self.root.display().to_string().replace('\\', "/");
        ApprovalRequest {
            request_id: id.into(),
            tool_name: "Bash".into(),
            input: json!({
                "command": format!(
                    "cd {r} && npm run test 2>&1 | tail -30; npm run lint 2>&1 | tail -5 | grep -E 'error|warn'"
                ),
                "description": "checks",
            }),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        }
    }
}

/// The turn's decision, made on this thread (the drivers make it on a thread of its own), so
/// the counters see what it does.
fn decide_here(exec: &TurnExecutionContext, req: &ApprovalRequest) -> ApprovalDecision {
    exec.approvals.as_ref().unwrap().decide(req)
}

/// Asked as the drivers ask: the approval event, then the decision.
fn approve(exec: &TurnExecutionContext, req: &ApprovalRequest) -> (ApprovalDecision, usize) {
    let before = git_spawns();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let decision = decide_here(exec, req);
    (decision, git_spawns() - before)
}

#[test]
fn one_approval_checks_the_checkout_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-once");
    let (decision, spawns) = approve(&exec, &run.checks_request("g46-1"));
    assert!(
        matches!(decision, ApprovalDecision::AllowOnce),
        "the pinned checks run on a clean checkout: {decision:?}"
    );
    assert!(spawns <= 4, "{spawns} git processes for one approval");
}

#[test]
fn each_approval_checks_the_checkout_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-each");
    for id in ["g46-1", "g46-2"] {
        let (decision, spawns) = approve(&exec, &run.checks_request(id));
        assert_eq!(decision, ApprovalDecision::AllowOnce);
        assert!((1..=4).contains(&spawns), "{id}: {spawns} git processes");
    }
}

fn tool_call(exec: &TurnExecutionContext, call_id: &str, name: &str, input: serde_json::Value) {
    exec.sink.on_event(TurnEvent::ToolCallStarted {
        call_id: call_id.into(),
        name: name.into(),
        input,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    });
    exec.sink.on_event(TurnEvent::ToolCallCompleted {
        call_id: call_id.into(),
        output: String::new(),
        is_error: false,
        exit_code: Some(0),
    });
}

/// The guarantee the read-only checks rest on: an edit between two approvals is seen, whoever
/// made it.
#[test]
fn an_edit_made_outside_the_turn_is_seen_at_the_next_approval() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-outside");
    approve(&exec, &run.checks_request("g46-1"));
    std::fs::write(run.root.join("src/server.js"), "export const x = 1;\n").unwrap();
    let (decision, _) = approve(&exec, &run.checks_request("g46-2"));
    assert_ne!(decision, ApprovalDecision::AllowOnce, "changed checkout");
}

/// A call that may write, running alongside, between the approval event and its decision.
#[test]
fn a_call_that_ends_between_the_ask_and_the_decision_is_seen() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-between");
    let req = run.checks_request("g46-1");
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    tool_call(
        &exec,
        "bash-1",
        "Bash",
        json!({"command": "touch src/left.js"}),
    );
    std::fs::write(run.root.join("src/left.js"), "").unwrap();
    assert_ne!(
        decide_here(&exec, &req),
        ApprovalDecision::AllowOnce,
        "changed checkout"
    );
}

#[test]
fn after_a_call_has_ended_an_approval_still_checks_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-git-ended");
    tool_call(&exec, "bash-1", "Bash", json!({"command": "ls"}));
    let (decision, spawns) = approve(&exec, &run.checks_request("g46-1"));
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert!(spawns <= 4, "{spawns} git processes for one approval");
}

/// The gate for an approval the rules run (g46-2, the recorded checks on a read-only step):
/// no model, at most one store append, one classification, at most four `git` processes.
#[test]
fn an_approval_the_rules_run_asks_no_model_and_classifies_once() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-gate");
    run.registry.flush_store();
    run.stored.lock().unwrap().clear();
    let req = run.checks_request("g46-2");
    let (classified, before) = (crate::approvals::classifier_runs(), git_spawns());
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let at_ask = crate::approvals::classifier_runs() - classified;
    let decision = decide_here(&exec, &req);
    let spawns = git_spawns() - before;
    let at_dispatch = crate::approvals::classifier_runs() - classified - at_ask;
    assert!(
        matches!(decision, ApprovalDecision::AllowOnce),
        "{decision:?}"
    );
    assert_eq!(run.engine.calls.load(Ordering::SeqCst), 0, "model calls");
    assert_eq!(run.registry.flush_store(), 0);
    let stored = run.stored.lock().unwrap().clone();
    assert!(stored.len() <= 1, "store appends: {stored:?}");
    assert_eq!(at_ask, 1, "classifier runs when asked");
    // The rules' allow is checked again when the call is dispatched (the request may have
    // changed under it since the ask): one run more, no more.
    assert_eq!(at_dispatch, 1, "classifier runs at dispatch");
    assert!(spawns <= 4, "{spawns} git processes");
}

/// A registry whose store is `write`, which always takes the record; no journal.
fn written_after_answers(
    write: impl Fn(&store_writer::StoreRecord) + Send + Sync + 'static,
) -> ActiveTurnRegistry {
    ActiveTurnRegistry::recording_after_answers(
        Arc::new(move |r: &store_writer::StoreRecord| {
            write(r);
            Ok(())
        }),
        None,
        store_writer::Retry::default(),
    )
}

/// An editing turn in `root` and an edit of its `a.txt`, which the rules run at once.
fn editing_turn(
    registry: &ActiveTurnRegistry,
    root: &Path,
    workflow: &str,
) -> (Arc<LiveTurn>, TurnExecutionContext, ApprovalRequest) {
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
        "workflow_id": workflow, "project_id": "proj", "input": "edit",
    }))
    .unwrap()
    .turn_spec();
    spec.cwd = Some(root.to_owned());
    spec.approval_policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        ..Default::default()
    };
    let (turn, exec) = registry
        .register(
            Arc::new(tamma_decide::RulesEngine),
            &spec,
            None,
            true,
            Duration::from_secs(5),
            None,
            None,
        )
        .unwrap();
    let req = ApprovalRequest {
        request_id: "edit-1".into(),
        tool_name: "Edit".into(),
        input: json!({
            "file_path": root.join("a.txt").display().to_string(),
            "old_string": "a", "new_string": "b",
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    (turn, exec, req)
}

/// An automatic answer is given first and recorded after: a store that does not take the
/// record does not delay the answer, and the record lands once the store takes it.
#[test]
fn an_automatic_answer_does_not_wait_for_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let stored = Arc::new(Mutex::new(Vec::<String>::new()));
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let blocked = Mutex::new(blocked);
    let sink = stored.clone();
    let registry = written_after_answers(move |e: &store_writer::StoreRecord| {
        if e.event_type == DECISION_MADE_EVENT {
            // The store's writer is stuck until the test lets it go.
            let _ = blocked.lock().unwrap().recv();
            sink.lock()
                .unwrap()
                .push(e.payload["requestId"].to_string());
        }
    });
    let (turn, exec, req) = editing_turn(&registry, &root, "wf-store");
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = answered.send(approve(&exec, &req).0);
    });
    let decision = answer
        .recv_timeout(Duration::from_secs(1))
        .expect("answered while the store was blocked");
    assert!(
        matches!(decision, ApprovalDecision::AllowOnce),
        "{decision:?}"
    );
    assert!(stored.lock().unwrap().is_empty(), "nothing written yet");
    release.send(()).unwrap();
    let writer = turn.store_writer.clone().unwrap();
    writer.flush();
    assert_eq!(stored.lock().unwrap().len(), 1, "the answer's record");
}

/// A finished turn's records are in the store: the turn waits for the writer when it ends.
#[test]
fn a_finished_turn_has_its_records_in_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let stored = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = stored.clone();
    let registry = written_after_answers(move |e: &store_writer::StoreRecord| {
        // A slow store: each record takes a while to write.
        std::thread::sleep(Duration::from_millis(50));
        sink.lock().unwrap().push(e.event_type.clone());
    });
    let (turn, exec, req) = editing_turn(&registry, &root, "wf-finish");
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    ActiveTurnRegistry::finish(&turn, &Ok(json!({ "status": "completed" })));
    let stored = stored.lock().unwrap().clone();
    assert!(
        stored.iter().any(|t| t == DECISION_MADE_EVENT),
        "{stored:?}"
    );
    assert_eq!(
        stored.last().map(String::as_str),
        Some(ev::TURN_STREAMED),
        "{stored:?}"
    );
}

/// The CPU time this thread has used so far.
#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID)
        .expect("this thread's CPU clock")
        .into()
}

/// The CPU time this thread has used so far (kernel and user).
#[cfg(windows)]
#[allow(unsafe_code)]
fn thread_cpu_time() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let (mut created, mut exited, mut kernel, mut user) =
        <(FILETIME, FILETIME, FILETIME, FILETIME)>::default();
    // SAFETY: `GetCurrentThread` returns a pseudo-handle that needs no closing, and the four
    // out-pointers are live locals for the call.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(ok, 0, "GetThreadTimes failed");
    let hundreds_of_ns =
        |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Duration::from_nanos((hundreds_of_ns(kernel) + hundreds_of_ns(user)) * 100)
}

/// What each of `n` approvals of g46-2 costs, each sorted: the CPU time the approval takes on
/// the thread that decides it (its own reading of the request and its looks at the disk), and
/// its wall time from the ask to the answer. Each approval is asked and answered on this thread
/// ([`decide_here`]), so the CPU clock counts its work and nothing else.
fn g46_2_costs(n: usize) -> (Vec<Duration>, Vec<Duration>) {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-delay");
    let (mut cpu, mut wall): (Vec<Duration>, Vec<Duration>) = (0..n)
        .map(|i| {
            let req = run.checks_request(&format!("g46-2-{i}"));
            let (cpu_started, wall_started) = (thread_cpu_time(), Instant::now());
            let (decision, _) = approve(&exec, &req);
            let costs = (
                thread_cpu_time().saturating_sub(cpu_started),
                wall_started.elapsed(),
            );
            assert!(
                matches!(decision, ApprovalDecision::AllowOnce),
                "{decision:?}"
            );
            costs
        })
        .unzip();
    cpu.sort();
    wall.sort();
    (cpu, wall)
}

/// How long each of `n` approvals of g46-2 takes, from the ask to the answer, sorted.
fn g46_2_delays(n: usize) -> Vec<Duration> {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-delay");
    let mut delays: Vec<Duration> = (0..n)
        .map(|i| {
            let req = run.checks_request(&format!("g46-2-{i}"));
            let started = Instant::now();
            let (decision, _) = approve(&exec, &req);
            assert!(
                matches!(decision, ApprovalDecision::AllowOnce),
                "{decision:?}"
            );
            started.elapsed()
        })
        .collect();
    delays.sort();
    delays
}

/// The debug build's bound, kept on a machine of any load: the approval of g46-2 does at most
/// a median of 250 ms of its own work over 21 approvals, none a second or more, and the
/// quickest of them is answered within a second of wall time.
///
/// The work is the CPU time of the thread that decides, not the wall time. On a loaded machine
/// (load 100-200 on 28 cores) the wall time of the same approvals measured a 250-500 ms median,
/// because the thread waits to be run and the disk answers slowly; their CPU time stayed at a
/// 42-48 ms median (slowest 93-104 ms) over 28 runs at once. The CPU clock does not count those
/// waits, so a busy machine cannot fail this test, and a change that makes the approval do more
/// (more reading, more looks at the disk, a slower check) still does.
///
/// What CPU time cannot see is a new wait (a sleep, a lock, a process). The wall-time guard is
/// on the quickest approval: load moves the median and the slowest more than the quickest,
/// while a wait in every approval raises the quickest by the whole wait. Quiet, the quickest
/// takes 65-75 ms. A 1 s sleep in `RegistryApprovals::decide` fails the guard (quickest 1.08 s);
/// a 300 ms one does not (quickest 376 ms), since a tighter bound would fail again under load
/// (median 250-500 ms at load 100-200). The release bound below, measured in wall time nightly,
/// catches the smaller waits.
///
/// On Windows the median is 500 ms. The approval takes about a hundred looks at the disk (each
/// path once per decision), and each costs several times what it does on macOS or Linux: a
/// debug build there measured a steady 310-370 ms median with the slowest near 400 ms, against
/// about 80 ms on macOS. The release bound below is the same on every OS.
#[test]
fn an_approval_the_rules_run_is_answered_quickly() {
    let median = Duration::from_millis(if cfg!(windows) { 500 } else { 250 });
    let (cpu, wall) = g46_2_costs(21);
    assert!(
        cpu[10] <= median && cpu[20] < Duration::from_secs(1),
        "CPU time of the approvals: median {:?}, slowest {:?}",
        cpu[10],
        cpu[20]
    );
    assert!(
        wall[0] < Duration::from_secs(1),
        "the quickest approval took {:?} of wall time: something in every approval waits",
        wall[0]
    );
}

/// The release build's bound, checked nightly (`approval-delay.yml`, which files a defect
/// when it fails): 95 of 100 approvals of g46-2 within 100 ms.
#[test]
#[ignore = "release build only; run nightly by approval-delay.yml"]
fn release_an_approval_the_rules_run_is_answered_within_100ms_p95() {
    let delays = g46_2_delays(100);
    let p95 = delays[94];
    eprintln!("g46-2 p50 {:?} p95 {p95:?}", delays[49]);
    assert!(p95 <= Duration::from_millis(100), "p95 {p95:?}");
}

/// The daemon stops its turns (`cancel_all`) and then closes the store: an approval answered
/// before that, still queued for the store, is written before the store closes, because the
/// daemon flushes the writer first (`flush_store`). (#578 r2 review.)
#[test]
fn cancel_all_leaves_no_answered_approval_unrecorded() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stored = Arc::new(Mutex::new(Vec::<String>::new()));
    let (gate, sink) = (closed.clone(), stored.clone());
    let registry = written_after_answers(move |e: &store_writer::StoreRecord| {
        // A store with a backlog: each record takes a while.
        std::thread::sleep(Duration::from_millis(100));
        if !gate.load(Ordering::SeqCst) {
            sink.lock().unwrap().push(e.event_type.clone());
        }
    });
    let (_turn, exec, req) = editing_turn(&registry, &root, "wf-close");
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    // The daemon's stop: turns cancelled, the writer flushed, then the store closed
    // (`Store::shutdown`).
    registry.cancel_all();
    assert_eq!(registry.flush_store(), 0);
    closed.store(true, Ordering::SeqCst);
    let stored = stored.lock().unwrap().clone();
    assert!(
        stored.iter().any(|t| t == DECISION_MADE_EVENT),
        "the answered approval's record never reached the store: {stored:?}"
    );
}

/// The journal's variable: set, this test is the child that answers and is killed.
const KILLED_CHILD_JOURNAL: &str = "TAMMA_TEST_KILLED_CHILD_JOURNAL";

/// The daemon killed right after an answer loses no record: the record was journaled before
/// the answer, and the next start writes it to the store (the supervisor's ruling). The test
/// runs itself again as a child process, whose store never takes a record; the child answers
/// one approval and aborts.
#[test]
fn a_process_killed_right_after_an_answer_loses_no_record() {
    if let Ok(journal) = std::env::var(KILLED_CHILD_JOURNAL) {
        let journal = std::path::PathBuf::from(journal);
        let registry = ActiveTurnRegistry::recording_after_answers(
            // A store that never answers: nothing reaches it before the kill.
            Arc::new(|_: &store_writer::StoreRecord| loop {
                std::thread::park();
            }),
            Some(&journal),
            store_writer::Retry::default(),
        );
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let (_turn, exec, req) = editing_turn(&registry, &root, "wf-killed");
        assert!(matches!(
            approve(&exec, &req).0,
            ApprovalDecision::AllowOnce
        ));
        std::fs::write(journal.with_extension("answered"), "").unwrap();
        std::process::abort();
    }
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal").join("approval-records.jsonl");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "turns::approval_gate_tests::a_process_killed_right_after_an_answer_loses_no_record",
            "--test-threads=1",
        ])
        .env(KILLED_CHILD_JOURNAL, &journal)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the child was killed");
    assert!(
        journal.with_extension("answered").exists(),
        "the child answered first"
    );
    // The next start: a registry on the same journal, with a store that takes records.
    let stored = Arc::new(Mutex::new(Vec::<store_writer::StoreRecord>::new()));
    let sink = stored.clone();
    let registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(move |r: &store_writer::StoreRecord| {
            sink.lock().unwrap().push(r.clone());
            Ok(())
        }),
        Some(&journal),
        store_writer::Retry::default(),
    );
    assert_eq!(registry.flush_store(), 0);
    let stored = stored.lock().unwrap().clone();
    let decision = stored
        .iter()
        .find(|r| r.event_type == DECISION_MADE_EVENT)
        .unwrap_or_else(|| panic!("the answered approval's record is lost: {stored:?}"));
    assert_eq!(
        decision.payload["requestId"],
        json!(tamma_core::act_events::join_key("edit-1"))
    );
}

/// A journal that cannot be opened (its folder is a file) does not stop the turns: records
/// are kept in memory until stored.
#[test]
fn a_journal_that_cannot_be_opened_leaves_the_records_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("journal");
    std::fs::write(&blocker, "a file where the folder should be").unwrap();
    let stored = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = stored.clone();
    let registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(move |r: &store_writer::StoreRecord| {
            sink.lock().unwrap().push(r.event_type.clone());
            Ok(())
        }),
        Some(&blocker.join("approval-records.jsonl")),
        store_writer::Retry::default(),
    );
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let (_turn, exec, req) = editing_turn(&registry, &root, "wf-nojournal");
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    assert_eq!(registry.flush_store(), 0);
    assert!(stored
        .lock()
        .unwrap()
        .iter()
        .any(|t| t == DECISION_MADE_EVENT));
    // The health check is told that a kill could now lose a record.
    assert!(registry.journal_trouble().is_some());
}

/// A store that keeps refusing records: each running turn's live stream says so (the person
/// sees it; it is not stored), the registry counts what waits, and the answer was not delayed.
#[test]
fn a_store_that_keeps_refusing_records_is_shown_on_the_running_turns() {
    let registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(|_: &store_writer::StoreRecord| Err("disk I/O error".to_owned())),
        None,
        store_writer::Retry {
            backoff: vec![Duration::from_millis(1)],
            later: Duration::from_secs(60),
        },
    );
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let (turn, exec, req) = editing_turn(&registry, &root, "wf-refused");
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    let waiting = registry.flush_store();
    assert!(waiting >= 1, "{waiting}");
    assert_eq!(registry.store_pending(), waiting);
    let shown: Vec<Value> = turn
        .lock()
        .events
        .iter()
        .map(|b| b.event.clone())
        .filter(|e| e["type"] == STORE_WRITE_FAILED)
        .collect();
    let last = shown.last().expect("the turn shows the failure");
    assert_eq!(last["error"], "disk I/O error");
    assert!(last["waiting"].as_u64().is_some_and(|n| n >= 1), "{last}");
}

// ---- Review round 3 of #578 -------------------------------------------------------------------

/// The agent's own question (AskUserQuestion): always the person's to answer.
fn agent_question(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{
            "header": "Rate", "multiSelect": false,
            "options": [{"description": "dollars per unit", "label": "Dollars"}]
        }]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// A registry whose record sink is the journaling point (`StoreWriter::send` journals before it
/// returns). The sink for `wanted` records waits 300 ms and then says whether the answer had
/// been delivered to the waiting tool call: `Some(false)` is the supervisor's order (journal
/// first, answer second).
fn delivered_when_journaled(
    wanted: impl Fn(&ProviderEvent) -> bool + Send + Sync + 'static,
) -> (
    ActiveTurnRegistry,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<Mutex<Option<bool>>>,
) {
    let delivered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(None::<bool>));
    let (d, s) = (delivered.clone(), seen.clone());
    let registry = ActiveTurnRegistry::new(Arc::new(move |e: ProviderEvent| {
        if wanted(&e) {
            std::thread::sleep(Duration::from_millis(300));
            s.lock().unwrap().get_or_insert(d.load(Ordering::SeqCst));
        }
    }));
    (registry, delivered, seen)
}

/// Control: an answer the rules give is journaled first and delivered after (passes on 12ca80c9;
/// it proves the method used by the person-answer test below).
#[test]
fn control_an_automatic_answer_is_journaled_before_it_is_delivered() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let (registry, delivered, seen) =
        delivered_when_journaled(|e| e.event_type == DECISION_MADE_EVENT);
    let (_turn, exec, req) = editing_turn(&registry, &root, "wf-order-auto");
    let decision = approve(&exec, &req).0;
    delivered.store(true, Ordering::SeqCst);
    assert!(matches!(decision, ApprovalDecision::AllowOnce));
    assert_eq!(*seen.lock().unwrap(), Some(false));
}

/// F9. A person's answer is handed to the waiting tool call (`tx.send` in `deliver`) before its
/// `DECISION.AUDIT.MADE` record is emitted, so before it is journaled. A kill between the two
/// loses the record of an answer the agent already acted on: the supervisor's order (journal,
/// then answer) holds for the automatic paths only. This is the agent_question path too.
#[test]
fn f9_a_persons_answer_is_journaled_before_it_is_delivered() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let (registry, delivered, seen) = delivered_when_journaled(|e| {
        e.event_type == DECISION_MADE_EVENT && e.payload["decider"] == "user"
    });
    let (turn, exec, _) = editing_turn(&registry, &root, "wf-order-person");
    let req = agent_question("ask-1");
    let (answered, answer) = std::sync::mpsc::channel();
    let flag = delivered.clone();
    std::thread::spawn(move || {
        exec.sink
            .on_event(TurnEvent::ApprovalRequested(req.clone()));
        let decision = decide_here(&exec, &req);
        flag.store(true, Ordering::SeqCst);
        let _ = answered.send(decision);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !turn.lock().pending.contains_key("ask-1") {
        assert!(Instant::now() < deadline, "the card was never put");
        std::thread::sleep(Duration::from_millis(5));
    }
    registry
        .respond(
            &turn.turn_id,
            "ask-1",
            ApprovalChoice::AllowOnce,
            None,
            "desktop",
        )
        .unwrap();
    answer.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        Some(false),
        "the answer reached the agent before its record was journaled"
    );
}

/// F10. A read-only call the rules allow is answered with nothing journaled: its record is a
/// per-turn summary kept in memory until the turn finishes. A kill mid-turn loses the audit of
/// every such answer. (The writer parks, so nothing can have been stored and the journal is
/// the only place the record could be.)
#[test]
fn f10_an_automatic_read_only_answer_is_journaled_before_a_kill_can_lose_it() {
    let mut run = PinnedRun::new();
    let state = tempfile::tempdir().unwrap();
    let journal = state.path().join("journal/approval-records.jsonl");
    run.registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(|_: &store_writer::StoreRecord| loop {
            std::thread::park();
        }),
        Some(&journal),
        store_writer::Retry::default(),
    );
    let exec = run.verify_turn("wf-readonly-journal");
    let req = ApprovalRequest {
        request_id: "read-1".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "cat src/server.js | head -5", "description": "read"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    let (decision, _) = approve(&exec, &req);
    assert!(
        matches!(decision, ApprovalDecision::AllowOnce),
        "{decision:?}"
    );
    let journaled = std::fs::read_to_string(&journal).unwrap();
    assert!(
        journaled.contains(DECISION_MADE_EVENT),
        "the answered read-only approval has no journal line: {journaled:?}"
    );
}

/// A read-only answer's running summary is journaled at once (F10); when the turn finishes,
/// the final summary is stored and the running one is settled, so a later start replays
/// nothing and the summary is stored once.
#[test]
fn a_finished_turn_settles_its_running_read_only_summary() {
    let mut run = PinnedRun::new();
    let state = tempfile::tempdir().unwrap();
    let journal = state.path().join("journal/approval-records.jsonl");
    let stored = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = stored.clone();
    run.registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(move |r: &store_writer::StoreRecord| {
            if r.event_type == DECISION_MADE_EVENT {
                sink.lock().unwrap().push(r.payload.clone());
            }
            Ok(())
        }),
        Some(&journal),
        store_writer::Retry::default(),
    );
    let exec = run.verify_turn("wf-readonly-settle");
    let req = ApprovalRequest {
        request_id: "read-1".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "cat src/server.js | head -5", "description": "read"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    // The registry holds this one turn.
    let turn = run.registry.lock().values().next().cloned().unwrap();
    ActiveTurnRegistry::finish(&turn, &Ok(json!({ "status": "completed" })));
    assert_eq!(run.registry.flush_store(), 0);
    let summaries: Vec<Value> = stored
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p["reasonCode"] == "read_only_summary")
        .cloned()
        .collect();
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    drop(run);
    let (_, left) = store_writer::Journal::open(&journal).unwrap();
    assert!(left.is_empty(), "replayed after a clean finish: {left:?}");
}

/// A read-only call, as the first of these tests asks it.
fn read_only_request(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        input: json!({"command": "cat src/server.js | head -5", "description": "read"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// R4-1. Every read-only answer journals its running summary before it is answered, and each
/// one retires the one before it. The retired lines pile up, and once they outweigh the open
/// ones (8 KiB) `retire` compacts: a temporary file, `sync_all` (F_FULLFSYNC on macOS), a
/// rename and a reopen, all on the thread that is answering, inside the journal's lock that
/// every other answer's journal write waits on. The supervisor's ruling is a plain write, no
/// fsync, before the answer; the owner's budget for an answer the rules give is 10 ms. Here
/// nothing but the answering thread touches the journal (no record is queued, so the writer
/// thread never retires anything), so a changed inode means the answers did the rewrite.
#[cfg(unix)]
#[test]
fn r4_1_read_only_answers_do_not_rewrite_the_journal_on_the_answering_thread() {
    use std::os::unix::fs::MetadataExt;
    let mut run = PinnedRun::new();
    let state = tempfile::tempdir().unwrap();
    let journal = state.path().join("journal/approval-records.jsonl");
    run.registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(|_: &store_writer::StoreRecord| Ok(())),
        Some(&journal),
        store_writer::Retry::default(),
    );
    let exec = run.verify_turn("wf-r4-compaction");
    // Held open, so the first file's inode cannot be handed out again.
    let held = std::fs::File::open(&journal).unwrap();
    let before = held.metadata().unwrap().ino();
    for i in 0..60 {
        let (decision, _) = approve(&exec, &read_only_request(&format!("read-{i}")));
        assert!(
            matches!(decision, ApprovalDecision::AllowOnce),
            "{decision:?}"
        );
    }
    let after = std::fs::metadata(&journal).unwrap().ino();
    assert_eq!(
        before, after,
        "60 read-only answers replaced the journal file (temp file, fsync, rename) on the answering thread"
    );
}

/// R4-2. Two read-only answers of one turn run on two threads (the drivers decide on a thread of
/// their own). Each takes the turn's lock to count itself and journals its running summary
/// after letting go of it, so the one that counted second can journal first. The journal then
/// holds the lower count as the running summary, and a kill replays a summary that says 1
/// where the turn answered 2. Here the two calls come in the order the second thread can get
/// there: count 2, then count 1.
#[test]
fn r4_2_a_running_summary_that_is_journaled_late_does_not_replace_a_later_one() {
    let mut run = PinnedRun::new();
    let state = tempfile::tempdir().unwrap();
    let journal = state.path().join("journal/approval-records.jsonl");
    run.registry = ActiveTurnRegistry::recording_after_answers(
        Arc::new(|_: &store_writer::StoreRecord| Ok(())),
        Some(&journal),
        store_writer::Retry::default(),
    );
    let exec = run.verify_turn("wf-r4-order");
    let turn = run.registry.lock().values().next().cloned().unwrap();
    let key = (
        "shell.read".to_owned(),
        "Read files".to_owned(),
        DeciderKind::Rules,
    );
    turn.journal_readonly_summary(&key, (10, 2, 7));
    turn.journal_readonly_summary(&key, (10, 1, 3));
    // A kill: nothing finishes the turn. The next start reads the journal.
    drop(turn);
    drop(exec);
    drop(run);
    let (_, left) = store_writer::Journal::open(&journal).unwrap();
    let counts: Vec<u64> = left
        .iter()
        .filter(|r| r.payload["reasonCode"] == "read_only_summary")
        .map(|r| r.payload["count"].as_u64().unwrap())
        .collect();
    assert_eq!(
        counts,
        vec![2],
        "the turn answered 2 read-only calls; the replayed summary says {counts:?}"
    );
}

/// Asked as the drivers ask, through the execution context: the approval event, then the
/// decision. Returns whether it was allowed, and whether the attempt may now have changed
/// something (Tabby v0.1.48 round 2).
fn judged(exec: &TurnExecutionContext, req: &ApprovalRequest) -> (bool, bool) {
    exec.reset_tool_activity();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let allowed = exec.decide(req).is_allow();
    (allowed, exec.allowed_side_effects())
}

/// A read-only review that ran only reads may be handed to the next reviewer when its outcome
/// is unknown. A command the rules run as a read (`cat`, `git status`, `ls`) is a read; a
/// project check the rules run, or an edit they run on an editing turn, may change something.
#[test]
fn only_a_read_the_rules_run_leaves_the_attempt_read_only() {
    let run = PinnedRun::new();
    let exec = run.verify_turn("wf-judged");
    for (i, command) in ["cat src/server.js | head -5", "git status", "ls src"]
        .into_iter()
        .enumerate()
    {
        let req = ApprovalRequest {
            request_id: format!("read-{i}"),
            tool_name: "Bash".into(),
            input: json!({"command": command, "description": "read"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        };
        assert_eq!(judged(&exec, &req), (true, false), "{command}");
    }
    let read = ApprovalRequest {
        request_id: "read-file".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": run.root.join("src/server.js").display().to_string()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    assert_eq!(judged(&exec, &read), (true, false));
    // The project's checks run by the rules too, and may write (build output, a cache).
    assert_eq!(judged(&exec, &run.checks_request("checks-1")), (true, true));

    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let registry = written_after_answers(|_| {});
    let (_turn, exec, edit) = editing_turn(&registry, &root, "wf-judged-edit");
    assert_eq!(judged(&exec, &edit), (true, true));
}

/// Whatever a person allows may change something, even on a read-only step.
#[test]
fn a_call_a_person_allows_may_change_something() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let registry = written_after_answers(|_| {});
    let (turn, exec, _) = editing_turn(&registry, &root, "wf-judged-person");
    let exec = Arc::new(exec);
    let req = agent_question("ask-1");
    let (answered, answer) = std::sync::mpsc::channel();
    let asking = exec.clone();
    std::thread::spawn(move || {
        let _ = answered.send(judged(&asking, &req));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !turn.lock().pending.contains_key("ask-1") {
        assert!(Instant::now() < deadline, "the card was never put");
        std::thread::sleep(Duration::from_millis(5));
    }
    registry
        .respond(
            &turn.turn_id,
            "ask-1",
            ApprovalChoice::AllowOnce,
            None,
            "desktop",
        )
        .unwrap();
    assert_eq!(
        answer.recv_timeout(Duration::from_secs(5)).unwrap(),
        (true, true)
    );
}

/// Tabby v0.1.48 round 3: a command that reads and also runs the project's checks runs the
/// checks, which may write (build output, a cache), so the attempt is no longer read-only,
/// even when the reading part outranks the checks (a read outside the folder at 90 over
/// `test.run` at 30, which the rules run at dial 100). An in-folder read joined to the checks
/// is the control: the checks win it.
#[test]
fn a_read_joined_to_a_project_check_may_change_something() {
    let run = PinnedRun::new();
    for (i, (dial, command)) in [
        (100, "cat /etc/hosts && npm run test"),
        (75, "cat src/server.js && npm run test"),
    ]
    .into_iter()
    .enumerate()
    {
        let exec = run.verify_turn_at(&format!("wf-judged-compound-{i}"), dial);
        let req = ApprovalRequest {
            request_id: format!("compound-{i}"),
            tool_name: "Bash".into(),
            input: json!({"command": command, "description": "checks"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        };
        assert_eq!(judged(&exec, &req), (true, true), "{command}");
    }
}
