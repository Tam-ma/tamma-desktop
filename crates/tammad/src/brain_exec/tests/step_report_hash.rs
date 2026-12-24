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

fn step(stage: &str, role: Role, output: Option<Value>, hash: Option<Value>) -> StepDirective {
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
        prompt: None,
    }
}

fn draft_step() -> StepDirective {
    step(
        "draft",
        Role::Planner,
        Some(json!({"report": {
            "kind": {"enum": ["bug", "feature"]},
            "files": {"count": true},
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
    // First reply: `files` missing, `kind` not a declared value, and a hash of its own.
    w.account.next_turn_from(|_| {
        reply(
            json!({"kind": "chore", "risky": false, "hashes": {"proposal": MODEL_HASH}})
                .to_string(),
        )
    });
    let repaired = json!({"kind": "bug", "files": 3, "risky": true,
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
        json!({"kind": "bug", "files": 3, "risky": true}),
        "{receipts:?}"
    );
    assert_eq!(
        receipts[0]["hashes"],
        json!({"proposal": sha256(&repaired)}),
        "the lock is the app's hash of the saved output: {receipts:?}"
    );
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sha256(&repaired)})
    );
    assert!(receipts[1].get("report").is_none(), "{receipts:?}");

    let turns = w.account.requests();
    assert_eq!(turns.len(), 3, "the draft, its one repair, the apply step");
    // The reply format comes from the declaration.
    for field in [
        "\"kind\"",
        "\"files\"",
        "\"risky\"",
        "\"bug\"",
        "\"feature\"",
    ] {
        assert!(turns[0].input.contains(field), "reply format names {field}");
    }
    // The repair turn names each problem.
    let repair = &turns[1].input;
    assert!(
        repair.contains("\"files\" is missing"),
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
    let drafted = json!({"kind": "feature", "files": 0, "risky": false}).to_string();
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
    assert_eq!(receipts[0]["hashes"], json!({"proposal": sha256(&drafted)}));
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sha256("changed after the lock")}),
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
            reply(json!({"kind": "bug", "files": -1, "risky": "yes"}).to_string())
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
    assert!(turns[1].input.contains("\"files\" must be a whole number"));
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
    let drafted = json!({"kind": "bug", "files": 1, "risky": false}).to_string();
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
    let drafted = json!({"kind": "bug", "files": 1, "risky": false}).to_string();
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
    let drafted = json!({"kind": "feature", "files": 2, "risky": false}).to_string();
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
    let (outcome, receipts, drafted) =
        approve_after_a_restart(&w, "acme/ledger#26", |_, _| {}).await;
    assert_eq!(outcome.status(), "completed", "{outcome:?} {receipts:?}");
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    assert_eq!(receipts[1]["status"], "succeeded", "{receipts:?}");
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sha256(&drafted)}),
        "{receipts:?}"
    );
    let turns = w.account.requests();
    assert_eq!(turns.len(), 2, "draft, then apply on the new driver");
    assert!(turns[1].input.contains("## apply"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_outlives_its_driver_and_changed_output_still_fires_hash_changed() {
    let w = world().await;
    let wf = w.wf.clone();
    let (outcome, receipts, _) = approve_after_a_restart(&w, "acme/ledger#27", |run_id, row| {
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
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sha256("changed while it waited")}),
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
        .next_turn_from(|_| reply(json!({"kind": "bug", "files": 1, "risky": false}).to_string()));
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
        turns[1].input.contains("\"files\" is missing"),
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
