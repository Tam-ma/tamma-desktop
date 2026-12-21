//! D15-5 / CT-5 at the daemon RPC boundary: Jev P3 model sizing is unconditionally removed.
//!
//! Even when a decision engine advertises P3 in `Act` mode with a configured `(small, large)`
//! `role_model_pair`, `provider.routing.select` and `provider.turn.run` make zero P3 calls,
//! emit no `why_this_model` swap payload, and resolve strictly to the #1 available model in
//! the canonical role's D13 routing order (while preserving manual pins and quota failover).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tamma_decide::{DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation};
use tamma_providers::{driver::ProviderError, drivers::ScriptedFactory, usage::WindowKind};
use tammad::Client;

#[derive(Debug, Default)]
struct ForbiddenP3Engine {
    p3_calls: AtomicUsize,
}

impl DecisionEngine for ForbiddenP3Engine {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P3" {
            point.mode = DecisionMode::Act;
            point.thresholds = [("small".into(), 0.50), ("large".into(), 0.50)].into();
        }
    }

    fn role_model_pair(&self, role: &str) -> Option<(String, String)> {
        matches!(role, "implementer" | "developer").then(|| ("mini".into(), "max".into()))
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        if point.id == "P3" {
            self.p3_calls.fetch_add(1, Ordering::SeqCst);
            panic!("D15-5 / Owner Rule 3: Jev P3 model sizing must never be called");
        }
        tamma_decide::RulesEngine.evaluate(point, state)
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
async fn jev_p3_model_sizing_is_unconditionally_removed() {
    let home = Home::new();
    let drivers = ScriptedFactory::new();
    let engine = Arc::new(ForbiddenP3Engine::default());
    let mut config = home.config();
    config.providers.factory = drivers.clone();
    config.decision_engine = Some(engine.clone());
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

    // Simple and complex tasks alike always pick the #1 model in the role's routing order (`max`).
    for (wf, task) in [
        ("simple-task", "fix typo in README"),
        (
            "complex-task",
            "redesign multi-region zero-trust auth and cross-service database migration",
        ),
    ] {
        for select in [true, false] {
            let result = route(&mut c, wf, task, select).await;
            assert_eq!(result["selected"]["instance_id"], "primary", "{result}");
            assert_eq!(result["selected"]["model"], "max", "{result}");
            assert!(
                result.get("why_this_model").is_none(),
                "no P3 why_this_model payload may be emitted: {result}"
            );
            if !select {
                assert!(result["output"].as_str().unwrap().contains("[primary:max]"));
            }
        }
    }

    // A manual model pin still works on the subsequent turn.
    c.call(
        "provider.routing.select",
        json!({"workflow_id":"pin","role":"implementer","target_instance_id":"primary","target_model":"mini"}),
    )
    .await
    .unwrap();
    assert_eq!(
        route(&mut c, "pin", "easy", false).await["selected"]["model"],
        "mini"
    );

    // A real quota error still advances to the next subscription's #1 model in the configured order.
    drivers
        .account("primary")
        .fail_next_turn(ProviderError::quota("weekly", WindowKind::Weekly, None));
    let exhausted = route(&mut c, "exhaustion", "easy", false).await;
    assert_eq!(
        exhausted["selected"]["instance_id"], "sibling",
        "{exhausted}"
    );
    assert_eq!(exhausted["selected"]["model"], "max", "{exhausted}");
    assert!(exhausted.get("why_this_model").is_none(), "{exhausted}");
    assert_eq!(exhausted["attempts"].as_array().unwrap().len(), 2);

    assert_eq!(
        engine.p3_calls.load(Ordering::SeqCst),
        0,
        "Jev P3 must never be invoked"
    );
    daemon.shutdown().await;
}
