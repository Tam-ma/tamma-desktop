//! Protocol v3 wire contract (D14-1): every shared fixture round-trips unchanged, the closed
//! fact structs refuse unknown fields, `autonomy_dial` is never clamped, `fire` needs its id and
//! the right `pull_facts`, hygiene counts are bounded and the intervention text never leaks.
//!
//! The fixtures in `tests/fixtures/protocol_v3/` are shared byte-for-byte with Elsa
//! (`BrainCellDtos.cs`, `BrainCellV3FixtureParityTests`) and are to be shared with TammaBrain
//! (`tamma-brain-protocol`), which has no parity test yet.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tamma_brain_client::client::{validate_receipt, validate_start};
use tamma_brain_client::driver::{check_start_response, check_v2_start, negotiate_start};
use tamma_brain_client::engine::Route;
use tamma_brain_client::protocol::{
    capabilities, check_autonomy_dial, receipt_reason, v3_limits, CancelRunRequest, CheckSpec,
    ClientStartFacts, Decision, ExactCall, FireTriggerRequest, HygieneCounts, HygieneReceipt,
    ImportanceLevel, InterveneRequest, InterveneResponse, NarrationCue, NextStepResponse,
    PendingTriggersRequest, PendingTriggersResponse, ReceiptStatus, StartRunRequest,
    StartRunResponse, StepReceipt, TriggerDecision, MAX_HYGIENE_COUNT, PROTOCOL_VERSION_V2,
    PROTOCOL_VERSION_V3,
};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/protocol_v3")
}

fn load(name: &str) -> Value {
    let text = std::fs::read_to_string(dir().join(name)).expect("fixture");
    serde_json::from_str(&text).expect("fixture json")
}

/// Parses `name` as `T`, writes it back and checks nothing was added, lost or changed.
fn round_trip<T: Serialize + DeserializeOwned>(name: &str) -> T {
    let v = load(name);
    let parsed: T = serde_json::from_value(v.clone()).expect("parses");
    assert_eq!(serde_json::to_value(&parsed).unwrap(), v, "{name}");
    parsed
}

#[test]
fn every_shared_fixture_round_trips_unchanged() {
    round_trip::<ClientStartFacts>("client_start_facts.json");
    round_trip::<StartRunRequest>("start_run_request_v3.json");
    round_trip::<StartRunResponse>("start_run_response_v3_execute.json");
    round_trip::<StartRunResponse>("start_run_response_v3_preflight_wait.json");
    round_trip::<NextStepResponse>("next_step_response_v3.json");
    round_trip::<StepReceipt>("step_receipt_v3_facts.json");
    round_trip::<StepReceipt>("step_receipt_v3_hygiene.json");
    round_trip::<FireTriggerRequest>("fire_trigger_request_repo_pulled.json");
    round_trip::<FireTriggerRequest>("fire_trigger_request_queued_work.json");
    round_trip::<TriggerDecision>("trigger_decision_attach_existing.json");
    round_trip::<TriggerDecision>("trigger_decision_queued.json");
    round_trip::<TriggerDecision>("trigger_decision_deferred.json");
    round_trip::<TriggerDecision>("trigger_decision_no_op.json");
    round_trip::<PendingTriggersRequest>("pending_triggers_request.json");
    round_trip::<PendingTriggersResponse>("pending_triggers_response.json");
    round_trip::<InterveneRequest>("intervene_request.json");
    round_trip::<InterveneResponse>("intervene_response.json");
    round_trip::<CancelRunRequest>("cancel_run_request_v3.json");
    round_trip::<Vec<ExactCall>>("exact_calls_v3.json");
}

#[test]
fn no_fixture_is_left_unchecked() {
    // A fixture added to the shared folder must be added to the round trip above.
    let listed = include_str!("protocol_v3.rs");
    for entry in std::fs::read_dir(dir()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".json") {
            assert!(listed.contains(&format!("\"{name}\"")), "{name}");
        }
    }
}

#[test]
fn valid_fixtures_pass_the_gateway_checks() {
    let facts: ClientStartFacts = serde_json::from_value(load("client_start_facts.json")).unwrap();
    facts.validate().unwrap();
    let start: StartRunRequest = serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    validate_start(&start).unwrap();
    for name in [
        "fire_trigger_request_repo_pulled.json",
        "fire_trigger_request_queued_work.json",
    ] {
        let fire: FireTriggerRequest = serde_json::from_value(load(name)).unwrap();
        fire.validate().unwrap();
    }
    for name in ["step_receipt_v3_facts.json", "step_receipt_v3_hygiene.json"] {
        let receipt: StepReceipt = serde_json::from_value(load(name)).unwrap();
        validate_receipt(&receipt).unwrap();
    }
    let pending: PendingTriggersRequest =
        serde_json::from_value(load("pending_triggers_request.json")).unwrap();
    pending.validate().unwrap();
    for name in [
        "start_run_response_v3_execute.json",
        "start_run_response_v3_preflight_wait.json",
    ] {
        let resp: StartRunResponse = serde_json::from_value(load(name)).unwrap();
        check_start_response(&start, &resp).unwrap();
    }
}

