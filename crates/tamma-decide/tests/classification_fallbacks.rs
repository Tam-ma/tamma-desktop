#![allow(clippy::unwrap_used)]
use tamma_decide::decision::ActionTrait;
use tamma_decide::matrix::{
    classify_call, classify_step, shipped_matrix, MatchContext, MatchedBy, ToolCall,
};

#[test]
fn missing_rules_use_the_configured_fallback_then_require_a_person_if_it_is_absent() {
    let mut catalog = shipped_matrix().clone();
    for action in &mut catalog.actions {
        action.match_rules.clear();
    }
    let context = MatchContext::default();
    for (key, call) in [
        (
            "WebFetch",
            ToolCall::WebFetch {
                url: "https://example.org".into(),
                has_body: false,
            },
        ),
        ("WebFetch", ToolCall::WebSearch),
        (
            "mcp",
            ToolCall::Mcp {
                tool_name: "fixture.lookup".into(),
            },
        ),
    ] {
        let fallback_id = catalog.fallback[key].clone();
        let result = classify_call(&catalog, &context, &call);
        assert_eq!(result.action_id, fallback_id);
        assert_eq!(result.matched_by, MatchedBy::Fallback);
        catalog.fallback.remove(key);
        let unknown = classify_call(&catalog, &context, &call);
        assert_eq!(unknown.action_id, "unknown");
        assert!(unknown.traits.contains(&ActionTrait::AlwaysHuman));
        assert_eq!(unknown.level, 101);
        catalog.fallback.insert(key.to_owned(), fallback_id);
    }
}

#[test]
fn a_compound_fallback_records_the_tool_kind_and_total_parts_for_the_activity_view() {
    let ctx = MatchContext::default()
        .with_sandbox_verified(true)
        .with_log_fallbacks(true);
    let calls = [
        ToolCall::ActionId {
            id: "fs.read".into(),
        },
        ToolCall::Mcp {
            tool_name: "fixture.lookup".into(),
        },
    ];
    let result = classify_step(shipped_matrix(), &ctx, &calls);
    assert!(result.traits.contains(&ActionTrait::Compound));
    let wire = serde_json::to_value(result.fallback_hit.unwrap()).unwrap();
    assert_eq!(wire["action_id"], "mcp.unclassified");
    assert_eq!(wire["parts"], 2);
    assert_eq!(wire["level"], result.level);
    assert_eq!(
        wire["tool_kind"],
        serde_json::to_value(calls[1].tool_kind()).unwrap()
    );
    assert_eq!(wire["sandboxed"], true);
    assert!(!wire.to_string().contains("fixture.lookup"));
    let empty = classify_step(shipped_matrix(), &ctx, &[]);
    assert_eq!(empty.level, 101);
    assert!(empty.traits.contains(&ActionTrait::AlwaysHuman));
}

#[test]
fn activity_counts_one_occurrence_for_legacy_audits_without_a_count_field() {
    use tamma_decide::decision::AuditEvent;
    let summary = AuditEvent::read_only_summary("project", "run", "fs.read", "Read", 10, 50, 1);
    let mut old = serde_json::to_value(&summary).unwrap();
    old.as_object_mut().unwrap().remove("count");
    let restored: AuditEvent = serde_json::from_value(old).unwrap();
    assert_eq!(restored.to_payload(), summary.to_payload());
    assert_eq!(restored.to_payload()["count"], 1);
}

#[test]
fn malformed_decision_settings_tell_the_editor_which_shape_to_send() {
    use tamma_decide::DecisionSettings;
    for input in ["[]", "null", "17"] {
        let error = serde_json::from_str::<DecisionSettings>(input).unwrap_err();
        assert!(error.to_string().contains("decisions settings map"));
    }
    for key in ["consent", "act_enabled", "consent_version", "context_mode"] {
        let val = match key {
            "consent_version" => "1",
            "context_mode" => "\"full\"",
            _ => "false",
        };
        let raw = format!(r#"{{"{key}":{val},"{key}":{val}}}"#);
        let error = serde_json::from_str::<DecisionSettings>(&raw).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("duplicate field `{key}`")),
            "{error}"
        );
    }
}

#[test]
fn a_failed_level_lookup_returns_an_unknown_action_that_requires_a_person() {
    use tamma_decide::matrix::{classify_call_with, ActionMatrix, LevelResolver, LevelSource};
    #[derive(Debug)]
    struct BrokenLookup;
    impl LevelResolver for BrokenLookup {
        fn effective_level(
            &self,
            _matrix: &ActionMatrix,
            _action_id: &str,
        ) -> Option<(u8, LevelSource)> {
            panic!("simulated unavailable level resolver")
        }
    }
    let result = classify_call_with(
        shipped_matrix(),
        &MatchContext::default(),
        &ToolCall::ActionId {
            id: "fs.read".into(),
        },
        &BrokenLookup,
    );
    assert_eq!(result.action_id, "unknown");
    assert_eq!(result.level, 101);
    assert!(result.traits.contains(&ActionTrait::AlwaysHuman));
}
