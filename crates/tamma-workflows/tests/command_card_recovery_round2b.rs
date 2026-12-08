//! A saved project command card can be answered after the host restores its backing store.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use rusqlite::{params, Connection};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::test_command::{card_owner, TestCommandState};

#[test]
fn a_command_answer_remains_pending_until_its_folder_and_store_are_available() {
    let h = common::Harness::new();
    let wf = h.open_without_confirmed_test_commands();
    let TestCommandState::Asked {
        task_id,
        bookmark_id,
    } = wf.test_command_stage("shop", &h.base).unwrap()
    else {
        panic!("missing command should open a project card");
    };
    let inbox = || {
        wf.task_inbox(json!({"workflow_id":card_owner("shop")}))
            .unwrap()["tasks"][0]
            .clone()
    };
    let pending = inbox();
    let answer = json!({"task_id":task_id,"expected_revision":pending["revision"],"command_id":"cmd-check","response":"accept","feedback":"cargo test"});
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let saved: String = db
        .query_row(
            "SELECT request FROM bookmarks WHERE bookmark_id=?1",
            [&bookmark_id],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE bookmarks SET request=json_remove(request,'$.repo_path') WHERE bookmark_id=?1",
        [&bookmark_id],
    )
    .unwrap();
    for missing in [
        "test command card has no folder",
        "no test command store is installed",
    ] {
        let err = wf
            .task_respond_from(answer.clone(), "local-uid:501", true)
            .unwrap_err();
        assert_eq!(err.message, missing);
        assert_eq!(inbox(), pending);
        db.execute(
            "UPDATE bookmarks SET request=?2 WHERE bookmark_id=?1",
            params![bookmark_id, saved],
        )
        .unwrap();
    }
    let stored = Arc::new(Mutex::new(Vec::new()));
    let sink = stored.clone();
    wf.set_test_command_store(Arc::new(move |path, test, _lint| {
        let tamma_workflows::test_command::CommandAnswer::Confirmed(argv) = test else {
            panic!("the person confirmed a command: {test:?}");
        };
        sink.lock().unwrap().push((path.to_owned(), argv.to_vec()));
        Ok(())
    }));
    let response = wf.task_respond_from(answer, "local-uid:501", true).unwrap();
    assert_eq!(response["task"]["state"], "resolved");
    assert_eq!(response["test_command"]["project_id"], "shop");
    assert_eq!(
        *stored.lock().unwrap(),
        vec![(h.base.clone(), vec!["cargo".to_owned(), "test".to_owned()])]
    );
}

