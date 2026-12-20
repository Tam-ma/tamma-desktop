//! Roles: the kinds of work Tamma routes, and the ordered account + model list behind each.
//!
//! Every AI turn names one of the 15 canonical roles ([`CanonicalRole`]: `orchestrator`,
//! `product_owner`, `developer`, ...), never an account. Each role resolves through its saved
//! ranking (a [`ProviderChain`] with id `desktop-<role>`): the first available entry runs the
//! turn and the hub falls back down the list when one is out of quota, unavailable or failing.
//!
//! Roles are not grouped: the Roles settings page lists each canonical role on its own, and
//! only the roles the active tier's implemented flows run AI turns as (contract test CT-2,
//! computed by the daemon's flow registry). Older names (`implementer`, `planner`, `lead`,
//! `triager`, ...) still arrive from stored rankings, workflow stages and v1/v2 Tamma AI runs:
//! [`canonical_role`] reads each as its canonical role, and [`migrate_legacy_roles`] rewrites
//! stored rankings once so nothing saved under an older name is lost.
//!
//! Reviews add one rule ([`ReviewerIndependence`]): the reviewer is the first entry from a
//! different provider than the author, else a different model from the same provider, else
//! the same model in a fresh session that sees none of the author's conversation. A review
//! never blocks because a second provider is missing. A review that ran on a weak model
//! records [`ReviewerIndependence::WeakFallback`] whatever its company: independence is never
//! bought with a weak model.

use serde::{Deserialize, Serialize};

use crate::chains::{
    ChainConfig, ChainEntry, ChainScope, MergedOrder, ProviderChain, RolesMerged, RoutingRequest,
    SwitchPolicy,
};
use crate::registry::{ProviderInstance, Registry};

pub use tamma_core::roles::{is_legacy, legacy_roles, routing_role, CanonicalRole, Tier};

/// Stable code (in `data.code`) when work needs a role that has no saved ranking. Nothing is
/// ever routed to an account the person did not put in order: the caller asks instead (the
/// app opens Settings → AI accounts → Roles; the command line says where to choose).
pub const NEEDS_RANKING: &str = "ROLES.NEEDS_RANKING";

/// What a person reads when a role has no ranking yet.
pub const NEEDS_RANKING_MESSAGE: &str =
    "Choose which accounts do each kind of work first: in Tamma, open Settings → AI accounts → Roles.";

/// The [`NEEDS_RANKING`] error for these roles (canonical role ids).
pub fn needs_ranking(project_id: Option<&str>, roles: &[&str]) -> crate::HubError {
    crate::HubError::new(tamma_core::ErrorCode::Conflict, NEEDS_RANKING_MESSAGE).with_data(
        serde_json::json!({
            "code": NEEDS_RANKING,
            "reason": NEEDS_RANKING,
            "project_id": project_id,
            "roles": roles,
        }),
    )
}

/// The canonical role whose model list routes `routing_role`, as every role-bearing turn and
/// step event records it, so all records of one turn agree on what actually happened. Empty /
/// `None` routes as `orchestrator` (the hub's default); a name that is no role (such as
/// `decisions`) keeps its trimmed lowercase name.
pub fn recorded_role(routing_role: Option<&str>) -> String {
    match routing_role.map(str::trim).filter(|r| !r.is_empty()) {
        None => CanonicalRole::Orchestrator.as_str().into(),
        Some(r) => canonical_role(r),
    }
}

/// The canonical role name a role name routes as (`implementer` is `developer`, `lead` is
/// `product_owner`, `orc` is `orchestrator`, ...): names of the same role route, and count as
/// ranked, alike. A name that is no role keeps its trimmed lowercase name.
pub fn canonical_role(role: &str) -> String {
    routing_role(role).map_or_else(
        || role.trim().to_ascii_lowercase(),
        |r| r.as_str().to_owned(),
    )
}

/// The id of the saved ranking for one role (shared with the per-task settings).
pub fn chain_id(role: &str) -> String {
    format!("desktop-{role}")
}

/// The roles that shared one ranking with `role` on the grouped Roles page (before D15-1):
/// the developer and DevOps, the reviewer and security (now `pentester`), research and
/// product work (the former `lead`). Their rankings were the same list, so a role of a pair
/// with none of its own takes the other's.
fn former_siblings(role: CanonicalRole) -> &'static [CanonicalRole] {
    use CanonicalRole as R;
    match role {
        R::Developer => &[R::Devops],
        R::Devops => &[R::Developer],
        R::Reviewer => &[R::Pentester],
        R::Pentester => &[R::Reviewer],
        R::ProductOwner => &[R::Researcher],
        R::Researcher => &[R::ProductOwner],
        _ => &[],
    }
}

/// The role whose ranking a role with none of its own starts from when roles are set up from
/// someone's existing choices, after its former siblings and a chain without a role (UX
/// design is closest to development).
fn closest_role(role: CanonicalRole) -> Option<CanonicalRole> {
    match role {
        CanonicalRole::UxDesigner => Some(CanonicalRole::Developer),
        _ => None,
    }
}

/// The canonical roles a former Roles-page id (`chat`, `developer`, `lead`, ...) covered, for
/// the saved notices and offer records keyed by it.
fn former_work_role(id: &str) -> Vec<CanonicalRole> {
    let mut roles = legacy_roles(id).to_vec();
    for role in roles.clone() {
        for sibling in former_siblings(role) {
            // `lead` already names both of its roles; `developer` and `reviewer` gain theirs.
            if !roles.contains(sibling) {
                roles.push(*sibling);
            }
        }
    }
    roles
}

/// The roles a Tamma AI run's steps are admitted as on this computer: the canonical roles of
/// the v1/v2 wire roles (`planner`, `implementer`, `tester`, `repairer`, `reviewer`,
/// `orchestrator`). A `tamma-ai.*` workflow and `brain.run.start` both need every one ranked
/// before anything reaches Tamma AI.
pub const TAMMA_AI_ROUTING_ROLES: &[&str] = &[
    "architect",
    "developer",
    "tester",
    "reviewer",
    "orchestrator",
];

/// What setting up roles from someone's existing choices does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RolesSetup {
    /// Rankings added for roles that had none.
    pub added: Vec<ProviderChain>,
    /// Projects with their own order saved without a role. Those orders are not turned into
    /// rankings (the Roles page shows and edits only the global ones), and they route no work.
    pub unused_project_orders: Vec<String>,
}

