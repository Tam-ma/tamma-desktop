#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use serde_json::json;
use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::Secret};
use tamma_decide::decision::{
    AbstractContext, ActionCategory, ActionEntry, ActionRef, AuditEvent, ChoiceId, ChoiceOption,
    ChoiceSet, CollectingAuditSink, Decider, DeciderKind, DeciderOutcome, DecisionKind,
    DecisionModule, DecisionOutcome, DecisionReason, DecisionRequest, JevDecider, LocalContext,
    PlanVerdict, PlannedAction, ReasonCode, RulesDecider, ALWAYS_HUMAN, DECISION_MADE_EVENT,
};
use tamma_decide::{
    choice_confidence, DecisionSettings, JevEngine, RulesEngine, MODEL, NONE_FITS_QUESTION,
};

#[derive(Debug)]
struct ScriptedDecider {
    kind: DeciderKind,
    outcome: DeciderOutcome,
    calls: AtomicUsize,
}

impl ScriptedDecider {
    fn new(kind: DeciderKind, outcome: DeciderOutcome) -> Arc<Self> {
        Arc::new(Self {
            kind,
            outcome,
            calls: AtomicUsize::new(0),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Decider for ScriptedDecider {
    fn kind(&self) -> DeciderKind {
        self.kind
    }

    fn choose(&self, _req: &DecisionRequest, _dial: u8, _baseline: &ChoiceId) -> DeciderOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome.clone()
    }
}

fn sample_request(kind: DecisionKind, action: ActionRef) -> DecisionRequest {
    let level = action.primary.level.unwrap_or(ALWAYS_HUMAN);
    let action_id = action.primary.action_id.clone();
    DecisionRequest {
        project_id: "proj-alpha".into(),
        run_id: "run-123".into(),
        kind,
        action,
        concrete: LocalContext::default(),
        abstract_view: AbstractContext::new(action_id, ActionCategory::CodeRead, level),
        choices: ChoiceSet::for_kind(kind),
    }
}

#[test]
fn choice_sets_define_expected_fixed_choices_for_all_kinds() {
    let ids = |set: ChoiceSet| -> Vec<String> {
        set.options
            .into_iter()
            .map(|o| o.id.as_str().to_owned())
            .collect()
    };

    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::ToolApproval)),
        vec!["allow_once", "deny"]
    );
    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::PlanAcceptance)),
        vec!["accept", "request_revision"]
    );
    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::ReviewAcceptance)),
        vec!["accept", "request_revision", "reject"]
    );
    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::Failure)),
        vec!["retry", "debug", "switch_agent", "stop_escalate"]
    );
    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::Completion)),
        vec!["done", "not_finished"]
    );
    assert_eq!(
        ids(ChoiceSet::for_kind(DecisionKind::PeerRequest)),
        vec!["accept", "deny"]
    );

    let help = ChoiceSet::help_request(vec![
        ChoiceOption::new("option_1", "Conservative option", 2),
        ChoiceOption::new("option_2", "Standard option", 1),
    ]);
    assert_eq!(ids(help), vec!["option_1", "option_2"]);
}

#[test]
fn escalate_rules_level_vs_dial_boundary() {
    let req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );

    // level (75) == dial (75) -> proceeds
    let proceed_eq = DecisionModule::with_rules(75).decide(&req);
    assert_eq!(proceed_eq.outcome, DecisionOutcome::Proceed);
    assert!(!proceed_eq.escalate);
    assert_eq!(proceed_eq.choice, Some(ChoiceId::allow_once()));
    assert_eq!(proceed_eq.level, 75);
    assert_eq!(proceed_eq.dial, 75);
    assert_eq!(proceed_eq.decider, DeciderKind::Rules);
    assert_eq!(proceed_eq.reason.code(), ReasonCode::WithinDial);

    // level (75) < dial (100) -> proceeds
    let proceed_gt = DecisionModule::with_rules(100).decide(&req);
    assert!(proceed_gt.is_proceed());
    assert_eq!(proceed_gt.choice, Some(ChoiceId::allow_once()));

    // level (75) > dial (74) -> escalates
    let escalate_lt = DecisionModule::with_rules(74).decide(&req);
    assert_eq!(escalate_lt.outcome, DecisionOutcome::Escalate);
    assert!(escalate_lt.escalate);
    assert_eq!(escalate_lt.choice, None);
    assert_eq!(escalate_lt.level, 75);
    assert_eq!(escalate_lt.dial, 74);
    assert_eq!(escalate_lt.reason.code(), ReasonCode::ExceedsDial);

    // dial 0: level 0 proceeds, level 1 escalates
    let zero_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 0),
    );
    assert!(DecisionModule::with_rules(0).decide(&zero_req).is_proceed());
    let one_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 1),
    );
    assert!(DecisionModule::with_rules(0).decide(&one_req).escalate);
}

#[test]
fn escalate_rules_unknown_and_always_human_never_call_decider() {
    let spy = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::allow_once(),
            reason: DecisionReason::within_dial(100),
        },
    );
    let sink = Arc::new(CollectingAuditSink::new());
    // Even if a caller passes a dial above 100, the module clamps to 100.
    let module = DecisionModule::new(255, spy.clone(), sink.clone());
    assert_eq!(module.dial(), 100);

    for (label, action, expected_code) in [
        (
            "unknown",
            ActionRef::unknown("tool:mystery", "Run tool"),
            ReasonCode::UnknownAction,
        ),
        (
            "blank action_id",
            ActionRef::single("   ", "Blank", 0),
            ReasonCode::UnknownAction,
        ),
        (
            "empty multiple",
            ActionRef::multiple(Vec::new()),
            ReasonCode::UnknownAction,
        ),
        (
            "always_human",
            ActionRef::always_human("effect:git.push.force", "Force push branch"),
            ReasonCode::AlwaysHuman,
        ),
    ] {
        let req = sample_request(DecisionKind::ToolApproval, action);
        let d = module.decide(&req);
        assert_eq!(d.outcome, DecisionOutcome::Escalate, "{label}");
        assert!(d.escalate, "{label} must escalate");
        assert!(!d.is_refused(), "{label} must not be refuse");
        assert_eq!(d.choice, None, "{label} must have no automated choice");
        assert_eq!(d.level, ALWAYS_HUMAN, "{label} must report ALWAYS_HUMAN");
        assert_eq!(d.dial, 100, "{label} dial clamped to 100");
        assert_eq!(d.decider, DeciderKind::Rules);
        assert_eq!(d.reason.code(), expected_code);
    }

    assert_eq!(
        spy.call_count(),
        0,
        "decider must never be called when deterministic rules escalate"
    );
    assert_eq!(sink.events().len(), 4);
}

