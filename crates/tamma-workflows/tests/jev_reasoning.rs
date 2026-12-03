//! `jev.decide`: Jev as the orchestrator's reasoning step. Off by default per project; when on,
//! only abstract requests reach Jev, and a Jev failure is a typed result the turn carries on past.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{open_after_tutorial, Harness};
use serde_json::{json, Value};
use tamma_decide::{
    DecisionEngine, DecisionPoint, DecisionState, Evaluation, ReasoningAnswer, ReasoningError,
    ReasoningRequest, RulesEngine, UsageScope,
};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::{WorkflowEvent, Workflows};

/// Stands in for the daemon's Fast decisions service.
#[derive(Debug, Default)]
struct FakeJev {
    asked: Mutex<Vec<(ReasoningRequest, UsageScope)>>,
    no_key: bool,
}

impl DecisionEngine for FakeJev {
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        RulesEngine.evaluate(point, state)
    }
    fn reason(
        &self,
        request: &ReasoningRequest,
        usage: &UsageScope,
    ) -> Result<ReasoningAnswer, ReasoningError> {
        if self.no_key {
            return Err(ReasoningError::NoKey);
        }
        self.asked
            .lock()
            .unwrap()
            .push((request.clone(), usage.clone()));
        Ok(ReasoningAnswer {
            yes: Some(0.9),
            choice: None,
            confidence: None,
            probabilities: Default::default(),
        })
    }
}

fn open(h: &Harness, jev: Arc<FakeJev>, enabled: bool) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.decisions = jev;
    let events = h.events.clone();
    let wf = open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.set_project_config(Arc::new(move |_| Ok(json!({ "jev_reasoning": enabled }))));
    wf
}

/// One orc turn in which the model calls `jev.decide` with `args`, then answers.
fn ask(h: &Harness, repo: &std::path::Path, wf: &Workflows, args: Value) -> Value {
    ask_in(
        h,
        repo,
        wf,
        args,
        json!({"project_id": "shop", "text": "Keep going."}),
    )
}

fn ask_in(h: &Harness, repo: &std::path::Path, wf: &Workflows, args: Value, chat: Value) -> Value {
    h.chat.push(ChatReply {
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "jev.decide".into(),
            args,
        }],
        provider_instance_id: None,
        output_tokens: 1,
    });
    h.chat.push(ChatReply {
        text: "Done.".into(),
        tool_calls: vec![],
        provider_instance_id: None,
        output_tokens: 1,
    });
    let root = ("shop".to_owned(), repo.to_string_lossy().into_owned());
    let reply = wf.orc_project_chat(chat, "local:test", Some(root)).unwrap();
    assert_eq!(reply["reply"], "Done.", "the turn carries on: {reply}");
    reply["tool_results"][0].clone()
}

fn last_prompt(h: &Harness) -> String {
    h.chat.calls().last().unwrap().prompt.clone()
}

#[test]
fn off_by_default_the_tool_is_absent_and_refused() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), false);
    let r = ask(&h, &repo, &wf, json!({"question": "Retry a flaky step?"}));
    assert_eq!(r["status"], "denied");
    assert_eq!(r["error"], "jev.disabled");
    assert!(!h.chat.calls()[0].prompt.contains("jev.decide"));
    // No per-turn run key is minted for projects without Jev reasoning.
    assert!(h.chat.calls().iter().all(|c| c.run_id.is_none()));
    assert!(jev.asked.lock().unwrap().is_empty());
}

#[test]
fn concrete_requests_never_reach_jev_and_abstract_ones_are_answered() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), true);

    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I rewrite /home/sam/shop/src/cart.rs?"}),
    );
    assert_eq!(r["status"], "failed");
    assert_eq!(r["error"], "jev.not_abstract");
    let fake_secret = format!("{}-ant-{}", "sk", "fake0".repeat(8));
    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Is this key usable?", "context": fake_secret}),
    );
    assert_eq!(r["error"], "jev.not_abstract");
    assert!(jev.asked.lock().unwrap().is_empty(), "nothing was sent");
    // Neither the refused text nor the secret reached events.
    let events = format!("{:?}", h.events.lock().unwrap());
    assert!(!events.contains("cart.rs") && !events.contains(&fake_secret));

    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "A step failed twice with the same error. Retry once more?"}),
    );
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["result"]["yes"], 0.9);
    assert!(last_prompt(&h).contains("jev.decide"));
    let asked = jev.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.project_id.as_deref(), Some("shop"));
    // The `jev` row and the orchestrator's own rows share this turn's run key.
    let run = asked[0].1.run_id.clone().unwrap();
    assert!(run.starts_with("orc-turn-"), "{run}");
    assert_eq!(
        h.chat.calls().last().unwrap().run_id.as_deref(),
        Some(run.as_str())
    );
}

#[test]
fn a_benchmark_run_id_spans_turns_for_both_usage_rows() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), true);
    let chat = |n: u32| json!({"project_id": "shop", "text": format!("Step {n}."), "run_id": "bench-4-run-1"});
    for n in 0..2 {
        let r = ask_in(
            &h,
            &repo,
            &wf,
            json!({"question": "Retry once more?"}),
            chat(n),
        );
        assert_eq!(r["status"], "completed", "{r}");
    }
    let asked = jev.asked.lock().unwrap();
    assert!(asked
        .iter()
        .all(|(_, u)| u.run_id.as_deref() == Some("bench-4-run-1")));
    assert!(h
        .chat
        .calls()
        .iter()
        .all(|c| c.run_id.as_deref() == Some("bench-4-run-1")));
    // A run id must be a stable identifier.
    let bad = wf.orc_project_chat(
        json!({"project_id": "shop", "text": "Go.", "run_id": "../x y"}),
        "local:test",
        None,
    );
    assert!(bad.is_err());
}

#[test]
fn missing_key_is_a_typed_error_and_the_turn_carries_on() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev {
        no_key: true,
        ..FakeJev::default()
    });
    let wf = open(&h, jev, true);
    let r = ask(&h, &repo, &wf, json!({"question": "Retry a flaky step?"}));
    assert_eq!(r["status"], "failed");
    assert_eq!(r["error"], "jev.no_key");
    assert!(last_prompt(&h).contains("Continue without Jev"));
}