/// Parses an `invalid/` body as `T` and runs `check`; it must fail at one of the two.
fn refused<T: DeserializeOwned>(name: &str, check: impl Fn(&T) -> bool) {
    let v = load(&format!("invalid/{name}"));
    if let Ok(t) = serde_json::from_value::<T>(v) {
        assert!(!check(&t), "{name} was accepted");
    }
}

#[test]
fn every_invalid_fixture_is_refused() {
    let facts_ok = |f: &ClientStartFacts| f.validate().is_ok();
    refused("client_start_facts_dial_101.json", facts_ok);
    refused("client_start_facts_dial_255.json", facts_ok);
    refused("client_start_facts_unknown_field.json", facts_ok);
    let receipt_ok = |r: &StepReceipt| validate_receipt(r).is_ok();
    refused("step_receipt_dial_101.json", receipt_ok);
    refused("step_receipt_dial_255.json", receipt_ok);
    let fire_ok = |f: &FireTriggerRequest| f.validate().is_ok();
    for name in [
        "fire_trigger_repo_pulled_without_pull_facts.json",
        "fire_trigger_project_added_with_pull_facts.json",
        "fire_trigger_empty_client_request_id.json",
        "fire_trigger_missing_client_request_id.json",
        "fire_trigger_dial_101.json",
        "pull_facts_unknown_field.json",
        "pull_facts_missing_source.json",
    ] {
        refused(name, fire_ok);
    }
    let invalid = dir().join("invalid");
    let listed = include_str!("protocol_v3.rs");
    for entry in std::fs::read_dir(invalid).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(listed.contains(&format!("\"{name}\"")), "{name}");
    }
}

#[test]
fn autonomy_dial_keeps_0_to_100_and_refuses_101_to_255_without_clamping() {
    for dial in [0u8, 1, 30, 75, 100] {
        check_autonomy_dial(Some(dial)).unwrap();
        let facts = ClientStartFacts {
            autonomy_dial: Some(dial),
            ..Default::default()
        };
        facts.validate().unwrap();
        // Sent as is: never moved toward a bound.
        assert_eq!(serde_json::to_value(&facts).unwrap()["autonomy_dial"], dial);
        let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
        r.v3.autonomy_dial = Some(dial);
        validate_receipt(&r).unwrap();
        assert_eq!(serde_json::to_value(&r).unwrap()["autonomy_dial"], dial);
    }
    for dial in [101u8, 150, 254, 255] {
        assert!(check_autonomy_dial(Some(dial)).is_err(), "{dial}");
        let facts = ClientStartFacts {
            autonomy_dial: Some(dial),
            ..Default::default()
        };
        assert!(facts.validate().is_err(), "{dial}");
        let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
        r.v3.autonomy_dial = Some(dial);
        assert!(validate_receipt(&r).is_err(), "{dial}");
    }
    // A start carrying such a dial never leaves this computer.
    let mut start: StartRunRequest =
        serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    start.client_facts.as_mut().unwrap().autonomy_dial = Some(101);
    assert!(validate_start(&start).is_err());
}

#[test]
fn fire_needs_a_client_request_id_and_pull_facts_exactly_on_repo_pulled() {
    let pulled: FireTriggerRequest =
        serde_json::from_value(load("fire_trigger_request_repo_pulled.json")).unwrap();
    pulled.validate().unwrap();
    for id in ["", "   "] {
        let mut f = pulled.clone();
        f.client_request_id = id.into();
        assert!(f.validate().is_err(), "blank id accepted");
    }
    let mut f = pulled.clone();
    f.pull_facts = None;
    assert!(f.validate().is_err());
    for trigger in [
        "project_added",
        "project_opened",
        "project_removed",
        "issue_queued",
        "manual_project_check",
        "queued_work_ready",
    ] {
        let mut v = load("fire_trigger_request_repo_pulled.json");
        v["trigger"] = json!(trigger);
        let with: FireTriggerRequest = serde_json::from_value(v.clone()).unwrap();
        assert!(with.validate().is_err(), "{trigger} with pull_facts");
        v.as_object_mut().unwrap().remove("pull_facts");
        let without: FireTriggerRequest = serde_json::from_value(v).unwrap();
        without.validate().unwrap();
    }
}

