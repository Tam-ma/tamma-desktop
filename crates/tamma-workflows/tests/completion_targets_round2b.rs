//! Completion repair follows the persisted graph even when its original deliverable is absent.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tamma_workflows::engine::{definition, StageDef};

#[test]
fn resuming_a_saved_completion_card_rewinds_the_selected_stage_and_invalidates_its_evidence() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let research = definition("adl.plan").unwrap().stages[0].clone();
    let cloud = StageDef::Cloud {
        playbook: "saved-cloud".into(),
    };
    let effect = StageDef::Effect {
        stage_id: "delivery".into(),
        action_key: "git.push".into(),
    };
    for (graph, skipped, target) in [
        (vec![research.clone(), effect.clone()], None, research.id()),
        (vec![effect.clone()], None, "delivery"),
        (vec![cloud.clone(), effect.clone()], None, "saved-cloud"),
        (
            vec![research.clone(), effect.clone()],
            Some("delivery"),
            "delivery",
        ),
    ] {
        let start = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        let bookmark = format!("repair-{id}");
        let mut outputs = json!({"completion_check":{"verdict":"not_finished","checks":[{"id":"end_state","ok":false,"reason":"Delivery unfinished"}]},"cloud_plan":{"revision":"old"},"completion_test_cache":{"revision":"old"}});
        for s in &graph {
            outputs[s.id()] = json!({"saved":true});
        }
        if let Some(stage) = skipped {
            outputs[stage] = json!({"skipped":true});
        }
        db.execute("UPDATE workflows SET status='escalated',graph=?2,stage_index=?3,outputs=?4,escalation=?5 WHERE workflow_id=?1",params![id,json!(graph).to_string(),graph.len(),outputs.to_string(),json!({"code":"not_done","user_escalation_bookmark":bookmark}).to_string()]).unwrap();
        db.execute("INSERT INTO bookmarks(bookmark_id,workflow_id,generation,gate,subject_id,subject_revision,attempt,request,response_schema,opened_at) VALUES(?1,?2,0,'user_escalation','not_done','check',1,?3,'not-done/v1','2026-01-01')",params![bookmark,id,json!({"failed_checks":["end_state"]}).to_string()]).unwrap();
        wf.workflow_resume(json!({"workflow_id":id,"wait":false}), "local:test")
            .unwrap();
        let saved = common::status(&h.open(), id);
        let out = &saved["outputs"];
        assert_eq!(out["completion_remediation"]["target"], target);
        assert_eq!(
            out["completion_remediation"]["repair"]["issues"][0]["description"],
            "Delivery unfinished"
        );
        assert!(out.get(target).is_none());
        assert!(out.get("completion_test_cache").is_none());
        assert_eq!(out.get("cloud_plan").is_none(), target == "saved-cloud");
    }
}

#[derive(Debug, Default)]
struct FailureInputs(std::sync::Mutex<Vec<tamma_decide::FailureTriageState>>);

impl tamma_decide::DecisionEngine for FailureInputs {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == "P6" {
            point.mode = tamma_decide::DecisionMode::Act;
        }
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        if let tamma_decide::DecisionState::FailureTriage(failure) = state {
            self.0.lock().unwrap().push(failure.clone());
        }
        tamma_decide::RulesEngine.evaluate(point, state)
    }
}

#[test]
fn a_disconnected_cloud_stage_reports_its_failure_and_passes_saved_file_kinds_to_triage() {
    use std::sync::Arc;
    use tamma_decide::FileKind;
    let h = common::Harness::new();
    let mut cfg = h.config();
    let triage = Arc::new(FailureInputs::default());
    cfg.ports.decisions = triage.clone();
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_kicker(Arc::new(|_| {}));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let graph = [StageDef::Cloud {
        playbook: "delivery".into(),
    }];
    let outputs = json!({"previous":{"files":["src/main.rs",{"path":"tests/invoices.rs"},{"file":"docs/invoices.md"},{"unrelated":true}]}});
    db.execute(
        "UPDATE workflows SET graph=?2,stage_index=0,outputs=?3 WHERE workflow_id=?1",
        params![id, json!(graph).to_string(), outputs.to_string()],
    )
    .unwrap();
    assert_eq!(wf.drive(id).unwrap(), "failed");
    let saved = common::status(&h.open(), id);
    assert_eq!(saved["escalation"]["message"], "Tamma AI unavailable");
    assert!(saved["outputs"].get("delivery").is_none());
    let calls = triage.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].touched_file_kinds,
        [FileKind::Src, FileKind::Test, FileKind::Docs]
            .into_iter()
            .collect()
    );
}

// The person changes the autonomy level while the independent plan check is in flight.
#[derive(Debug)]
struct PlanCheck(tamma_workflows::Workflows);

