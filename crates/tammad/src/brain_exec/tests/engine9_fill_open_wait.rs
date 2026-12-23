//! Engine 9 (`calls_and_fill`) and open waits, run through the real brain-client driver
//! (`BrainService::run_in_context` → `RemoteRunDriver`, a v2 start that declares
//! `calls_and_fill`, as the server requires) with the daemon's own executor
//! ([`DaemonExecutor`]) against the mock Brain, on made-up flows in the contract's shapes
//! (`tamma-brain` `schemas/contract/brain-protocol-contract.v1.json`, `steps[0]`, `steps[13]`,
//! `waits.kinds[5]`, `receipts[7]`).
//!
//! Each test asserts what reached the model's brief, the receipt, the wait card and the
//! requests to the server. Parts Desktop does not run yet are `#[ignore]`d with their issue.

use super::triage_run::{brain_config, reply, world, world_with_event_poll, World, SEAT};
use super::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tamma_brain_client::protocol::{
    AwaitHumanDirective, ExactCall, HumanWaitKind, ModelTier, Role, StepDirective, WaitOption,
};
use tamma_brain_client::service::{RunIdParams, RunPendingParams};
use tamma_brain_client::{BrainService, ConfigureParams};

/// The earlier stage's saved reply: a JSON object the fills read fields from.
const PLAN_REPLY: &str = r#"Plan ready.
```json
{"files": 3, "title": "Tidy the parser", "questions": ["Keep the old API?", "keep the old api?", "Split the module?"]}
```"#;

fn step(seq: u32, stage: &str, role: Role, calls: Vec<ExactCall>) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage}-{seq}"),
        step_seq: seq,
        stage_id: stage.to_owned(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("Unfilled brief of {stage}."),
        acceptance_checks: Vec::new(),
        exact_calls: calls,
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-e9".into(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        reads_stages: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
    }
}

fn turn(role: Role) -> ExactCall {
    ExactCall::ProviderTurn {
        role,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read".into()],
        max_turns: Some(2),
        skill: None,
        timeout_ms: None,
    }
}

fn plan_step() -> StepDirective {
    step(1, "plan", Role::Planner, vec![turn(Role::Planner)])
}

fn wait(wait_id: &str, stage: &str, question: &str) -> AwaitHumanDirective {
    AwaitHumanDirective {
        wait_id: wait_id.into(),
        step_seq: 2,
        stage_id: stage.into(),
        kind: HumanWaitKind::PlanDecision,
        reason_code: None,
        question: question.into(),
        options: vec![
            WaitOption {
                id: "yes".into(),
                label: "Tidy them".into(),
            },
            WaitOption {
                id: "no".into(),
                label: "Leave them".into(),
            },
        ],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        timeout: None,
        binds: None,
        evidence_stage_id: None,
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    }
}

fn in_ten_minutes() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap() + 600_000
}

/// Every provider turn's input, in order; each turn answers with the next reply.
fn script_turns(w: &World, replies: &[&str]) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    for r in replies {
        let (seen, r) = (Arc::clone(&seen), (*r).to_owned());
        w.account.next_turn_from(move |req| {
            seen.lock().unwrap().push(req.input.clone());
            reply(r.clone())
        });
    }
    seen
}

fn start_params(workflow_id: &str, wait: bool) -> tamma_brain_client::RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": workflow_id,
        "issue": {"title": "Made-up engine 9 run"},
        "inputs": {"size": "large"},
        "wait": wait,
    }))
    .unwrap()
}

/// The bodies the mock received on `path`.
fn bodies(w: &World, path: &str) -> Vec<Value> {
    w.mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p == path)
        .map(|(_, b)| b)
        .collect()
}

