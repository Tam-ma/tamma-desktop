//! Shared wire-contract round-trip test pinned against
//! `Tam-ma/tamma-brain/schemas/contract/brain-protocol-contract.v1.json`.
//!
//! Ensures every `ExactCall`, optional `StepDirective` field, `EscalationDirective`, `ErrorCode`,
//! `StepReceipt`, `AwaitHumanDirective`, `RespondRequest`, and `RunContext` in the shared
//! fixture deserializes and round-trips losslessly, while tolerating unknown top-level keys
//! (`active_runs`, `start_requests`, `cell_errors`, and future additive sections).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_brain_client::driver::{format_escalation_message, PendingHuman};
use tamma_brain_client::protocol::{
    is_valid_receipt_result, ActiveRun, ActiveWait, AnsweredBy, AwaitHumanDirective, Decision,
    ErrorCode, EscalationDirective, ExactCall, RespondRequest, RunContext, StartRunRequest,
    StartRunResponse, StepDirective, StepReceipt, WorkflowCatalogResponse,
};

const CONTRACT_JSON: &str = include_str!("fixtures/brain-protocol-contract.v1.json");
const CONTRACT_SHA: &str = include_str!("fixtures/brain-protocol-contract.v1.sha");

/// Root envelope deliberately does NOT use `deny_unknown_fields` so future additive top-level
/// sections never break Desktop's contract test.
#[derive(Debug, Deserialize)]
struct ContractFixture {
    format: String,
    exact_calls: Vec<Value>,
    steps: Vec<Value>,
    escalations: Vec<Value>,
    unknown_exact_call: UnknownCallExample,
    receipts: Vec<Value>,
    malformed_receipt_results: Vec<String>,
    waits: WaitsSection,
    decisions: Vec<Value>,
    run_contexts: Vec<Value>,
    active_runs: Vec<Value>,
    cell_errors: Vec<CellErrorExample>,
    start_requests: Vec<Value>,
    lite: LiteSection,
    full: FullSection,
}

#[derive(Debug, Deserialize)]
struct CellErrorExample {
    status: u16,
    error: String,
}

#[derive(Debug, Deserialize)]
struct LiteSection {
    workflow_catalog: Value,
    start_run_response: Value,
}

#[derive(Debug, Deserialize)]
struct FullSection {
    workflow_catalog: Value,
    cell_start_response: Value,
}

#[derive(Debug, Deserialize)]
struct UnknownCallExample {
    call: Value,
    error_code: String,
}

#[derive(Debug, Deserialize)]
struct WaitsSection {
    await_human: Value,
    answer: Value,
    answer_without_answered_by: Value,
    kinds: Vec<Value>,
    answer_not_shown: Value,
}

fn load_fixture() -> ContractFixture {
    assert_eq!(CONTRACT_SHA.trim().len(), 40, "pinned SHA must be 40 hex");
    let f: ContractFixture = serde_json::from_str(CONTRACT_JSON).expect("parse contract fixture");
    assert_eq!(f.format, "tamma.brain-protocol-contract.v1");
    f
}

#[test]
fn root_fixture_tolerates_unknown_top_level_keys() {
    let mut raw: Value = serde_json::from_str(CONTRACT_JSON).unwrap();
    raw["future_additive_section"] = json!({"nested": [1, 2, 3]});
    let parsed: ContractFixture = serde_json::from_value(raw).unwrap();
    assert_eq!(parsed.format, "tamma.brain-protocol-contract.v1");
}

#[test]
fn every_exact_call_example_round_trips_verbatim() {
    let f = load_fixture();
    assert!(
        f.exact_calls.len() >= 10,
        "expected examples for all 9 call types"
    );
    for (idx, raw) in f.exact_calls.iter().enumerate() {
        let parsed: ExactCall = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("exact_calls[{idx}] failed to parse: {e}\n{raw}"));
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(back, *raw, "exact_calls[{idx}] did not round-trip verbatim");
    }
    // Forward compatibility: `tracker_action` also tolerates optional `params`.
    let with_params = json!({
        "type": "tracker_action",
        "action": "tracker.issue.close",
        "params": {"reason": "completed"}
    });
    let parsed: ExactCall = serde_json::from_value(with_params.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), with_params);
}