impl tamma_workflows::ports::ChatModel for PlanCheck {
    fn reply(
        &self,
        req: &tamma_workflows::ports::ChatRequest,
    ) -> Result<tamma_workflows::ports::ChatReply, tamma_workflows::ports::PortError> {
        let (_, raw) = req.prompt.split_once("Evidence:\n").unwrap();
        let evidence: serde_json::Value = serde_json::from_str(raw).unwrap();
        let groups: Vec<_> = evidence["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| json!([{"text":s,"done":true}]))
            .collect();
        let tasks = vec![true; evidence["plan_tasks"].as_array().map_or(0, Vec::len)];
        if self.0.effective_dial() != 0 {
            self.0
                .governance_dial_set(json!({"value":0}), "local:test")
                .unwrap();
        }
        Ok(tamma_workflows::ports::ChatReply {
            models: Default::default(),
            text: json!({"landing_goal":"local_merge", "sources":groups,"tasks":tasks}).to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("plan-reader".into()),
            output_tokens: 8,
        })
    }
}

#[test]
fn a_completed_plan_needs_the_persons_confirmation_when_autonomy_changes_during_assessment() {
    let h = common::Harness::new();
    let mut cfg = h.config();
    cfg.ports.chat = std::sync::Arc::new(PlanCheck(h.open()));
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan pagination."}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(
        run["escalation"]["failed_checks"],
        json!(["decision_gate"]),
        "{run}"
    );
    let task = common::pending_task(&wf, id);
    assert_eq!(task["subject"]["confirm_completion"], true);
    let answer = json!({"task_id":task["task_id"], "expected_revision":task["revision"], "command_id":"approve-plan-completion","response":"accept"});
    let err = wf.task_respond(answer.clone(), "automation").unwrap_err();
    assert_eq!(err.message, "Only a person can confirm completion.");
    wf.task_respond(answer, "local-uid:501").unwrap();
    let finished = common::status(&h.open(), id);
    assert_eq!(finished["status"], "completed", "{finished}");
    assert_eq!(finished["completion_check"]["verdict"], "all_done");
}

#[test]
fn cloud_review_receipts_control_the_review_check_when_no_local_review_was_written() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (verdict, comments, ok, reason) in [
        ("approve", 0, true, None),
        ("request_changes", 0, false, None),
        (
            "approve",
            1,
            false,
            Some("1 review comment still needs a response."),
        ),
        (
            "approve",
            3,
            false,
            Some("3 review comments still need a response."),
        ),
    ] {
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let outputs = json!({"cloud_plan":{"tasks":[{"id":"invoice-export"}]},"cloud_review":{"verdict":verdict,"open_comments":comments}});
        db.execute("UPDATE workflows SET definition_id='tamma-ai.issue-to-pr',graph=?3,stage_index=1,outputs=?2 WHERE workflow_id=?1",
            params![id,outputs.to_string(),json!([StageDef::Cloud{playbook:"delivery".into()}]).to_string()]).unwrap();
        wf.drive(id).unwrap();
        let state = common::status(&h.open(), id);
        let review = state["completion_check"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "review")
            .unwrap();
        assert_eq!(review["ok"], ok, "{state}");
        if let Some(expected) = reason {
            assert_eq!(review["reason"], expected);
        }
    }
}

/// A completion check that stops at the review skips the acceptance gates. It measured
/// nothing, so it reports its counts as not checked and keeps the evidence an earlier check
/// recorded (benchmark cmp6, setup 2: the evidence was overwritten after a clean merge).
#[test]
fn a_skipped_acceptance_check_keeps_the_earlier_evidence_and_reports_counts_as_not_checked() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let earlier = json!({"revision":"abc123","criteria":[{"id":"AC-1","evidence":"test"}],"criteria_missing":[]});
    let outputs = json!({
        "cloud_plan":{"tasks":[{"id":"invoice-export"}]},
        "cloud_review":{"verdict":"request_changes","open_comments":1,
            "issues":[{"text":"Handle an empty invoice.","severity":"major"}]},
        "done_evidence": earlier,
    });
    db.execute("UPDATE workflows SET definition_id='tamma-ai.issue-to-pr',graph=?3,stage_index=1,outputs=?2 WHERE workflow_id=?1",
        params![id,outputs.to_string(),json!([StageDef::Cloud{playbook:"delivery".into()}]).to_string()]).unwrap();
    wf.drive(id).unwrap();
    let state = common::status(&h.open(), id);
    // Before the fix the skipped check replaced this with its own empty evidence.
    assert_eq!(
        state["outputs"]["done_evidence"], earlier,
        "{}",
        state["outputs"]["done_evidence"]
    );
    let check = &state["completion_check"];
    let acceptance = check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "acceptance")
        .unwrap();
    assert_eq!(
        acceptance["reason"], "Skipped until earlier checks pass.",
        "{check}"
    );
    let counts = &check["verification"]["counts"];
    assert_eq!(counts["checked"], false, "{check}");
    assert_eq!(counts["criteria_without_evidence"], Value::Null, "{check}");
    assert_eq!(counts["added_tests"], Value::Null, "{check}");
}