#[test]
fn refuse_is_distinct_from_escalate() {
    let spy = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::allow_once(),
            reason: DecisionReason::within_dial(100),
        },
    );
    let sink = Arc::new(CollectingAuditSink::new());
    let module = DecisionModule::new(100, spy.clone(), sink.clone());

    // 1. Deterministic refusal (e.g. non-interactive turn) sets Refuse, escalate=false, choice=deny.
    let entry = ActionEntry::known("tool:file_read", "Read project file", 75).with_refused(
        true,
        Some(DecisionReason::new(ReasonCode::NonInteractiveRefused)),
    );
    let req = sample_request(DecisionKind::ToolApproval, ActionRef::from_entry(entry));
    let d = module.decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
    assert!(d.is_refused());
    assert!(!d.escalate);
    assert_eq!(d.choice, Some(ChoiceId::deny()));
    assert_eq!(d.reason.code(), ReasonCode::NonInteractiveRefused);
    assert_eq!(spy.call_count(), 0);

    // 2. Decider tightening via DeciderOutcome::Refuse sets Refuse, escalate=false, choice=deny.
    let refuser = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Refuse {
            reason: DecisionReason::new(ReasonCode::DeciderRefused),
        },
    );
    let allow_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    let d2 = DecisionModule::new(100, refuser, sink.clone()).decide(&allow_req);
    assert_eq!(d2.outcome, DecisionOutcome::Refuse);
    assert!(d2.is_refused());
    assert!(!d2.escalate);
    assert_eq!(d2.choice, Some(ChoiceId::deny()));
    assert_eq!(d2.decider, DeciderKind::LocalModel);
    assert_eq!(d2.reason.code(), ReasonCode::DeciderRefused);
}

#[test]
fn escalate_rules_multiple_actions_use_highest_level() {
    let compound = ActionRef::multiple(vec![
        ActionEntry::known("tool:file_read", "Read project file", 70),
        ActionEntry::known("tool:shell_execute", "Run project command", 85),
        ActionEntry::known("tool:file_write", "Edit project file", 75),
    ]);
    let req = sample_request(DecisionKind::ToolApproval, compound);

    // Dial 84 < highest 85 -> escalates with winning action_id = tool:shell_execute
    let d84 = DecisionModule::with_rules(84).decide(&req);
    assert!(d84.escalate);
    assert_eq!(d84.action_id, "tool:shell_execute");
    assert_eq!(d84.level, 85);

    // Dial 85 == highest 85 -> proceeds with winning action_id = tool:shell_execute
    let d85 = DecisionModule::with_rules(85).decide(&req);
    assert!(d85.is_proceed());
    assert_eq!(d85.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d85.action_id, "tool:shell_execute");
    assert_eq!(d85.level, 85);

    // One ALWAYS_HUMAN among low-level actions escalates the whole compound request.
    let with_always_human = ActionRef::multiple(vec![
        ActionEntry::known("tool:file_read", "Read project file", 70),
        ActionEntry::always_human("effect:deploy.production", "Deploy to production"),
    ]);
    let d_ah = DecisionModule::with_rules(100).decide(&sample_request(
        DecisionKind::ToolApproval,
        with_always_human,
    ));
    assert!(d_ah.escalate);
    assert_eq!(d_ah.action_id, "effect:deploy.production");
    assert_eq!(d_ah.level, ALWAYS_HUMAN);

    // One unknown action among low-level actions escalates the whole compound request.
    let with_unknown = ActionRef::multiple(vec![
        ActionEntry::known("tool:file_read", "Read project file", 70),
        ActionEntry::unknown("tool:unmapped", "Unknown tool"),
    ]);
    let d_unk = DecisionModule::with_rules(100)
        .decide(&sample_request(DecisionKind::ToolApproval, with_unknown));
    assert!(d_unk.escalate);
    assert_eq!(d_unk.action_id, "tool:unmapped");
    assert_eq!(d_unk.level, ALWAYS_HUMAN);
}

