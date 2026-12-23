//! Who may answer a wait (`marked_answers`, tamma #867), through the real brain-client driver
//! against the mock Brain: an older cell takes an automatic answer the client's own rules
//! allow, as 0.1.70 did; a cell that takes only marked options refuses it with
//! `400 approval_requires_user`, and the wait then stays open for the person, who sees the
//! card and is never sent the automatic answer again; a marked option is taken with
//! `answered_by: auto`; and the marks are read wait by wait.
//!
//! No assert message carries a request body, a response body or an error.

use super::engine9_fill_open_wait::{
    bodies, in_ten_minutes, ok, pending_of, plan_step, script_turns, start_params, start_v2,
    status_of, step, turn, until_pending, until_status, wait,
};
use super::triage_run::{world_with_event_poll, World};
use serde_json::{json, Value};
use std::time::Duration;
use tamma_brain_client::protocol::{AwaitHumanDirective, Role, WaitOption};

const FLOW: &str = "made-up-marked-answers";
const RESPOND: &str = "/v1/workflows/respond";

fn option(id: &str, marked: bool) -> WaitOption {
    WaitOption {
        id: id.into(),
        label: id.into(),
        orchestrator: marked,
    }
}

/// An approval with a deadline: the client's own rule lets an automatic answer pick its
/// `decline` (0.1.70), and `marked` names the options the cell marked for the Orchestrator.
fn approval(wait_id: &str, marked: &[&str]) -> AwaitHumanDirective {
    let mut w = wait(wait_id, "confirm", "Go ahead with the made-up change?");
    w.options = ["approve", "decline"]
        .into_iter()
        .map(|id| option(id, marked.contains(&id)))
        .collect();
    w.expires_at_ms = in_ten_minutes();
    w
}

/// `plan`, then `waits` (each after the stage it names), then `apply` and `finish`.
fn install(w: &World, waits: Vec<(&str, AwaitHumanDirective)>) {
    let apply = step(3, "apply", Role::Implementer, vec![turn(Role::Implementer)]);
    let finish = step(
        4,
        "finish",
        Role::Implementer,
        vec![turn(Role::Implementer)],
    );
    w.mock
        .set_playbook_directives(FLOW, vec![plan_step(), apply, finish]);
    w.mock.set_playbook_waits(FLOW, waits);
}

fn answer(
    run_id: &str,
    wait_id: &str,
    choice: &str,
    by: &str,
) -> tamma_brain_client::RunRespondParams {
    serde_json::from_value(
        json!({"run_id": run_id, "wait_id": wait_id, "choice": choice, "answered_by": by}),
    )
    .unwrap()
}

/// `(wait_id, choice, answered_by)` of every answer the server received, in order.
fn answers(w: &World) -> Vec<[Option<String>; 3]> {
    bodies(w, RESPOND)
        .iter()
        .map(|b| {
            let field = |k: &str| b[k].as_str().map(str::to_owned);
            [field("wait_id"), field("choice"), field("answered_by")]
        })
        .collect()
}

fn sent(wait_id: &str, choice: &str, by: &str) -> [Option<String>; 3] {
    [
        Some(wait_id.to_owned()),
        Some(choice.to_owned()),
        Some(by.to_owned()),
    ]
}

async fn started(w: &World, issue: &str) -> String {
    let exec = w.executor(issue);
    let out = start_v2(w, start_params(FLOW, false), exec).await;
    out["run_id"].as_str().unwrap().to_owned()
}

