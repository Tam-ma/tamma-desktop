use super::*;
use tamma_workflows::tasks::TaskResponse;

#[tokio::test]
async fn the_acceptance_bookmark_records_each_permitted_answer() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value": 40})).await;

    for answer in [
        TaskResponse::Accept,
        TaskResponse::RequestRevision,
        TaskResponse::Reject,
        TaskResponse::Escalate,
        TaskResponse::Retry,
    ] {
        let name = answer.as_str();
        let run = call(
            &mut c,
            "workflow.start",
            json!({
                "definition_id": "adl.plan", "project_id": format!("invoice-{name}"), "wait": true
            }),
        )
        .await;
        let id = run["workflow_id"].as_str().unwrap();
        let gate = first_task(&mut c, id).await;
        assert_eq!(gate["kind"], "acceptance");
        let mut params = json!({
            "response": answer, "command_id": format!("review-{name}"),
            "task_id": gate["task_id"], "expected_revision": gate["revision"],
        });
        let note = format!("Review note for {name}");
        match answer {
            TaskResponse::Reject | TaskResponse::Escalate => params["reason"] = json!(note),
            TaskResponse::RequestRevision => params["feedback"] = json!(note),
            TaskResponse::Accept | TaskResponse::Retry => {}
        }
        let response = c.call("task.respond", params).await;
        let all = call(&mut c, "workflow.bookmarks", json!({"workflow_id":id})).await;
        let bookmark = all["bookmarks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["bookmark_id"] == gate["bookmark_id"])
            .unwrap();
        if answer == TaskResponse::Retry {
            assert_eq!(
                response.unwrap_err().rpc().unwrap().kind(),
                Some(tamma_core::ErrorCode::InvalidParams)
            );
            assert!(bookmark["closed_at"].is_null());
            assert!(bookmark["response"].is_null());
            continue;
        }
        response.unwrap();
        assert!(bookmark["closed_at"].is_string());
        assert_eq!(bookmark["response"]["decision"], name);
        match answer {
            TaskResponse::Reject | TaskResponse::Escalate => {
                assert_eq!(bookmark["response"]["reason"], note)
            }
            TaskResponse::RequestRevision => assert_eq!(bookmark["response"]["feedback"], note),
            TaskResponse::Accept | TaskResponse::Retry => {}
        }
    }
    daemon.shutdown().await;
}
