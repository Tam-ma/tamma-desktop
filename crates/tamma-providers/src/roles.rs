//! Roles: the kinds of work Tamma routes, and the ordered account + model list behind each.
//!
//! Workflows, delegations and Tamma AI runs name a *role* (`implementer`, `reviewer`, …),
//! never an account. Each role resolves through its saved ranking (a [`ProviderChain`] with
//! id `desktop-<routing role>`): the first available entry runs the turn and the hub falls
//! back down the list when one is out of quota, unavailable or failing.
//!
//! The Roles settings page groups the routing roles into a short list of kinds of work
//! ([`WORK_ROLES`]). Saving a work role writes the same ranking to each of its routing roles,
//! keeping any switching policy and allow / deny rules already saved for them.
//!
//! Reviews add one rule ([`ReviewerIndependence`]): the reviewer is the first entry from a
//! different provider than the author, else a different model from the same provider, else
//! the same model in a fresh session that sees none of the author's conversation. A review
//! never blocks because a second provider is missing. A review that ran on a weak model
//! records [`ReviewerIndependence::WeakFallback`] whatever its company: independence is never
//! bought with a weak model.

use serde::{Deserialize, Serialize};

use crate::chains::{ChainConfig, ChainEntry, ProviderChain, RoutingRequest, SwitchPolicy};
use crate::registry::{ProviderInstance, Registry};

/// Stable code (in `data.code`) when work needs a role that has no saved ranking. Nothing is
/// ever routed to an account the person did not put in order: the caller asks instead (the
/// app opens Settings → AI accounts → Roles; the command line says where to choose).
pub const NEEDS_RANKING: &str = "ROLES.NEEDS_RANKING";

/// What a person reads when a role has no ranking yet.
pub const NEEDS_RANKING_MESSAGE: &str =
    "Choose which accounts do each kind of work first: in Tamma, open Settings → AI accounts → Roles.";

/// The [`NEEDS_RANKING`] error for these work roles (ids from [`WORK_ROLES`]).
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

/// The owner's role id whose model list routes `routing_role` (one of [`WORK_ROLES`]'s `id`s:
/// `chat`, `developer`, `tester`, `architect`, `reviewer`, `writer`, `ux_designer`, `lead`).
///
/// Every role-bearing turn and step event records this value in `role` so all records of one
/// turn agree on what actually happened. Empty / `None` routes as `chat` (the hub's default
/// routing role); a role outside [`WORK_ROLES`] (such as `decisions`) keeps its trimmed
/// lowercase name.
pub fn recorded_role(routing_role: Option<&str>) -> String {
    match routing_role.map(str::trim).filter(|r| !r.is_empty()) {
        None => "chat".into(),
        Some(r) => work_role_of(r)
            .map(|w| w.id.to_owned())
            .unwrap_or_else(|| r.to_ascii_lowercase()),
    }
}

/// The work role id a routing role belongs to, or the routing role itself when unknown.
pub fn work_role_id(routing_role: Option<&str>) -> &str {
    match routing_role {
        Some(r) => work_role_of(r).map_or(r, |w| w.id),
        None => "chat",
    }
}

/// One kind of work on the Roles page and the routing roles it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WorkRole {
    pub id: &'static str,
    /// Routing roles (as workflows and agents name them). The first one is primary: its saved
    /// ranking is what the page shows.
    pub routing_roles: &'static [&'static str],
}

/// The kinds of work, Chat (the project's Tamma) first.
pub const WORK_ROLES: &[WorkRole] = &[
    WorkRole {
        id: "chat",
        routing_roles: &["orchestrator"],
    },
    WorkRole {
        id: "developer",
        routing_roles: &["implementer", "debugger", "repairer", "devops"],
    },
    WorkRole {
        id: "tester",
        routing_roles: &["tester"],
    },
    WorkRole {
        id: "architect",
        routing_roles: &["architect", "planner"],
    },
    WorkRole {
        id: "reviewer",
        routing_roles: &["reviewer", "security"],
    },
    WorkRole {
        id: "writer",
        routing_roles: &["tech-writer"],
    },
    WorkRole {
        id: "ux_designer",
        routing_roles: &["ux-designer"],
    },
    WorkRole {
        id: "lead",
        routing_roles: &["researcher", "analyst", "triager"],
    },
];

/// The work role by its page id.
pub fn work_role(id: &str) -> Option<&'static WorkRole> {
    WORK_ROLES.iter().find(|r| r.id == id)
}

