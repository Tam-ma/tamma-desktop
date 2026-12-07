//! Validation failures leave no schedule, work item, or approval behind.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use tamma_core::ErrorCode;
use tamma_workflows::tools::ToolCaller;

#[test]
fn a_schedule_id_can_be_minted_after_each_invalid_cron_component_is_corrected() {
    let h = Harness::new();
    let wf = h.open();
    for (expr, tz) in [
        ("*/many * * * *", "UTC"),
        ("a-4 * * * *", "UTC"),
        ("1-z * * * *", "UTC"),
        ("noon * * * *", "UTC"),
        ("0 8 * * *", "+xx:00"),
        ("0 8 * * *", "+88:00"),
    ] {
        let err = wf
            .schedule_create(
                json!({"command_id":"create-invoices","definition_id":"adl.plan",
            "trigger":{"kind":"cron","expr":expr,"tz":tz}}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams, "{expr} {tz}");
    }
    assert!(wf.schedule_list(json!({})).unwrap()["schedules"]
        .as_array()
        .unwrap()
        .is_empty());
    let req = json!({"command_id":"create-invoices","definition_id":"adl.plan","trigger":{"kind":"cron","expr":"0 8 * * *","tz":"+01:00"}});
    let first = wf.schedule_create(req.clone(), "local:test").unwrap();
    let replay = h.open().schedule_create(req, "local:test").unwrap();
    let id = first["schedule"]["schedule_id"].as_str().unwrap();
    assert!(id.starts_with("sch-"));
    assert_eq!(replay["schedule"]["schedule_id"], id);
    let list = h.open().schedule_list(json!({})).unwrap();
    let scheduled = list["schedules"].as_array().unwrap();
    assert_eq!(scheduled.len(), 1);
    assert!(scheduled[0]["next_run"]
        .as_str()
        .unwrap()
        .contains("07:00:00"));
    assert_eq!(
        wf.schedule_pause(json!({"schedule_id":"removed"}), "local:test")
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[test]
fn commands_with_an_incomplete_target_leave_the_inbox_and_run_list_empty() {
    let h = Harness::new();
    let wf = h.open();
    let who = ToolCaller::Tamma {
        project_id: "shop".into(),
        orc_id: "test".into(),
    };
    for (err, message) in [
        (wf.repo_hygiene_status(json!({})).unwrap_err(), "project_id"),
        (
            wf.repo_hygiene_proposal(json!({})).unwrap_err(),
            "workflow_id",
        ),
        (wf.repo_hygiene_keep(json!({})).unwrap_err(), "workflow_id"),
        (
            wf.repo_hygiene_keep(json!({"workflow_id":"removed"}))
                .unwrap_err(),
            "path",
        ),
        (
            wf.accept_visual_findings(json!({"workflow_id":" "}), "local:test")
                .unwrap_err(),
            "workflow_id",
        ),
        (
            wf.builtin_tool_preview("shop", "invoice.unknown")
                .unwrap_err(),
            "unknown tool",
        ),
        (
            wf.builtin_tool_call(&who, "invoice.unknown", json!({}))
                .unwrap_err(),
            "unknown tool",
        ),
    ] {
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(err.message.contains(message), "{err}");
    }
    assert_eq!(
        wf.devruns_get(json!({"run_id":"coding-missing"}))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        wf.requirements_get(json!({"run_id":"req-missing"}))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    let reopened = h.open();
    assert_eq!(reopened.task_inbox(json!({})).unwrap()["tasks"], json!([]));
    assert_eq!(
        reopened.workflow_list(json!({})).unwrap()["workflows"],
        json!([])
    );
}