#[test]
fn every_step_example_optional_fields_round_trip_on_step_directive() {
    let f = load_fixture();
    assert!(!f.steps.is_empty());
    for (idx, raw_step) in f.steps.iter().enumerate() {
        // Project Elsa's `InternalStep` into gateway `StepDirective` (gateway renames `brief` ->
        // `compiled_brief` and attaches envelope fields, passing every optional field through
        // flattened at the top level).
        let mut projected = raw_step.clone();
        let obj = projected.as_object_mut().unwrap();
        let brief = obj.remove("brief").expect("step has brief");
        obj.insert("compiled_brief".into(), brief);
        obj.insert("step_id".into(), json!(format!("step-{idx}")));
        obj.insert("step_seq".into(), json!((idx as u32) + 1));
        obj.insert("pack_version".into(), json!("sample@1.0.0"));
        obj.insert("workflow_version".into(), json!("1.0.0"));
        obj.insert(
            "directive_hash".into(),
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        obj.insert("expires_at_ms".into(), json!(1_800_000_000_000_u64));
        obj.insert("watermark_id".into(), json!("wm-sample"));

        let parsed: StepDirective = serde_json::from_value(projected.clone())
            .unwrap_or_else(|e| panic!("steps[{idx}] failed to parse: {e}\n{projected}"));
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            back, projected,
            "steps[{idx}] did not round-trip every optional field verbatim"
        );
    }
}

#[test]
fn unknown_exact_call_is_rejected_and_error_code_round_trips() {
    let f = load_fixture();
    assert!(
        serde_json::from_value::<ExactCall>(f.unknown_exact_call.call.clone()).is_err(),
        "unknown exact call type must be rejected"
    );
    let code: ErrorCode =
        serde_json::from_value(Value::String(f.unknown_exact_call.error_code.clone())).unwrap();
    assert_eq!(code, ErrorCode::CellUnknownCallType);
    assert_eq!(
        serde_json::to_value(code).unwrap(),
        Value::String("CELL.UNKNOWN_CALL_TYPE".into())
    );
}

#[test]
fn escalations_round_trip_and_undo_codes_format_plainly() {
    let f = load_fixture();
    for (idx, raw) in f.escalations.iter().enumerate() {
        let parsed: EscalationDirective = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("escalations[{idx}] failed: {e}"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), *raw);
    }
    assert!(
        format_escalation_message("failed_and_undone", "The change failed and was undone.")
            .starts_with("It failed and was undone.")
    );
    let undo_failed = format_escalation_message(
        "undo_failed",
        "Stage apply failed; rollback could not revert host-1.",
    );
    assert!(
        undo_failed.starts_with("It failed, and the undo failed too.")
            && undo_failed.contains("rollback could not revert host-1"),
        "{undo_failed}"
    );
}

