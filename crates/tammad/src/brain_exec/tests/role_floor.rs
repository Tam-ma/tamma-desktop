//! The role floor: Planner, Reviewer and Orchestrator never edit files or run commands other
//! than reads, whatever the step allows. Every id and prefix it names is a shipped matrix
//! action, so no part of it is unreachable.

use super::super::{
    role_denial_reason, FLOOR_READ_SHELL_IDS, FLOOR_READ_SHELL_PREFIXES, FLOOR_ROLES,
    FLOOR_WRITE_PREFIXES,
};
use tamma_brain_client::protocol::Role;
use tamma_providers::tool_allowlist::ToolCategory;

const NON_IMPLEMENTING: [Role; 3] = [Role::Planner, Role::Reviewer, Role::Orchestrator];

#[test]
fn planner_reviewer_and_orchestrator_are_refused_writes() {
    for role in NON_IMPLEMENTING {
        for (category, action) in [
            (ToolCategory::Write, "fs.write"),
            (ToolCategory::Write, "fs.write.ci"),
            // A write the shell makes (`rm`, `npm install`, a redirect) is still a write.
            (ToolCategory::Shell, "fs.write"),
            (ToolCategory::Shell, "fs.delete.untracked"),
            (ToolCategory::Shell, "deps.install"),
        ] {
            let reason = role_denial_reason(role, &category, action)
                .unwrap_or_else(|| panic!("{role:?} {category:?} {action} was allowed"));
            assert!(reason.contains("edit files"), "{reason}");
        }
    }
}

#[test]
fn planner_reviewer_and_orchestrator_are_refused_commands_other_than_reads() {
    for role in NON_IMPLEMENTING {
        let reason = role_denial_reason(role, &ToolCategory::Shell, "test.run")
            .unwrap_or_else(|| panic!("{role:?} ran test.run"));
        assert!(reason.contains("execute commands"), "{reason}");
    }
}

#[test]
fn planner_reviewer_and_orchestrator_may_read_through_the_shell() {
    for role in NON_IMPLEMENTING {
        for (category, action) in [
            (ToolCategory::Shell, "fs.read"),
            (ToolCategory::Shell, "git.read"),
            (ToolCategory::Shell, "fs.read.toolchain"),
            (ToolCategory::Read, "fs.read"),
        ] {
            assert_eq!(
                role_denial_reason(role, &category, action),
                None,
                "{role:?} {category:?} {action}"
            );
        }
    }
}

#[test]
fn an_implementer_is_not_held_back_by_the_floor() {
    for (category, action) in [
        (ToolCategory::Write, "fs.write"),
        (ToolCategory::Shell, "deps.install"),
        (ToolCategory::Shell, "test.run"),
    ] {
        assert_eq!(
            role_denial_reason(Role::Implementer, &category, action),
            None,
            "{category:?} {action}"
        );
    }
}

/// `action_id` always comes from the shipped matrix, so an id or prefix that names no matrix
/// action could never match: it would be dead policy.
#[test]
fn every_id_and_prefix_the_floor_names_is_a_matrix_action() {
    let ids: Vec<&str> = tamma_decide::matrix::shipped_matrix()
        .actions
        .iter()
        .map(|a| a.id.as_str())
        .collect();
    for id in FLOOR_READ_SHELL_IDS {
        assert!(ids.contains(id), "{id} is not a matrix action");
    }
    for prefix in FLOOR_WRITE_PREFIXES.iter().chain(FLOOR_READ_SHELL_PREFIXES) {
        assert!(
            ids.iter().any(|id| id.starts_with(prefix)),
            "no matrix action starts with {prefix}"
        );
    }
    assert_eq!(FLOOR_ROLES, &NON_IMPLEMENTING);
}