/// The work role a routing role belongs to (aliases such as `coder` or `orc` included).
pub fn work_role_of(routing_role: &str) -> Option<&'static WorkRole> {
    let role = canonical_role(routing_role);
    WORK_ROLES
        .iter()
        .find(|w| w.id == role.as_str() || w.routing_roles.contains(&role.as_str()))
}

/// The routing role a role name stands for (`orc` is `orchestrator`, `coder` is
/// `implementer`, ...): names of the same kind of work route, and count as ranked, alike.
pub fn canonical_role(role: &str) -> String {
    let role = role.trim().to_ascii_lowercase();
    match role.as_str() {
        "orc" | "chat" => "orchestrator".into(),
        "coder" | "developer" | "senior_developer" => "implementer".into(),
        "writer" | "tech_writer" => "tech-writer".into(),
        "ux_designer" => "ux-designer".into(),
        "qa" | "qa-lead" => "tester".into(),
        "lead" => "researcher".into(),
        r if r.starts_with("reviewer-") => "reviewer".into(),
        _ => role,
    }
}

/// The id of the saved ranking for one routing role (shared with the per-task settings).
pub fn chain_id(routing_role: &str) -> String {
    format!("desktop-{routing_role}")
}

/// The kind of work whose ranking a kind of work with none of its own starts from when roles
/// are set up from someone's existing choices (UX design is closest to development).
fn closest_work_role(id: &str) -> Option<&'static str> {
    match id {
        "ux_designer" => Some("developer"),
        _ => None,
    }
}

/// The routing roles a Tamma AI run's steps run as on this computer (the Brain protocol's
/// `Role`): a `tamma-ai.*` workflow and `brain.run.start` both need every one ranked before
/// anything reaches Tamma AI.
pub const TAMMA_AI_ROUTING_ROLES: &[&str] = &[
    "planner",
    "implementer",
    "tester",
    "repairer",
    "reviewer",
    "orchestrator",
];

/// What setting up roles from someone's existing choices does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RolesSetup {
    /// Rankings added for routing roles that had none.
    pub added: Vec<ProviderChain>,
    /// Projects with their own order saved without a role. Those orders are not turned into
    /// rankings (the Roles page shows and edits only the global ones), and they route no work.
    pub unused_project_orders: Vec<String>,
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

/// Rankings that setting up roles adds from the choices a person already saved (v0.1.12
/// saved an order for 11 routing roles; `repairer`, `devops`, `security` and `ux-designer`
/// came later). For each routing role with no ranking, globally and then per project, the
/// source is, in order:
/// 1. another routing role of the same kind of work saved for that scope (`security` takes
///    `reviewer`'s, `repairer` takes `implementer`'s);
/// 2. globally only, the chain without a role: before roles, it routed this kind of work;
/// 3. the closest kind of work ([`closest_work_role`]).
///
/// A project's own order without a role is never expanded: it would add rankings the Roles
/// page cannot show or remove, shadowing what the person later saves there. It is reported in
/// [`RolesSetup::unused_project_orders`] instead.
///
/// Copied entries keep their rules, with the source role's name replaced by the new role's.
/// Nothing is invented: a role with no source stays unranked and work that needs it asks.
/// Running it again adds nothing, since every role it fills is then ranked.
pub fn inherited_rankings(saved: &ChainConfig) -> RolesSetup {
    // Sources and "already ranked" are read from what the person saved, never from the
    // rankings this pass adds: a step set up a moment ago is not a sibling to copy from.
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
        let saved_here = |cfg: &ChainConfig, role: &str| {
            cfg.resolve_role_ranking(&request(role))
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
        for work in WORK_ROLES {
            for routing in work.routing_roles {
                if cfg.is_ranked(&request(routing)) {
                    continue;
                }
                let sibling = |cfg: &ChainConfig, w: &WorkRole| {
                    w.routing_roles.iter().find_map(|r| saved_here(cfg, r))
                };
                let source = sibling(cfg, work).or_else(|| roleless.clone()).or_else(|| {
                    closest_work_role(work.id)
                        .and_then(work_role)
                        .and_then(|w| sibling(cfg, w))
                });
                let Some(source) = source else {
                    continue;
                };
                let base = chain_id(routing);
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
                        role: Some((*routing).to_owned()),
                        ..Default::default()
                    },
                    entries: source
                        .entries
                        .iter()
                        .map(|e| entry_for(e, from, routing))
                        .collect(),
                    policy: source.policy.clone(),
                };
                taken.insert(id);
                setup.added.push(chain);
            }
        }
    }
    setup
}

