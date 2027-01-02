//! Read saved design checks and document repair instructions at their consuming boundary.
#![allow(clippy::disallowed_types)]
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
    for (pkg, reason) in [
        (
            json!({"scripts":{"dev":" ", "preview":"serve"}}),
            "no_ui_detected",
        ),
        (
            json!({"dependencies":{"react":"19.0.0"}, "scripts":{"dev":" "}}),
            "no_app_to_test",
        ),
    ] {
        std::fs::write(repo.join("package.json"), pkg.to_string()).unwrap();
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
            if matches!(kind, K::Plan | K::WorkBrief) {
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

fn solo_plan_review(
    h: &common::Harness,
    dial: u8,
    choice: &str,
    reason: &str,
) -> (tamma_workflows::Workflows, String) {
    use tamma_workflows::engine::{definition, StageDef};
    use tamma_workflows::lifecycle::Settle;
    use tamma_workflows::ports::{ChatReply, Scripted};
    let mut cfg = h.config();
    cfg.limits.max_rounds = 1;
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":dial}), "local:test")
        .unwrap();
    let run=wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan invoice exports.","wait":false}),"local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let mut graph = definition("adl.plan").unwrap().stages;
    for stage in &mut graph {
        if let StageDef::Lifecycle { spec, .. } = stage {
            if spec.document_type == K::Plan {
                spec.settle = Some(Settle::Orchestrator);
            }
        }
    }
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET graph=?2 WHERE workflow_id=?1",
        rusqlite::params![id, serde_json::to_string(&graph).unwrap()],
    )
    .unwrap();
    for n in 1..=3 {
        h.agent.push(K::Review,Scripted::Review{verdict:"request_changes".into(),
            issues:vec![json!({"id":format!("invoice-currency-{n}"),"severity":"major","category":"correctness","description":"The invoice currency is unclear.","proposedAction":"Specify the currency."})]});
    }
    h.chat.push(ChatReply {
        models: Default::default(),
        text: json!({"decision":choice,"reason":reason}).to_string(),
        tool_calls: vec![],
        provider_instance_id: None,
        output_tokens: 8,
    });
    wf.drive(id).unwrap();
    // When the automation level also asks for an early document, its acceptance opens
    // the next stage. Stop at the review decision under test.
    for _ in 0..graph.len() {
        let card = common::pending_task(&wf, id);
        if card["kind"] != "acceptance" {
            break;
        }
        common::respond(&wf, &card, "accept", json!({}));
        wf.drive(id).unwrap();
    }
    (wf, id.to_owned())
}

#[test]
fn a_saved_solo_settler_passes_the_open_review_and_its_decision_to_the_person() {
    let h = common::Harness::new();
    let (_wf, id) = solo_plan_review(&h, 100, "person", "The customer must choose a currency.");
    let calls = h.chat.calls();
    let settle = calls
        .iter()
        .find(|c| c.prompt.contains("Decide whether"))
        .unwrap();
    assert!(settle.prompt.contains("The invoice currency is unclear."));
    assert!(settle.prompt.contains("Plan invoice exports."));
    let task = common::pending_task(&h.open(), &id);
    assert_eq!(task["reason"], "RoundsExhausted");
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("The customer must choose a currency."));
}