async fn the_card(w: &World, run_id: &str) -> Value {
    let pending = pending_of(&w.svc, run_id).await;
    assert_eq!(pending.len(), 1, "the run does not show exactly one wait");
    pending[0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_cell_takes_the_automatic_answer_the_client_allows() {
    let w = world_with_event_poll(Duration::from_millis(20)).await;
    install(&w, vec![("plan", approval("wait-old", &[]))]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#21").await;
    until_pending(&w.svc, &run_id).await;

    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-old", "decline", "auto"))
            .await,
        "the automatic decline",
    );
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(answers(&w), vec![sent("wait-old", "decline", "auto")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_automatic_answer_leaves_the_wait_to_the_person_for_good() {
    let w = world_with_event_poll(Duration::from_millis(20)).await;
    w.mock.marks_only_cell();
    install(&w, vec![("plan", approval("wait-kept", &[]))]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#22").await;
    let card = until_pending(&w.svc, &run_id).await;
    assert_eq!(
        card["person_only"],
        Value::Null,
        "a new wait is kept for the person"
    );

    // The cell refuses the automatic answer the client's own rule allowed.
    let refused = w
        .svc
        .run_respond(answer(&run_id, "wait-kept", "decline", "auto"))
        .await;
    assert!(
        refused.is_err(),
        "the refused automatic answer reported success"
    );
    assert_eq!(answers(&w), vec![sent("wait-kept", "decline", "auto")]);

    // The run still waits, and the person sees the same card, now theirs alone.
    assert_eq!(status_of(&w.svc, &run_id), "awaiting_human");
    let card = the_card(&w, &run_id).await;
    assert_eq!(card["wait_id"], "wait-kept");
    assert_eq!(card["person_only"], true);
    let ids: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["approve", "decline"]);

    // No second automatic try reaches the server.
    let again = w
        .svc
        .run_respond(answer(&run_id, "wait-kept", "decline", "auto"))
        .await;
    assert!(again.is_err(), "a second automatic answer was taken");
    assert_eq!(answers(&w).len(), 1);

    // The person's answer goes through.
    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-kept", "approve", "user"))
            .await,
        "the person's answer",
    );
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(
        answers(&w),
        vec![
            sent("wait-kept", "decline", "auto"),
            sent("wait-kept", "approve", "user"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marked_option_is_answered_with_answered_by_auto() {
    let w = world_with_event_poll(Duration::from_millis(20)).await;
    w.mock.marks_only_cell();
    let mut marked = approval("wait-marked", &["approve"]);
    marked.expires_at_ms = 0;
    install(&w, vec![("plan", marked)]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#23").await;
    until_pending(&w.svc, &run_id).await;

    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-marked", "approve", "auto"))
            .await,
        "the automatic answer to a marked option",
    );
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(answers(&w), vec![sent("wait-marked", "approve", "auto")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_marks_are_read_wait_by_wait() {
    let w = world_with_event_poll(Duration::from_millis(20)).await;
    w.mock.marks_only_cell();
    let mut first = approval("wait-one", &["approve"]);
    first.expires_at_ms = 0;
    let mut second = approval("wait-two", &[]);
    second.expires_at_ms = 0;
    install(&w, vec![("plan", first), ("apply", second)]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#24").await;
    until_pending(&w.svc, &run_id).await;

    // The first wait marks `approve`: the automatic answer is taken.
    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-one", "approve", "auto"))
            .await,
        "the automatic answer to the first wait",
    );
    for _ in 0..400 {
        if the_next_wait_is(&w, &run_id, "wait-two").await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let card = the_card(&w, &run_id).await;
    assert_eq!(card["wait_id"], "wait-two");

    // The same choice on the next wait, unmarked there, is the person's.
    let refused = w
        .svc
        .run_respond(answer(&run_id, "wait-two", "approve", "auto"))
        .await;
    assert!(
        refused.is_err(),
        "an unmarked option took an automatic answer"
    );
    assert_eq!(answers(&w), vec![sent("wait-one", "approve", "auto")]);
    assert_eq!(status_of(&w.svc, &run_id), "awaiting_human");

    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-two", "approve", "user"))
            .await,
        "the person's answer to the second wait",
    );
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(
        answers(&w),
        vec![
            sent("wait-one", "approve", "auto"),
            sent("wait-two", "approve", "user"),
        ]
    );
}

async fn the_next_wait_is(w: &World, run_id: &str, wait_id: &str) -> bool {
    pending_of(&w.svc, run_id)
        .await
        .first()
        .is_some_and(|p| p["wait_id"] == wait_id)
}