/// One work role's ranking written to each of its routing roles. An existing chain keeps its
/// switching policy and allow / deny rules; a new one gets the default policy.
pub fn ranking_chains(
    role: &WorkRole,
    entries: &[ChainEntry],
    existing: impl Fn(&str) -> Option<SwitchPolicy>,
) -> Vec<ProviderChain> {
    role.routing_roles
        .iter()
        .map(|routing| {
            let id = chain_id(routing);
            ProviderChain {
                policy: existing(&id).unwrap_or_default(),
                id,
                scope: crate::chains::ChainScope {
                    role: Some((*routing).to_owned()),
                    ..Default::default()
                },
                entries: entries.to_vec(),
            }
        })
        .collect()
}

/// The global ranking chains of one kind of work (one per routing role that has one), primary
/// step first. Empty when the kind of work has no saved ranking.
fn role_chain_ids(chains: &ChainConfig, work: &WorkRole) -> Vec<String> {
    let of = |routing: &str| {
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
                        .is_some_and(|r| canonical_role(r) == routing)
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .map(|c| c.id.clone())
    };
    match of(work.routing_roles[0]) {
        None => Vec::new(),
        Some(primary) => std::iter::once(primary)
            .chain(work.routing_roles[1..].iter().filter_map(|r| of(r)))
            .collect(),
    }
}

