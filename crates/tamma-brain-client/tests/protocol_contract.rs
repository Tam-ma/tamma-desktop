//! Check the boundary between server JSON, the typed protocol and daemon-facing errors.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_brain_client::{protocol::*, requirements::start_request, BrainClientError};

// A new variant must join the cases even when serde can already round-trip it.
macro_rules! variants {
    ($ty:ident: $($v:ident),+ $(,)?) => {{
        let cases = [$($ty::$v),+];
        for case in cases {
            match case { $($ty::$v => ()),+ }
        }
        cases
    }};
}

#[test]
fn server_errors_retain_identity_and_retry_semantics_for_daemon_callers() {
    for code in variants!(ErrorCode: BadRequest, Unauthorized, Forbidden, NotFound,
        UnknownInstance, InvalidRunToken, RunTokenExpired, ReplayDetected, StaleStep,
        Conflict, InstanceFinished, NotARoot, PayloadTooLarge, RateLimited, Internal,
        Unavailable, EntitlementTammaAiRequired, WorkflowVersionRetired, WorkflowNotAvailable,
        CellPoolMismatch, CellUnavailable, CellUpstreamError)
    {
        let wire = serde_json::to_value(code).unwrap();
        assert_eq!(wire, code.as_str());
        let body: ApiErrorBody = serde_json::from_value(json!({
            "message":"fixture error", "code": wire, "retry_after_ms": 375
        }))
        .unwrap();
        let error = BrainClientError::Api {
            code: Some(body.code),
            message: body.message,
            status: 503,
            retry_after_ms: body.retry_after_ms,
        };
        let name = wire.as_str().unwrap();
        assert_eq!(
            error.stable_code(),
            if name.contains('.') {
                name.to_owned()
            } else {
                format!("BRAIN.{}", name.to_uppercase())
            }
        );
        assert_eq!(error.retry_after_ms(), Some(375));
        assert_eq!(error.http_status(), Some(503));
        assert_eq!(error.code(), Some(code));
        assert_eq!(
            error.is_transient(),
            matches!(
                code,
                ErrorCode::Unavailable | ErrorCode::RateLimited | ErrorCode::CellUnavailable
            )
        );
        assert_eq!(
            error.is_run_missing(),
            matches!(code, ErrorCode::NotFound | ErrorCode::UnknownInstance)
        );
    }
}

#[test]
fn context_bounds_apply_to_each_id_in_unicode_characters() {
    let baseline = RunContext {
        device_id: "d".into(),
        thread_id: "t".into(),
        project_id: None,
        request_id: None,
        origin: RunOrigin::Chat,
    };
    assert!(baseline.is_bounded());
    for field in ["device_id", "thread_id", "project_id", "request_id"] {
        for (value, valid) in [
            (String::new(), false),
            ("tab\there".into(), false),
            ("界".repeat(limits::MAX_RUN_CONTEXT_FIELD_CHARS), true),
            ("界".repeat(limits::MAX_RUN_CONTEXT_FIELD_CHARS + 1), false),
        ] {
            let mut wire = serde_json::to_value(&baseline).unwrap();
            wire[field] = json!(value);
            let context: RunContext = serde_json::from_value(wire).unwrap();
            assert_eq!(context.is_bounded(), valid, "{field}");
        }
    }
}

#[test]
fn requirements_starts_preserve_origin_ids_and_retry_key_on_the_wire() {
    for origin in variants!(RunOrigin: Chat, Issue, Connector) {
        let context = RunContext {
            device_id: "device".into(),
            thread_id: "thread".into(),
            project_id: Some("project".into()),
            request_id: Some("request".into()),
            origin,
        };
        let request = start_request(context.clone(), "retry");
        let body = serde_json::to_value(request).unwrap();
        assert_eq!(
            body,
            json!({"workflow_id":"desktop-requirements","protocol_version":"v2",
            "capabilities":["optional_max_turns"],
            "client_request_id":"retry","run_context":context,"issue":{"title":"Desktop request","summary":"","labels":[]}})
        );
    }
}

