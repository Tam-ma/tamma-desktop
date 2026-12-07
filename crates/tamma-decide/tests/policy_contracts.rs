#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::time::Duration;
use tamma_connectors::{
    http::{HttpResponse, UnconfiguredTransport},
    testing::Scripted,
    vault::Secret,
};
use tamma_decide::{
    DecisionMode, DecisionPoint, DecisionSettings, JevEngine, KeyCheckOutcome, PointPolicy,
    POINT_IDS,
};

#[test]
fn key_check_maps_each_service_outcome_to_the_settings_status() {
    use KeyCheckOutcome::*;
    let key = Secret::new("fixture").unwrap();
    for outcome in [Valid, Rejected, RateLimited, Unreachable] {
        let (statuses, label, usable): (&[u16], _, _) = match outcome {
            Valid => (&[200, 299], "valid", true),
            Rejected => (&[401, 403], "rejected", false),
            RateLimited => (&[429, 529], "rate_limited", false),
            Unreachable => (&[199, 300, 400, 500], "unreachable", false),
        };
        for &status in statuses {
            let http = Scripted::new();
            http.on("GET", "/v1/models", HttpResponse::new(status, vec![]));
            let actual = JevEngine::check_key(&key, &http);
            assert_eq!(actual, outcome);
            assert_eq!(actual.as_str(), label);
            assert_eq!(actual.is_valid(), usable);
        }
    }
    assert_eq!(
        JevEngine::check_key(&key, &UnconfiguredTransport),
        Unreachable
    );
}

#[test]
fn catalog_policies_reach_every_registered_point() {
    let mut settings = DecisionSettings::default();
    settings
        .points
        .insert("retired".into(), PointPolicy::default());
    assert!(!settings.valid());
    settings.strip_unknown_points();
    assert!(settings.valid());
    let mut registry = DecisionPoint::registry();
    for id in POINT_IDS {
        let policy = settings.points.get_mut(id).unwrap();
        policy.mode = DecisionMode::Recommend;
        policy.thresholds.insert("noul_certainty".into(), 0.875);
        policy.deadline_ms = 700;
        policy.retry_budget = 0;
        let point = registry.get_mut(id).unwrap();
        policy.apply(point);
        assert_eq!(point.id, id);
        assert_eq!(point.mode, DecisionMode::Recommend);
        assert_eq!(point.deadline, Duration::from_millis(700));
        assert_eq!(point.retry_budget, 0);
        assert_eq!(point.noul_verdict(0.875), Some(true));
        assert_eq!(point.noul_verdict(0.125), Some(false));
        assert_eq!(point.noul_verdict(0.8), None);
    }
}

#[test]
fn review_batch_names_identify_the_correct_issue_or_prior_blocker() {
    use tamma_decide::{review_triage::questions, Question};
    let batch = questions(2, 3);
    assert_eq!(batch.len(), 5);
    for (name, question) in batch {
        match question {
            Question::Choice {
                instructions,
                criteria,
            } => {
                assert!(["severity_0", "severity_1"].contains(&name.as_str()));
                assert!(instructions.contains(&name));
                assert_eq!(
                    criteria.keys().map(String::as_str).collect::<Vec<_>>(),
                    ["blocking", "nit", "should-fix"]
                );
            }
            Question::Noul { instructions } => {
                assert!([
                    "addresses_comment_0",
                    "addresses_comment_1",
                    "addresses_comment_2"
                ]
                .contains(&name.as_str()));
                assert!(instructions.contains(&name));
            }
            Question::Score { .. } => panic!("unexpected review score"),
        }
    }
    assert!(questions(0, 0).is_empty());
}

#[test]
fn audit_payload_exposes_the_human_choice_and_the_summarized_read_count() {
    use tamma_decide::decision::{
        ActionShape, AuditEvent, ChoiceId, DeciderKind, DecisionKind, DecisionOutcome,
    };
    for outcome in [
        DecisionOutcome::Proceed,
        DecisionOutcome::Escalate,
        DecisionOutcome::Refuse,
    ] {
        let choice = match outcome {
            DecisionOutcome::Proceed => ChoiceId::allow_once(),
            DecisionOutcome::Escalate | DecisionOutcome::Refuse => ChoiceId::deny(),
        };
        let kind = DecisionKind::ToolApproval;
        let event = AuditEvent::human_resolution(
            "project",
            "run",
            kind,
            "fs.read",
            "Read",
            30,
            125,
            outcome,
            choice.clone(),
        )
        .with_shape(ActionShape::for_action("fs.read", &[]));
        let payload = event.to_payload();
        assert_eq!(payload["choice"], choice.to_string());
        assert_eq!(payload["outcome"], outcome.to_string());
        assert_eq!(payload["decider"], DeciderKind::User.to_string());
        assert_eq!(payload["decisionKind"], kind.to_string());
        assert_eq!(payload["reason"], event.reason.to_string());
        assert_eq!(payload["escalate"], outcome == DecisionOutcome::Escalate);
        assert_eq!(payload["dial"], 100);
        assert!(payload["display"]
            .as_str()
            .unwrap()
            .ends_with("(fs.read, 30)"));
    }
    let summary = AuditEvent::read_only_summary("", "run", "fs.read", "Read", 30, 75, 7)
        .with_decider(DeciderKind::LocalModel)
        .to_payload();
    assert!(summary.get("projectId").is_none());
    assert_eq!(summary["count"], 7);
    assert_eq!(summary["reasonCode"], "read_only_summary");
    assert_eq!(summary["decider"], "local_model");
}

