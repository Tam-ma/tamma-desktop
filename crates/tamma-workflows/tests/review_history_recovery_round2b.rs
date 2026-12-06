//! Status and recovery read reviews written before all operation metadata was available.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;

#[test]
fn old_reviews_keep_their_subject_and_settler_after_the_producer_journal_is_lost() {
    let h = common::Harness::new();
    let wf = h.open();
    h.agent.push_body(K::Plan,json!({"summary":"Export invoices.","tasks":[{"id":"step-export","title":"Write invoice export","files":["invoices.rs"],"testIntent":"Check the export","dependsOn":[]}]}));
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Export the invoices."}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let existing = common::status(&wf, id);
    let plan = existing["review_history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "plan")
        .unwrap();
    let review = plan["document_id"].as_str().unwrap();
    let subject = plan["subject_id"].as_str().unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let lineage: String = db
        .query_row(
            "SELECT lineage_id FROM documents WHERE document_id=?1",
            [subject],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "DELETE FROM lifecycle_ops WHERE document_id IN (?1,?2) AND kind='produce'",
        params![subject, review],
    )
    .unwrap();
    db.execute("UPDATE workflows SET outputs=json_set(outputs,'$.plan.settled_reviews',json(?2)) WHERE workflow_id=?1",params![id,json!({review:{"decided_by":"billing-owner","reason":"Reviewed exported totals"}}).to_string()]).unwrap();
    // Old journals sometimes retain structured summaries from their original producer.
    let old_summary = json!({"text":"Verified the old invoice format"});
    db.execute("UPDATE lifecycle_ops SET output=json_set(output,'$.body.summary',json(?2)) WHERE kind='review' AND json_extract(output,'$.body.subject.id')=?1",params![subject,old_summary.to_string()]).unwrap();
    let read = || -> Value {
        common::status(&h.open(), id)["review_history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["document_id"] == review)
            .unwrap()
            .clone()
    };
    db.execute(
        "UPDATE documents SET envelope=json_set(envelope,'$.body.summary',?2) WHERE document_id=?1",
        params![review, "step-export.txt dependsOn: 'billing'"],
    )
    .unwrap();
    let plan = read();
    assert_eq!(plan["stage"], lineage);
    assert_eq!(plan["generation"], Value::Null);
    assert_eq!(plan["summary"], "step-export.txt depends on 'billing'");
    assert_eq!(plan["reviewers"][0]["summary"], old_summary);
    assert_eq!(plan["settled_by"], "billing-owner");
    assert_eq!(plan["settled_reason"], "Reviewed exported totals");
    db.execute("UPDATE documents SET envelope=json_set(envelope,'$.body.subject',json(?2),'$.body.summary',json(?3)) WHERE document_id=?1",params![review,json!({"kind":"diff","id":"sealed-change"}).to_string(),old_summary.to_string()]).unwrap();
    let diff = read();
    assert_eq!(diff["kind"], "diff");
    assert_eq!(diff["stage"], "diff_review");
    assert_eq!(diff["subject_id"], "sealed-change");
    assert_eq!(diff["summary"], old_summary);
}

#[test]
fn a_restored_rejected_plan_keeps_its_reason_without_publishing_an_accepted_document() {
    for reason in [None, Some("Use the billing requirements instead")] {
        let h = common::Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":40}), "local:test")
            .unwrap();
        let start = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","brief":"Plan an export."}),
                "local:test",
            )
            .unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        assert_eq!(
            common::pending_task(&wf, id)["action_key"],
            "document-type:plan"
        );
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("UPDATE lifecycle_runs SET phase='rejected',context=?2 WHERE workflow_id=?1 AND stage_id='plan'",params![id,json!({"reject_reason":reason}).to_string()]).unwrap();
        let wf = h.open();
        assert_eq!(wf.drive(id).unwrap(), "rejected");
        let saved = common::status(&wf, id);
        assert_eq!(saved["escalation"]["reason"], reason.unwrap_or("rejected"));
        assert_eq!(saved["escalation"]["stage_id"], "plan");
        assert!(saved["accepted"].get("plan").is_none());
    }
}

#[test]
fn accepting_a_card_with_a_missing_document_records_the_failure_before_the_next_stage() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan an export."}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let task = common::pending_task(&wf, id);
    assert_eq!(task["action_key"], "document-type:plan");
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("UPDATE lifecycle_runs SET current_document_id=NULL WHERE workflow_id=?1 AND stage_id='plan'",[id]).unwrap();
    common::respond(&wf, &task, "accept", json!({}));
    let wf = h.open();
    assert_eq!(wf.drive(id).unwrap(), "failed");
    let saved = common::status(&wf, id);
    assert_eq!(
        saved["escalation"]["message"],
        "accepted run without document"
    );
    assert_eq!(saved["escalation"]["stage_id"], "plan");
    assert!(saved["accepted"].get("plan").is_none());
    assert_eq!(saved["completion_check"]["verdict"], "not_finished");
}