#[test]
fn receipts_and_malformed_results_match_contract() {
    let f = load_fixture();
    for (idx, raw) in f.receipts.iter().enumerate() {
        let parsed: StepReceipt = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("receipts[{idx}] failed: {e}\n{raw}"));
        if let Some(res) = parsed.result.as_deref() {
            assert!(
                is_valid_receipt_result(res),
                "valid receipt result {res:?} rejected"
            );
        }
        // Desktop's outbound serializer intentionally strips free-text `notes` and
        // `documents[].summary` that are outside the closed client allowlist. Verify both:
        // (1) the fixture's unallowlisted sample strings are stripped on outbound serialization,
        // and (2) every structured field (including `acceptance`, `coding`, `review_issues`,
        // `child_summaries[].summary_id`, `executed_role`, `result`) round-trips verbatim.
        let mut expected = raw.clone();
        if let Some(obj) = expected.as_object_mut() {
            if obj.get("notes").and_then(Value::as_str) == Some("sample note") {
                obj.remove("notes");
            }
            if obj
                .get("documents")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                obj.remove("documents");
            } else if let Some(docs) = obj.get_mut("documents").and_then(Value::as_array_mut) {
                for doc in docs {
                    if let Some(dobj) = doc.as_object_mut() {
                        if dobj.get("summary").and_then(Value::as_str) == Some("Sample plan.") {
                            dobj.remove("summary");
                        }
                    }
                }
            }
        }
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            back, expected,
            "receipts[{idx}] did not round-trip verbatim"
        );
        let reparsed: StepReceipt = serde_json::from_value(back).unwrap();
        assert_eq!(reparsed.acceptance, parsed.acceptance);
        assert_eq!(reparsed.result, parsed.result);
        assert_eq!(reparsed.child_summaries, parsed.child_summaries);
    }
    for bad in &f.malformed_receipt_results {
        assert!(
            !is_valid_receipt_result(bad),
            "malformed receipt result {bad:?} must be rejected"
        );
        let mut receipt: StepReceipt =
            serde_json::from_value(json!({"status": "succeeded"})).unwrap();
        receipt.result = Some(bad.clone());
        let wire = serde_json::to_value(&receipt).unwrap();
        assert!(
            wire.get("result").is_none(),
            "malformed receipt result {bad:?} must be omitted on outbound serialization: {wire}"
        );
    }
    let mut valid_receipt: StepReceipt =
        serde_json::from_value(json!({"status": "succeeded"})).unwrap();
    valid_receipt.result = Some("approved".into());
    assert_eq!(
        serde_json::to_value(&valid_receipt).unwrap()["result"],
        json!("approved")
    );
}

#[test]
fn waits_preserve_up_to_six_custom_options_and_all_kinds() {
    let f = load_fixture();
    let project_wait = |raw: &Value| -> Value {
        let mut v = raw.clone();
        let obj = v.as_object_mut().unwrap();
        obj.entry("step_seq".to_owned()).or_insert_with(|| json!(1));
        obj.entry("expires_at_ms".to_owned())
            .or_insert_with(|| json!(0));
        v
    };
    let main_wait_val = project_wait(&f.waits.await_human);
    let main_wait: AwaitHumanDirective = serde_json::from_value(main_wait_val.clone()).unwrap();
    assert_eq!(serde_json::to_value(&main_wait).unwrap(), main_wait_val);
    assert_eq!(main_wait.options.len(), 6);
    let pending = PendingHuman::from_directive("run-sample", main_wait);
    assert_eq!(pending.options.len(), 6);
    assert_eq!(pending.options[0].id, "keep_going");
    assert_eq!(pending.options[1].id, "option-a");

    for (idx, raw) in f.waits.kinds.iter().enumerate() {
        let projected = project_wait(raw);
        let parsed: AwaitHumanDirective = serde_json::from_value(projected.clone())
            .unwrap_or_else(|e| panic!("waits.kinds[{idx}] failed: {e}"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), projected);
    }

    let mut ans = f.waits.answer.clone();
    ans["run_token"] = json!("v1.sample-token");
    let parsed_ans: RespondRequest = serde_json::from_value(ans.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed_ans).unwrap(), ans);

    let mut ans_no_by = f.waits.answer_without_answered_by.clone();
    ans_no_by["run_token"] = json!("v1.sample-token");
    let parsed_no_by: RespondRequest = serde_json::from_value(ans_no_by.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed_no_by).unwrap(), ans_no_by);

    let mut ans_not_shown = f.waits.answer_not_shown.clone();
    ans_not_shown["run_token"] = json!("v1.sample-token");
    let parsed_not_shown: RespondRequest = serde_json::from_value(ans_not_shown.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&parsed_not_shown).unwrap(),
        ans_not_shown
    );
}

