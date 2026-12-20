//! The repository discovery primitives: each step of the shared flow `project.repos.discover`
//! is one matrix action, reached by the key the flow's engine asks with.
#![allow(clippy::unwrap_used)]

use tamma_decide::matrix::{effective_level, shipped_matrix, ActionScope, LevelSource, MatrixFlag};

#[test]
fn finding_repositories_is_a_read_at_level_0() {
    let m = shipped_matrix();
    let action = m.action_by_id("project.repos.find").unwrap();
    assert_eq!(action.level, 0);
    assert!(action.traits.flags.contains(&MatrixFlag::ReadOnly));
    assert_eq!(
        effective_level("project.repos.find"),
        Some((0, LevelSource::Shipped))
    );
    assert_eq!(
        m.canonical_action_id("platform-task:project.repos.find"),
        Some("project.repos.find")
    );
}

#[test]
fn recording_them_is_tammas_own_bookkeeping_at_level_0() {
    let m = shipped_matrix();
    let action = m.action_by_id("project.repos.record").unwrap();
    // Level 0 never asks, even before the tutorial: a first project gets no extra question.
    assert_eq!(action.level, 0);
    assert_eq!(action.traits.scope, ActionScope::Tamma);
    assert!(action.traits.flags.contains(&MatrixFlag::Mutating));
    assert_eq!(
        m.canonical_action_id("effect:project.repos.record"),
        Some("project.repos.record")
    );
}