#[test]
fn a_missing_preview_folder_and_an_unwritable_screenshot_reach_the_saved_screen_report() {
    use std::sync::Arc;
    use tamma_computer_use::{
        browser::{BackendKind, FakeBrowserBackend},
        memory_sink, NativeRuntime, RuntimeConfig,
    };
    use tamma_workflows::engine::{definition, StageDef};
    let mut h = common::Harness::new();
    let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
    fake.set_console(Vec::new());
    let mut cfg = RuntimeConfig::new(h.base.join("browser"));
    cfg.backends.browser = vec![Arc::new(fake)];
    h.native = Some(Arc::new(NativeRuntime::open(cfg, memory_sink().0).unwrap()));
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let stage = definition("adl.issue-to-pr")
        .unwrap()
        .stages
        .into_iter()
        .find(|s| matches!(s, StageDef::VisualVerify { .. }))
        .unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for missing_folder in [true, false] {
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let mut params = json!({"visual_verify":{"mode":"enabled","interactions":[{"kind":"navigate","target":"/invoices"}]}});
        if missing_folder {
            params["preview_command"] = json!(["preview"]);
        } else {
            params["preview_url"] = json!("http://127.0.0.1:4173/");
            std::fs::create_dir_all(wf.visual_verify_artifacts_dir(id).join("01-initial.png"))
                .unwrap();
        }
        db.execute(
            "UPDATE workflows SET graph=?2,stage_index=0,params=?3 WHERE workflow_id=?1",
            rusqlite::params![id, json!([&stage]).to_string(), params.to_string()],
        )
        .unwrap();
        wf.drive(id).unwrap();
        // On a no-sandbox test harness with no clean base checkout, `preview_command` pauses
        // for computer-only approval before reaching the missing-directory check.
        if missing_folder && common::status(&wf, id)["status"] == "waiting" {
            let task = common::pending_task(&wf, id);
            assert_eq!(task["subject"]["computer_only"], true, "{task}");
            let _ = common::respond(&wf, &task, "accept", json!({}));
        }
        let saved = common::status(&h.open(), id);
        let report: VisualVerifyResult =
            serde_json::from_value(saved["outputs"][stage.id()].clone()).unwrap();
        if missing_folder {
            assert_eq!(report.skip_reason.as_deref(), Some("no_app_to_test"));
            assert!(report.summary.contains("without a project directory"));
            assert!(!report.passed);
        } else {
            assert!(
                report.findings.iter().any(|f| f.check == "screenshots"
                    && f.severity == "warning"
                    && f.message.contains("writing screenshot file:")),
                "{report:?}"
            );
            assert!(report.screenshots.iter().all(|s| s.state != "initial"));
            let shot = report
                .screenshots
                .iter()
                .find(|s| s.state == "navigate-1")
                .unwrap();
            assert!(wf
                .visual_verify_artifacts_dir(id)
                .join(&shot.filename)
                .is_file());
        }
    }
}

#[test]
fn a_design_can_cite_a_component_use_but_similarly_named_components_do_not_ground_it() {
    use common::git;
    let (h, repo) = common::Harness::new().with_git();
    let src = repo.join("src");
    std::fs::create_dir(&src).unwrap();
    for (name, contents) in [
        ("theme.css", ":root { --fixture-accent: #315b7d; }"),
        ("FixtureButton.svelte", "<button>Save</button>"),
        ("SettingsView.svelte", "<FixtureButton />"),
        (
            "LegacyView.svelte",
            "<OldFixtureButton /><FixtureButton-extra />",
        ),
    ] {
        std::fs::write(src.join(name), contents).unwrap();
    }
    git(&repo, &["add", "src"]);
    git(&repo, &["commit", "-qm", "Settings components"]);
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let mut brief = common::design_brief();
    brief["designSystem"]["sourceFiles"] = json!(["src/theme.css", "src/LegacyView.svelte"]);
    h.agent.push_body(K::UxSpec, brief.clone());
    brief["designSystem"]["sourceFiles"] = json!(["src/theme.css", "src/SettingsView.svelte"]);
    h.agent.push_body(K::UxSpec, brief.clone());
    let s=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","repo_path":repo,"brief":"Design a settings screen.","test_command":["true"]}),"local:test").unwrap();
    let saved = common::status(&h.open(), s["workflow_id"].as_str().unwrap());
    let turns: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::UxSpec)
        .collect();
    assert_eq!(turns.len(), 2, "{saved}");
    assert!(turns[1]
        .render_prompt()
        .contains("UX_DESIGN.COMPONENT_NOT_GROUNDED"));
    assert_eq!(
        saved["outputs"]["ux_design"]["brief"]["designSystem"],
        brief["designSystem"]
    );
}