/// With no earlier evidence, a skipped check still writes its own (not-checked) evidence.
#[test]
fn a_first_skipped_acceptance_check_still_records_its_evidence() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let outputs = json!({
        "cloud_plan":{"tasks":[{"id":"invoice-export"}]},
        "cloud_review":{"verdict":"request_changes","open_comments":1,
            "issues":[{"text":"Handle an empty invoice.","severity":"major"}]},
    });
    db.execute("UPDATE workflows SET definition_id='tamma-ai.issue-to-pr',graph=?3,stage_index=1,outputs=?2 WHERE workflow_id=?1",
        params![id,outputs.to_string(),json!([StageDef::Cloud{playbook:"delivery".into()}]).to_string()]).unwrap();
    wf.drive(id).unwrap();
    let state = common::status(&h.open(), id);
    assert_eq!(
        state["completion_check"]["verification"]["counts"]["checked"], false,
        "{state}"
    );
    let evidence = &state["outputs"]["done_evidence"];
    assert!(evidence.is_object(), "{state}");
    assert_eq!(evidence["criteria_missing"], json!([]), "{evidence}");
}

#[test]
fn standalone_completion_verifies_the_test_script_that_was_confirmed_for_the_project() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.set_project_config(std::sync::Arc::new(|_| {
        Ok(json!({"test_command":["npm","test"],"confirmed_commands":[["npm","test"]]}))
    }));
    let write = |script: &str| {
        std::fs::write(
            repo.join("package.json"),
            json!({"name":"invoice-tests","scripts":{"test":script}}).to_string(),
        )
        .unwrap()
    };
    write("node check-invoices.js");
    common::git(&repo, &["add", "package.json"]);
    common::git(&repo, &["commit", "-qm", "Record invoice test command"]);
    write("node check-ledger.js");
    let report = wf
        .standalone_completion("changed-invoice-check", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(report["verdict"], "not_finished");
    assert!(report["summary"].as_str().unwrap().contains("test_command"));
    assert!(h.runner.calls().is_empty());
    write("node check-invoices.js");
    let verified = wf
        .standalone_completion("original-invoice-check", "completed", Some(&repo))
        .unwrap()
        .unwrap();
    assert_eq!(verified["verdict"], "all_done", "{verified}");
    assert_eq!(h.runner.calls()[0].1, ["npm", "test"]);
    assert_eq!(
        wf.recorded_brain_completion("changed-invoice-check")
            .unwrap(),
        Some(report)
    );
}

#[test]
fn the_saved_stop_decision_rejects_each_unverified_delivery_before_the_forge_is_called() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let graph = definition("adl.issue-to-pr").unwrap().stages;
    let mut actions = std::collections::BTreeSet::new();
    for (index, stage) in graph.iter().enumerate() {
        let StageDef::Effect {
            stage_id,
            action_key,
        } = stage
        else {
            continue;
        };
        let start = wf
            .workflow_start(
                json!({"definition_id":"adl.issue-to-pr","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        db.execute(
            "UPDATE workflows SET graph=?2,stage_index=?3,outputs=?4 WHERE workflow_id=?1",
            params![
                id,
                json!(graph).to_string(),
                index,
                json!({"implement":{"head":"invoice-revision"}}).to_string()
            ],
        )
        .unwrap();
        db.execute("INSERT INTO bookmarks(bookmark_id,workflow_id,generation,gate,subject_id,subject_revision,attempt,request,response_schema,opened_at,closed_at,response)
            VALUES(?1,?2,0,'user_escalation','not_done','check',1,'{}','not-done/v1','yesterday','today',?3)",params![format!("stop-{id}"),id,json!({"decision":"reject"}).to_string()]).unwrap();
        let reopened = h.open();
        assert_eq!(reopened.drive(id).unwrap(), "rejected");
        let saved = common::status(&reopened, id);
        assert_eq!(
            saved["escalation"],
            json!({"reason":"not_done","stage_id":stage_id})
        );
        assert!(saved["outputs"].get(stage_id).is_none());
        assert!(h.forge.performed().is_empty());
        actions.insert(action_key.as_str());
    }
    assert_eq!(
        actions,
        [
            "effect:git.push",
            "effect:forge.pr.create",
            "effect:forge.pr.merge"
        ]
        .into_iter()
        .collect()
    );
}