#[test]
fn closed_fact_structs_refuse_unknown_fields() {
    let facts = load("client_start_facts.json");
    for (path, extra) in [
        ("", "repo_path"),
        ("project_facts", "root_dir"),
        ("check_facts", "test_command"),
    ] {
        let mut v = facts.clone();
        let target = if path.is_empty() {
            &mut v
        } else {
            &mut v[path]
        };
        target[extra] = json!("x");
        assert!(
            serde_json::from_value::<ClientStartFacts>(v).is_err(),
            "{extra}"
        );
    }
    let mut v = facts;
    v["open_interruptions"][0]["note"] = json!("x");
    assert!(serde_json::from_value::<ClientStartFacts>(v).is_err());
    let receipt = load("step_receipt_v3_facts.json");
    for (path, extra) in [
        ("premerge_facts", "branch"),
        ("project_facts", "path"),
        ("check_facts", "argv"),
    ] {
        let mut v = receipt.clone();
        v[path][extra] = json!("x");
        assert!(serde_json::from_value::<StepReceipt>(v).is_err(), "{extra}");
    }
    let mut v = receipt;
    v["check_results"][0]["stderr"] = json!("x");
    assert!(serde_json::from_value::<StepReceipt>(v).is_err());
    let mut v = load("step_receipt_v3_facts.json");
    v["done_checks"][0]["output"] = json!("x");
    assert!(serde_json::from_value::<StepReceipt>(v).is_err());
    let mut v = load("fire_trigger_request_queued_work.json");
    v["repo_path"] = json!("x");
    assert!(serde_json::from_value::<FireTriggerRequest>(v).is_err());
    let mut v = load("intervene_request.json");
    v["file"] = json!("x");
    assert!(serde_json::from_value::<InterveneRequest>(v).is_err());
    let check = json!({"check_id": "tests", "source": "confirmed", "required": true});
    serde_json::from_value::<CheckSpec>(check.clone()).unwrap();
    let mut v = check;
    v["command"] = json!("x");
    assert!(serde_json::from_value::<CheckSpec>(v).is_err());
    let mut v = load("pending_triggers_request.json");
    v["paths"] = json!(["x"]);
    assert!(serde_json::from_value::<PendingTriggersRequest>(v).is_err());
}

#[test]
fn importance_defaults_to_normal() {
    assert_eq!(ImportanceLevel::default(), ImportanceLevel::Normal);
    let cue: NarrationCue = serde_json::from_value(json!({"label": "a", "message": "b"})).unwrap();
    assert_eq!(cue.importance, ImportanceLevel::Normal);
}

#[test]
fn v3_fields_are_omitted_when_unset() {
    // A v1/v2 receipt is byte-for-byte what it was.
    let r = StepReceipt::status_only(ReceiptStatus::Failed);
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({"status": "failed"})
    );
    // Top-level hygiene fields appear only when set.
    let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
    r.v3.outcome = Some("clean".into());
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        json!({"status": "succeeded", "outcome": "clean"})
    );
    // A v2 start never gains v3 keys.
    let start = StartRunRequest {
        client_facts: None,
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        ..serde_json::from_value(load("start_run_request_v3.json")).unwrap()
    };
    let v = serde_json::to_value(&start).unwrap();
    assert!(v.get("client_facts").is_none());
}

fn hygiene(run_id: &str) -> HygieneReceipt {
    HygieneReceipt::from_value(json!({
        "workflow_id": "repo-hygiene", "run_id": run_id, "step_id": "apply",
        "outcome": "proposal-changed", "counts": {"secret": 0, "generated": 2, "local": 1},
        "rules_added": 1, "files_untracked": 3,
    }))
    .expect("a contract receipt")
}

#[test]
fn nested_hygiene_run_id_is_a_bare_uuid_v7_on_the_wire() {
    let id = uuid::Uuid::now_v7().to_string();
    let local = hygiene(&format!("wf-{id}"));
    let wire = serde_json::to_value(&local).unwrap();
    assert_eq!(wire["run_id"], id.as_str());
    assert_eq!(wire["run_id"].as_str().unwrap().len(), 36);
    // Already bare: unchanged.
    let bare = serde_json::to_value(hygiene(&id)).unwrap();
    assert_eq!(bare["run_id"], id.as_str());
    // `proposal-changed` is an apply outcome and an allowlisted reason.
    assert_eq!(receipt_reason("proposal-changed"), Some("proposal-changed"));
    assert_eq!(
        receipt_reason("verify_gate.pin_broken"),
        Some("verify_gate.pin_broken")
    );
    assert_eq!(
        receipt_reason("verify_gate.confinement_failed"),
        Some("verify_gate.confinement_failed")
    );
}

#[test]
fn a_hygiene_count_over_the_bound_sends_a_plain_failure_never_clamped() {
    let id = uuid::Uuid::now_v7().to_string();
    let over = MAX_HYGIENE_COUNT + 1;
    let mut cases: Vec<StepReceipt> = Vec::new();
    for i in 0..5 {
        let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
        r.notes = Some("clean".into());
        r.v3.outcome = Some("clean".into());
        r.v3.counts = Some(HygieneCounts::default());
        r.v3.rules_added = Some(0);
        r.v3.files_untracked = Some(0);
        match i {
            0 => r.v3.counts.as_mut().unwrap().secret = over,
            1 => r.v3.counts.as_mut().unwrap().generated = over,
            2 => r.v3.counts.as_mut().unwrap().local = over,
            3 => r.v3.rules_added = Some(over),
            _ => r.v3.files_untracked = Some(over),
        }
        cases.push(r);
    }
    // The nested receipt too.
    let mut nested = StepReceipt::status_only(ReceiptStatus::Succeeded);
    let mut h = hygiene(&id);
    h.files_untracked = u32::MAX;
    nested.v3.hygiene = Some(h);
    cases.push(nested);
    for r in cases {
        assert!(r.v3.hygiene_count_out_of_range());
        let sent = serde_json::to_value(r.bound_hygiene()).unwrap();
        // Status only: no notes, no hygiene fields, and the local code is not on the wire.
        assert_eq!(sent, json!({"status": "failed"}));
    }
    // At the bound it is kept exactly.
    let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
    r.v3.rules_added = Some(MAX_HYGIENE_COUNT);
    let sent = serde_json::to_value(r.bound_hygiene()).unwrap();
    assert_eq!(sent["rules_added"], MAX_HYGIENE_COUNT);
}

