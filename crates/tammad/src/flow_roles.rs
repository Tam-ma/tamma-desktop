//! The flows implemented for each tier and the roles their AI turns run as (Epic D15, story
//! D15-1, contract test CT-2).
//!
//! Settings → AI accounts → Roles lists, for the active tier `T`, exactly
//! `SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))`: a role no implemented flow of
//! the tier runs an AI turn as is not shown, and every role one does is. Nothing here is a
//! hardcoded count: each flow's roles are read from the definition that runs it wherever
//! this computer has one.
//!
//! * This computer's own flows (the orchestrator's chat, its delegation to the built-in thread
//!   roles, and every workflow of [`tamma_workflows::engine::catalog`]) run on every tier.
//! * Tamma AI flows run on Lite and / or Full: the Brain directs their steps and this computer
//!   admits each AI turn as the role the directive names.
//!
//! A deterministic or bookkeeping step (a workflow that runs [`local_only`], a Tamma AI step
//! with no provider turn) has an owner role in the catalog but runs no AI turn, so it adds no
//! role here.
//!
//! Until the shared `flow-catalog.v1.json` (D15-4) lands, this registry is the catalog on this
//! computer. D15-2 replaces `desktop-triage`'s roles with its triage team.
//!
//! [`local_only`]: tamma_workflows::engine::WorkflowDefinition::local_only

use std::collections::BTreeSet;

use tamma_core::roles::{routing_role, CanonicalRole, Tier};

/// One implemented flow: where it runs and the roles its AI turns are admitted as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplementedFlow {
    pub id: String,
    pub tiers: Vec<Tier>,
    pub ai_turn_roles: BTreeSet<CanonicalRole>,
}

impl ImplementedFlow {
    fn new<'a>(
        id: impl Into<String>,
        tiers: &[Tier],
        roles: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        ImplementedFlow {
            id: id.into(),
            tiers: tiers.to_vec(),
            ai_turn_roles: roles.into_iter().filter_map(routing_role).collect(),
        }
    }
}

const EVERY_TIER: &[Tier] = &[Tier::Local, Tier::Lite, Tier::Full];
const TAMMA_AI: &[Tier] = &[Tier::Lite, Tier::Full];
const FULL: &[Tier] = &[Tier::Full];

/// Every flow implemented on this computer, with the tiers it runs on.
pub fn implemented_flows() -> Vec<ImplementedFlow> {
    let mut flows = vec![
        // The orchestrator answers the person in chat.
        ImplementedFlow::new("orc.chat", EVERY_TIER, ["orchestrator"]),
        // The orchestrator hands work to a thread of any built-in role.
        ImplementedFlow::new(
            "orc.delegate",
            EVERY_TIER,
            tamma_threads::config::builtin::role_ids(),
        ),
    ];
    for def in tamma_workflows::engine::catalog() {
        let roles = if def.local_only() {
            Vec::new()
        } else {
            def.routing_roles()
        };
        flows.push(ImplementedFlow::new(def.id.clone(), EVERY_TIER, roles));
    }
    // Tamma AI playbooks (Lite ships the reference pack: `issue-to-pr`, `bugfix-fast`).
    for (id, tiers) in [
        ("tamma-ai.issue-to-pr", TAMMA_AI),
        ("tamma-ai.bugfix-fast", TAMMA_AI),
        ("tamma-ai.parallel-feature", FULL),
    ] {
        if let Some(def) = tamma_workflows::engine::definition(id) {
            flows.push(ImplementedFlow::new(id, tiers, def.routing_roles()));
        }
    }
    // Full Brain cells this computer runs.
    flows.push(ImplementedFlow::new(
        "desktop-requirements",
        FULL,
        [
            "orchestrator",
            tamma_workflows::requirements::stages::ROUTING_ROLE,
        ],
    ));
    // `devruns::stages::routing_role`: a debug step edits as the implementer or diagnoses as
    // the debugger; a coding step edits as the implementer or plans as the planner.
    flows.push(ImplementedFlow::new(
        "desktop-debug",
        FULL,
        ["orchestrator", "implementer", "debugger"],
    ));
    flows.push(ImplementedFlow::new(
        "desktop-coding",
        FULL,
        ["orchestrator", "implementer", "planner"],
    ));
    flows.push(ImplementedFlow::new(
        tamma_brain_client::triage::DESKTOP_TRIAGE_WORKFLOW_ID,
        FULL,
        tamma_providers::roles::TAMMA_AI_ROUTING_ROLES
            .iter()
            .copied(),
    ));
    flows
}

