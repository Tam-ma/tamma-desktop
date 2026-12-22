//! The process stop primitives: each step of the shared flow `project.processes.stop` is one
//! matrix action, reached by the key the flow's engine asks with.
#![allow(clippy::unwrap_used)]

use tamma_decide::matrix::{effective_level, shipped_matrix, ActionScope, LevelSource, MatrixFlag};

#[test]
fn listing_recorded_processes_is_a_read_at_level_0() {
    let m = shipped_matrix();
    let action = m.action_by_id("project.processes.list").unwrap();
    assert_eq!(action.level, 0);
    assert!(action.traits.flags.contains(&MatrixFlag::ReadOnly));
    assert_eq!(
        effective_level("project.processes.list"),
        Some((0, LevelSource::Shipped))
    );
    assert_eq!(
        m.canonical_action_id("platform-task:project.processes.list"),
        Some("project.processes.list")
    );
}

#[test]
fn stopping_tammas_own_recorded_processes_never_asks() {
    let m = shipped_matrix();
    let action = m.action_by_id("process.stop.recorded").unwrap();
    // The owner's dial: stopping Tamma's own recorded processes never asks.
    assert_eq!(action.level, 0);
    assert_eq!(action.traits.scope, ActionScope::Tamma);
    assert!(action.traits.flags.contains(&MatrixFlag::Mutating));
    assert_eq!(
        m.canonical_action_id("effect:process.stop.recorded"),
        Some("process.stop.recorded")
    );
}

#[test]
fn stopping_anything_else_stays_where_it_was() {
    let m = shipped_matrix();
    // An agent's own background stop (KillShell, TaskStop) and a process Tamma did not start
    // keep their levels: the flow never reaches either.
    assert_eq!(m.action_by_id("process.stop.own").unwrap().level, 25);
    assert_eq!(m.action_by_id("process.kill.other").unwrap().level, 85);
}

#[test]
fn reading_the_machines_load_is_a_read_at_level_0() {
    let m = shipped_matrix();
    let action = m.action_by_id("machine.load.read").unwrap();
    assert_eq!(action.level, 0);
    assert!(action.traits.flags.contains(&MatrixFlag::ReadOnly));
    assert_eq!(
        m.canonical_action_id("platform-task:machine.load.read"),
        Some("machine.load.read")
    );
}
