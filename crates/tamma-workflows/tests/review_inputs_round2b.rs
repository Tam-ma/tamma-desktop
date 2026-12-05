//! Read saved design checks and document repair instructions at their consuming boundary.
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use tamma_workflows::{
    documents::{examples::valid_example, DocumentTypeKey as K},
    visual_verify::{self as vv, VisualVerifyResult},
};

#[test]
fn restarted_screen_checks_read_preview_scripts_and_pass_legacy_design_checks_to_review() {
    use tamma_workflows::engine::{definition, StageDef};
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let graph = definition("adl.issue-to-pr").unwrap().stages;
    let stage = graph
        .iter()
        .find(|s| matches!(s, StageDef::VisualVerify { .. }))
        .unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let outputs = json!({"ux_design":{"checkable_items":[{"id":"focus","screenId":"invoices","expectation":"Show keyboard focus"}]}});
    for (preview, reason) in [(" ", "no_ui_detected"), ("serve", "no_app_to_test")] {
        std::fs::write(
            repo.join("package.json"),
            json!({"scripts":{"dev":" ", "preview":preview}}).to_string(),
        )
        .unwrap();
        let started = wf
            .workflow_start(
                json!({"definition_id":"adl.issue-to-pr","repo_path":repo,"wait":false}),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        db.execute("UPDATE workflows SET graph=?2,stage_index=0,outputs=?3,params=json_set(params,'$.visual_verify',json(?4)) WHERE workflow_id=?1",
            rusqlite::params![id,json!([stage]).to_string(),outputs.to_string(),json!({"mode":"auto","url":" "}).to_string()]).unwrap();
        h.open().drive(id).unwrap();
        let saved = common::status(&h.open(), id);
        let result: VisualVerifyResult =
            serde_json::from_value(saved["outputs"][stage.id()].clone()).unwrap();
        assert_eq!(result.skip_reason.as_deref(), Some(reason));
        assert!(!result.passed);
        assert!(vv::format_review_brief(&result)
            .contains("[focus] (general, screen invoices) Show keyboard focus"));
    }
}

#[test]
fn imported_envelope_violations_identify_the_body_field_and_do_not_reserve_the_document_id() {
    let source = common::Harness::new();
    let dest = common::Harness::new();
    let wf = dest.open();
    for name in ["plan", "test-spec"] {
        let kind: K = name.parse().unwrap();
        let minted = source
            .open()
            .document_register(json!({"document_type":kind,"body":valid_example(kind)}))
            .unwrap();
        let env = &minted["document"]["envelope"];
        let mut bad = env.clone();
        let (refs, pointer, code) = if kind == K::Plan {
            let tasks = bad["body"]["tasks"].as_array_mut().unwrap();
            let i = tasks.len();
            tasks.push(tasks[0].clone());
            bad["contentDigest"] = json!(tamma_workflows::canonical::content_digest(&bad["body"]));
            (
                json!({}),
                format!("/body/tasks/{i}/id"),
                "PLAN.DUPLICATE_TASK_ID",
            )
        } else {
            (
                json!({"tasks":[]}),
                "/body/cases/0/taskId".into(),
                "TEST_SPEC.UNKNOWN_TASK",
            )
        };
        let request = json!({"envelope":bad,"refs":refs});
        let report = wf.document_validate(request.clone()).unwrap();
        assert!(
            report["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["pointer"] == pointer && v["code"] == code),
            "{report}"
        );
        assert!(wf.document_register(request).is_err());
        assert!(wf
            .document_get(json!({"document_id":env["documentId"]}))
            .is_err());
        let saved = wf.document_register(json!({"envelope":env})).unwrap();
        assert_eq!(saved["document"]["envelope"], *env);
    }
}

#[test]
fn an_unregistered_settlement_action_preserves_its_subject_and_requires_human_resolution() {
    use tamma_workflows::{
        decision::{acceptance_request_for, DecisionKind, DecisionModule},
        governance::{resolve_threshold, shipped_catalog, AutonomyPolicy},
    };
    for &kind in K::ALL {
        let key = "legacy.invoice.accept";
        let resolved = resolve_threshold(shipped_catalog(), &AutonomyPolicy::default(), key, 100);
        let req = acceptance_request_for(
            "shop",
            "invoices",
            kind,
            key,
            &resolved,
            "rev-one",
            1,
            Some("review"),
        );
        assert_eq!(req.concrete.subject_id.as_deref(), Some("rev-one"));
        assert_eq!(
            req.kind,
            if kind == K::Plan {
                DecisionKind::PlanAcceptance
            } else {
                DecisionKind::ReviewAcceptance
            }
        );
        assert_eq!(
            req.action.primary.label,
            format!("Accept {} document", kind.name())
        );
        assert!(
            !DecisionModule::with_rules(100).decide(&req).is_proceed(),
            "{kind}"
        );
    }
}
