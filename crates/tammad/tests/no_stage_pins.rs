//! Workflows name roles, never accounts. A source guard: no workflow stage, delegated child
//! or Tamma AI step chooses a provider account itself — each resolves through its role's
//! ranking (Settings → AI accounts → Roles).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

fn source(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// The body of `fn name` (from its signature to the next top-level `fn` at the same indent).
fn function<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("fn {name} not found"));
    let rest = &text[start..];
    let end = rest[1..]
        .find("\n    pub(crate) fn ")
        .or_else(|| rest[1..].find("\n    fn "))
        .map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

#[test]
fn workflow_stages_route_by_role_and_never_name_an_account() {
    let ports = source("crates/tamma-workflows/src/ports.rs");
    for pin in ["target_instance_id", "target_model", "\"instance_id\":"] {
        assert!(
            !ports.contains(pin),
            "a workflow stage turn names an account ({pin}) in tamma-workflows/src/ports.rs"
        );
    }
    // Every stage turn names a role.
    for role in [
        "\"role\": if req.role.starts_with(\"reviewer-\")",
        "\"role\": \"implementer\"",
    ] {
        assert!(
            ports.contains(role),
            "stage turns must route by role: {role}"
        );
    }
}

#[test]
fn delegated_children_follow_their_roles_ranking() {
    let delegation = source("crates/tamma-threads/src/delegation.rs");
    let delegate = function(&delegation, "thread_delegate");
    assert!(
        !delegate.contains(".pin("),
        "thread.delegate must not pin a child to an account"
    );
    assert!(
        delegate.contains("ignored_pin"),
        "an account named by an older caller is ignored with a notice"
    );
    let panel = function(&delegation, "thread_panel");
    assert!(
        panel.contains(".ranking("),
        "review panels pick members in the role's ranking order"
    );
    for pin in [
        ".pin(",
        "target_instance_id: Some",
        "\"target_instance_id\": member",
    ] {
        assert!(
            !panel.contains(pin),
            "a review panel member must not be pinned to an account ({pin})"
        );
    }
    let switch = function(&delegation, "thread_switch_provider");
    for pin in [".pin(", "target_instance_id"] {
        assert!(
            !switch.contains(pin),
            "a live switch is never saved as a pin ({pin})"
        );
    }
    assert!(switch.contains("apply_provider_switch("));
    let apply = function(&delegation, "apply_provider_switch");
    assert!(
        apply.contains("providers.switch_route(")
            && apply.contains("remove(crate::tree::NEXT_TURN_START)"),
        "a live switch uses the hub's one-turn selection and supersedes any legacy next-turn start"
    );
    assert!(
        !apply.contains("target_instance_id ="),
        "a live switch never rewrites the thread's stored pin"
    );
    // No pinning call exists anywhere in the thread runtime.
    let port = source("crates/tamma-threads/src/providers.rs");
    assert!(
        !port.contains("fn pin("),
        "the provider port must not offer pinning"
    );
    for file in ["delegation.rs", "tree.rs", "providers.rs"] {
        let text = source(&format!("crates/tamma-threads/src/{file}"));
        assert!(
            !text.contains("providers.pin(") && !text.contains(".pin(&"),
            "tamma-threads/src/{file} pins an account"
        );
    }
    // The next-turn start is consumed by the turn that uses it.
    let tree = source("crates/tamma-threads/src/tree.rs");
    assert!(tree.contains("NEXT_TURN_START"));
}

#[test]
fn tamma_ai_steps_never_offer_or_select_an_account() {
    let exec = source("crates/tammad/src/brain_exec.rs");
    assert!(
        !exec.contains("fn provider_offers"),
        "Tamma AI runs must not be offered provider accounts to choose from"
    );
    assert!(
        !exec.contains("ctx.selection"),
        "Tamma AI runs must not use an account chosen by the service"
    );
    assert!(exec.contains("role: Some(role.as_str().to_owned())"));
}