#[test]
fn a_design_without_a_readable_base_or_snapshot_directory_stops_before_the_design_turn() {
    use rusqlite::{params, Connection};
    for missing_ref in [false, true] {
        let (h, repo) = common::Harness::new().with_git();
        std::fs::write(
            repo.join("package.json"),
            r#"{"dependencies":{"react":"19.0.0"}}"#,
        )
        .unwrap();
        common::git(&repo, &["add", "package.json"]);
        common::git(&repo, &["commit", "-qm", "add UI package"]);
        let wf = h.open();
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.set_kicker(std::sync::Arc::new(|_| {}));
        let start = wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"shop",
            "issue_id":"UI-5","brief":"Add a preferences screen","repo_path":repo,"test_command":["true"],"wait":false}),"local:test").unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        if missing_ref {
            // Research creates the managed checkout before the original branch disappears.
            h.faults.arm("workflow.stage.after_commit", 1);
            assert_eq!(
                wf.drive(id).unwrap_err().stable_code(),
                Some("FAULT.INJECTED")
            );
            let design = start["stages"]
                .as_array()
                .unwrap()
                .iter()
                .position(|s| s["stage_id"] == "ux_design")
                .unwrap();
            db.execute("UPDATE workflows SET stage_index=?2,params=json_set(params,'$.base_ref','removed-feature') WHERE workflow_id=?1",params![id,design]).unwrap();
        } else {
            std::fs::write(h.config().dir.join("design-snapshots"), "old file").unwrap();
        }
        wf.drive(id).unwrap();
        let run = common::status(&h.open(), id);
        assert!(
            run["escalation"]
                .to_string()
                .contains("UX_DESIGN.SNAPSHOT_UNAVAILABLE"),
            "{}",
            run["escalation"]
        );
        assert!(run["outputs"].get("ux_design").is_none());
        assert!(h.agent.calls().iter().all(|r| r.role != "ux_designer"));
        assert_eq!(common::git(&repo, &["status", "--porcelain"]), "");
    }
}

#[test]
fn approving_an_extra_plan_revision_after_restart_passes_the_open_issue_to_the_planner() {
    let h = common::Harness::new();
    let (wf, id) = solo_plan_review(&h, 20, "revise", "Correct the invoice currency.");
    let card = common::pending_task(&wf, &id);
    assert_eq!(card["reason"], "RoundsExhausted", "{card}");
    assert!(card["summary"]
        .as_str()
        .unwrap()
        .contains("Your automation level asks you first"));
    let prior = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .count();
    common::respond(&wf, &card, "accept", json!({}));
    let reopened = h.open();
    reopened.drive(&id).unwrap();
    let plans: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .collect();
    assert_eq!(plans.len(), prior + 1);
    let revision = plans.last().unwrap();
    assert!(revision.previous.is_some());
    assert!(
        revision
            .review_notes
            .iter()
            .any(|s| s.contains("The invoice currency is unclear.")),
        "{:?}",
        revision.review_notes
    );
    assert_eq!(
        common::pending_task(&reopened, &id)["action_key"],
        "document-type:plan"
    );
}

#[test]
fn an_unavailable_visual_runtime_or_checkout_is_kept_as_a_stage_failure_for_the_next_driver() {
    use tamma_workflows::engine::{definition, StageDef};
    for missing_checkout in [false, true] {
        let (h, repo) = common::Harness::new().with_git();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.set_kicker(std::sync::Arc::new(|_| {}));
        let started=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"shop","repo_path":repo,"wait":false}),"local:test").unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let stage = definition("adl.issue-to-pr")
            .unwrap()
            .stages
            .into_iter()
            .find(|s| matches!(s, StageDef::VisualVerify { .. }))
            .unwrap();
        let outputs = if missing_checkout {
            json!({"implement":{"worktree_id":"retired-invoice-checkout"}})
        } else {
            json!({})
        };
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("UPDATE workflows SET graph=?2,stage_index=0,outputs=?3,params=json_set(params,'$.preview_url','http://127.0.0.1:1') WHERE workflow_id=?1",rusqlite::params![id,json!([stage]).to_string(),outputs.to_string()]).unwrap();
        // A leftover ordinary file prevents the browser runtime from creating its local state.
        std::fs::write(
            h.config().dir.join("native-headless"),
            "incomplete installation",
        )
        .unwrap();
        wf.drive(id).unwrap();
        let saved = common::status(&h.open(), id);
        if missing_checkout {
            assert_eq!(
                saved["escalation"]["code"], "IMPLEMENT.DEPS.FAILED",
                "{saved}"
            );
        } else {
            assert!(
                saved["escalation"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("background browser runtime")),
                "{saved}"
            );
        }
        assert_eq!(saved["escalation"]["stage_id"], stage.id());
        assert!(saved["outputs"].get(stage.id()).is_none());
        assert!(h.forge.performed().is_empty());
    }
}
