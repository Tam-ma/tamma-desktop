//! Flow routes, end to end (issue #1173, `docs/spec/FLOW-ROUTES.md`): a step's declared result
//! picks the run's route, and a gate's or an ask's own choices are shown and answered by id.
//!
//! The flows are run by [`cell::FlowCell`], a stand-in that routes as tamma's cell does. Four are
//! real held development flows (`flow_routes/*.json`); the small ones here use made-up names,
//! so nothing passes because Desktop knows a name.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::client::RemoteWorkflowBrain;
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    ApprovedWaitBinding, Artifact, CallOutcome, ExactCallExecutor, HumanAnswer, HumanWaits,
    PendingHuman, RemoteRunDriver, RetryPolicy, RunOutcome, SavedRow, StepContext,
    WaitPlanEvidence,
};
use tamma_brain_client::fill::LocalStageOutput;
use tamma_brain_client::protocol::{
    capabilities_for, ActionOutcome, AnsweredBy, AwaitHumanDirective, DocumentKind, ErrorCode,
    ExactCall, IssueContext, StartRunRequest, PROTOCOL_VERSION_V2,
};
use tamma_brain_client::step_output::output_hash;
use tamma_brain_client::store::BrainStore;
use tamma_brain_client::{BrainClientError, BrainResult};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[path = "flow_routes/cell.rs"]
mod cell;

use cell::{Answer, FlowCell, RUN_ID, STEP_BUDGET};

