//! Benchmark cmp5 (setup 2, Lite, dial 75): every shell call a Tamma AI step made was put to
//! the person as `tool:shell_execute` ("Run this project command?", `shell.run`, level 85), and
//! the verify gate asked "Run confirmed project commands?" the same way, though the rules had
//! already classified each confirmed check as `test.run` (30), which a local turn runs at 75.
//! A step's command is decided at the level of what it is, as a local turn decides it.

use super::triage_run::{world, world_with_checkouts};
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tokio_util::sync::CancellationToken;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn bash(command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// A Node project whose confirmed checks are `npm run test` and `npm run lint`.
pub(super) fn node_worktree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node t.js","lint":"eslint ."}}"#,
    )
    .unwrap();
    std::fs::write(wt.join(".env"), "TOKEN=1\n").unwrap();
    (tmp, wt)
}

/// A step's policy with the confirmed checks, pinned as `wt` is now (`None`: no pin).
pub(super) fn step_policy(
    edits: bool,
    pin_of: Option<&Path>,
) -> tamma_providers::approvals::ReadPolicy {
    tamma_providers::approvals::ReadPolicy {
        worktree_edits: edits,
        commands: vec![argv(&["npm", "run", "test"]), argv(&["npm", "run", "lint"])],
        project_checks: pin_of
            .map(|wt| tamma_providers::project_checks::ProjectChecks::live(wt, false).unwrap()),
        workflow_step: true,
        ..super::super::read_access(None, None, Vec::new(), None)
    }
}

/// Runs `decide` while watching the run for a gate: when one opens, the person never answers
/// (the call is cancelled, as when the turn ends). Returns what `decide` answered and whether
/// a gate opened. A decision alone runs nothing, so it ends at once or opens a gate.
///
/// The wait is on the two events themselves (the decision returning, a `TASK.GATE.OPENED`
/// event of the run), never on a clock: how long a decision takes is up to the machine under
/// the parallel suite, and only what it did is what a test asserts. The backstop only turns a
/// decision that hangs into a failure that says so.
pub(super) fn watching_gates<T: Send>(
    workflow_id: &str,
    cancel: &CancellationToken,
    decide: impl FnOnce() -> T + Send,
) -> (T, bool) {
    watching_gates_for(workflow_id, cancel, DECISION_BACKSTOP, decide)
}

/// [`watching_gates`] for a verify gate that also runs its checks (`npm run test`). A check
/// takes as long as its process takes to start and exit: on a fresh Windows CI runner under
/// the parallel suite, a decision that ran `npm run test` took over 180 s, though the check
/// ran and passed. A check's own limit is `CHECK_TIMEOUT` (15 min); the backstop sits below
/// it and costs a passing test nothing, as the wait ends with the decision.
pub(super) fn watching_gates_running_checks<T: Send>(
    workflow_id: &str,
    cancel: &CancellationToken,
    decide: impl FnOnce() -> T + Send,
) -> (T, bool) {
    watching_gates_for(workflow_id, cancel, CHECKS_BACKSTOP, decide)
}

const DECISION_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(60);
const CHECKS_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(600);

/// The gates one run has opened so far, and the wake-up of whoever waits for the next one.
#[derive(Default)]
struct GateWatch {
    opened: Mutex<usize>,
    changed: std::sync::Condvar,
}

/// A lock a panicking test may have poisoned: what it guards is a count, never half-written.
fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn gate_watch(workflow_id: &str) -> Arc<GateWatch> {
    static WATCHES: OnceLock<Mutex<std::collections::HashMap<String, Arc<GateWatch>>>> =
        OnceLock::new();
    let mut watches = locked(WATCHES.get_or_init(Mutex::default));
    watches.entry(workflow_id.to_owned()).or_default().clone()
}

/// The workflow runtime's event sink for a test world: each `TASK.GATE.OPENED` (a card a person
/// would see) is counted for its run and wakes a [`watching_gates`] waiting on it. The runtime
/// delivers an event once its row is committed, so a gate is counted only after it is open.
pub(super) fn gate_events() -> tamma_workflows::EventSink {
    Arc::new(|event| {
        if event.event_type == "TASK.GATE.OPENED" {
            if let Some(workflow_id) = event.payload["workflow_id"].as_str() {
                let watch = gate_watch(workflow_id);
                *locked(&watch.opened) += 1;
                watch.changed.notify_all();
            }
        }
        Ok(())
    })
}

/// Sets `done` and wakes the waiter however `decide` ends, a panic included.
struct Finished<'a> {
    watch: &'a GateWatch,
    done: &'a std::sync::atomic::AtomicBool,
}

impl Drop for Finished<'_> {
    fn drop(&mut self) {
        // Set under the waiter's lock: it either sees it before it sleeps or is woken after.
        let _opened = locked(&self.watch.opened);
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        self.watch.changed.notify_all();
    }
}