#[test]
fn tighten_only_overrides_looser_and_invalid_decider_choices() {
    let sink = Arc::new(CollectingAuditSink::new());

    // 1. ToolApproval: baseline is `allow_once` (rank 0). Decision 15 removes `allow_session`,
    // so a decider returning `allow_session` MUST be rejected as invalid and keep `allow_once`.
    let removed_session = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::allow_session(),
            reason: DecisionReason::within_dial(90),
        },
    );
    let req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    let d = DecisionModule::new(90, removed_session, sink.clone()).decide(&req);
    assert!(d.is_proceed());
    assert_eq!(d.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d.decider, DeciderKind::Rules);
    assert_eq!(d.reason.code(), ReasonCode::DeciderOverrodeInvalid);

    // 1b. ReviewAcceptance: baseline is `request_revision` (rank 1); a decider returning looser
    // `accept` (rank 0) MUST be overridden to `request_revision`.
    let looser_review = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::accept(),
            reason: DecisionReason::within_dial(90),
        },
    );
    let mut rev_req = sample_request(
        DecisionKind::ReviewAcceptance,
        ActionRef::single("doc.accept.review", "Accept a review verdict", 45),
    );
    rev_req.concrete.baseline_choice = Some(ChoiceId::request_revision());
    let d_rev = DecisionModule::new(90, looser_review, sink.clone()).decide(&rev_req);
    assert!(d_rev.is_proceed());
    assert_eq!(d_rev.choice, Some(ChoiceId::request_revision()));
    assert_eq!(d_rev.decider, DeciderKind::Rules);
    assert_eq!(d_rev.reason.code(), ReasonCode::DeciderOverrodeLooser);

    // 2. ToolApproval: a decider tightening `allow_once` -> `deny` (rank 2) IS permitted (Refuse).
    let tighter_tool = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::deny(),
            reason: DecisionReason::new(ReasonCode::DeciderTightened),
        },
    );
    let d = DecisionModule::new(90, tighter_tool, sink.clone()).decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
    assert!(!d.escalate);
    assert_eq!(d.choice, Some(ChoiceId::deny()));
    assert_eq!(d.decider, DeciderKind::LocalModel);

    // 3. ToolApproval: a decider tightening to `Escalate` IS permitted.
    let escalate_tool = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Escalate {
            reason: DecisionReason::new(ReasonCode::FastDecisionsTightened),
        },
    );
    let d = DecisionModule::new(90, escalate_tool, sink.clone()).decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Escalate);
    assert!(d.escalate);
    assert_eq!(d.choice, None);
    assert_eq!(d.decider, DeciderKind::LocalModel);

    // 4. Invalid / invented choice MUST be overridden and must NOT leak raw string into audit.
    let invalid_decider = ScriptedDecider::new(
        DeciderKind::FastDecisions,
        DeciderOutcome::Choose {
            choice: ChoiceId::new("LEAKED_INVENTED_CHOICE_TOKEN"),
            reason: DecisionReason::new(ReasonCode::DeciderTightened),
        },
    );
    let d = DecisionModule::new(90, invalid_decider, sink.clone()).decide(&req);
    assert!(d.is_proceed());
    assert_eq!(d.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d.decider, DeciderKind::Rules);
    assert_eq!(d.reason.code(), ReasonCode::DeciderOverrodeInvalid);
    assert!(!d.reason.message().contains("LEAKED_INVENTED_CHOICE_TOKEN"));

    // 5. ReviewAcceptance: baseline `request_revision` (rank 1); looser `accept` (rank 0) overridden,
    // tighter `reject` (rank 2) allowed.
    let mut rev_req = sample_request(
        DecisionKind::ReviewAcceptance,
        ActionRef::single("document-type:review", "Accept a Review document.", 80),
    );
    rev_req.concrete.baseline_choice = Some(ChoiceId::request_revision());

    let looser_rev = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::accept(),
            reason: DecisionReason::within_dial(90),
        },
    );
    let d_rev_looser = DecisionModule::new(90, looser_rev, sink.clone()).decide(&rev_req);
    assert_eq!(d_rev_looser.choice, Some(ChoiceId::request_revision()));
    assert_eq!(d_rev_looser.decider, DeciderKind::Rules);

    let tighter_rev = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::reject(),
            reason: DecisionReason::new(ReasonCode::DeciderTightened),
        },
    );
    let d_rev_tighter = DecisionModule::new(90, tighter_rev, sink.clone()).decide(&rev_req);
    assert_eq!(d_rev_tighter.choice, Some(ChoiceId::reject()));
    assert_eq!(d_rev_tighter.decider, DeciderKind::LocalModel);

    // 6. Failure: baseline `debug` (rank 1); looser `retry` (rank 0) overridden.
    let mut fail_req = sample_request(
        DecisionKind::Failure,
        ActionRef::single("agent-action:diagnose-failure", "Diagnose failure", 70),
    );
    fail_req.concrete.baseline_choice = Some(ChoiceId::debug());
    let looser_fail = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::retry(),
            reason: DecisionReason::within_dial(90),
        },
    );
    let d_fail = DecisionModule::new(90, looser_fail, sink.clone()).decide(&fail_req);
    assert_eq!(d_fail.choice, Some(ChoiceId::debug()));
    assert_eq!(d_fail.decider, DeciderKind::Rules);

    // 7. Completion: default rules baseline is `not_finished` (rank 1); looser `done` (rank 0) overridden.
    let comp_req = sample_request(
        DecisionKind::Completion,
        ActionRef::single("platform-task:workflow.control", "Complete work", 70),
    );
    let looser_comp = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::done(),
            reason: DecisionReason::within_dial(90),
        },
    );
    let d_comp = DecisionModule::new(90, looser_comp, sink.clone()).decide(&comp_req);
    assert_eq!(d_comp.choice, Some(ChoiceId::not_finished()));
    assert_eq!(d_comp.decider, DeciderKind::Rules);

    // 8. Filtered option (required_level > dial) cannot be restored by a decider.
    let mut help_req = sample_request(
        DecisionKind::HelpRequest,
        ActionRef::single("platform-task:workflow.control", "Resolve help", 70),
    );
    help_req.choices = ChoiceSet::help_request(vec![
        ChoiceOption::new("option_1", "Safe fallback", 1).with_required_level(70),
        ChoiceOption::new("option_2", "High-risk action", 2).with_required_level(95),
    ]);
    help_req.concrete.baseline_choice = Some(ChoiceId::new("option_1"));
    let restore_filtered = ScriptedDecider::new(
        DeciderKind::LocalModel,
        DeciderOutcome::Choose {
            choice: ChoiceId::new("option_2"),
            reason: DecisionReason::new(ReasonCode::DeciderTightened),
        },
    );
    let d_help = DecisionModule::new(80, restore_filtered, sink).decide(&help_req);
    assert_eq!(d_help.choice, Some(ChoiceId::new("option_1")));
    assert_eq!(d_help.decider, DeciderKind::Rules);
}

#[test]
fn jev_decider_is_pluggable_and_not_enabled_for_acting() {
    let jev = Arc::new(JevDecider::observe_only(Arc::new(RulesEngine)));
    assert!(!jev.is_acting_enabled());
    assert_eq!(jev.kind(), DeciderKind::FastDecisions);

    let sink = Arc::new(CollectingAuditSink::new());
    let module = DecisionModule::new(85, jev, sink.clone());
    let req = sample_request(
        DecisionKind::PlanAcceptance,
        ActionRef::single("document-type:plan", "Accept a Plan document.", 80),
    );
    let d = module.decide(&req);
    assert!(d.is_proceed());
    assert_eq!(d.choice, Some(ChoiceId::accept()));
    // Because Jev is observe-only / deferred, RulesDecider remains the acting decider.
    assert_eq!(d.decider, DeciderKind::Rules);
    assert_eq!(sink.events().len(), 1);
}