#[test]
fn the_intervention_text_is_scrubbed_on_the_wire_and_never_debug_printed() {
    let secret = format!("{}{}", concat!("sk-", "ant-api03-"), "Q".repeat(40));
    let req = InterveneRequest {
        run_token: "v1.TOKEN-CANARY".into(),
        kind: tamma_brain_client::protocol::InterventionKind::Steer,
        instruction: format!("Use this key {secret} and continue"),
        client_request_id: Some("c-1".into()),
    };
    let wire = serde_json::to_string(&req).unwrap();
    assert!(!wire.contains(&secret), "credential sent");
    assert!(wire.contains("continue"));
    let dbg = format!("{req:?}");
    assert!(
        !dbg.contains("continue") && !dbg.contains("TOKEN-CANARY"),
        "{dbg}"
    );
}

#[test]
fn v3_is_negotiated_only_on_the_full_brain_behind_the_gate() {
    let mut req: StartRunRequest =
        serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    req.protocol_version = Some(PROTOCOL_VERSION_V2.into());
    req.client_facts = None;
    req.capabilities = tamma_brain_client::protocol::capabilities_for(Some(PROTOCOL_VERSION_V2));
    // Gate off: unchanged everywhere.
    for route in [Route::Full, Route::FreeSeat, Route::ChosenLite] {
        assert_eq!(*negotiate_start(route, false, &req), req);
    }
    // Gate on: Lite stays on v2.
    for route in [Route::FreeSeat, Route::ChosenLite] {
        assert_eq!(*negotiate_start(route, true, &req), req);
    }
    let up = negotiate_start(Route::Full, true, &req);
    assert_eq!(up.protocol_version.as_deref(), Some(PROTOCOL_VERSION_V3));
    assert!(up
        .capabilities
        .as_ref()
        .unwrap()
        .iter()
        .any(|c| c == capabilities::FULL_V3));
    validate_start(&up).unwrap();
    // A v1 start (no run context) is never upgraded.
    let v1 = StartRunRequest {
        protocol_version: None,
        run_context: None,
        capabilities: None,
        ..req
    };
    assert_eq!(*negotiate_start(Route::Full, true, &v1), v1);
}

/// On v3 a provider turn may omit `max_turns` (no turn limit), as on v1 and v2. The v3
/// `timeout_ms` is separate: neither field stands in for the other.
#[test]
fn a_v3_provider_turn_may_omit_max_turns_and_keeps_its_timeout() {
    let wire = load("exact_calls_v3.json")[0].clone();
    let with: ExactCall = serde_json::from_value(wire.clone()).unwrap();
    assert!(matches!(
        with,
        ExactCall::ProviderTurn {
            max_turns: Some(8),
            timeout_ms: Some(1_200_000),
            ..
        }
    ));
    let mut omitted = wire.clone();
    omitted.as_object_mut().unwrap().remove("max_turns");
    let mut null = wire;
    null["max_turns"] = Value::Null;
    for v in [omitted.clone(), null] {
        let call: ExactCall = serde_json::from_value(v).unwrap();
        assert!(matches!(
            call,
            ExactCall::ProviderTurn {
                max_turns: None,
                timeout_ms: Some(1_200_000),
                ..
            }
        ));
        // Sent back (and hashed) without the field, never as a made-up number.
        assert_eq!(serde_json::to_value(&call).unwrap(), omitted);
    }
}

#[test]
fn run_context_is_accepted_on_v2_and_v3_only() {
    let mut req: StartRunRequest =
        serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    validate_start(&req).unwrap();
    req.protocol_version = Some(PROTOCOL_VERSION_V2.into());
    validate_start(&req).unwrap();
    for v in [None, Some("v1"), Some("v4")] {
        req.protocol_version = v.map(str::to_owned);
        assert!(validate_start(&req).is_err(), "{v:?}");
    }
}

