//! P3 at the daemon RPC boundary, with scripted decisions and provider drivers.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tamma_decide::{
    Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, RulesEngine,
};
use tamma_providers::{driver::ProviderError, drivers::ScriptedFactory, usage::WindowKind};
use tammad::Client;

#[derive(Debug)]
struct Script {
    mode: Mutex<DecisionMode>,
    // Each evaluation consumes one probability. An unexpected second call fails the test.
    probabilities: Mutex<VecDeque<f64>>,
}

impl DecisionEngine for Script {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P3" {
            point.mode = *self.mode.lock().unwrap();
            point.thresholds = [("small".into(), 0.90), ("large".into(), 0.90)].into();
        }
    }

    fn role_model_pair(&self, role: &str) -> Option<(String, String)> {
        (role == "implementer").then(|| ("mini".into(), "max".into()))
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        assert_eq!(point.id, "P3");
        assert!(point.correlation_id.is_some());
        let small = self
            .probabilities
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected evaluation");
        let mut result = RulesEngine.evaluate(point, state);
        result.answers.insert(
            "complexity".into(),
            Answer::Score {
                score: 1.0 - small,
                confidence: small.max(1.0 - small),
                probabilities: [("0".into(), small), ("1".into(), 1.0 - small)].into(),
            },
        );
        let candidate = point.map_action.unwrap()(point, &result.answers).unwrap();
        result.engine = "jev".into();
        result.fallback_reason = None;
        if point.mode == DecisionMode::Act
            && candidate.probability >= point.thresholds[&candidate.action]
        {
            result.chosen_action = candidate.action;
        }
        result
    }
}

async fn chain(c: &mut Client, role: &str, first_models: &[&str]) {
    let mut entries = Vec::new();
    for (id, models) in [
        ("primary", first_models),
        ("sibling", &["max", "mini"][..]),
        ("other", &["max", "mini"][..]),
    ] {
        for model in models {
            entries.push(json!({"instance_id":id,"model":model}));
        }
    }
    c.call(
        "provider.routing.chain.set",
        json!({"chain":{"id":role,"scope":{"role":role},"entries":entries}}),
    )
    .await
    .unwrap();
}

async fn route(c: &mut Client, workflow: &str, task: &str, select: bool) -> Value {
    let mut params = json!({"workflow_id":workflow,"role":"implementer","task":task});
    let method = if select {
        "provider.routing.select"
    } else {
        params["input"] = json!(task);
        "provider.turn.run"
    };
    c.call(method, params).await.unwrap()
}