#[test]
fn all_decisions_round_trip_verbatim() {
    let f = load_fixture();
    assert!(
        f.decisions.len() >= 18,
        "expected Engine 6-11 decision examples"
    );

    let project_step = |raw_step: &Value, idx: usize| -> Value {
        let mut projected = raw_step.clone();
        let obj = projected.as_object_mut().unwrap();
        let brief = obj.remove("brief").expect("step has brief");
        obj.insert("compiled_brief".into(), brief);
        obj.insert("step_id".into(), json!(format!("step-{idx}")));
        obj.insert("step_seq".into(), json!((idx as u32) + 1));
        obj.insert("pack_version".into(), json!("sample@1.0.0"));
        obj.insert("workflow_version".into(), json!("1.0.0"));
        obj.insert(
            "directive_hash".into(),
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        obj.insert("expires_at_ms".into(), json!(1_800_000_000_000_u64));
        obj.insert("watermark_id".into(), json!("wm-sample"));
        projected
    };

    for (idx, raw) in f.decisions.iter().enumerate() {
        let kind = raw["kind"].as_str().expect("decision.kind");
        let mut projected = raw.clone();
        match kind {
            "execute" => {
                projected["body"] = project_step(&raw["body"], idx);
            }
            "complete" => {
                let body = projected["body"].as_object_mut().unwrap();
                body.insert("run_id".into(), json!(format!("run-{idx}")));
                body.insert("steps_executed".into(), json!(3));
                body.insert(
                    "receipt_chain_hash".into(),
                    json!("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"),
                );
            }
            "await_human" => {
                let body = projected["body"].as_object_mut().unwrap();
                body.entry("step_seq".to_owned())
                    .or_insert_with(|| json!(1));
                body.entry("expires_at_ms".to_owned())
                    .or_insert_with(|| json!(0));
            }
            "spawn_sub_workflows" => {
                let body = projected["body"].as_object_mut().unwrap();
                body.entry("step_seq".to_owned())
                    .or_insert_with(|| json!(2));
                if let Some(children) = body.get_mut("children").and_then(Value::as_array_mut) {
                    for (cidx, child) in children.iter_mut().enumerate() {
                        let cobj = child.as_object_mut().unwrap();
                        let id = cobj.remove("elsa_instance_id").expect("elsa_instance_id");
                        let tok = cobj.remove("bookmark_token").expect("bookmark_token");
                        let step = cobj.remove("step").expect("child step");
                        cobj.insert("child_run_id".into(), id);
                        cobj.insert("child_run_token".into(), tok);
                        cobj.insert("depth".into(), json!(1));
                        cobj.insert("directive".into(), project_step(&step, cidx));
                    }
                }
            }
            "not_delivered" | "escalate" | "halt" => {}
            other => panic!("unexpected decision kind in fixture: {other}"),
        }

        let parsed: Decision = serde_json::from_value(projected.clone()).unwrap_or_else(|e| {
            panic!("decisions[{idx}] ({kind}) failed to parse: {e}\n{projected}")
        });
        let mut expected = projected.clone();
        if kind == "complete" {
            // `DocumentSummary`'s outbound serializer intentionally omits unallowlisted free-text
            // `summary` values (`"Sample plan."`, etc.).
            if let Some(body) = expected.get_mut("body").and_then(Value::as_object_mut) {
                for field in ["document", "fix", "regression_test"] {
                    if let Some(dobj) = body.get_mut(field).and_then(Value::as_object_mut) {
                        if dobj
                            .get("summary")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.starts_with("Sample "))
                        {
                            dobj.remove("summary");
                        }
                    }
                }
            }
        }
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            back, expected,
            "decisions[{idx}] ({kind}) did not round-trip verbatim"
        );
    }
}