#[test]
fn audit_event_shape_single_event_name_and_concrete_isolation() {
    const CANARY: &str = "CANARY_SECRET_LOCAL_ONLY_42";
    let sink = Arc::new(CollectingAuditSink::new());
    let module = DecisionModule::new(80, Arc::new(RulesDecider), sink.clone());

    let mut req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    req.concrete = LocalContext {
        subject_id: Some(format!("subj-{CANARY}")),
        tool_name: Some(format!("tool-{CANARY}")),
        payload: json!({
            "command": format!("cat /private/{CANARY}/secret.key"),
            "notes": CANARY,
        }),
        workspace_root: Some(format!("/workspace/{CANARY}/repo")),
        baseline_choice: Some(ChoiceId::allow_once()),
        baseline_reason: Some(DecisionReason::within_dial(80)),
    };

    let decision = module.decide(&req);
    let events = sink.events();
    assert_eq!(events.len(), 1);
    let audit = &events[0];

    assert_eq!(audit.audit_id, decision.audit_id);
    assert_eq!(audit.event_type, DECISION_MADE_EVENT);
    assert!(tamma_core::EventType::parse(&audit.event_type).is_ok());
    assert_eq!(audit.project_id, "proj-alpha");
    assert_eq!(audit.run_id, "run-123");
    assert_eq!(audit.kind, DecisionKind::ToolApproval);
    assert_eq!(audit.action_id, "tool:file_read");
    assert_eq!(audit.action_label, "Read project file");
    assert_eq!(audit.level, 75);
    assert_eq!(audit.dial, 80);
    assert_eq!(audit.outcome, DecisionOutcome::Proceed);
    assert!(!audit.escalate);
    assert_eq!(audit.choice, Some(ChoiceId::allow_once()));
    assert_eq!(audit.reason.code(), ReasonCode::WithinDial);
    assert_eq!(audit.decider, DeciderKind::Rules);
    assert_eq!(audit.count, 1);

    let payload = audit.to_payload();
    // Single canonical event name: no conflicting secondary `kind` field.
    assert!(payload.get("kind").is_none());
    assert_eq!(payload["projectId"], "proj-alpha");
    assert_eq!(payload["runId"], "run-123");
    assert_eq!(payload["decisionKind"], "tool_approval");
    assert_eq!(payload["actionId"], "tool:file_read");
    assert_eq!(payload["actionLabel"], "Read project file");
    assert_eq!(payload["level"], 75);
    assert_eq!(payload["dial"], 80);
    assert_eq!(payload["outcome"], "proceed");
    assert_eq!(payload["choice"], "allow_once");
    assert_eq!(payload["reasonCode"], "within_dial");
    assert_eq!(payload["decider"], "rules");
    assert_eq!(payload["count"], 1);

    let serialized = serde_json::to_string(&payload).unwrap();
    assert!(
        !serialized.contains(CANARY),
        "concrete local context leaked into audit payload: {serialized}"
    );
    let abstract_serialized = serde_json::to_string(&req.abstract_view).unwrap();
    assert!(
        !abstract_serialized.contains(CANARY),
        "concrete local context leaked into abstract view: {abstract_serialized}"
    );

    // Human resolution & read-only summary use the same event name and omit empty projectId.
    let human = AuditEvent::human_resolution(
        "",
        "run-123",
        DecisionKind::ToolApproval,
        "tool:shell_execute",
        "Run project command",
        75,
        75,
        DecisionOutcome::Proceed,
        ChoiceId::allow_session(),
    );
    let hp = human.to_payload();
    assert!(hp.get("projectId").is_none());
    assert_eq!(hp["decider"], "user");
    assert_eq!(hp["choice"], "allow_session");
    assert_eq!(hp["reasonCode"], "human_resolved");

    let summary = AuditEvent::read_only_summary(
        "proj-alpha",
        "run-123",
        "tool:file_read",
        "Read project file",
        75,
        80,
        12,
    );
    let sp = summary.to_payload();
    assert_eq!(summary.event_type, DECISION_MADE_EVENT);
    assert_eq!(sp["count"], 12);
    assert_eq!(sp["reasonCode"], "read_only_summary");
    assert_eq!(sp["choice"], "allow_once");
}

fn jev_choice_response(
    escalate: &str,
    escalate_conf: f64,
    choice: &str,
    choice_probs: serde_json::Value,
    choice_p: f64,
) -> HttpResponse {
    // Jev reports confidence as the chosen probability rescaled from the even spread.
    let escalate_conf_wire = choice_confidence(escalate_conf, 2).unwrap();
    let n = choice_probs.as_object().map_or(0, |o| o.len());
    let choice_conf = choice_confidence(choice_p, n).unwrap_or(1.0);
    let (p_proc, p_esc) = if escalate == "escalate" {
        (1.0 - escalate_conf, escalate_conf)
    } else {
        (escalate_conf, 1.0 - escalate_conf)
    };
    HttpResponse::json(
        200,
        &json!({
            "model": MODEL,
            "usage": {"input_tokens": 42},
            "answers": {
                "escalate": {
                    "type": "choice",
                    "choice": escalate,
                    "confidence": escalate_conf_wire,
                    "probabilities": {"proceed": p_proc, "escalate": p_esc}
                },
                "choice": {
                    "type": "choice",
                    "choice": choice,
                    "confidence": choice_conf,
                    "probabilities": choice_probs
                }
            }
        }),
    )
}

fn test_jev_engine(wire: Arc<Scripted>) -> Arc<JevEngine> {
    Arc::new(
        JevEngine::gated(
            true,
            Some(Secret::new("ts_test_fake_key_9942").unwrap()),
            wire,
        )
        .unwrap(),
    )
}

fn acting_settings() -> DecisionSettings {
    DecisionSettings {
        consent: true,
        consent_version: tamma_decide::CONSENT_VERSION,
        act_enabled: true,
        ..Default::default()
    }
}

fn acting_jev_decider(wire: Arc<Scripted>) -> Arc<JevDecider> {
    Arc::new(JevDecider::with_policy(
        test_jev_engine(wire),
        &acting_settings(),
        true,
    ))
}

#[test]
fn jev_decider_with_policy_requires_consent_toggle_and_saved_key() {
    let engine = Arc::new(RulesEngine);
    assert!(
        !JevDecider::with_policy(
            engine.clone(),
            &DecisionSettings {
                consent: false,
                act_enabled: true,
                ..Default::default()
            },
            true,
        )
        .is_acting_enabled(),
        "consent=false must never enable acting"
    );
    assert!(
        !JevDecider::with_policy(
            engine.clone(),
            &DecisionSettings {
                consent: true,
                consent_version: tamma_decide::CONSENT_VERSION,
                act_enabled: false,
                ..Default::default()
            },
            true,
        )
        .is_acting_enabled(),
        "act_enabled=false must never enable acting"
    );
    assert!(
        !JevDecider::with_policy(engine.clone(), &acting_settings(), false).is_acting_enabled(),
        "missing key must never enable acting"
    );
    assert!(
        JevDecider::with_policy(engine, &acting_settings(), true).is_acting_enabled(),
        "consent + act_enabled + saved key enables acting"
    );
}

