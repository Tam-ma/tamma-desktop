//! Exercise workflow-facing provider ports with the local scripted driver.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::Harness;
use serde_json::json;
use stages::RequirementsModel;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tamma_providers::{
    drivers::ScriptedFactory, turns::ActiveTurnRegistry, AmbientEnv, HubConfig, ProviderHub,
};
use tamma_workflows::devruns::stages::DevAgent;
use tamma_workflows::ports::{Agent, HubAgent, HubRequirements};
use tamma_workflows::requirements::{policy, stages, ReceiptStatus, Verdict};

#[test]
fn a_ranked_requirements_turn_is_live_only_for_its_workflow_and_yields_the_assessment_receipt() {
    let h = Harness::new();
    let factory = ScriptedFactory::new();
    let mut cfg = HubConfig::new(h.base.join("providers"));
    cfg.factory = factory.clone();
    cfg.clock = h.clock.clone();
    cfg.ambient = AmbientEnv::Fixed(vec![]);
    let (refreshed, catalog_ready) = mpsc::channel();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(move |event| {
                if event.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED
                    && event.payload["provider_instance_id"] == "fixture"
                {
                    let _ = refreshed.send(());
                }
            }),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let agent = HubAgent::new(hub.clone(), turns.clone());
    assert!(agent.ready("shop", &["planner"]).is_err());
    hub.register(
        serde_json::from_value(json!({"instance_id":"fixture","driver":"codex","models":["m"]}))
            .unwrap(),
    )
    .unwrap();
    // Registration's background discovery shares the scripted driver's one-shot call hook.
    catalog_ready
        .recv_timeout(Duration::from_secs(30))
        .expect("fixture model discovery should finish before observing the turn");
    let error = agent.ready("shop", &["planner"]).unwrap_err();
    assert_eq!(
        error.stable_code(),
        Some(tamma_providers::roles::NEEDS_RANKING)
    );
    hub.set_chain(serde_json::from_value(json!({"chain":{
        "id":"planning", "scope":{"role":"planner"}, "entries":[{"instance_id":"fixture","model":"m"}]
    }})).unwrap()).unwrap();
    agent.ready("shop", &["planner"]).unwrap();
    let observation = Arc::new(Mutex::new(None));
    let sink = observation.clone();
    let observer = agent.clone();
    let driver = factory.account("fixture");
    driver.during_next_call(move || {
        *sink.lock().unwrap() = Some((
            observer.outstanding("work"),
            observer.outstanding("unrelated"),
            observer.pending_approvals("work"),
        ));
    });
    driver.next_turn(
        serde_json::from_value(json!({
            "output":r#"{"score":0.9,"ambiguities":[{"description":"Which account owns the invoice?"}]}"#,
            "usage":{"input_tokens":1,"output_tokens":1}
        }))
        .unwrap(),
    );
    let model = HubRequirements::new(hub, turns);
    let inputs = stages::StageInputs {
        request: "Export invoices".into(),
        ..Default::default()
    };
    let turn = stages::RequirementsTurn {
        op_id: "assess-1".into(),
        workflow_id: "work".into(),
        project_id: "shop".into(),
        cwd: None,
        stage: policy::ASSESS.into(),
        action: stages::prompt_action(policy::ASSESS).unwrap().into(),
        prompt: stages::prompt(policy::ASSESS, None, &inputs),
    };
    let receipt = stages::read_reply(policy::ASSESS, &inputs, model.turn(&turn)).receipt;
    assert_eq!(receipt.status, ReceiptStatus::Succeeded);
    assert_eq!(receipt.verdict, Some(Verdict::Clarify));
    assert_eq!(
        *observation.lock().unwrap(),
        Some(((true, false), (false, false), 0))
    );
    assert_eq!(agent.outstanding("work"), (false, false));
    assert_eq!(agent.pending_approvals("work"), 0);
}