#[test]
fn active_runs_cell_errors_and_start_requests_round_trip_verbatim() {
    let f = load_fixture();
    assert!(!f.active_runs.is_empty());
    for (idx, raw) in f.active_runs.iter().enumerate() {
        let parsed: ActiveRun = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("active_runs[{idx}] failed: {e}\n{raw}"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), *raw);
    }

    assert!(f.cell_errors.len() >= 30);
    for (idx, ce) in f.cell_errors.iter().enumerate() {
        assert!(matches!(ce.status, 400 | 409 | 422), "cell_errors[{idx}]");
        let parsed: ErrorCode = serde_json::from_value(Value::String(ce.error.clone()))
            .unwrap_or_else(|e| panic!("cell_errors[{idx}] ({}) failed: {e}", ce.error));
        assert_eq!(parsed.as_str(), ce.error);
        assert_eq!(
            serde_json::to_value(parsed).unwrap(),
            Value::String(ce.error.clone())
        );
    }

    assert!(!f.start_requests.is_empty());
    for (idx, raw) in f.start_requests.iter().enumerate() {
        let parsed: StartRunRequest = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("start_requests[{idx}] failed: {e}\n{raw}"));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), *raw);
    }
}

#[test]
fn run_contexts_round_trip_verbatim() {
    let f = load_fixture();
    for (idx, raw) in f.run_contexts.iter().enumerate() {
        let parsed: RunContext = serde_json::from_value(raw.clone())
            .unwrap_or_else(|e| panic!("run_contexts[{idx}] failed: {e}"));
        assert!(parsed.is_bounded());
        assert_eq!(serde_json::to_value(&parsed).unwrap(), *raw);
    }
}

#[test]
fn lite_catalog_and_start_run_response_round_trip_verbatim() {
    let f = load_fixture();
    let catalog: WorkflowCatalogResponse = serde_json::from_value(f.lite.workflow_catalog.clone())
        .expect("parse lite.workflow_catalog");
    assert_eq!(
        serde_json::to_value(&catalog).unwrap(),
        f.lite.workflow_catalog
    );
    assert_eq!(catalog.workflows.len(), 2);
    assert!(!catalog.workflows[0].delivers_changes);
    assert!(catalog.workflows[0].available);
    assert!(catalog.workflows[1].delivers_changes);
    assert!(!catalog.workflows[1].available);

    let started: StartRunResponse = serde_json::from_value(f.lite.start_run_response.clone())
        .expect("parse lite.start_run_response");
    assert_eq!(started.delivers_changes, Some(true));
    assert_eq!(
        serde_json::to_value(&started).unwrap(),
        f.lite.start_run_response
    );
}

#[test]
fn full_catalog_and_cell_start_response_match_contract() {
    use tamma_brain_client::protocol::WorkflowCatalogTier;

    let f = load_fixture();
    let catalog: WorkflowCatalogResponse = serde_json::from_value(f.full.workflow_catalog.clone())
        .expect("parse full.workflow_catalog");
    assert_eq!(
        serde_json::to_value(&catalog).unwrap(),
        f.full.workflow_catalog
    );
    assert_eq!(catalog.pack_version.as_deref(), Some("tamma-elsa@1.0.0"));
    assert_eq!(catalog.workflows.len(), 2);
    assert_eq!(catalog.workflows[0].id, "sample-review");
    assert_eq!(catalog.workflows[0].tier, WorkflowCatalogTier::Full);
    assert!(!catalog.workflows[0].delivers_changes);
    assert!(!catalog.workflows[0].available);
    assert!(catalog.workflows[0].unavailable_reason.is_some());
    assert_eq!(catalog.workflows[1].id, "sample-tidy");
    assert_eq!(catalog.workflows[1].tier, WorkflowCatalogTier::Full);
    assert!(catalog.workflows[1].delivers_changes);
    assert!(catalog.workflows[1].available);

    // Cell start answer carries `delivers_changes` and a cell `execute` step body that the
    // gateway projects into Desktop's `StepDirective` (renaming `brief` -> `compiled_brief` and
    // attaching envelope fields).
    assert_eq!(
        f.full.cell_start_response["delivers_changes"].as_bool(),
        Some(true)
    );
    assert_eq!(
        f.full.cell_start_response["decision"]["kind"].as_str(),
        Some("execute")
    );
    let mut projected = f.full.cell_start_response["decision"]["body"].clone();
    let obj = projected.as_object_mut().unwrap();
    let brief = obj.remove("brief").expect("cell start step has brief");
    obj.insert("compiled_brief".into(), brief);
    obj.insert("step_id".into(), json!("step-cell-start"));
    obj.insert("step_seq".into(), json!(1));
    obj.insert(
        "pack_version".into(),
        f.full.cell_start_response["pack_version"].clone(),
    );
    obj.insert(
        "workflow_version".into(),
        f.full.cell_start_response["workflow_version"].clone(),
    );
    obj.insert(
        "directive_hash".into(),
        json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
    );
    obj.insert("expires_at_ms".into(), json!(1_800_000_000_000_u64));
    obj.insert("watermark_id".into(), json!("wm-sample"));
    let step: StepDirective =
        serde_json::from_value(projected.clone()).expect("parse projected cell start step");
    assert_eq!(serde_json::to_value(&step).unwrap(), projected);
}