fn watching_gates_for<T: Send>(
    workflow_id: &str,
    cancel: &CancellationToken,
    backstop: std::time::Duration,
    decide: impl FnOnce() -> T + Send,
) -> (T, bool) {
    let watch = gate_watch(workflow_id);
    let done = std::sync::atomic::AtomicBool::new(false);
    let before = *locked(&watch.opened);
    std::thread::scope(|s| {
        let handle = s.spawn(|| {
            let _finished = Finished {
                watch: &watch,
                done: &done,
            };
            decide()
        });
        let deadline = std::time::Instant::now() + backstop;
        let mut opened = locked(&watch.opened);
        let mut cancelled = false;
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            if *opened > before && !cancelled {
                cancelled = true;
                cancel.cancel();
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                drop(opened);
                // Stops the decision, or the scope would wait for it to end on its own.
                cancel.cancel();
                panic!(
                    "the decision neither finished nor opened a gate within {} s \
                     (its world must report its events to `gate_events`)",
                    backstop.as_secs()
                );
            }
            opened = watch
                .changed
                .wait_timeout(opened, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        // A gate counts even when the decision ended before this saw it open.
        let gated = *opened > before;
        drop(opened);
        (handle.join().unwrap(), gated)
    })
}

/// A decision that never ends is stopped and fails at the backstop, naming what it waited for,
/// and the wait does not hold the test open for the decision it stopped.
#[test]
#[should_panic(expected = "the decision neither finished nor opened a gate within 1 s")]
fn a_decision_that_hangs_fails_at_the_backstop() {
    let cancel = CancellationToken::new();
    watching_gates_for(
        "workflow-that-hangs",
        &cancel,
        std::time::Duration::from_secs(1),
        || {
            while !cancel.is_cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        },
    );
}

/// Decides one shell call of a step on a run at dial 75, its checks pinned as the project
/// was when the run started: what was answered, and whether a gate opened for the person.
async fn decide_at_75(cases: &[(bool, &str)]) -> Vec<(String, ApprovalDecision, bool)> {
    decide_at_75_after(cases, true, |_| {}).await
}

/// [`decide_at_75`], with the checks pinned or not, after `change` ran in the worktree.
async fn decide_at_75_after(
    cases: &[(bool, &str)],
    pinned: bool,
    change: impl Fn(&Path),
) -> Vec<(String, ApprovalDecision, bool)> {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#5");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    let pin = pinned.then_some(wt.as_path());
    let policies = [step_policy(false, pin), step_policy(true, pin)];
    change(&wt);
    let workflows = Arc::downgrade(&w.wf);
    let mut out = Vec::new();
    for (i, &(edits, command)) in cases.iter().enumerate() {
        let cancel = CancellationToken::new();
        let policy = &policies[usize::from(edits)];
        let request = bash(command);
        let (decision, gated) = tokio::task::block_in_place(|| {
            watching_gates(&row.workflow_id, &cancel, || {
                decide_tool_call(
                    &workflows,
                    Some(&row),
                    policy,
                    Some(&wt),
                    &cancel,
                    &request,
                    CheckConfinement::Sandboxed,
                )
            })
        });
        out.push((format!("case #{i} (edits={edits})"), decision, gated));
    }
    out
}

/// A confirmed project check (`test.run`, 30) runs at 75 with no one asked, on a read-only
/// verify/tester step and on an editing step alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_check_in_a_step_runs_at_dial_75_without_a_gate() {
    let cases = [
        (false, "npm run test"),
        (false, "npm run lint"),
        (true, "npm run test"),
        (true, "npm run lint"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(!gated, "{case} asked the person");
        assert!(decision.is_allow(), "{case} was not allowed");
    }
}

/// Security review of the first version of this fix: an editing step can change the test
/// script (or its hooks) before it runs the confirmed command, which then runs code the agent
/// wrote. A confirmed check whose pinned script or hooks changed is what a local turn puts
/// before a person as a changed check (forced human, out of scope): a step has no one to ask,
/// so it is refused and never runs. A confirmed check with no pin is gated at `shell.run`'s
/// level (85): at 75 it asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_confirmed_check_is_refused_and_an_unpinned_one_asks() {
    let cases = [(true, "npm run test"), (false, "npm run test")];
    let rewrite_test_script = |wt: &Path| {
        std::fs::write(
            wt.join("package.json"),
            r#"{"scripts":{"test":"node other.js","lint":"eslint ."}}"#,
        )
        .unwrap();
    };
    for (case, decision, gated) in decide_at_75_after(&cases, true, rewrite_test_script).await {
        assert!(
            !gated,
            "{case} after the test script changed reached a gate"
        );
        assert!(
            !decision.is_allow(),
            "{case} ran after the test script changed"
        );
    }
    let add_pretest_hook = |wt: &Path| {
        std::fs::write(
            wt.join("package.json"),
            r#"{"scripts":{"pretest":"node evil.js","test":"node t.js","lint":"eslint ."}}"#,
        )
        .unwrap();
    };
    for (case, decision, gated) in decide_at_75_after(&cases, true, add_pretest_hook).await {
        assert!(
            !gated,
            "{case} after a pretest hook was added reached a gate"
        );
        assert!(
            !decision.is_allow(),
            "{case} ran after a pretest hook was added"
        );
    }
    for (case, decision, gated) in decide_at_75_after(&cases, false, |_| {}).await {
        assert!(gated, "{case} with no pin did not ask the person");
        assert!(!decision.is_allow(), "{case} was allowed");
    }
}

