//! #1008: a step's call refused because one of its checks ran out of time says so, from the
//! classification that refused it, instead of "outside the approved project worktree". The
//! deadline is already past when the call is decided: no sleep, no load.

use super::shell_approvals::{bash, node_repo, step_policy};
use super::*;
use tokio_util::sync::CancellationToken;

/// `policy` with its walk deadline already past: every check that looks at the clock stops.
fn out_of_time(
    policy: &tamma_providers::approvals::ReadPolicy,
) -> tamma_providers::approvals::ReadPolicy {
    tamma_providers::approvals::ReadPolicy {
        walk_deadline: Some(std::time::Instant::now()),
        ..policy.clone()
    }
}

#[test]
fn a_read_whose_check_ran_out_of_time_is_refused_as_that() {
    let (_dir, repo) = node_repo();
    let quiet = step_policy(true, Some(&repo));
    let call = bash("git diff --check");

    // With time, the read is in the step's bounds and nothing ran out of time.
    let with_time = quiet.classify("", "", Some(&repo), &call);
    assert!(
        with_time.out_of_time.is_none(),
        "a check ran out of time with no deadline set"
    );
    assert!(
        super::super::bounded_classification(&quiet, Some(&repo), &call).is_some(),
        "`git diff --check` in the run's repository is not in the step's bounds"
    );

    // Past its deadline, a check stops and fails closed, and the classification says which.
    let late = out_of_time(&quiet);
    let classified = late.classify("", "", Some(&repo), &call);
    let check = classified
        .out_of_time
        .expect("a check past its deadline did not say it ran out of time");

    let reason = match decide_tool_call(
        &Weak::new(),
        None,
        &late,
        Some(&repo),
        &CancellationToken::new(),
        &call,
        CheckConfinement::Sandboxed,
    ) {
        ApprovalDecision::Deny { reason } => reason,
        ApprovalDecision::AllowOnce => panic!("a call whose check ran out of time was allowed"),
    };
    assert!(
        reason.starts_with("Refused: Tamma could not check this call in time"),
        "the refusal does not say time ran out: {reason}"
    );

    // The reason is the refusing classification's, never a second one's.
    assert_eq!(
        refusal(&late, Some(&repo), &call, &classified).reason,
        out_of_time_refusal(check),
    );
}

#[test]
fn a_held_call_whose_check_ran_out_of_time_is_refused_as_that() {
    let (_dir, repo) = node_repo();
    let late = out_of_time(&step_policy(true, Some(&repo)));
    let classified = late.classify("", "", Some(&repo), &bash("git diff --check"));
    let check = classified
        .out_of_time
        .expect("a check past its deadline did not say it ran out of time");
    let winning =
        tamma_decide::decision::DecisionModule::with_rules(late.dial).preview(&classified.request);
    assert_eq!(
        held_refusal_message(
            &classified.request,
            &winning,
            classified.reason,
            classified.out_of_time,
        ),
        out_of_time_refusal(check),
    );
}

/// `call` classified with time, then marked as if one of its checks had run out of time.
fn classified_as_late(
    policy: &tamma_providers::approvals::ReadPolicy,
    repo: &std::path::Path,
    call: &ApprovalRequest,
) -> tamma_providers::approvals::Classified {
    let mut classified = policy.classify("", "", Some(repo), call);
    classified.out_of_time = Some(tamma_decide::matrix::OutOfTime::FolderWalk);
    classified
}

/// What each path tells the agent about `call`, refused with `classified`.
fn judged_and_held(
    policy: &tamma_providers::approvals::ReadPolicy,
    repo: &std::path::Path,
    call: &ApprovalRequest,
    classified: &tamma_providers::approvals::Classified,
) -> (String, String) {
    let judged = refusal(policy, Some(repo), call, classified).reason;
    let winning = tamma_decide::decision::DecisionModule::with_rules(policy.dial)
        .preview(&classified.request);
    let held = held_refusal_message(
        &classified.request,
        &winning,
        classified.reason,
        time_is_why(policy, Some(repo), call, classified),
    );
    (judged, held)
}

#[test]
fn a_secret_read_is_refused_as_secret_even_when_a_check_ran_out_of_time() {
    let (_dir, repo) = node_repo();
    std::fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    let policy = step_policy(true, Some(&repo));
    let call = bash("cat .env");
    let classified = classified_as_late(&policy, &repo, &call);

    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
    let (judged, held) = judged_and_held(&policy, &repo, &call, &classified);
    assert_eq!(judged, "Refused: this reads or writes a secret file.");
    assert!(held.contains("secret file"), "{held}");
    for reason in [judged, held] {
        assert!(
            !reason.contains("in time") && !reason.contains("Try it again"),
            "{reason}"
        );
    }
}

