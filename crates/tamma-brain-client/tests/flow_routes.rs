//! Flow routes, end to end (issue #1173, `docs/spec/FLOW-ROUTES.md`): a step's declared result
//! picks the run's route, and a gate's or an ask's own choices are shown and answered by id.
//!
//! The flows are run by [`cell::FlowCell`], a stand-in that routes as tamma's cell does. Two are
//! real held development flows (`flow_routes/*.json`); the small ones here use made-up names,
//! so nothing passes because Desktop knows a name.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::client::RemoteWorkflowBrain;
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    Artifact, CallOutcome, ExactCallExecutor, HumanAnswer, HumanWaits, PendingHuman,
    RemoteRunDriver, RetryPolicy, RunOutcome, StepContext,
};
use tamma_brain_client::protocol::{
    capabilities_for, AnsweredBy, DocumentKind, ExactCall, IssueContext, StartRunRequest,
    PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::BrainStore;
use tamma_brain_client::BrainResult;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[path = "flow_routes/cell.rs"]
mod cell;

use cell::{Answer, FlowCell, RUN_ID};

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
}

/// Plays each stage's turns in order. The last one repeats, and a stage without a script does
/// its work (or approves, on a review).
struct Script(Mutex<BTreeMap<String, VecDeque<Turn>>>);

impl Script {
    fn turn(&self, stage_id: &str) -> Option<Turn> {
        let mut turns = self.0.lock().unwrap();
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
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        let review = ctx.directive.review_vote == Some(true);
        let turn = self.turn(&ctx.directive.stage_id).unwrap_or(if review {
            Turn::Votes(true)
        } else {
            Turn::Says(json!({"summary": "done"}))
        });
        match turn {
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
            Turn::Fails => CallOutcome::failed("step.failed"),
        }
    }
}

/// A run of one flow against the stand-in.
struct Run {
    cell: FlowCell,
    waits: HumanWaits,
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
        let script = Script(Mutex::new(
            script
                .into_iter()
                .map(|(stage, turns)| (stage.to_owned(), VecDeque::from(turns)))
                .collect(),
        ));
        let waits = HumanWaits::default();
        let driver = RemoteRunDriver::new(brain, store, Arc::new(script), CancellationToken::new())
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
    // With a deadline or without one, a gate's choices are the person's. `decline` is one of
    // this flow's own ids and is not marked.
    for timeout in [Value::Null, json!("none")] {
        let run = Run::start(gated_flow(timeout), vec![]).await;
        let wait = run.question().await;
        for choice in ["ship-it", "redraft", "decline"] {
            assert!(
                run.answer(&wait, choice, AnsweredBy::Auto).await.is_err(),
                "{choice}"
            );
            assert_eq!(run.cell.responds(), Vec::<Value>::new(), "{choice}");
        }
        // The question is still there for the person.
        run.answer(&wait, "decline", AnsweredBy::User)
            .await
            .unwrap();
        let (_, cell) = run.finish().await;
        assert_eq!(cell.outcome().as_deref(), Some("kept_here"));
    }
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
