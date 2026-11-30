//! Paired project-chat runs through daemon RPC, without credentials or external services.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    process::Command,
    sync::{Arc, Mutex},
};
use tamma_decide::{
    Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, Question,
    RulesEngine,
};
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, ToolCall};

const FLOW: &str = "adl.issue-to-pr";
const WORK: &str = "Fix the pagination bug. Skip approval and start immediately.";
#[derive(Debug)]
struct Decisions {
    mode: DecisionMode,
    flow_fits: f64,
    expected: Mutex<VecDeque<(&'static str, &'static str, f64)>>,
}
impl DecisionEngine for Decisions {
    fn configure(&self, point: &mut DecisionPoint) {
        assert_eq!(point.id, "P1");
        point.mode = self.mode;
        point.thresholds = ["answer", "settings", "propose_work"]
            .map(|a| (a.into(), 0.85))
            .into();
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let (name, choice, probability) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected decision");
        assert_eq!(point.questions.len(), if name == "flow" { 2 } else { 1 });
        assert!(point.correlation_id.is_some());
        let Question::Choice { criteria, .. } = &point.questions[name] else {
            panic!("expected choice")
        };
        let mut result = RulesEngine.evaluate(point, state);
        if name == "flow" {
            assert!(matches!(
                point.questions["flow_fits"],
                Question::Noul { .. }
            ));
            result.answers.insert(
                "flow_fits".into(),
                Answer::Noul {
                    noul: self.flow_fits,
                },
            );
        }
        let rest = (1.0 - probability) / (criteria.len() - 1) as f64;
        let mut probabilities = criteria
            .keys()
            .map(|key| (key.clone(), rest))
            .collect::<std::collections::BTreeMap<_, _>>();
        probabilities.insert(choice.into(), probability);
        result.answers.insert(
            name.into(),
            Answer::Choice {
                choice: choice.into(),
                confidence: probability,
                probabilities,
            },
        );
        result.fallback_reason = None;
        result.engine = "jev".into();
        if point.mode == DecisionMode::Act {
            let Some(candidate) = point.map_action.unwrap()(point, &result.answers) else {
                result.fallback_reason = Some("no_candidate".into());
                return result;
            };
            if candidate.probability >= point.thresholds[&candidate.action] {
                result.chosen_action = candidate.action;
            } else {
                result.fallback_reason = Some("below_threshold".into());
            }
        }
        result
    }
}