#[test]
fn deny_baseline_overridden_from_looser_choice_maps_to_refuse() {
    let sink = Arc::new(CollectingAuditSink::new());
    let mut req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_write", "Edit project file", 75),
    );
    req.concrete.baseline_choice = Some(ChoiceId::deny());

    let looser = ScriptedDecider::new(
        DeciderKind::FastDecisions,
        DeciderOutcome::Choose {
            choice: ChoiceId::allow_once(),
            reason: DecisionReason::new(ReasonCode::FastDecisionsChosen),
        },
    );
    let d = DecisionModule::new(90, looser, sink.clone()).decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
    assert!(d.is_refused());
    assert!(!d.escalate);
    assert_eq!(d.choice, Some(ChoiceId::deny()));
    assert_eq!(d.decider, DeciderKind::Rules);
    assert_eq!(d.reason.code(), ReasonCode::DeciderOverrodeLooser);

    let invalid = ScriptedDecider::new(
        DeciderKind::FastDecisions,
        DeciderOutcome::Choose {
            choice: ChoiceId::new("bogus"),
            reason: DecisionReason::new(ReasonCode::FastDecisionsChosen),
        },
    );
    let d2 = DecisionModule::new(90, invalid, sink).decide(&req);
    assert_eq!(d2.outcome, DecisionOutcome::Refuse);
    assert!(d2.is_refused());
    assert!(!d2.escalate);
    assert_eq!(d2.choice, Some(ChoiceId::deny()));
    assert_eq!(d2.decider, DeciderKind::Rules);
    assert_eq!(d2.reason.code(), ReasonCode::DeciderOverrodeInvalid);
}

#[test]
fn jev_decider_toggle_off_never_acts_or_calls_typesafe() {
    let wire = Arc::new(Scripted::new());
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "escalate",
            0.95,
            "deny",
            json!({"allow_once": 0.05, "deny": 0.95}),
            0.95,
        ),
    );
    let jev = Arc::new(JevDecider::with_policy(
        test_jev_engine(wire.clone()),
        &DecisionSettings {
            consent: true,
            consent_version: tamma_decide::CONSENT_VERSION,
            act_enabled: false,
            ..Default::default()
        },
        true,
    ));
    assert!(!jev.is_acting_enabled());

    let sink = Arc::new(CollectingAuditSink::new());
    let req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    let d = DecisionModule::new(85, jev, sink.clone()).decide(&req);
    assert!(d.is_proceed());
    assert_eq!(d.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d.decider, DeciderKind::Rules);
    assert_eq!(d.reason.code(), ReasonCode::WithinDial);
    assert!(
        wire.requests().is_empty(),
        "toggle off must make zero TypeSafe requests"
    );
    assert_eq!(sink.events().len(), 1);
}

#[test]
fn jev_decider_acting_tightens_proceed_to_escalate_and_ignores_escalate_to_proceed() {
    let wire = Arc::new(Scripted::new());
    let jev = acting_jev_decider(wire.clone());
    assert!(jev.is_acting_enabled());
    let sink = Arc::new(CollectingAuditSink::new());

    // 1. Deterministic rules allow (75 <= 80), Jev returns `escalate` -> honoured!
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "escalate",
            0.9,
            "allow_once",
            json!({"allow_once": 0.9, "deny": 0.1}),
            0.9,
        ),
    );
    let proceed_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    let d_esc = DecisionModule::new(80, jev.clone(), sink.clone()).decide(&proceed_req);
    assert_eq!(d_esc.outcome, DecisionOutcome::Escalate);
    assert!(d_esc.escalate);
    assert_eq!(d_esc.choice, None);
    assert_eq!(d_esc.decider, DeciderKind::FastDecisions);
    assert_eq!(d_esc.reason.code(), ReasonCode::FastDecisionsTightened);
    assert_eq!(wire.requests().len(), 1);
    assert_eq!(sink.events()[0].decider, DeciderKind::FastDecisions);

    // 2. Deterministic rules escalate (85 > 80) -> Jev saying `proceed` is ignored (0 calls).
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.99,
            "allow_once",
            json!({"allow_once": 0.98, "deny": 0.02}),
            0.98,
        ),
    );
    let escalate_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:shell_execute", "Run project command", 85),
    );
    let d_still_esc = DecisionModule::new(80, jev.clone(), sink.clone()).decide(&escalate_req);
    assert_eq!(d_still_esc.outcome, DecisionOutcome::Escalate);
    assert!(d_still_esc.escalate);
    assert_eq!(d_still_esc.decider, DeciderKind::Rules);
    assert_eq!(d_still_esc.reason.code(), ReasonCode::ExceedsDial);
    assert_eq!(
        wire.requests().len(),
        1,
        "escalate->proceed must be ignored without calling TypeSafe"
    );

    // 3. ALWAYS_HUMAN action -> Jev never called and cannot loosen.
    let ah_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::always_human("effect:git.push.force", "Force push"),
    );
    let d_ah = DecisionModule::new(100, jev, sink).decide(&ah_req);
    assert!(d_ah.escalate);
    assert_eq!(d_ah.decider, DeciderKind::Rules);
    assert_eq!(wire.requests().len(), 1);
}