/// Starts `p` as Desktop starts a run it can run engine 9 on: v2, with its capabilities
/// (`calls_and_fill` among them) and a run context.
async fn start_v2(
    w: &World,
    p: tamma_brain_client::RunStartParams,
    exec: Arc<DaemonExecutor>,
) -> Value {
    // A hand-off start runs on the full Brain, which a paid seat reaches.
    w.svc
        .set_session(serde_json::from_value(json!({"seat_jwt": SEAT, "seat_tier": "pro"})).unwrap())
        .await
        .unwrap();
    w.svc
        .register_device(tamma_brain_client::RegisterParams { label: None })
        .await
        .unwrap();
    let context = tamma_brain_client::protocol::RunContext {
        device_id: w.svc.device_id().unwrap(),
        thread_id: "thread-made-up-e9".into(),
        project_id: None,
        request_id: None,
        origin: tamma_brain_client::protocol::RunOrigin::Chat,
    };
    let out = w.svc.run_in_context(p, context, exec).await.unwrap();
    let start = bodies(w, "/v1/workflows/start");
    assert_eq!(start[0]["protocol_version"], "v2", "{}", start[0]);
    assert!(
        start[0]["capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|v| v == "calls_and_fill")),
        "{}",
        start[0]
    );
    assert_eq!(start[0]["inputs"], json!({"size": "large"}));
    out
}

async fn pending_of(svc: &BrainService, run_id: &str) -> Vec<Value> {
    svc.run_pending(RunPendingParams {
        run_id: Some(run_id.to_owned()),
    })
    .map(|v| v["pending"].as_array().cloned().unwrap_or_default())
    .unwrap_or_default()
}

async fn until_pending(svc: &BrainService, run_id: &str) -> Value {
    for _ in 0..400 {
        if let Some(p) = pending_of(svc, run_id).await.into_iter().next() {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the run never showed its wait");
}

async fn until_status(svc: &BrainService, run_id: &str, want: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..400 {
        last = svc
            .run_status(RunIdParams {
                run_id: run_id.to_owned(),
            })
            .unwrap();
        if last["status"] == want {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the run never reached {want}: {last}");
}

fn respond(run_id: &str, wait_id: &str, choice: &str) -> tamma_brain_client::RunRespondParams {
    serde_json::from_value(
        json!({"run_id": run_id, "wait_id": wait_id, "choice": choice,
                                  "answered_by": "user"}),
    )
    .unwrap()
}

// ── A. brief_fill, after_calls and filled tracker params ──────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brief_fill_after_calls_and_filled_file_issue_params_run_through_the_driver() {
    let w = world().await;
    let mut build = step(
        2,
        "build",
        Role::Implementer,
        vec![
            turn(Role::Implementer),
            ExactCall::TrackerAction {
                action: "file_issue".into(),
                params: Some(json!({
                    "title": {"fill": "Follow up: {plan.title}"},
                    "body": {"fill": "Made {plan.files} files for {input.size}."},
                })),
            },
            ExactCall::TrackerAction {
                action: "file_issue".into(),
                params: Some(json!({
                    "title": "Second made-up follow-up",
                    "body": {"fill": "Check the {plan.files} files again."},
                    "labels": ["tech-debt"],
                })),
            },
        ],
    );
    build.reads_stages = vec!["plan".into()];
    build.brief_fill =
        Some(json!({"fill": "Build the widget in {plan.files} files for {input.size}."}));
    build.after_calls = Some(2);
    w.mock
        .set_playbook_directives("made-up-e9-fill", vec![plan_step(), build]);
    let seen = script_turns(&w, &[PLAN_REPLY, "Built it."]);

    let exec = w.executor("acme/app#9");
    let out = start_v2(&w, start_params("made-up-e9-fill", true), exec).await;
    assert_eq!(out["outcome"], "completed", "{out}");

    // The model got the filled brief, not the template.
    let inputs = seen.lock().unwrap().clone();
    assert_eq!(inputs.len(), 2, "{inputs:?}");
    assert!(
        inputs[1].contains("Build the widget in 3 files for large."),
        "{}",
        inputs[1]
    );
    assert!(!inputs[1].contains("{plan.files}") && !inputs[1].contains("Unfilled brief"));

    // Both trailing calls ran, in order, with their params filled on this computer.
    let creates = w.issues.creates();
    assert_eq!(creates.len(), 2, "{creates:?}");
    assert_eq!(creates[0].issue.title, "Follow up: Tidy the parser");
    assert!(
        creates[0].issue.body.starts_with("Made 3 files for large."),
        "{}",
        creates[0].issue.body
    );
    assert_eq!(creates[1].issue.title, "Second made-up follow-up");
    assert!(creates[1]
        .issue
        .body
        .starts_with("Check the 3 files again."));

    // The receipt reports each trailing call by position.
    let receipts = w.mock.receipts();
    let build_receipt = receipts
        .iter()
        .find(|r| r.get("calls").is_some())
        .unwrap_or_else(|| panic!("no receipt with calls: {receipts:?}"));
    assert_eq!(build_receipt["status"], "succeeded", "{build_receipt}");
    assert_eq!(
        build_receipt["calls"],
        json!([{"id": "call-0", "status": "done"}, {"id": "call-1", "status": "done"}])
    );
    // Only the build step carries `calls`.
    assert_eq!(
        receipts.iter().filter(|r| r.get("calls").is_some()).count(),
        1
    );

    // Filled text stayed here: no request to the server carries it.
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    for local in [
        "Tidy the parser",
        "Build the widget in 3",
        "Made 3 files",
        "large.",
    ] {
        assert!(!wire.contains(local), "{local} reached the server");
    }
}

/// The server refuses an engine 9 flow (`422 client_update_required`) unless the start
/// declares `calls_and_fill` (`BrainCellEngine9BridgeTests.A_client_that_does_not_know_a_field_starts_no_run`
/// at Tam-ma/tamma 5444175). A plain start (`brain.run.start`, a chat or a workflow run that is
/// not a hand-off) sends v1 with no capabilities at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "#1087: a plain start declares no calls_and_fill, so the server refuses engine 9 flows"]
async fn a_plain_start_declares_calls_and_fill() {
    let w = world().await;
    w.mock
        .set_playbook_directives("made-up-e9-caps", vec![plan_step()]);
    let _seen = script_turns(&w, &[PLAN_REPLY]);
    let exec = w.executor("acme/app#10");
    w.svc
        .run_from_chat(start_params("made-up-e9-caps", true), exec)
        .await
        .unwrap();
    let start = bodies(&w, "/v1/workflows/start");
    let caps = &start[0]["capabilities"];
    assert!(
        caps.as_array()
            .is_some_and(|c| c.iter().any(|v| v == "calls_and_fill")),
        "start body: {}",
        start[0]
    );
}

// ── A. question_fill and questions_from ───────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filled_wait_shows_the_filled_question_and_earlier_questions_then_goes_on() {
    let w = world().await;
    let mut ask = wait("wait-filled", "ask_tidy", "Tidy the files?");
    ask.question_fill = Some(json!({"fill": "Tidy {plan.files} files for {input.size}?"}));
    ask.questions_from = Some(json!({"stage": "plan", "field": "questions", "dedupe": true}));
    ask.reads_stages = vec!["plan".into()];
    ask.expires_at_ms = in_ten_minutes();
    let after = step(3, "tidy", Role::Implementer, vec![turn(Role::Implementer)]);
    w.mock
        .set_playbook_directives("made-up-e9-wait", vec![plan_step(), after]);
    w.mock
        .set_playbook_waits("made-up-e9-wait", vec![("plan", ask)]);
    let _seen = script_turns(&w, &[PLAN_REPLY, "Tidied."]);

    let exec = w.executor("acme/app#11");
    let started = start_v2(&w, start_params("made-up-e9-wait", false), exec).await;
    let run_id = started["run_id"].as_str().unwrap().to_owned();

    // The card: the filled question, then the earlier stage's questions, deduplicated.
    let card = until_pending(&w.svc, &run_id).await;
    assert_eq!(card["wait_id"], "wait-filled");
    assert_eq!(
        card["question"], "Tidy 3 files for large?\n\n- Keep the old API?\n- Split the module?",
        "{card}"
    );
    let options: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["yes", "no"]);

    w.svc
        .run_respond(respond(&run_id, "wait-filled", "yes"))
        .await
        .unwrap();
    until_status(&w.svc, &run_id, "completed").await;

    // The answer reached the server as ids only; no filled text left this computer.
    let answers = bodies(&w, "/v1/workflows/respond");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["wait_id"], "wait-filled");
    assert_eq!(answers[0]["choice"], "yes");
    assert_eq!(answers[0]["answered_by"], "user");
    assert!(answers[0].get("reason_code").is_none_or(Value::is_null));
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    for local in [
        "Tidy 3 files",
        "Keep the old API",
        "Split the module",
        "Tidy the parser",
    ] {
        assert!(!wire.contains(local), "{local} reached the server");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_whose_fill_has_no_stage_output_is_answered_not_shown() {
    let w = world().await;
    let mut ask = wait("wait-unfillable", "ask_tidy", "Tidy the files?");
    ask.question_fill = Some(json!({"fill": "Tidy {never_ran.files} files?"}));
    ask.expires_at_ms = in_ten_minutes();
    let after = step(3, "tidy", Role::Implementer, vec![turn(Role::Implementer)]);
    w.mock
        .set_playbook_directives("made-up-e9-unfilled", vec![plan_step(), after]);
    w.mock
        .set_playbook_waits("made-up-e9-unfilled", vec![("plan", ask)]);
    let _seen = script_turns(&w, &[PLAN_REPLY, "Tidied."]);

    let exec = w.executor("acme/app#12");
    let out = start_v2(&w, start_params("made-up-e9-unfilled", true), exec).await;
    assert_eq!(out["outcome"], "completed", "{out}");
    let answers = bodies(&w, "/v1/workflows/respond");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["wait_id"], "wait-unfillable");
    assert_eq!(answers[0]["answered_by"], "auto");
    assert_eq!(answers[0]["reason_code"], "missing_stage_output");
    assert!(answers[0].get("choice").is_none_or(Value::is_null));
}

// ── B. open wait ──────────────────────────────────────────────────────────────────────────

fn open_wait() -> AwaitHumanDirective {
    let mut ask = wait("wait-open", "confirm", "Go ahead with the made-up change?");
    ask.expires_at_ms = 0;
    ask.timeout = Some("none".into());
    ask
}

const OPEN_FLOW: &str = "made-up-open-wait";

fn install_open_flow(w: &World) {
    let after = step(3, "apply", Role::Implementer, vec![turn(Role::Implementer)]);
    w.mock
        .set_playbook_directives(OPEN_FLOW, vec![plan_step(), after]);
    w.mock
        .set_playbook_waits(OPEN_FLOW, vec![("plan", open_wait())]);
}

fn expired_events(w: &World, run_id: &str) -> Vec<Value> {
    w.mock
        .events(run_id)
        .into_iter()
        .filter(|e| e["kind"] == "run.human_wait_expired" || e["kind"] == "run.finished")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_wait_stays_open_across_many_event_reads_then_takes_the_answer() {
    let poll = Duration::from_millis(20);
    let w = world_with_event_poll(poll).await;
    install_open_flow(&w);
    let _seen = script_turns(&w, &[PLAN_REPLY, "Applied."]);
    let exec = w.executor("acme/app#13");
    let started = start_v2(&w, start_params(OPEN_FLOW, false), exec).await;
    let run_id = started["run_id"].as_str().unwrap().to_owned();

    let card = until_pending(&w.svc, &run_id).await;
    assert_eq!(card["wait_id"], "wait-open");
    assert_eq!(card["expires_at_ms"], 0, "{card}");
    assert_eq!(card["requires_user_answer"], true, "{card}");

    // Many event reads later it is still open, never expired.
    let reads_before = w.mock.count("/v1/workflows/events");
    tokio::time::sleep(poll * 40).await;
    assert!(
        w.mock.count("/v1/workflows/events") >= reads_before + 10,
        "the paused run did not keep reading its events"
    );
    let status = w
        .svc
        .run_status(RunIdParams {
            run_id: run_id.clone(),
        })
        .unwrap();
    assert_eq!(status["status"], "awaiting_human", "{status}");
    assert_eq!(pending_of(&w.svc, &run_id).await.len(), 1);
    assert!(expired_events(&w, &run_id).is_empty());

    w.svc
        .run_respond(respond(&run_id, "wait-open", "yes"))
        .await
        .unwrap();
    until_status(&w.svc, &run_id, "completed").await;
    let answers = bodies(&w, "/v1/workflows/respond");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["choice"], "yes");
    assert_eq!(answers[0]["answered_by"], "user");
}

/// Tamma stops (the daemon's shutdown, as at an app quit or update) while the run waits on an
/// open wait, then starts again on the same data folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "#1088: an open wait does not survive a restart (run cancelled locally, wait lost)"]
async fn an_open_wait_survives_a_restart_and_takes_the_answer_after_it() {
    let poll = Duration::from_millis(20);
    let w = world_with_event_poll(poll).await;
    install_open_flow(&w);
    let _seen = script_turns(&w, &[PLAN_REPLY, "Applied."]);
    let exec = w.executor("acme/app#14");
    let started = start_v2(&w, start_params(OPEN_FLOW, false), exec).await;
    let run_id = started["run_id"].as_str().unwrap().to_owned();
    until_pending(&w.svc, &run_id).await;

    // Stop.
    w.svc.shutdown(Duration::from_secs(5)).await;
    assert_eq!(
        w.mock.count("/v1/workflows/cancel"),
        0,
        "a stop must not cancel the run on the server"
    );

    // Start again on the same folder.
    let idle = Arc::new(DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    ));
    let svc2 = BrainService::open(brain_config(w._dir.path(), Some(poll)), idle).unwrap();
    svc2.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(w.mock.url()),
        engine: None,
    })
    .unwrap();
    svc2.set_session(
        serde_json::from_value(json!({"seat_jwt": SEAT, "seat_tier": "pro"})).unwrap(),
    )
    .await
    .unwrap();

    let after = svc2
        .run_status(RunIdParams {
            run_id: run_id.clone(),
        })
        .unwrap();
    let pending = pending_of(&svc2, &run_id).await;
    assert_eq!(
        (after["status"].as_str(), pending.len()),
        (Some("awaiting_human"), 1),
        "after the restart: status {after}, pending {pending:?}"
    );
    assert!(expired_events(&w, &run_id).is_empty());

    svc2.run_respond(respond(&run_id, "wait-open", "yes"))
        .await
        .unwrap();
    until_status(&svc2, &run_id, "completed").await;
}