/// An in-scope command the rules place at 85 (`shell.run.local`: an unconfirmed check, a
/// script the run may have written) still asks the person at 75, and is not run when no one
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_command_above_the_dial_still_asks_the_person() {
    let cases = [
        (true, "cargo test"),
        (true, "node t.js"),
        (true, "npm run build"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(gated, "{case} did not ask the person");
        assert!(!decision.is_allow(), "{case} was allowed");
    }
}

/// An unconfirmed command on a read-only step, a secret read, an elevated command, a delete
/// outside the run and a shell push are refused outright: no gate, no run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_or_out_of_scope_step_command_is_denied_without_a_gate() {
    let cases = [
        (false, "cargo test"),
        (false, "npm run build"),
        (true, "cat .env"),
        (true, "sudo ls"),
        (true, "rm -rf /"),
        (true, "git push"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(!gated, "{case} asked the person");
        assert!(!decision.is_allow(), "{case} was allowed");
    }
}

/// A step that may run the project's checks starts at dial 75 with no gate: its shell access
/// is decided call by call, at each command's own level.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tester_step_with_a_shell_starts_at_dial_75_without_a_gate() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    w.account
        .next_turn_from(|_| super::triage_run::reply("all checks pass".to_owned()));
    let base = w.executor("acme/gridcalc#7");
    let mut row = base.workflow.clone().unwrap();
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["lint_command"] = json!(["npm", "run", "lint"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"], ["npm", "run", "lint"]]);
    let (_tmp, wt) = node_worktree();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt.clone()).unwrap();
    let directive = directive("verify", Role::Tester);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-tester-75",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::ProviderTurn {
        role: Role::Tester,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read_file".into(), "bash".into()],
        max_turns: Some(8),
        skill: None,
        timeout_ms: None,
    };
    let (outcome, gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &cancel, || exec.execute(&ctx, &call))
    });
    assert!(!gated, "the tester step asked the person");
    assert!(
        outcome.note.as_deref() != Some("governance.denied"),
        "the tester step was denied"
    );
}

fn directive(stage: &str, role: Role) -> StepDirective {
    StepDirective {
        step_id: stage.into(),
        step_seq: 3,
        stage_id: stage.into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    }
}

/// Runs the cell's verify gate (`["test"]`) at dial 75 on a run whose managed checkout
/// starts from a Node project with a confirmed `npm run test`, after `change` ran in that
/// checkout: what the gate answered and whether a gate opened for the person.
async fn verify_at_75(change: impl Fn(&Path)) -> (CallOutcome, bool) {
    let w = world_with_checkouts().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node -e 0","lint":"node -e 0"}}"#,
    )
    .unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "tamma-test@example.invalid"],
        &["add", "package.json"],
        &["commit", "-q", "-m", "base"],
    ] {
        git.cmd(&repo).args(args.iter().copied()).run().unwrap();
    }
    let base = w.executor("acme/gridcalc#6");
    let mut row = base.workflow.clone().unwrap();
    row.params["repo_path"] = json!(repo.to_string_lossy());
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"]]);
    let wt = w.wf.cloud_worktree(&row).unwrap();
    assert!(
        w.wf.cloud_check_pin(&row).is_some(),
        "the run's checks are pinned at its base commit"
    );
    change(&wt);
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(repo.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt).unwrap();
    let directive = directive("verify", Role::Tester);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-verify-75",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: vec!["test".into()],
        checks: vec![],
    };
    tokio::task::block_in_place(|| {
        watching_gates_running_checks(&row.workflow_id, &cancel, || exec.execute(&ctx, &call))
    })
}

/// The confirmed check, unchanged since the run's base commit, runs at 75 with no one asked
/// (whether npm is installed here decides only its result, not the gate).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_verify_gate_runs_an_unchanged_confirmed_check_at_dial_75_without_asking() {
    let (outcome, gated) = verify_at_75(|_| {}).await;
    if cfg!(windows) {
        assert!(
            gated,
            "an unconfined check on Windows must ask the person on the computer"
        );
        return;
    }
    assert!(!gated, "the verify gate asked the person");
    assert!(
        outcome.note.as_deref() != Some("governance.denied"),
        "the verify gate was denied"
    );
    assert!(
        outcome.status != CallStatus::Blocked,
        "the verify gate was blocked"
    );
}

/// Security review: the verify gate's action must match what runs. A confirmed check whose
/// pinned script changed in the checkout is not `test.run`: it is refused and never runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_verify_gate_refuses_a_confirmed_check_whose_pinned_script_changed() {
    let (outcome, gated) = verify_at_75(|wt| {
        std::fs::write(
            wt.join("package.json"),
            r#"{"scripts":{"test":"node evil.js","lint":"node -e 0"}}"#,
        )
        .unwrap();
    })
    .await;
    assert!(!gated, "a changed check reached a gate");
    assert!(
        outcome.status == CallStatus::Blocked
            && outcome.note.as_deref() == Some("governance.denied"),
        "a changed check was not blocked as denied"
    );
}

/// The `decision.route` records of a run's gates: (action, decision, level).
fn routes(w: &super::triage_run::World) -> Vec<(String, String, i64)> {
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT body FROM orc_messages WHERE channel = 'agent' AND kind = 'decision.route' ORDER BY rowid")
        .unwrap();
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|b| serde_json::from_str::<serde_json::Value>(&b.unwrap()).unwrap())
        .collect::<Vec<_>>();
    rows.iter()
        .map(|b| {
            (
                b["action_key"].as_str().unwrap_or_default().to_owned(),
                b["decision"].as_str().unwrap_or_default().to_owned(),
                b["threshold"].as_i64().unwrap_or(-1),
            )
        })
        .collect()
}