#[test]
fn default_engine_keeps_unavailable_answers_and_actions_local() {
    use tamma_decide::{
        ChatIntentState, ContextMode, DecisionEngine, DecisionState, ReasoningRequest, RulesEngine,
        RunJev, UsageScope,
    };
    let engine = RulesEngine;
    let mut point = DecisionPoint::new("P1");
    engine.configure(&mut point);
    engine.enter_run(Some("r"));
    assert!(!engine.decision_module_act_enabled());
    assert_eq!(engine.role_model_pair("developer"), None);
    assert_eq!(engine.context_mode(Some("r")), ContextMode::Full);
    assert_eq!(
        engine
            .start_run("r", &RunJev::default())
            .unwrap_err()
            .code(),
        "jev.not_benchmark"
    );
    let req = ReasoningRequest::parse(
        serde_json::json!({"question":"Is the plan complete?"}),
        ContextMode::Abstract,
    )
    .unwrap();
    assert_eq!(
        engine
            .reason(&req, &UsageScope::default())
            .unwrap_err()
            .code(),
        "jev.unavailable"
    );
    let batch = engine.evaluate(
        &point,
        &DecisionState::ChatIntent(ChatIntentState::of("hi")),
    );
    engine.outcome_changed(uuid::Uuid::nil(), &batch.inputs_hash);
    assert_eq!(
        engine
            .evaluate(
                &point,
                &DecisionState::ChatIntent(ChatIntentState::of("hi"))
            )
            .inputs_hash,
        batch.inputs_hash
    );
    assert_eq!(batch.chosen_action, "baseline");
    assert_eq!(engine.noul(&batch, "missing"), None);
    assert_eq!(engine.score(&batch, "missing"), None);
    assert_eq!(engine.choice(&batch, "missing"), None);
}

#[test]
fn context_field_names_match_the_fields_in_the_request() {
    use tamma_decide::{
        point_context::{wire_state, PointContext, UNTRUSTED_FIELD},
        ChatIntentState, ContextMode, DecisionState,
    };
    let state = DecisionState::ChatIntent(ChatIntentState::of("Review this"));
    for mode in [ContextMode::Abstract, ContextMode::Full] {
        let context = PointContext::p1(mode, "Review this");
        let wire = wire_state(&state, context.as_ref());
        match mode {
            ContextMode::Abstract => {
                assert_eq!(mode.as_str(), "abstract");
                assert!(wire.get(UNTRUSTED_FIELD).is_none());
            }
            ContextMode::Full => {
                assert_eq!(mode.as_str(), "full");
                let context = context.unwrap();
                assert_eq!(context.field_names().collect::<Vec<_>>(), ["message"]);
                assert_eq!(wire[UNTRUSTED_FIELD]["message"], "Review this");
            }
        }
    }
}

#[test]
fn decision_sink_receives_the_selected_baseline_and_engine_mode() {
    use std::sync::Arc;
    use tamma_decide::{decision::*, DecisionEngine, RulesEngine};
    let engine: Arc<dyn DecisionEngine> = Arc::new(RulesEngine);
    assert!(JevDecider::acting(engine.clone()).is_acting_enabled());
    for enabled in [true, false] {
        assert_eq!(
            JevDecider::with_act_enabled(engine.clone(), enabled).is_acting_enabled(),
            enabled
        );
    }
    let decider = JevDecider::from_engine(engine.clone());
    assert!(Arc::ptr_eq(decider.engine(), &engine));
    assert!(!decider.is_acting_enabled());
    let sink = Arc::new(CollectingAuditSink::new());
    let collector = sink.clone();
    let bridge = FnAuditSink(move |event: &AuditEvent| collector.emit(event));
    assert!(format!("{bridge:?}").contains("FnAuditSink"));
    let module = DecisionModule::new(75, Arc::new(decider), Arc::new(NoopAuditSink))
        .with_baseline(Arc::new(RulesDecider))
        .with_audit_sink(Arc::new(bridge));
    let planned = PlannedAction::from_entry(
        "Read",
        DecisionKind::ToolApproval,
        ActionEntry::known("fs.read", "Read", 1),
    );
    let actual = module.decide(&planned.request);
    assert_eq!(actual.choice, Some(ChoiceId::allow_once()));
    let events = sink.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].choice, actual.choice);
    assert_eq!(events[0].audit_id, actual.audit_id);
}