#[test]
fn a_start_response_needs_a_decision_and_a_resolved_workflow() {
    let wait: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_preflight_wait.json")).unwrap();
    assert!(wait.directive.is_none());
    assert!(matches!(
        wait.first_decision(),
        Some(Decision::AwaitHuman(_))
    ));
    assert_eq!(wait.resolved_workflow_id("auto"), "desktop-work");
    assert_eq!(wait.first_position(), ("preflight", 0));
    let exec: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_execute.json")).unwrap();
    // A v3 start that also carries a directive (for older readers) opens on its decision.
    let both = StartRunResponse {
        directive: exec.directive.clone(),
        ..wait.clone()
    };
    assert!(matches!(
        both.first_decision(),
        Some(Decision::AwaitHuman(_))
    ));
    assert_eq!(both.first_position(), ("preflight", 0));
    assert!(matches!(exec.first_decision(), Some(Decision::Execute(_))));
    assert_eq!(exec.first_position(), ("verify", 1));
    // A v2 start: the directive, and the requested workflow.
    let v2 = StartRunResponse {
        workflow_id: None,
        decision: None,
        narration: None,
        ..exec.clone()
    };
    assert!(matches!(v2.first_decision(), Some(Decision::Execute(_))));
    assert_eq!(v2.resolved_workflow_id("feature.v1"), "feature.v1");
    // Neither a directive nor a decision, or an unresolved workflow: refused.
    let empty = StartRunResponse {
        directive: None,
        decision: None,
        ..exec.clone()
    };
    let v3_auto: StartRunRequest =
        serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    assert!(check_start_response(&v3_auto, &empty).is_err());
    let long = "w".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS + 1);
    for bad in [
        "auto",
        "",
        "desktop\nwork",
        "desktop\u{7}work",
        long.as_str(),
    ] {
        let r = StartRunResponse {
            workflow_id: Some(bad.into()),
            ..exec.clone()
        };
        assert!(check_start_response(&v3_auto, &r).is_err(), "{bad:?}");
    }
    // At the length bound the resolved id is kept.
    let at_bound = "w".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS);
    let r = StartRunResponse {
        workflow_id: Some(at_bound),
        ..exec.clone()
    };
    check_start_response(&v3_auto, &r).unwrap();
}

#[test]
fn an_auto_or_v3_start_needs_the_workflow_brain_resolved() {
    let exec: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_execute.json")).unwrap();
    let unresolved = StartRunResponse {
        workflow_id: None,
        ..exec.clone()
    };
    let v3_auto: StartRunRequest =
        serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    let v3_named = StartRunRequest {
        workflow_id: "feature.v1".into(),
        ..v3_auto.clone()
    };
    let v2_auto = StartRunRequest {
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        ..v3_auto.clone()
    };
    let v2_named = StartRunRequest {
        workflow_id: "feature.v1".into(),
        ..v2_auto.clone()
    };
    for (req, refused) in [
        (&v3_auto, true),
        (&v3_named, true),
        (&v2_auto, true),
        (&v2_named, false),
    ] {
        assert_eq!(
            check_start_response(req, &unresolved).is_err(),
            refused,
            "{} {:?}",
            req.workflow_id,
            req.protocol_version
        );
        // With the resolved id sent, every one of them runs.
        check_start_response(req, &exec).unwrap();
    }
}

#[test]
fn free_string_receipt_facts_are_closed_or_bounded() {
    let base: StepReceipt = serde_json::from_value(load("step_receipt_v3_facts.json")).unwrap();
    validate_receipt(&base).unwrap();
    let refused = |edit: &dyn Fn(&mut StepReceipt), what: &str| {
        let mut r = base.clone();
        edit(&mut r);
        assert!(validate_receipt(&r).is_err(), "{what} was accepted");
    };
    // `outcome` is one of the hygiene contract's closed outcomes.
    refused(
        &|r| r.v3.outcome = Some("shipped it".into()),
        "free outcome",
    );
    refused(&|r| r.v3.outcome = Some(String::new()), "empty outcome");
    let mut ok = base.clone();
    ok.v3.outcome = Some("proposal-changed".into());
    validate_receipt(&ok).unwrap();
    // Ids, reason codes and tool names are wire tokens: no path, sentence or file name.
    let path = "src/secret.env";
    let long = "x".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS + 1);
    for bad in [path, "two words", "", long.as_str(), "a\nb"] {
        refused(
            &|r| r.v3.check_results.as_mut().unwrap()[0].check_id = bad.into(),
            "check_id",
        );
        refused(
            &|r| r.v3.done_checks.as_mut().unwrap()[0].gate_id = bad.into(),
            "gate_id",
        );
        refused(
            &|r| r.v3.done_checks.as_mut().unwrap()[0].reason_code = Some(bad.into()),
            "reason_code",
        );
        refused(
            &|r| r.v3.unsupported_tools = Some(vec![bad.into()]),
            "unsupported tool",
        );
    }
    // Lists stay within the gateway's limits.
    refused(
        &|r| {
            let first = r.v3.check_results.as_ref().unwrap()[0].clone();
            r.v3.check_results = Some(vec![first; v3_limits::MAX_CHECK_RESULTS + 1]);
        },
        "too many check results",
    );
    refused(
        &|r| {
            let first = r.v3.done_checks.as_ref().unwrap()[0].clone();
            r.v3.done_checks = Some(vec![first; v3_limits::MAX_DONE_CHECKS + 1]);
        },
        "too many done checks",
    );
    refused(
        &|r| r.v3.unsupported_tools = Some(vec!["Bash".into(); v3_limits::MAX_SUPPORTED_TOOLS + 1]),
        "too many unsupported tools",
    );
    let mut ok = base.clone();
    ok.v3.unsupported_tools = Some(vec!["mcp__linear__save_issue".into()]);
    validate_receipt(&ok).unwrap();
}