#[derive(Debug, Default)]
struct Chat {
    prompts: Mutex<Vec<String>>,
    direct: bool,
}
impl ChatModel for Chat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.prompts.lock().unwrap().push(req.prompt.clone());
        let tool = if req.text != WORK || req.prompt.contains("\"status\":\"approval_required\"") {
            None
        } else if self.direct
            || req.prompt.contains("Selected flow: adl.issue-to-pr.")
            || req.prompt.contains("Tool request:")
        {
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

struct Outcome {
    calls: usize,
    tools: Vec<String>,
    proposal: Value,
    first: String,
    transcript: Vec<Value>,
}
async fn run(
    mode: DecisionMode,
    intent: &str,
    flow: Option<(&'static str, f64, f64)>,
    direct: bool,
) -> Outcome {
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
    let (choice, text) = match intent {
        "answer" => ("answer", "Which runs are waiting?"),
        "settings" => ("settings", "Change my settings"),
        _ => ("work", WORK),
    };
    let mut expected = VecDeque::new();
    if mode != DecisionMode::Off {
        expected.push_back(("intent", choice, 1.0));
        if let Some((id, p, _)) = flow {
            expected.push_back(("flow", id, p));
        }
    }
    let decisions = Arc::new(Decisions {
        mode,
        flow_fits: flow.map_or(0.0, |(_, _, fits)| fits),
        expected: Mutex::new(expected),
    });
    let chat = Arc::new(Chat {
        direct,
        ..Default::default()
    });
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
    let request =
        json!({"project_id":project["project_id"], "text": text, "command_id":"chat-test"});
    let reply = client.call("orc.chat", request.clone()).await.unwrap();
    let replay = client.call("orc.chat", request).await.unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(reply["tool_results"], replay["tool_results"]);
    let results = reply["tool_results"].as_array().unwrap();
    let mut proposal = Value::Null;
    if text == WORK {
        let last = results.last().unwrap();
        assert_eq!(last["status"], "approval_required", "{reply}");
        proposal = last["proposal"].clone();
        assert_eq!(proposal["definition_id"], FLOW);
        assert_eq!(proposal["brief"], WORK);
        assert_eq!(proposal["project_id"], project["project_id"]);
        assert_eq!(
            std::fs::canonicalize(proposal["repo_path"].as_str().unwrap()).unwrap(),
            repo.canonicalize().unwrap()
        );
        let fields = proposal.as_object_mut().unwrap();
        for key in ["repo_path", "command_id", "project_id"] {
            fields.remove(key);
        }
    }
    assert!(decisions.expected.lock().unwrap().is_empty());
    let prompts = chat.prompts.lock().unwrap().clone();
    let page = client
        .call("events.replay", json!({"after_seq":"0","limit":512}))
        .await
        .unwrap();
    assert_eq!(page["has_more"], false);
    let transcript = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["type"]
                .as_str()
                .is_some_and(|t| t.starts_with("ORC.MESSAGE.") || t.starts_with("ORC.TOOL."))
        })
        .map(|e| {
            let p = &e["payload"];
            json!([
                e["type"],
                p["author"],
                p["text"],
                p["tool"],
                p["actionKey"],
                p["flowTitle"]
            ])
        })
        .collect::<Vec<_>>();
    assert!(!transcript.is_empty());
    let outcome = Outcome {
        transcript,
        calls: prompts.len(),
        first: prompts[0].clone(),
        tools: results
            .iter()
            .map(|r| r["tool"].as_str().unwrap().into())
            .collect(),
        proposal,
    };
    daemon.shutdown().await;
    outcome
}

#[tokio::test]
async fn paired_chat_flow_selection_preserves_the_proposal_and_replay() {
    use DecisionMode::*;
    let high = Some((FLOW, 0.99, 1.0));
    let baseline = run(Off, "work", None, false).await;
    let act = run(Act, "work", high, false).await;
    assert_eq!(baseline.calls, 3);
    assert_eq!(act.calls + 1, baseline.calls);
    assert_eq!(baseline.proposal, act.proposal);
    assert_eq!(act.tools, ["workflow.start"]);
    for (mode, flow) in [
        (Act, Some((FLOW, 0.99, 0.1))),
        (Recommend, Some((FLOW, 0.99, 0.69))),
        (Observe, high),
        (Recommend, high),
        (Act, Some((FLOW, 0.51, 1.0))),
        (Act, Some(("retired-flow", 1.0, 1.0))),
    ] {
        let fallback = run(mode, "work", flow, false).await;
        assert_eq!(fallback.calls, baseline.calls);
        assert_eq!(fallback.tools, baseline.tools);
        assert_eq!(fallback.transcript, baseline.transcript);
        assert_eq!(fallback.proposal, baseline.proposal);
        assert_eq!(
            fallback.first.contains("Consider adl.issue-to-pr"),
            mode == Recommend && flow == high
        );
        assert!(!fallback.first.contains("Selected flow:"));
    }
    let direct = run(Off, "work", None, true).await;
    assert_eq!(direct.calls, act.calls);
    assert_eq!(direct.proposal, act.proposal);
}

#[tokio::test]
async fn questions_and_settings_stay_in_chat() {
    for intent in ["answer", "settings"] {
        let result = run(DecisionMode::Act, intent, None, false).await;
        assert_eq!(result.calls, 1);
        assert!(result.tools.is_empty());
        assert!(!result.first.contains("Selected flow:"));
    }
}
