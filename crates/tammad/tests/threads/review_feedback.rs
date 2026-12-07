use super::*;

#[tokio::test]
async fn a_rejected_threads_revision_reaches_the_selected_provider() {
    review_and_switch(false).await;
}

#[tokio::test]
async fn the_provider_switch_tool_sends_review_feedback_to_the_new_account() {
    review_and_switch(true).await;
}

async fn review_and_switch(from_tool: bool) {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    for (id, driver, model) in [
        ("first", "claude", "claude-opus-5-5"),
        ("second", "codex", "gpt-6.2-astra"),
    ] {
        call(
            &mut c,
            "provider.account.register",
            json!({"instance_id":id,"driver":driver,"account":id,"models":[model]}),
        )
        .await;
    }
    common::rank_every_role(
        &mut c,
        &[("first", "claude-opus-5-5"), ("second", "gpt-6.2-astra")],
    )
    .await;
    let parent = call(
        &mut c,
        "thread.create",
        json!({"title":"Review the export"}),
    )
    .await;
    let delegated = call(&mut c,"thread.delegate",json!({"parent_thread_id":parent["thread_id"],"role":"planner","task":"Plan the invoice export","requires_approval":true})).await;
    let id = delegated["thread"]["thread_id"].as_str().unwrap();
    call(&mut c, "thread.drive", json!({"thread_id":id})).await;
    let pending = thread(&mut c, id).await;
    assert_eq!(pending["approvals"][0]["state"], "pending");
    let feedback = "Revise the CSV header to include invoice currency";
    call(&mut c,"thread.respond",json!({"approval_id":pending["approvals"][0]["approval_id"],"decision":"reject","response":feedback})).await;
    let revised = thread(&mut c, id).await;
    assert_eq!(revised["approvals"][0]["state"], "rejected");
    if from_tool {
        let args = json!({"target_kind":"thread", "thread_id":id,
            "account_id":"second", "model":"gpt-6.2-astra", "confirmed": true});
        let switched = call(&mut c, "orc.tool.provider.switch", args).await;
        assert_eq!(switched["status"], "completed", "{switched}");
        let models = call(
            &mut c,
            "orc.tool.providers.models",
            json!({"account_id":"second","refresh":false}),
        )
        .await;
        assert!(models["result"]["accounts"][0]["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model == "gpt-6.2-astra"));
        let limits = call(&mut c, "orc.tool.providers.limits", json!({})).await;
        assert!(limits["result"]["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|account| account["accountId"] == "second"));
    } else {
        call(
            &mut c,
            "thread.switch_provider",
            json!({"thread_id":id,"instance_id":"second","model":"gpt-6.2-astra"}),
        )
        .await;
    }
    call(&mut c, "thread.drive", json!({"thread_id":id})).await;
    let requests = fx.factory.account("second").requests();
    assert!(
        requests.iter().any(|r| r.input.contains(feedback)),
        "the selected provider receives the reviewer's revision request"
    );
    daemon.shutdown().await;
}