#[test]
fn scripted_engine_consumes_one_batch_and_records_the_supplied_state() {
    use tamma_decide::{
        test_support::ScriptedEngine, ChatIntentState, ContextMode, DecisionEngine, DecisionState,
        RulesEngine,
    };
    let point = DecisionPoint::new("P1");
    let state = DecisionState::ChatIntent(ChatIntentState::of("hello"));
    let batch = RulesEngine.evaluate(&point, &state);
    let expected_hash = batch.inputs_hash.clone();
    let engine = ScriptedEngine::new([batch]).with_mode(ContextMode::Abstract);
    assert_eq!(engine.context_mode(None), ContextMode::Abstract);
    assert_eq!(engine.evaluate(&point, &state).inputs_hash, expected_hash);
    let captured = engine.captured.lock().unwrap();
    assert_eq!(captured.as_slice(), [("P1".to_owned(), state)]);
    engine.assert_exhausted();
}

#[test]
fn persisted_consent_must_be_explicit() {
    let err = serde_json::from_str::<DecisionSettings>(r#"{"consent_version":1}"#).unwrap_err();
    assert!(err.to_string().contains("missing field `consent`"));
}

#[test]
fn a_missing_engine_reason_is_reported_as_unavailable() {
    use tamma_decide::{
        ContextMode, DecisionEngine, ReasoningError, ReasoningRequest, RulesEngine,
    };
    let req = ReasoningRequest::parse(
        serde_json::json!({"question":"Is the work complete?"}),
        ContextMode::Abstract,
    )
    .unwrap();
    let mut result = RulesEngine.evaluate(&req.point(), &req.state());
    result.fallback_reason = None;
    assert_eq!(
        req.answer(&result).unwrap_err(),
        ReasoningError::Unavailable("unavailable".into())
    );
}

#[test]
fn a_batch_without_a_choice_answer_uses_its_action_or_defers_to_rules() {
    use std::sync::Arc;
    use tamma_decide::{
        decision::*, test_support::ScriptedEngine, ChatIntentState, DecisionEngine, DecisionState,
        RulesEngine,
    };
    let planned = PlannedAction::from_entry(
        "Read",
        DecisionKind::ToolApproval,
        ActionEntry::known("fs.read", "Read", 1),
    );
    for action in ["allow_once", "deny", "baseline", ""] {
        let mut batch = RulesEngine.evaluate(
            &DecisionPoint::new(tamma_decide::DECISION_MODULE_POINT_ID),
            &DecisionState::ChatIntent(ChatIntentState::of("hello")),
        );
        batch.engine = "jev".into();
        batch.fallback_reason = None;
        batch.chosen_action = action.to_owned();
        batch.answers.clear();
        let engine = Arc::new(ScriptedEngine::new([batch]));
        let actual = JevDecider::acting(engine.clone()).choose(
            &planned.request,
            75,
            &ChoiceId::allow_once(),
        );
        match (action, actual) {
            ("allow_once" | "deny", DeciderOutcome::Choose { choice, .. }) => {
                assert_eq!(choice.as_str(), action)
            }
            ("baseline" | "", DeciderOutcome::Defer { reason }) => assert_eq!(
                reason,
                DecisionReason::fast_decisions_fallback("invalid_response")
            ),
            (_, other) => panic!("unexpected decision for {action}: {other:?}"),
        }
        engine.assert_exhausted();
    }
}

#[test]
fn a_choice_removed_from_the_catalog_uses_the_current_baseline_in_the_audit() {
    use std::sync::Arc;
    use tamma_decide::{
        decision::*, test_support::ScriptedEngine, ChatIntentState, DecisionEngine, DecisionState,
        RulesEngine,
    };
    let planned = PlannedAction::from_entry(
        "Read",
        DecisionKind::ToolApproval,
        ActionEntry::known("fs.read", "Read", 1),
    );
    let mut batch = RulesEngine.evaluate(
        &DecisionPoint::new(tamma_decide::DECISION_MODULE_POINT_ID),
        &DecisionState::ChatIntent(ChatIntentState::of("hello")),
    );
    batch.engine = "jev".into();
    batch.fallback_reason = None;
    batch.chosen_action = "retired_choice".into();
    batch.answers.clear();
    let sink = Arc::new(CollectingAuditSink::new());
    let engine = Arc::new(ScriptedEngine::new([batch]));
    let module = DecisionModule::new(
        75,
        Arc::new(JevDecider::acting(engine.clone())),
        sink.clone(),
    );
    let decision = module.decide(&planned.request);
    assert_eq!(decision.choice, Some(ChoiceId::allow_once()));
    assert_eq!(decision.decider, DeciderKind::Rules);
    assert_eq!(decision.reason.code(), ReasonCode::DeciderOverrodeInvalid);
    let saved = sink.events();
    assert_eq!(saved.len(), 1);
    assert!(!saved[0].to_payload().to_string().contains("retired_choice"));
    engine.assert_exhausted();
}
