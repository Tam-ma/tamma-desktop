//! Its own test binary: tracing caches callsite interest process-wide, so a concurrent test
//! that reaches the fallback log line first could hide it from this test's scoped subscriber.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_decide::decision::ActionTrait;
use tamma_decide::matrix::{classify_step, shipped_matrix, MatchContext, ToolCall};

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
    let ctx = MatchContext::default()
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_log_fallbacks(true);
    let result = tracing::subscriber::with_default(InterruptedActivity, || {
        classify_step(shipped_matrix(), &ctx, std::slice::from_ref(&call))
    });
    assert_eq!(result.action_id, "unknown");
    assert_eq!(result.level, 101);
    assert!(result.traits.contains(&ActionTrait::AlwaysHuman));
    assert!(result.fallback_hit.is_none());
}
