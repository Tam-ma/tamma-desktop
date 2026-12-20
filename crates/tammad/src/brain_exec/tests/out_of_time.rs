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
        refusal_reason(&late, Some(&repo), &call, &classified),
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
    let judged = refusal_reason(policy, Some(repo), call, classified);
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
    assert_eq!(judged, "Refused: this reads a secret file.");
    assert!(held.contains("secret file"), "{held}");
    for reason in [judged, held] {
        assert!(
            !reason.contains("in time") && !reason.contains("Try it again"),
            "{reason}"
        );
    }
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
    }
}

/// A gate whose own classification of `call` ran out of time (its walk deadline already past).
fn late_gate(
    step: &BrainStepApprovals,
    repo: &std::path::Path,
    call: &ApprovalRequest,
) -> AllowlistGateContext {
    let mut gate = AllowlistGateContext::start();
    let classified = out_of_time(&step.policy).classify("", "", Some(repo), call);
    assert!(
        classified.out_of_time.is_some(),
        "the gate's check did not run out of time"
    );
    gate.preclassified = Some(classified);
    gate
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_whose_check_ran_out_of_time_is_refused_as_that_by_the_gate() {
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};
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

// What the run's `tool_checks.on_time_out` does (#1008 part 2).

/// A run started with `tool_checks` (`None`: not set), as its row.
fn run_with(w: &World, tool_checks: Option<serde_json::Value>) -> WorkflowRow {
    let mut start = serde_json::json!({"definition_id": "adl.issue-to-pr", "project_id": "billing",
        "brief": "Check the diff", "dry_run": true, "wait": false});
    if let Some(value) = tool_checks {
        start["tool_checks"] = value;
    }
    let started = w.wf.workflow_start(start, "desktop").unwrap();
    assert_eq!(started["status"], "running", "{started}");
    w.wf.workflow_row(started["workflow_id"].as_str().unwrap())
        .unwrap()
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
    assert!(rows[0]["decisionMs"].as_u64().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_says_retry_checks_the_call_again_with_the_full_budget() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "retry"})));
    let step = step(&w, &repo, Some(run));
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
async fn a_run_that_says_hold_puts_the_call_to_a_person() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let step = step(&w, &repo, Some(run));
    let call = bash("git diff --check");
    let gate = late_gate(&step, &repo, &call);

    let ((decision, _), gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&w.wf, &workflow_id, &step.cancel, || {
            step.decide_judged_with_gate_ctx(&call, &gate)
        })
    });
    assert!(gated, "the call was not put to a person");
    assert!(!decision.is_allow(), "a held call ran with no one's answer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hold_never_puts_a_refused_call_to_a_person() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, Some(serde_json::json!({"on_time_out": "hold"})));
    let workflow_id = run.workflow_id.clone();
    let step = step(&w, &repo, Some(run));
    // A secret file is refused by the rules, whatever ran out of time.
    let call = bash("cat .env");
    std::fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    let mut gate = AllowlistGateContext::start();
    let mut classified = step.policy.classify("", "", Some(&repo), &call);
    classified.out_of_time = Some(tamma_decide::matrix::OutOfTime::FolderWalk);
    gate.preclassified = Some(classified);

    let ((decision, _), gated) = tokio::task::block_in_place(|| {
        super::shell_approvals::watching_gates(&w.wf, &workflow_id, &step.cancel, || {
            step.decide_judged_with_gate_ctx(&call, &gate)
        })
    });
    assert!(!gated, "a refused call was put to a person");
    assert!(!decision.is_allow());
    assert_eq!(out_of_time_decisions(&w).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_refused_because_its_check_ran_out_of_time_records_the_check() {
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};
    let w = world().await;
    let (_dir, repo) = node_repo();
    let run = run_with(&w, None);
    let step = step(&w, &repo, Some(run));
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
    let rows = out_of_time_decisions(&w);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["outcome"], "refuse");
    assert_eq!(rows[0]["outOfTime"], check.name());
}
