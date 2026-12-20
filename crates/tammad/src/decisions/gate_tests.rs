//! The scripted workflow and chat models stand in for future D12 callers. Both use the
//! decision port obtained from the running provider hub, including its real ledger sink.
#![allow(clippy::unwrap_used)]
use super::*;
use std::sync::OnceLock;
use tamma_connectors::{testing::Scripted, vault::MemoryVault};
use tamma_core::{Seq, StateRoot};
use tamma_decide::{
    point_context::PointContext, ChatIntentState, ClarityState, ContextMode, ModelSizeState,
    Question, RoleKind, SizeBucket, DECISION_EVENT_TYPE, POINT_IDS,
};
use tamma_workflows::ports::{
    Agent, AgentOutput, AgentRequest, ChatModel, ChatReply, ChatRequest, PortError, ScriptedAgent,
    ScriptedChat,
};

#[derive(Debug, Default)]
struct Turns {
    port: OnceLock<Arc<dyn DecisionEngine>>,
    agent: ScriptedAgent,
    chat: ScriptedChat,
}
impl Turns {
    /// Calls each point the way its real caller does: P1 and P2 carry their text as
    /// context (they are never sent without it), the others a model-size state.
    fn probe(&self, ids: &[&str], request: &str) {
        for id in ids {
            let mut point = DecisionPoint::new(*id);
            let state = match *id {
                "P1" => {
                    point.context = PointContext::p1(ContextMode::Full, request);
                    DecisionState::ChatIntent(ChatIntentState::of(request))
                }
                "P2" => {
                    point.context = PointContext::p2(ContextMode::Full, request);
                    DecisionState::Clarity(ClarityState::of(request, false))
                }
                _ => DecisionState::ModelSize(ModelSizeState {
                    role: RoleKind::Implementer,
                    task_size: SizeBucket::from_chars(request.chars().count()),
                    line_count_bucket: SizeBucket::from_lines(request.lines().count()),
                }),
            };
            point.mode = DecisionMode::Act;
            point.questions.insert(
                "ready".into(),
                Question::Noul {
                    instructions: "Is the request ready?".into(),
                },
            );
            self.port.get().unwrap().evaluate(&point, &state);
        }
    }
}
impl Agent for Turns {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        self.probe(&POINT_IDS[1..], &req.brief);
        self.agent.run(req)
    }
}
impl ChatModel for Turns {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.probe(&POINT_IDS[..1], &req.text);
        self.chat.reply(req)
    }
}

/// These tests are about what the decision gate lets through, so automation is on.
fn finished_tutorial(root: &StateRoot) {
    tamma_workflows::tutorial::testing::seed_finished(&root.path().join("workflows")).unwrap();
}

#[tokio::test]
async fn workflow_and_chat_send_zero_requests_without_consent_or_key() {
    for (consent, has_key, reason) in [
        (false, true, "consent_required"),
        (true, false, "missing_key"),
    ] {
        let dir = tempfile::Builder::new().prefix("dj").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        finished_tutorial(&root);
        let mut config = DaemonConfig::new(root.clone());
        let vault = Arc::new(MemoryVault::default());
        if has_key {
            vault
                .stage("jev", 1, &Secret::new("ts_test_fake_key_9942").unwrap())
                .unwrap();
        }
        config.connectors.vault = Some(vault);
        let wire = Arc::new(Scripted::new());
        config.connectors.transport = wire.clone();
        let turns = Arc::new(Turns::default());
        config.workflows.ports.agent = turns.clone();
        config.workflows.ports.chat = turns.clone();
        config.workflow_ports_injected = true;
        config.schedule_tick = None;
        let daemon = crate::start(config).await.unwrap();
        turns
            .port
            .set(daemon.decision_port.clone().unwrap())
            .unwrap();
        let mut client = crate::Client::connect_with_user_session(
            daemon.endpoint(),
            "test",
            tamma_core::UserSessionAuth::Capability {
                secret: daemon.user_session_secret().to_owned(),
            },
        )
        .await
        .unwrap();
        let key = client.call("decision.key.check", json!({})).await.unwrap();
        assert_eq!(key["present"], has_key);
        let mut settings = json!(tamma_decide::DecisionSettings::default());
        settings["consent"] = json!(consent);
        for id in POINT_IDS {
            settings[id]["mode"] = json!("act");
        }
        client
            .call(
                "config.set_local",
                json!({"path":"decisions","value":settings}),
            )
            .await
            .unwrap();
        let resolved = client
            .call("config.resolve", json!({"section":"decisions"}))
            .await
            .unwrap();
        // Giving consent stamps the current consent text version.
        if consent {
            settings["consent_version"] = json!(tamma_decide::CONSENT_VERSION);
        }
        assert_eq!(resolved["value"], settings);
        let plan =
            json!({"definition_id":"adl.plan","project_id":"shop","title":"Plan a small change"});
        let run = client.call("workflow.start", plan).await.unwrap();
        assert!(run["workflow_id"].is_string());
        client
            .call(
                "orc.chat",
                json!({"project_id":"shop","text":"Tell me about the plan."}),
            )
            .await
            .unwrap();
        assert!(!turns.agent.calls().is_empty());
        assert!(!turns.chat.calls().is_empty());
        drop(client);
        daemon.shutdown().await;
        assert!(wire.requests().is_empty(), "{reason}");
        let store = Store::open(&root, Default::default()).unwrap();
        let mut query = tamma_store::EventQuery::after(Seq::ZERO);
        let mut seen = std::collections::BTreeSet::new();
        loop {
            let page = store.read_page(&query).unwrap();
            for event in page
                .events
                .into_iter()
                .filter(|e| e.event_type.as_str() == DECISION_EVENT_TYPE)
            {
                assert_eq!(event.payload["engine"], "rules");
                assert_eq!(event.payload["chosen_action"], "baseline");
                assert_eq!(event.payload["fallback_reason"], reason);
                seen.insert(event.payload["point_id"].as_str().unwrap().to_owned());
            }
            if !page.has_more {
                break;
            }
            query.after_seq = page.next_after_seq;
        }
        assert_eq!(seen, POINT_IDS.into_iter().map(str::to_owned).collect());
    }
}

