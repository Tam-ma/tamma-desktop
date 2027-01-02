//! What reviewers and completion see after a person accepts a finding.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::{json, Value};
use tamma_workflows::visual_verify::{self as vv, VisualVerifyResult};

fn run_with_findings() -> (common::Harness, String) {
    let h = common::Harness::new();
    let wf = h.open();
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap().to_owned();
    let mut result = VisualVerifyResult::skipped_result(&id, "pending", "awaiting preview");
    result.skipped = false;
    result.skip_reason = None;
    result.blocks_completion = true;
    result.summary = "Two blocking findings".into();
    for (name, severity) in [
        ("layout", "blocking"),
        ("contrast", "blocking"),
        ("label", "warning"),
    ] {
        result.findings.push(vv::VisualFinding {
            id: name.into(),
            check: name.into(),
            severity: severity.into(),
            message: format!("Review the {name}"),
            accepted: false,
            accepted_by: None,
            accepted_reason: None,
        });
    }
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("UPDATE workflows SET outputs=json_set(outputs,'$.visual_verify',json(?2)) WHERE workflow_id=?1",
        rusqlite::params![id,serde_json::to_string(&result).unwrap()]).unwrap();
    (h, id)
}

#[test]
fn partial_and_full_acceptances_survive_restart_and_reach_the_review_brief() {
    let (h, id) = run_with_findings();
    for (ids, remaining) in [
        (json!([]), 2),
        (json!(["layout"]), 1),
        (json!(["layout"]), 1),
        (json!("ALL"), 0),
    ] {
        let wf = h.open();
        wf.accept_visual_findings(
            json!({"workflow_id":id,"finding_ids":ids,"reason":"  "}),
            "",
        )
        .unwrap();
        let saved = common::status(&h.open(), &id);
        let blockers = saved["completion_blockers"].as_array().unwrap();
        if remaining > 0 {
            assert_eq!(blockers[0]["finding_count"], remaining);
        } else {
            assert!(blockers.is_empty());
        }
        let result: VisualVerifyResult =
            serde_json::from_value(saved["visual_verify"].clone()).unwrap();
        let brief = vv::format_review_brief(&result);
        for finding in &result.findings {
            if finding.accepted {
                assert!(brief.contains(&format!(
                    "{} accepted by user: Accepted by user",
                    finding.severity
                )));
            }
        }
        assert_eq!(
            result.acceptances.len(),
            result.findings.iter().filter(|f| f.accepted).count()
        );
    }
}

#[test]
fn explicit_findings_require_a_valid_selection_before_the_blocker_can_be_cleared() {
    let (h, id) = run_with_findings();
    let answer = h.open().accept_visual_findings(
        json!({"workflow_id":id,"finding_ids":"layout"}),
        "local:test",
    );
    let state = common::status(&h.open(), &id);
    assert!(
        answer.is_err() || state["completion_blockers"][0]["finding_count"] == 1,
        "a single named finding cleared every blocker: {}",
        state["visual_verify"]["acceptances"]
    );
}

#[test]
fn visual_requests_are_found_in_each_supported_plan_and_test_spec_field() {
    let instruction = "Verify UI after opening the invoice";
    for plan in [
        json!({"visualVerify":true}),
        json!({"visual_verify":true}),
        json!({"visual_interactions":[{"kind":"click"}]}),
        json!({"ui_checks":["layout"]}),
        json!({"summary":instruction}),
        json!({"tasks":[{"title":instruction}]}),
        json!({"tasks":[{"description":instruction}]}),
        json!({"tasks":[{"acceptanceCriteria":[instruction]}]}),
    ] {
        assert!(vv::plan_requests_visual_verify(&plan, None, None), "{plan}");
    }
    for field in ["expected", "behavior"] {
        let spec = json!({"cases":[{(field):instruction}]});
        assert!(vv::plan_requests_visual_verify(
            &Value::Null,
            Some(&spec),
            None
        ));
    }
    assert!(!vv::plan_requests_visual_verify(
        &json!({"ui_checks":[]}),
        None,
        Some("Export invoices")
    ));
}

#[test]
fn reviewer_acceptances_keep_the_first_reason_for_each_known_finding() {
    let (h, id) = run_with_findings();
    let saved = common::status(&h.open(), &id);
    let mut result: VisualVerifyResult =
        serde_json::from_value(saved["visual_verify"].clone()).unwrap();
    let proposals = vv::extract_review_finding_acceptances(&json!({
        "acceptedVisualFindings":[
            {"findingId":" layout ","reason":"Matches the approved design"},
            {"findingId":"layout","reason":"A later explanation"},
            {"findingId":"contrast","reason":" "},
            {"findingId":"retired","reason":"From an older review"}
        ]
    }));
    assert!(vv::record_finding_acceptances(
        &mut result,
        &proposals,
        "reviewer"
    ));
    assert!(result.blocks_completion);
    assert_eq!(result.acceptances.len(), 1);
    assert_eq!(result.acceptances[0].finding_id, "layout");
    assert_eq!(result.acceptances[0].reason, "Matches the approved design");
    assert!(!vv::record_finding_acceptances(
        &mut result,
        &proposals,
        "another reviewer"
    ));
    let brief = vv::format_review_brief(&result);
    assert!(
        brief.contains("accepted by reviewer: Matches the approved design"),
        "{brief}"
    );
    assert!(!brief.contains("A later explanation"));
}

#[test]
fn a_preview_start_failure_leaves_no_registered_child_or_artifact() {
    let h = common::Harness::new();
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let missing = h
        .base
        .join("missing-preview")
        .to_string_lossy()
        .into_owned();
    for (argv, reason) in [
        (vec![], "preview_command is empty"),
        (vec![missing.clone()], "failed to start preview_command"),
    ] {
        let failure =
            vv::start_preview_command(&h.base, &argv, None, &pids, vv::PreviewSandbox::Unconfined)
                .err()
                .unwrap()
                .to_string();
        assert!(failure.contains(reason), "{failure}");
        assert!(pids.snapshot().is_empty());
    }
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    pids.set_seal_hook(|| Err(std::io::Error::other("fixture store is read-only")));
    let failure = vv::start_preview_command(
        &h.base,
        &[missing],
        None,
        &pids,
        vv::PreviewSandbox::Unconfined,
    )
    .err()
    .unwrap()
    .to_string();
    assert!(failure.contains("fixture store is read-only"), "{failure}");
    assert!(pids.snapshot().is_empty());

    let state = h.base.join("unavailable-state-folder");
    std::fs::write(&state, b"existing file").unwrap();
    let error = vv::ensure_safe_artifacts_dir(&state, "run", None, None).unwrap_err();
    assert_eq!(error.code, tamma_core::ErrorCode::Internal);
    assert_eq!(std::fs::read(state).unwrap(), b"existing file");
}
