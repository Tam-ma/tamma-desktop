//! Regression tests for flow action matrix keys, legacy aliases, and `git.history.rewrite`.

use tamma_decide::decision::ALWAYS_HUMAN;
use tamma_decide::matrix::{
    classify_call, shipped_matrix, MatchContext, MatrixFlag, MatrixLookup, ToolCall,
};

#[test]
fn flow_decision_and_action_keys_exist_with_expected_levels_and_groups() {
    let m = shipped_matrix();
    let expected = [
        ("diagram.render", 40, "docs"),
        ("db.drop.scratch", 75, "command-execution"),
        ("db.restore.scratch", 75, "command-execution"),
        ("charter.accept", 80, "review-and-acceptance"),
        ("coverage.approve_threshold", 80, "review-and-acceptance"),
        ("design_principles.confirm", 80, "review-and-acceptance"),
        ("roadmap.accept", 80, "review-and-acceptance"),
        ("golden.approve_each_file", 85, "review-and-acceptance"),
        ("load_test.env_gate", 85, "review-and-acceptance"),
        ("slo.approve_policy", 85, "review-and-acceptance"),
        ("change_freeze.toggle", 90, "review-and-acceptance"),
        ("release_train.go_no_go", 90, "review-and-acceptance"),
        ("flag.ramp", 95, "deploy-control"),
        ("oncall.approve_rotation", 95, "review-and-acceptance"),
        ("cert.renew", ALWAYS_HUMAN, "deploy-control"),
        ("dns.apply", ALWAYS_HUMAN, "deploy-control"),
        ("git.history.rewrite", ALWAYS_HUMAN, "source-control-write"),
        ("host.patch.production", ALWAYS_HUMAN, "deploy-control"),
        ("infra.apply.production", ALWAYS_HUMAN, "deploy-control"),
        ("runbook.step_gate", ALWAYS_HUMAN, "deploy-control"),
        ("shift_handover.ack", ALWAYS_HUMAN, "review-and-acceptance"),
    ];

    for (id, level, group) in expected {
        let Some(action) = m.action_by_id(id) else {
            panic!("missing matrix action `{id}`");
        };
        assert_eq!(action.level, level, "unexpected level for `{id}`");
        assert_eq!(action.traits.group, group, "unexpected group for `{id}`");
    }
}

#[test]
fn legacy_flow_keys_resolve_to_existing_canonical_actions() {
    let m = shipped_matrix();
    let legacy = [
        ("release.publish", "git.release.publish", 90),
        ("iac.state.apply", "infra.apply.production", ALWAYS_HUMAN),
        ("resilience.env_gate", "cloud.resource.restart.nonprod", 80),
    ];

    for (alias, canonical, level) in legacy {
        assert_eq!(m.canonical_action_id(alias), Some(canonical));
        let Some(MatrixLookup::Action(action)) = m.resolve(alias) else {
            panic!("legacy alias `{alias}` did not resolve to an action");
        };
        assert_eq!(action.id, canonical);
        assert_eq!(action.level, level);
    }
}

#[test]
fn git_history_rewrite_always_asks_and_is_not_reachable_through_ordinary_push() {
    let m = shipped_matrix();
    let Some(rewrite) = m.action_by_id("git.history.rewrite") else {
        panic!("git.history.rewrite must exist");
    };
    assert_eq!(rewrite.level, ALWAYS_HUMAN);
    assert!(rewrite.traits.flags.contains(&MatrixFlag::Mutating));
    assert!(rewrite.traits.flags.contains(&MatrixFlag::Destructive));
    assert!(rewrite.traits.flags.contains(&MatrixFlag::Network));
    assert!(rewrite.traits.flags.contains(&MatrixFlag::Secret));
    assert!(!rewrite.aliases.iter().any(|a| a.contains("git.push")));

    // Ordinary push paths must resolve to git.push (level 60), never git.history.rewrite.
    assert_eq!(m.canonical_action_id("effect:git.push"), Some("git.push"));
    assert_eq!(m.canonical_action_id("git.push"), Some("git.push"));
    let ctx = MatchContext::for_run("/tmp")
        .with_fact("branch.owned_by_run", "true")
        .with_fact("push.force", "false");
    let push = classify_call(
        m,
        &ctx,
        &ToolCall::Stage {
            name: "push".to_owned(),
        },
    );
    assert_eq!(push.action_id, "git.push");
    assert_eq!(push.level, 60);
    assert_ne!(push.action_id, "git.history.rewrite");

    // Direct action lookup for git.history.rewrite always asks at level 101.
    let direct = classify_call(
        m,
        &ctx,
        &ToolCall::ActionId {
            id: "git.history.rewrite".to_owned(),
        },
    );
    assert_eq!(direct.action_id, "git.history.rewrite");
    assert_eq!(direct.level, ALWAYS_HUMAN);
}
