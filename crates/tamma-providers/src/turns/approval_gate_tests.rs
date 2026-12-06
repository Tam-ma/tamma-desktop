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
    root: std::path::PathBuf,
    registry: ActiveTurnRegistry,
    /// What the turn sent to the store, by event type.
    stored: Arc<Mutex<Vec<&'static str>>>,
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
        Self {
            _tmp: tmp,
            root,
            registry: ActiveTurnRegistry::new(Arc::new(move |e: ProviderEvent| {
                sink.lock().unwrap().push(e.event_type)
            })),
            stored,
            engine: Arc::default(),
        }
    }

    /// A verify step's turn: read-only, its declared checks pinned at the commit.
    fn verify_turn(&self, workflow: &str) -> TurnExecutionContext {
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
            dial: 75,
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
        let r = self.root.display();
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
    let stored = run.stored.lock().unwrap().clone();
    assert!(stored.len() <= 1, "store appends: {stored:?}");
    assert_eq!(at_ask, 1, "classifier runs when asked");
    // The rules' allow is checked again when the call is dispatched (the request may have
    // changed under it since the ask): one run more, no more.
    assert_eq!(at_dispatch, 1, "classifier runs at dispatch");
    assert!(spawns <= 4, "{spawns} git processes");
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
    let registry =
        ActiveTurnRegistry::recording_after_answers(Arc::new(move |e: ProviderEvent| {
            if e.event_type == DECISION_MADE_EVENT {
                // The store's writer is stuck until the test lets it go.
                let _ = blocked.lock().unwrap().recv();
                sink.lock()
                    .unwrap()
                    .push(e.payload["requestId"].to_string());
            }
        }));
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
    let stored = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let sink = stored.clone();
    let registry =
        ActiveTurnRegistry::recording_after_answers(Arc::new(move |e: ProviderEvent| {
            // A slow store: each record takes a while to write.
            std::thread::sleep(Duration::from_millis(50));
            sink.lock().unwrap().push(e.event_type);
        }));
    let (turn, exec, req) = editing_turn(&registry, &root, "wf-finish");
    assert!(matches!(
        approve(&exec, &req).0,
        ApprovalDecision::AllowOnce
    ));
    ActiveTurnRegistry::finish(&turn, &Ok(json!({ "status": "completed" })));
    let stored = stored.lock().unwrap().clone();
    assert!(stored.contains(&DECISION_MADE_EVENT), "{stored:?}");
    assert_eq!(stored.last(), Some(&ev::TURN_STREAMED), "{stored:?}");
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

/// The loose bound a debug build on a busy CI machine keeps: the median of 21 approvals of
/// g46-2 within 250 ms, none a second or more. The other tests of this crate run alongside it
/// and can crowd out one round, so it takes the best of up to three rounds; a change that slows
/// the approval past the bound fails all three.
#[test]
fn an_approval_the_rules_run_is_answered_quickly() {
    let within =
        |d: &[Duration]| d[10] <= Duration::from_millis(250) && d[20] < Duration::from_secs(1);
    let mut rounds = Vec::new();
    for _ in 0..3 {
        let delays = g46_2_delays(21);
        let ok = within(&delays);
        rounds.push(delays);
        if ok {
            return;
        }
    }
    let summary: Vec<_> = rounds.iter().map(|d| (d[10], d[20])).collect();
    panic!("median and slowest of each round: {summary:?}");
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