#[test]
fn mixed_version_provider_turn_decodes_both_old_and_new_gateways() {
    use tamma_brain_client::protocol::{
        capabilities_for, ExactCall, ModelTier, Role, CAPABILITY_OPTIONAL_MAX_TURNS,
    };

    // New Desktop advertises `optional_max_turns` on v2 starts so new gateways omit `max_turns`.
    let caps = capabilities_for(Some("v2")).expect("v2 capabilities");
    assert!(caps.iter().any(|c| c == CAPABILITY_OPTIONAL_MAX_TURNS));

    // New Desktop × Old Gateway (always sends `max_turns` integer): decodes cleanly.
    let from_old_gateway: ExactCall = serde_json::from_value(json!({
        "type": "provider_turn",
        "role": "planner",
        "tier": "frontier",
        "allowed_tools": ["read", "grep", "glob"],
        "max_turns": 24,
    }))
    .unwrap();
    assert_eq!(
        from_old_gateway,
        ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Frontier,
            allowed_tools: vec!["read".into(), "grep".into(), "glob".into()],
            max_turns: Some(24),
            skill: None,
        }
    );

    // New Desktop × New Gateway (omits `max_turns`): decodes cleanly as `None`.
    let from_new_gateway: ExactCall = serde_json::from_value(json!({
        "type": "provider_turn",
        "role": "planner",
        "tier": "frontier",
        "allowed_tools": ["read", "grep", "glob"],
    }))
    .unwrap();
    assert_eq!(
        from_new_gateway,
        ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Frontier,
            allowed_tools: vec!["read".into(), "grep".into(), "glob".into()],
            max_turns: None,
            skill: None,
        }
    );
}

#[test]
fn protocol_enum_names_match_the_strings_persisted_and_parsed_locally() {
    for tier in variants!(SeatTier: Free, Pro, Team, Enterprise) {
        assert_eq!(serde_json::to_value(tier).unwrap(), tier.as_str());
        assert_eq!(SeatTier::parse(tier.as_str()), Some(tier));
    }
    for outcome in variants!(ActionOutcome: Done, NeedsApproval, Denied) {
        assert_eq!(serde_json::to_value(outcome).unwrap(), outcome.as_str());
        assert_eq!(ActionOutcome::parse(outcome.as_str()), Some(outcome));
    }
    for role in variants!(Role: Orchestrator, ProductOwner, Developer, Devops, Sre, Tester,
        Architect, Reviewer, Pentester, TechWriter, UxDesigner, Researcher, Dba, ScrumMaster,
        Support, Planner, Implementer, Repairer)
    {
        assert_eq!(serde_json::to_value(role).unwrap(), role.as_str());
    }
    for child in variants!(ChildOutcome: Completed, Escalated, Halted) {
        assert_eq!(serde_json::to_value(child).unwrap(), child.as_str());
    }
    for halt in variants!(HaltCode: StepBudgetExhausted, RunExpired, PolicyViolation, WaitExpired, Cancelled)
    {
        assert_eq!(serde_json::to_value(halt).unwrap(), halt.as_str());
    }
    for unknown in ["", "unknown", "DONE"] {
        assert_eq!(SeatTier::parse(unknown), None);
        assert_eq!(ActionOutcome::parse(unknown), None);
    }
}

