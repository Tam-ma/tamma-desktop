//! A made-up engine 8 catalog flow through the real driver ([`BrainService`]), the mock Brain's
//! cell rules ([`tamma_brain_client::mock::CatalogStage`]) and [`DaemonExecutor`]:
//!
//! 1. `draft` declares an `output.report` (an enum, a count and a bool) and `hash.lock`s
//!    `proposal` (a name that is not its stage id);
//! 2. `confirm` is a gate with its own `choices` that `binds` `proposal`;
//! 3. `apply` must `hash.match` `proposal`.
//!
//! The report comes from the step's JSON reply, checked against the declaration (one repair
//! turn when it does not fit). The hash is the app's own: the SHA-256 of `draft`'s saved
//! output, never a value the model wrote. The gate shows exactly that output. `apply`
//! recomputes the hash just before it runs, so a saved output that changed after the lock
//! fires `hash_changed` and the step never runs.
//!
//! Which stage locked a hash is kept with the run's saved outputs, so a new driver (as after a
//! restart) finds it for the `match`.

use super::triage_run::{reply, world, World};
use serde_json::{json, Value};
use tamma_brain_client::mock::CatalogStage;
use tamma_brain_client::protocol::{
    ExactCall, ModelTier, Role, StagePrompt, StagePromptPart, StepDirective,
};

const FLOW: &str = "made-up-engine8";
/// A hash the model claims in its reply. The receipt must never carry it.
const MODEL_HASH: &str = "abababababababababababababababababababababababababababababababab";

pub(super) fn step(
    stage: &str,
    role: Role,
    output: Option<Value>,
    hash: Option<Value>,
) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage}"),
        step_seq: 0,
        stage_id: stage.into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("## {stage}\nDo the made-up {stage} step."),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-engine8".into(),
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
        output,
        hash,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
    }
}

fn draft_step() -> StepDirective {
    step(
        "draft",
        Role::Planner,
        Some(json!({"report": {
            "kind": {"enum": ["bug", "feature"]},
            "edits": {"count": true},
            "risky": {"bool": true},
        }})),
        Some(json!({"lock": "proposal"})),
    )
}

fn draft() -> CatalogStage {
    CatalogStage::Step(Box::new(draft_step()))
}

fn confirm() -> CatalogStage {
    CatalogStage::Gate {
        stage_id: "confirm".into(),
        binds: Some("proposal".into()),
        choices: vec![
            ("yes".into(), "Go ahead".into()),
            ("edit".into(), "Change it".into()),
        ],
        forward: vec!["yes".into()],
    }
}

fn apply() -> CatalogStage {
    CatalogStage::Step(Box::new(step(
        "apply",
        Role::Implementer,
        None,
        Some(json!({"match": "proposal"})),
    )))
}

fn install_flow(w: &World) {
    w.mock
        .set_catalog_flow(FLOW, vec![draft(), confirm(), apply()]);
}

fn sha256(text: &str) -> String {
    tamma_brain_client::device::sha256_hex(text.as_bytes())
}

/// The hash the receipt carries for `proposal`: 64 hex digits, never `text`'s own hash.
fn sent_for(receipt: &Value, text: &str) -> String {
    let sent = receipt["hashes"]["proposal"].as_str().unwrap().to_owned();
    assert!(
        tamma_brain_client::protocol::is_valid_sha256_hex(&sent),
        "{receipt}"
    );
    assert_ne!(sent, sha256(text), "{receipt}");
    sent
}