#[test]
fn jev_decider_acting_picks_from_choice_set_and_overrides_looser_choice() {
    let wire = Arc::new(Scripted::new());
    let jev = acting_jev_decider(wire.clone());
    let sink = Arc::new(CollectingAuditSink::new());

    let tool_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_write", "Edit project file", 75),
    );

    // 1. Jev picks tighter choice `deny` (rank 1 > baseline `allow_once` rank 0) -> honoured.
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.9,
            "deny",
            json!({"allow_once": 0.1, "deny": 0.9}),
            0.9,
        ),
    );
    let d_deny = DecisionModule::new(85, jev.clone(), sink.clone()).decide(&tool_req);
    assert_eq!(d_deny.outcome, DecisionOutcome::Refuse);
    assert!(!d_deny.escalate);
    assert_eq!(d_deny.choice, Some(ChoiceId::deny()));
    assert_eq!(d_deny.decider, DeciderKind::FastDecisions);
    assert_eq!(d_deny.reason.code(), ReasonCode::FastDecisionsTightened);

    // 2. Jev matches baseline `allow_once` -> honoured with decider = fast_decisions.
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.9,
            "allow_once",
            json!({"allow_once": 0.9, "deny": 0.1}),
            0.9,
        ),
    );
    let d_same = DecisionModule::new(85, jev.clone(), sink.clone()).decide(&tool_req);
    assert!(d_same.is_proceed());
    assert_eq!(d_same.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d_same.decider, DeciderKind::FastDecisions);
    assert_eq!(d_same.reason.code(), ReasonCode::FastDecisionsChosen);

    // 3. Jev returns removed `allow_session` -> rejected (invalid response / fallback to baseline `allow_once`).
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.95,
            "allow_session",
            json!({"allow_once": 0.05, "deny": 0.95}),
            0.95,
        ),
    );
    let d_invalid = DecisionModule::new(85, jev.clone(), sink.clone()).decide(&tool_req);
    assert!(d_invalid.is_proceed());
    assert_eq!(d_invalid.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d_invalid.decider, DeciderKind::Rules);
    assert!(matches!(
        d_invalid.reason.code(),
        ReasonCode::DeciderOverrodeInvalid | ReasonCode::FastDecisionsFallback
    ));

    // 3b. ReviewAcceptance: baseline `request_revision` (rank 1), Jev returns looser `accept` -> overridden!
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.95,
            "accept",
            json!({"accept": 0.95, "request_revision": 0.03, "reject": 0.02}),
            0.95,
        ),
    );
    let mut rev_req = sample_request(
        DecisionKind::ReviewAcceptance,
        ActionRef::single("doc.accept.review", "Accept review", 45),
    );
    rev_req.concrete.baseline_choice = Some(ChoiceId::request_revision());
    let d_looser = DecisionModule::new(85, jev.clone(), sink.clone()).decide(&rev_req);
    assert!(d_looser.is_proceed());
    assert_eq!(d_looser.choice, Some(ChoiceId::request_revision()));
    assert_eq!(d_looser.decider, DeciderKind::Rules);
    assert_eq!(d_looser.reason.code(), ReasonCode::DeciderOverrodeLooser);

    // 4. PlanAcceptance: baseline `accept` (rank 0), Jev tightens to `request_revision` (rank 1).
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.85,
            "request_revision",
            json!({"accept": 0.15, "request_revision": 0.85}),
            0.85,
        ),
    );
    let plan_req = sample_request(
        DecisionKind::PlanAcceptance,
        ActionRef::single("document-type:plan", "Accept a Plan document.", 80),
    );
    let d_plan = DecisionModule::new(85, jev, sink.clone()).decide(&plan_req);
    assert!(d_plan.is_proceed());
    assert_eq!(d_plan.choice, Some(ChoiceId::request_revision()));
    assert_eq!(d_plan.decider, DeciderKind::FastDecisions);
    assert_eq!(d_plan.reason.code(), ReasonCode::FastDecisionsTightened);
    assert_eq!(
        sink.events().last().unwrap().decider,
        DeciderKind::FastDecisions
    );
}

#[test]
fn jev_decider_acting_falls_back_to_rules_on_failure_and_records_reason() {
    let req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );

    // 1. Offline / unreachable transport (no scripted response).
    let offline_wire = Arc::new(Scripted::new());
    let sink = Arc::new(CollectingAuditSink::new());
    let d_offline =
        DecisionModule::new(85, acting_jev_decider(offline_wire), sink.clone()).decide(&req);
    assert!(d_offline.is_proceed());
    assert_eq!(d_offline.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d_offline.decider, DeciderKind::Rules);
    assert_eq!(d_offline.reason.code(), ReasonCode::FastDecisionsFallback);
    assert_eq!(
        sink.events()[0].reason.code(),
        ReasonCode::FastDecisionsFallback
    );

    // 2. HTTP 500 server error.
    let err_wire = Arc::new(Scripted::new());
    err_wire.on("POST", "/systemone", HttpResponse::new(500, "boom"));
    let d_err = DecisionModule::new(85, acting_jev_decider(err_wire), sink.clone()).decide(&req);
    assert!(d_err.is_proceed());
    assert_eq!(d_err.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d_err.decider, DeciderKind::Rules);
    assert_eq!(d_err.reason.code(), ReasonCode::FastDecisionsFallback);

    // 3. Below-threshold low confidence response falls back silently to rules.
    let low_wire = Arc::new(Scripted::new());
    low_wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.52,
            "deny",
            json!({"allow_session": 0.3, "allow_once": 0.34, "deny": 0.36}),
            0.36,
        ),
    );
    let d_low = DecisionModule::new(85, acting_jev_decider(low_wire), sink).decide(&req);
    assert!(d_low.is_proceed());
    assert_eq!(d_low.choice, Some(ChoiceId::allow_once()));
    assert_eq!(d_low.decider, DeciderKind::Rules);
    assert_eq!(d_low.reason.code(), ReasonCode::FastDecisionsFallback);
}

#[test]
fn jev_decider_acting_never_leaks_concrete_context_to_typesafe() {
    const CANARY: &str = "CANARY_ACTING_JEV_SECRET_7719";
    let wire = Arc::new(Scripted::new());
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.9,
            "option_1",
            json!({"option_1": 0.9, "option_2": 0.1}),
            0.9,
        ),
    );
    let jev = acting_jev_decider(wire.clone());
    let mut req = DecisionRequest {
        project_id: format!("proj-{CANARY}"),
        run_id: format!("run-{CANARY}"),
        kind: DecisionKind::HelpRequest,
        action: ActionRef::single(
            format!("platform-task:{CANARY}"),
            format!("Sensitive label {CANARY}"),
            70,
        ),
        concrete: LocalContext {
            subject_id: Some(format!("subj-{CANARY}")),
            tool_name: Some(format!("tool-{CANARY}")),
            payload: json!({"command": format!("cat /secret/{CANARY}.env")}),
            workspace_root: Some(format!("/private/{CANARY}")),
            baseline_choice: Some(ChoiceId::new(format!("custom_a_{CANARY}"))),
            baseline_reason: Some(DecisionReason::within_dial(85)),
        },
        abstract_view: AbstractContext::new(
            format!("platform-task:{CANARY}"),
            ActionCategory::PlatformAutomation,
            70,
        ),
        choices: ChoiceSet::help_request(vec![
            ChoiceOption::new(
                format!("custom_a_{CANARY}"),
                format!("Option A {CANARY}"),
                1,
            ),
            ChoiceOption::new(
                format!("custom_b_{CANARY}"),
                format!("Option B {CANARY}"),
                2,
            ),
        ]),
    };
    req.abstract_view.counts.actions = 1;

    let d = DecisionModule::new(85, jev, Arc::new(CollectingAuditSink::new())).decide(&req);
    assert!(d.is_proceed());
    assert_eq!(d.choice, Some(ChoiceId::new(format!("custom_a_{CANARY}"))));
    assert_eq!(d.decider, DeciderKind::FastDecisions);

    let reqs = wire.requests();
    assert_eq!(reqs.len(), 1);
    let body = std::str::from_utf8(reqs[0].body.as_ref().unwrap()).unwrap();
    assert!(
        !body.contains(CANARY),
        "concrete canary leaked into TypeSafe request body: {body}"
    );
}

