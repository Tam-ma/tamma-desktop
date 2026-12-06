//! Old acceptance requests did not name their project. Recovery assigns one inbox owner.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use rusqlite::{params, Connection};
use serde_json::json;
use std::sync::Arc;
use tamma_decide::{DecisionEngine, DecisionPoint, DecisionState, Evaluation, RulesEngine};

#[derive(Debug)]
struct Acting;

impl DecisionEngine for Acting {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        RulesEngine.evaluate(point, state)
    }
}

#[test]
fn an_older_acceptance_request_recovers_into_its_owning_projects_inbox() {
    for (saved_project, routed) in [("invoices", "invoices"), ("", "default")] {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":0}), "local:test")
            .unwrap();
        h.faults.arm("lifecycle.accept.after_open", 1);
        let err=wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"invoices","brief":"Plan invoice export"}),"local:test").unwrap_err();
        assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let (id, subject):(String,String)=db.query_row("SELECT workflow_id,subject_id FROM bookmarks WHERE gate='accept' AND closed_at IS NULL",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        db.execute(
            "UPDATE bookmarks SET request=json_remove(request,'$.project_id') WHERE workflow_id=?1",
            [&id],
        )
        .unwrap();
        db.execute(
            "UPDATE workflows SET project_id=?2 WHERE workflow_id=?1",
            params![id, saved_project],
        )
        .unwrap();
        drop(wf);
        let mut cfg = h.config();
        cfg.resume_on_recover = false;
        cfg.ports.decisions = Arc::new(Acting);
        let reopened = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        assert_eq!(reopened.recover().unwrap()["acceptance_redelivered"], 1);
        let inbox = reopened.task_inbox(json!({"workflow_id":id})).unwrap();
        let cards = inbox["tasks"].as_array().unwrap();
        assert_eq!(cards.len(), 1, "{inbox}");
        assert_eq!(cards[0]["project_id"], routed);
        assert_eq!(cards[0]["subject"]["id"], subject);
        assert_eq!(reopened.recover().unwrap()["acceptance_redelivered"], 0);
    }
}