#[tokio::test]
async fn every_size_hint_sequence_preserves_company_admission() {
    let home = Home::new();
    let drivers = ScriptedFactory::new();
    let script = Arc::new(Script {
        mode: Mutex::new(DecisionMode::Act),
        probabilities: Mutex::default(),
    });
    let mut config = home.config();
    config.providers.factory = drivers.clone();
    config.decision_engine = Some(script.clone());
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    for (id, driver) in [
        ("primary", "claude"),
        ("sibling", "claude"),
        ("other", "codex"),
    ] {
        c.call(
            "provider.account.register",
            json!({"instance_id":id,"driver":driver,"account_home":"isolated","models":["mini","max"]}),
        )
        .await
        .unwrap();
    }
    chain(&mut c, "implementer", &["max", "mini"]).await;
    // Exhaust every sequence of three binary size decisions, including repeats and reversals.
    for sequence in 0..8 {
        let wf = format!("sequence-{sequence}");
        for bit in 0..3 {
            let small = sequence & (1 << bit) == 0;
            let model = if small { "mini" } else { "max" };
            let task = format!("task {bit}");
            script
                .probabilities
                .lock()
                .unwrap()
                .push_back(if small { 0.96 } else { 0.04 });
            for select in [true, false] {
                let result = route(&mut c, &wf, &task, select).await;
                assert_eq!(result["selected"]["instance_id"], "primary", "{result}");
                assert_eq!(result["selected"]["model"], model);
                if !select {
                    assert!(result["output"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("[primary:{model}]")));
                }
                assert!(result["why_this_model"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("selected {model}.")));
            }
        }
    }
    // A manual model remains pinned on the subsequent turn.
    c.call("provider.routing.select", json!({"workflow_id":"pin","role":"implementer","target_instance_id":"primary","target_model":"max"})).await.unwrap();
    assert_eq!(
        route(&mut c, "pin", "easy", false).await["selected"]["model"],
        "max"
    );

    for (mode, score) in [
        (DecisionMode::Observe, 0.99),
        (DecisionMode::Recommend, 0.99),
        (DecisionMode::Act, 0.65),
        (DecisionMode::Off, 0.99),
    ] {
        *script.mode.lock().unwrap() = mode;
        if mode != DecisionMode::Off {
            script.probabilities.lock().unwrap().push_back(score);
        }
        let result = route(&mut c, "fallback", "small change", false).await;
        assert_eq!(result["selected"]["model"], "max");
        assert_eq!(
            result["why_this_model"].is_string(),
            mode == DecisionMode::Recommend
        );
    }

    *script.mode.lock().unwrap() = DecisionMode::Act;
    script.probabilities.lock().unwrap().push_back(0.99);
    let preview = route(&mut c, "missing-model", "easy", true).await;
    assert_eq!(preview["selected"]["model"], "mini");
    // A chain edit invalidates the preview and admission sees the new model list.
    chain(&mut c, "implementer", &["max"]).await;
    script.probabilities.lock().unwrap().push_back(0.99);
    let denied = route(&mut c, "missing-model", "easy", false).await;
    assert_eq!(denied["selected"]["instance_id"], "primary");
    assert_eq!(denied["selected"]["model"], "max");

    chain(&mut c, "reviewer", &["max", "mini"]).await;
    let no_pair = c
        .call(
            "provider.turn.run",
            json!({"workflow_id":"no-pair","role":"reviewer","input":"easy"}),
        )
        .await
        .unwrap();
    assert_eq!(no_pair["selected"]["model"], "max");

    // A real quota error still advances to the next subscription in the configured order.
    drivers
        .account("primary")
        .fail_next_turn(ProviderError::quota("weekly", WindowKind::Weekly, None));
    script.probabilities.lock().unwrap().push_back(0.98);
    let exhausted = route(&mut c, "exhaustion", "easy", false).await;
    assert_eq!(
        exhausted["selected"]["instance_id"], "sibling",
        "{exhausted}"
    );
    assert_eq!(exhausted["selected"]["model"], "mini");
    assert_eq!(exhausted["attempts"].as_array().unwrap().len(), 2);
    let mut after = json!("0");
    let mut matching_events = Vec::new();
    loop {
        let page = c
            .call("events.replay", json!({"after_seq":after,"limit":128}))
            .await
            .unwrap();
        matching_events.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| {
                    event["payload"]["workflowId"] == "exhaustion"
                        && event["payload"]["why_this_model"].is_string()
                        && event["payload"]["model"] == "mini"
                })
                .cloned(),
        );
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    let selected = matching_events
        .iter()
        .find(|event| event["type"] == tamma_providers::events::ROUTING_SELECTED)
        .unwrap();
    let completed = matching_events
        .iter()
        .find(|event| event["type"] == tamma_providers::events::TURN_COMPLETED)
        .unwrap();
    assert_eq!(selected["payload"]["instanceId"], "sibling");
    assert_eq!(
        completed["payload"]["why_this_model"],
        exhausted["why_this_model"]
    );
    assert!(completed["payload"]["operation_id"].is_string());
    assert_eq!(
        completed["payload"]["operation_id"],
        selected["payload"]["operation_id"]
    );
    assert!(script.probabilities.lock().unwrap().is_empty());
    daemon.shutdown().await;
}