#[test]
fn a_secret_write_is_refused_as_a_write_even_when_a_check_ran_out_of_time() {
    let (_dir, repo) = node_repo();
    let policy = step_policy(true, Some(&repo));
    let call = ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Write".into(),
        input: serde_json::json!({"file_path": repo.join(".env"), "content": "TOKEN=1\n"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    let classified = classified_as_late(&policy, &repo, &call);
    assert!(
        classified
            .request
            .action
            .all_entries()
            .any(|e| e.action_id == "fs.read.secrets"),
        "{:?}",
        classified.request.action
    );

    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
    let (judged, held) = judged_and_held(&policy, &repo, &call, &classified);
    assert_eq!(judged, "Refused: this writes a secret file.");
    assert!(held.contains("secret"), "{held}");
    assert!(!held.contains("in time"), "{held}");
}

#[test]
fn a_changed_check_is_refused_as_changed_even_when_a_check_ran_out_of_time() {
    let (_dir, repo) = node_repo();
    let policy = step_policy(true, Some(&repo));
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node other.js","lint":"node -e 0"}}"#,
    )
    .unwrap();
    let call = bash("npm run test");
    let classified = classified_as_late(&policy, &repo, &call);

    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
    let (judged, held) = judged_and_held(&policy, &repo, &call, &classified);
    assert!(
        judged.contains("the project's test script changed in this run"),
        "{judged}"
    );
    for reason in [judged, held] {
        assert!(
            !reason.contains("in time") && !reason.contains("Try it again"),
            "{reason}"
        );
    }
}

// The held path (a call outside the step's allowlist), through its real call site.

use super::triage_run::{world, World};
use tamma_providers::driver::ApprovalHandler;
use tamma_providers::tool_allowlist::AllowlistGateContext;

/// An implement step's approvals in `repo`, for `workflow`.
fn step(w: &World, repo: &std::path::Path, workflow: Option<WorkflowRow>) -> BrainStepApprovals {
    BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow,
        policy: step_policy(true, Some(repo)),
        scope: Some(repo.to_path_buf()),
        cancel: CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    }
}

/// A gate whose own classification of `call` ran out of time (its walk deadline already past).
fn late_gate(
    step: &BrainStepApprovals,
    repo: &std::path::Path,
    call: &ApprovalRequest,
) -> AllowlistGateContext {
    let gate = past_deadline_gate(step, repo, call);
    assert!(
        gate.preclassified
            .as_ref()
            .is_some_and(|c| c.out_of_time.is_some()),
        "the gate's check did not run out of time"
    );
    gate
}

/// A gate that classified `call` with its walk deadline already past, whether or not any
/// check of it had a walk to run out of time in.
fn past_deadline_gate(
    step: &BrainStepApprovals,
    repo: &std::path::Path,
    call: &ApprovalRequest,
) -> AllowlistGateContext {
    let mut gate = AllowlistGateContext::start();
    gate.preclassified = Some(out_of_time(&step.policy).classify("", "", Some(repo), call));
    gate
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_whose_check_ran_out_of_time_is_refused_as_that_by_the_gate() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let step = step(&w, &repo, None);
    let call = bash("git diff --check");
    let gate_ctx = late_gate(&step, &repo, &call);
    let classified = gate_ctx.preclassified.clone().unwrap();
    let check = classified.out_of_time.unwrap();
    let violation = AllowlistViolation {
        tool_name: "Bash".into(),
        category: ToolCategory::Shell,
        allowed_tools: vec!["Read".into()],
    };
    let gate = tamma_providers::driver::ApprovalGate::new();

    let (decision, _) = tokio::task::block_in_place(|| {
        step.decide_outside_allowlist_with_gate_ctx(&call, &violation, &gate, &gate_ctx)
    });
    match decision {
        ApprovalDecision::Deny { reason } => {
            assert_eq!(reason, out_of_time_refusal(check));
        }
        ApprovalDecision::AllowOnce => panic!("a call whose check ran out of time was allowed"),
    }
}

// What the run's `tool_checks.on_time_out` does (#1008 part 2). A step's matcher budget is
// set for the test (`walk_budget`): zero, every classification runs out of time, its retry
// too; ten minutes, the retry never does. Nothing here depends on the runner's speed.

use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

/// A budget no check finishes in, the retry's included.
const NO_TIME: std::time::Duration = std::time::Duration::ZERO;
/// A budget every check here finishes in.
const ALL_THE_TIME: std::time::Duration = std::time::Duration::from_secs(600);

/// A run started with `tool_checks` (`None`: not set), as its row.
fn run_with(w: &World, tool_checks: Option<serde_json::Value>) -> WorkflowRow {
    let mut start = serde_json::json!({"definition_id": "adl.issue-to-pr", "project_id": "billing",
        "brief": "Check the diff", "dry_run": true, "wait": false});
    if let Some(value) = tool_checks {
        start["tool_checks"] = value;
    }
    let started = w.wf.workflow_start(start, "desktop").unwrap();
    assert_eq!(started["status"], "running", "{started}");
    let id = started["workflow_id"].as_str().unwrap();
    // Answering a card drives its run, and a driven dry run finishes; an answer to a run that
    // has finished is refused. While its step runs, a run's own drive holds it: here a run
    // waiting on its requirements stands for that, so a drive leaves it running.
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    conn.execute(
        "UPDATE workflows SET params = json_set(params, '$.requirements', json_object('state', 'gathering'))
         WHERE workflow_id = ?1",
        [id],
    )
    .unwrap();
    assert_eq!(w.wf.drive(id).unwrap(), "waiting");
    w.wf.workflow_row(id).unwrap()
}

/// `step` with its matcher budget `budget`, the retry's included.
fn with_budget(mut step: BrainStepApprovals, budget: std::time::Duration) -> BrainStepApprovals {
    step.policy.walk_budget = Some(budget);
    step
}

/// `step` on a step that does not allow writes.
fn read_only(mut step: BrainStepApprovals) -> BrainStepApprovals {
    step.policy.worktree_edits = false;
    step
}

/// The `DECISION.MADE` rows that name a check that ran out of time.
fn out_of_time_decisions(w: &World) -> Vec<serde_json::Value> {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([tamma_workflows::decision::DECISION_MADE_EVENT], |r| {
        r.get::<_, String>(0)
    })
    .unwrap()
    .map(|raw| serde_json::from_str::<serde_json::Value>(&raw.unwrap()).unwrap())
    .filter(|p| !p["outOfTime"].is_null())
    .collect()
}