/// An entry's allow / deny rules with every role name canonical (`lead` names both of its
/// roles). A name that is no role stays as it is.
fn canonical_rules(entry: &mut ChainEntry) -> bool {
    let mut changed = false;
    for list in [&mut entry.allow_roles, &mut entry.deny_roles] {
        let mut out: Vec<String> = Vec::new();
        for name in list.iter() {
            let names: Vec<String> = if is_legacy(name) {
                changed = true;
                legacy_roles(name)
                    .iter()
                    .map(|r| r.as_str().to_owned())
                    .collect()
            } else {
                vec![name.clone()]
            };
            for n in names {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        *list = out;
    }
    changed
}

/// An entry copied from `from`'s ranking to `to`'s: rules that named the source role now name
/// the target, so the copy is allowed (or refused) for the new role as it was for the old one.
fn entry_for(entry: &ChainEntry, from: Option<&str>, to: &str) -> ChainEntry {
    let mut entry = entry.clone();
    if let Some(from) = from {
        let from = canonical_role(from);
        for list in [&mut entry.allow_roles, &mut entry.deny_roles] {
            let mut seen = Vec::new();
            list.retain_mut(|r| {
                if canonical_role(r) == from {
                    *r = to.to_owned();
                }
                let fresh = !seen.contains(r);
                seen.push(r.clone());
                fresh
            });
        }
    }
    entry
}

/// The same scope with another role.
fn scope_as(scope: &crate::chains::ChainScope, role: &str) -> crate::chains::ChainScope {
    crate::chains::ChainScope {
        role: Some(role.to_owned()),
        ..scope.clone()
    }
}

/// Whether rule `narrow` permits no more than rule `wide`: the same rule, or a model of the
/// provider `wide` names (`anthropic/claude-opus-5-5` under `anthropic`).
fn within(narrow: &str, wide: &str) -> bool {
    narrow.eq_ignore_ascii_case(wide)
        || narrow
            .get(..wide.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(wide))
            && narrow[wide.len()..].starts_with('/')
}

/// Joins two allow / deny rule pairs that both apply now, never loosening either: everything
/// either denies stays denied, and when both name what they allow (an empty allow list allows
/// everything) only what both allow stays allowed. Two allow lists with nothing in common
/// allow nothing: each of `allow`'s rules is then denied too.
fn tighten(
    allow: &mut Vec<String>,
    deny: &mut Vec<String>,
    more_allow: &[String],
    more_deny: &[String],
) {
    for d in more_deny {
        if !deny.iter().any(|x| x.eq_ignore_ascii_case(d)) {
            deny.push(d.clone());
        }
    }
    if more_allow.is_empty() {
        return;
    }
    if allow.is_empty() {
        allow.extend(more_allow.iter().cloned());
        return;
    }
    let mut both: Vec<String> = Vec::new();
    for (mine, theirs) in [(&allow[..], more_allow), (more_allow, &allow[..])] {
        for rule in mine {
            if theirs.iter().any(|w| within(rule, w))
                && !both.iter().any(|x| x.eq_ignore_ascii_case(rule))
            {
                both.push(rule.clone());
            }
        }
    }
    // Keep only the narrowest: a provider rule both allow is dropped for its model rule.
    let narrowest: Vec<String> = both
        .iter()
        .filter(|r| {
            !both
                .iter()
                .any(|n| !n.eq_ignore_ascii_case(r) && within(n, r))
        })
        .cloned()
        .collect();
    if narrowest.is_empty() {
        for rule in allow.clone() {
            if !deny.iter().any(|x| x.eq_ignore_ascii_case(&rule)) {
                deny.push(rule);
            }
        }
    } else {
        *allow = narrowest;
    }
}

/// Merges a later older order into the ranking an earlier one (or a canonical one) became for
/// the same scope. The ranking's order is kept and the later order's other entries follow;
/// an entry both ranked and the ranking's model rules only ever tighten ([`tighten`]), so a
/// restriction someone set on any older step still holds.
fn merge_into(existing: &mut ProviderChain, entries: Vec<ChainEntry>, policy: &SwitchPolicy) {
    for e in entries {
        match existing
            .entries
            .iter_mut()
            .find(|x| x.instance_id.eq_ignore_ascii_case(&e.instance_id) && x.model == e.model)
        {
            Some(x) => tighten(
                &mut x.allow_roles,
                &mut x.deny_roles,
                &e.allow_roles,
                &e.deny_roles,
            ),
            None => existing.entries.push(e),
        }
    }
    if let Some(more) = &policy.role_models {
        let models = existing
            .policy
            .role_models
            .get_or_insert_with(Default::default);
        tighten(&mut models.allow, &mut models.deny, &more.allow, &more.deny);
    }
}

/// A chain id for a role's chain moved from `from` (an older role name) to `to`: the saved
/// ranking `desktop-<from>[@project]` becomes `desktop-<to>[@project]`; any other id keeps its
/// name, with the role appended when one older chain becomes several.
fn moved_chain_id(id: &str, from: &str, to: &str, several: bool) -> String {
    let old = chain_id(from);
    match id.strip_prefix(&old) {
        Some(rest) if rest.is_empty() || rest.starts_with('@') => format!("{}{rest}", chain_id(to)),
        _ if several => format!("{id}-{to}"),
        _ => id.to_owned(),
    }
}

/// The order older chains are moved in: the step a grouped role showed first (its primary)
/// before its other steps, so a merged ranking keeps the order the page showed.
fn legacy_rank(name: &str) -> usize {
    const ORDER: &[&str] = &[
        "orc",
        "chat",
        "implementer",
        "coder",
        "senior_developer",
        "debugger",
        "repairer",
        "planner",
        "security",
        "tech-writer",
        "writer",
        "ux-designer",
        "analyst",
        "triager",
        "lead",
        "qa",
        "qa-lead",
    ];
    ORDER.iter().position(|n| *n == name).unwrap_or(ORDER.len())
}

/// Once, when a version with the 15 canonical roles first opens someone's rankings: every
/// chain saved under an older role name (`implementer`, `planner`, `security`, `triager`,
/// `analyst`, `lead`, ...) becomes its canonical role's chain, with zero data loss:
/// * the first older chain of a canonical role (the step the grouped page showed) keeps its
///   order; a later one for the same scope adds the entries it had that are not there yet;
/// * a `lead` chain becomes both a `product_owner` and a `researcher` chain;
/// * every entry's allow / deny rule naming an older role names its canonical role;
/// * a role that shared its ranking with another on the grouped page (DevOps with the
///   developer, `pentester` with the reviewer, `product_owner` with `researcher`) and has
///   none of its own takes that ranking for the same scope;
/// * offers, notices and appends recorded under the former page ids (`chat`, `writer`,
///   `lead`, `developer`, `reviewer`) are recorded under each canonical role they covered.
///
/// Running it again changes nothing. Returns whether anything changed.
pub fn migrate_legacy_roles(cfg: &mut ChainConfig) -> bool {
    if cfg.roles_canonical {
        return false;
    }
    cfg.roles_canonical = true;
    let mut legacy: Vec<ProviderChain> = cfg
        .chains
        .values()
        .filter(|c| c.scope.role.as_deref().is_some_and(is_legacy))
        .cloned()
        .collect();
    legacy.sort_by(|a, b| {
        let rank = |c: &ProviderChain| legacy_rank(c.scope.role.as_deref().unwrap_or_default());
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });
    let mut changed = !legacy.is_empty();
    for old in &legacy {
        cfg.chains.remove(&old.id);
    }
    // Each scope's older orders, in the order they were moved: a scope with more than one
    // is reported to the person as merged.
    let mut sources: Vec<(ChainScope, Vec<MergedOrder>)> = Vec::new();
    for old in legacy {
        let from = old.scope.role.clone().unwrap_or_default();
        let targets = legacy_roles(&from);
        for target in targets {
            let scope = scope_as(&old.scope, target.as_str());
            let mut entries = old.entries.clone();
            for e in &mut entries {
                canonical_rules(e);
            }
            let existing = cfg.chains.values_mut().find(|c| c.scope == scope);
            let orders = match sources.iter_mut().find(|(s, _)| *s == scope) {
                Some((_, orders)) => orders,
                None => {
                    // A ranking already saved under the canonical role is the first order.
                    let first = existing.as_ref().map(|c| MergedOrder {
                        from: target.as_str().to_owned(),
                        entries: c.entries.clone(),
                    });
                    sources.push((scope.clone(), first.into_iter().collect()));
                    &mut sources.last_mut().expect("just pushed").1
                }
            };
            orders.push(MergedOrder {
                from: from.clone(),
                entries: entries.clone(),
            });
            match existing {
                Some(existing) => merge_into(existing, entries, &old.policy),
                None => {
                    let mut id = moved_chain_id(&old.id, &from, target.as_str(), targets.len() > 1);
                    while cfg.chains.contains_key(&id) {
                        id.push_str("-moved");
                    }
                    cfg.chains.insert(
                        id.clone(),
                        ProviderChain {
                            id,
                            scope,
                            entries,
                            policy: old.policy.clone(),
                        },
                    );
                }
            }
        }
    }
    for chain in cfg.chains.values_mut() {
        for e in &mut chain.entries {
            changed |= canonical_rules(e);
        }
    }
    // Pairs that shared one ranking on the grouped page, for every scope saved for one of them.
    let scoped: Vec<ProviderChain> = cfg
        .chains
        .values()
        .filter(|c| c.scope.role.is_some())
        .cloned()
        .collect();
    for source in scoped {
        let Some(role) = source.scope.role.as_deref().and_then(CanonicalRole::parse) else {
            continue;
        };
        for sibling in former_siblings(role) {
            let scope = scope_as(&source.scope, sibling.as_str());
            if cfg.chains.values().any(|c| c.scope == scope) {
                continue;
            }
            let mut id = moved_chain_id(&source.id, role.as_str(), sibling.as_str(), true);
            while cfg.chains.contains_key(&id) {
                id.push_str("-moved");
            }
            let entries = source
                .entries
                .iter()
                .map(|e| entry_for(e, Some(role.as_str()), sibling.as_str()))
                .collect();
            cfg.chains.insert(
                id.clone(),
                ProviderChain {
                    id,
                    scope,
                    entries,
                    policy: source.policy.clone(),
                },
            );
            changed = true;
        }
    }
    for (scope, orders) in sources {
        if orders.len() > 1 {
            cfg.roles_merged.push(RolesMerged { scope, orders });
        }
    }
    let ids = |list: &[String]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in list {
            let roles = former_work_role(id);
            let names: Vec<String> = if roles.is_empty() {
                vec![id.clone()]
            } else {
                roles.iter().map(|r| r.as_str().to_owned()).collect()
            };
            for n in names {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        out
    };
    let notice = ids(&cfg.roles_setup_notice);
    changed |= notice != cfg.roles_setup_notice;
    cfg.roles_setup_notice = notice;
    for appended in &mut cfg.roles_appended {
        let roles = ids(&appended.work_roles);
        changed |= roles != appended.work_roles;
        appended.work_roles = roles;
    }
    let offers = std::mem::take(&mut cfg.role_offers);
    for (key, accounts) in offers {
        let roles = former_work_role(&key);
        if roles.is_empty() {
            cfg.role_offers.entry(key).or_default().extend(accounts);
            continue;
        }
        if roles.len() > 1 || roles[0].as_str() != key {
            changed = true;
        }
        for role in roles {
            cfg.role_offers
                .entry(role.as_str().to_owned())
                .or_default()
                .extend(accounts.iter().cloned());
        }
    }
    if changed {
        cfg.revision += 1;
    }
    changed
}

/// Rankings that setting up roles adds from the choices a person already saved (v0.1.12
/// saved an order for 11 routing roles; more came later). For each canonical role with no
/// ranking, globally and then per project, the source is, in order:
/// 1. a role that shared its ranking on the grouped page, saved for that scope
///    ([`former_siblings`]: `pentester` takes the reviewer's, DevOps the developer's);
/// 2. globally only, the chain without a role: before roles, it routed this kind of work;
/// 3. the closest role ([`closest_role`]).
///
/// A project's own order without a role is never expanded: it would add rankings the Roles
/// page cannot show or remove, shadowing what the person later saves there. It is reported in
/// [`RolesSetup::unused_project_orders`] instead.
///
/// Copied entries keep their rules, with the source role's name replaced by the new role's.
/// Nothing is invented: a role with no source stays unranked and work that needs it asks.
/// Running it again adds nothing, since every role it fills is then ranked. Run it after
/// [`migrate_legacy_roles`]: it reads canonical role chains.
pub fn inherited_rankings(saved: &ChainConfig) -> RolesSetup {
    // Sources and "already ranked" are read from what the person saved, never from the
    // rankings this pass adds: a role set up a moment ago is not a sibling to copy from.
    let cfg = saved;
    let mut taken: std::collections::BTreeSet<String> = cfg.chains.keys().cloned().collect();
    let mut projects: Vec<Option<String>> = vec![None];
    let mut named: Vec<String> = cfg
        .chains
        .values()
        .filter_map(|c| c.scope.project.clone())
        .collect();
    named.sort();
    named.dedup();
    projects.extend(named.into_iter().map(Some));
    let mut setup = RolesSetup::default();
    for project in &projects {
        let request = |role: &str| RoutingRequest {
            project: project.clone(),
            role: Some(role.to_owned()),
            ..RoutingRequest::default()
        };
        // A ranking saved for exactly this scope (a project's own, or the global one).
        let saved_here = |role: CanonicalRole| {
            cfg.resolve_role_ranking(&request(role.as_str()))
                .filter(|c| c.scope.project == *project)
                .cloned()
        };
        let roleless = cfg
            .chains
            .values()
            .filter(|c| {
                c.scope.role.is_none()
                    && c.scope.project == *project
                    && c.scope.task_type.is_none()
                    && c.scope.phase.is_none()
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned();
        let roleless = match project {
            None => roleless,
            Some(p) => {
                if roleless.is_some() {
                    setup.unused_project_orders.push(p.clone());
                }
                None
            }
        };
        for role in CanonicalRole::ALL {
            if cfg.is_ranked(&request(role.as_str())) {
                continue;
            }
            let source = former_siblings(role)
                .iter()
                .find_map(|r| saved_here(*r))
                .or_else(|| roleless.clone())
                .or_else(|| closest_role(role).and_then(saved_here));
            let Some(source) = source else {
                continue;
            };
            let base = chain_id(role.as_str());
            let mut id = match project {
                Some(p) => format!("{base}@{p}"),
                None => base,
            };
            while taken.contains(&id) {
                id.push_str("-set-up");
            }
            let from = source.scope.role.as_deref();
            let chain = ProviderChain {
                id: id.clone(),
                scope: crate::chains::ChainScope {
                    project: project.clone(),
                    role: Some(role.as_str().to_owned()),
                    ..Default::default()
                },
                entries: source
                    .entries
                    .iter()
                    .map(|e| entry_for(e, from, role.as_str()))
                    .collect(),
                policy: source.policy.clone(),
            };
            taken.insert(id);
            setup.added.push(chain);
        }
    }
    setup
}

/// One role's ranking as its saved chain. The role's global ranking already saved (under any
/// of its names, such as a per-task order saved as `implementer`) is replaced in place and
/// keeps its id, switching policy and allow / deny rules; a new one gets the default policy.
pub fn ranking_chain(
    chains: &ChainConfig,
    role: CanonicalRole,
    entries: &[ChainEntry],
) -> ProviderChain {
    let existing = role_chain_id(chains, role).and_then(|id| chains.chains.get(&id));
    ProviderChain {
        id: existing.map_or_else(|| chain_id(role.as_str()), |c| c.id.clone()),
        policy: existing.map_or_else(|| chains.default_policy.clone(), |c| c.policy.clone()),
        scope: crate::chains::ChainScope {
            role: Some(role.as_str().to_owned()),
            ..Default::default()
        },
        entries: entries.to_vec(),
    }
}

/// The global ranking chain of one role, if one is saved.
fn role_chain_id(chains: &ChainConfig, role: CanonicalRole) -> Option<String> {
    chains
        .chains
        .values()
        .filter(|c| {
            c.scope.project.is_none()
                && c.scope.task_type.is_none()
                && c.scope.phase.is_none()
                && c.scope
                    .role
                    .as_deref()
                    .is_some_and(|r| canonical_role(r) == role.as_str())
        })
        .min_by(|a, b| a.id.cmp(&b.id))
        .map(|c| c.id.clone())
}

/// Once, when this version first opens someone's rankings: every saved role counts as
/// already offered each account that appears in any of them. An account in no role yet (the
/// one-time backfill) and any account added from now on are then appended by
/// [`offer_accounts`]. Returns whether anything changed.
pub fn seed_role_offers(chains: &mut ChainConfig) -> bool {
    if chains.role_offers_seeded {
        return false;
    }
    chains.role_offers_seeded = true;
    let in_any: std::collections::BTreeSet<String> = CanonicalRole::ALL
        .into_iter()
        .filter_map(|r| role_chain_id(chains, r))
        .filter_map(|id| chains.chains.get(&id))
        .flat_map(|c| c.entries.iter().map(|e| e.instance_id.to_ascii_lowercase()))
        .collect();
    for role in CanonicalRole::ALL {
        if role_chain_id(chains, role).is_some() {
            chains
                .role_offers
                .entry(role.as_str().to_owned())
                .or_default()
                .extend(in_any.iter().cloned());
        }
    }
    true
}

/// The model a newly offered account joins a role on: the model this role already uses with
/// the account's vendor (when the account lists it), else the account's default model. `None`
/// when it has neither (an API-key account without a default model).
fn offered_model(
    chain: &ProviderChain,
    known: &[ProviderInstance],
    inst: &ProviderInstance,
) -> Option<String> {
    let vendor = inst.driver.vendor();
    let lists = |m: &str| {
        inst.catalog_builtin || inst.models.is_empty() || inst.models.iter().any(|x| x == m)
    };
    let subscription = inst.billing == crate::ids::Billing::Subscription;
    let same_vendor = chain.entries.iter().find_map(|e| {
        known
            .iter()
            .find(|k| k.instance_id.as_str().eq_ignore_ascii_case(&e.instance_id))
            .filter(|k| k.driver.vendor() == vendor)
            .map(|_| e.model.clone())
    });
    match same_vendor {
        Some(m) if m.is_empty() && subscription => Some(m),
        Some(m) if !m.is_empty() && lists(&m) => Some(m),
        _ if subscription => Some(String::new()),
        _ => inst.default_model.clone().filter(|m| !m.trim().is_empty()),
    }
}

/// Whether `inst` on `model` would review as the developer's first entry, `developer_model`
/// on the same account: an empty model is the account's default, aliases are the model they
/// name, and the review-identity rule ([`class_of`]) decides what counts as the same model.
fn is_developers_own(
    pricing: &crate::pricing::Pricing,
    inst: &ProviderInstance,
    model: &str,
    developer_model: &str,
) -> bool {
    let author = [Author {
        account: inst,
        model: crate::suggestions::canonical(pricing, inst, developer_model),
    }];
    crate::suggestions::canonical(pricing, inst, model) == author[0].model
        || class_of(inst, model, &author) == ReviewerIndependence::FreshSession
}

/// Appends each signed-in account to the END of every saved role that was never
/// offered it, on [`offered_model`]. A role whose allow / deny rules exclude it is skipped; the
/// reviewer never gets the developer's first account and model. Either way the role now
/// counts as offered the account, so one the person takes out is never added again.
///
/// A role seen for the first time (saved some other way) counts as offered every account that
/// exists now. Nothing else in a ranking changes. Returns what was appended (also kept in
/// `chains.roles_appended` for the app's notice); the revision is bumped when anything was.
pub fn offer_accounts(
    chains: &mut ChainConfig,
    known: &[ProviderInstance],
    signed_in: &[ProviderInstance],
    pricing: &crate::pricing::Pricing,
    label: impl Fn(&ProviderInstance) -> String,
) -> Vec<crate::chains::RolesAppended> {
    let mut appended = Vec::new();
    for inst in signed_in {
        let key = inst.instance_id.fold_key();
        let mut roles = Vec::new();
        for role in CanonicalRole::ALL {
            let Some(id) = role_chain_id(chains, role) else {
                continue;
            };
            let Some(primary) = chains.chains.get(&id).cloned() else {
                continue;
            };
            let offered = chains
                .role_offers
                .entry(role.as_str().to_owned())
                .or_insert_with(|| known.iter().map(|k| k.instance_id.fold_key()).collect());
            if !offered.insert(key.clone()) {
                continue;
            }
            if primary.entries.iter().any(|e| {
                e.instance_id
                    .eq_ignore_ascii_case(inst.instance_id.as_str())
            }) {
                continue;
            }
            let Some(model) = offered_model(&primary, known, inst) else {
                continue;
            };
            if primary
                .policy
                .role_models
                .as_ref()
                .is_some_and(|rules| !rules.permits(inst, &model))
            {
                continue;
            }
            if role == CanonicalRole::Reviewer {
                let developer = role_chain_id(chains, CanonicalRole::Developer)
                    .and_then(|id| chains.chains.get(&id))
                    .and_then(|c| c.entries.first());
                if developer.is_some_and(|d| {
                    d.instance_id
                        .eq_ignore_ascii_case(inst.instance_id.as_str())
                        && is_developers_own(pricing, inst, &model, &d.model)
                }) {
                    continue;
                }
            }
            if let Some(chain) = chains.chains.get_mut(&id) {
                chain.entries.push(ChainEntry {
                    instance_id: inst.instance_id.to_string(),
                    model: model.clone(),
                    tier: None,
                    allow_roles: Vec::new(),
                    deny_roles: Vec::new(),
                });
            }
            roles.push(role.as_str().to_owned());
        }
        if !roles.is_empty() {
            appended.push(crate::chains::RolesAppended {
                instance_id: inst.instance_id.to_string(),
                account: label(inst),
                work_roles: roles,
                revision: 0,
            });
        }
    }
    if !appended.is_empty() {
        chains.revision += 1;
        for a in &mut appended {
            a.revision = chains.revision;
        }
        chains.roles_appended.extend(appended.iter().cloned());
        let excess = chains.roles_appended.len().saturating_sub(8);
        chains.roles_appended.drain(..excess);
    }
    appended
}

/// How independent a reviewer is from the work's author. The wire names match the Tamma AI
/// decision service (`cross_provider_unavailable` there means the run fell back past
/// [`ReviewerIndependence::CrossProvider`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerIndependence {
    /// A different provider (company) than every author.
    CrossProvider,
    /// The same provider as an author, but a different model.
    CrossModel,
    /// The same model, in a fresh session holding none of the author's conversation.
    FreshSession,
    /// The reviewer's entry stands [`Standing::Weak`]: a small or local model nobody ranked by
    /// name. Recorded whatever the company, so it never counts as independent review.
    WeakFallback,
}

impl ReviewerIndependence {
    pub const fn wire(self) -> &'static str {
        match self {
            ReviewerIndependence::CrossProvider => "cross_provider",
            ReviewerIndependence::CrossModel => "cross_model",
            ReviewerIndependence::FreshSession => "fresh_session",
            ReviewerIndependence::WeakFallback => "weak_fallback",
        }
    }
}

/// A model name as it can be compared: lower case, without a `provider/` prefix. Empty means
/// "the account's default".
fn comparable(model: &str) -> String {
    let m = model.trim().to_ascii_lowercase();
    m.rsplit_once('/')
        .map_or(m.clone(), |(_, tail)| tail.to_owned())
}

/// Whether two model names can be the same model (an alias such as `sonnet` matches
/// `claude-sonnet-4-5`). Unknown (empty) matches everything: never claim more independence
/// than is known.
fn same_model(a: &str, b: &str) -> bool {
    let (a, b) = (comparable(a), comparable(b));
    a.is_empty() || b.is_empty() || a == b || a.contains(&b) || b.contains(&a)
}

/// An author of the work under review: the account and the model compared (one kind for all
/// authors and the reviewer; see [`check_independence`]).
#[derive(Debug, Clone)]
pub struct Author<'a> {
    pub account: &'a ProviderInstance,
    pub model: String,
}

/// The authors of the work under review. An author whose account is gone (removed, or never
/// known here) cannot be compared, so no reviewer can claim to be independent of it.
#[derive(Debug, Clone, Default)]
pub struct Authors<'a> {
    pub known: Vec<Author<'a>>,
    /// Some author could not be found: a review records at most [`ReviewerIndependence::FreshSession`].
    pub unknown: bool,
}

impl<'a> Authors<'a> {
    /// Authors from parallel lists of account ids and models. A missing or empty model is not
    /// known and is never filled with the account's default: it matches every model, so the
    /// author caps a same-provider reviewer at a fresh session. (A resolved model already
    /// names the default when that is what Tamma asked for.)
    pub fn resolve(registry: &'a Registry, accounts: &[String], models: &[String]) -> Self {
        let mut out = Authors::default();
        for (i, id) in accounts.iter().enumerate() {
            let Some(account) = registry.get(id) else {
                out.unknown = true;
                continue;
            };
            let model = models
                .get(i)
                .map(|m| m.trim().to_owned())
                .unwrap_or_default();
            out.known.push(Author { account, model });
        }
        out
    }

    fn wrote_with(&self, account: &str) -> bool {
        self.known
            .iter()
            .any(|a| a.account.instance_id.as_str().eq_ignore_ascii_case(account))
    }
}

/// How independent `account` running `model` is from the known authors (ordering only).
pub(crate) fn class_of(
    account: &ProviderInstance,
    model: &str,
    authors: &[Author<'_>],
) -> ReviewerIndependence {
    let vendor = account.driver.vendor();
    let model = if model.trim().is_empty() {
        account.default_model.as_deref().unwrap_or_default()
    } else {
        model
    };
    let same_company: Vec<_> = authors
        .iter()
        .filter(|a| a.account.driver.vendor() == vendor)
        .collect();
    if same_company.is_empty() {
        ReviewerIndependence::CrossProvider
    } else if same_company.iter().all(|a| !same_model(model, &a.model)) {
        ReviewerIndependence::CrossModel
    } else {
        ReviewerIndependence::FreshSession
    }
}

/// How independent `account` running `model` is from `authors` — what a review records. With
/// an author that cannot be found, never more than a fresh session.
pub fn classify(
    account: &ProviderInstance,
    model: &str,
    authors: &Authors<'_>,
) -> ReviewerIndependence {
    if authors.unknown {
        return ReviewerIndependence::FreshSession;
    }
    class_of(account, model, &authors.known)
}

/// How a ranked entry's model stands when Tamma falls back down a ranking. Ordered best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The person ranked this model by name, or it is one Tamma suggests
    /// ([`crate::suggestions::listed_model`]).
    Known,
    /// Nobody chose it by name and Tamma does not know it: an account's unnamed default, or a
    /// model Tamma added (a reviewer's second opinion).
    Unknown,
    /// Nobody chose it by name and it is a small or local model
    /// ([`crate::suggestions::weak_model`]), or the account's unnamed default may be one. It
    /// never runs without the person: Tamma asks first.
    Weak,
}

/// Where `account` on `model` stands; `named` is whether the person's ranking names this
/// model for this account. A named model keeps its place whatever it is.
pub fn standing(account: &ProviderInstance, model: &str, named: bool) -> Standing {
    if named || crate::suggestions::listed_model(account, model) {
        Standing::Known
    } else if crate::suggestions::weak_model(account, model) {
        Standing::Weak
    } else {
        Standing::Unknown
    }
}

/// Every role's fallback order: [`Standing::Known`] entries, then unknown ones, then weak ones,
/// each group in ranking order. A ranked model the person named keeps its place; only a model
/// nobody chose gives way, so a suggested model on another signed-in account is tried before
/// an account's unknown default or a local model. `then` orders within a group (the reviewer
/// rule); the sort is stable. `named` says which entries the person ranked by name.
fn order_by_standing<K: Ord>(
    registry: &Registry,
    entries: &mut [ChainEntry],
    named: impl Fn(&ChainEntry) -> bool,
    then: impl Fn(&ChainEntry) -> K,
) {
    entries.sort_by_cached_key(|e| (entry_standing(registry, e, named(e)), then(e)));
}

/// Where a ranked entry stands ([`standing`]); an entry whose account is gone is unknown.
pub fn entry_standing(registry: &Registry, entry: &ChainEntry, named: bool) -> Standing {
    registry
        .get(&entry.instance_id)
        .map_or(Standing::Unknown, |account| {
            standing(account, &entry.model, named)
        })
}

/// The fallback order of a ranking for work other than a review: see [`order_by_standing`].
pub fn fallback_order(
    registry: &Registry,
    mut entries: Vec<ChainEntry>,
    named: impl Fn(&ChainEntry) -> bool,
) -> Vec<ChainEntry> {
    order_by_standing(registry, &mut entries, named, |_| ());
    entries
}

/// Which kind of model ([`crate::model_kinds`]) a review's independence was judged on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndependenceBasis {
    /// The reviewer and every author reported the model that ran.
    Reported,
    /// Nobody reported a model: the models Tamma asked the tools for.
    Resolved,
    /// Some sides reported and some did not: each side's reported model where known, its
    /// resolved model otherwise.
    Mixed,
}