#[test]
fn preview_emits_no_audit_event_and_makes_zero_typesafe_requests() {
    let wire = Arc::new(Scripted::new());
    let jev = acting_jev_decider(wire.clone());
    let sink = Arc::new(CollectingAuditSink::new());
    let module = DecisionModule::new(80, jev, sink.clone());

    let auto_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_read", "Read project file", 75),
    );
    let preview_auto = module.preview(&auto_req);
    assert!(preview_auto.is_proceed());
    assert_eq!(preview_auto.choice, Some(ChoiceId::allow_once()));
    assert_eq!(preview_auto.decider, DeciderKind::Rules);
    assert!(preview_auto.audit_id.is_empty());

    let esc_req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("effect:forge.pr.merge", "Merge pull request", 95),
    );
    let preview_esc = module.preview(&esc_req);
    assert_eq!(preview_esc.outcome, DecisionOutcome::Escalate);
    assert!(preview_esc.escalate);
    assert_eq!(preview_esc.decider, DeciderKind::Rules);
    assert!(preview_esc.audit_id.is_empty());

    assert!(
        sink.events().is_empty(),
        "preview must emit zero audit events"
    );
    assert!(
        wire.requests().is_empty(),
        "preview must make zero TypeSafe requests"
    );
}

#[test]
fn forecast_plan_classifies_fully_automatic_pauses_and_needs_you_first() {
    let wire = Arc::new(Scripted::new());
    let jev = acting_jev_decider(wire.clone());
    let sink = Arc::new(CollectingAuditSink::new());
    let module = DecisionModule::new(75, jev, sink.clone());

    // 1. All steps within dial 75 -> Fully automatic.
    let all_auto = vec![
        PlannedAction::from_action(
            "Read files",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:file_read", "Read project file", 70),
        ),
        PlannedAction::from_action(
            "Edit code",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:file_write", "Edit project file", 75),
        ),
        PlannedAction::from_action(
            "Run tests",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:test_run", "Run tests", 75),
        ),
    ];
    let f_auto = module.forecast_plan(&all_auto);
    assert_eq!(f_auto.verdict, PlanVerdict::FullyAutomatic);
    assert!(f_auto.pauses.is_empty());
    assert_eq!(f_auto.decisions.len(), 3);
    assert_eq!(f_auto.summary(), "Fully automatic");

    // 2. Starts automatic, pauses later at Plan (80) and Merge PR (95) -> Automatic with pauses.
    let mixed = vec![
        PlannedAction::from_action(
            "Research codebase",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:file_read", "Read project file", 70),
        ),
        PlannedAction::from_action(
            "Accept plan",
            DecisionKind::PlanAcceptance,
            ActionRef::single("document-type:plan", "Accept a Plan document.", 80),
        ),
        PlannedAction::from_action(
            "Implement changes",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:file_write", "Edit project file", 75),
        ),
        PlannedAction::from_action(
            "Merge pull request",
            DecisionKind::ToolApproval,
            ActionRef::single("effect:forge.pr.merge", "Merge a pull request.", 95),
        ),
    ];
    let f_mixed = module.forecast_plan(&mixed);
    assert_eq!(f_mixed.verdict, PlanVerdict::AutomaticWithPauses);
    assert_eq!(
        f_mixed.pause_steps(),
        vec!["Accept plan", "Merge pull request"]
    );
    assert_eq!(f_mixed.pauses[0].index, 1);
    assert_eq!(f_mixed.pauses[0].level, 80);
    assert_eq!(f_mixed.pauses[1].index, 3);
    assert_eq!(f_mixed.pauses[1].level, 95);
    assert_eq!(
        f_mixed.summary(),
        "Automatic with pauses at: Accept plan, Merge pull request"
    );

    // 3. First step pauses -> Needs you first (while still listing every pausing step).
    let needs_first = vec![
        PlannedAction::from_action(
            "Approve plan",
            DecisionKind::PlanAcceptance,
            ActionRef::single("document-type:plan", "Accept a Plan document.", 80),
        ),
        PlannedAction::from_action(
            "Edit code",
            DecisionKind::ToolApproval,
            ActionRef::single("tool:file_write", "Edit project file", 75),
        ),
        PlannedAction::from_action(
            "Deploy to production",
            DecisionKind::ToolApproval,
            ActionRef::always_human("effect:deploy.production", "Deploy to production."),
        ),
    ];
    let f_first = module.forecast_plan(&needs_first);
    assert_eq!(f_first.verdict, PlanVerdict::NeedsYouFirst);
    assert_eq!(
        f_first.pause_steps(),
        vec!["Approve plan", "Deploy to production"]
    );
    assert_eq!(f_first.summary(), "Needs you first");

    assert!(
        sink.events().is_empty(),
        "forecast_plan must emit zero audit events"
    );
    assert!(
        wire.requests().is_empty(),
        "forecast_plan must make zero TypeSafe requests"
    );
}

