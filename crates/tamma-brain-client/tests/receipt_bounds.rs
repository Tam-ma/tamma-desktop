//! Validate the receipt fields consumed by the debug and coding workflow driver.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use tamma_brain_client::devruns::{CodingReceipt, DebugReceipt};

#[test]
fn debug_results_checks_and_sections_accept_only_closed_values() {
    let valid = json!({
        "results":[{"id":"h99","result":"confirmed","variables":100},{"id":"h1","result":"ruled_out"},{"id":"h2","result":"inconclusive"}],
        "masking":["catch_all","disabled_feature","skipped_test","weakened_test","symptom_suppressed"],
        "checks":[{"check":"logs","status":"done","commands":1000}],
        "sections":["cause","evidence","ruled_out","blast_radius","instrumentation","observability_followups"]
    });
    let accepts = |value: Value| {
        serde_json::from_value::<DebugReceipt>(value)
            .unwrap()
            .is_closed()
    };
    assert!(accepts(valid.clone()));
    for (field, value) in [
        ("results", json!([{"id":"h100","result":"confirmed"}])),
        ("results", json!([{"id":"h2","result":"maybe"}])),
        (
            "results",
            json!([{"id":"h2","result":"ruled_out","variables":101}]),
        ),
        (
            "results",
            json!(vec![json!({"id":"h1","result":"confirmed"}); 6]),
        ),
        (
            "checks",
            json!([{"check":"logs","status":"done","commands":1001}]),
        ),
        ("checks", json!([{"check":"logs","status":"unknown"}])),
        ("masking", json!(["unrecognised"])),
        ("sections", json!(["unknown"])),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        assert!(!accepts(invalid), "{field}");
    }
}

#[test]
fn coding_receipt_reads_digest_references_and_preserves_count_limits() {
    let digest = format!("sha256:{}", "a".repeat(64));
    for (reason, count, valid) in [
        (digest.as_str(), 10_000, true),
        ("", 0, true),
        ("sha256:1234", 1, false),
        (digest.as_str(), 10_001, false),
    ] {
        let receipt: CodingReceipt =
            serde_json::from_value(json!({"red_change_reason":reason,"tests_written":count}))
                .unwrap();
        assert_eq!(receipt.is_closed(), valid);
    }
}

#[test]
fn zero_is_not_a_valid_experiment_hypothesis() {
    let receipt: DebugReceipt =
        serde_json::from_value(json!({"results":[{"id":"h0","result":"confirmed"}]})).unwrap();
    assert!(!receipt.is_closed());
}

#[test]
fn unreadable_session_and_device_records_never_load_and_device_json_is_kept() {
    use tamma_brain_client::device::{DeviceIdentity, SessionStore};
    use tamma_brain_client::seat_vault::SESSION_ITEM;
    use tamma_brain_client::{MemorySeatVault, SeatVault};
    let dir = tempfile::tempdir().unwrap();
    let vault = std::sync::Arc::new(MemorySeatVault::new());
    let store = SessionStore::new(dir.path(), vault.clone());
    // An unreadable `session.dat` of an earlier build is signed out, and deleted.
    let session = dir.path().join("session.dat");
    for content in [
        b"{".as_slice(),
        b"missing newline",
        b"origin\n   ",
        [0xff].as_slice(),
    ] {
        std::fs::write(&session, content).unwrap();
        assert!(matches!(store.load_any(), Ok(None)));
        assert!(!session.exists());
        assert!(!vault.contains(SESSION_ITEM));
    }
    // An unreadable keychain item is signed out too.
    vault.set(SESSION_ITEM, "{").unwrap();
    let fresh = SessionStore::new(dir.path(), vault.clone());
    assert!(matches!(fresh.load_any(), Ok(None)));
    let device_vault = MemorySeatVault::for_dir(dir.path());
    DeviceIdentity::load_or_create(dir.path(), &*device_vault).unwrap();
    let identity = dir.path().join("device.json");
    std::fs::write(&identity, b"{").unwrap();
    let err = DeviceIdentity::load_or_create(dir.path(), &*device_vault)
        .err()
        .unwrap();
    assert_eq!(err.stable_code(), "BRAIN.LOCAL_STATE");
    assert!(std::fs::read(&identity).unwrap() == b"{");
}

