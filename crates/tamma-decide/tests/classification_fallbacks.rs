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

#[test]
fn shipped_actions_publish_their_canonical_classification_for_every_name() {
    use tamma_decide::decision::ActionShape;
    let matrix = shipped_matrix();
    let ctx = MatchContext::default();
    for action in &matrix.actions {
        for name in std::iter::once(&action.id).chain(&action.aliases) {
            let result = classify_call(matrix, &ctx, &ToolCall::ActionId { id: name.clone() });
            assert_eq!(result.action_id, action.id, "{name}");
            assert_eq!(result.level, action.level, "{name}");
            assert_eq!(result.shipped_level, action.level, "{name}");
            assert_eq!(result.level_source.as_str(), "shipped", "{name}");
            let shape = ActionShape::for_action(&result.action_id, &result.part_decisions).unwrap();
            let wire = serde_json::to_value(shape).unwrap();
            assert_eq!(wire["app"], action.app);
            assert_eq!(wire["scope"], result.scope.as_str());
            assert_eq!(wire["cost"], result.cost.as_str());
            assert_eq!(
                serde_json::to_value(action.traits.affects).unwrap(),
                result.affects.as_str()
            );
            assert_eq!(wire["verb"], serde_json::to_value(&action.verb).unwrap());
            assert_eq!(wire["where"], serde_json::to_value(&action.where_).unwrap());
            for flag in &action.traits.flags {
                assert!(
                    result.traits.contains(&flag.to_action_trait()),
                    "{name}: {flag:?}"
                );
            }
        }
    }
}

#[test]
fn typed_rules_match_their_declared_tool_calls_with_their_declared_facts() {
    // Isolate each action so a more specific overlapping rule cannot hide a broken rule.
    let mut matrix = shipped_matrix().clone();
    for action in &mut matrix.actions {
        action.match_rules.clear();
    }
    for (index, action) in shipped_matrix().actions.iter().enumerate() {
        let mut context = MatchContext::default();
        for (name, value) in &action.when {
            context = context.with_fact(name, value.as_normalized());
        }
        for rule in &action.match_rules {
            let Some((kind, arg)) = rule.split_once('(') else {
                continue;
            };
            let Some(arg) = arg.strip_suffix(')') else {
                continue;
            };
            let example = arg.replace('*', "sample");
            let call = match kind {
                "agent" => ToolCall::Agent { token: example },
                "stage" => ToolCall::Stage { name: example },
                "rpc" => ToolCall::Rpc { method: example },
                "doc" => ToolCall::Doc { doc_type: example },
                "tool" => ToolCall::Tool { name: example },
                _ => continue,
            };
            matrix.actions[index].match_rules.push(rule.clone());
            let result = classify_call(&matrix, &context, &call);
            assert_eq!(result.action_id, action.id, "{rule}");
            assert_eq!(result.matched_by, MatchedBy::Rule, "{rule}");
            assert_eq!(result.facts_unknown, 0, "{rule}");
            matrix.actions[index].match_rules.clear();
        }
    }
}

#[test]
fn matrix_labels_and_compound_levels_follow_the_selected_action() {
    use tamma_decide::matrix::{ActionMatrix, MatrixError, ShippedLevels};
    assert!(matches!(
        ActionMatrix::from_toml("["),
        Err(MatrixError::Parse(_))
    ));
    let m = shipped_matrix();
    let mut by_level: Vec<_> = m.actions.iter().collect();
    by_level.sort_by_key(|action| action.level);
    for pair in by_level.windows(2) {
        for ordered in [[pair[0], pair[1]], [pair[1], pair[0]]] {
            let result = m
                .highest_effective_level(&[&ordered[0].id, &ordered[1].id], &ShippedLevels)
                .unwrap();
            let expected = if ordered[1].level > ordered[0].level {
                ordered[1]
            } else {
                ordered[0]
            };
            assert_eq!(result.0.id, expected.id);
            assert_eq!(result.1, expected.level);
            assert_eq!(result.2.as_str(), "shipped");
        }
    }
    for a in &m.actions {
        let default = ActionMatrix::describe_action(a, None);
        assert_eq!(ActionMatrix::describe_action(a, Some("")), default);
        assert_eq!(
            ActionMatrix::describe_action(a, Some("Sample")),
            format!("Sample{}", default.strip_prefix(&a.app).unwrap())
        );
    }
}

#[test]
fn scan_results_distinguish_independent_vendor_formats_in_one_input() {
    use tamma_decide::netscan::formats::find_formats;
    let first = format!("{}{}", ["sk", "-ant-"].concat(), "A".repeat(36));
    let second = format!("{}{}", ["sk", "-proj-"].concat(), "B".repeat(36));
    let ids = |s: &str| {
        find_formats(s)
            .into_iter()
            .map(|f| f.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), ["anthropic.api_key"]);
    assert_eq!(ids(&second), ["openai.api_key"]);
    assert_eq!(
        ids(&format!("{first} {second}")),
        ["anthropic.api_key", "openai.api_key"]
    );
}

#[test]
fn a_native_web_search_uses_the_catalog_search_rule() {
    let result = classify_call(
        shipped_matrix(),
        &MatchContext::default(),
        &ToolCall::WebSearch,
    );
    assert_eq!(result.matched_by, MatchedBy::Rule);
    assert_eq!(result.action_id, "web.search");
    assert_eq!(result.level, 15);
    assert!(result.traits.contains(&ActionTrait::ReadOnly));
}

#[test]
fn an_interrupted_activity_subscriber_returns_an_unknown_step_for_personal_review() {
    use tracing::{span, Event, Metadata, Subscriber};

    struct InterruptedActivity;
    impl Subscriber for InterruptedActivity {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == "tamma::governance::fallback"
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
        fn event(&self, _: &Event<'_>) {
            panic!("activity sink interrupted")
        }
    }

    let call = ToolCall::Mcp {
        tool_name: "fixture.lookup".into(),
    };
    let ctx = MatchContext::default().with_log_fallbacks(true);
    let result = tracing::subscriber::with_default(InterruptedActivity, || {
        classify_step(shipped_matrix(), &ctx, std::slice::from_ref(&call))
    });
    assert_eq!(result.action_id, "unknown");
    assert_eq!(result.level, 101);
    assert!(result.traits.contains(&ActionTrait::AlwaysHuman));
    assert!(result.fallback_hit.is_none());
}