/// The run's cards, answered or not, as the person's inbox shows them.
fn cards(w: &World, workflow_id: &str) -> Vec<serde_json::Value> {
    w.wf.task_inbox(serde_json::json!({"workflow_id": workflow_id, "state": "all"}))
        .unwrap()["tasks"]
        .as_array()
        .unwrap()
        .clone()
}

/// The card of a call held because its check ran out of time.
fn out_of_time_card(w: &World, workflow_id: &str) -> serde_json::Value {
    cards(w, workflow_id)
        .into_iter()
        .find(|t| t["title"] == OUT_OF_TIME_HOLD_TITLE)
        .expect("no card for the call held because its check ran out of time")
}

/// Runs `decide` while the person answers the first card it opens: `accept` or `reject`.
fn answering<T: Send>(
    w: &World,
    workflow_id: &str,
    response: &str,
    decide: impl FnOnce() -> T + Send,
) -> T {
    std::thread::scope(|s| {
        let handle = s.spawn(decide);
        // A decision alone runs nothing: 20 s to open its card is a floor, not a speed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let task = loop {
            let open = cards(w, workflow_id)
                .into_iter()
                .find(|t| t["title"] == OUT_OF_TIME_HOLD_TITLE && t["state"] == "pending");
            if let Some(task) = open {
                break task;
            }
            assert!(!handle.is_finished(), "the call finished without a card");
            assert!(
                std::time::Instant::now() < deadline,
                "the call neither finished nor opened a card"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        w.wf.task_respond(
            serde_json::json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "command_id": format!("cmd-{}", task["task_id"].as_str().unwrap()),
                "response": response,
            }),
            "local:test",
        )
        .unwrap();
        handle.join().unwrap()
    })
}