/// A finished review's independence and what it was judged on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndependenceCheck {
    pub independence: ReviewerIndependence,
    pub basis: IndependenceBasis,
    /// The reported models show less independence than the resolved ones alone claimed: the
    /// reviewer ran on an author's model after all. A failure to surface, never hidden behind
    /// the resolved value.
    pub failed: bool,
}

/// A model entry, when it names one.
fn known(m: Option<&String>) -> Option<&str> {
    m.map(|m| m.trim()).filter(|m| !m.is_empty())
}

/// How independent a finished review was. Each side is judged on its reported model where it
/// has one and its resolved model otherwise, so a report from either side counts as evidence.
/// `author_*` are parallel to `author_accounts`; an empty entry is not known.
pub fn check_independence(
    registry: &Registry,
    account: &ProviderInstance,
    resolved: &str,
    reported: Option<&str>,
    author_accounts: &[String],
    author_resolved: &[String],
    author_reported: &[String],
) -> IndependenceCheck {
    let reported = reported.map(str::trim).filter(|m| !m.is_empty());
    let authors_reported: Vec<bool> = (0..author_accounts.len())
        .map(|i| known(author_reported.get(i)).is_some())
        .collect();
    let author_models: Vec<String> = (0..author_accounts.len())
        .map(|i| {
            known(author_reported.get(i))
                .or(known(author_resolved.get(i)))
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    let on = |model: &str, models: &[String]| {
        classify(
            account,
            model,
            &Authors::resolve(registry, author_accounts, models),
        )
    };
    let on_resolved = on(resolved, author_resolved);
    let independence = on(reported.unwrap_or(resolved), &author_models);
    let basis = match (reported.is_some(), authors_reported.iter().all(|r| *r)) {
        (true, true) => IndependenceBasis::Reported,
        (false, _) if !authors_reported.contains(&true) => IndependenceBasis::Resolved,
        _ => IndependenceBasis::Mixed,
    };
    IndependenceCheck {
        independence,
        basis,
        failed: independence > on_resolved,
    }
}

/// The reviewer order for a ranking: the fallback order ([`order_by_standing`]), and within each
/// standing a different provider first, then a different model from the same provider, then
/// the same model in a fresh session — each in ranking order, another account before the
/// author's own. Being independent of the author never earns a model nobody chose the review
/// over a known one. When the ranking names no listed different model, each ranked account's
/// first other model that the role's rules allow (`permits`) is added, a listed one before any
/// other, so a single-provider setup still gets a second opinion; an added model is never
/// named. Never empty when `entries` is not.
pub fn reviewer_order(
    registry: &Registry,
    entries: Vec<ChainEntry>,
    authors: &Authors<'_>,
    named: impl Fn(&ChainEntry) -> bool,
    permits: impl Fn(&ProviderInstance, &str) -> bool,
) -> Vec<ChainEntry> {
    let class = |e: &ChainEntry| {
        registry
            .get(&e.instance_id)
            .map_or(ReviewerIndependence::FreshSession, |account| {
                class_of(account, &e.model, &authors.known)
            })
    };
    let listed = |e: &ChainEntry| {
        registry
            .get(&e.instance_id)
            .is_some_and(|account| crate::suggestions::listed_model(account, &e.model))
    };
    let mut out = entries;
    if !out
        .iter()
        .any(|e| class(e) == ReviewerIndependence::CrossModel && listed(e))
    {
        let mut extra: Vec<ChainEntry> = Vec::new();
        for e in &out {
            let Some(account) = registry.get(&e.instance_id) else {
                continue;
            };
            let others: Vec<&String> = account
                .models
                .iter()
                .filter(|m| {
                    !m.trim().is_empty()
                        && permits(account, m)
                        && class_of(account, m, &authors.known) == ReviewerIndependence::CrossModel
                        && !out.iter().chain(&extra).any(|x| {
                            x.instance_id.eq_ignore_ascii_case(&e.instance_id) && x.model == **m
                        })
                })
                .collect();
            let other = others
                .iter()
                .find(|m| crate::suggestions::listed_model(account, m))
                .or(others.first());
            if let Some(model) = other {
                extra.push(ChainEntry {
                    instance_id: e.instance_id.clone(),
                    model: (*model).clone(),
                    tier: None,
                    allow_roles: e.allow_roles.clone(),
                    deny_roles: e.deny_roles.clone(),
                });
            }
        }
        out.extend(extra);
    }
    // An added model is one the ranking does not hold, so the ranking never names it.
    order_by_standing(registry, &mut out, named, |e| {
        (class(e), authors.wrote_with(&e.instance_id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chains::SwitchPolicy;

    fn saved(id: &str, project: Option<&str>, role: Option<&str>, account: &str) -> ProviderChain {
        ProviderChain {
            id: id.into(),
            scope: crate::chains::ChainScope {
                project: project.map(Into::into),
                role: role.map(Into::into),
                ..Default::default()
            },
            entries: vec![ChainEntry {
                instance_id: account.into(),
                model: String::new(),
                tier: None,
                allow_roles: vec![],
                deny_roles: vec![],
            }],
            policy: SwitchPolicy::default(),
        }
    }

    fn config(chains: Vec<ProviderChain>) -> ChainConfig {
        ChainConfig {
            chains: chains.into_iter().map(|c| (c.id.clone(), c)).collect(),
            ..ChainConfig::default()
        }
    }

    fn account_for(added: &[ProviderChain], id: &str) -> String {
        added
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.entries[0].instance_id.clone())
            .unwrap_or_else(|| panic!("{id} not set up: {added:?}"))
    }

    fn set_up(mut cfg: ChainConfig) -> (ChainConfig, Vec<ProviderChain>) {
        migrate_legacy_roles(&mut cfg);
        let added = inherited_rankings(&cfg).added;
        (cfg, added)
    }

    fn entry(account: &str) -> ChainEntry {
        ChainEntry {
            instance_id: account.into(),
            model: String::new(),
            tier: None,
            allow_roles: vec![],
            deny_roles: vec![],
        }
    }

    fn ranked(id: &str, project: Option<&str>, role: &str, accounts: &[&str]) -> ProviderChain {
        let mut chain = saved(id, project, Some(role), accounts[0]);
        chain.entries = accounts.iter().map(|a| entry(a)).collect();
        chain
    }

    fn ranked_ids(cfg: &ChainConfig, id: &str) -> Vec<String> {
        cfg.chains
            .get(id)
            .unwrap_or_else(|| panic!("{id} missing: {:?}", cfg.chains.keys()))
            .entries
            .iter()
            .map(|e| e.instance_id.clone())
            .collect()
    }

    /// D15-1 upgrade fixture: rankings saved under `triager`, `planner`, `security`,
    /// `implementer` and `lead` (with the grouped page's other steps) become canonical
    /// rankings with zero data loss, and `triager` is gone.
    #[test]
    fn legacy_rankings_move_to_canonical_roles_with_zero_data_loss() {
        let mut implementer = ranked("desktop-implementer", None, "implementer", &["a", "b"]);
        implementer.entries[0].deny_roles = vec!["implementer".into()];
        implementer.entries[1].allow_roles = vec!["reviewer-security".into(), "lead".into()];
        let chains = vec![
            implementer,
            ranked("desktop-debugger", None, "debugger", &["a", "b"]),
            ranked("desktop-repairer", None, "repairer", &["a", "b", "c"]),
            ranked("desktop-devops", None, "devops", &["a", "b"]),
            ranked("desktop-architect", None, "architect", &["q"]),
            ranked("desktop-planner", None, "planner", &["p", "q"]),
            ranked("desktop-reviewer", None, "reviewer", &["r"]),
            ranked("desktop-security", None, "security", &["s"]),
            ranked("desktop-researcher", None, "researcher", &["t"]),
            ranked("desktop-analyst", None, "analyst", &["t"]),
            ranked("desktop-triager", None, "triager", &["t", "x"]),
            ranked("desktop-lead@shop", Some("shop"), "lead", &["l"]),
            ranked("desktop-orchestrator", None, "orchestrator", &["o"]),
            ranked("desktop-tech-writer", None, "tech-writer", &["w"]),
            ranked("desktop-ux-designer", None, "ux-designer", &["u"]),
            ranked("desktop-tester", None, "tester", &["e"]),
        ];
        let before = config(chains.clone());
        let mut cfg = before.clone();
        let set = |keys: &[&str]| keys.iter().map(|k| (*k).to_owned()).collect();
        cfg.role_offers = [
            ("chat".to_owned(), set(&["o"])),
            ("developer".to_owned(), set(&["a", "b"])),
            ("lead".to_owned(), set(&["t"])),
            ("writer".to_owned(), set(&["w"])),
            ("reviewer".to_owned(), set(&["r"])),
        ]
        .into_iter()
        .collect();
        cfg.roles_setup_notice = vec!["lead".into(), "writer".into()];
        cfg.roles_appended = vec![crate::chains::RolesAppended {
            instance_id: "a".into(),
            account: "A".into(),
            work_roles: vec!["chat".into(), "developer".into()],
            revision: 3,
        }];
        assert!(migrate_legacy_roles(&mut cfg));

        // Every chain names a canonical role, under its canonical id.
        for c in cfg.chains.values() {
            let role = c.scope.role.as_deref().unwrap();
            assert!(CanonicalRole::parse(role).is_some(), "{role} in {}", c.id);
        }
        assert_eq!(ranked_ids(&cfg, "desktop-developer"), ["a", "b", "c"]);
        assert_eq!(ranked_ids(&cfg, "desktop-devops"), ["a", "b"]);
        assert_eq!(ranked_ids(&cfg, "desktop-architect"), ["q", "p"]);
        assert_eq!(ranked_ids(&cfg, "desktop-pentester"), ["s"]);
        assert_eq!(ranked_ids(&cfg, "desktop-reviewer"), ["r"]);
        assert_eq!(ranked_ids(&cfg, "desktop-product_owner"), ["t", "x"]);
        assert_eq!(ranked_ids(&cfg, "desktop-researcher"), ["t"]);
        assert_eq!(ranked_ids(&cfg, "desktop-product_owner@shop"), ["l"]);
        assert_eq!(ranked_ids(&cfg, "desktop-researcher@shop"), ["l"]);
        assert_eq!(ranked_ids(&cfg, "desktop-tech_writer"), ["w"]);
        assert_eq!(ranked_ids(&cfg, "desktop-ux_designer"), ["u"]);
        assert_eq!(ranked_ids(&cfg, "desktop-orchestrator"), ["o"]);
        // Entry rules name canonical roles (`lead` both of its roles).
        let dev = &cfg.chains["desktop-developer"];
        assert_eq!(dev.entries[0].deny_roles, ["developer"]);
        assert_eq!(
            dev.entries[1].allow_roles,
            ["reviewer", "product_owner", "researcher"]
        );

        // Zero data loss: every account of every older ranking ranks its canonical role(s)
        // for the same scope.
        for old in &chains {
            let role = old.scope.role.as_deref().unwrap();
            for target in legacy_roles(role) {
                let scope = scope_as(&old.scope, target.as_str());
                let moved = cfg.chains.values().find(|c| c.scope == scope).unwrap();
                for e in &old.entries {
                    assert!(
                        moved.entries.iter().any(|m| m.instance_id == e.instance_id),
                        "{} lost an entry moving to {}",
                        old.id,
                        moved.id
                    );
                }
            }
        }

        // Offers, notices and appends follow each former page id to its canonical roles.
        let offered = |role: &str| cfg.role_offers.get(role).cloned().unwrap_or_default();
        assert_eq!(offered("orchestrator"), set(&["o"]));
        assert_eq!(offered("devops"), set(&["a", "b"]));
        assert_eq!(offered("product_owner"), set(&["t"]));
        assert_eq!(offered("researcher"), set(&["t"]));
        assert_eq!(offered("tech_writer"), set(&["w"]));
        assert_eq!(offered("pentester"), set(&["r"]));
        assert!(!cfg.role_offers.contains_key("chat"));
        assert_eq!(
            cfg.roles_setup_notice,
            ["product_owner", "researcher", "tech_writer"]
        );
        assert_eq!(
            cfg.roles_appended[0].work_roles,
            ["orchestrator", "developer", "devops"]
        );

        // `triager` is gone: no ranking, rule, offer or notice names it. Only the note of the
        // older orders merged into the product owner's says where one came from.
        let mut rest = cfg.clone();
        let merged = std::mem::take(&mut rest.roles_merged);
        let wire = serde_json::to_string(&rest).unwrap();
        assert!(!wire.contains("triager"), "{wire}");
        for m in &merged {
            for order in &m.orders {
                let mut order = order.clone();
                order.from.clear();
                assert!(!serde_json::to_string(&order).unwrap().contains("triager"));
            }
        }
        assert!(merged
            .iter()
            .any(|m| m.scope.role.as_deref() == Some("product_owner")
                && m.orders.iter().any(|o| o.from == "triager")));
        let again = cfg.clone();
        assert!(!migrate_legacy_roles(&mut cfg));
        assert_eq!(cfg, again);
    }

    /// Older steps that become one canonical role merge without loosening anything: the
    /// first step's order is kept, an entry both steps ranked keeps every role either denied
    /// and only the roles both allowed, the ranking keeps every model either step denied and
    /// only the models both allowed, and each older order is kept for the person to check.
    #[test]
    fn merged_older_orders_never_loosen_a_rule_and_are_kept_to_check() {
        use crate::chains::{MergedOrder, RoleModels};
        let mut implementer = ranked("desktop-implementer", None, "implementer", &["a", "b", "c"]);
        implementer.entries[1].allow_roles = vec!["tester".into(), "reviewer".into()];
        implementer.entries[2].allow_roles = vec!["tester".into()];
        implementer.policy.role_models = Some(RoleModels {
            allow: vec!["anthropic".into()],
            deny: vec![],
        });
        let mut debugger = ranked("desktop-debugger", None, "debugger", &["b", "a"]);
        debugger.entries[1].deny_roles = vec!["debugger".into()];
        debugger.entries[0].allow_roles = vec!["tester".into()];
        debugger.policy.role_models = Some(RoleModels {
            allow: vec!["anthropic/claude-opus-5-5".into(), "openai".into()],
            deny: vec!["anthropic/claude-haiku-5-5".into()],
        });
        let mut repairer = ranked("desktop-repairer", None, "repairer", &["c"]);
        repairer.entries[0].allow_roles = vec!["reviewer".into()];
        let saved = [implementer, debugger, repairer];
        let mut cfg = config(saved.to_vec());
        assert!(migrate_legacy_roles(&mut cfg));

        // The order the grouped page showed first (the implementer's) is kept.
        assert_eq!(ranked_ids(&cfg, "desktop-developer"), ["a", "b", "c"]);
        let dev = &cfg.chains["desktop-developer"];
        // `a`: the debugger's step denied it its own work, so the developer's is denied.
        assert_eq!(dev.entries[0].deny_roles, ["developer"]);
        assert!(dev.entries[0].allow_roles.is_empty());
        // `b`: only the roles both steps allowed.
        assert_eq!(dev.entries[1].allow_roles, ["tester"]);
        // `c`: the two steps allowed no role in common, so it serves none.
        let c = &dev.entries[2];
        for role in ["tester", "reviewer", "developer"] {
            let allowed = c.allow_roles.is_empty() || c.allow_roles.iter().any(|r| r == role);
            let denied = c.deny_roles.iter().any(|r| r == role);
            assert!(!allowed || denied, "c may serve {role}: {c:?}");
        }
        // Models: the narrower allow rule of each pair, and every denied model.
        let models = dev.policy.role_models.clone().unwrap();
        assert_eq!(models.allow, ["anthropic/claude-opus-5-5"]);
        assert_eq!(models.deny, ["anthropic/claude-haiku-5-5"]);

        // Every older order is kept, as saved, for the one ranking it became.
        assert_eq!(cfg.roles_merged.len(), 1, "{:?}", cfg.roles_merged);
        let merged = &cfg.roles_merged[0];
        assert_eq!(merged.scope, scope_as(&saved[0].scope, "developer"));
        let orders: Vec<(&str, Vec<&str>)> = merged
            .orders
            .iter()
            .map(|MergedOrder { from, entries }| {
                (
                    from.as_str(),
                    entries.iter().map(|e| e.instance_id.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            orders,
            [
                ("implementer", vec!["a", "b", "c"]),
                ("debugger", vec!["b", "a"]),
                ("repairer", vec!["c"]),
            ]
        );
        assert_eq!(merged.orders[1].entries[1].deny_roles, ["developer"]);

        // A role that only moved (one older order) is not reported as merged.
        let mut single = config(vec![ranked("desktop-planner", None, "planner", &["p"])]);
        migrate_legacy_roles(&mut single);
        assert!(single.roles_merged.is_empty());
        // Running it again changes nothing.
        let again = cfg.clone();
        assert!(!migrate_legacy_roles(&mut cfg));
        assert_eq!(cfg, again);
    }

    /// Roles that shared one ranking on the grouped page take it when only one of them was
    /// saved: DevOps the developer's, `pentester` the reviewer's, `product_owner` the
    /// research one (the former `lead`).
    #[test]
    fn roles_that_shared_a_ranking_keep_sharing_it_after_the_move() {
        let mut cfg = config(vec![
            ranked("desktop-implementer", None, "implementer", &["dev"]),
            ranked("desktop-reviewer", None, "reviewer", &["rev"]),
            ranked(
                "desktop-researcher@shop",
                Some("shop"),
                "researcher",
                &["lead"],
            ),
        ]);
        migrate_legacy_roles(&mut cfg);
        assert_eq!(ranked_ids(&cfg, "desktop-devops"), ["dev"]);
        assert_eq!(ranked_ids(&cfg, "desktop-pentester"), ["rev"]);
        assert_eq!(ranked_ids(&cfg, "desktop-product_owner@shop"), ["lead"]);
        assert!(!cfg.chains.contains_key("desktop-product_owner"));
    }

    /// v0.1.12 saved 11 steps: after the move, the one role it never covered that has a
    /// closest role (UX design, the developer's) is set up once; roles nothing ranked stay
    /// unranked.
    #[test]
    fn roles_added_since_v0_1_12_take_their_kind_of_works_order_once() {
        let v0_1_12 = [
            "researcher",
            "analyst",
            "planner",
            "tester",
            "implementer",
            "reviewer",
            "debugger",
            "orchestrator",
            "tech-writer",
            "architect",
            "triager",
        ];
        let cfg = config(
            v0_1_12
                .iter()
                .map(|r| {
                    let account = if *r == "reviewer" { "spare" } else { "work" };
                    saved(&chain_id(r), None, Some(r), account)
                })
                .collect(),
        );
        let (moved, added) = set_up(cfg);
        let ids: Vec<&str> = added.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["desktop-ux_designer"]);
        assert_eq!(account_for(&added, "desktop-ux_designer"), "work");
        assert_eq!(ranked_ids(&moved, "desktop-pentester"), ["spare"]);
        for unranked in ["sre", "dba", "scrum_master", "support"] {
            assert!(
                !moved.chains.contains_key(&chain_id(unranked)),
                "{unranked}"
            );
        }
        let mut after = moved.clone();
        for c in added {
            after.chains.insert(c.id.clone(), c);
        }
        assert_eq!(
            inherited_rankings(&after),
            RolesSetup::default(),
            "runs once"
        );
    }

    /// A global chain without a role routed every unranked kind of work before roles: setup
    /// turns it into global rankings for exactly those, and nothing else. A project's own
    /// order without a role is left unused (the Roles page could neither show nor remove the
    /// rankings it would become) and reported.
    #[test]
    fn a_chain_without_a_role_becomes_rankings_for_the_work_it_routed() {
        let cfg = config(vec![
            saved("everything", None, None, "cli"),
            saved("desktop-orchestrator", None, Some("orchestrator"), "chat"),
            saved("shop-all", Some("shop"), None, "shop-acct"),
        ]);
        let setup = inherited_rankings(&cfg);
        let added = &setup.added;
        assert!(added
            .iter()
            .all(|c| c.scope.role.as_deref() != Some("orchestrator")));
        assert_eq!(account_for(added, "desktop-developer"), "cli");
        assert_eq!(account_for(added, "desktop-pentester"), "cli");
        assert!(added.iter().all(|c| c.scope.project.is_none()), "{added:?}");
        assert_eq!(
            added.len(),
            14,
            "every role but the orchestrator: {added:?}"
        );
        assert_eq!(setup.unused_project_orders, ["shop"]);
        // With nothing to inherit from, nothing is invented.
        assert_eq!(inherited_rankings(&config(vec![])), RolesSetup::default());
        let only_chat = config(vec![saved(
            "desktop-orchestrator",
            None,
            Some("orchestrator"),
            "a",
        )]);
        assert_eq!(inherited_rankings(&only_chat), RolesSetup::default());
    }

    /// Only a project's order without a role: no ranking is added for the project, so the
    /// global rankings the person saves later on the Roles page decide its work.
    #[test]
    fn a_projects_order_without_a_role_never_becomes_rankings() {
        let cfg = config(vec![saved("shop-all", Some("shop"), None, "shop-acct")]);
        let setup = inherited_rankings(&cfg);
        assert!(setup.added.is_empty(), "{:?}", setup.added);
        assert_eq!(setup.unused_project_orders, ["shop"]);
    }

    /// A role takes the ranking it used to share before a chain without a role: `pentester`
    /// takes the reviewer's, not the global default's.
    #[test]
    fn a_new_role_takes_its_former_siblings_order_before_a_chain_without_a_role() {
        let cfg = config(vec![
            saved("default", None, None, "cli"),
            saved("desktop-reviewer", None, Some("reviewer"), "spare"),
        ]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-pentester"), "spare");
        // A role with no sibling saved still takes the chain without a role.
        assert_eq!(account_for(&added, "desktop-developer"), "cli");
        assert_eq!(account_for(&added, "desktop-ux_designer"), "cli");
    }

    /// Rules on a copied entry that named the source role name the new role, so the copy is
    /// allowed (and refused) for the new role as it was for the old one; other rules stay.
    #[test]
    fn copied_entries_carry_their_rules_over_to_the_new_role() {
        let mut reviewer = saved("desktop-reviewer", None, Some("reviewer"), "spare");
        reviewer.entries[0].allow_roles = vec!["reviewer".into(), "reviewer-security".into()];
        reviewer.entries[0].deny_roles = vec!["coding".into()];
        let mut barred = reviewer.entries[0].clone();
        barred.instance_id = "barred".into();
        barred.allow_roles = vec![];
        barred.deny_roles = vec!["reviewer".into()];
        reviewer.entries.push(barred);
        let mut cfg = config(vec![reviewer]);
        let added = inherited_rankings(&cfg).added;
        let pentester = added.iter().find(|c| c.id == "desktop-pentester").unwrap();
        assert_eq!(pentester.entries[0].allow_roles, ["pentester"]);
        assert_eq!(pentester.entries[0].deny_roles, ["coding"]);
        assert_eq!(pentester.entries[1].deny_roles, ["pentester"]);
        for c in &added {
            cfg.chains.insert(c.id.clone(), c.clone());
        }
        // `security` is an older name for `pentester`: it routes by the same ranking.
        let req = RoutingRequest {
            role: Some("security".into()),
            ..RoutingRequest::default()
        };
        assert_eq!(
            cfg.resolve_role_ranking(&req).map(|c| c.id.as_str()),
            Some("desktop-pentester")
        );
        // A chain without a role keeps its rules exactly: they applied to every role already.
        let mut roleless = saved("default", None, None, "cli");
        roleless.entries[0].deny_roles = vec!["developer".into()];
        let added = inherited_rankings(&config(vec![roleless])).added;
        let developer = added.iter().find(|c| c.id == "desktop-developer").unwrap();
        assert_eq!(developer.entries[0].deny_roles, ["developer"]);
    }

    /// A role set up in this pass is never a source for its siblings. With only a chain
    /// without a role, whose entries carry per-role rules (cheap never develops, strong only
    /// develops), DevOps takes that chain's rules as they are.
    #[test]
    fn roles_set_up_in_one_pass_never_copy_each_other() {
        let mut roleless = saved("default", None, None, "cheap");
        roleless.entries[0].deny_roles = vec!["developer".into()];
        let mut strong = roleless.entries[0].clone();
        strong.instance_id = "strong".into();
        strong.deny_roles = vec![];
        strong.allow_roles = vec!["developer".into()];
        roleless.entries.push(strong);
        let added = inherited_rankings(&config(vec![roleless])).added;
        for role in ["developer", "devops"] {
            let chain = added
                .iter()
                .find(|c| c.id == chain_id(role))
                .unwrap_or_else(|| panic!("{role} not set up: {added:?}"));
            assert_eq!(chain.entries[0].deny_roles, ["developer"], "{role}");
            assert_eq!(chain.entries[1].allow_roles, ["developer"], "{role}");
        }
        // A project's own developer order sets up its DevOps for that project, even when the
        // global pass just set DevOps up from another source.
        let cfg = config(vec![
            saved("default", None, None, "cli"),
            saved(
                "desktop-developer@shop",
                Some("shop"),
                Some("developer"),
                "shop-acct",
            ),
        ]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-devops"), "cli");
        assert_eq!(account_for(&added, "desktop-devops@shop"), "shop-acct");
    }

    /// A project's own roles are set up for that project from its own choices.
    #[test]
    fn a_projects_own_orders_set_up_its_new_roles() {
        let cfg = config(vec![saved(
            "desktop-developer@shop",
            Some("shop"),
            Some("developer"),
            "shop-acct",
        )]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-devops@shop"), "shop-acct");
        assert_eq!(account_for(&added, "desktop-ux_designer@shop"), "shop-acct");
        assert!(added
            .iter()
            .all(|c| c.scope.project.as_deref() == Some("shop")));
    }

    #[test]
    fn every_role_name_routes_and_records_as_its_canonical_role() {
        assert_eq!(canonical_role("reviewer-security"), "reviewer");
        assert_eq!(canonical_role("coder"), "developer");
        assert_eq!(canonical_role("Implementer"), "developer");
        assert_eq!(canonical_role("orc"), "orchestrator");
        assert_eq!(canonical_role("ux-designer"), "ux_designer");
        assert_eq!(canonical_role("lead"), "product_owner");
        assert_eq!(canonical_role("unknown"), "unknown");
        assert_eq!(recorded_role(None), "orchestrator");
        assert_eq!(recorded_role(Some(" ")), "orchestrator");
        assert_eq!(recorded_role(Some("triager")), "product_owner");
        assert_eq!(recorded_role(Some("decisions")), "decisions");
        for role in TAMMA_AI_ROUTING_ROLES {
            assert!(CanonicalRole::parse(role).is_some(), "{role}");
        }
    }

    #[test]
    fn model_aliases_compare_as_the_same_model() {
        assert!(same_model("sonnet", "claude-sonnet-4-5"));
        assert!(same_model("anthropic/claude-opus-5-5", "claude-opus-5-5"));
        assert!(!same_model("claude-haiku-5-5", "claude-opus-5-5"));
        assert!(
            same_model("", "claude-opus-5-5"),
            "unknown is never independent"
        );
    }

    fn signed_in(registry: &mut Registry, id: &str, driver: &str, login_hash: &str) {
        let spec = crate::registry::InstanceSpec {
            instance_id: id.into(),
            driver: driver.into(),
            models: vec![format!("{driver}-model")],
            ..Default::default()
        };
        registry.create(spec, 1).unwrap();
        registry.live_mut(id).unwrap().auth_identity = Some(crate::registry::AuthIdentity {
            hash: login_hash.into(),
            credential_generation: 1,
        });
    }

    /// Every role falls back to a known model before an unknown default, and to that before a
    /// weak one; a model the person named keeps its place, and an account that is gone is
    /// unknown.
    #[test]
    fn the_fallback_order_puts_known_models_first_and_weak_ones_last() {
        let mut registry = Registry::default();
        for (id, driver) in [
            ("claude", "claudeAgent"),
            ("opencode", "opencode"),
            ("kimi", "acpRegistry:kimi-code"),
        ] {
            registry
                .create(
                    crate::registry::InstanceSpec {
                        instance_id: id.into(),
                        driver: driver.into(),
                        ..crate::registry::InstanceSpec::default()
                    },
                    0,
                )
                .unwrap();
        }
        registry.live_mut("claude").unwrap().models = vec!["claude-opus-5-5".into()];
        registry.live_mut("opencode").unwrap().models = vec!["ollama/qwen2.5:7b".into()];
        let entry = |id: &str, model: &str| ChainEntry {
            instance_id: id.into(),
            model: model.into(),
            tier: None,
            allow_roles: vec![],
            deny_roles: vec![],
        };
        let order = fallback_order(
            &registry,
            vec![
                entry("opencode", ""),
                entry("gone", ""),
                entry("kimi", ""),
                entry("opencode", "ollama/llama3.2:3b"),
                entry("claude", ""),
            ],
            |e| e.model == "ollama/llama3.2:3b",
        );
        let ids: Vec<(&str, &str)> = order
            .iter()
            .map(|e| (e.instance_id.as_str(), e.model.as_str()))
            .collect();
        assert_eq!(
            ids,
            [
                ("opencode", "ollama/llama3.2:3b"),
                ("claude", ""),
                ("gone", ""),
                ("kimi", ""),
                ("opencode", ""),
            ]
        );
    }

    /// The same email signed in to Claude and to Codex: the login never blocks a review by
    /// another company.
    #[test]
    fn the_same_login_at_another_company_is_still_cross_provider() {
        let mut registry = Registry::default();
        signed_in(&mut registry, "claude", "claudeAgent", "same-email-hash");
        signed_in(&mut registry, "codex", "codex", "same-email-hash");
        signed_in(&mut registry, "claude-2", "claudeAgent", "same-email-hash");
        let authors =
            Authors::resolve(&registry, &["claude".into()], &["claudeAgent-model".into()]);
        let codex = registry.get("codex").unwrap();
        assert_eq!(
            classify(codex, "codex-model", &authors),
            ReviewerIndependence::CrossProvider
        );
        let entry = |id: &str, model: &str| ChainEntry {
            instance_id: id.into(),
            model: model.into(),
            tier: None,
            allow_roles: vec![],
            deny_roles: vec![],
        };
        let order = reviewer_order(
            &registry,
            vec![
                entry("claude-2", "claudeAgent-model"),
                entry("codex", "codex-model"),
            ],
            &authors,
            |e| !e.model.is_empty(),
            |_, _| true,
        );
        assert_eq!(order[0].instance_id, "codex");
        // Two Claude accounts with the same login are never cross-provider.
        let claude_2 = registry.get("claude-2").unwrap();
        assert_ne!(
            classify(claude_2, "claudeAgent-model", &authors),
            ReviewerIndependence::CrossProvider
        );
    }
}
