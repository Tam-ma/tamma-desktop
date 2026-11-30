//! Exercise the native operation boundary and socket client against a temporary daemon.
use super::*;
use crate::daemon_client::{discover_endpoint, DaemonClient};
use std::time::Duration;
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};

async fn invoke(client: &DaemonClient, op: Value) -> Value {
    let op = serde_json::from_value(op).unwrap();
    let (method, params) = prepare(&op, native_consent::read_current).unwrap();
    client.call(method, params).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn composer_reaches_model_and_running_driver_receives_answers_and_input() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(home.path()).unwrap();
    let mut config = tammad::DaemonConfig::new(root);
    let factory = ScriptedFactory::new();
    config.providers.factory = factory.clone();
    config.inject_tamma_mcp = false;
    let daemon = tammad::start(config).await.unwrap();
    let endpoint = discover_endpoint(home.path()).unwrap();
    let (client, _notifications) =
        DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(5))
            .await
            .unwrap();
    let unavailable = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"First message"}),
    )
    .await;
    assert!(unavailable["reply"]
        .as_str()
        .unwrap()
        .contains("No AI provider is ready"));
    invoke(&client, json!({"op":"provider_account_register","instance_id":"work","driver":"claude","models":["claude-opus-5-5"]})).await;
    let driver = factory.account("work");
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Model reply".into(),
        approval_tool: Some("Bash".into()),
        wait_for_steer: true,
        text_after: " done".into(),
    });
    let chat = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"Plan it"}),
    );
    let interact = async {
        loop {
            let list = invoke(&client, json!({"op":"provider_turn_list"})).await;
            if let Some(turn) = list["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["pending_approvals"] == 1)
            {
                assert_eq!(turn["workflow_id"], "orc-work");
                let id = &turn["turn_id"];
                let page = invoke(&client, json!({"op":"provider_turn_events","turn_id":id})).await;
                let request = &page["pending_approvals"][0]["request"]["request_id"];
                invoke(&client, json!({"op":"provider_approval_respond","turn_id":id,"request_id":request,"decision":"allow_once"})).await;
                invoke(
                    &client,
                    json!({"op":"provider_turn_steer","turn_id":id,"input":"Use cents"}),
                )
                .await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (reply, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(chat, interact)
    })
    .await
    .unwrap();
    assert!(reply["reply"].as_str().unwrap().contains("Model reply"));
    assert!(driver.decisions()[0].is_allow());
    assert_eq!(driver.steers(), ["Use cents"]);
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Looking at the request".into(),
        approval_tool: None,
        wait_for_steer: true,
        text_after: "unreachable".into(),
    });
    let chat = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"Check progress"}),
    );
    let stop = async {
        loop {
            let list = invoke(&client, json!({"op":"provider_turn_list"})).await;
            if let Some(turn) = list["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["workflow_id"] == "orc-work" && t["status"] == "running")
            {
                let id = &turn["turn_id"];
                let page = invoke(&client, json!({"op":"provider_turn_events","turn_id":id})).await;
                if page["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["event"]["text"] == "Looking at the request")
                {
                    assert_eq!(
                        invoke(&client, json!({"op":"provider_turn_cancel","turn_id":id})).await
                            ["cancelled"],
                        true
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let (stopped, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(chat, stop) })
            .await
            .unwrap();
    assert!(stopped["tool_results"].as_array().unwrap().is_empty());
    assert!(!stopped["reply"].as_str().unwrap().contains("unreachable"));
    let parent = client
        .call("thread.create", json!({"title":"Team","project_id":"work"}))
        .await
        .unwrap();
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Working".into(),
        approval_tool: Some("Bash".into()),
        wait_for_steer: true,
        text_after: "done".into(),
    });
    let child = client
        .call(
            "thread.delegate",
            json!({"parent_thread_id":parent["thread_id"],"role":"planner","task":"Plan"}),
        )
        .await
        .unwrap();
    let child_id = &child["thread"]["thread_id"];
    let child_turn = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = invoke(&client, json!({"op":"provider_turn_list"})).await;
            if let Some(t) = list["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| &t["sub_thread_id"] == child_id && t["pending_approvals"] == 1)
            {
                break t["turn_id"].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let sent = invoke(
        &client,
        json!({"op":"thread_send","thread_id":child_id,"text":"Include tax"}),
    )
    .await;
    assert_eq!(sent["delivery"], "mid_turn");
    let mirror = invoke(&client, json!({"op":"orc_steer_mirror","project_id":"work","sub_thread_id":child_id,"source_message_id":sent["message_id"],"text":"Include tax"})).await;
    assert_eq!(mirror["mirrored"], true);
    let page = invoke(
        &client,
        json!({"op":"provider_turn_events","turn_id":child_turn}),
    )
    .await;
    invoke(&client, json!({"op":"provider_approval_respond","turn_id":child_turn,"request_id":page["pending_approvals"][0]["request"]["request_id"],"decision":"allow_once"})).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !driver.steers().iter().any(|s| s.contains("Include tax")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let events = client.replay(0, 512).await.unwrap().events;
    for (kind, text) in [
        ("ORC.MESSAGE.SUBMITTED", "Plan it"),
        ("ORC.MESSAGE.APPENDED", "Model reply"),
        ("SUBTHREAD.STEER.SUBMITTED", "Include tax"),
    ] {
        assert!(
            events.iter().any(|e| e["type"] == kind
                && e["payload"]["text"]
                    .as_str()
                    .is_some_and(|s| s.contains(text))),
            "missing {kind}"
        );
    }
    daemon.shutdown().await;
}