#[test]
fn local_storage_errors_do_not_trigger_remote_retries_or_run_removal() {
    use tamma_brain_client::BrainClientError;
    for err in [
        BrainClientError::from(std::io::Error::other("fixture unavailable")),
        BrainClientError::from(rusqlite::Error::QueryReturnedNoRows),
    ] {
        assert_eq!(err.stable_code(), "BRAIN.LOCAL_STATE");
        assert!(!err.is_transient() && !err.is_run_missing());
        assert_eq!(err.http_status(), None);
    }
}

#[test]
fn an_unconfigured_issuer_vault_requires_a_fresh_login_after_a_write() {
    use tamma_brain_client::oidc::{IssuerVault, NoVault};
    assert!(NoVault.set("issuer", "fixture").is_ok());
    assert!(matches!(NoVault.get("issuer"), Ok(None)));
    assert!(NoVault.delete("issuer").is_ok());
}

#[test]
fn missing_executor_creates_a_blocked_receipt_and_never_claims_child_completion() {
    use tamma_brain_client::{
        driver::{build_receipt, ExactCallExecutor, StepContext},
        protocol::{ExactCall, ReceiptStatus, Role, StepDirective, SubWorkflowSpawn},
        service::RefusingExecutor,
    };
    let directive: StepDirective = serde_json::from_value(json!({
        "step_id": "implement", "step_seq": 1, "stage_id": "code", "pack_version": "1",
        "workflow_version": "1", "role": "implementer", "recommended_tier": "fast",
        "compiled_brief": "", "acceptance_checks": [], "max_retries": 0,
        "directive_hash": "fixture", "expires_at_ms": 0, "watermark_id": "mark"
    }))
    .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let context = StepContext {
        run_id: "r",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "test".into(),
        required_checks: vec![],
        checks: vec![],
    };
    let receipt = build_receipt(vec![RefusingExecutor.execute(&context, &call)]);
    assert_eq!(receipt.status, ReceiptStatus::Blocked);
    assert!(!RefusingExecutor.takes_child("desktop-coding"));
    let child = SubWorkflowSpawn {
        child_run_id: "c".into(),
        child_run_token: String::new(),
        workflow_id: "desktop-coding".into(),
        role: Role::Implementer,
        depth: 1,
        directive,
        inputs: None,
        reads_stages: vec![],
        target: None,
    };
    let err = RefusingExecutor
        .run_child("r", child, &cancel)
        .err()
        .unwrap();
    assert_eq!(err.stable_code(), "BRAIN.PROTOCOL");
}

#[test]
fn sign_in_and_answer_diagnostics_hide_the_input_while_reporting_public_state() {
    use tamma_brain_client::auth_flow::{DeviceStartResponse, RefreshedSeat};
    use tamma_brain_client::{IssuerVault, MemoryVault, RunRespondParams, SetSessionParams};
    const PRIVATE: &str = "private-fixture-value";
    let session: SetSessionParams =
        serde_json::from_value(json!({"seat_jwt":PRIVATE,"seat_tier":"free"})).unwrap();
    let answer: RunRespondParams = serde_json::from_value(json!({
        "run_id": "r",
        "wait_id": "w",
        "choice": "yes",
        "answered_by": "user",
        "answer": PRIVATE
    }))
    .unwrap();
    let seat: RefreshedSeat = serde_json::from_value(json!({
        "seat_jwt":PRIVATE,"refresh_token":PRIVATE,"email":PRIVATE,
        "expires_at_ms":77,"seat_tier":"team","tamma_ai_enabled":true
    }))
    .unwrap();
    let start: DeviceStartResponse = serde_json::from_value(json!({
        "device_code":PRIVATE,"user_code":"ABCD","verification_uri":"https://local.invalid/",
        "verification_uri_complete":PRIVATE,"expires_in":60,"interval":5
    }))
    .unwrap();
    let vault = MemoryVault::default();
    vault.set("fixture", PRIVATE).unwrap();
    for (object, public_field) in [
        (&session as &dyn std::fmt::Debug, "seat_tier"),
        (&answer, "has_answer: true"),
        (&seat, "expires_at_ms: 77"),
        (&start, "ABCD"),
        (&vault, "MemoryVault"),
    ] {
        let representation = format!("{object:?}");
        assert!(
            representation.contains(public_field),
            "public metadata missing"
        );
        assert!(
            !representation.contains(PRIVATE),
            "private input reached diagnostics"
        );
    }
}
