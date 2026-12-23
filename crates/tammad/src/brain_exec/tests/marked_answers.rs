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

/// The options of `card` the cell marked for the Orchestrator.
fn marked_on(card: &Value) -> Vec<String> {
    card["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["orchestrator"] == true)
        .filter_map(|o| o["id"].as_str().map(str::to_owned))
        .collect()
}

/// The start declared `marked_answers` (old code did not, so the cell sent it no marks).
fn declared(w: &World) {
    let starts = bodies(w, "/v1/workflows/start");
    assert_eq!(starts.len(), 1);
    let caps = starts[0]["capabilities"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(caps.contains(&json!("marked_answers")));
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
    let card = until_pending(&w.svc, &run_id).await;
    // An older cell marks nothing, and is still told this client reads marks.
    assert_eq!(marked_on(&card), Vec::<String>::new());
    declared(&w);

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
    let mut kept = approval("wait-kept", &[]);
    kept.answer_stays_local = Some(true);
    install(&w, vec![("plan", kept)]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#22").await;
    let card = until_pending(&w.svc, &run_id).await;
    assert_eq!(
        card["person_only"],
        Value::Null,
        "a new wait was already the person's alone"
    );

    // The cell refuses the automatic answer the client's own rule allowed.
    let mut automatic = answer(&run_id, "wait-kept", "decline", "auto");
    automatic.answer = Some(AUTO_NOTE.into());
    let refused = w.svc.run_respond(automatic).await;
    assert!(
        refused.is_err(),
        "the refused automatic answer reported success"
    );
    assert_eq!(answers(&w), vec![sent("wait-kept", "decline", "auto")]);
    // Kept with the run on this computer, so a restart never tries it again.
    assert!(w
        .svc
        .store()
        .wait_kept_for_person(&run_id, "wait-kept")
        .unwrap());
    // The refusal is in the run's events as the wait's id and a stable code, nothing more;
    // the automatic answer's text kept on this computer is gone.
    let refusals = outbox(&w, "BRAIN.RUN.ANSWER_REFUSED");
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0]["runId"], run_id.as_str());
    assert_eq!(refusals[0]["waitId"], "wait-kept");
    assert_eq!(refusals[0]["code"], "TAMMA_AI.APPROVAL_REQUIRES_USER");
    assert!(!kept_step_texts(&w).iter().any(|t| t.contains(AUTO_NOTE)));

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

    // The person's answer goes through, as a request of its own: a gateway that replays by
    // request id never hands it the refusal.
    let mut persons = answer(&run_id, "wait-kept", "approve", "user");
    persons.answer = Some(PERSON_NOTE.into());
    ok(w.svc.run_respond(persons).await, "the person's answer");
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(
        answers(&w),
        vec![
            sent("wait-kept", "decline", "auto"),
            sent("wait-kept", "approve", "user"),
        ]
    );
    let ids: Vec<String> = bodies(&w, RESPOND)
        .iter()
        .map(|b| {
            b["client_request_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(!ids[0].is_empty() && !ids[1].is_empty());
    assert_ne!(ids[0], ids[1]);
    assert!(kept_step_texts(&w).iter().any(|t| t.contains(PERSON_NOTE)));
    assert!(!kept_step_texts(&w).iter().any(|t| t.contains(AUTO_NOTE)));
}

/// tamma-brain #130 (live on Lite, and on Full through the gateway): an automatic answer that
/// would complete a run with open findings is refused with the recorded `400
/// {"code":"bad_request","message":"bad request: approval_requires_user"}`, even for an option
/// the wait marked for the Orchestrator (without the mark this client never sends it: an
/// unmarked `complete` is not one an automatic answer may pick). The same path as any refusal: the wait reopens for the person,
/// the card comes back as theirs alone, no second automatic answer is sent, and the person's
/// answer finishes the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lite_refusal_to_complete_with_failed_done_checks_reopens_the_wait_for_the_person() {
    let w = world_with_event_poll(Duration::from_millis(20)).await;
    w.mock.lite_cell();
    let mut checks = wait(
        "wait-checks",
        "verify",
        "The done checks failed. Repair, or complete anyway?",
    );
    checks.reason_code = Some("done_checks_failed".into());
    checks.options = vec![option("repair", false), option("complete", true)];
    install(&w, vec![("plan", checks)]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#25").await;
    let card = until_pending(&w.svc, &run_id).await;
    assert_eq!(card["wait_id"], "wait-checks");
    assert_eq!(card["person_only"], Value::Null);

    let refused = w
        .svc
        .run_respond(answer(&run_id, "wait-checks", "complete", "auto"))
        .await;
    assert!(
        refused.is_err(),
        "the refused automatic answer reported success"
    );
    // It reached the cell, and the cell refused it (the mock records a request before it
    // replies, so both are in by the time the answer comes back).
    assert_eq!(answers(&w), vec![sent("wait-checks", "complete", "auto")]);
    assert_eq!(
        w.mock
            .seen()
            .iter()
            .filter(|s| s.path == RESPOND && s.status == 400)
            .count(),
        1
    );
    assert!(w
        .svc
        .store()
        .wait_kept_for_person(&run_id, "wait-checks")
        .unwrap());
    let refusals = outbox(&w, "BRAIN.RUN.ANSWER_REFUSED");
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0]["waitId"], "wait-checks");
    assert_eq!(refusals[0]["code"], "TAMMA_AI.APPROVAL_REQUIRES_USER");

    // The wait reopens, and its card is back, the person's alone.
    assert_eq!(status_of(&w.svc, &run_id), "awaiting_human");
    let card = the_card(&w, &run_id).await;
    assert_eq!(card["wait_id"], "wait-checks");
    assert_eq!(card["person_only"], true);
    let ids: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["repair", "complete"]);
    assert!(w
        .svc
        .run_respond(answer(&run_id, "wait-checks", "complete", "auto"))
        .await
        .is_err());
    assert_eq!(answers(&w).len(), 1);

    ok(
        w.svc
            .run_respond(answer(&run_id, "wait-checks", "complete", "user"))
            .await,
        "the person's answer",
    );
    until_status(&w.svc, &run_id, "completed").await;
    assert_eq!(
        answers(&w),
        vec![
            sent("wait-checks", "complete", "auto"),
            sent("wait-checks", "complete", "user"),
        ]
    );
}

const AUTO_NOTE: &str = "AUTO-NOTE-never-the-persons";
const PERSON_NOTE: &str = "PERSON-NOTE-their-own-words";

/// The payloads of the run store's `event_type` events, oldest first.
fn outbox(w: &World, event_type: &str) -> Vec<Value> {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([event_type], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|raw| serde_json::from_str::<Value>(&raw.unwrap()).unwrap())
        .collect()
}

/// Every step text the run store keeps on this computer for later steps.
fn kept_step_texts(w: &World) -> Vec<String> {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT response FROM receipts WHERE scope = 'inputs.kept.cloud.steps'")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .flat_map(|raw| {
            let steps: Vec<Value> = serde_json::from_str(&raw.unwrap()).unwrap();
            steps
                .into_iter()
                .filter_map(|s| s["text"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect()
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
    let card = until_pending(&w.svc, &run_id).await;
    // The cell sends the mark only to a client that declared `marked_answers`: without it the
    // card has no mark, and the automatic answer below is not allowed.
    declared(&w);
    assert_eq!(marked_on(&card), vec!["approve".to_owned()]);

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
    let mut second = approval("wait-two", &["decline"]);
    second.expires_at_ms = 0;
    install(&w, vec![("plan", first), ("apply", second)]);
    script_turns(&w, &["Planned.", "Applied.", "Finished."]);
    let run_id = started(&w, "acme/app#24").await;
    let card = until_pending(&w.svc, &run_id).await;
    declared(&w);
    assert_eq!(marked_on(&card), vec!["approve".to_owned()]);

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
    // The second wait's own mark, not the first one's.
    assert_eq!(marked_on(&card), vec!["decline".to_owned()]);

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