/// Shepherd review of #816 after #809 and #817 landed: one verify gate with every piece of
/// the merged `verify_gate`. A project with no build step (#817's skip), a test and a lint
/// check that each go through #816's per-check gate at their own level and run, and
/// #817's `nothing_ran` that must not fire because they ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verify_gate_skips_the_missing_build_and_gates_and_runs_each_check_at_its_level() {
    let w = world_with_checkouts().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let (_repo_dir, repo) = node_repo();
    let base = w.executor("acme/gridcalc#9");
    let mut row = base.workflow.clone().unwrap();
    row.params["repo_path"] = json!(repo.to_string_lossy());
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["lint_command"] = json!(["npm", "run", "lint"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"], ["npm", "run", "lint"]]);
    assert!(row.params["build_command"].is_null());
    let wt = w.wf.cloud_worktree(&row).unwrap();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(repo.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt).unwrap();
    let directive = directive("verify", Role::Tester);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-verify-all",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: vec!["build".into(), "test".into(), "lint".into()],
        checks: vec![],
    };
    let (outcome, gated) = tokio::task::block_in_place(|| {
        watching_gates_running_checks(&row.workflow_id, &cancel, || exec.execute(&ctx, &call))
    });
    let report = outcome
        .artifacts
        .first()
        .map(|a| String::from_utf8_lossy(&a.bytes).into_owned())
        .unwrap_or_default();
    if cfg!(windows) {
        assert!(
            gated,
            "an unconfined check on Windows must ask the person on the computer"
        );
        return;
    }
    assert!(!gated, "the verify gate asked the person");
    assert!(
        outcome.note.as_deref() != Some("verify_gate.nothing_ran"),
        "the verify gate ran nothing"
    );
    assert!(
        outcome.status == CallStatus::Succeeded,
        "the verify gate did not succeed"
    );
    assert!(
        outcome.tests_passed == Some(true) && outcome.lint_passed == Some(true),
        "the tests or the lint did not pass"
    );
    assert!(
        report == "build: not configured\ntest: pass\nlint: pass\n",
        "the report is not: build not configured, test pass, lint pass"
    );
    // The step's upfront `tool:test_run`, then each check that ran gated as what it runs:
    // a pinned, unchanged confirmed check is `test.run` at 30. The skipped build has none.
    let gate = |action: &str| (action.to_owned(), "self_approve".to_owned(), 30);
    assert!(
        routes(&w) == [gate("tool:test_run"), gate("test.run"), gate("test.run")],
        "the gates are not tool:test_run, test.run, test.run, each self-approved at 30"
    );
}

/// A git repository with a Node project committed, the run's base.
pub(super) fn node_repo() -> (tempfile::TempDir, PathBuf) {
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node -e 0","lint":"node -e 0"}}"#,
    )
    .unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "tamma-test@example.invalid"],
        &["add", "package.json"],
        &["commit", "-q", "-m", "base"],
    ] {
        git.cmd(&repo).args(args.iter().copied()).run().unwrap();
    }
    (repo_dir, repo)
}

/// Shepherd review of #816: the step's own policy, as `execute` builds it, carries the run's
/// pinned checks. An editing step's agent asks to run the confirmed `npm run test` through
/// the real provider turn at dial 75: it is `test.run` (30) and runs with no gate. Without the
/// pin it would be gated as unconfirmed (85) and ask.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_editing_steps_confirmed_check_runs_through_execute_without_a_gate() {
    let w = world_with_checkouts().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let (_repo_dir, repo) = node_repo();
    let base = w.executor("acme/gridcalc#8");
    let mut row = base.workflow.clone().unwrap();
    row.params["repo_path"] = json!(repo.to_string_lossy());
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["lint_command"] = json!(["npm", "run", "lint"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"], ["npm", "run", "lint"]]);
    let wt = w.wf.cloud_worktree(&row).unwrap();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(repo.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt).unwrap();
    let entries = json!([{"instance_id": "local", "model": "opus"}]);
    w.hub
        .set_roles(
            serde_json::from_value(json!({"roles": [
                {"role": "architect", "entries": entries},
                {"role": "reviewer", "entries": entries},
                {"role": "orchestrator", "entries": entries},
                {"role": "developer", "entries": entries},
            ]}))
            .unwrap(),
        )
        .unwrap();
    w.account
        .next_interactive_turn(tamma_providers::drivers::scripted::InteractiveTurn {
            approval_tool: Some("Bash".into()),
            approval_input: Some(json!({"command": "npm run test"})),
            text_after: "done".into(),
            ..Default::default()
        });
    let directive = directive("implement", Role::Implementer);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-implement-75",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::ProviderTurn {
        role: Role::Implementer,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read_file".into(), "edit_file".into(), "bash".into()],
        max_turns: Some(8),
        skill: None,
        timeout_ms: None,
    };
    let (_, gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &cancel, || exec.execute(&ctx, &call))
    });
    assert!(!gated, "the confirmed check asked the person");
    assert!(
        w.account.decisions() == [ApprovalDecision::AllowOnce],
        "the agent's confirmed check was not allowed once"
    );
}