#[test]
fn invalid_saved_governance_requests_leave_the_card_and_policy_intact() {
    let h = common::Harness::new();
    let wf = h.open();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let policy = wf.governance_dial_get().unwrap();
    let valid = json!({"value":70});
    let pending = wf
        .governance_dial_request(valid.clone(), "cli", true)
        .unwrap();
    let task = pending["task_id"].as_str().unwrap();
    let answer = json!({"task_id":task,"expected_revision":pending["revision"],"response":"accept","command_id":"confirm-change"});
    for (request, message) in [
        (
            json!({"value":"changed-format"}),
            "malformed governance_change subject:",
        ),
        (json!({"value":777}), "dial 777 is outside"),
        // A card saved before per-document levels were removed is refused, never half-applied.
        (
            json!({"value":60,"document_type":"plan"}),
            "per-action custom levels were removed",
        ),
    ] {
        db.execute(
            "UPDATE tasks SET subject=json_set(subject,'$.requested',json(?2)) WHERE task_id=?1",
            params![task, request.to_string()],
        )
        .unwrap();
        let err = wf
            .task_respond(answer.clone(), "local-uid:501")
            .unwrap_err();
        assert!(err.message.starts_with(message), "{err:?}");
        // The failed answer rolled back: the card is still pending at its revision. (A card
        // that asked for a per-document level is closed the next time Tamma opens, so this
        // reads the running instance; the others are read from a fresh one.)
        let saved = if request.get("document_type").is_some() {
            wf.task_inbox(json!({"state":"pending"})).unwrap()
        } else {
            h.open().task_inbox(json!({"state":"pending"})).unwrap()
        };
        assert!(saved["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["task_id"] == task && r["revision"] == pending["revision"]));
        assert_eq!(wf.governance_dial_get().unwrap(), policy);
    }
    let invalid_preview = wf
        .governance_policy_check(json!({"action_key":"platform-task:workflow.control","dial":777}))
        .unwrap_err();
    assert!(invalid_preview.message.starts_with("dial 777 is outside"));
    db.execute(
        "UPDATE tasks SET subject=json_set(subject,'$.requested',json(?2)) WHERE task_id=?1",
        params![task, valid.to_string()],
    )
    .unwrap();
    let accepted = wf.task_respond(answer, "local-uid:501").unwrap();
    assert_eq!(accepted["task"]["state"], "resolved");
    assert_ne!(wf.governance_dial_get().unwrap(), policy);
}

#[test]
fn status_lists_both_a_run_decision_and_its_project_card_exactly_once() {
    let h = common::Harness::new();
    let wf = h.open_without_confirmed_test_commands();
    wf.governance_dial_set(json!({"value":0}), "local:test")
        .unwrap();
    let start=wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan an invoice export."}),"local:test").unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let pending = common::status(&wf, id)["pending_tasks"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 1);
    let TestCommandState::Asked { task_id, .. } = wf.test_command_stage("shop", &h.base).unwrap()
    else {
        panic!("expected a new project card")
    };
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (wait, expected) in [
        (task_id.as_str(), json!([pending[0], task_id])),
        (pending[0].as_str().unwrap(), json!([pending[0]])),
    ] {
        db.execute("UPDATE workflows SET outputs=json_set(outputs,'$.test_command_wait',?2) WHERE workflow_id=?1",params![id,wait]).unwrap();
        assert_eq!(common::status(&h.open(), id)["pending_tasks"], expected);
    }
}

#[test]
fn a_legacy_completion_card_derives_its_confirmation_option_from_the_saved_commands() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan invoices."}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let task = common::pending_task(&wf, id);
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE tasks SET kind='escalation',subject='{\"kind\":\"not_done\"}' WHERE task_id=?1",
        [task["task_id"].as_str().unwrap()],
    )
    .unwrap();
    for (commands, action, label) in [
        (json!([]), "request_revision", "Check again"),
        (json!([["cargo", "test"]]), "accept", "Confirm and re-check"),
    ] {
        db.execute("UPDATE bookmarks SET request=json_set(request,'$.needs_confirmation',json(?2)) WHERE bookmark_id=?1",params![task["bookmark_id"].as_str(),commands.to_string()]).unwrap();
        let card = common::pending_task(&h.open(), id);
        assert_eq!(card["task_id"], task["task_id"]);
        assert_eq!(card["subject"]["needs_confirmation"], action == "accept");
        let selected = card["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["recommended"] == true)
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0]["id"], action);
        assert_eq!(selected[0]["label"], label);
    }
}