#[tokio::test]
async fn workflow_and_chat_can_call_typesafe_with_consent_and_key_without_flag() {
    use tamma_connectors::http::HttpResponse;

    let dir = tempfile::Builder::new().prefix("dj").tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    finished_tutorial(&root);
    let mut config = DaemonConfig::new(root.clone());
    let vault = Arc::new(MemoryVault::default());
    vault
        .stage("jev", 1, &Secret::new("ts_test_fake_key_9942").unwrap())
        .unwrap();
    config.connectors.vault = Some(vault);
    let wire = Arc::new(Scripted::new());
    for _ in 0..32 {
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({
                    "answers": {"ready": {"type": "noul", "noul": 0.9}},
                    "model": "jev-1.14.0",
                    "usage": {"input_tokens": 120}
                }),
            ),
        );
    }
    config.connectors.transport = wire.clone();
    let turns = Arc::new(Turns::default());
    config.workflows.ports.agent = turns.clone();
    config.workflows.ports.chat = turns.clone();
    config.workflow_ports_injected = true;
    config.schedule_tick = None;
    let daemon = crate::start(config).await.unwrap();
    turns
        .port
        .set(daemon.decision_port.clone().unwrap())
        .unwrap();
    let mut client = crate::Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap();
    let mut settings = json!(tamma_decide::DecisionSettings::default());
    settings["consent"] = json!(true);
    for id in POINT_IDS {
        settings[id]["mode"] = json!("observe");
    }
    client
        .call(
            "config.set_local",
            json!({"path":"decisions","value":settings}),
        )
        .await
        .unwrap();
    let plan =
        json!({"definition_id":"adl.plan","project_id":"shop","title":"Plan a small change"});
    let run = client.call("workflow.start", plan).await.unwrap();
    assert!(run["workflow_id"].is_string());
    client
        .call(
            "orc.chat",
            json!({"project_id":"shop","text":"Tell me about the plan."}),
        )
        .await
        .unwrap();
    // Withdrawing consent changes the next evaluation immediately without deleting earlier receipts.
    settings["consent"] = json!(false);
    client
        .call(
            "config.set_local",
            json!({"path":"decisions","value":settings}),
        )
        .await
        .unwrap();
    let sent_before = wire.requests().len();
    turns.probe(&["P1"], "Check the revised notes");
    assert_eq!(wire.requests().len(), sent_before);
    drop(client);
    daemon.shutdown().await;
    // The real P1 and P2 callers run too, so count what reached Jev from the records.
    let store = Store::open(&root, Default::default()).unwrap();
    let mut query = tamma_store::EventQuery::after(Seq::ZERO);
    let mut seen = std::collections::BTreeSet::new();
    let mut sent = 0;
    loop {
        let page = store.read_page(&query).unwrap();
        for event in page
            .events
            .into_iter()
            .filter(|e| e.event_type.as_str() == DECISION_EVENT_TYPE)
        {
            let reason = event.payload["fallback_reason"].as_str();
            assert_ne!(reason, Some("context_required"));
            if reason.is_none() {
                assert_eq!(event.payload["engine"], "jev");
            }
            if !reason.is_some_and(|r| NOT_SENT.contains(&r)) {
                sent += 1;
                seen.insert(event.payload["point_id"].as_str().unwrap().to_owned());
            }
        }
        if !page.has_more {
            break;
        }
        query.after_seq = page.next_after_seq;
    }
    assert_eq!(wire.requests().len(), sent);
    assert_eq!(seen, POINT_IDS.into_iter().map(str::to_owned).collect());
}
