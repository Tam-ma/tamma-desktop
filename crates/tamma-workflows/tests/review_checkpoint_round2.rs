//! Restarting at a diff review needs the saved subject and the checkout it describes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{git, Harness};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_git::{CheckoutMode, CreateRequest};
use tamma_workflows::engine::{definition, StageDef};

#[test]
fn missing_review_inputs_fail_the_run_before_a_reviewer_sees_an_unrelated_diff() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let workflow = definition("adl.issue-to-pr").unwrap();
    let index = workflow
        .stages
        .iter()
        .position(|s| {
            matches!(
                s,
                StageDef::Lifecycle {
                    review_of: Some(_),
                    ..
                }
            )
        })
        .unwrap();
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let checkout = h
        .workspace
        .as_ref()
        .unwrap()
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "fixture-review".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let subject = json!({"kind":"diff","id":"invoice","revision":head.trim()});
    let valid = json!({"subject":subject, "worktree_id":checkout.worktree_id,"head":head.trim(),"base_oid":head.trim()});
    for (field, message) in [
        ("subject", "recorded no review subject"),
        ("worktree_id", "Missing review worktree"),
        ("workspace", "Missing review workspace"),
        ("head", "Missing reviewed commit"),
        ("base_oid", "Missing review base"),
    ] {
        let started = wf
            .workflow_start(
                json!({"definition_id":"adl.issue-to-pr","repo_path":repo,"wait":false}),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let mut change = valid.clone();
        change.as_object_mut().unwrap().remove(field);
        db.execute(
            "UPDATE workflows SET graph=?2,stage_index=?3,outputs=?4 WHERE workflow_id=?1",
            params![
                id,
                serde_json::to_string(&workflow.stages).unwrap(),
                index,
                json!({"implement":change}).to_string()
            ],
        )
        .unwrap();
        let mut config = h.config();
        if field == "workspace" {
            config.ports.workspace = None;
        }
        let reopened = common::open_after_tutorial(config, tamma_workflows::null_sink()).unwrap();
        assert_eq!(reopened.drive(id).unwrap(), "failed", "{field}");
        let state = common::status(&reopened, id);
        assert!(
            state["escalation"]["message"]
                .as_str()
                .unwrap()
                .contains(message),
            "{field}: {}",
            state["escalation"]
        );
        assert!(state["accepted"].get(workflow.stages[index].id()).is_none());
        assert!(h.agent.calls().is_empty());
    }
}

#[test]
fn a_dangling_wait_bookmark_becomes_a_named_failure_without_consuming_another_card() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (key, message, state) in [
        (
            "user_escalation_bookmark",
            "missing escalation task",
            "escalated",
        ),
        ("failure_bookmark", "missing failure task", "waiting"),
        ("reviewer_bookmark", "missing reviewer question", "waiting"),
    ] {
        let started = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        let mut escrow = json!({});
        escrow[key] = Value::String("missing-bookmark".into());
        db.execute(
            "UPDATE workflows SET status=?2,escalation=?3 WHERE workflow_id=?1",
            params![id, state, escrow.to_string()],
        )
        .unwrap();
        let reopened = h.open();
        assert_eq!(reopened.drive(id).unwrap(), "failed");
        let failed = common::status(&reopened, id);
        assert_eq!(failed["escalation"]["message"], message);
        assert!(h.agent.calls().is_empty());
    }
}