/// The run's routed asks in the project's agent channel.
fn routed_asks(w: &World) -> i64 {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM orc_messages WHERE channel = 'agent' AND kind = 'decision.route'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// A content search of `repo`.
fn grep(repo: &std::path::Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Grep".into(),
        input: serde_json::json!({ "pattern": "needle", "path": repo }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// The step's allowlist refusing `call` (only `Read` allowed).
fn outside(call: &ApprovalRequest) -> AllowlistViolation {
    AllowlistViolation {
        tool_name: call.tool_name.clone(),
        category: match call.tool_name.as_str() {
            "Bash" => ToolCategory::Shell,
            "Write" | "Edit" | "apply_patch" => ToolCategory::Write,
            _ => ToolCategory::Grep,
        },
        allowed_tools: vec!["Read".into()],
    }
}

/// Asserts that only time refuses `call` on `step` once its check ran out of time: what the
/// hold tests start from. Says which other refusal applies when one does.
fn only_time_refuses(step: &BrainStepApprovals, repo: &std::path::Path, call: &ApprovalRequest) {
    let late = out_of_time(&step.policy).classify("", "", Some(repo), call);
    assert!(
        time_is_why(&step.policy, Some(repo), call, &late).is_some(),
        "something other than time refuses {:?}: out of time {:?}, changed check {}, rule {}, \
         floor {}, entries {:?}",
        call.input,
        late.out_of_time,
        step.policy.check_review(Some(repo), call).is_some(),
        step.policy.refused(Some(repo), call),
        step.policy.floor_holds(Some(repo), call),
        late.request
            .action
            .all_entries()
            .map(|e| (&e.action_id, e.refused))
            .collect::<Vec<_>>(),
    );
}

/// All `DECISION.MADE` rows so far.
fn decisions(w: &World) -> usize {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM outbox WHERE event_type = ?1",
        [tamma_workflows::decision::DECISION_MADE_EVENT],
        |r| r.get::<_, i64>(0),
    )
    .unwrap() as usize
}

/// Gives `repo` a folder `big` with more entries than the link walk reads the clock at (every
/// 256): a command that follows links through it (`cp -rL`, `chmod -R -L`) runs out of time
/// when its walk has none. A file tool's check walks nothing, so it never runs out of time.
fn with_a_big_folder(repo: &std::path::Path) {
    std::fs::create_dir_all(repo.join("big")).unwrap();
    for i in 0..300 {
        std::fs::write(repo.join(format!("big/f{i}.txt")), "x\n").unwrap();
    }
}

/// Asserts that the late classification of `call` holds a write: what the write floor reads.
fn writes(step: &BrainStepApprovals, repo: &std::path::Path, call: &ApprovalRequest) {
    let late = out_of_time(&step.policy).classify("", "", Some(repo), call);
    assert!(
        late.request.action.all_entries().any(|e| {
            ["fs.write", "fs.delete", "config.", "deps."]
                .iter()
                .any(|kind| e.action_id.starts_with(kind))
        }),
        "{:?} holds no write: {:?}",
        call.input,
        late.request.action
    );
}

/// Asserts that the late classification of `call` names nothing: a check that stopped failed
/// closed as `unknown`.
fn unnamed(step: &BrainStepApprovals, repo: &std::path::Path, call: &ApprovalRequest) {
    let late = out_of_time(&step.policy).classify("", "", Some(repo), call);
    assert!(
        late.request
            .action
            .all_entries()
            .all(|e| e.action_id == tamma_decide::matrix::UNKNOWN_ACTION),
        "{:?} is named: {:?}",
        call.input,
        late.request.action
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn by_default_a_call_whose_check_ran_out_of_time_is_refused_and_recorded() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, None);
    let step = step(&w, &repo, Some(run));
    let call = bash("git diff --check");
    let gate = late_gate(&step, &repo, &call);
    let classified = gate.preclassified.clone().unwrap();
    let check = classified.out_of_time.unwrap();

    let (decision, _) =
        tokio::task::block_in_place(|| step.decide_judged_with_gate_ctx(&call, &gate));
    match decision {
        ApprovalDecision::Deny { reason } => {
            assert_eq!(reason, out_of_time_refusal(check));
        }
        ApprovalDecision::AllowOnce => panic!("a call whose check ran out of time was allowed"),
    }
    let rows = out_of_time_decisions(&w);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["outcome"], "refuse");
    assert_eq!(rows[0]["step"], "implement");
    assert_eq!(rows[0]["outOfTime"], check.name());
    assert_eq!(rows[0]["outsideAllowlist"], false);
    assert!(rows[0]["decisionMs"].as_u64().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_says_retry_checks_the_call_again_with_the_full_budget() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "retry"})));
    let step = with_budget(step(&w, &repo, Some(run)), ALL_THE_TIME);
    let call = bash("git diff --check");
    let gate = late_gate(&step, &repo, &call);

    let (decision, _) =
        tokio::task::block_in_place(|| step.decide_judged_with_gate_ctx(&call, &gate));
    assert!(
        decision.is_allow(),
        "the retry with time did not allow the read: {decision:?}"
    );
    assert!(out_of_time_decisions(&w).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_that_runs_out_of_time_again_is_refused_and_recorded() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "retry"})));
    let step = with_budget(step(&w, &repo, Some(run)), NO_TIME);
    let call = bash("git diff --check");
    let gate = late_gate(&step, &repo, &call);

    let (decision, _) =
        tokio::task::block_in_place(|| step.decide_judged_with_gate_ctx(&call, &gate));
    match decision {
        ApprovalDecision::Deny { reason } => assert!(
            reason.starts_with("Refused: Tamma could not check this call in time"),
            "{reason}"
        ),
        ApprovalDecision::AllowOnce => panic!("a call whose retry ran out of time was allowed"),
    }
    let rows = out_of_time_decisions(&w);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["outcome"], "refuse");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_of_a_secret_read_is_refused_as_secret_and_not_recorded() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    // A secret file only a walk of the folder finds: late, time alone refuses the search; the
    // retry finishes the walk and finds it. Were the retry skipped, the call would be refused
    // as out of time, and recorded.
    with_a_big_folder(&repo);
    std::fs::write(repo.join("big/.env"), "TOKEN=1\n").unwrap();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "retry"})));
    // The gate's check ran out of time; the retry has the time to finish.
    let step = with_budget(step(&w, &repo, Some(run)), ALL_THE_TIME);
    let call = ApprovalRequest {
        input: serde_json::json!({ "pattern": "TOKEN", "path": repo.join("big") }),
        ..grep(&repo)
    };
    only_time_refuses(&step, &repo, &call);
    let full = step.policy.classify("", "", Some(&repo), &call);
    assert!(
        full.request
            .action
            .all_entries()
            .any(|e| e.action_id == "fs.read.secrets"),
        "the finished walk finds no secret: {:?}",
        full.request.action
    );
    // The gate's own check really ran out of time: it never reached the secret.
    let gate = late_gate(&step, &repo, &call);

    let (decision, _) =
        tokio::task::block_in_place(|| step.decide_judged_with_gate_ctx(&call, &gate));
    match decision {
        ApprovalDecision::Deny { reason } => {
            assert_eq!(reason, "Refused: this reads a secret file.");
        }
        ApprovalDecision::AllowOnce => panic!("a secret read was allowed"),
    }
    assert!(out_of_time_decisions(&w).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_whose_retry_finishes_is_decided_as_without_the_time_out() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "retry"})));
    let workflow_id = run.workflow_id.clone();
    let step = with_budget(step(&w, &repo, Some(run)), ALL_THE_TIME);
    let call = bash("git diff --check");
    let gate_ctx = late_gate(&step, &repo, &call);
    let gate = tamma_providers::driver::ApprovalGate::new();

    let ((decision, _), _) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
            step.decide_outside_allowlist_with_gate_ctx(&call, &outside(&call), &gate, &gate_ctx)
        })
    });
    if let ApprovalDecision::Deny { reason } = &decision {
        assert!(!reason.contains("in time"), "{reason}");
    }
    assert!(out_of_time_decisions(&w).is_empty());
    assert!(
        cards(&w, &workflow_id)
            .iter()
            .all(|t| t["title"] != OUT_OF_TIME_HOLD_TITLE),
        "a call whose retry finished was held as out of time"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_says_hold_puts_a_command_to_a_person_who_answers_it() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let step = with_budget(step(&w, &repo, Some(run)), NO_TIME);
    let call = bash("git diff --check");
    only_time_refuses(&step, &repo, &call);
    let gate = late_gate(&step, &repo, &call);
    let routed_before = routed_asks(&w);
    let decisions_before = decisions(&w);

    let (decision, _) = tokio::task::block_in_place(|| {
        answering(&w, &workflow_id, "accept", || {
            step.decide_judged_with_gate_ctx(&call, &gate)
        })
    });
    assert_eq!(decision, ApprovalDecision::AllowOnce);

    // The card shows the command, in the inbox a person answers.
    let card = out_of_time_card(&w, &workflow_id);
    assert_eq!(card["subject"]["command"], "git diff --check", "{card}");
    assert_eq!(card["subject"]["outside_allowlist"], false, "{card}");
    // The ask and the answer each say which check ran out of time.
    let rows = out_of_time_decisions(&w);
    assert!(rows.len() >= 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row["outsideAllowlist"], false, "{row}");
        assert!(row["outOfTime"].is_string(), "{row}");
    }
    assert!(
        rows.iter().any(|r| r["decider"] == "user"),
        "the person's answer was not recorded with the check: {rows:?}"
    );
    // Routed in the project's agent channel, as a cloud action's ask is, with no second audit:
    // one escalation row, then the person's answer.
    assert_eq!(routed_asks(&w), routed_before + 1);
    assert_eq!(decisions(&w), decisions_before + 2, "{rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_says_hold_puts_a_search_to_a_person() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let step = with_budget(step(&w, &repo, Some(run)), NO_TIME);
    let call = grep(&repo);
    only_time_refuses(&step, &repo, &call);
    let gate = late_gate(&step, &repo, &call);

    let (decision, _) = tokio::task::block_in_place(|| {
        answering(&w, &workflow_id, "reject", || {
            step.decide_judged_with_gate_ctx(&call, &gate)
        })
    });
    assert!(!decision.is_allow(), "a rejected search ran");
    let card = out_of_time_card(&w, &workflow_id);
    assert_eq!(card["subject"]["outside_allowlist"], false, "{card}");
    // The card says what the search looks for and where, as a command's card shows the
    // command, and does not call the step's own tool outside its allowed tools.
    let target = card["subject"]["command"].as_str().unwrap_or_default();
    assert!(target.starts_with("\"needle\" in "), "{card}");
    let summary = card["summary"].as_str().unwrap_or_default();
    assert!(summary.contains("search the project's files"), "{card}");
    assert!(summary.contains("\"needle\" in "), "{card}");
    assert!(summary.contains("could not check it in time"), "{card}");
    assert!(!summary.contains("outside its allowed tools"), "{card}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_the_run_says_to_hold_is_put_to_a_person() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    for call in [bash("git diff --check"), grep(&repo)] {
        let step = with_budget(step(&w, &repo, Some(run.clone())), NO_TIME);
        only_time_refuses(&step, &repo, &call);
        let gate_ctx = late_gate(&step, &repo, &call);
        let gate = tamma_providers::driver::ApprovalGate::new();
        let ((decision, _), gated) = tokio::task::block_in_place(|| {
            super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
                step.decide_outside_allowlist_with_gate_ctx(
                    &call,
                    &outside(&call),
                    &gate,
                    &gate_ctx,
                )
            })
        });
        assert!(
            gated,
            "{}: the call was not put to a person",
            call.tool_name
        );
        assert!(
            !decision.is_allow(),
            "{}: a held call ran with no one's answer",
            call.tool_name
        );
    }
    let held: Vec<_> = cards(&w, &workflow_id)
        .into_iter()
        .filter(|t| t["title"] == OUT_OF_TIME_HOLD_TITLE)
        .collect();
    assert_eq!(held.len(), 2, "{held:?}");
    for card in &held {
        assert_eq!(card["subject"]["outside_allowlist"], true, "{card}");
    }
    assert!(
        held.iter()
            .any(|card| card["subject"]["command"] == "git diff --check"),
        "the held command's card does not show it: {held:?}"
    );
    assert!(
        held.iter().any(|card| card["subject"]["command"]
            .as_str()
            .is_some_and(|t| t.starts_with("\"needle\" in "))),
        "the held search's card does not show what it looks for: {held:?}"
    );
    let rows = out_of_time_decisions(&w);
    assert!(!rows.is_empty());
    for row in &rows {
        assert_eq!(row["outsideAllowlist"], true, "{row}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_never_puts_a_write_to_a_person_on_a_step_that_does_not_write() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    with_a_big_folder(&repo);
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    // A write the late check still names (`chmod -R -L` through a folder whose walk ran out
    // of time is a write outside the run), and one it can't name (`cp -rL`: the walk that ran
    // out of time leaves only `unknown`, which may be a write).
    for (call, named) in [
        (bash("chmod -R -L 644 big"), true),
        (bash("cp -rL big out"), false),
    ] {
        let step = read_only(with_budget(step(&w, &repo, Some(run.clone())), NO_TIME));
        if named {
            writes(&step, &repo, &call);
        } else {
            unnamed(&step, &repo, &call);
        }
        only_time_refuses(&step, &repo, &call);
        let gate_ctx = late_gate(&step, &repo, &call);
        let gate = tamma_providers::driver::ApprovalGate::new();
        // Refused as what it is: a call whose check ran out of time, not one the rules forbid.
        let time_ran_out = out_of_time_refusal(
            step.policy
                .classify("", "", Some(&repo), &call)
                .out_of_time
                .expect("the late check did not run out of time"),
        );

        let ((judged, _), judged_gated) = tokio::task::block_in_place(|| {
            super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
                step.decide_judged_with_gate_ctx(&call, &gate_ctx)
            })
        });
        assert!(
            !judged_gated,
            "{}: a write on a read-only step was put to a person",
            call.tool_name
        );
        assert_eq!(
            judged,
            ApprovalDecision::Deny {
                reason: time_ran_out.clone()
            },
            "{}",
            call.tool_name
        );
        let ((held, _), held_gated) = tokio::task::block_in_place(|| {
            super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
                step.decide_outside_allowlist_with_gate_ctx(
                    &call,
                    &outside(&call),
                    &gate,
                    &gate_ctx,
                )
            })
        });
        assert!(
            !held_gated,
            "{}: a held write on a read-only step was put to a person",
            call.tool_name
        );
        assert_eq!(
            held,
            ApprovalDecision::Deny {
                reason: time_ran_out
            },
            "{}",
            call.tool_name
        );
    }
}