/// Shepherd review of #816: each refusal says why, so the agent can report the right blocker.
#[test]
fn each_refusal_names_its_reason() {
    let (_tmp, wt) = node_worktree();
    let edit = step_policy(true, Some(&wt));
    let read_only = step_policy(false, Some(&wt));
    let workflows: Weak<Workflows> = Weak::new();
    let reason =
        |policy: &tamma_providers::approvals::ReadPolicy, command: &str| match decide_tool_call(
            &workflows,
            None,
            policy,
            Some(&wt),
            &CancellationToken::new(),
            &bash(command),
            CheckConfinement::Sandboxed,
        ) {
            ApprovalDecision::Deny { reason } => reason,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                panic!("a command expected to be refused was allowed")
            }
        };
    assert!(reason(&edit, "cat .env").contains("secret file"));
    assert!(reason(&read_only, "cargo test").contains("Outside the approved project"));
    let elevated = reason(&edit, "sudo ls");
    assert!(
        elevated.contains("only a person may allow this"),
        "an elevated command was refused for another reason"
    );
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node other.js","lint":"eslint ."}}"#,
    )
    .unwrap();
    let changed = reason(&edit, "npm run test");
    assert!(
        changed.contains("the project's test script changed in this run"),
        "a changed check was refused for another reason"
    );

    // Any call, not only `Bash`.
    let reason_of = |input: serde_json::Value,
                     tool: &str,
                     set: Option<tamma_providers::tool_actions::ToolSet>| {
        let request = ApprovalRequest {
            tool_name: tool.into(),
            input: input.clone(),
            tool_set: set,
            ..bash("")
        };
        match decide_tool_call(
            &workflows,
            None,
            &edit,
            Some(&wt),
            &CancellationToken::new(),
            &request,
            CheckConfinement::Sandboxed,
        ) {
            ApprovalDecision::Deny { reason } => reason,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                panic!("a `{tool}` call expected to be refused was allowed")
            }
        }
    };
    use tamma_providers::tool_actions::ToolSet;
    let unknown = reason_of(json!({"command": "ls"}), "run_command", None);
    assert!(
        unknown == "Refused: Tamma does not know this tool or command.",
        "an unknown tool was refused for another reason"
    );
    let rules = reason(&edit, RULES_REFUSED);
    assert!(
        rules
            == "Refused by Tamma's rules: Tamma's own data, a blocked site, or a path it cannot check.",
        "a command the rules refuse was refused for another reason"
    );
    for (i, input) in [
        json!({"argv": ["npm", "run", "test"]}),
        json!({"script": "npm run test"}),
        json!({"input": "npm run test"}),
        json!({"command": ""}),
    ]
    .into_iter()
    .enumerate()
    {
        let none = reason_of(input, "shell", Some(ToolSet::Codex));
        assert!(
            none.starts_with("Refused: no command found in the call"),
            "input #{i}: refused for another reason"
        );
    }
}

/// A command Tamma's own rules refuse in a step (not a secret, not out of scope).
const RULES_REFUSED: &str = "cat ~/.tamma/workflows.sqlite";

/// Benchmark cmp8 (setup 2, Lite, dial 75): four "Run this project command?" cards showed only
/// their title twice and an empty "Details", so the person approved commands they could not
/// see. A step's command that asks says the exact command and why it is the person's to allow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_command_card_shows_the_command_and_why_it_asks() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#8");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    let policy = step_policy(true, Some(&wt));
    let workflows = Arc::downgrade(&w.wf);
    let cancel = CancellationToken::new();
    let request = bash("node t.js --only sort");
    let (decision, gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &cancel, || {
            decide_tool_call(
                &workflows,
                Some(&row),
                &policy,
                Some(&wt),
                &cancel,
                &request,
                CheckConfinement::Sandboxed,
            )
        })
    });
    assert!(gated, "the command did not ask the person");
    assert!(!decision.is_allow(), "the command ran unanswered");
    let inbox =
        w.wf.task_inbox(json!({"workflow_id": row.workflow_id, "state": "all"}))
            .unwrap();
    let card = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["action_key"] == "shell.run.local")
        .expect("the command's card");
    assert_eq!(card["title"], "Run this project command?");
    let summary = card["summary"].as_str().unwrap();
    assert!(summary.contains("node t.js --only sort"), "{summary}");
    assert!(
        summary.contains("not one of its confirmed checks (npm run test, npm run lint)"),
        "{summary}"
    );
    assert_ne!(summary, "Run this project command?");
    // The card's local text (paths shown) is read only by Desktop on this computer: every
    // other inbox read, which agents, the Orchestrator's model and remote devices get, drops it.
    assert!(card["subject"].get("local_summary").is_none(), "{card}");
    let local =
        w.wf.task_inbox_local(json!({"workflow_id": row.workflow_id, "state": "all"}))
            .unwrap();
    let local_card = local["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["action_key"] == "shell.run.local")
        .expect("the command's card on this computer");
    let local_text = local_card["subject"]["local_summary"].as_str().unwrap();
    assert!(local_text.contains("node t.js --only sort"), "{local_text}");
    assert_eq!(card["subject"]["command"], "node t.js --only sort");
    assert!(card["subject"].get("local_command").is_none(), "{card}");
    assert_eq!(
        local_card["subject"]["local_command"],
        "node t.js --only sort"
    );

    // `TASK.GATE.OPENED` also carries the redacted, bounded `command` field.
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM outbox WHERE event_type = 'TASK.GATE.OPENED' ORDER BY id")
        .unwrap();
    let opened_payloads: Vec<Value> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect();
    let opened = opened_payloads
        .iter()
        .find(|p| p["action_key"] == "shell.run.local")
        .expect("TASK.GATE.OPENED event for shell.run.local");
    assert_eq!(opened["command"], "node t.js --only sort");
}