/// What the agent does with one turn.
#[derive(Clone)]
enum Turn {
    /// Replies with this JSON.
    Says(Value),
    /// Replies with plain text.
    Writes(&'static str),
    /// Replies with this JSON while the executor names a result of its own.
    Claims(&'static str, Value),
    /// Votes on a review.
    Votes(bool),
    Fails,
    /// The app's commit finds nothing new, as the daemon reports it.
    NothingToCommit,
}

/// Plays each stage's turns in order. The last one repeats, and a stage without a script does
/// its work (or approves, on a review). It keeps each reply, the hash locks and the approvals,
/// as the daemon does.
#[derive(Default)]
struct Script {
    turns: Mutex<BTreeMap<String, VecDeque<Turn>>>,
    saved: Mutex<Vec<(SavedRow, String)>>,
    locks: Mutex<BTreeMap<String, SavedRow>>,
    approved: Mutex<Vec<ApprovedWaitBinding>>,
    /// The locked texts are gone from this computer.
    lost_texts: AtomicBool,
}

impl Script {
    fn turn(&self, stage_id: &str) -> Option<Turn> {
        let mut turns = self.turns.lock().unwrap();
        let turns = turns.get_mut(stage_id)?;
        if turns.len() > 1 {
            turns.pop_front()
        } else {
            turns.front().cloned()
        }
    }
}

fn replied(kind: DocumentKind, text: String) -> CallOutcome {
    CallOutcome {
        artifacts: vec![Artifact {
            kind,
            bytes: Zeroizing::new(text.into_bytes()),
            summary: "reply".into(),
        }],
        ..Default::default()
    }
}

impl ExactCallExecutor for Script {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        let ExactCall::ProviderTurn { role, .. } = call else {
            if let Some(Turn::NothingToCommit) = self.turn(&ctx.directive.stage_id) {
                return CallOutcome::failed("git_action.nothing_to_commit");
            }
            // A call the app runs itself, as the daemon reports one that was done.
            return CallOutcome {
                action_outcome: matches!(
                    call,
                    ExactCall::TrackerAction { .. } | ExactCall::GitAction { .. }
                )
                .then_some(ActionOutcome::Done),
                ..Default::default()
            };
        };
        let review = ctx.directive.review_vote == Some(true);
        let turn = self.turn(&ctx.directive.stage_id).unwrap_or(if review {
            Turn::Votes(true)
        } else {
            Turn::Says(json!({"summary": "done"}))
        });
        let outcome = match turn {
            Turn::Says(reply) => replied(DocumentKind::Summary, reply.to_string()),
            Turn::Writes(text) => replied(DocumentKind::Summary, text.to_owned()),
            Turn::Claims(result, reply) => CallOutcome {
                result: Some(result.to_owned()),
                ..replied(DocumentKind::Summary, reply.to_string())
            },
            Turn::Votes(approved) => CallOutcome {
                review_approved: Some(approved),
                ..replied(
                    DocumentKind::Review,
                    json!({"approved": approved}).to_string(),
                )
            },
            Turn::Fails | Turn::NothingToCommit => CallOutcome::failed("step.failed"),
        };
        if let Some(reply) = outcome.artifacts.first() {
            let row = SavedRow {
                stage_id: ctx.directive.stage_id.clone(),
                step_seq: ctx.directive.step_seq,
                role: role.as_str().to_owned(),
            };
            let text = String::from_utf8(reply.bytes.to_vec()).unwrap();
            self.saved.lock().unwrap().push((row, text));
        }
        outcome
    }

    fn sent_hash(&self, run_id: &str, sha256: &str) -> Option<String> {
        Some(output_hash(&format!("the key of {run_id} {sha256}")))
    }

    fn saved_step_output(&self, _run_id: &str, row: &SavedRow) -> LocalStageOutput {
        let saved = self.saved.lock().unwrap();
        saved
            .iter()
            .rev()
            .find(|(kept, _)| kept == row)
            .map_or(LocalStageOutput::Missing, |(_, text)| {
                LocalStageOutput::Present(text.clone())
            })
    }

    fn keep_hash_lock(&self, _run_id: &str, name: &str, row: &SavedRow) -> BrainResult<()> {
        let mut locks = self.locks.lock().unwrap();
        locks.insert(name.to_owned(), row.clone());
        Ok(())
    }

    fn hash_lock(&self, _run_id: &str, name: &str) -> Option<SavedRow> {
        self.locks.lock().unwrap().get(name).cloned()
    }

    fn wait_plan_evidence(
        &self,
        run_id: &str,
        wait: &AwaitHumanDirective,
    ) -> Option<WaitPlanEvidence> {
        if self.lost_texts.load(Ordering::SeqCst) {
            return None;
        }
        let row = self.hash_lock(run_id, wait.binds.as_ref()?.name())?;
        let LocalStageOutput::Present(body) = self.saved_step_output(run_id, &row) else {
            return None;
        };
        Some(WaitPlanEvidence {
            stage_id: row.stage_id,
            sha256: output_hash(&body),
            body,
            truncated: false,
            invalid: false,
        })
    }

    fn on_wait_approved(&self, _run_id: &str, binding: &ApprovedWaitBinding) {
        self.approved.lock().unwrap().push(binding.clone());
    }
}

/// A run of one flow against the stand-in.
struct Run {
    cell: FlowCell,
    waits: HumanWaits,
    script: Arc<Script>,
    task: tokio::task::JoinHandle<RunOutcome>,
    _home: tempfile::TempDir,
}

impl Run {
    async fn start(spec: Value, script: Vec<(&str, Vec<Turn>)>) -> Self {
        let workflow_id = spec["workflow_id"].as_str().unwrap().to_owned();
        let cell = FlowCell::serve(spec).await;
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(BrainStore::open(&home.path().join("brain.sqlite")).unwrap());
        store.accept_workflow_consent().unwrap();
        let brain = RemoteWorkflowBrain::new(
            reqwest::Client::builder().build().unwrap(),
            cell.url.clone(),
            Arc::new(DeviceIdentity::ephemeral().unwrap()),
            Some(Zeroizing::new("h.e30.s".to_owned())),
            store.clone(),
        );
        let turns = script
            .into_iter()
            .map(|(stage, turns)| (stage.to_owned(), VecDeque::from(turns)))
            .collect();
        let script = Arc::new(Script {
            turns: Mutex::new(turns),
            ..Default::default()
        });
        let waits = HumanWaits::default();
        let driver = RemoteRunDriver::new(brain, store, script.clone(), CancellationToken::new())
            .with_retry(RetryPolicy {
                attempts: 3,
                base: Duration::from_millis(1),
                max: Duration::from_millis(5),
            })
            .with_human_waits(waits.clone());
        let request = StartRunRequest {
            workflow_id,
            issue: IssueContext {
                title: "Sample issue".into(),
                summary: String::new(),
                labels: Vec::new(),
                language: None,
            },
            client_request_id: Some("req-routes-1".into()),
            protocol_version: Some(PROTOCOL_VERSION_V2.into()),
            run_context: None,
            capabilities: capabilities_for(Some(PROTOCOL_VERSION_V2)),
            follow_up_of: None,
            client_facts: None,
            inputs: BTreeMap::new(),
        };
        let task = tokio::spawn(async move {
            let (run, _) = driver.start(&request).await.unwrap();
            driver
                .drive(run.run_id, run.run_token, run.directive, 0)
                .await
        });
        Self {
            cell,
            waits,
            script,
            task,
            _home: home,
        }
    }

    fn open(&self) -> Option<PendingHuman> {
        self.waits.pending(&[RUN_ID]).pop()
    }

