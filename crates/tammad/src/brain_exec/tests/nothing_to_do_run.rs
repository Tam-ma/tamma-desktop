//! A run whose commit stage had nothing to commit, and whose flow goes on from there
//! (`nothing_to_do`, Tam-ma/tamma#893), with Tamma's own executor and work record: the server
//! calls the run completed, so the work ends and its result is posted.

use super::commit_step::{commit_call, git, Run};
use super::step_report_hash::step;
use super::triage_run::{reply, world_with_checkouts, World};
use super::*;
use serde_json::json;
use tamma_brain_client::mock::CatalogStage;
use tamma_brain_client::protocol::ActionOutcome;
use tokio_util::sync::CancellationToken;

const FLOW: &str = "repo-audit";
const RESULT: &str = "RESULT_CANARY_5521 the docs were already up to date";

/// A commit stage on a checkout without a change, then a step that tells the person. The run is
/// started and finished as `brain.run.start` does it. Returns the run's answer and its work.
async fn run(w: &World, takes_nothing_to_do: bool) -> (Value, WorkflowRow) {
    let repo = &w.checkout;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "tamma-test@example.invalid"],
        &["add", "-A"],
        &["commit", "-q", "-m", "base"],
    ] {
        git(repo, args);
    }
    let mut commit = step("save_it", Role::Orchestrator, None, None);
    commit.exact_calls = vec![commit_call()];
    if takes_nothing_to_do {
        commit.accepts_action_outcomes = vec![ActionOutcome::NothingToDo.as_str().to_owned()];
    }
    let tell = step("tell", Role::Planner, None, None);
    w.mock.set_catalog_flow(
        FLOW,
        vec![
            CatalogStage::Step(Box::new(commit)),
            CatalogStage::Step(Box::new(tell)),
        ],
    );
    w.account.next_turn_from(|_| reply(RESULT.into()));

    let work =
        w.wf.create_cloud_workflow_for_brain_run(tamma_workflows::engine::BrainWorkflowStart {
            playbook: FLOW,
            project_id: tamma_workflows::orc::DEFAULT_PROJECT,
            repo_path: Some(repo),
            brief: "Check the docs",
            issue_title: "Check the docs",
            issue_summary: "",
            issue_labels: &[],
            person: "local:test",
            client_request_id: None,
            seat_scope: None,
        })
        .unwrap();
    let exec = Arc::new(DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(repo.clone()),
        Arc::downgrade(&w.wf),
        Some(work.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    ));
    let (started, finished) = (w.wf.clone(), w.wf.clone());
    let (started_id, finished_id) = (work.workflow_id.clone(), work.workflow_id.clone());
    let params = serde_json::from_value(json!({
        "workflow_id": FLOW, "issue": {"title": "Check the docs"}, "wait": true,
    }))
    .unwrap();
    let result = w
        .svc
        .run_in_workflow(
            params,
            exec,
            Some(Arc::new(move |run_id: &str, _: Option<bool>| {
                started
                    .bind_cloud_workflow_run(&started_id, FLOW, run_id, false)
                    .unwrap();
                Ok(())
            })),
            Some(Arc::new(move |run_id: &str, status: &str| {
                finished
                    .finish_cloud_workflow_run(&finished_id, FLOW, run_id, status)
                    .unwrap();
            })),
        )
        .await
        .unwrap();
    let work = w.wf.workflow_row(&work.workflow_id).unwrap();
    (result, work)
}

fn step_status(work: &WorkflowRow, run_id: &str, seq: &str) -> Value {
    work.outputs["cloud_runs"][run_id]["steps"][seq]["status"].clone()
}

fn results_posted(w: &World) -> Vec<String> {
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT body FROM orc_messages WHERE kind = 'tamma_ai.result'")
        .unwrap();
    let rows = stmt.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_goes_on_from_nothing_to_commit_posts_its_result_and_ends() {
    let w = world_with_checkouts().await;
    let (result, work) = run(&w, true).await;

    assert_eq!(result["status"], "completed", "{result}");
    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_eq!(receipts[0]["status"], "failed");
    assert_eq!(receipts[0]["action_outcome"], "nothing_to_do");
    let posted = results_posted(&w);
    assert_eq!(posted.len(), 1, "the result is posted once: {posted:?}");
    assert!(posted[0].contains(RESULT), "{posted:?}");
    assert_eq!(work.status, "completed", "{:?}", work.outputs);
    let run_id = result["run_id"].as_str().unwrap();
    assert_eq!(step_status(&work, run_id, "1"), "nothing_to_do");
    assert_eq!(step_status(&work, run_id, "2"), "succeeded");
}

/// A step that does not take the outcome failed, and its record says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_that_does_not_take_nothing_to_do_failed() {
    let w = world_with_checkouts().await;
    let (result, work) = run(&w, false).await;
    assert_ne!(result["status"], "completed", "{result}");
    assert_ne!(work.status, "completed");
    assert_eq!(
        step_status(&work, result["run_id"].as_str().unwrap(), "1"),
        "failed"
    );
    assert!(results_posted(&w).is_empty());
}

/// Nothing to commit is no approval: a push after it needs a new one, also when the change was
/// checked and approved before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_after_nothing_to_commit_needs_a_new_approval() {
    let run = Run::new().await;
    let exec = DaemonExecutor::new(
        Some(run.w.hub.clone()),
        Some(run.repo.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(run.wt.clone()).unwrap();
    {
        let mut delivery = exec.delivery.lock().unwrap();
        delivery.verified = true;
        delivery.approved = true;
    }
    let call = |seq: u32, key: &str| {
        let mut directive = step(key, Role::Orchestrator, None, None);
        directive.step_seq = seq;
        directive.accepts_action_outcomes = vec![ActionOutcome::NothingToDo.as_str().to_owned()];
        directive.exact_calls = vec![ExactCall::GitAction {
            action_key: key.into(),
            base_ref: None,
            allow_detached: None,
        }];
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-commit",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| exec.execute(&ctx, &directive.exact_calls[0]))
    };
    let commit = call(1, "commit");
    assert_eq!(commit.note.as_deref(), Some("git_action.nothing_to_commit"));
    let push = call(2, "push");
    assert_eq!(push.status, CallStatus::Blocked);
    assert_eq!(
        push.note.as_deref(),
        Some("git_action.requires_approval"),
        "{push:?}"
    );
}