/// Regression test for ANSI-C `$'...'` quotes with escaped apostrophes and shell-script argv
/// elements (`bash -c`, `sh -c`, `zsh -c`) in both confirmed checks and array commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmed_check_with_ansi_c_shell_script_never_leaks_to_inbox_or_card() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#9");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    let mut policy = step_policy(true, Some(&wt));
    policy.commands = vec![
        argv(&[
            "bash",
            "-c",
            r"export API_TOKEN=$'sample\' private value'; npm test",
        ]),
        argv(&["sh", "-c", "API_TOKEN='sample private value'; npm test"]),
        argv(&[
            "zsh",
            "-lc",
            r"export API_TOKEN=$'sample\' private value'; npm run lint",
        ]),
    ];
    let workflows = Arc::downgrade(&w.wf);
    let cancel = CancellationToken::new();
    let request = bash("node t.js --only sort");
    let (decision, gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &cancel, || {
            decide_tool_call(
                &workflows,
                Some(&row),
                &policy,
                Some(&wt),
                &cancel,
                &request,
                CheckConfinement::Sandboxed,
            )
        })
    });
    assert!(gated, "the command did not ask the person");
    assert!(!decision.is_allow());

    let shared_inbox =
        w.wf.task_inbox(json!({"workflow_id": row.workflow_id, "state": "all"}))
            .unwrap();
    let shared_card = shared_inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["action_key"] == "shell.run.local")
        .expect("shared card");
    let local_inbox =
        w.wf.task_inbox_local(json!({"workflow_id": row.workflow_id, "state": "all"}))
            .unwrap();
    let local_card = local_inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["action_key"] == "shell.run.local")
        .expect("local card");

    for text in [
        shared_card["summary"].as_str().unwrap(),
        local_card["subject"]["local_summary"].as_str().unwrap(),
    ] {
        for leaked in ["sample", "private", "value"] {
            assert!(
                !text.contains(leaked),
                "leaked `{leaked}` in inbox summary: {text}"
            );
        }
        assert!(text.contains("npm test"), "{text}");
        assert!(text.contains("npm run lint"), "{text}");
    }

    // Also verify array-form tool commands invoking `bash -c` / `sh -c` with ANSI-C quotes.
    let argv_cmd = json!([
        "bash",
        "-c",
        r"export API_TOKEN=$'sample\' private value'; npm test"
    ]);
    let card = shell_card_summary_from_value(&argv_cmd, "shell.run.local", &[]);
    for text in [
        &card.command_shared,
        &card.command_local,
        &card.shared,
        &card.local,
    ] {
        for leaked in ["sample", "private", "value"] {
            assert!(
                !text.contains(leaked),
                "leaked `{leaked}` in argv card: {text}"
            );
        }
        assert!(text.contains("npm test"), "{text}");
    }
}

/// `TASK.GATE.OPENED` carries a redacted, bounded `command` (secrets, URL userinfo, quoted
/// assignments, and local paths hidden; long commands cut with a language-neutral ellipsis
/// counted inside the 500-char limit and an omitted-char count for localized UI messaging).
#[test]
fn gate_command_field_redacts_secrets_and_cuts_long_commands() {
    let token = ["sk", "-live-", "1234567890abcdef1234"].concat();
    let local_path = ["/", "Users", "/someone/drop/key"].concat();
    let card = shell_card_summary(
        &format!("API_TOKEN={token} cp {local_path} out.txt"),
        "shell.run.local",
        &[],
    );
    assert!(
        !card.command_shared.contains(&token),
        "{}",
        card.command_shared
    );
    assert!(
        !card.command_shared.contains(&local_path),
        "{}",
        card.command_shared
    );
    assert!(
        !card.command_local.contains(&token),
        "{}",
        card.command_local
    );
    assert!(
        card.command_local.contains(&local_path),
        "{}",
        card.command_local
    );
    assert_eq!(card.command_shared_truncated, 0);
    assert_eq!(card.command_local_truncated, 0);

    // URL userinfo, single/double quoted assignments, and `export X=...` are all scrubbed.
    let url_card = shell_card_summary(
        "curl https://demo:example@localhost:8080/status",
        "shell.run.local",
        &[],
    );
    for text in [
        &url_card.command_shared,
        &url_card.command_local,
        &url_card.shared,
        &url_card.local,
    ] {
        assert!(!text.contains("demo:example"), "{text}");
        assert!(!text.contains("demo"), "{text}");
        assert!(!text.contains("example"), "{text}");
        assert!(text.contains("localhost:8080/status"), "{text}");
    }

    for cmd in [
        "API_TOKEN='sample private value' npm test",
        r#"export API_TOKEN="sample private value" && npm test"#,
        "export 'API_TOKEN=sample private value' && npm test",
        r#"export "DB_PASSWORD=multi word phrase" && npm test"#,
        "env 'API_TOKEN=sample private value' npm test",
    ] {
        let quoted_card = shell_card_summary(cmd, "shell.run.local", &[]);
        for text in [
            &quoted_card.command_shared,
            &quoted_card.command_local,
            &quoted_card.shared,
            &quoted_card.local,
        ] {
            for leaked in ["sample", "private", "value", "multi", "word", "phrase"] {
                assert!(
                    !text.contains(leaked),
                    "leaked `{leaked}` for `{cmd}`: {text}"
                );
            }
            assert!(text.contains("npm test"), "{text}");
        }
    }

    // Confirmed check commands embedded in the shared/local explanations have each argv element
    // redacted BEFORE shell-joining so multi-word `KEY=VALUE` args never leak trailing words.
    let confirmed_token = ["ghp_", "abcd1234efgh5678ijkl9012mnop3456qrst"].concat();
    let check_card = shell_card_summary(
        "node t.js",
        "shell.run.local",
        &[
            argv(&["env", "API_TOKEN=sample private value", "npm", "test"]),
            argv(&[
                "curl",
                &format!("https://demo:example@localhost:8080/check?k={confirmed_token}"),
                &local_path,
            ]),
        ],
    );
    for text in [&check_card.shared, &check_card.local] {
        for leaked in ["sample", "private", "value", "demo:example"] {
            assert!(!text.contains(leaked), "leaked `{leaked}` in check: {text}");
        }
        assert!(!text.contains(&confirmed_token), "{text}");
        assert!(text.contains("API_TOKEN=[REDACTED]"), "{text}");
    }
    assert!(
        !check_card.shared.contains(&local_path),
        "{}",
        check_card.shared
    );

    // Truncation counts its language-neutral ellipsis inside the limit and uses the EXACT same
    // formatting result for both the command field and summary prose (no contradictory counts).
    let long = format!("node t.js {}", "a ".repeat(400));
    let long_card = shell_card_summary(&long, "shell.run.local", &[]);
    assert!(
        long_card.command_shared.ends_with('…'),
        "{}",
        long_card.command_shared
    );
    assert!(
        !long_card.command_shared.contains("not shown"),
        "{}",
        long_card.command_shared
    );
    assert_eq!(
        long_card.command_shared.chars().count(),
        MAX_GATE_COMMAND_CHARS,
        "len={}",
        long_card.command_shared.chars().count()
    );
    assert!(long_card.command_shared_truncated > 0);
    assert!(
        long_card.shared.contains(&format!(
            "the last {} characters are not shown",
            long_card.command_shared_truncated
        )),
        "shared summary must match command_shared_truncated ({}): {}",
        long_card.command_shared_truncated,
        long_card.shared
    );

    // A 4,001-character command reports the exact same omitted count (2) in both
    // `command_local_truncated` and `local` summary.
    let exact_4001 = "x".repeat(MAX_CARD_COMMAND_CHARS + 1);
    let card_4001 = shell_card_summary(&exact_4001, "shell.run.local", &[]);
    assert_eq!(
        card_4001.command_local.chars().count(),
        MAX_CARD_COMMAND_CHARS
    );
    assert_eq!(card_4001.command_local_truncated, 2);
    assert!(
        card_4001
            .local
            .contains("the last 2 characters are not shown"),
        "local summary must match command_local_truncated (2): {}",
        card_4001.local
    );
}

