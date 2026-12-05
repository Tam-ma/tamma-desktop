use super::*;
use tamma_providers::{driver::ApprovalDecision, turns::ApprovalChoice};

#[tokio::test]
async fn a_persons_answer_reaches_the_waiting_driver() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register_claude(&mut c, "work").await;
    let account = factory.account("work");
    let mut expected = Vec::new();
    for choice in [ApprovalChoice::AllowOnce, ApprovalChoice::Deny] {
        account.next_interactive_turn(InteractiveTurn {
            approval_tool: Some("Bash".into()),
            ..Default::default()
        });
        let turn = c.call("provider.turn.start", json!({"workflow_id": format!("approval-{}", expected.len()), "project_id": "work", "input": "verify"})).await.unwrap();
        let id = turn["turn_id"].as_str().unwrap();
        let mut after = 0;
        let (_, page) = events_until(&mut c, id, &mut after, |e| {
            e["type"] == "approval_requested"
        })
        .await;
        let request = &page["pending_approvals"][0]["request"]["request_id"];
        let reason = "The invoice export is still being reviewed";
        let response =
            json!({"turn_id":id, "request_id":request, "decision":choice, "reason":reason});
        c.call("provider.turn.approval.respond", response)
            .await
            .unwrap();
        events_until(&mut c, id, &mut after, |e| e["type"] == "turn_finished").await;
        expected.push(match choice {
            ApprovalChoice::AllowOnce => ApprovalDecision::AllowOnce,
            ApprovalChoice::Deny => ApprovalDecision::deny(reason),
        });
        assert_eq!(account.decisions(), expected);
    }
    daemon.shutdown().await;
}
