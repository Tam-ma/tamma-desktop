//! The chat's account is out of usage: the reply is the real reason with the reset time (not
//! "the provider did not complete the reply"), and the message carries the quota notice
//! (account ids only). No account is left to move to, so nothing is offered.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use serde_json::json;
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, QUOTA_EXHAUSTED};

#[derive(Debug)]
struct OutOfUsage;

impl ChatModel for OutOfUsage {
    fn reply(&self, _req: &ChatRequest) -> Result<ChatReply, PortError> {
        Err(PortError {
            reason: Some(QUOTA_EXHAUSTED.into()),
            message: "Claude is out of weekly usage until Dec 5 04:59.".into(),
            retryable: false,
            outcome_unknown: false,
            data: Some(json!({
                "workflow_id": "orc-proj", "account_id": "claude-main", "provider": "Claude",
                "window": "weekly", "resets_at_ms": 1_890_000_000_000_i64,
                "message": "Claude is out of weekly usage until Dec 5 04:59.",
                "switch_to": null,
            })),
        })
    }
}

#[test]
fn an_out_of_usage_reply_shows_the_reason_and_offers_no_switch() {
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(OutOfUsage);
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_events = events.clone();
    let wf = open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            sink_events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let out = wf
        .orc_chat(json!({"text": "hello", "project_id": "proj"}), "local:test")
        .unwrap();
    assert_eq!(
        out["reply"], "Claude is out of weekly usage until Dec 5 04:59.",
        "{out}"
    );
    let appended: Vec<serde_json::Value> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "ORC.MESSAGE.APPENDED")
        .map(|e| e.payload.clone())
        .collect();
    let last = appended.last().unwrap();
    assert_eq!(last["failure"], QUOTA_EXHAUSTED);
    assert_eq!(
        last["text"],
        "Claude is out of weekly usage until Dec 5 04:59."
    );
    assert!(last["quota"]["switch_to"].is_null(), "{last}");
    assert_eq!(last["quota"]["account_id"], "claude-main");
    assert_eq!(last["quota"]["workflow_id"], "orc-proj");
}

/// Another model answers because a tool was not started: each round of the answer finds it out
/// again. `rounds` are the texts, all but the last with a tool call.
#[derive(Debug)]
struct NotStarted(std::sync::Mutex<Vec<&'static str>>, &'static str);

impl ChatModel for NotStarted {
    fn reply(&self, _req: &ChatRequest) -> Result<ChatReply, PortError> {
        unreachable!("the chat asks for a reply to a person")
    }

    fn reply_to_person(&self, req: &ChatRequest) -> Result<(ChatReply, Option<String>), PortError> {
        // Within one answer the model does not read it as its own words.
        assert!(
            req.text != "hello" || !req.prompt.contains(NOTICE),
            "{}",
            req.prompt
        );
        let mut rounds = self.0.lock().unwrap();
        let text = rounds.remove(0);
        let tool_calls = if rounds.is_empty() {
            vec![]
        } else {
            vec![tamma_workflows::ports::ToolCall {
                tool: self.1.into(),
                args: json!({}),
            }]
        };
        let reply = ChatReply {
            models: Default::default(),
            text: text.into(),
            tool_calls,
            provider_instance_id: Some("second".into()),
            output_tokens: 1,
        };
        Ok((reply, Some(NOTICE.into())))
    }
}

const NOTICE: &str =
    "Tamma did not start Codex: your Codex hooks.json has a hook. Continuing on Claude.";

/// The person reads it once in an answer, before its first words, and again in the next answer.
#[test]
fn an_answer_says_once_why_a_tool_was_not_started() {
    for (rounds, shown) in [
        (vec!["Hello."], vec!["N\n\nHello."]),
        (vec!["Looking.", "Done."], vec!["N\n\nLooking.", "Done."]),
        (vec!["", "Done."], vec!["N\n\nDone."]),
        (vec![""], vec!["N"]),
    ] {
        let h = Harness::new();
        let mut cfg = h.config();
        let model = Arc::new(NotStarted(std::sync::Mutex::new(Vec::new()), "task.inbox"));
        cfg.ports.chat = model.clone();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = seen.clone();
        let wf = open_after_tutorial(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                if e.event_type == "ORC.MESSAGE.APPENDED" && e.payload["author"] == "orc" {
                    let text = e.payload["text"].as_str().unwrap_or_default();
                    kept.lock().unwrap().push(text.replace(NOTICE, "N"));
                }
                Ok(())
            }),
        )
        .unwrap();
        for text in ["hello", "and again"] {
            *model.0.lock().unwrap() = rounds.clone();
            wf.orc_chat(json!({"text": text, "project_id": "proj"}), "local:test")
                .unwrap();
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()), shown);
        }
    }
}
