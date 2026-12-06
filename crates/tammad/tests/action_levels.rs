#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{client, Home};
use serde_json::json;
use tamma_decide::matrix::shipped_matrix;

#[tokio::test]
async fn settings_and_policy_agree_at_the_threshold_for_every_shipped_action() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    let settings = c.call("governance.dial.get", json!({})).await.unwrap();
    let levels = settings["levels"].as_array().unwrap();
    let matrix = shipped_matrix();
    assert_eq!(levels.len(), matrix.actions.len());
    for action in &matrix.actions {
        let row = levels.iter().find(|r| r["id"] == action.id).unwrap();
        assert_eq!(row["shippedLevel"], action.level, "{}", action.id);
        assert_eq!(row["locked"], action.locked, "{}", action.id);
        let threshold = row["level"].as_u64().unwrap();
        for dial in [threshold.saturating_sub(1), threshold]
            .into_iter()
            .filter(|n| *n <= 100)
        {
            let check = c
                .call(
                    "governance.policy.check",
                    json!({"action_key":action.id,"dial":dial}),
                )
                .await
                .unwrap();
            assert_eq!(check["min_autonomy"], threshold, "{}", action.id);
            assert_eq!(
                check["decision"],
                if dial >= threshold {
                    "automated"
                } else {
                    "human"
                },
                "{} at {dial}",
                action.id
            );
        }
    }
    d.shutdown().await;
}

#[tokio::test]
async fn every_builtin_tool_advertises_the_policy_the_daemon_applies() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    for dial in [0, 100] {
        c.call("governance.dial.set", json!({"value":dial}))
            .await
            .unwrap();
        let listing = c.call("orc.tools", json!({})).await.unwrap();
        let tools = listing["tools"].as_array().unwrap();
        for tool in tamma_workflows::tools::BUILTIN_TOOLS {
            let advertised = tools.iter().find(|r| r["name"] == tool.name).unwrap();
            assert_eq!(advertised["action_key"], tool.action_id);
            let policy = c
                .call(
                    "governance.policy.check",
                    json!({"action_key":tool.action_id}),
                )
                .await
                .unwrap();
            assert_eq!(
                advertised["decision"], policy["decision"],
                "{} at {dial}",
                tool.name
            );
        }
    }
    d.shutdown().await;
}

#[tokio::test]
async fn every_advertised_tool_rejects_unknown_arguments_before_acting() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for tool in tamma_workflows::tools::BUILTIN_TOOLS {
        let method = format!("orc.tool.{}", tool.name);
        let err = c
            .call(&method, json!({"unexpected_argument": true}))
            .await
            .unwrap_err();
        let rpc = err.rpc().unwrap();
        assert_eq!(
            rpc.kind(),
            Some(tamma_core::ErrorCode::InvalidParams),
            "{method}"
        );
        assert!(
            rpc.message.contains("unexpected_argument"),
            "{method}: {rpc}"
        );
    }
    daemon.shutdown().await;
}

/// `chat.ask` only posts the Orchestrator's question in the project chat, so it has no matrix
/// level: it is handled inside an Orchestrator turn (like `jev.decide`) and is reachable from
/// nowhere else. It is no builtin, not advertised, not in the matrix, and its `orc.tool.`
/// method is refused as an unknown tool for agents, paired computers and any other caller.
#[tokio::test]
async fn chat_ask_is_reachable_only_from_an_orchestrator_turn() {
    assert!(tamma_workflows::tools::builtin_tool("chat.ask").is_none());
    assert!(shipped_matrix()
        .actions
        .iter()
        .all(|a| !a.id.contains("chat.ask")));
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    let listing = c.call("orc.tools", json!({})).await.unwrap();
    assert!(
        listing["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"] != "chat.ask"),
        "{listing}"
    );
    let err = c
        .call(
            "orc.tool.chat.ask",
            json!({"question": "Which test command?", "project_id": "proj"}),
        )
        .await
        .unwrap_err();
    let rpc = err.rpc().unwrap();
    assert_eq!(
        rpc.kind(),
        Some(tamma_core::ErrorCode::InvalidParams),
        "{rpc}"
    );
    assert!(rpc.message.contains("unknown tool `chat.ask`"), "{rpc}");
    d.shutdown().await;
}