/// Once, when this version first opens someone's rankings: every saved kind of work counts as
/// already offered each account that appears in any of them. An account in no role yet (the
/// one-time backfill) and any account added from now on are then appended by
/// [`offer_accounts`]. Returns whether anything changed.
pub fn seed_role_offers(chains: &mut ChainConfig) -> bool {
    if chains.role_offers_seeded {
        return false;
    }
    chains.role_offers_seeded = true;
    let in_any: std::collections::BTreeSet<String> = WORK_ROLES
        .iter()
        .flat_map(|w| role_chain_ids(chains, w))
        .filter_map(|id| chains.chains.get(&id))
        .flat_map(|c| c.entries.iter().map(|e| e.instance_id.to_ascii_lowercase()))
        .collect();
    for work in WORK_ROLES {
        if !role_chain_ids(chains, work).is_empty() {
            chains
                .role_offers
                .entry(work.id.to_owned())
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

/// Appends each signed-in account to the END of every saved kind of work that was never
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
        for work in WORK_ROLES {
            let ids = role_chain_ids(chains, work);
            let Some(primary) = ids.first().and_then(|id| chains.chains.get(id)).cloned() else {
                continue;
            };
            let offered = chains
                .role_offers
                .entry(work.id.to_owned())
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
            if work.id == "reviewer" {
                let developer = work_role("developer")
                    .and_then(|w| role_chain_ids(chains, w).into_iter().next())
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
            for id in &ids {
                if let Some(chain) = chains.chains.get_mut(id) {
                    chain.entries.push(ChainEntry {
                        instance_id: inst.instance_id.to_string(),
                        model: model.clone(),
                        tier: None,
                        allow_roles: Vec::new(),
                        deny_roles: Vec::new(),
                    });
                }
            }
            roles.push(work.id.to_owned());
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

    /// v0.1.12 saved 11 steps: the four added later take their own kind of work's order
    /// (UX design the developer's), and running it again adds nothing.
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
        let added = inherited_rankings(&cfg).added;
        let mut ids: Vec<&str> = added.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "desktop-devops",
                "desktop-repairer",
                "desktop-security",
                "desktop-ux-designer"
            ]
        );
        assert_eq!(account_for(&added, "desktop-security"), "spare");
        assert_eq!(account_for(&added, "desktop-ux-designer"), "work");
        let mut after = cfg.clone();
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
        // Chat keeps its own ranking; every other step takes the global chain's account.
        assert!(added
            .iter()
            .all(|c| c.scope.role.as_deref() != Some("orchestrator")));
        assert_eq!(account_for(added, "desktop-implementer"), "cli");
        assert_eq!(account_for(added, "desktop-security"), "cli");
        assert!(added.iter().all(|c| c.scope.project.is_none()), "{added:?}");
        assert_eq!(added.len(), 14, "every step but Chat: {added:?}");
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

    /// A new step takes its own kind of work's order before a chain without a role: security
    /// takes the reviewer's, not the global default's.
    #[test]
    fn a_new_step_takes_its_own_kinds_order_before_a_chain_without_a_role() {
        let cfg = config(vec![
            saved("default", None, None, "cli"),
            saved("desktop-reviewer", None, Some("reviewer"), "spare"),
        ]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-security"), "spare");
        // A kind of work with no saved step of its own still takes the chain without a role.
        assert_eq!(account_for(&added, "desktop-implementer"), "cli");
        assert_eq!(account_for(&added, "desktop-ux-designer"), "cli");
    }

    /// Rules on a copied entry that named the source role name the new role, so the copy is
    /// allowed (and refused) for the new step as it was for the old one; other rules stay.
    #[test]
    fn copied_entries_carry_their_rules_over_to_the_new_step() {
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
        let security = added.iter().find(|c| c.id == "desktop-security").unwrap();
        assert_eq!(security.entries[0].allow_roles, ["security"]);
        assert_eq!(security.entries[0].deny_roles, ["coding"]);
        assert_eq!(security.entries[1].deny_roles, ["security"]);
        // Entry rules compare the role name exactly (`chains::evaluate`), so these now apply
        // to security, whose own ranking this is.
        for c in &added {
            cfg.chains.insert(c.id.clone(), c.clone());
        }
        let req = RoutingRequest {
            role: Some("security".into()),
            ..RoutingRequest::default()
        };
        assert_eq!(
            cfg.resolve_role_ranking(&req).map(|c| c.id.as_str()),
            Some("desktop-security")
        );
        // A chain without a role keeps its rules exactly: they applied to every step already.
        let mut roleless = saved("default", None, None, "cli");
        roleless.entries[0].deny_roles = vec!["implementer".into()];
        let added = inherited_rankings(&config(vec![roleless])).added;
        let developer = added
            .iter()
            .find(|c| c.id == "desktop-implementer")
            .unwrap();
        assert_eq!(developer.entries[0].deny_roles, ["implementer"]);
    }

    /// A step set up in this pass is never a source for its siblings. With only a chain
    /// without a role, whose entries carry per-step rules (cheap never implements, strong only
    /// implements), every developer step takes that chain's rules as they are: rewriting the
    /// new implementer ranking's rules for debugger, repairer and devops would invert them.
    #[test]
    fn steps_set_up_in_one_pass_never_copy_each_other() {
        let mut roleless = saved("default", None, None, "cheap");
        roleless.entries[0].deny_roles = vec!["implementer".into()];
        let mut strong = roleless.entries[0].clone();
        strong.instance_id = "strong".into();
        strong.deny_roles = vec![];
        strong.allow_roles = vec!["implementer".into()];
        roleless.entries.push(strong);
        let added = inherited_rankings(&config(vec![roleless])).added;
        for step in ["implementer", "debugger", "repairer", "devops"] {
            let chain = added
                .iter()
                .find(|c| c.id == chain_id(step))
                .unwrap_or_else(|| panic!("{step} not set up: {added:?}"));
            assert_eq!(chain.entries[0].deny_roles, ["implementer"], "{step}");
            assert_eq!(chain.entries[1].allow_roles, ["implementer"], "{step}");
        }
        // A project's own developer order sets up its other developer steps for that project,
        // even when the global pass just set those steps up from another source.
        let cfg = config(vec![
            saved("default", None, None, "cli"),
            saved(
                "desktop-implementer@shop",
                Some("shop"),
                Some("implementer"),
                "shop-acct",
            ),
        ]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-repairer"), "cli");
        assert_eq!(account_for(&added, "desktop-repairer@shop"), "shop-acct");
    }

    /// A project's own steps are set up for that project from its own choices.
    #[test]
    fn a_projects_own_orders_set_up_its_new_steps() {
        let cfg = config(vec![saved(
            "desktop-implementer@shop",
            Some("shop"),
            Some("implementer"),
            "shop-acct",
        )]);
        let added = inherited_rankings(&cfg).added;
        assert_eq!(account_for(&added, "desktop-repairer@shop"), "shop-acct");
        assert_eq!(account_for(&added, "desktop-ux-designer@shop"), "shop-acct");
        assert!(added
            .iter()
            .all(|c| c.scope.project.as_deref() == Some("shop")));
    }

    #[test]
    fn every_routing_role_belongs_to_exactly_one_work_role() {
        let mut seen = std::collections::BTreeSet::new();
        for role in WORK_ROLES {
            for r in role.routing_roles {
                assert!(seen.insert(*r), "{r} is listed twice");
            }
        }
        assert_eq!(WORK_ROLES[0].id, "chat", "Chat is always first");
        assert_eq!(work_role_of("reviewer-security").unwrap().id, "reviewer");
        assert_eq!(work_role_of("coder").unwrap().id, "developer");
        assert_eq!(work_role_of("orc").unwrap().id, "chat");
        assert_eq!(work_role_of("ux_designer").unwrap().id, "ux_designer");
        assert!(work_role_of("unknown").is_none());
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