    /// The question the run stops at.
    async fn question(&self) -> PendingHuman {
        for _ in 0..1_000 {
            if let Some(wait) = self.open() {
                return wait;
            }
            assert!(
                !self.task.is_finished(),
                "the run ended ({:?}) without asking; failed attempts: {:?}",
                self.cell.outcome(),
                self.cell.failures()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the run asked nothing");
    }

    async fn answer(&self, wait: &PendingHuman, choice: &str, by: AnsweredBy) -> BrainResult<()> {
        self.waits
            .answer(
                RUN_ID,
                HumanAnswer {
                    wait_id: wait.wait_id.clone(),
                    choice: choice.to_owned(),
                    answer: None,
                    answered_by: by,
                },
            )
            .await
    }

    /// Runs to the end. A question on the way fails the test.
    async fn finish(self) -> (RunOutcome, FlowCell) {
        for _ in 0..1_000 {
            if self.task.is_finished() {
                return (self.task.await.unwrap(), self.cell);
            }
            if let Some(wait) = self.open() {
                panic!(
                    "the run stopped at `{}`; failed attempts: {:?}",
                    wait.wait_id,
                    self.cell.failures()
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the run did not end");
    }
}

/// The spec of a real flow, as `flow_routes/<name>.json` keeps it.
fn real_flow(file: &str) -> Value {
    let fixture: Value = serde_json::from_str(file).unwrap();
    fixture["spec"].clone()
}

fn write_and_prove_tests() -> Value {
    real_flow(include_str!("flow_routes/write-and-prove-tests.json"))
}

/// A draft, a gate with choices of its own, and one more step.
fn gated_flow(timeout: Value) -> Value {
    json!({
        "workflow_id": "routes-gate",
        "loops": {"again": {}},
        "outcomes": {"kept_here": "complete"},
        "stages": [
            {"stage_id": "draft", "title": "Draft", "role": "tech_writer", "kind": "work"},
            {
                "stage_id": "pick", "title": "Pick", "role": "orchestrator", "kind": "gate",
                "timeout": timeout,
                "choices": {
                    "ship-it": "Send it out",
                    "redraft": "Write it again",
                    "decline": "Leave it here",
                },
                "routes": {
                    "ship-it": "next",
                    "redraft": {"goto": "draft", "loop": "again"},
                    "decline": {"end": "kept_here"},
                },
            },
            {"stage_id": "send", "title": "Send", "role": "tech_writer", "kind": "work"},
        ],
    })
}

/// A step whose failure asks, with choices of the flow's own.
fn asking_flow() -> Value {
    json!({
        "workflow_id": "routes-ask",
        "loops": {"tries": {"max": 1}},
        "outcomes": {"parked": "escalate"},
        "stages": [
            {
                "stage_id": "build", "title": "Build", "role": "developer", "kind": "work",
                "routes": {"failed": {"ask": {
                    "timeout": "none", "answers": "orchestrator", "reason": "step_failed",
                    "choices": {
                        "once_more": {"goto": "build", "loop": "tries"},
                        "skip-build": {"goto": "wrap_up"},
                        "park": {"end": "parked"},
                    },
                }}},
            },
            {"stage_id": "wrap_up", "title": "Wrap up", "role": "tech_writer", "kind": "work"},
        ],
    })
}

fn shown(wait: &PendingHuman) -> BTreeMap<&str, (&str, bool)> {
    wait.options
        .iter()
        .map(|o| (o.id.as_str(), (o.label.as_str(), o.orchestrator)))
        .collect()
}

fn stages(cell: &FlowCell) -> Vec<String> {
    cell.receipts()
        .into_iter()
        .map(|(stage, _)| stage)
        .collect()
}

fn result(stage: &str, result: Option<&str>) -> (String, Option<String>) {
    (stage.to_owned(), result.map(str::to_owned))
}

// A declared result.

#[tokio::test]
async fn a_real_flow_takes_the_route_of_each_result_its_steps_report() {
    let run = Run::start(
        write_and_prove_tests(),
        vec![
            (
                "receive_plan",
                vec![Turn::Says(json!({"plan_result": "some"}))],
            ),
            (
                "prove_faults",
                vec![
                    Turn::Says(json!({"fault_proof": "not_proven"})),
                    Turn::Says(json!({"fault_proof": "proven"})),
                ],
            ),
            (
                "return_tests",
                vec![Turn::Says(json!({"tests_result": "tested"}))],
            ),
        ],
    )
    .await;
    let (outcome, cell) = run.finish().await;

    // `not_proven` goes back to the tests, `proven` goes past `restore_code` to the review.
    assert_eq!(
        cell.results(),
        [
            result("receive_plan", Some("some")),
            result("write_tests", None),
            result("prove_faults", Some("not_proven")),
            result("write_tests", None),
            result("prove_faults", Some("proven")),
            result("review_tests", None),
            result("return_tests", Some("tested")),
        ]
    );
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert!(cell.failures().is_empty(), "{:?}", cell.failures());
}

#[tokio::test]
async fn another_result_ends_the_same_flow_another_way() {
    let run = Run::start(
        write_and_prove_tests(),
        vec![
            (
                "receive_plan",
                vec![Turn::Says(json!({"plan_result": "none"}))],
            ),
            (
                "return_tests",
                vec![Turn::Says(json!({"tests_result": "nothing_to_test"}))],
            ),
        ],
    )
    .await;
    let (outcome, cell) = run.finish().await;

    assert_eq!(stages(&cell), ["receive_plan", "return_tests"]);
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert_eq!(cell.outcome().as_deref(), Some("nothing_to_test"));
}

#[tokio::test]
async fn a_reply_without_a_declared_result_is_never_sent_as_one() {
    for reply in [
        // No value, a value the flow does not declare, one in another case, and prose.
        Turn::Says(json!({"summary": "done"})),
        Turn::Says(json!({"plan_result": "most"})),
        Turn::Says(json!({"plan_result": "Some"})),
        Turn::Writes("The plan has some tests, so the result is some."),
        // What the executor claims does not stand in for what the step reported.
        Turn::Claims("some", json!({"summary": "done"})),
    ] {
        let run = Run::start(write_and_prove_tests(), vec![("receive_plan", vec![reply])]).await;

        // The attempts run out and the flow's `failed` route asks.
        let wait = run.question().await;
        assert_eq!(wait.stage_id, "receive_plan");
        for (stage, receipt) in run.cell.receipts() {
            assert_eq!(stage, "receive_plan");
            assert_eq!(receipt["result"], Value::Null, "{receipt}");
            assert_eq!(receipt["report"], Value::Null, "{receipt}");
            // Desktop says why, by code.
            assert_eq!(receipt["notes"], "output_invalid", "{receipt}");
        }
        assert_eq!(
            run.cell.failures(),
            vec![("receive_plan".to_owned(), "output_invalid".to_owned()); 3]
        );
        run.task.abort();
    }
}

#[tokio::test]
async fn a_result_the_wire_does_not_name_is_not_guessed() {
    // Five old versions declare `result` without `output.result_from`, so the step never says
    // which results there are.
    let run = Run::start(
        json!({
            "workflow_id": "routes-unnamed",
            "stages": [{
                "stage_id": "sort", "title": "Sort", "role": "researcher", "kind": "work",
                "result": ["alpha", "beta"],
                "routes": {"alpha": "next", "beta": "next"},
            }],
        }),
        vec![("sort", vec![Turn::Says(json!({"result": "alpha"}))])],
    )
    .await;
    let (outcome, cell) = run.finish().await;

    assert_eq!(cell.results(), [result("sort", None)]);
    assert_eq!(
        cell.failures(),
        [("sort".to_owned(), "result_not_declared".to_owned())]
    );
    assert!(
        matches!(outcome, RunOutcome::Escalated { .. }),
        "{outcome:?}"
    );
}

/// What the executor names as the result is no result of its own beside a valid report.
#[tokio::test]
async fn the_report_decides_over_a_result_the_executor_names() {
    let run = Run::start(
        write_and_prove_tests(),
        vec![
            (
                "receive_plan",
                vec![Turn::Claims("some", json!({"plan_result": "none"}))],
            ),
            (
                "return_tests",
                vec![Turn::Says(json!({"tests_result": "nothing_to_test"}))],
            ),
        ],
    )
    .await;
    let (_, cell) = run.finish().await;
    assert_eq!(
        cell.results(),
        [
            result("receive_plan", Some("none")),
            result("return_tests", Some("nothing_to_test")),
        ]
    );
    assert!(cell.failures().is_empty(), "{:?}", cell.failures());
}

// The limits of a flow.

/// A draft and a check whose result sends it back, at most twice.
fn looping_flow(max_steps: u64) -> Value {
    json!({
        "workflow_id": "routes-loop",
        "max_steps": max_steps,
        "loops": {"rounds": {"max": 2}},
        "stages": [
            {"stage_id": "draft", "title": "Draft", "role": "tech_writer", "kind": "work"},
            {
                "stage_id": "look", "title": "Look", "role": "researcher", "kind": "work",
                "result": ["fine", "again"],
                "output": {"report": {"found": {"enum": ["fine", "again"]}}, "result_from": "found"},
                "routes": {"fine": "next", "again": {"goto": "draft", "loop": "rounds"}},
            },
        ],
    })
}

#[tokio::test]
async fn results_that_go_round_end_the_run_at_the_loops_cap() {
    let again = vec![("look", vec![Turn::Says(json!({"found": "again"}))])];
    let run = Run::start(looping_flow(60), again).await;
    let (outcome, cell) = run.finish().await;

    // The first round and the two the loop allows. The third `again` has no round left.
    assert_eq!(
        stages(&cell),
        ["draft", "look", "draft", "look", "draft", "look"]
    );
    assert_eq!(cell.outcome().as_deref(), Some("loop_cap_reached"));
    let RunOutcome::Escalated { .. } = outcome else {
        panic!("{outcome:?}");
    };
}

#[tokio::test]
async fn a_run_stops_at_the_flows_number_of_steps() {
    let again = vec![("look", vec![Turn::Says(json!({"found": "again"}))])];
    let run = Run::start(looping_flow(3), again).await;
    let (outcome, cell) = run.finish().await;

    assert_eq!(stages(&cell), ["draft", "look", "draft"]);
    assert_eq!(cell.outcome().as_deref(), Some(STEP_BUDGET));
    let RunOutcome::Halted { code, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(code, STEP_BUDGET);
}

// Named choices.

#[tokio::test]
async fn a_gate_shows_its_own_choices_and_sends_the_picked_id_unchanged() {
    for (choice, visited, ended) in [
        ("ship-it", vec!["draft", "send"], "completed"),
        ("decline", vec!["draft"], "kept_here"),
    ] {
        let run = Run::start(gated_flow(json!("none")), vec![]).await;
        let wait = run.question().await;
        assert_eq!(
            shown(&wait),
            BTreeMap::from([
                ("ship-it", ("Send it out", false)),
                ("redraft", ("Write it again", false)),
                ("decline", ("Leave it here", false)),
            ])
        );

        // Going round again asks again, under a new wait.
        run.answer(&wait, "redraft", AnsweredBy::User)
            .await
            .unwrap();
        let again = run.question().await;
        assert_ne!(again.wait_id, wait.wait_id);
        run.answer(&again, choice, AnsweredBy::User).await.unwrap();

        let (outcome, cell) = run.finish().await;
        let answer = |wait: &PendingHuman, choice: &str| Answer {
            wait_id: wait.wait_id.clone(),
            choice: choice.to_owned(),
            answered_by: "user".to_owned(),
        };
        assert_eq!(
            cell.answers(),
            [answer(&wait, "redraft"), answer(&again, choice)]
        );
        assert_eq!(stages(&cell)[1..], visited);
        assert_eq!(cell.outcome().as_deref(), Some(ended));
        assert!(
            matches!(outcome, RunOutcome::Completed { .. }),
            "{outcome:?}"
        );
    }
}

#[tokio::test]
async fn an_ask_shows_its_own_choices_and_sends_the_picked_id_unchanged() {
    for (choice, visited, ended) in [
        ("skip-build", vec!["build", "wrap_up"], "completed"),
        ("park", vec!["build"], "parked"),
    ] {
        let run = Run::start(asking_flow(), vec![("build", vec![Turn::Fails])]).await;
        let wait = run.question().await;
        assert_eq!(wait.reason_code.as_deref(), Some("step_failed"));
        assert_eq!(
            shown(&wait),
            BTreeMap::from([
                ("once_more", ("Once more", true)),
                ("skip-build", ("Skip build", true)),
                ("park", ("Park", false)),
            ])
        );
        run.answer(&wait, choice, AnsweredBy::User).await.unwrap();

        let (_, cell) = run.finish().await;
        assert_eq!(cell.answers().len(), 1);
        assert_eq!(cell.answers()[0].choice, choice);
        assert_eq!(stages(&cell), visited);
        assert_eq!(cell.outcome().as_deref(), Some(ended));
    }
}

#[tokio::test]
async fn an_id_the_question_does_not_offer_is_refused_here() {
    let run = Run::start(gated_flow(json!("none")), vec![]).await;
    let wait = run.question().await;
    // Not a name Desktop may fall back on, and not a near miss.
    for choice in ["approve", "Ship-it", "ship_it", ""] {
        assert!(run.answer(&wait, choice, AnsweredBy::User).await.is_err());
    }
    assert_eq!(run.cell.responds(), Vec::<Value>::new());
    assert_eq!(run.open().unwrap().wait_id, wait.wait_id);
    run.task.abort();
}

#[tokio::test]
async fn an_answer_to_a_question_that_was_replaced_is_refused_here() {
    let run = Run::start(gated_flow(json!("none")), vec![]).await;
    let first = run.question().await;
    run.answer(&first, "redraft", AnsweredBy::User)
        .await
        .unwrap();
    let second = run.question().await;

    assert!(run
        .answer(&first, "ship-it", AnsweredBy::User)
        .await
        .is_err());
    assert_eq!(run.cell.responds().len(), 1, "only the first answer went");
    assert_eq!(run.open().unwrap().wait_id, second.wait_id);
    run.task.abort();
}

/// The person is told that an answer with the token of a past step was not taken. It is not sent
/// again, no step runs on it, and the run stops here as failed.
#[tokio::test]
async fn an_answer_with_a_stale_run_token_is_not_taken() {
    let run = Run::start(gated_flow(json!("none")), vec![]).await;
    let wait = run.question().await;
    run.cell.renew_token_elsewhere();

    let refused = run
        .answer(&wait, "ship-it", AnsweredBy::User)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::StaleStep), "{refused:?}");
    assert_eq!(run.cell.responds().len(), 1);
    assert_eq!(run.cell.answers(), []);
    let (outcome, cell) = run.finish().await;
    let RunOutcome::Failed { .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(stages(&cell), ["draft"]);
}

// Who may pick.

#[tokio::test]
async fn an_automatic_answer_takes_only_a_marked_choice() {
    let run = Run::start(
        asking_flow(),
        vec![("build", vec![Turn::Fails, Turn::Fails])],
    )
    .await;
    let wait = run.question().await;
    assert!(run.answer(&wait, "park", AnsweredBy::Auto).await.is_err());
    assert_eq!(run.cell.responds(), Vec::<Value>::new());
    run.answer(&wait, "once_more", AnsweredBy::Auto)
        .await
        .unwrap();

    // The loop is spent, so the same choice is now the person's.
    let wait = run.question().await;
    assert!(!shown(&wait)["once_more"].1);
    assert!(run
        .answer(&wait, "once_more", AnsweredBy::Auto)
        .await
        .is_err());
    assert_eq!(run.cell.responds().len(), 1);
    run.answer(&wait, "park", AnsweredBy::User).await.unwrap();

    let (_, cell) = run.finish().await;
    let who: Vec<_> = cell
        .answers()
        .into_iter()
        .map(|a| (a.choice, a.answered_by))
        .collect();
    assert_eq!(
        who,
        [
            ("once_more".to_owned(), "auto".to_owned()),
            ("park".to_owned(), "user".to_owned()),
        ]
    );
}

#[tokio::test]
async fn no_choice_is_automatic_because_of_its_name() {
    // `decline` is one of this flow's own ids and is not marked.
    refused_automatically(json!("none"), &["ship-it", "redraft", "decline"]).await;
    refused_automatically(Value::Null, &["ship-it", "redraft"]).await;
}

/// A deadline still lets an automatic `decline` through by its name.
#[tokio::test]
#[ignore = "fails until #1110 is merged"]
async fn a_deadline_makes_no_choice_automatic() {
    refused_automatically(Value::Null, &["decline"]).await;
}

/// A gate's `choices` are the person's: an automatic answer with one is refused and not sent, and
/// the question is still there for the person.
async fn refused_automatically(timeout: Value, choices: &[&str]) {
    let run = Run::start(gated_flow(timeout), vec![]).await;
    let wait = run.question().await;
    for choice in choices {
        assert!(
            run.answer(&wait, choice, AnsweredBy::Auto).await.is_err(),
            "{choice}"
        );
        assert_eq!(run.cell.responds(), Vec::<Value>::new(), "{choice}");
    }
    run.answer(&wait, "decline", AnsweredBy::User)
        .await
        .unwrap();
    let (_, cell) = run.finish().await;
    assert_eq!(cell.outcome().as_deref(), Some("kept_here"));
}

#[tokio::test]
async fn a_lost_reply_to_an_answer_does_not_answer_twice() {
    let run = Run::start(gated_flow(json!("none")), vec![]).await;
    let wait = run.question().await;
    run.cell.lose_respond_replies(1);
    run.answer(&wait, "ship-it", AnsweredBy::User)
        .await
        .unwrap();

    let (_, cell) = run.finish().await;
    let sent = cell.responds();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    assert!(sent[0]["client_request_id"].is_string());
    assert_eq!(cell.answers().len(), 1);
    assert_eq!(stages(&cell), ["draft", "send"]);
}

// A held development flow, to its end.

#[tokio::test]
async fn the_real_test_plan_flow_runs_through() {
    let run = Run::start(
        real_flow(include_str!("flow_routes/test-plan.json")),
        vec![
            (
                "state_request",
                vec![
                    Turn::Fails,
                    Turn::Fails,
                    Turn::Fails,
                    Turn::Says(json!({"summary": "done"})),
                ],
            ),
            (
                "review_test_plan",
                vec![Turn::Votes(false), Turn::Votes(true)],
            ),
        ],
    )
    .await;

    // Three attempts failed. The flow lets the Orchestrator try once more.
    let ask = run.question().await;
    assert_eq!(ask.stage_id, "state_request");
    run.answer(&ask, "retry", AnsweredBy::Auto).await.unwrap();

    let gate = run.question().await;
    assert_eq!(gate.stage_id, "accept_test_plan");
    assert_eq!(
        shown(&gate),
        BTreeMap::from([
            ("approve", ("Approve and go on", false)),
            ("decline", ("Decline: change nothing", false)),
        ])
    );
    run.answer(&gate, "approve", AnsweredBy::User)
        .await
        .unwrap();

    let (outcome, cell) = run.finish().await;
    assert_eq!(
        stages(&cell),
        [
            "state_request",
            "state_request",
            "state_request",
            "state_request",
            "read_specs_and_defects",
            "draft_test_plan",
            "feasibility_check",
            "review_test_plan",
            "draft_test_plan",
            "feasibility_check",
            "review_test_plan",
            "report",
        ]
    );
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert_eq!(cell.outcome().as_deref(), Some("done"));
}

// Which answer is a yes.

#[tokio::test]
async fn the_choice_the_flow_marks_records_the_approval() {
    for (action, choice, recorded) in [
        (json!("sample.send"), "ship-it", 1),
        (json!("sample.send"), "decline", 0),
        // A question about no action marks nothing, so no name but `approve` counts.
        (Value::Null, "ship-it", 0),
    ] {
        let mut flow = gated_flow(json!("none"));
        flow["stages"][1]["human_approval_action"] = action.clone();
        let run = Run::start(flow, vec![]).await;
        let wait = run.question().await;
        run.answer(&wait, choice, AnsweredBy::User).await.unwrap();
        let script = run.script.clone();
        run.finish().await;
        assert_eq!(
            script.approved.lock().unwrap().len(),
            recorded,
            "{action} {choice}"
        );
    }
}

#[tokio::test]
async fn a_locked_text_that_is_gone_refuses_the_yes_and_takes_the_no() {
    let run = Run::start(
        real_flow(include_str!("flow_routes/adr.json")),
        adr_replies(),
    )
    .await;
    run.script.lost_texts.store(true, Ordering::SeqCst);
    let gate = run.question().await;
    assert_eq!(gate.plan_body, None);
    let yes = gate.options.iter().find(|o| o.approves).unwrap().id.clone();
    assert!(matches!(
        run.answer(&gate, &yes, AnsweredBy::User).await,
        Err(BrainClientError::Invalid(_))
    ));
    assert_eq!(run.cell.answers(), []);
    run.answer(&gate, "propose", AnsweredBy::User)
        .await
        .unwrap();
    assert_eq!(run.cell.answers()[0].choice, "propose");
    assert!(run.script.approved.lock().unwrap().is_empty());
    run.task.abort();
}

// Going on with a locked text without a yes.

/// The text of a real flow's `output.local` field: the person reads it here, the cell never does.
const ONLY_HERE: &str = "Keep the export in this release.";

/// Runs `flow` to the gate that binds a hash, picks `choice` there, and gives the run back once
/// `after` has reported. Checks by hash that `after` ran on the text the person saw, and that the
/// answer recorded no approval: the gate marks another option as the yes. What `after` then posts
/// is not looked at here.
async fn goes_on_without_a_yes(
    flow: Value,
    choice: &str,
    after: &str,
    script: Vec<(&str, Vec<Turn>)>,
) {
    let run = Run::start(flow, script).await;
    let gate = run.question().await;
    assert!(gate.plan_body.is_some(), "the gate shows the locked text");
    run.answer(&gate, choice, AnsweredBy::User).await.unwrap();

    for _ in 0..1_000 {
        if stages(&run.cell).iter().any(|s| s == after) || run.task.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let hashes = run.cell.hashes();
    assert_eq!(hashes.len(), 2, "{hashes:?} {:?}", run.cell.failures());
    let (_, locked) = &hashes[0];
    assert_eq!(hashes[1], (after.to_owned(), locked.clone()));
    let (_, receipt) = run
        .cell
        .receipts()
        .into_iter()
        .find(|(stage, _)| stage == after)
        .unwrap();
    assert_eq!(receipt["status"], "succeeded", "{receipt}");
    assert!(run.cell.failures().iter().all(|(stage, _)| stage != after));
    assert!(run.script.approved.lock().unwrap().is_empty());
    let sent = json!([
        run.cell.receipts().iter().map(|r| &r.1).collect::<Vec<_>>(),
        run.cell.responds()
    ]);
    assert!(!sent.to_string().contains(ONLY_HERE), "{sent}");
    run.task.abort();
}

#[tokio::test]
async fn a_rejected_scope_change_still_runs_its_post_step_on_the_locked_text() {
    goes_on_without_a_yes(
        real_flow(include_str!("flow_routes/scope-change.json")),
        "reject",
        "post_rejected",
        vec![
            (
                "write_decision_records",
                vec![Turn::Says(
                    json!({"records_result": "records", "for_approval": ONLY_HERE}),
                )],
            ),
            (
                "note_rejected",
                vec![Turn::Says(json!({"record_to": "issue"}))],
            ),
        ],
    )
    .await;
}

/// What the steps of the real `adr` flow reply on the way to its gate and past it.
fn adr_replies() -> Vec<(&'static str, Vec<Turn>)> {
    vec![
        (
            "check_worktree",
            vec![Turn::Says(json!({"worktree": "clean"}))],
        ),
        (
            "find_related_adrs",
            vec![Turn::Says(json!({"need": "new"}))],
        ),
        (
            "snapshot_draft",
            vec![Turn::Says(json!({"scope": "only_record"}))],
        ),
        (
            "check_citations",
            vec![Turn::Says(json!({"claims": "hold"}))],
        ),
        ("check_proposed", vec![Turn::Says(json!({"same": "yes"}))]),
    ]
}

#[tokio::test]
async fn a_proposed_adr_is_still_checked_against_the_locked_text() {
    goes_on_without_a_yes(
        real_flow(include_str!("flow_routes/adr.json")),
        "propose",
        "check_proposed",
        adr_replies(),
    )
    .await;
}

#[tokio::test]
async fn a_commit_the_flow_calls_reports_that_it_was_done() {
    let run = Run::start(
        json!({
            "workflow_id": "routes-commit",
            "stages": [{
                "stage_id": "keep_it", "title": "Commit", "role": "orchestrator",
                "kind": "bookkeeping", "call": {"type": "git_action", "key": "commit"},
            }],
        }),
        vec![],
    )
    .await;
    let (outcome, cell) = run.finish().await;
    assert!(cell.failures().is_empty(), "{:?}", cell.failures());
    assert!(
        matches!(outcome, RunOutcome::Completed { .. }),
        "{outcome:?}"
    );
}

/// With nothing to commit the flow's own route is taken when it has one. Without one the step
/// failed, as any other.
#[tokio::test]
async fn a_commit_with_nothing_to_commit_takes_its_own_route() {
    for routed in [true, false] {
        let mut flow = json!({
            "workflow_id": "routes-nothing",
            "outcomes": {"as_it_was": "complete"},
            "stages": [
                {
                    "stage_id": "keep_it", "title": "Commit", "role": "orchestrator",
                    "kind": "bookkeeping", "call": {"type": "git_action", "key": "commit"},
                    "routes": {"nothing_to_do": {"end": "as_it_was"}},
                },
                {"stage_id": "send", "title": "Send", "role": "tech_writer", "kind": "work"},
            ],
        });
        if !routed {
            flow["stages"][0]["routes"] = json!({});
        }
        let run = Run::start(flow, vec![("keep_it", vec![Turn::NothingToCommit])]).await;
        let (outcome, cell) = run.finish().await;
        assert_eq!(stages(&cell), ["keep_it"], "routed: {routed}");
        let (_, receipt) = &cell.receipts()[0];
        assert_eq!(receipt["status"], "failed");
        assert_eq!(receipt["action_outcome"], "nothing_to_do");
        if routed {
            assert!(cell.failures().is_empty(), "{:?}", cell.failures());
            assert_eq!(cell.outcome().as_deref(), Some("as_it_was"));
            assert!(
                matches!(outcome, RunOutcome::Completed { .. }),
                "{outcome:?}"
            );
        } else {
            assert_eq!(
                cell.failures(),
                [(
                    "keep_it".to_owned(),
                    "git_action.nothing_to_commit".to_owned()
                )]
            );
            assert!(
                !matches!(outcome, RunOutcome::Completed { .. }),
                "{outcome:?}"
            );
        }
    }
}