#[test]
fn workflow_enum_values_decode_the_servers_spelling_and_encode_it_on_reply() {
    macro_rules! wire {
        ($ty:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
            for value in [$($ty::$variant),+] {
                let expected = match value { $($ty::$variant => $label),+ };
                assert_eq!(serde_json::from_value::<$ty>(json!(expected)).unwrap(), value);
                assert_eq!(serde_json::to_value(value).unwrap(), expected);
            }
            assert!(serde_json::from_value::<$ty>(json!("unknown_variant")).is_err());
        };
    }
    wire!(CellPool { Desktop => "desktop", Saas => "saas" });
    wire!(ModelTier { Fast => "fast", Balanced => "balanced", Frontier => "frontier" });
    wire!(ReceiptStatus {
        Succeeded => "succeeded", Failed => "failed", NeedsRevision => "needs_revision",
        Blocked => "blocked"
    });
    wire!(DocumentKind {
        Plan => "plan", Patch => "patch", Review => "review", TestReport => "test_report",
        Summary => "summary", Other => "other"
    });
    wire!(RequirementsVerdict { Proceed => "proceed", Clarify => "clarify", Escalate => "escalate" });
    wire!(HumanWaitKind {
        Question => "question", PlanDecision => "plan_decision", ActionApproval => "action_approval",
        Escalation => "escalation"
    });
    wire!(AnsweredBy { Auto => "auto", User => "user" });
    wire!(ResumeState { Suspended => "suspended", Interrupted => "interrupted" });
    wire!(RunOutcome {
        Succeeded => "succeeded", NotDelivered => "not_delivered", Escalated => "escalated",
        Halted => "halted", WaitExpired => "wait_expired"
    });
    wire!(WaitingFor { Human => "human", Step => "step", Children => "children" });
    wire!(EvaluateKind { Ambiguity => "ambiguity", PlanCritique => "plan_critique", Gate => "gate" });
    wire!(AutonomyLevel { Supervised => "supervised", Guided => "guided", Autonomous => "autonomous" });
    wire!(GateVerdict { Pass => "pass", Revise => "revise", Escalate => "escalate" });
}

/// D15-1: the 15 canonical roles round-trip on the wire, each the same name as
/// `tamma_core::roles::CanonicalRole`.
#[test]
fn all_fifteen_canonical_roles_round_trip_on_the_wire() {
    use tamma_core::roles::CanonicalRole;
    let canonical: Vec<Role> = Role::ALL_CANONICAL.to_vec();
    assert_eq!(canonical.len(), 15);
    for (role, core) in canonical.iter().zip(CanonicalRole::ALL) {
        let wire = serde_json::to_value(role).unwrap();
        assert_eq!(wire, core.as_str());
        assert_eq!(serde_json::from_value::<Role>(wire).unwrap(), *role);
        assert_eq!(role.canonical(), core);
        assert!(!role.is_legacy());
        assert_eq!(Role::from(core), *role);
    }
}

/// D15-1: a v1/v2 run still names `planner`, `implementer` and `repairer`; each keeps its own
/// wire name (the run's step semantics) and routes as its canonical role.
#[test]
fn v1_wire_roles_are_read_and_map_to_their_canonical_role() {
    use tamma_core::roles::CanonicalRole;
    for (name, role, canonical) in [
        ("planner", Role::Planner, CanonicalRole::Architect),
        ("implementer", Role::Implementer, CanonicalRole::Developer),
        ("repairer", Role::Repairer, CanonicalRole::Developer),
    ] {
        let parsed: Role = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(parsed, role);
        assert!(parsed.is_legacy());
        assert_eq!(parsed.canonical(), canonical);
        assert_eq!(serde_json::to_value(parsed).unwrap(), name);
    }
}

/// D15-1: an active directive that names `triager` (or any unknown role) is refused, on the
/// step's role and on a provider turn's role alike.
#[test]
fn an_active_directive_naming_triager_or_an_unknown_role_is_rejected() {
    let directive = |role: &str, call_role: &str| {
        json!({
            "step_id": "s-1", "step_seq": 1, "stage_id": "triage", "pack_version": "p",
            "workflow_version": "1", "role": role, "recommended_tier": "balanced",
            "compiled_brief": "b", "acceptance_checks": [],
            "exact_calls": [{"type": "provider_turn", "role": call_role, "tier": "balanced",
                "allowed_tools": [], "max_turns": 1}],
            "max_retries": 0, "directive_hash": "h", "expires_at_ms": 1, "watermark_id": "w"
        })
    };
    assert!(
        serde_json::from_value::<StepDirective>(directive("product_owner", "product_owner"))
            .is_ok()
    );
    for bad in ["triager", "lead", "chat", "analyst", "security", "nobody"] {
        assert!(
            serde_json::from_value::<StepDirective>(directive(bad, "orchestrator")).is_err(),
            "step role {bad} must be rejected"
        );
        assert!(
            serde_json::from_value::<StepDirective>(directive("orchestrator", bad)).is_err(),
            "turn role {bad} must be rejected"
        );
    }
}