/// The roles Settings lists for `tier`: every role an AI turn of a flow implemented for that
/// tier runs as, in [`CanonicalRole::ALL`]'s order.
pub fn settings_roles(tier: Tier) -> Vec<CanonicalRole> {
    let used: BTreeSet<CanonicalRole> = implemented_flows()
        .into_iter()
        .filter(|f| f.tiers.contains(&tier))
        .flat_map(|f| f.ai_turn_roles)
        .collect();
    CanonicalRole::ALL
        .into_iter()
        .filter(|r| used.contains(r))
        .collect()
}

/// The tier this computer runs flows on now: Local while Tamma AI is off (or its state could
/// not be opened), else the engine new runs use.
pub(crate) fn active_tier(
    brain: Option<&tamma_brain_client::service::BrainService>,
) -> tamma_brain_client::error::BrainResult<Tier> {
    use tamma_brain_client::engine::Engine;
    let Some(brain) = brain else {
        return Ok(Tier::Local);
    };
    Ok(match brain.active_engine()? {
        None => Tier::Local,
        Some(Engine::Lite) => Tier::Lite,
        Some(Engine::Full) => Tier::Full,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CT-2, per tier: the roles Settings lists are exactly the union of the AI-turn roles of
    /// the flows implemented for that tier, read again here from each flow's own definition.
    #[test]
    fn ct2_settings_roles_equal_the_ai_turn_roles_of_each_tiers_implemented_flows() {
        for tier in Tier::ALL {
            let mut expected: BTreeSet<CanonicalRole> = BTreeSet::new();
            expected.insert(CanonicalRole::Orchestrator);
            for id in tamma_threads::config::builtin::role_ids() {
                expected.extend(routing_role(id));
            }
            for def in tamma_workflows::engine::catalog() {
                if !def.local_only() {
                    expected.extend(def.routing_roles().into_iter().filter_map(routing_role));
                }
            }
            if tier != Tier::Local {
                for r in tamma_providers::roles::TAMMA_AI_ROUTING_ROLES {
                    expected.extend(routing_role(r));
                }
            }
            if tier == Tier::Full {
                for r in [
                    tamma_workflows::requirements::stages::ROUTING_ROLE,
                    "implementer",
                    "debugger",
                    "planner",
                ] {
                    expected.extend(routing_role(r));
                }
            }
            let shown: BTreeSet<CanonicalRole> = settings_roles(tier).into_iter().collect();
            assert_eq!(shown, expected, "{tier:?}");
        }
    }

    /// Every flow names only canonical roles: an older name (`implementer`, `triager`) in a
    /// definition is read as its role, and no name is dropped unread.
    #[test]
    fn every_ai_turn_role_of_a_flow_is_a_canonical_role() {
        for def in tamma_workflows::engine::catalog() {
            for name in def.routing_roles() {
                assert!(
                    routing_role(name).is_some(),
                    "{}: `{name}` is no role",
                    def.id
                );
            }
        }
        for id in tamma_threads::config::builtin::role_ids() {
            assert!(routing_role(id).is_some(), "thread role `{id}` is no role");
        }
    }

    /// Tiers nest (Local ⊆ Lite ⊆ Full), and a role no flow uses yet is not listed anywhere.
    #[test]
    fn tiers_nest_and_unused_roles_are_not_listed() {
        let of = |t| settings_roles(t).into_iter().collect::<BTreeSet<_>>();
        assert!(of(Tier::Local).is_subset(&of(Tier::Lite)));
        assert!(of(Tier::Lite).is_subset(&of(Tier::Full)));
        let used: BTreeSet<CanonicalRole> = implemented_flows()
            .into_iter()
            .flat_map(|f| f.ai_turn_roles)
            .collect();
        for role in CanonicalRole::ALL {
            if !used.contains(&role) {
                assert!(!of(Tier::Full).contains(&role), "{role} is listed unused");
            }
        }
    }

    /// A bookkeeping-only flow (every step runs without a model) adds no role.
    #[test]
    fn a_bookkeeping_flow_adds_no_role() {
        let flows = implemented_flows();
        let bookkeeping: Vec<&ImplementedFlow> = flows
            .iter()
            .filter(|f| tamma_workflows::engine::definition(&f.id).is_some_and(|d| d.local_only()))
            .collect();
        assert!(!bookkeeping.is_empty());
        for f in bookkeeping {
            assert!(
                f.ai_turn_roles.is_empty(),
                "{}: {:?}",
                f.id,
                f.ai_turn_roles
            );
        }
    }
}