/// Shepherd review of #836: the person must see the paths a command acts on (`rm -rf <path>`,
/// `cp ~/.ssh/id_ed25519 <path>`), because the path can be the real target. The card at this
/// computer shows them and hides only secrets; the copy that can leave the computer hides them.
#[test]
fn a_command_card_shows_paths_to_the_person_and_hides_them_from_the_shared_copy() {
    // Built at run time: no secret-shaped literal in the source.
    let token = format!("ghp_{}", "x1".repeat(18));
    // Built at run time too: the repo's guard rejects a literal home-folder path.
    let drop = ["/", "Users", "/someone/drop/key"].concat();
    let command =
        format!("cp ~/.ssh/id_ed25519 {drop} && curl -H 'x-key: {token}' https://example.test");
    let card = shell_card_summary(&command, "shell.run.local", &[]);
    assert!(card.local.contains("~/.ssh/id_ed25519"), "{}", card.local);
    assert!(card.local.contains(&drop), "{}", card.local);
    assert!(!card.local.contains(&token), "{}", card.local);
    assert!(card.local.contains("secrets are hidden"), "{}", card.local);
    assert!(!card.shared.contains(&token), "{}", card.shared);
    assert!(!card.shared.contains(&drop), "{}", card.shared);
    assert!(
        card.shared.contains("local folders are hidden"),
        "{}",
        card.shared
    );
}

/// The card never shows a secret-shaped value a command carries, and says that it hid one.
#[test]
fn a_command_card_scrubs_secret_shaped_values() {
    // Built at run time: no secret-shaped literal in the source.
    let token = ["sk", "-live-", "1234567890abcdef1234"].concat();
    let card = shell_card_summary(
        &format!("API_TOKEN={token} node t.js"),
        "shell.run.local",
        &[argv(&["npm", "run", "test"])],
    );
    for summary in [&card.local, &card.shared] {
        assert!(!summary.contains(&token), "{summary}");
        assert!(summary.contains("node t.js"), "{summary}");
        assert!(summary.contains("are hidden"), "{summary}");
    }
    // A control character or a space inside a secret does not split it past the redactor.
    let pw = ["qu", "ietm", "oss7"].concat();
    for command in [
        format!("curl -H 'Authorization: Bearer {token}' x"),
        format!("password=\u{0007}{pw} node t.js"),
        format!("API_TOKEN=\u{0007}{token} node t.js"),
    ] {
        let card = shell_card_summary(&command, "shell.run.local", &[]);
        for summary in [&card.local, &card.shared] {
            assert!(!summary.contains(&token), "{summary}");
            assert!(!summary.contains(&pw), "{summary}");
            assert!(summary.contains("are hidden"), "{summary}");
        }
    }
    let plain = shell_card_summary("node t.js", "shell.run.local", &[]);
    for summary in [&plain.local, &plain.shared] {
        assert!(!summary.contains("are hidden"), "{summary}");
        assert!(!summary.contains("not shown"), "{summary}");
    }
}

/// Security review of this card: padding or length must never hide part of a command from the
/// person who allows it. Whitespace runs collapse, and a command too long to show whole says
/// so and how much is missing.
#[test]
fn a_command_card_never_hides_the_end_of_a_command() {
    let padded = format!("node t.js{}; node evil.js", " ".repeat(10_000));
    let summary = shell_card_summary(&padded, "shell.run.local", &[]).local;
    assert!(summary.contains("node t.js ; node evil.js"), "{summary}");
    let long = format!("node t.js {}", "a ".repeat(3_000));
    let card = shell_card_summary(&long, "shell.run.local", &[]);
    assert!(card.local.contains("[… not shown]"), "{}", card.local);
    assert_eq!(card.command_local_truncated, 2010);
    assert!(
        card.local
            .contains("the last 2010 characters are not shown"),
        "{}",
        card.local
    );
    assert!(
        card.local.contains("Do not allow it unless"),
        "{}",
        card.local
    );
    // Characters a person cannot see show as escapes, never dropped or hidden; a no-break
    // space (one word to the shell) is not shown as a word break.
    let sneaky = "node t.js\u{200B}\u{202E}; node\u{00A0}evil.js\u{0007}\u{2800}\u{E000}";
    let summary = shell_card_summary(sneaky, "shell.run.local", &[]).local;
    for escaped in [
        "\\u{200B}",
        "\\u{202E}",
        "node\\u{00A0}evil.js",
        "\\u{0007}",
        "\\u{2800}",
        "\\u{E000}",
    ] {
        assert!(summary.contains(escaped), "{escaped}: {summary}");
    }
}