#[test]
fn pending_triggers_stay_within_the_gateway_limits() {
    let ok = |ids: Vec<String>| PendingTriggersRequest {
        device_id: "dev-1".into(),
        project_ids: ids,
    };
    ok(vec![]).validate().unwrap();
    ok(vec!["p-1".into(); v3_limits::MAX_PROJECT_IDS])
        .validate()
        .unwrap();
    assert!(ok(vec!["p-1".into(); v3_limits::MAX_PROJECT_IDS + 1])
        .validate()
        .is_err());
    let too_long =
        "p".repeat(tamma_brain_client::protocol::limits::MAX_RUN_CONTEXT_FIELD_CHARS + 1);
    for bad in ["", "  ", "p\n1", too_long.as_str()] {
        assert!(
            ok(vec![bad.into()]).validate().is_err(),
            "project id accepted"
        );
    }
    let mut no_device = ok(vec!["p-1".into()]);
    no_device.device_id = String::new();
    assert!(no_device.validate().is_err());
}

#[test]
fn a_hygiene_count_too_large_for_u32_takes_the_out_of_range_path() {
    let id = uuid::Uuid::now_v7().to_string();
    let body = |field: &str, n: Value| {
        let mut v = json!({
            "workflow_id": "repo-hygiene", "run_id": id, "step_id": "apply",
            "outcome": "proposal-changed", "counts": {"secret": 0, "generated": 0, "local": 0},
            "rules_added": 0, "files_untracked": 0,
        });
        match field {
            "rules_added" | "files_untracked" => v[field] = n,
            k => v["counts"][k] = n,
        }
        v
    };
    for field in [
        "secret",
        "generated",
        "local",
        "rules_added",
        "files_untracked",
    ] {
        for n in [json!(u64::from(u32::MAX) + 1), json!(u64::MAX), json!(1e20)] {
            let h = HygieneReceipt::from_value(body(field, n)).expect("read, not dropped");
            assert!(h.count_out_of_range(), "{field}");
            let mut r = StepReceipt::status_only(ReceiptStatus::Succeeded);
            r.v3.hygiene = Some(h);
            assert_eq!(
                serde_json::to_value(r.bound_hygiene()).unwrap(),
                json!({"status": "failed"})
            );
        }
        // Negative and fractional counts are still refused.
        for n in [json!(-1), json!(1.5)] {
            assert!(
                HygieneReceipt::from_value(body(field, n)).is_none(),
                "{field}"
            );
        }
    }
}

#[test]
fn client_start_facts_refuse_every_unbounded_list() {
    let facts: ClientStartFacts = serde_json::from_value(load("client_start_facts.json")).unwrap();
    facts.validate().unwrap();
    let long = "x".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS + 1);
    let refused = |name: &str, f: &dyn Fn(&mut Value)| {
        let mut v = load("client_start_facts.json");
        f(&mut v);
        let facts: ClientStartFacts = serde_json::from_value(v).unwrap();
        let err = facts.validate().unwrap_err();
        assert!(err.contains(name), "{name}: {err}");
        // `validate_start` runs the same check before a start is sent.
        let mut start: StartRunRequest =
            serde_json::from_value(load("start_run_request_v3.json")).unwrap();
        start.client_facts = Some(facts);
        assert!(validate_start(&start).is_err(), "{name}");
    };
    let offer = || load("client_start_facts.json")["provider_offers"][0].clone();
    let model = || offer()["models"][0].clone();
    refused("provider_offers", &|v| {
        v["provider_offers"] = json!(vec![offer(); v3_limits::MAX_PROVIDERS + 1]);
    });
    refused("provider_offers", &|v| {
        v["provider_offers"][0]["provider"] = json!("")
    });
    refused("provider_offers", &|v| {
        v["provider_offers"][0]["models"] =
            json!(vec![model(); v3_limits::MAX_MODELS_PER_PROVIDER + 1]);
    });
    refused("provider_offers", &|v| {
        v["provider_offers"][0]["models"][0]["model_id"] = json!(long)
    });
    refused("provider_offers", &|v| {
        v["provider_offers"][0]["models"][0]["cost_weight"] = json!(-0.5)
    });
    refused("supported_tools", &|v| {
        v["supported_tools"] = json!(vec!["read"; v3_limits::MAX_SUPPORTED_TOOLS + 1]);
    });
    refused("supported_tools", &|v| v["supported_tools"][0] = json!(""));
    let interruption = load("client_start_facts.json")["open_interruptions"][0].clone();
    refused("open_interruptions", &|v| {
        v["open_interruptions"] = json!(vec![
            interruption.clone();
            v3_limits::MAX_OPEN_INTERRUPTIONS + 1
        ]);
    });
    refused("open_interruptions", &|v| {
        v["open_interruptions"][0]["action"] = json!("paused")
    });
    refused("open_interruptions", &|v| {
        v["open_interruptions"][0]["stage_id"] = json!("")
    });
    refused("open_interruptions", &|v| {
        v["open_interruptions"][0]["workflow_id"] = json!("")
    });
    refused("instruction_kinds", &|v| {
        v["project_facts"]["instruction_kinds"] =
            json!(vec!["agents_md"; v3_limits::MAX_INSTRUCTION_KINDS + 1]);
    });
    refused("instruction_kinds", &|v| {
        v["project_facts"]["instruction_kinds"][0] = json!(long)
    });
    refused("languages", &|v| {
        v["project_facts"]["languages"] = json!(vec!["rust"; v3_limits::MAX_LANGUAGES + 1]);
    });
    refused("languages", &|v| {
        v["project_facts"]["languages"][0] = json!("")
    });
    // The NaN cost cannot come from JSON; it is refused all the same.
    let mut nan = facts.clone();
    nan.provider_offers[0].models[0].cost_weight = Some(f32::NAN);
    assert_eq!(nan.validate(), Err("invalid provider_offers"));
}

