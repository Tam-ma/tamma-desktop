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

use super::triage_run::{reply, world, World};
use serde_json::{json, Value};
use tamma_brain_client::mock::CatalogStage;
use tamma_brain_client::protocol::{ExactCall, ModelTier, Role, StepDirective};

const FLOW: &str = "made-up-engine8";
/// A hash the model claims in its reply. The receipt must never carry it.
const MODEL_HASH: &str = "abababababababababababababababababababababababababababababababab";

fn step(stage: &str, role: Role, output: Option<Value>, hash: Value) -> StepDirective {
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
        hash: Some(hash),
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
    }
}

fn install_flow(w: &World) {
    w.mock.set_catalog_flow(
        FLOW,
        vec![
            CatalogStage::Step(Box::new(step(
                "draft",
                Role::Planner,
                Some(json!({"report": {
                    "kind": {"enum": ["bug", "feature"]},
                    "files": {"count": true},
                    "risky": {"bool": true},
                }})),
                json!({"lock": "proposal"}),
            ))),
            CatalogStage::Gate {
                stage_id: "confirm".into(),
                binds: Some("proposal".into()),
                choices: vec![
                    ("yes".into(), "Go ahead".into()),
                    ("edit".into(), "Change it".into()),
                ],
                forward: vec!["yes".into()],
            },
            CatalogStage::Step(Box::new(step(
                "apply",
                Role::Implementer,
                None,
                json!({"match": "proposal"}),
            ))),
        ],
    );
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
    serde_json::from_value(json!({
        "workflow_id": FLOW,
        "issue": {"title": "Made-up engine 8 run"},
        "wait": true,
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
    assert!(repair.contains("\"files\" is missing"), "{repair}");
    assert!(repair.contains("\"kind\" must be one of"), "{repair}");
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