#[test]
fn a_restarted_plan_revision_receives_the_saved_review_notes_without_a_review_id() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let start = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan the invoice export."}),
            "local:test",
        )
        .unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    assert_eq!(
        common::pending_task(&wf, id)["action_key"],
        "document-type:plan"
    );
    let note = "currency-policy [major] Keep cent precision in the export";
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    assert_eq!(db.execute("UPDATE lifecycle_runs SET phase='produce',current_document_id=NULL,
        last_review_id=NULL,round=2,repair_attempt=0,context=?2 WHERE workflow_id=?1 AND stage_id='plan'",
        params![id,json!({"notes":[note]}).to_string()]).unwrap(),1);
    let next = h.open();
    next.drive(id).unwrap();
    let calls = h.agent.calls();
    let revision = calls
        .iter()
        .find(|c| c.document_type == K::Plan && c.round == 2)
        .unwrap();
    assert_eq!(revision.review_notes, [note]);
    assert_eq!(revision.workflow_id, id);
    assert_eq!(
        common::pending_task(&next, id)["action_key"],
        "document-type:plan"
    );
}

#[derive(Debug, Default)]
struct ObservePlanIssues(std::sync::Mutex<Vec<uuid::Uuid>>);

impl tamma_decide::DecisionEngine for ObservePlanIssues {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == "P5" {
            point.mode = tamma_decide::DecisionMode::Observe;
        }
    }
    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        if let tamma_decide::DecisionState::ReviewTriage(tags) = state {
            assert_eq!(tags.should_fix_count, 1);
            self.0.lock().unwrap().push(point.correlation_id.unwrap());
        }
        tamma_decide::RulesEngine.evaluate(point, state)
    }
}

#[test]
fn a_plan_revision_links_the_observed_triage_operation_to_its_review() {
    use std::sync::Arc;
    use tamma_workflows::ports::Scripted;
    let h = common::Harness::new();
    let decisions = Arc::new(ObservePlanIssues::default());
    let mut cfg = h.config();
    cfg.ports.decisions = decisions.clone();
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    h.agent.push(
        K::Review,
        Scripted::Review {
            verdict: "request_changes".into(),
            issues: vec![json!({
        "id":"cent-precision","severity":"major","category":"correctness",
        "description":"Use minor currency units.","proposedAction":"Keep cents in the total."})],
        },
    );
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan the invoice export."}),
            "local:test",
        )
        .unwrap();
    let seen = decisions.0.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let reviews = h.events_of("DOCUMENT.REVIEW.RECORDED");
    let event = reviews
        .iter()
        .find(|e| e["triage_operation_ids"] == json!([seen[0]]))
        .unwrap();
    assert_eq!(event["verdict"], "request_changes");
    let stored = wf
        .document_get(json!({"document_id":event["document_id"]}))
        .unwrap();
    assert_eq!(stored["envelope"]["workflowId"], run["workflow_id"]);
    assert_eq!(
        stored["envelope"]["body"]["issues"][0]["id"],
        "cent-precision"
    );
    assert!(h.agent.calls().iter().any(|c| c.document_type == K::Plan
        && c.review_notes
            .iter()
            .any(|n| n.contains("Use minor currency units."))));
}

#[test]
fn a_partial_review_panel_preserves_its_valid_verdict_and_identifies_the_missing_review() {
    use tamma_workflows::{
        engine::{definition, StageDef},
        ports::Scripted,
    };
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false,"brief":"Plan invoice export."}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let mut graph = definition("adl.plan").unwrap().stages;
    for stage in &mut graph {
        if let StageDef::Lifecycle { spec, .. } = stage {
            if spec.document_type == K::Plan {
                spec.reviewers = 2;
                spec.settle = None;
            }
        }
    }
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET graph=?2 WHERE workflow_id=?1",
        params![id, json!(graph).to_string()],
    )
    .unwrap();
    h.agent.push(
        K::Review,
        Scripted::ReviewPatch(json!({"verdict":"approve","summary":"Verified invoice totals."})),
    );
    for _ in 0..3 {
        h.agent
            .push(K::Review, Scripted::Raw("No structured review".into()));
    }
    assert_eq!(wf.drive(id).unwrap(), "waiting");
    let history = common::status(&h.open(), id);
    let plan = history["review_history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "plan")
        .unwrap();
    let doc = wf
        .document_get(json!({"document_id":plan["document_id"]}))
        .unwrap();
    let body = &doc["envelope"]["body"];
    assert_eq!(body["verdict"], "approve");
    let summary = body["summary"].as_str().unwrap();
    assert!(summary.contains("Verified invoice totals."), "{summary}");
    assert!(summary.contains("Only 1 of 2 reviewer(s)"), "{summary}");
    assert_eq!(body["issues"][0]["id"], "review-incomplete");
    assert_eq!(
        common::pending_task(&wf, id)["action_key"],
        "document-type:plan"
    );
}