#[test]
fn a_provider_offer_is_healthy_unless_it_says_otherwise() {
    let mut v = load("client_start_facts.json");
    v["provider_offers"][0]
        .as_object_mut()
        .unwrap()
        .remove("healthy");
    let facts: ClientStartFacts = serde_json::from_value(v.clone()).unwrap();
    assert!(facts.provider_offers[0].healthy);
    v["provider_offers"][0]["healthy"] = json!(false);
    let facts: ClientStartFacts = serde_json::from_value(v).unwrap();
    assert!(!facts.provider_offers[0].healthy);
}

#[test]
fn capabilities_are_bounded_on_a_start_and_on_a_fire() {
    let too_many = vec!["full_v3".to_owned(); v3_limits::MAX_CAPABILITIES + 1];
    let too_long = vec!["c".repeat(v3_limits::MAX_CAPABILITY_CHARS + 1)];
    let at_bound = vec!["c".repeat(v3_limits::MAX_CAPABILITY_CHARS); v3_limits::MAX_CAPABILITIES];
    let start: StartRunRequest = serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    let fire: FireTriggerRequest =
        serde_json::from_value(load("fire_trigger_request_queued_work.json")).unwrap();
    for (caps, ok) in [(at_bound, true), (too_many, false), (too_long, false)] {
        let s = StartRunRequest {
            capabilities: Some(caps.clone()),
            ..start.clone()
        };
        assert_eq!(validate_start(&s).is_ok(), ok, "start {caps:?}");
        let f = FireTriggerRequest {
            capabilities: Some(caps.clone()),
            ..fire.clone()
        };
        assert_eq!(f.validate().is_ok(), ok, "fire {caps:?}");
    }
}

#[test]
fn a_fire_refuses_an_unbounded_context_or_id() {
    let fire: FireTriggerRequest =
        serde_json::from_value(load("fire_trigger_request_queued_work.json")).unwrap();
    fire.validate().unwrap();
    let mut no_device = fire.clone();
    no_device.run_context.device_id = String::new();
    assert_eq!(no_device.validate(), Err("invalid run_context"));
    let long = "t".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS + 1);
    for bad in ["", " ", "tf\n9", long.as_str()] {
        let f = FireTriggerRequest {
            trigger_fire_id: Some(bad.into()),
            ..fire.clone()
        };
        assert_eq!(f.validate(), Err("invalid trigger_fire_id"), "{bad:?}");
        let f = FireTriggerRequest {
            queue_id: Some(bad.into()),
            ..fire.clone()
        };
        assert_eq!(f.validate(), Err("invalid queue_id"), "{bad:?}");
    }
    let mut dial = fire.clone();
    let mut facts: ClientStartFacts =
        serde_json::from_value(load("client_start_facts.json")).unwrap();
    facts.supported_tools = vec![String::new()];
    dial.client_facts = Some(facts);
    assert_eq!(dial.validate(), Err("invalid supported_tools"));
}

#[test]
fn v3_calls_have_stable_kind_names() {
    let calls: Vec<ExactCall> = serde_json::from_value(load("exact_calls_v3.json")).unwrap();
    let kinds: Vec<&str> = calls.iter().map(ExactCall::kind).collect();
    assert_eq!(
        kinds,
        [
            "provider_turn",
            "git_action",
            "project_probe",
            "hygiene_action",
            "done_facts",
            "tracker_action",
        ]
    );
}

#[test]
fn a_start_that_opens_on_a_spawn_or_an_end_records_its_position() {
    let exec: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_execute.json")).unwrap();
    let spawn: Decision = serde_json::from_value(json!({
        "kind": "spawn_sub_workflows",
        "body": {"step_seq": 4, "stage_id": "fan_out", "await_all": true, "children": []},
    }))
    .unwrap();
    let r = StartRunResponse {
        directive: None,
        decision: Some(spawn.clone()),
        ..exec.clone()
    };
    assert_eq!(r.first_position(), ("fan_out", 4));
    let start: StartRunRequest = serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    assert_eq!(check_start_response(&start, &r).unwrap(), spawn);
    let halt: Decision = serde_json::from_value(
        json!({"kind": "halt", "body": {"code": "cancelled", "message": "x"}}),
    )
    .unwrap();
    let r = StartRunResponse {
        directive: None,
        decision: Some(halt.clone()),
        ..exec
    };
    assert_eq!(r.first_position(), ("", 0));
    assert_eq!(check_start_response(&start, &r).unwrap(), halt);
}

