//! The ambiguity document and the requirements run both consume the P2 decision.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use std::sync::Arc;
use tamma_decide::{
    point_text, Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation,
    RulesEngine,
};
use tamma_workflows::{documents::DocumentTypeKey, engine::definition};

#[derive(Debug)]
struct Clarity(&'static str);

impl DecisionEngine for Clarity {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P2" {
            point.mode = DecisionMode::Act;
            point.thresholds.insert(self.0.into(), 0.9);
        }
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let mut result = RulesEngine.evaluate(point, state);
        if point.id == "P2" {
            result.engine = "jev".into();
            result.fallback_reason = None;
            result.answers.insert(
                "clarity".into(),
                Answer::Choice {
                    choice: self.0.into(),
                    probabilities: [(self.0.into(), 1.0)].into(),
                    confidence: 1.0,
                },
            );
            result.chosen_action = point.map_action.unwrap()(point, &result.answers)
                .unwrap()
                .action;
        }
        result
    }
}

#[test]
fn every_clarity_choice_produces_the_assessment_read_by_planning() {
    let graph = definition("adl.plan").unwrap().stages;
    let ambiguity = graph.iter().find(|s| s.id() == "ambiguity").unwrap();
    for (action, _) in point_text::P2_OPTIONS {
        let h = common::Harness::new();
        let mut cfg = h.config();
        cfg.ports.decisions = Arc::new(Clarity(action));
        let events = h.events.clone();
        let wf = common::open_after_tutorial(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap();
        wf.set_kicker(Arc::new(|_| {}));
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        let run=wf.workflow_start(json!({"definition_id":"adl.plan","issue_id":"invoices","brief":"Export invoice totals to a CSV file.","wait":false}),"local:test").unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute("UPDATE workflows SET graph=?2,stage_index=0,correlation_id='legacy-invoices' WHERE workflow_id=?1",rusqlite::params![id,json!([ambiguity]).to_string()]).unwrap();
        wf.drive(id).unwrap();
        let list = h
            .open()
            .document_list(json!({"issue_id":"invoices","document_type":"ambiguity-assessment"}))
            .unwrap();
        let docs = list["documents"].as_array().unwrap();
        assert_eq!(docs.len(), 1, "{action}: {list}");
        let body = &docs[0]["envelope"]["body"];
        let expected = match action {
            "plan" => "proceed",
            "clarify" => "clarify",
            "escalate" => "escalate",
            _ => panic!("missing P2 action {action}"),
        };
        assert_eq!(body["recommendation"], expected);
        assert_eq!(
            body["ambiguities"].as_array().unwrap().is_empty(),
            action == "plan"
        );
        assert!(h
            .agent
            .calls()
            .iter()
            .all(|c| c.document_type != DocumentTypeKey::AmbiguityAssessment));
    }
}

#[derive(Debug)]
struct Questions;
impl tamma_workflows::requirements::stages::RequirementsModel for Questions {
    fn turn(
        &self,
        turn: &tamma_workflows::requirements::stages::RequirementsTurn,
    ) -> Result<String, tamma_workflows::ports::PortError> {
        assert_eq!(
            turn.stage, "ask",
            "the P2 result already supplies the assessment"
        );
        Ok(json!({"questions":[{"question":"Which currency should the total use?"}]}).to_string())
    }
}

#[test]
fn the_requirements_driver_uses_the_clarity_receipt_to_collect_an_answer() {
    for choice in ["clarify", "escalate"] {
        let h = common::Harness::new();
        let mut cfg = h.config();
        cfg.ports.decisions = Arc::new(Clarity(choice));
        cfg.ports.requirements = Arc::new(Questions);
        let events = h.events.clone();
        let wf = common::open_after_tutorial(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap();
        wf.set_kicker(Arc::new(|_| {}));
        wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Export invoice totals.","wait":false,"requirements":{"origin":"chat"}}),"local:test").unwrap();
        let list = wf.requirements_list(json!({"project_id":"shop"})).unwrap();
        let id = list["runs"][0]["run_id"].as_str().unwrap();
        assert_eq!(wf.requirements_drive(id).unwrap(), "active");
        let saved = h.open().requirements_get(json!({"run_id":id})).unwrap();
        assert_eq!(saved["waiting_for_you"], true);
        assert_eq!(
            saved["wait"]["questions"][0]["text"],
            "Which currency should the total use?"
        );
        assert_eq!(
            saved["questions"][0]["id"],
            saved["wait"]["questions"][0]["id"]
        );
        // `assess` was decided by Jev (no model turn), so it must not claim a model role;
        // `ask` actually ran a model turn and carries its canonical owner role (`architect`).
        let stepped = h.events_of("REQUIREMENTS.RUN.STEPPED");
        let assess = stepped
            .iter()
            .find(|e| e["stage"] == "assess")
            .expect("REQUIREMENTS.RUN.STEPPED for Jev assess");
        assert_eq!(assess["executor"], "tamma", "{assess}");
        assert_eq!(assess["decidedBy"], "jev", "{assess}");
        assert!(
            assess.get("role").is_none(),
            "Jev-decided assess must not claim a model role: {assess}"
        );
        let ask = stepped
            .iter()
            .find(|e| e["stage"] == "ask")
            .expect("REQUIREMENTS.RUN.STEPPED for ask");
        assert_eq!(ask["role"], "architect", "{ask}");
    }
}