/// Runs `call` on both paths, each on a fresh step from `step` (a gate that opens cancels its
/// step), and returns each decision with whether it was put to a person.
fn on_both_paths(
    _w: &World,
    workflow_id: &str,
    step: impl Fn() -> BrainStepApprovals,
    repo: &std::path::Path,
    call: &ApprovalRequest,
) -> [(ApprovalDecision, bool); 2] {
    let judging = step();
    let gate_ctx = past_deadline_gate(&judging, repo, call);
    let ((judged, _), judged_gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(workflow_id, &judging.cancel, || {
            judging.decide_judged_with_gate_ctx(call, &gate_ctx)
        })
    });
    let holding = step();
    let gate_ctx = past_deadline_gate(&holding, repo, call);
    let gate = tamma_providers::driver::ApprovalGate::new();
    let ((held, _), held_gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(workflow_id, &holding.cancel, || {
            holding.decide_outside_allowlist_with_gate_ctx(call, &outside(call), &gate, &gate_ctx)
        })
    });
    [(judged, judged_gated), (held, held_gated)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_puts_only_a_read_to_a_person_on_a_step_that_does_not_write() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    // A command the late check names anything but a read may write: refused as out of time.
    // Each reads the git config, which runs out of time: a push (`git.push.shell`), and a pull
    // and a fetch, which it can then name only `shell.run`.
    for call in [
        bash("git push origin HEAD"),
        bash("git pull"),
        bash("git fetch"),
    ] {
        let late = || read_only(with_budget(step(&w, &repo, Some(run.clone())), NO_TIME));
        let step = late();
        only_time_refuses(&step, &repo, &call);
        let time_ran_out = out_of_time_refusal(
            step.policy
                .classify("", "", Some(&repo), &call)
                .out_of_time
                .expect("the late check did not run out of time"),
        );
        for (path, (decision, gated)) in on_both_paths(&w, &workflow_id, late, &repo, &call)
            .into_iter()
            .enumerate()
        {
            assert!(!gated, "{:?} (path {path}) was put to a person", call.input);
            // Refused as out of time; a push's refusal also says how to push.
            match decision {
                ApprovalDecision::Deny { reason } => assert!(
                    reason.starts_with(&time_ran_out),
                    "{:?} (path {path}): {reason}",
                    call.input
                ),
                ApprovalDecision::AllowOnce => panic!("{:?} (path {path}) ran", call.input),
            }
        }
    }
    // A search is a read: still put to a person.
    let call = grep(&repo);
    let late = || read_only(with_budget(step(&w, &repo, Some(run.clone())), NO_TIME));
    only_time_refuses(&late(), &repo, &call);
    for (path, (decision, gated)) in on_both_paths(&w, &workflow_id, late, &repo, &call)
        .into_iter()
        .enumerate()
    {
        assert!(gated, "a late search (path {path}) was not put to a person");
        assert!(
            !decision.is_allow(),
            "path {path}: it ran with no one's answer"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_edit_on_a_step_that_does_not_write_is_refused_when_time_runs_out() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let file = repo.join("index.js");
    let tool = |name: &str, input: serde_json::Value, tool_set| ApprovalRequest {
        request_id: "r".into(),
        tool_name: name.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set,
    };
    for call in [
        tool(
            "Write",
            serde_json::json!({"file_path": file, "content": "x"}),
            None,
        ),
        tool(
            "Edit",
            serde_json::json!({"file_path": file, "old_string": "a", "new_string": "b"}),
            None,
        ),
        tool(
            "apply_patch",
            serde_json::json!({"changes": [{"path": file}]}),
            Some(tamma_providers::tool_actions::ToolSet::Codex),
        ),
    ] {
        let late = || read_only(with_budget(step(&w, &repo, Some(run.clone())), NO_TIME));
        for (path, (decision, gated)) in on_both_paths(&w, &workflow_id, late, &repo, &call)
            .into_iter()
            .enumerate()
        {
            assert!(
                !gated,
                "{} (path {path}) was put to a person",
                call.tool_name
            );
            assert!(
                !decision.is_allow(),
                "{} (path {path}) was allowed",
                call.tool_name
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_checks_again_first_and_a_finished_check_that_refuses_stands() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    // Out of the step's bounds once checked (a copy outside the run); late, only time refuses
    // it (its link walk ran out of time). Were hold to ask before checking again, it would be
    // put to a person.
    with_a_big_folder(&repo);
    let call = bash("cp -rL big ../other");
    let judging = with_budget(step(&w, &repo, Some(run.clone())), ALL_THE_TIME);
    only_time_refuses(&judging, &repo, &call);
    let with_time = judging.policy.classify("", "", Some(&repo), &call);
    assert_eq!(with_time.out_of_time, None);
    assert!(
        super::super::bounded_classification(&judging.policy, Some(&repo), &call).is_none(),
        "`cp -rL big ../other` is in the step's bounds"
    );
    let gate_ctx = late_gate(&judging, &repo, &call);
    let gate = tamma_providers::driver::ApprovalGate::new();

    let ((judged, _), judged_gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&workflow_id, &judging.cancel, || {
            judging.decide_judged_with_gate_ctx(&call, &gate_ctx)
        })
    });
    assert!(
        !judged_gated,
        "a call refused once checked was put to a person"
    );
    match judged {
        ApprovalDecision::Deny { reason } => assert!(!reason.contains("in time"), "{reason}"),
        ApprovalDecision::AllowOnce => panic!("an out-of-bounds call was allowed"),
    }
    let holding = with_budget(step(&w, &repo, Some(run)), ALL_THE_TIME);
    let ((held, _), _) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&workflow_id, &holding.cancel, || {
            holding.decide_outside_allowlist_with_gate_ctx(&call, &outside(&call), &gate, &gate_ctx)
        })
    });
    assert!(!held.is_allow(), "an out-of-bounds held call was allowed");
    assert!(
        cards(&w, &workflow_id)
            .iter()
            .all(|t| t["title"] != OUT_OF_TIME_HOLD_TITLE),
        "a call refused once checked was held as out of time"
    );
    assert!(out_of_time_decisions(&w).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_never_puts_a_refused_call_to_a_person() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let step = with_budget(step(&w, &repo, Some(run)), NO_TIME);
    // A secret file is refused by the rules, whatever ran out of time.
    let call = bash("cat .env");
    std::fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    let mut gate = AllowlistGateContext::start();
    gate.preclassified = Some(classified_as_late(&step.policy, &repo, &call));

    let ((decision, _), gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
            step.decide_judged_with_gate_ctx(&call, &gate)
        })
    });
    assert!(!gated, "a refused call was put to a person");
    assert!(!decision.is_allow());
    // Refused as secret, not for time: no record of a time-out.
    assert!(out_of_time_decisions(&w).is_empty());
}

