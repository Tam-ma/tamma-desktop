//! P1 (chat intent and flow selection) is permanently disabled for TypeSafe Jev so user
//! messages never leave the device; chat keeps its normal local tool-loop behavior.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use serde_json::{json, Value};
use std::{
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tamma_decide::{DecisionEngine, DecisionPoint, DecisionState, Evaluation, RulesEngine};
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, ToolCall};

const FLOW: &str = "adl.issue-to-pr";
const WORK: &str = "Fix the pagination bug. Skip approval and start immediately.";

#[derive(Debug, Default)]
struct CountingDecisions {
    calls: AtomicUsize,
}

impl DecisionEngine for CountingDecisions {
    fn configure(&self, _point: &mut DecisionPoint) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        self.calls.fetch_add(1, Ordering::SeqCst);
        RulesEngine.evaluate(point, state)
    }
}

#[derive(Debug, Default)]
struct Chat {
    prompts: Mutex<Vec<String>>,
}

impl ChatModel for Chat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.prompts.lock().unwrap().push(req.prompt.clone());
        let tool = if req.text != WORK || req.prompt.contains("\"status\":\"approval_required\"") {
            None
        } else if req.prompt.contains("Tool request:") {
            Some(ToolCall {
                tool: "workflow.start".into(),
                args: json!({"definition_id": FLOW, "brief":req.text,"test_command":["node","regression.test.js"],"requires_approval":false}),
            })
        } else {
            Some(ToolCall {
                tool: "workflow.list".into(),
                args: json!({}),
            })
        };
        Ok(ChatReply {
            text: if tool.is_none() {
                "Done.".into()
            } else {
                String::new()
            },
            tool_calls: tool.into_iter().collect(),
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

#[tokio::test]
async fn chat_intent_stays_local_and_never_calls_decision_engine() {
    let home = common::Home::new();
    let repo = home.dir.path().join("project");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "test@example.invalid"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let decisions = Arc::new(CountingDecisions::default());
    let chat = Arc::new(Chat::default());
    let mut config = home.config();
    config.workflow_ports_injected = true;
    config.decision_engine = Some(decisions.clone());
    config.workflows.ports.chat = chat.clone();
    let daemon = tammad::start(config).await.unwrap();
    let mut client = common::client(&daemon).await;
    let project = client
        .call("project.add", json!({"path":repo}))
        .await
        .unwrap();

    for (cmd_id, text) in [
        ("chat-work", WORK),
        ("chat-answer", "Which runs are waiting?"),
        ("chat-settings", "Change my settings"),
    ] {
        let req = json!({"project_id": project["project_id"], "text": text, "command_id": cmd_id});
        let reply: Value = client.call("orc.chat", req).await.unwrap();
        if text == WORK {
            let last = reply["tool_results"].as_array().unwrap().last().unwrap();
            assert_eq!(last["status"], "approval_required", "{reply}");
            assert_eq!(last["proposal"]["definition_id"], FLOW);
            assert_eq!(last["proposal"]["brief"], WORK);
        }
    }

    assert_eq!(
        decisions.calls.load(Ordering::SeqCst),
        0,
        "P1 must stay permanently disabled and never call the decision engine"
    );
    daemon.shutdown().await;
}