/// D15-1 / D15-2: a step's receipt carries the role its AI turn was admitted as on the wire,
/// and a bookkeeping step (no provider turn) omits `executed_role` (`None`).
#[test]
fn receipts_take_the_admitted_role_from_the_turn_and_none_for_bookkeeping() {
    use tamma_brain_client::driver::{build_receipt, CallOutcome, CallStatus};
    use tamma_brain_client::triage::build_desktop_triage_receipt;
    use tamma_core::roles::CanonicalRole;
    let turn = |role| CallOutcome {
        status: CallStatus::Succeeded,
        executed_role: role,
        ..Default::default()
    };
    let ai = build_receipt(vec![turn(None), turn(Some(CanonicalRole::ProductOwner))]);
    assert_eq!(ai.executed_role, Some(CanonicalRole::ProductOwner));
    assert_eq!(
        serde_json::to_value(&ai).unwrap()["executed_role"],
        "product_owner"
    );
    let bookkeeping = build_receipt(vec![turn(None)]);
    assert_eq!(bookkeeping.executed_role, None);
    assert!(serde_json::to_value(&bookkeeping)
        .unwrap()
        .get("executed_role")
        .is_none());

    let triage_ai = build_desktop_triage_receipt(
        "decision.draft",
        vec![turn(Some(CanonicalRole::ProductOwner))],
    );
    assert_eq!(triage_ai.executed_role, Some(CanonicalRole::ProductOwner));
    assert_eq!(
        serde_json::to_value(&triage_ai).unwrap()["executed_role"],
        "product_owner"
    );

    // Bookkeeping stages omit `executed_role` even if an outcome set one.
    for stage in [
        "triage.mark",
        "split.create",
        "labels.write",
        "triage.unmark",
    ] {
        let bk = build_desktop_triage_receipt(stage, vec![turn(Some(CanonicalRole::Orchestrator))]);
        assert_eq!(bk.executed_role, None, "{stage}");
        assert!(
            serde_json::to_value(&bk)
                .unwrap()
                .get("executed_role")
                .is_none(),
            "{stage}"
        );
    }
}

/// D15-2 & D15-2b: `StepDirective` decodes optional `review_vote`, `output_schema`, and
/// Brain-supplied `labels`, staying backward compatible when older Brain servers omit them.
#[test]
fn step_directive_decodes_review_vote_output_schema_and_labels() {
    let base = json!({
        "step_id": "s-1", "step_seq": 1, "stage_id": "decision.review.pentester",
        "pack_version": "p", "workflow_version": "3", "role": "pentester",
        "recommended_tier": "frontier", "compiled_brief": "review",
        "acceptance_checks": [], "exact_calls": [], "max_retries": 2,
        "directive_hash": "h", "expires_at_ms": 1, "watermark_id": "w"
    });
    // Pre-D15-2 directive omitting optional fields.
    let legacy: StepDirective = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(legacy.review_vote, None);
    assert_eq!(legacy.output_schema, None);
    assert!(legacy.labels.is_empty());
    assert!(!legacy.is_review_vote());
    assert!(legacy.is_review_operation(Role::Pentester));

    // D15-2 review-vote directive on a specialist role.
    let mut vote = base.clone();
    vote["review_vote"] = json!(true);
    vote["output_schema"] = json!("review_vote");
    let vote_d: StepDirective = serde_json::from_value(vote).unwrap();
    assert!(vote_d.is_review_vote());
    assert!(vote_d.is_review_operation(Role::Pentester));
    assert!(vote_d.is_review_operation(Role::Devops));

    // D15-2b labels.write directive carrying Brain-supplied final labels.
    let mut labels = base;
    labels["stage_id"] = json!("labels.write");
    labels["role"] = json!("orchestrator");
    labels["labels"] = json!(["tamma:backend-bug", "tamma:p1", "tamma:auto"]);
    let labels_d: StepDirective = serde_json::from_value(labels).unwrap();
    assert_eq!(
        labels_d.labels,
        vec!["tamma:backend-bug", "tamma:p1", "tamma:auto"]
    );
}
