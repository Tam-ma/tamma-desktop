//! Epic D15 Wave 1 — Story D15-5 Contract Test (`CT-5`):
//!
//! 1. Unconditional removal of Jev P3 model sizing (`hub/model_size.rs` gone): simple vs. complex
//!    `TaskSignals` choose distinct flows while both admit strictly the #1 available model in
//!    each step's canonical role's D13 model order, with zero Jev P3 calls.
//! 2. Skills attachment: `(architect, "network-architecture")` loads its prompt/schema while
//!    keeping model selection strictly on `architect` (zero extra Settings roles); unregistered
//!    skills return a typed `SkillError`.
//! 3. Closed `TaskSignals` on `ClientStartFacts`: closed enum/bool fields only, `deny_unknown_fields`,
//!    zero free-text fields, optional/defaulted for v1/v2 compatibility, and mandatory
//!    `status-answer` routing for status-shaped questions.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tamma_brain_client::protocol::{
    ClientStartFacts, ExactCall, IssueContext, ModelTier, RepoSizeBucket, Role, StartRunRequest,
    TaskIntentClass, TaskIssueKind, TaskSignals,
};
use tamma_core::roles::CanonicalRole;
use tamma_decide::{DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation};
use tamma_providers::drivers::ScriptedFactory;
use tamma_workflows::skills::{self, SkillError};

#[derive(Debug, Default)]
struct SpyNoP3Engine {
    p3_calls: AtomicUsize,
}

impl DecisionEngine for SpyNoP3Engine {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P3" {
            point.mode = DecisionMode::Act;
            point.thresholds = [("small".into(), 0.5), ("large".into(), 0.5)].into();
        }
    }

    fn role_model_pair(&self, _role: &str) -> Option<(String, String)> {
        Some(("small-model".into(), "frontier-model".into()))
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        if point.id == "P3" {
            self.p3_calls.fetch_add(1, Ordering::SeqCst);
            panic!("CT-5 violation: Jev P3 model sizing must never be invoked");
        }
        tamma_decide::RulesEngine.evaluate(point, state)
    }
}

#[tokio::test]
async fn ct5_simple_and_complex_task_signals_pick_distinct_flows_but_same_role_model_order() {
    let simple = TaskSignals {
        intent_class: TaskIntentClass::Change,
        issue_kind: TaskIssueKind::Bug,
        cause_unknown: false,
        repo_size_bucket: RepoSizeBucket::Small,
        touches_ui: false,
        touches_infra: false,
        touches_auth_or_data: false,
        cross_service: false,
    };
    let complex = TaskSignals {
        intent_class: TaskIntentClass::Design,
        issue_kind: TaskIssueKind::Feature,
        cause_unknown: false,
        repo_size_bucket: RepoSizeBucket::Monorepo,
        touches_ui: true,
        touches_infra: true,
        touches_auth_or_data: true,
        cross_service: true,
    };
    let status_question = TaskSignals {
        intent_class: TaskIntentClass::StatusQuestion,
        ..complex
    };

    // Distinct flows chosen strictly by TaskSignals; status questions ALWAYS route to status-answer.
    assert_eq!(simple.recommended_flow(), "desktop-coding");
    assert_eq!(complex.recommended_flow(), "desktop-issue-cycle");
    assert_ne!(simple.recommended_flow(), complex.recommended_flow());
    assert_eq!(status_question.recommended_flow(), "status-answer");
    assert!(tamma_workflows::status_answer::is_status_question(
        "Is D15-5 done yet?"
    ));
    assert!(tamma_workflows::status_answer::is_status_question(
        "What's waiting on me?"
    ));
    assert!(tamma_workflows::status_answer::is_status_question(
        "Why did the run stop?"
    ));

    // Boot real daemon with an aggressive P3 Act engine + two models in `architect`'s D13 order.
    let home = Home::new();
    let drivers = ScriptedFactory::new();
    let spy = Arc::new(SpyNoP3Engine::default());
    let mut cfg = home.config();
    cfg.providers.factory = drivers;
    cfg.decision_engine = Some(spy.clone());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;

    c.call(
        "provider.account.register",
        json!({
            "instance_id": "primary",
            "driver": "claude",
            "account_home": "isolated",
            "models": ["frontier-model", "small-model"]
        }),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {
                "id": "desktop-architect",
                "scope": { "role": "architect" },
                "entries": [
                    { "instance_id": "primary", "model": "frontier-model" },
                    { "instance_id": "primary", "model": "small-model" }
                ]
            }
        }),
    )
    .await
    .unwrap();

    // Both the simple flow turn and the complex flow turn MUST admit strictly #1 (`frontier-model`).
    for (flow, task) in [
        (simple.recommended_flow(), "fix one-line typo"),
        (
            complex.recommended_flow(),
            "design zero-trust multi-region cross-service network architecture",
        ),
    ] {
        let turn = c
            .call(
                "provider.turn.run",
                json!({
                    "workflow_id": format!("ct5-{flow}"),
                    "role": "architect",
                    "task": task,
                    "input": task
                }),
            )
            .await
            .unwrap();
        assert_eq!(turn["selected"]["model"], "frontier-model", "{turn}");
        assert_eq!(turn["executed_role"], "architect", "{turn}");
        assert!(turn.get("why_this_model").is_none(), "{turn}");
    }

    assert_eq!(
        spy.p3_calls.load(Ordering::SeqCst),
        0,
        "Jev P3 must never be called"
    );
    daemon.shutdown().await;
}