#[test]
fn a_plan_question_expands_the_criterion_reference_from_the_approved_requirements() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","wait":false,"brief":"Export invoices"}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let document = "## Acceptance criteria\n- AC-1: Totals retain their original currency.";
    db.execute("INSERT INTO requirements_runs(run_id,workflow_id,engine,project_id,thread_id,wire_thread_id,
        origin,status,phase,stage,waiting_for,max_rounds,started_at_ms,updated_at_ms)
        VALUES('invoice-requirements','desktop-requirements','local','shop','billing','wire-billing','issue',
        'completed','done','approve','none',2,0,0)",[]).unwrap();
    db.execute("INSERT INTO requirements_data(run_id,request,document) VALUES('invoice-requirements','Export invoices',?1)",[document]).unwrap();
    db.execute("UPDATE workflows SET params=json_set(params,'$.requirements',json(?2)) WHERE workflow_id=?1",
        params![id,json!({"state":"accepted","run_id":"invoice-requirements"}).to_string()]).unwrap();
    h.agent.push_body(
        K::Plan,
        json!({"needsPerson":"Which totals does AC-1 cover?"}),
    );
    let restored = h.open();
    restored.drive(id).unwrap();
    let card = common::pending_task(&restored, id);
    assert_eq!(card["reason"], "NeedsPerson");
    let text = card["summary"].as_str().unwrap();
    assert!(
        text.contains("Totals retain their original currency")
            || text.contains("totals retain their original currency"),
        "{text}"
    );
    assert!(!text.contains("AC-1"), "{text}");
}

#[test]
fn restored_diff_reviews_keep_the_saved_author_and_fail_when_their_checkout_or_revision_stage_is_gone(
) {
    use tamma_workflows::engine::{definition, StageDef};
    use tamma_workflows::ports::{ChatReply, Scripted};
    for (case, round) in [
        ("lost-checkout", 0),
        ("missing-revision-stage", 0),
        ("missing-settlement-stage", 1),
    ] {
        let (h, repo) = common::Harness::new().with_git();
        let mut cfg = h.config();
        cfg.limits.max_rounds = 1;
        let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        wf.set_kicker(std::sync::Arc::new(|_| {}));
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        let start=wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","brief":"Calculate invoice tax.","repo_path":repo,"wait":false}),"local:test").unwrap();
        let id = start["workflow_id"].as_str().unwrap();
        let checkout = h
            .workspace
            .as_ref()
            .unwrap()
            .create(&tamma_git::CreateRequest {
                repo_path: repo,
                workflow_id: id.into(),
                base_ref: "main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        let head = &checkout.resolved_base_oid;
        let stage = definition("adl.issue-to-pr")
            .unwrap()
            .stages
            .into_iter()
            .find(|s| {
                matches!(
                    s,
                    StageDef::Lifecycle {
                        review_of: Some(_),
                        ..
                    }
                )
            })
            .unwrap();
        let output = json!({"implement":{"subject":{"kind":"diff","id":"invoice-diff","revision":head},"head":head,"base_oid":head,
            "worktree_id":if case=="lost-checkout"{"previous-checkout"}else{&checkout.worktree_id},"review_round":round,
            "green":{"devrun_id":"saved-invoice-author"},"devrun_authors":[{"provider_instance_id":"invoice-editor","model_resolved":"ledger"}]}});
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("INSERT INTO dev_runs(run_id,kind,workflow_id,engine,project_id,thread_id,wire_thread_id,origin,status,phase,stage,waiting_for,started_at_ms,updated_at_ms)
            VALUES('saved-invoice-author','coding','desktop-coding','local','shop','billing','wire','issue','completed','done','verify','none',0,0)",[]).unwrap();
        db.execute("INSERT INTO dev_run_data(run_id,request) VALUES('saved-invoice-author','Calculate invoice tax')",[]).unwrap();
        db.execute(
            "UPDATE workflows SET graph=?2,stage_index=0,outputs=?3 WHERE workflow_id=?1",
            params![id, json!([stage]).to_string(), output.to_string()],
        )
        .unwrap();
        let issue = json!({"id":"tax","severity":"major","category":"correctness","description":"Invoice total is missing tax.","proposedAction":"Include tax in the total."});
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "request_changes".into(),
                issues: vec![issue],
            },
        );
        for _ in 0..3 {
            h.chat.push(ChatReply {
                output_tokens: 1,
                models: Default::default(),
                text: json!({"decision":"revise","reason":"Include invoice tax."}).to_string(),
                tool_calls: vec![],
                provider_instance_id: None,
            });
        }
        wf.drive(id).unwrap();
        let state = common::status(&wf, id);
        let message = state["escalation"]["message"].as_str().unwrap_or("");
        if case == "lost-checkout" {
            assert!(message.contains("previous-checkout"), "{state}");
            assert!(state["review_history"].as_array().unwrap().is_empty());
        } else {
            assert!(message.contains("missing implementation stage"), "{state}");
            let saved = &state["review_history"][0];
            assert_eq!(saved["kind"], "diff");
            assert_eq!(saved["subject_id"], "invoice-diff");
            if round > 0 {
                assert!(h.chat.calls().iter().any(|c| {
                    c.strict_pin
                        && c.model.as_ref().is_some_and(|m| {
                            m.instance_id == "invoice-editor" && m.model == "ledger"
                        })
                }));
            }
        }
        assert!(h.implementer.calls().is_empty());
        assert!(h.forge.performed().is_empty());
    }
}