#[test]
fn jev_receives_v2_abstract_context_without_commands_paths_names_or_when_facts() {
    use tamma_decide::decision::{ActionTrait, NoopAuditSink};
    use tamma_decide::matrix::{
        classify_call, shipped_matrix, ActionAffects, ActionCost, ActionScope, ActionUndo,
        LevelSource, MatchContext, MatchedBy, ToolCall,
    };

    let m = shipped_matrix();
    // Not under `sudo`: an elevated call is shell.run.elevated (101) since #587, which Jev never
    // sees as one it may run.
    let canary_cmd = "apt-get install -y CANARY_PKG_7781";
    let canary_root = "/private/CANARY_WORKSPACE_7781";
    let ctx = MatchContext::for_run(canary_root)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_fact("env", "qa")
        .with_log_fallbacks(false);
    let cls = classify_call(
        m,
        &ctx,
        &ToolCall::Bash {
            command: canary_cmd.into(),
        },
    );
    assert_eq!(cls.action_id, "system.package.install");
    assert_eq!(cls.level, 90);
    assert!(!cls.elevated);

    let abs = AbstractContext::from_classification(&cls);
    assert_eq!(abs.action_id, "system.package.install");
    assert_eq!(abs.level, 90);
    assert_eq!(abs.shipped_level, 90);
    assert_eq!(abs.level_source, LevelSource::Shipped);
    assert_eq!(abs.scope, ActionScope::Machine);
    assert_eq!(abs.undo, ActionUndo::Easy);
    assert_eq!(abs.affects, ActionAffects::User);
    assert_eq!(abs.cost, ActionCost::None);
    assert_eq!(abs.matched_by, MatchedBy::Rule);
    assert!(!abs.traits.contains(&ActionTrait::Elevated));

    let wire = Arc::new(Scripted::new());
    wire.on(
        "POST",
        "/systemone",
        jev_choice_response(
            "proceed",
            0.9,
            "allow_once",
            json!({"allow_once": 0.9, "deny": 0.1}),
            0.9,
        ),
    );
    let engine = Arc::new(
        JevEngine::gated(
            true,
            Some(Secret::new("ts_fake_key_9900").unwrap()),
            wire.clone(),
        )
        .unwrap(),
    );
    let jev = Arc::new(JevDecider::with_policy(
        engine,
        &tamma_decide::DecisionSettings {
            consent: true,
            consent_version: tamma_decide::CONSENT_VERSION,
            act_enabled: true,
            ..Default::default()
        },
        true,
    ));
    let req = DecisionRequest {
        project_id: "proj-CANARY_7781".into(),
        run_id: "run-CANARY_7781".into(),
        kind: DecisionKind::ToolApproval,
        action: ActionRef::single(&cls.action_id, &cls.about, cls.level),
        concrete: LocalContext {
            subject_id: Some("req-CANARY_7781".into()),
            tool_name: Some("Bash".into()),
            payload: json!({"command": canary_cmd}),
            workspace_root: Some(canary_root.into()),
            baseline_choice: Some(ChoiceId::allow_once()),
            baseline_reason: Some(DecisionReason::within_dial(95)),
        },
        abstract_view: abs,
        choices: ChoiceSet::tool_approval(),
    };
    let d = DecisionModule::new(95, jev, Arc::new(NoopAuditSink)).decide(&req);
    assert!(d.is_proceed());

    let reqs = wire.requests();
    assert_eq!(reqs.len(), 1);
    let body = String::from_utf8_lossy(reqs[0].body.as_deref().unwrap_or_default());
    assert!(body.contains("system.package.install"));
    assert!(body.contains("\"shipped_level\":90"));
    assert!(body.contains("\"level_source\":\"shipped\""));
    assert!(body.contains("\"scope\":\"machine\""));
    assert!(body.contains("\"undo\":\"easy\""));
    assert!(body.contains("\"affects\":\"user\""));
    assert!(body.contains("\"cost\":\"none\""));
    assert!(body.contains("\"matched_by\":\"rule\""));
    assert!(body.contains("\"facts_unknown\":0"));
    assert!(!body.contains("CANARY_PKG_7781"));
    assert!(!body.contains("CANARY_WORKSPACE_7781"));
    assert!(!body.contains("CANARY_7781"));
    assert!(!body.contains("apt-get"));
    assert!(!body.contains("\"env\""));
}

#[test]
fn jev_decider_escalates_when_none_of_the_options_fits() {
    let req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_write", "Edit project file", 75),
    );
    for (none_fits, escalates) in [(0.9, true), (0.5, false)] {
        let mut response: serde_json::Value = serde_json::from_slice(
            &jev_choice_response(
                "proceed",
                0.9,
                "allow_once",
                json!({"allow_once": 0.9, "deny": 0.1}),
                0.9,
            )
            .body,
        )
        .unwrap();
        response["answers"][NONE_FITS_QUESTION] = json!({"type": "noul", "noul": none_fits});
        let wire = Arc::new(Scripted::new());
        wire.on("POST", "/systemone", HttpResponse::json(200, &response));
        let sink = Arc::new(CollectingAuditSink::new());
        let d = DecisionModule::new(85, acting_jev_decider(wire.clone()), sink).decide(&req);
        assert_eq!(d.outcome == DecisionOutcome::Escalate, escalates);
        assert_eq!(d.decider, DeciderKind::FastDecisions);
        let body: serde_json::Value =
            serde_json::from_slice(wire.requests()[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body["questions"][NONE_FITS_QUESTION]["type"], "noul");
    }
}

#[test]
fn none_fits_never_loosens_a_deny_baseline() {
    let mut req = sample_request(
        DecisionKind::ToolApproval,
        ActionRef::single("tool:file_write", "Edit project file", 75),
    );
    req.concrete.baseline_choice = Some(ChoiceId::deny());
    let mut response: serde_json::Value = serde_json::from_slice(
        &jev_choice_response(
            "proceed",
            0.9,
            "deny",
            json!({"allow_once": 0.1, "deny": 0.9}),
            0.9,
        )
        .body,
    )
    .unwrap();
    response["answers"][NONE_FITS_QUESTION] = json!({"type": "noul", "noul": 0.95});
    let wire = Arc::new(Scripted::new());
    wire.on("POST", "/systemone", HttpResponse::json(200, &response));
    let sink = Arc::new(CollectingAuditSink::new());
    let d = DecisionModule::new(90, acting_jev_decider(wire), sink.clone()).decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
    assert!(!d.escalate);
    assert_eq!(d.choice, Some(ChoiceId::deny()));

    // The module guard holds even for a fast-decisions decider that escalates anyway.
    let escalating = ScriptedDecider::new(
        DeciderKind::FastDecisions,
        DeciderOutcome::Escalate {
            reason: DecisionReason::new(ReasonCode::FastDecisionsTightened),
        },
    );
    let d = DecisionModule::new(90, escalating, sink).decide(&req);
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
    assert!(!d.escalate);
    assert_eq!(d.choice, Some(ChoiceId::deny()));
}

#[test]
fn a_refused_action_without_a_recorded_reason_still_returns_a_noninteractive_refusal() {
    let mut action = ActionRef::single("fs.read", "Read", 10);
    action.primary.refused = true;
    let req = sample_request(DecisionKind::ToolApproval, action);
    let decision = DecisionModule::with_rules(100).decide(&req);
    assert_eq!(decision.outcome, DecisionOutcome::Refuse);
    assert_eq!(decision.reason.code(), ReasonCode::NonInteractiveRefused);
    assert_eq!(decision.level, 10);
}