#[test]
fn ct5_skills_load_prompts_keep_model_lookup_on_role_and_reject_unknown() {
    let spec = skills::resolve(CanonicalRole::Architect, "network-architecture").unwrap();
    assert_eq!(spec.output_schema_id, "skill.network-architecture.v1");
    assert!(spec.prompt.contains("Network Architecture"));

    // No registered skill adds an extra Settings role.
    for s in skills::all() {
        assert!(
            CanonicalRole::parse(s.id).is_none(),
            "skill `{}` must not be a Settings role",
            s.id
        );
    }

    // Unregistered skill returns a typed error (never silently ignored).
    assert_eq!(
        skills::resolve(CanonicalRole::Architect, "unknown-skill-xyz"),
        Err(SkillError::UnknownSkill {
            skill: "unknown-skill-xyz".into(),
        })
    );

    // ExactCall::ProviderTurn carries `skill` cleanly and defaults `tier` on v3.
    let v3_call: ExactCall = serde_json::from_value(json!({
        "type": "provider_turn",
        "role": "architect",
        "allowed_tools": ["read"],
        "skill": "network-architecture"
    }))
    .unwrap();
    assert_eq!(
        v3_call,
        ExactCall::ProviderTurn {
            role: Role::Architect,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: None,
            skill: Some("network-architecture".into()),
            timeout_ms: None,
        }
    );
}

#[test]
fn ct5_task_signals_and_client_start_facts_are_closed_with_zero_free_text() {
    let req = StartRunRequest {
        workflow_id: "auto".into(),
        issue: IssueContext {
            title: "Design ingress".into(),
            summary: String::new(),
            labels: vec![],
            language: None,
        },
        client_request_id: Some("req-ct5-1".into()),
        protocol_version: Some("v3".into()),
        run_context: None,
        capabilities: None,
        follow_up_of: None,
        client_facts: Some(ClientStartFacts {
            task_signals: Some(TaskSignals {
                intent_class: TaskIntentClass::Design,
                issue_kind: TaskIssueKind::Feature,
                cause_unknown: false,
                repo_size_bucket: RepoSizeBucket::Large,
                touches_ui: false,
                touches_infra: true,
                touches_auth_or_data: true,
                cross_service: true,
            }),
        }),
        inputs: std::collections::BTreeMap::new(),
    };
    let wire = serde_json::to_value(&req).unwrap();
    let round_tripped: StartRunRequest = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(round_tripped, req);

    // Reject unknown / free-text fields on TaskSignals and ClientStartFacts.
    let mut bad_signal = wire.clone();
    bad_signal["client_facts"]["task_signals"]["free_text_note"] = json!("nope");
    assert!(serde_json::from_value::<StartRunRequest>(bad_signal).is_err());

    let mut bad_facts = wire;
    bad_facts["client_facts"]["prompt_body"] = json!("leaked");
    assert!(serde_json::from_value::<StartRunRequest>(bad_facts).is_err());

    // v1/v2 compatibility: StartRunRequest without `client_facts` deserializes and omits it.
    let v1_req: StartRunRequest = serde_json::from_value(json!({
        "workflow_id": "desktop-coding",
        "issue": { "title": "Small fix" }
    }))
    .unwrap();
    assert!(v1_req.client_facts.is_none());
    assert!(serde_json::to_value(&v1_req)
        .unwrap()
        .get("client_facts")
        .is_none());
}