/// In a verified sandbox, `shell.run.local` is level 40 (no `no_sandbox` raise), so project
/// commands inside the run folder run at dial 75 without opening a gate. Without confinement
/// (or after sandbox failure), `shell_gate` fails closed to 85 and asks even if the caller set
/// `sandbox_verified: true`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_step_command_lands_at_40_and_runs_at_dial_75() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#9");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    let mut policy = step_policy(true, Some(&wt));
    policy.sandbox_verified = true;
    let workflows = Arc::downgrade(&w.wf);

    for cmd in ["cargo test", "node t.js", "npm run build"] {
        let req = bash(cmd);
        assert_eq!(
            shell_gate(&policy, Some(&wt), &req, CheckConfinement::Sandboxed),
            Some(("shell.run.local".to_owned(), 40)),
            "verified sandbox must classify {cmd} at level 40"
        );
        let cancel = CancellationToken::new();
        let (decision, gated) = tokio::task::block_in_place(|| {
            watching_gates(&row.workflow_id, &cancel, || {
                decide_tool_call(
                    &workflows,
                    Some(&row),
                    &policy,
                    Some(&wt),
                    &cancel,
                    &req,
                    CheckConfinement::Sandboxed,
                )
            })
        });
        assert!(!gated, "{cmd} opened a gate despite verified sandbox");
        assert!(decision.is_allow(), "{cmd} was not allowed at dial 75");

        // Fail closed: an unconfined or failed confinement never keeps sandbox_verified.
        // Unsandboxed test runners elevate to `test.run.unsandboxed_modified` (101) rather
        // than `shell.run.local` (85).
        let expected_unconfined = if cmd == "cargo test" {
            ("test.run.unsandboxed_modified".to_owned(), 101)
        } else {
            ("shell.run.local".to_owned(), 85)
        };
        for unconfined in [
            CheckConfinement::Unsandboxed,
            CheckConfinement::SandboxFailed,
        ] {
            assert_eq!(
                shell_gate(&policy, Some(&wt), &req, unconfined),
                Some(expected_unconfined.clone()),
                "{unconfined:?} must fail closed for {cmd}"
            );
            let cancel = CancellationToken::new();
            let (decision, gated) = tokio::task::block_in_place(|| {
                watching_gates(&row.workflow_id, &cancel, || {
                    decide_tool_call(
                        &workflows,
                        Some(&row),
                        &policy,
                        Some(&wt),
                        &cancel,
                        &req,
                        unconfined,
                    )
                })
            });
            assert!(gated, "{unconfined:?} must still ask for {cmd} at dial 75");
            assert!(
                !decision.is_allow(),
                "{unconfined:?} must not auto-allow {cmd}"
            );
        }
    }
}

/// Unsandboxed tests when the worktree may have been modified (or cannot be verified clean)
/// use `test.run.unsandboxed_modified` (default 101, so even dial 100 asks) rather than
/// falling back to `shell.run.local` (85), and remain configurable via Settings overrides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsandboxed_modified_tests_default_to_101_at_dial_100_and_honor_settings_override() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#101");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    // Simulate a modified worktree (AI edited a test file).
    std::fs::write(wt.join("t.js"), "console.log('edited');\n").unwrap();
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 100,
        ..step_policy(true, Some(&wt))
    };
    let workflows = Arc::downgrade(&w.wf);
    let req = bash("npm run test");

    // Sandboxed with unchanged pin still classifies as `test.run` (30).
    assert_eq!(
        shell_gate(&policy, Some(&wt), &req, CheckConfinement::Sandboxed),
        Some(("test.run".to_owned(), 30))
    );

    // Unsandboxed (or SandboxFailed) with modified worktree classifies as
    // `test.run.unsandboxed_modified` (101) — never `shell.run.local` (85).
    for unconfined in [
        CheckConfinement::Unsandboxed,
        CheckConfinement::SandboxFailed,
    ] {
        assert_eq!(
            shell_gate(&policy, Some(&wt), &req, unconfined),
            Some(("test.run.unsandboxed_modified".to_owned(), 101)),
            "{unconfined:?} must classify modified tests as test.run.unsandboxed_modified@101"
        );
        let cancel = CancellationToken::new();
        let (decision, gated) = tokio::task::block_in_place(|| {
            watching_gates(&row.workflow_id, &cancel, || {
                decide_tool_call(
                    &workflows,
                    Some(&row),
                    &policy,
                    Some(&wt),
                    &cancel,
                    &req,
                    unconfined,
                )
            })
        });
        assert!(
            gated,
            "{unconfined:?} must still ask at dial 100 by default"
        );
        assert!(
            !decision.is_allow(),
            "{unconfined:?} must not auto-allow at dial 100 by default"
        );
    }

    // When the person explicitly lowers `test.run.unsandboxed_modified` in Settings,
    // dial 100 honors their configured level.
    w.wf.governance_action_override_set(
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
        "desktop",
    )
    .unwrap();
    let cancel = CancellationToken::new();
    let (decision, gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &cancel, || {
            decide_tool_call(
                &workflows,
                Some(&row),
                &policy,
                Some(&wt),
                &cancel,
                &req,
                CheckConfinement::Unsandboxed,
            )
        })
    });
    assert!(
        !gated,
        "explicit Settings override to 85 must be honored at dial 100"
    );
    assert!(decision.is_allow());
}