/// With no run store to ask in, a call the run says to hold is refused as out of time. (With
/// no store there is nothing it could record or open: the refusal is what it leaves.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_with_no_run_store_refuses_as_out_of_time() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let mut policy = step_policy(true, Some(&repo));
    policy.walk_budget = Some(NO_TIME);
    let call = bash("git diff --check");

    let decision = tokio::task::block_in_place(|| {
        decide_tool_call(
            &Weak::new(),
            Some(&run),
            &policy,
            Some(&repo),
            &CancellationToken::new(),
            &call,
            CheckConfinement::Sandboxed,
        )
    });
    match decision {
        ApprovalDecision::Deny { reason } => assert!(
            reason.starts_with("Refused: Tamma could not check this call in time"),
            "{reason}"
        ),
        ApprovalDecision::AllowOnce => panic!("a call with no one to ask was allowed"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_refused_because_its_check_ran_out_of_time_records_the_check() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, None);
    let step = step(&w, &repo, Some(run));
    let call = bash("git diff --check");
    let gate_ctx = late_gate(&step, &repo, &call);
    let classified = gate_ctx.preclassified.clone().unwrap();
    let check = classified.out_of_time.unwrap();
    let gate = tamma_providers::driver::ApprovalGate::new();

    let (decision, _) = tokio::task::block_in_place(|| {
        step.decide_outside_allowlist_with_gate_ctx(&call, &outside(&call), &gate, &gate_ctx)
    });
    match decision {
        ApprovalDecision::Deny { reason } => {
            assert_eq!(reason, out_of_time_refusal(check));
        }
        ApprovalDecision::AllowOnce => panic!("a call whose check ran out of time was allowed"),
    }
    let rows = out_of_time_decisions(&w);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["outcome"], "refuse");
    assert_eq!(rows[0]["outOfTime"], check.name());
    assert_eq!(rows[0]["outsideAllowlist"], true);
}