/// Engine 15's contract, copied verbatim from `Tam-ma/tamma-brain` commit
/// `a475184aa02ed0fa27f3eac7de01e5d90746ea0a` (tamma-brain #107),
/// `schemas/contract/brain-protocol-contract.v1.json`. The main pin above stays on its own
/// commit until engine 13 lands. The copy is checked against the sha256 of that commit's file,
/// so it cannot drift. Delete it when the main pin moves to that commit or later.
const ENGINE_15_CONTRACT_JSON: &str =
    include_str!("fixtures/brain-protocol-contract.v1.a475184.json");
const ENGINE_15_CONTRACT_SHA256: &str =
    "41ee54d42b515a72b515fe67e4323bb3316a89f358a901a7a509d6a651629635";

/// Engine 15: an option the flow lets the Orchestrator pick says `orchestrator: true`; every
/// other option leaves it out (person-only). The flag reaches the local wait from a step's wait
/// and from `/v1/workflows/active`, and the Orchestrator's answer names its option as a person's
/// does, with `answered_by: auto`.
#[test]
fn an_orchestrator_flag_on_a_wait_option_round_trips_and_marks_only_that_option() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(ENGINE_15_CONTRACT_JSON.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, ENGINE_15_CONTRACT_SHA256, "the a475184 copy changed");
    let contract: Value = serde_json::from_str(ENGINE_15_CONTRACT_JSON).unwrap();
    let raw = contract["waits"]["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| {
            w["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o.get("orchestrator").is_some())
        })
        .expect("an engine 15 wait with a flagged option")
        .clone();
    let mut projected = raw.clone();
    projected["step_seq"] = json!(1);
    let wait: AwaitHumanDirective = serde_json::from_value(projected.clone()).unwrap();
    assert_eq!(serde_json::to_value(&wait).unwrap(), projected);
    let flagged: Vec<&str> = wait
        .options
        .iter()
        .filter(|o| o.orchestrator)
        .map(|o| o.id.as_str())
        .collect();
    assert_eq!(flagged, ["try_again"]);
    let pending = PendingHuman::from_directive("run-sample", wait);
    assert_eq!(pending.orchestrator_options(), ["try_again"]);

    // The same wait on an active run.
    let active: ActiveWait = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&active).unwrap(), raw);
    assert!(active
        .options
        .iter()
        .any(|o| o.id == "try_again" && o.orchestrator));
    assert!(active
        .options
        .iter()
        .any(|o| o.id == "stop" && !o.orchestrator));

    let mut answer = contract["waits"]["answer_by_orchestrator"].clone();
    answer["run_token"] = json!("v1.sample-token");
    let parsed: RespondRequest = serde_json::from_value(answer.clone()).unwrap();
    assert_eq!(parsed.answered_by, Some(AnsweredBy::Auto));
    assert_eq!(parsed.choice.as_deref(), Some("try_again"));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), answer);
}