/// The open wait, once the run reaches it.
async fn open_wait(w: &World) -> Value {
    for _ in 0..400 {
        let pending = w
            .svc
            .run_pending(serde_json::from_value(json!({})).unwrap())
            .unwrap();
        if pending["count"] == 1 {
            return pending["pending"][0].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the run never reached the gate");
}

async fn answer(w: &World, wait: &Value, choice: &str) {
    w.svc
        .run_respond(
            serde_json::from_value(json!({
                "run_id": wait["run_id"], "wait_id": wait["wait_id"],
                "choice": choice, "answered_by": "user",
            }))
            .unwrap(),
        )
        .await
        .unwrap();
}

fn start_params() -> tamma_brain_client::RunStartParams {
    start(true)
}

fn start(wait: bool) -> tamma_brain_client::RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": FLOW,
        "issue": {"title": "Made-up engine 8 run"},
        "wait": wait,
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_reports_declared_values_locks_its_saved_output_and_the_gate_and_match_use_it() {
    let w = world().await;
    install_flow(&w);
    // First reply: `edits` missing, `kind` not a declared value, and a hash of its own.
    w.account.next_turn_from(|_| {
        reply(
            json!({"kind": "chore", "risky": false, "hashes": {"proposal": MODEL_HASH}})
                .to_string(),
        )
    });
    let repaired = json!({"kind": "bug", "edits": 3, "risky": true,
                          "plan": "Round the ledger totals once", "sha256": MODEL_HASH})
    .to_string();
    let saved = repaired.clone();
    w.account.next_turn_from(move |_| reply(saved));
    w.account
        .next_turn_from(|_| reply("Applied the plan.".into()));

    let exec = w.executor("acme/ledger#21");
    let run = w.svc.run_from_chat(start_params(), exec);
    let gate = async {
        let wait = open_wait(&w).await;
        // The person sees exactly what was hashed, bound to that hash.
        assert_eq!(wait["stage_id"], "confirm", "{wait}");
        assert_eq!(wait["binds"], "proposal", "{wait}");
        assert_eq!(wait["plan_stage_id"], "draft", "{wait}");
        assert_eq!(wait["plan_body"], repaired.as_str(), "{wait}");
        assert_eq!(wait["plan_sha256"], sha256(&repaired), "{wait}");
        assert_eq!(
            wait["options"],
            json!([{"id": "yes", "label": "Go ahead"}, {"id": "edit", "label": "Change it"}])
        );
        answer(&w, &wait, "yes").await;
    };
    let (result, ()) = tokio::join!(run, gate);
    let result = result.unwrap();
    assert_eq!(result["status"], "completed", "{result}");

    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_eq!(
        receipts[0]["report"],
        json!({"kind": "bug", "edits": 3, "risky": true}),
        "{receipts:?}"
    );
    let locked = sent_for(&receipts[0], &repaired);
    assert_ne!(locked, MODEL_HASH, "never one the reply gives");
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": locked}),
        "the same output has the same hash in the run"
    );
    assert!(receipts[1].get("report").is_none(), "{receipts:?}");

    let turns = w.account.requests();
    assert_eq!(turns.len(), 3, "the draft, its one repair, the apply step");
    // The reply format comes from the declaration.
    for field in [
        "\"kind\"",
        "\"edits\"",
        "\"risky\"",
        "\"bug\"",
        "\"feature\"",
    ] {
        assert!(turns[0].input.contains(field), "reply format names {field}");
    }
    // The repair turn names each problem.
    let repair = &turns[1].input;
    assert!(
        repair.contains("\"edits\" is missing"),
        "the repair turn names the missing field"
    );
    assert!(
        repair.contains("\"kind\" must be one of"),
        "the repair turn names the undeclared value"
    );
    assert!(turns[2].input.contains("## apply"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_match_step_whose_locked_output_changed_fires_hash_changed_and_never_runs() {
    let w = world().await;
    install_flow(&w);
    let drafted = json!({"kind": "feature", "edits": 0, "risky": false}).to_string();
    let saved = drafted.clone();
    w.account.next_turn_from(move |_| reply(saved));

    let exec = w.executor("acme/ledger#22");
    let row = exec.workflow.clone().expect("workflow row");
    let run = w.svc.run_from_chat(start_params(), exec);
    let gate = async {
        let wait = open_wait(&w).await;
        assert_eq!(wait["plan_sha256"], sha256(&drafted), "{wait}");
        // The saved output changes after it was locked and shown.
        let run_id = wait["run_id"].as_str().unwrap();
        w.wf.keep_cloud_output(
            &row,
            run_id,
            "planner",
            "draft",
            1,
            "changed after the lock",
        )
        .unwrap();
        answer(&w, &wait, "yes").await;
    };
    let (result, ()) = tokio::join!(run, gate);
    let result = result.unwrap();
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(
        result.to_string().contains("hash_changed"),
        "the cell fired hash_changed: {result}"
    );

    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_ne!(
        sent_for(&receipts[1], "changed after the lock"),
        sent_for(&receipts[0], &drafted),
        "the match reports the hash recomputed just before the step: {receipts:?}"
    );
    assert_eq!(
        w.account.requests().len(),
        1,
        "the apply step never ran on changed content"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_still_wrong_after_its_repair_turn_is_output_invalid() {
    let w = world().await;
    install_flow(&w);
    for _ in 0..2 {
        w.account.next_turn_from(|_| {
            reply(json!({"kind": "bug", "edits": -1, "risky": "yes"}).to_string())
        });
    }
    let exec = w.executor("acme/ledger#23");
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("output_invalid"), "{result}");

    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
    assert!(
        receipts[0].get("hashes").is_none(),
        "no lock on an output that failed its contract: {receipts:?}"
    );
    let turns = w.account.requests();
    assert_eq!(turns.len(), 2, "exactly one repair turn");
    assert!(turns[1].input.contains("\"edits\" must be a whole number"));
    assert!(turns[1].input.contains("\"risky\" must be true or false"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_whose_evidence_already_differs_from_its_bound_hash_refuses_approval() {
    let w = world().await;
    // `draft` locks, then `notes` (no hash) runs; while it runs, `draft`'s saved output changes,
    // so the gate opens on evidence that no longer hashes to `binds.sha256`.
    w.mock.set_catalog_flow(
        FLOW,
        vec![
            draft(),
            CatalogStage::Step(Box::new(step("notes", Role::Planner, None, None))),
            confirm(),
            apply(),
        ],
    );
    let drafted = json!({"kind": "bug", "edits": 1, "risky": false}).to_string();
    let saved = drafted.clone();
    w.account.next_turn_from(move |_| reply(saved));
    let exec = w.executor("acme/ledger#24");
    let row = exec.workflow.clone().expect("workflow row");
    let wf = w.wf.clone();
    let rewrite = row.clone();
    w.account.next_turn_from(move |req| {
        let run_id = req.workflow_id.strip_prefix("brain-").unwrap();
        wf.keep_cloud_output(
            &rewrite,
            run_id,
            "planner",
            "draft",
            1,
            "changed before the gate",
        )
        .unwrap();
        reply("Noted the plan.".into())
    });

    let run = w.svc.run_from_chat(start_params(), exec);
    let gate = async {
        let wait = open_wait(&w).await;
        assert_eq!(wait["stage_id"], "confirm", "{wait}");
        assert_ne!(
            wait["plan_body"], "changed before the gate",
            "the gate never shows unbound content as approvable: {wait}"
        );
        let refused = w
            .svc
            .run_respond(
                serde_json::from_value(json!({
                    "run_id": wait["run_id"], "wait_id": wait["wait_id"],
                    "choice": "yes", "answered_by": "user",
                }))
                .unwrap(),
            )
            .await;
        assert!(
            refused.is_err(),
            "approval of mismatched evidence: {refused:?}"
        );
        // The refusal leaves the wait open for the person (it has no deadline): the same wait
        // is still pending, and a change request ends it.
        let still = open_wait(&w).await;
        assert_eq!(still["wait_id"], wait["wait_id"], "{still}");
        answer(&w, &still, "edit").await;
    };
    let (result, ()) = tokio::join!(run, gate);
    let result = result.unwrap();
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("declined"), "{result}");
    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 2, "apply never ran: {receipts:?}");
    assert_eq!(w.account.requests().len(), 2, "draft and notes only");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gate_whose_evidence_already_differs_takes_a_change_request() {
    let w = world().await;
    w.mock.set_catalog_flow(
        FLOW,
        vec![
            draft(),
            CatalogStage::Step(Box::new(step("notes", Role::Planner, None, None))),
            confirm(),
            apply(),
        ],
    );
    let drafted = json!({"kind": "bug", "edits": 1, "risky": false}).to_string();
    w.account.next_turn_from(move |_| reply(drafted));
    let exec = w.executor("acme/ledger#25");
    let row = exec.workflow.clone().expect("workflow row");
    let wf = w.wf.clone();
    w.account.next_turn_from(move |req| {
        let run_id = req.workflow_id.strip_prefix("brain-").unwrap();
        wf.keep_cloud_output(
            &row,
            run_id,
            "planner",
            "draft",
            1,
            "changed before the gate",
        )
        .unwrap();
        reply("Noted the plan.".into())
    });
    let run = w.svc.run_from_chat(start_params(), exec);
    let gate = async {
        let wait = open_wait(&w).await;
        answer(&w, &wait, "edit").await;
    };
    let (result, ()) = tokio::join!(run, gate);
    let result = result.unwrap();
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("declined"), "{result}");
    assert_eq!(w.account.requests().len(), 2, "apply never ran");
}

/// Runs `draft` and opens the gate on the first service, then stops it (its driver and all it
/// held in memory go) and opens a second one on the same folders and database. `before_answer`
/// runs at the gate; the person then approves at the cell, and a new driver on the second
/// service runs the step the cell sends. Returns its outcome, the receipts and the draft.
async fn approve_after_a_restart(
    w: &World,
    reference: &str,
    before_answer: impl FnOnce(&str, &tamma_workflows::engine::WorkflowRow),
) -> (tamma_brain_client::RunOutcome, Vec<Value>, String) {
    install_flow(w);
    let drafted = json!({"kind": "feature", "edits": 2, "risky": false}).to_string();
    drive_after_a_restart(w, reference, drafted, before_answer).await
}

/// [`approve_after_a_restart`] for the flow the mock already has, whose `draft` replies `drafted`.
async fn drive_after_a_restart(
    w: &World,
    reference: &str,
    drafted: String,
    before_answer: impl FnOnce(&str, &tamma_workflows::engine::WorkflowRow),
) -> (tamma_brain_client::RunOutcome, Vec<Value>, String) {
    let saved = drafted.clone();
    w.account.next_turn_from(move |_| reply(saved));
    let exec = w.executor(reference);
    let row = exec.workflow.clone().expect("workflow row");
    w.svc.run_from_chat(start(false), exec).await.unwrap();
    let wait = open_wait(w).await;
    assert_eq!(wait["plan_sha256"], sha256(&drafted), "{wait}");
    let run_id = wait["run_id"].as_str().unwrap().to_owned();

    w.svc.shutdown(std::time::Duration::from_secs(5)).await;
    let svc = w.reopened_brain().await;
    before_answer(&run_id, &row);

    let (status, next) = w.mock.answer_catalog_gate(&run_id, "yes");
    assert_eq!(status, 200, "{next}");
    let next: tamma_brain_client::protocol::NextStepResponse =
        serde_json::from_value(next).unwrap();
    let tamma_brain_client::protocol::Decision::Execute(directive) = next.decision else {
        panic!("the cell sends the matching step");
    };
    assert_eq!(directive.stage_id, "apply");
    w.account
        .next_turn_from(|_| reply("Applied the plan.".into()));
    let driver = svc
        .driver(
            w.executor_for(row, reference),
            tokio_util::sync::CancellationToken::new(),
        )
        .unwrap();
    let outcome = driver.drive(run_id, next.run_token, directive, 0).await;
    (outcome, w.mock.receipts(), drafted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_outlives_its_driver_and_a_new_driver_runs_the_matching_step() {
    let w = world().await;
    let wf = w.wf.clone();
    let mut at_the_stop = None;
    let (outcome, receipts, drafted) =
        approve_after_a_restart(&w, "acme/ledger#26", |run_id, row| {
            let kept = wf.hash_lock(&row.workflow_id, run_id, "proposal").unwrap();
            assert!(kept.is_some(), "a run that stopped with Tamma keeps it");
            at_the_stop = Some((run_id.to_owned(), row.workflow_id.clone()));
        })
        .await;
    let (run_id, workflow_id) = at_the_stop.unwrap();
    assert_eq!(
        w.wf.hash_lock(&workflow_id, &run_id, "proposal").unwrap(),
        None,
        "the run ended"
    );
    assert_eq!(outcome.status(), "completed", "{outcome:?} {receipts:?}");
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_eq!(receipts[1]["status"], "succeeded", "{receipts:?}");
    assert_eq!(
        sent_for(&receipts[1], &drafted),
        sent_for(&receipts[0], &drafted),
        "the key outlives the driver too: {receipts:?}"
    );
    let turns = w.account.requests();
    assert_eq!(turns.len(), 2, "draft, then apply on the new driver");
    assert!(turns[1].input.contains("## apply"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_outlives_its_driver_and_changed_output_still_fires_hash_changed() {
    let w = world().await;
    let wf = w.wf.clone();
    let (outcome, receipts, drafted) =
        approve_after_a_restart(&w, "acme/ledger#27", |run_id, row| {
            wf.keep_cloud_output(
                row,
                run_id,
                "planner",
                "draft",
                1,
                "changed while it waited",
            )
            .unwrap();
        })
        .await;
    assert_eq!(outcome.status(), "escalated", "{outcome:?} {receipts:?}");
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_ne!(
        sent_for(&receipts[1], "changed while it waited"),
        sent_for(&receipts[0], &drafted),
        "{receipts:?}"
    );
    assert_eq!(w.account.requests().len(), 1, "apply never ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_with_a_stage_prompt_gets_its_reply_format_and_repair_note_in_its_step_part() {
    let w = world().await;
    // The draft step also carries an engine 13 prompt, whose step part must stay equal to the
    // brief byte for byte, the reply format and the repair note included.
    let mut d = draft_step();
    d.prompt = Some(StagePrompt {
        parts: vec![
            StagePromptPart::Role {
                role: "planner".into(),
                text: "You plan made-up changes.".into(),
            },
            StagePromptPart::Step {
                text: d.compiled_brief.clone(),
            },
        ],
    });
    w.mock
        .set_catalog_flow(FLOW, vec![CatalogStage::Step(Box::new(d))]);
    w.account
        .next_turn_from(|_| reply(json!({"kind": "bug", "risky": false}).to_string()));
    w.account
        .next_turn_from(|_| reply(json!({"kind": "bug", "edits": 1, "risky": false}).to_string()));
    let exec = w.executor("acme/ledger#28");
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    let turns = w.account.requests();
    assert_eq!(turns.len(), 2, "the draft and its repair");
    assert!(
        turns[0].input.contains("You plan made-up changes."),
        "the turn is built from the prompt"
    );
    assert!(
        turns[0].input.contains("Reply format"),
        "the prompt's step part has the reply format"
    );
    assert!(
        turns[1].input.contains("\"edits\" is missing"),
        "the repair turn's step part names the problem"
    );
}

const LOCAL_CANARY: &str = "CANARY-LOCAL-VALUE-1173";

/// A step that may edit, with only local fields, and a later step whose brief fills from one.
fn change_then_tell(max_chars: u32) -> Vec<CatalogStage> {
    let mut change = step(
        "change",
        Role::Implementer,
        Some(json!({"local": {"for_approval": {"max_chars": max_chars}}})),
        None,
    );
    if let ExactCall::ProviderTurn { allowed_tools, .. } = &mut change.exact_calls[0] {
        *allowed_tools = vec!["read".into(), "edit".into()];
    }
    let mut tell = step("tell", Role::Planner, None, None);
    tell.brief_fill = Some(json!({"fill": "## tell\nTell: {change.for_approval}"}));
    vec![
        CatalogStage::Step(Box::new(change)),
        CatalogStage::Step(Box::new(tell)),
    ]
}

/// Does the step's work the way a model does: only with a tool that can edit.
fn append_when_it_may_edit(req: &tamma_providers::driver::TurnRequest, worktree: &std::path::Path) {
    let may_edit = req.allowed_tools.as_ref().is_none_or(|t| {
        t.iter()
            .any(|t| matches!(t.as_str(), "Edit" | "Write" | "Bash"))
    });
    if may_edit {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(worktree.join("work.log"))
            .unwrap();
        writeln!(f, "worked").unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repair_turn_edits_nothing_and_a_later_step_reads_the_corrected_local_field() {
    let w = world().await;
    w.mock.set_catalog_flow(FLOW, change_then_tell(40));
    // The step's work is done by its first turn, whose reply is too long.
    let first = json!({"status": "done", "summary": "Changed", "files": [{"path": "work.log"}],
                       "for_approval": LOCAL_CANARY.repeat(3)})
    .to_string();
    let previous = first.clone();
    let worktree = w.worktree.clone();
    w.account.next_turn_from(move |req| {
        append_when_it_may_edit(req, &worktree);
        reply(first)
    });
    // The corrected reply still names the file the step left in the worktree.
    let worktree = w.worktree.clone();
    w.account.next_turn_from(move |req| {
        append_when_it_may_edit(req, &worktree);
        reply(
            json!({"status": "done", "summary": "Changed", "files": [{"path": "work.log"}],
                   "for_approval": LOCAL_CANARY})
            .to_string(),
        )
    });
    w.account.next_turn_from(|_| reply("Told.".into()));

    let exec = w.executor("acme/ledger#29");
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    assert_eq!(result["status"], "completed", "{result}");

    let turns = w.account.requests();
    assert_eq!(turns.len(), 3, "the change, its repair, the next step");
    let log = std::fs::read_to_string(w.worktree.join("work.log")).unwrap();
    assert_eq!(log, "worked\n", "the step's work was done once");
    assert_eq!(turns[1].allowed_tools, Some(vec!["Read".to_owned()]));
    assert!(
        turns[1].input.contains(&previous),
        "the repair turn has the reply it corrects"
    );
    assert!(
        turns[2]
            .input
            .contains(&format!("## tell\nTell: {LOCAL_CANARY}")),
        "the next step reads the corrected field from the saved output"
    );
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    assert!(
        !wire.contains(LOCAL_CANARY),
        "no local value leaves this computer"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_field_that_never_fits_fails_the_step_and_sends_no_value() {
    let w = world().await;
    w.mock.set_catalog_flow(FLOW, change_then_tell(5));
    for _ in 0..2 {
        let worktree = w.worktree.clone();
        w.account.next_turn_from(move |req| {
            append_when_it_may_edit(req, &worktree);
            reply(json!({"for_approval": LOCAL_CANARY}).to_string())
        });
    }
    let exec = w.executor("acme/ledger#30");
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    assert_ne!(result["status"], "completed", "{result}");
    let receipts = w.mock.receipts();
    assert_eq!(receipts.len(), 1, "the next step never ran");
    assert_eq!(receipts[0]["status"], "failed");
    assert_eq!(receipts[0]["notes"], "output_invalid");
    let turns = w.account.requests();
    assert_eq!(turns.len(), 2);
    let log = std::fs::read_to_string(w.worktree.join("work.log")).unwrap();
    assert_eq!(log, "worked\n", "the step's work was done once");
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    assert!(
        !wire.contains(LOCAL_CANARY),
        "no local value leaves this computer"
    );
}

/// What `draft`'s local text is, whatever a log line or an event shows of it.
fn has_canary(bytes: &[u8]) -> bool {
    String::from_utf8_lossy(bytes).contains(LOCAL_CANARY)
}

/// Every row of the run store as text, but for the one place that keeps a step's output: the
/// saved outputs.
fn stored_elsewhere(w: &World) -> String {
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for table in ["outbox", "workflows", "orc_messages"] {
        assert!(tables.iter().any(|t| t == table), "{tables:?}");
    }
    let mut text = String::new();
    for table in tables {
        let only = if table == "receipts" {
            " WHERE scope NOT LIKE 'inputs.kept.%'"
        } else {
            ""
        };
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{table}\"{only}"))
            .unwrap();
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..columns {
                match row.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Text(b) | rusqlite::types::ValueRef::Blob(b) => {
                        text.push_str(&String::from_utf8_lossy(b));
                        text.push('\n');
                    }
                    _ => {}
                }
            }
        }
    }
    text
}

/// The steps of [`change_then_tell`] with other local fields and another fill.
fn change_with(local: Value, fill: &str) -> Vec<CatalogStage> {
    let mut stages = change_then_tell(40);
    if let CatalogStage::Step(change) = &mut stages[0] {
        change.output = Some(json!({"local": local}));
    }
    if let CatalogStage::Step(tell) = &mut stages[1] {
        tell.brief_fill = Some(json!({"fill": fill}));
    }
    stages
}

/// Runs a flow whose turns reply `replies`; the result, the receipts and the turns' inputs.
async fn run_with(
    w: &World,
    reference: &str,
    flow: Vec<CatalogStage>,
    replies: Vec<String>,
) -> (Value, Vec<Value>, Vec<String>) {
    w.mock.set_catalog_flow(FLOW, flow);
    for r in replies {
        w.account.next_turn_from(move |_| reply(r));
    }
    let exec = w.executor(reference);
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    let turns = w
        .account
        .requests()
        .iter()
        .map(|r| r.input.clone())
        .collect();
    (result, w.mock.receipts(), turns)
}

/// A reply within its caps, but larger than what is kept of a step: cut when saved, or as a step
/// result, whose saved row is a pointer without the local fields. Neither is a success.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_field_that_is_not_whole_in_the_saved_output_fails_the_step() {
    let rest = "x".repeat(150 * 1024);
    for (reference, big) in [
        (
            "acme/ledger#31",
            json!({"for_approval": LOCAL_CANARY, "rest": rest}),
        ),
        (
            "acme/ledger#32",
            json!({"status": "done", "summary": "Changed", "for_approval": LOCAL_CANARY,
                   "data": {"rest": rest}}),
        ),
    ] {
        let w = world().await;
        let exec = w.executor(reference);
        let work = exec.workflow.clone().unwrap().workflow_id;
        w.mock.set_catalog_flow(FLOW, change_then_tell(40));
        w.account.next_turn_from(move |_| reply(big.to_string()));
        let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
        assert_ne!(result["status"], "completed", "{result}");
        let receipts = w.mock.receipts();
        assert_eq!(receipts.len(), 1, "the next step never ran: {receipts:?}");
        assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
        assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
        assert!(
            w.wf.cloud_outputs(&work)
                .unwrap()
                .iter()
                .all(|s| s.stage_id != "change"),
            "no later step reads it"
        );
    }
}

/// `summary` declared as a local text is the step result's own summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declared_local_summary_is_the_results_own_and_never_empty() {
    let flow = || {
        change_with(
            json!({"summary": {"max_chars": 40}}),
            "## tell\nTell: {change.summary}",
        )
    };
    let done = |summary: &str| json!({"status": "done", "summary": summary}).to_string();
    let w = world().await;
    let (result, _, turns) = run_with(
        &w,
        "acme/ledger#33",
        flow(),
        vec![done(" "), done("Renamed it"), "Told.".into()],
    )
    .await;
    assert_eq!(result["status"], "completed", "{result}");
    assert!(turns[1].contains("\"summary\" must not be empty"));
    assert!(turns[2].contains("Tell: Renamed it"));

    let w = world().await;
    let (_, receipts, turns) =
        run_with(&w, "acme/ledger#34", flow(), vec![done(""), done("")]).await;
    assert_eq!(turns.len(), 2, "the turn and its one repair");
    assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
    assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_step_fills_from_a_local_list() {
    let w = world().await;
    let flow = change_with(
        json!({"follow_up": {"max_items": 2, "max_chars": 20}, "summary": {"max_items": 2}}),
        "## tell\nAsk: {change.follow_up}. Did: {change.summary}",
    );
    let first = json!({"follow_up": ["who?", "when?"], "summary": ["one", "two"]}).to_string();
    let (result, _, turns) =
        run_with(&w, "acme/ledger#35", flow, vec![first, "Told.".into()]).await;
    assert_eq!(result["status"], "completed", "{result}");
    assert!(
        turns[1].contains("Ask: who?, when?. Did: one, two"),
        "{}",
        turns[1]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_driver_after_a_restart_fills_from_a_local_field() {
    let w = world().await;
    let mut first = draft_step();
    first.output = Some(json!({"local": {"for_approval": {"max_chars": 40}}}));
    let mut second = step(
        "apply",
        Role::Implementer,
        None,
        Some(json!({"match": "proposal"})),
    );
    second.brief_fill = Some(json!({"fill": "## apply\nApply: {draft.for_approval}"}));
    w.mock.set_catalog_flow(
        FLOW,
        vec![
            CatalogStage::Step(Box::new(first)),
            confirm(),
            CatalogStage::Step(Box::new(second)),
        ],
    );
    let drafted = json!({"for_approval": LOCAL_CANARY}).to_string();
    let (outcome, receipts, _) =
        drive_after_a_restart(&w, "acme/ledger#36", drafted, |_, _| {}).await;
    assert_eq!(outcome.status(), "completed", "{outcome:?} {receipts:?}");
    assert!(w.account.requests()[1]
        .input
        .contains(&format!("Apply: {LOCAL_CANARY}")));
    assert!(!has_canary(
        &serde_json::to_vec(&w.mock.request_bodies()).unwrap()
    ));
}

/// A review that leaves out its local field corrects its reply, and its verdict stays a review's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reviews_repair_turn_adds_the_local_field_and_keeps_its_verdict() {
    for (reference, approve) in [("acme/ledger#37", true), ("acme/ledger#38", false)] {
        let w = world().await;
        let mut review = step(
            "judge",
            Role::Reviewer,
            Some(json!({"local": {"for_approval": {"max_chars": 40}}})),
            None,
        );
        review.review_vote = Some(true);
        let verdict = if approve {
            "approve"
        } else {
            "request_changes"
        };
        let first = json!({"verdict": "approve", "issues": []});
        let mut second = json!({"verdict": verdict, "issues": [], "for_approval": "Looks right"});
        if !approve {
            second["issues"] =
                json!([{"id": "x1", "severity": "blocking", "description": "Broken"}]);
        }
        let (result, receipts, turns) = run_with(
            &w,
            reference,
            vec![CatalogStage::Step(Box::new(review))],
            vec![first.to_string(), second.to_string()],
        )
        .await;
        assert_eq!(turns.len(), 2, "{receipts:?}");
        assert!(turns[1].contains("\"for_approval\" is missing"));
        // A vote that asks for changes is a turn that succeeded: its verdict is its own field.
        assert_eq!(receipts[0]["status"], "succeeded", "{receipts:?} {result}");
        assert_eq!(receipts[0]["review_approved"], approve, "{receipts:?}");
    }
}

/// A local value is in no log line and in no event, also when its step fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_log_line_or_event_has_a_local_value() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Buf::default();
    let writer = log.clone();
    // For the whole process: the turns run on other threads. No other test here sets one.
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();

    let value = |n: usize| json!({"for_approval": LOCAL_CANARY.repeat(n)}).to_string();
    let w = world().await;
    let (result, _, turns) = run_with(
        &w,
        "acme/ledger#39",
        change_then_tell(40),
        vec![value(3), value(1), "Told.".into()],
    )
    .await;
    assert_eq!(result["status"], "completed", "{result}");
    assert!(has_canary(turns[2].as_bytes()), "the next step has it");
    assert!(!stored_elsewhere(&w).contains(LOCAL_CANARY));

    let w = world().await;
    let rest = json!({"for_approval": LOCAL_CANARY, "rest": "x".repeat(150 * 1024)}).to_string();
    let (_, receipts, _) = run_with(&w, "acme/ledger#40", change_then_tell(40), vec![rest]).await;
    assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
    assert!(!stored_elsewhere(&w).contains(LOCAL_CANARY));

    let log = log.0.lock().unwrap();
    assert!(
        String::from_utf8_lossy(&log).contains("not whole in its saved output"),
        "the log was read"
    );
    assert!(!has_canary(&log), "no log line has a local value");
}

/// A run that ends on a local step says so in the chat, and nothing it stores or announces there
/// has the text: not the last result, the plan's tasks or a review's findings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_step_that_ends_the_run_shows_no_text_of_it() {
    let text = json!({"max_items": 3, "max_chars": 200});
    let mut review = step(
        "judge",
        Role::Reviewer,
        Some(json!({"local": {"issues": {"max_items": 3}}})),
        None,
    );
    review.review_vote = Some(true);
    for (reference, last, given) in [
        (
            "acme/ledger#41",
            step(
                "plan",
                Role::Planner,
                Some(json!({"local": {"tasks": text}})),
                None,
            ),
            json!({"tasks": [LOCAL_CANARY]}),
        ),
        (
            "acme/ledger#42",
            review,
            json!({"verdict": "approve",
                   "issues": [{"severity": "minor", "description": LOCAL_CANARY}]}),
        ),
    ] {
        let w = world().await;
        w.mock
            .set_catalog_flow(FLOW, vec![CatalogStage::Step(Box::new(last))]);
        w.account.next_turn_from(move |_| reply(given.to_string()));
        let exec = w.executor(reference);
        let work = exec.workflow.clone().unwrap().workflow_id;
        let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
        assert_eq!(result["status"], "completed", "{result}");
        let run_id = result["run_id"].as_str().unwrap();
        w.wf.finish_cloud_workflow_run(&work, FLOW, run_id, "completed")
            .unwrap();
        let stored = stored_elsewhere(&w);
        assert!(!stored.contains(LOCAL_CANARY), "{reference}");
        assert!(
            stored.contains("stays with this work on the computer that ran it"),
            "the person is told where the output is"
        );
        let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
        assert!(!wire.contains(LOCAL_CANARY));
    }
}

/// A reply over its cap whose repair turn fails leaves nothing behind: not the saved output, not
/// the run's last result, not the file of a result too large for the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_repair_turn_leaves_no_copy_of_the_reply() {
    let w = world().await;
    let exec = w.executor("acme/ledger#43");
    let work = exec.workflow.clone().unwrap().workflow_id;
    w.mock.set_catalog_flow(FLOW, change_then_tell(5));
    let big = json!({"status": "done", "summary": "Changed", "for_approval": LOCAL_CANARY,
                     "data": {"rest": "x".repeat(150 * 1024)}});
    let scratch = w.wf.run_scratch_dir(&work).unwrap().join("steps/change/1");
    let file = scratch.join("result.json");
    w.account.next_turn_from(move |_| reply(big.to_string()));
    w.account
        .fail_next_turn(tamma_providers::driver::ProviderError::unsupported("no"));
    let result = w.svc.run_from_chat(start_params(), exec).await.unwrap();
    assert_ne!(result["status"], "completed", "{result}");
    assert_eq!(w.account.requests().len(), 2, "the turn and its repair");
    assert!(w.wf.cloud_outputs(&work).unwrap().is_empty());
    assert!(!file.exists());
    assert!(!stored_elsewhere(&w).contains(LOCAL_CANARY));
}

/// A flow whose declaration cannot work is at fault, and the person reads that in the chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_declaration_is_told_as_the_flows_fault() {
    let w = world().await;
    let (_, receipts, turns) = run_with(&w, "acme/ledger#44", change_then_tell(0), vec![]).await;
    assert!(turns.is_empty());
    assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
    let stored = stored_elsewhere(&w);
    assert!(stored.contains("mistake in the workflow"), "{stored}");
    assert!(stored.contains("\u{201c}for_approval\u{201d}"), "{stored}");
}

/// The driver's limits are this app's own: what the store keeps, and the names a saved result has.
#[test]
fn the_drivers_output_limits_are_the_stores() {
    use tamma_brain_client::step_output as declared;
    assert_eq!(
        declared::MAX_KEPT_BYTES,
        tamma_workflows::cloud_inputs::MAX_TEXT
    );
    assert_eq!(
        declared::MAX_KEPT_BYTES,
        tamma_workflows::step_result::MAX_INLINE_JSON_BYTES
    );
    let mut names = declared::RESERVED_FIELDS.to_vec();
    names.push(declared::SUMMARY);
    names.sort_unstable();
    let mut own = tamma_workflows::step_result::OWN_FIELDS.to_vec();
    own.sort_unstable();
    assert_eq!(names, own);
}