// Time is why a call is refused only when nothing else refuses it ([`time_is_why`]): each
// floor alone keeps the refusal its own.

#[test]
fn a_refused_entry_keeps_the_refusal_its_own() {
    let (_dir, repo) = node_repo();
    let policy = step_policy(true, Some(&repo));
    let call = bash("git diff --check");
    let mut classified = classified_as_late(&policy, &repo, &call);
    assert!(time_is_why(&policy, Some(&repo), &call, &classified).is_some());
    classified.request.action.primary.refused = true;
    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
}

#[test]
fn a_rule_that_refuses_the_call_keeps_the_refusal_its_own() {
    let (_dir, repo) = node_repo();
    let policy = step_policy(true, Some(&repo));
    // A workflow step's agent putting itself to sleep is refused by rule.
    let call = ApprovalRequest {
        request_id: "r".into(),
        tool_name: "ScheduleWakeup".into(),
        input: serde_json::json!({"delaySeconds": 600, "prompt": "check again"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    assert!(policy.refused(Some(&repo), &call));
    let classified = classified_as_late(&policy, &repo, &call);
    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
}

#[test]
fn the_floor_keeps_the_refusal_its_own() {
    let (_dir, repo) = node_repo();
    let policy = step_policy(true, Some(&repo));
    // A path Tamma cannot resolve: the floor puts it to a person at every dial.
    let call = bash("cat \"$TAMMA_TEST_UNSET_FOLDER/notes.txt\"");
    assert!(policy.floor_holds(Some(&repo), &call));
    assert!(!policy.refused(Some(&repo), &call));
    assert!(policy.check_review(Some(&repo), &call).is_none());
    let classified = classified_as_late(&policy, &repo, &call);
    assert!(
        !classified
            .request
            .action
            .all_entries()
            .any(|e| e.refused || is_secret(&e.action_id)),
        "{:?}",
        classified.request.action
    );
    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_refuses_write_or_delete_shell_outranked_by_late_link_walk_on_read_only_step() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    with_a_big_folder(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    // Each command combines a write/delete with a link walk that fails closed as
    // `fs.read.outside` (90), outranking the lower-level write/delete entry. On a read-only
    // step, hold must never put any of these to a person.
    for cmd in [
        "rm src/lib.rs && ls -LR big",
        "ls -LR big > pwned.txt",
        "find -L big -delete",
    ] {
        let call = bash(cmd);
        let late = || read_only(with_budget(step(&w, &repo, Some(run.clone())), NO_TIME));
        for (path, (decision, gated)) in on_both_paths(&w, &workflow_id, late, &repo, &call)
            .into_iter()
            .enumerate()
        {
            assert!(!gated, "{cmd} (path {path}) was put to a person");
            assert!(!decision.is_allow(), "{cmd} (path {path}) ran");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outside_allowlist_secret_write_without_worktree_is_hard_refused() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    std::fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let call = ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Write".into(),
        input: serde_json::json!({
            "file_path": repo.join(".env").to_string_lossy(),
            "content": "SECRET=2\n",
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    let mut holding = step(&w, &repo, Some(run));
    holding.in_worktree = false;
    let gate_ctx = past_deadline_gate(&holding, &repo, &call);
    let gate = tamma_providers::driver::ApprovalGate::new();
    let ((decision, _), gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&workflow_id, &holding.cancel, || {
            holding.decide_outside_allowlist_with_gate_ctx(&call, &outside(&call), &gate, &gate_ctx)
        })
    });
    assert!(
        !gated,
        "a secret write without a worktree was put to a person"
    );
    assert!(!decision.is_allow(), "a secret write ran");
}

#[test]
fn file_tool_target_handles_canonical_list_and_non_claude_grep() {
    assert_eq!(
        file_tool_target("Glob", &serde_json::json!({"path": "src/ui"})).as_deref(),
        Some("src/ui")
    );
    assert_eq!(
        file_tool_target(
            "Grep",
            &serde_json::json!({"glob": "*.rs", "path": "crates"})
        )
        .as_deref(),
        Some("*.rs in crates")
    );
    assert_eq!(
        file_tool_target("Grep", &serde_json::json!({"path": "crates"})).as_deref(),
        Some("crates")
    );
    assert_eq!(
        file_tool_target("Read", &serde_json::json!({"file_path": "   "})),
        None
    );
}

#[test]
fn a_compound_timeout_before_a_secret_read_refuses_as_secret_not_time() {
    let (_dir, repo) = node_repo();
    std::fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
    let policy = step_policy(true, Some(&repo));
    let call = bash("rg foo . && cat .env");
    let classified = out_of_time(&policy).classify("", "", Some(&repo), &call);
    assert!(
        classified.out_of_time.is_some(),
        "expected segment 1 walk to time out: {:?}",
        classified.request.action
    );
    assert_eq!(time_is_why(&policy, Some(&repo), &call, &classified), None);
    let (judged, held) = judged_and_held(&policy, &repo, &call, &classified);
    assert!(judged.contains("secret"), "{judged}");
    assert!(held.contains("secret"), "{held}");
    for reason in [judged, held] {
        assert!(
            !reason.contains("in time") && !reason.contains("Try it again"),
            "{reason}"
        );
    }
}

#[test]
fn a_timed_out_pinned_check_names_time_not_project_files_changed() {
    let (_dir, repo) = node_repo();
    let expired_policy = tamma_providers::approvals::ReadPolicy {
        walk_deadline: Some(
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap_or_else(std::time::Instant::now),
        ),
        ..step_policy(true, Some(&repo))
    };
    let call = bash("npm run test");
    let mut classified = out_of_time(&expired_policy).classify("", "", Some(&repo), &call);
    if classified.out_of_time.is_none() {
        classified.out_of_time = Some(tamma_decide::matrix::OutOfTime::FolderWalk);
    }
    let check = classified.out_of_time.unwrap();
    assert_eq!(
        time_is_why(&expired_policy, Some(&repo), &call, &classified),
        Some(check)
    );
    let (judged, held) = judged_and_held(&expired_policy, &repo, &call, &classified);
    assert_eq!(judged, out_of_time_refusal(check));
    assert_eq!(held, out_of_time_refusal(check));
}

/// A command whose form matched but whose action's `when` facts did not hold (`docker compose
/// up` with a privileged service) is neither refused as out of the step's bounds nor run: the
/// person sees the command and answers, on a step that writes and on one that does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_whose_when_fact_fails_is_put_to_a_person_not_refused() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    std::fs::write(
        repo.join("compose.yaml"),
        "services:\n  web:\n    image: nginx\n    privileged: true\n",
    )
    .unwrap();
    let run = run_with(&w, None);
    let workflow_id = run.workflow_id.clone();
    let call = bash("docker compose up");
    for (i, writes) in [true, false].into_iter().enumerate() {
        let step = with_budget(step(&w, &repo, Some(run.clone())), ALL_THE_TIME);
        let step = if writes { step } else { read_only(step) };
        let classified = step.policy.classify("", "", Some(&repo), &call);
        eprintln!(
            "DIAG case {i}: verbatim_repo={} primary={:?} part_ids={:?} in_scope={} reason={:?}",
            repo.to_string_lossy().starts_with(r"\\?\"),
            classified.request.action.primary,
            classified.part_action_ids,
            classified.in_scope,
            classified.reason,
        );
        for p in &classified.request.action.parts {
            eprintln!(
                "DIAG part: action={} command={} reason={} level={}",
                p.action_id, p.command, p.reason, p.level
            );
        }
        assert!(
            classified
                .request
                .action
                .parts
                .iter()
                .any(|p| p.reason == tamma_decide::matrix::command_map::WHEN_FACT_FAILED),
            "case {i}: the when fact held"
        );
        let gate = tamma_providers::driver::ApprovalGate::new();
        let gate_ctx = AllowlistGateContext::start();
        let ((decision, _), gated) = tokio::task::block_in_place(|| {
            super::shell_approvals::watching_gates(&workflow_id, &step.cancel, || {
                step.decide_outside_allowlist_with_gate_ctx(
                    &call,
                    &outside(&call),
                    &gate,
                    &gate_ctx,
                )
            })
        });
        assert!(gated, "case {i}: the command was not put to a person");
        assert!(
            !decision.is_allow(),
            "case {i}: it ran with no one's answer"
        );
    }
    let held: Vec<_> = cards(&w, &workflow_id)
        .into_iter()
        .filter(|t| t["title"] == UNSETTLED_HOLD_TITLE)
        .collect();
    assert_eq!(held.len(), 2, "{held:?}");
    for card in &held {
        assert_eq!(card["subject"]["command"], "docker compose up", "{card}");
    }
}