#[test]
fn a_receipt_checks_its_project_facts_and_its_nested_hygiene_receipt() {
    let id = uuid::Uuid::now_v7().to_string();
    let mut ok = StepReceipt::status_only(ReceiptStatus::Succeeded);
    ok.v3.hygiene = Some(hygiene(&format!("wf-{id}")));
    let facts: ClientStartFacts = serde_json::from_value(load("client_start_facts.json")).unwrap();
    ok.v3.project_facts = facts.project_facts.clone();
    validate_receipt(&ok).unwrap();

    let long = "x".repeat(tamma_brain_client::protocol::limits::MAX_ID_CHARS + 1);
    let mut bad_languages = ok.clone();
    bad_languages.v3.project_facts.as_mut().unwrap().languages = vec![long.clone()];
    assert!(validate_receipt(&bad_languages).is_err());
    let mut bad_kinds = ok.clone();
    bad_kinds
        .v3
        .project_facts
        .as_mut()
        .unwrap()
        .instruction_kinds = vec![String::new()];
    assert!(validate_receipt(&bad_kinds).is_err());

    let nested = |f: &dyn Fn(&mut HygieneReceipt)| {
        let mut r = ok.clone();
        f(r.v3.hygiene.as_mut().unwrap());
        r
    };
    for bad in [
        nested(&|h| h.run_id = "wf-not-a-uuid".into()),
        nested(&|h| h.run_id = uuid::Uuid::new_v4().to_string()),
        nested(&|h| h.workflow_id = "elsewhere".into()),
        nested(&|h| h.step_id = "elsewhere".into()),
        nested(&|h| h.outcome = "maybe".into()),
    ] {
        assert!(validate_receipt(&bad).is_err(), "{:?}", bad.v3.hygiene);
    }
}

#[test]
fn a_step_with_v3_limits_or_policies_this_client_cannot_honour_is_refused() {
    use tamma_brain_client::driver::step_has_unhonoured_v3_fields;
    use tamma_brain_client::protocol::DirectiveV3;
    let exec: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_execute.json")).unwrap();
    let full = exec.directive.unwrap().v3;
    assert!(step_has_unhonoured_v3_fields(&full));
    // `step_kind` and `narration` only describe the step.
    let described = DirectiveV3 {
        step_kind: full.step_kind,
        narration: full.narration.clone(),
        ..DirectiveV3::default()
    };
    assert!(described.step_kind.is_some() && described.narration.is_some());
    assert!(!step_has_unhonoured_v3_fields(&described));
    assert!(!step_has_unhonoured_v3_fields(&DirectiveV3::default()));
    // Each limit or policy alone refuses the step.
    let alone = [
        DirectiveV3 {
            timeout_ms: full.timeout_ms,
            ..DirectiveV3::default()
        },
        DirectiveV3 {
            poll_interval_ms: full.poll_interval_ms,
            ..DirectiveV3::default()
        },
        DirectiveV3 {
            retry_policy: full.retry_policy.clone(),
            ..DirectiveV3::default()
        },
        DirectiveV3 {
            approval_policy: full.approval_policy.clone(),
            ..DirectiveV3::default()
        },
        DirectiveV3 {
            output_schema: full.output_schema.clone(),
            ..DirectiveV3::default()
        },
    ];
    for v3 in &alone {
        assert!(step_has_unhonoured_v3_fields(v3), "{v3:?}");
    }
}

#[test]
fn a_v2_start_must_open_on_a_step() {
    let exec: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_execute.json")).unwrap();
    let wait: StartRunResponse =
        serde_json::from_value(load("start_run_response_v3_preflight_wait.json")).unwrap();
    let v3: StartRunRequest = serde_json::from_value(load("start_run_request_v3.json")).unwrap();
    // The dev-run and requirements starts: v2, a named workflow.
    let v2 = StartRunRequest {
        workflow_id: "desktop-coding".into(),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        ..v3.clone()
    };
    let first = check_v2_start(&v2, &exec).unwrap();
    assert_eq!(Some(&first), exec.directive.as_ref());
    // Opening on a question (or any decision but a step) is refused on v2...
    assert!(check_v2_start(&v2, &wait).is_err());
    // ...even when a directive comes with it: the decision wins, and the step never runs.
    let wait_with_directive = StartRunResponse {
        directive: exec.directive.clone(),
        ..wait.clone()
    };
    assert!(check_v2_start(&v2, &wait_with_directive).is_err());
    let halt = StartRunResponse {
        directive: None,
        decision: Some(
            serde_json::from_value(
                json!({"kind": "halt", "body": {"code": "cancelled", "message": "x"}}),
            )
            .unwrap(),
        ),
        ..exec.clone()
    };
    assert!(check_v2_start(&v2, &halt).is_err());
    // ...as is a start with nothing to run.
    let empty = StartRunResponse {
        directive: None,
        decision: None,
        ..exec
    };
    assert!(check_v2_start(&v2, &empty).is_err());
    // A v3 start may open on the question.
    assert!(matches!(
        check_start_response(&v3, &wait).unwrap(),
        Decision::AwaitHuman(_)
    ));
}
