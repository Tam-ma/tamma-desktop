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
//! computer. Until then every tier lists the same roles: the flows that add a role only on Lite
//! or Full arrive with D15-4 and later stories.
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
/// When a Tamma AI playbook catalog is cached locally, its entries supply the dynamic cloud
/// playbooks and their AI-turn roles; otherwise the baseline Tamma AI routing roles apply.
pub fn implemented_flows() -> Vec<ImplementedFlow> {
    implemented_flows_with_catalog(None)
}

/// [`implemented_flows`] enriched with the cached server playbook catalog when present.
pub fn implemented_flows_with_catalog(
    catalog: Option<&tamma_brain_client::WorkflowCatalogResponse>,
) -> Vec<ImplementedFlow> {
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
    let available: Vec<&tamma_brain_client::WorkflowCatalogEntry> = catalog
        .into_iter()
        .flat_map(|c| c.workflows.iter())
        .filter(|e| e.available)
        .collect();
    if !available.is_empty() {
        for entry in available {
            let tiers = match entry.tier {
                tamma_brain_client::WorkflowCatalogTier::Lite => TAMMA_AI,
                tamma_brain_client::WorkflowCatalogTier::Full => FULL,
            };
            let roles: Vec<&str> = entry.roles.iter().map(|r| r.canonical().as_str()).collect();
            flows.push(ImplementedFlow::new(
                format!("{}{}", tamma_workflows::engine::CLOUD_PREFIX, entry.id),
                tiers,
                roles,
            ));
        }
    } else {
        // Baseline Tamma AI routing roles before a non-empty playbook catalog has been fetched
        // (including when the Full catalog endpoint returns an empty list before cells switch).
        flows.push(ImplementedFlow::new(
            "tamma-ai.catalog-baseline",
            TAMMA_AI,
            tamma_providers::roles::TAMMA_AI_ROUTING_ROLES
                .iter()
                .copied(),
        ));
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
    // Each stage's turn runs as `devruns::stages::routing_role`, and the orchestrator judges
    // review findings when it has the authority (`coding::BY_ORCHESTRATOR`).
    for (id, kind, stages) in dev_flows() {
        flows.push(ImplementedFlow::new(
            id,
            FULL,
            std::iter::once(tamma_workflows::devruns::coding::BY_ORCHESTRATOR).chain(
                stages
                    .iter()
                    .map(|s| tamma_workflows::devruns::stages::routing_role(kind, s)),
            ),
        ));
    }
    flows.push(ImplementedFlow::new(
        tamma_brain_client::triage::DESKTOP_TRIAGE_WORKFLOW_ID,
        FULL,
        [
            "orchestrator",
            "developer",
            "product_owner",
            "tester",
            "pentester",
            "devops",
        ],
    ));
    flows
}

/// The Brain-directed debugging and coding flows: their ids, kinds and stages.
fn dev_flows() -> [(
    &'static str,
    tamma_workflows::devruns::Kind,
    &'static [&'static str],
); 2] {
    use tamma_workflows::devruns::{coding, debug, Kind};
    [
        (debug::WORKFLOW_ID, Kind::Debug, &debug::STAGE_IDS),
        (coding::WORKFLOW_ID, Kind::Coding, &coding::STAGE_IDS),
    ]
}

/// The roles Settings lists for `tier`: every role an AI turn of a flow implemented for that
/// tier runs as, in [`CanonicalRole::ALL`]'s order.
pub fn settings_roles(tier: Tier) -> Vec<CanonicalRole> {
    settings_roles_with_catalog(tier, None)
}

/// [`settings_roles`] reading any cached Tamma AI playbook catalog from `brain`.
pub(crate) fn settings_roles_for(
    tier: Tier,
    brain: Option<&tamma_brain_client::service::BrainService>,
) -> Vec<CanonicalRole> {
    let catalog = brain.and_then(|b| b.cached_workflow_catalog().ok().flatten());
    settings_roles_with_catalog(tier, catalog.as_ref())
}

pub fn settings_roles_with_catalog(
    tier: Tier,
    catalog: Option<&tamma_brain_client::WorkflowCatalogResponse>,
) -> Vec<CanonicalRole> {
    let used: BTreeSet<CanonicalRole> = implemented_flows_with_catalog(catalog)
        .into_iter()
        .filter(|f| f.tiers.contains(&tier))
        .flat_map(|f| f.ai_turn_roles)
        .collect();
    CanonicalRole::ALL
        .into_iter()
        .filter(|r| used.contains(r))
        .collect()
}

/// The tier this computer runs flows on now: Local while Tamma AI is off, else the engine new
/// runs use. When Tamma AI's state cannot be read, Local (with a warning): the page then lists
/// the roles this computer's own flows need rather than failing.
pub(crate) fn active_tier(brain: Option<&tamma_brain_client::service::BrainService>) -> Tier {
    tier_of(brain.map(|b| b.active_engine()))
}

fn tier_of(
    engine: Option<
        tamma_brain_client::error::BrainResult<Option<tamma_brain_client::engine::Engine>>,
    >,
) -> Tier {
    use tamma_brain_client::engine::Engine;
    match engine {
        None | Some(Ok(None)) => Tier::Local,
        Some(Ok(Some(Engine::Lite))) => Tier::Lite,
        Some(Ok(Some(Engine::Full))) => Tier::Full,
        Some(Err(e)) => {
            tracing::warn!(
                code = %e.stable_code(),
                "could not read which Tamma AI engine is on; listing the local tier's roles"
            );
            Tier::Local
        }
    }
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
                expected.extend(routing_role(
                    tamma_workflows::requirements::stages::ROUTING_ROLE,
                ));
                use tamma_workflows::devruns::{coding, debug, stages, Kind};
                for (kind, ids) in [
                    (Kind::Debug, &debug::STAGE_IDS[..]),
                    (Kind::Coding, &coding::STAGE_IDS[..]),
                ] {
                    for stage in ids {
                        expected.extend(routing_role(stages::routing_role(kind, stage)));
                    }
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

    /// Every debugging stage the flow's stage list names has its own AI turn, so the roles
    /// read from the list are the roles its turns run as.
    #[test]
    fn the_dev_flows_stage_lists_name_stages_that_run_a_turn() {
        use tamma_workflows::devruns::debug;
        for stage in debug::STAGE_IDS {
            assert!(debug::stage_prompt(stage).is_some(), "{stage}");
        }
        let flows = implemented_flows();
        let debug_flow = flows.iter().find(|f| f.id == debug::WORKFLOW_ID).unwrap();
        assert_eq!(
            debug_flow.ai_turn_roles,
            [CanonicalRole::Orchestrator, CanonicalRole::Developer]
                .into_iter()
                .collect()
        );
    }

    /// Tamma AI off, or its state unreadable: the local tier (an error only warns).
    #[test]
    fn the_tier_is_local_when_tamma_ai_is_off_or_cannot_be_read() {
        use tamma_brain_client::engine::Engine;
        use tamma_brain_client::error::BrainClientError;
        assert_eq!(tier_of(None), Tier::Local);
        assert_eq!(tier_of(Some(Ok(None))), Tier::Local);
        assert_eq!(tier_of(Some(Ok(Some(Engine::Lite)))), Tier::Lite);
        assert_eq!(tier_of(Some(Ok(Some(Engine::Full)))), Tier::Full);
        assert_eq!(
            tier_of(Some(Err(BrainClientError::Local("unreadable".into())))),
            Tier::Local
        );
    }
}