#[test]
fn a_restarted_intake_follows_its_resumed_workflow_only_once() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for state in ["stopped", "not_done"] {
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        db.execute("INSERT INTO intakes(intake_id,project_id,issue,tracker,verdict,state,workflow_id,last_status,done,progress_seq,origin,created_at,updated_at)
            VALUES(?1,'shop',?1,'github','can_do',?1,?2,'failed',1,3,'chat','yesterday','yesterday')",params![state,run["workflow_id"].as_str()]).unwrap();
    }
    let restored = h.open();
    for _ in 0..2 {
        restored.intake_tick().unwrap();
        for id in ["stopped", "not_done"] {
            let actual: (String, String, bool, i64) = db
                .query_row(
                    "SELECT state,last_status,done,progress_seq FROM intakes WHERE intake_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert_eq!(actual, ("running".into(), "running".into(), false, 4));
        }
    }
}

#[test]
fn legacy_reviewer_responses_keep_the_retrying_person_and_handle_anonymous_rejection() {
    for rejected in [false, true] {
        let h = common::Harness::new();
        let wf = h.open();
        wf.set_kicker(Arc::new(|_| {}));
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false,"brief":"Plan invoice export."}),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let rejection = rejected.then(|| json!({"decision":"reject"}).to_string());
        db.execute("INSERT INTO bookmarks(bookmark_id,workflow_id,generation,gate,subject_id,subject_revision,attempt,
            request,response_schema,opened_at,closed_at,response) VALUES ('bm-old-reviewer',?1,1,'reviewer','plan','1',
            0,'{}','escalation-decision/v1','yesterday',?2,?3)",params![id,rejected.then_some("yesterday"),rejection]).unwrap();
        db.execute("INSERT INTO tasks(task_id,bookmark_id,kind,workflow_id,issue_id,project_id,title,summary,subject,action_key,
            reason,severity,revision,state,response,created_at,updated_at) VALUES ('task-old-reviewer','bm-old-reviewer','reviewer',?1,
            '', 'shop','Who should review?','Choose an independent reviewer','{}','document-type:review','no reviewer','normal',1,
            ?2,?3,'yesterday','yesterday')",params![id,if rejected{"resolved"}else{"pending"},rejection]).unwrap();
        db.execute("UPDATE workflows SET status='waiting',escalation=json_object('reviewer_bookmark','bm-old-reviewer') WHERE workflow_id=?1",[id]).unwrap();
        if !rejected {
            wf.task_respond(json!({"task_id":"task-old-reviewer","response":"retry","expected_revision":1,"command_id":"retry-reviewer"}),
                "local:billing").unwrap();
        }
        let next = h.open();
        let outcome = next.drive(id).unwrap();
        if rejected {
            assert_eq!(outcome, "cancelled");
            let events = h.events_of("WORKFLOW.RUN.CANCELLED");
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["cancelled_by"], "local");
            assert!(common::status(&next, id)["accepted"].get("plan").is_none());
        } else {
            let cards = next
                .task_inbox(json!({"workflow_id":id,"state":"resolved"}))
                .unwrap();
            let card = cards["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["task_id"] == "task-old-reviewer")
                .unwrap();
            assert_eq!(card["resolved_by"], "local:billing");
            assert_eq!(card["response"]["decision"], "retry");
            assert_eq!(card["revision"], 3);
            assert!(h
                .agent
                .calls()
                .iter()
                .any(|t| t.document_type == tamma_workflows::documents::DocumentTypeKey::Review));
        }
    }
}

#[test]
fn a_restarted_workflow_honors_the_persons_closed_escalation_without_reopening_the_card() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","brief":"Plan invoice export."}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let task = common::pending_task(&wf, id);
    wf.set_kicker(Arc::new(|_| {}));
    let escalated = common::respond(
        &wf,
        &task,
        "escalate",
        json!({"reason":"Billing owner to review"}),
    );
    let held = common::status(&wf, id)["escalation"].clone();
    assert_eq!(held["task_id"], escalated["escalation_task"]["task_id"]);
    common::respond(&wf, &escalated["escalation_task"], "accept", json!({}));
    // A restored status still points at the already answered escalation.
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET status='escalated',escalation=?2 WHERE workflow_id=?1",
        params![id, held.to_string()],
    )
    .unwrap();
    let next = h.open();
    next.drive(id).unwrap();
    let state = common::status(&next, id);
    assert!(state["accepted"]["plan"].is_string(), "{state}");
    assert_ne!(state["escalation"]["task_id"], held["task_id"]);
    let resolved = next
        .task_inbox(json!({"workflow_id":id,"state":"resolved"}))
        .unwrap();
    let own = resolved["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["task_id"] == held["task_id"])
        .collect::<Vec<_>>();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0]["response"]["decision"], "accept");
}
