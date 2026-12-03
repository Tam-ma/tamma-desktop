//! Suggested rankings for each kind of work, from the signed-in accounts only.
//!
//! The rule table (`roles/suggestions.json`, shipped with the app; nothing is fetched) lists,
//! for each work role, the model families that suit it best first, each with a one-line
//! reason. A family matches an account's model once the model is resolved through the price
//! table ([`Pricing::resolve`], aliases included), so `opus` and `claude-opus-5-5` are the same
//! family, exactly as they are priced.
//!
//! For each role:
//! - Only models an account lists count; an account's default (an empty model) is never a
//!   candidate, and a provider with no signed-in account never appears (the caller passes the
//!   signed-in accounts only).
//! - The first family with a candidate wins. Among accounts offering it, the one carrying the
//!   fewest roles so far goes first, so several accounts of one vendor share the work (Chat is
//!   placed before Developer, so the two land on different accounts when they can).
//! - Fallbacks follow: the same model on the vendor's other accounts, then the other matching
//!   families (best fit first), then every other listed model, cheapest first.
//! - The reviewer is ordered by the review-identity rule ([`crate::roles`]) against the
//!   developer's first entry: a different vendor first, else a different model on another
//!   account. The developer's own account and model is never suggested to review.
//! - A role nothing in the table matches gets no specific suggestion (empty `entries`); the
//!   caller falls back to the signed-in order.
//!
//! A suggestion never changes a saved ranking: the Roles page shows it and the person applies
//! it.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::error::HubError;
use crate::pricing::{normalize_model, Pricing};
use crate::registry::ProviderInstance;
use crate::roles::{class_of, Author, WORK_ROLES};

/// The shipped rule table (`roles/suggestions.json`).
pub const TABLE_JSON: &str = include_str!("../roles/suggestions.json");

/// The order roles are suggested in: Chat before Developer (they go on different accounts),
/// Developer before Reviewer (the reviewer is chosen against the developer).
const ROLE_ORDER: &[&str] = &[
    "chat",
    "developer",
    "reviewer",
    "architect",
    "lead",
    "tester",
    "writer",
    "ux_designer",
];

/// One model family: exact price-table ids and / or id prefixes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Family {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub prefixes: Vec<String>,
    pub reason: String,
}

impl Family {
    fn matches(&self, resolved: &str) -> bool {
        self.models.iter().any(|m| m.eq_ignore_ascii_case(resolved))
            || self
                .prefixes
                .iter()
                .any(|p| resolved.starts_with(&p.to_ascii_lowercase()))
    }
}

/// How a role orders its families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// As listed (the listed order is the vendor preference).
    Listed,
    /// Cheapest good fit first, by output price; ties keep the listed order.
    Cheapest,
}

/// A family named by a role, with the role's own reason when it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct RolePick {
    pub family: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoleRule {
    pub order: Order,
    pub picks: Vec<RolePick>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionTable {
    pub version: String,
    pub families: Vec<Family>,
    pub roles: BTreeMap<String, RoleRule>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PickRaw {
    Id(String),
    WithReason {
        family: String,
        #[serde(default)]
        reason: Option<String>,
    },
}

#[derive(Deserialize)]
struct RoleRaw {
    order: Order,
    families: Vec<PickRaw>,
}

#[derive(Deserialize)]
struct TableRaw {
    version: String,
    families: Vec<Family>,
    roles: BTreeMap<String, RoleRaw>,
}

impl SuggestionTable {
    /// Parses and checks a table: every family a role names exists.
    pub fn parse(json: &str) -> Result<Self, HubError> {
        let raw: TableRaw = serde_json::from_str(json)
            .map_err(|e| HubError::invalid(format!("suggestions.json: {e}")))?;
        let mut roles = BTreeMap::new();
        for (role, r) in raw.roles {
            let picks: Vec<RolePick> = r
                .families
                .into_iter()
                .map(|p| match p {
                    PickRaw::Id(family) => RolePick {
                        family,
                        reason: None,
                    },
                    PickRaw::WithReason { family, reason } => RolePick { family, reason },
                })
                .collect();
            if let Some(missing) = picks
                .iter()
                .find(|p| !raw.families.iter().any(|f| f.id == p.family))
            {
                return Err(HubError::invalid(format!(
                    "suggestions.json: role `{role}` names unknown family `{}`",
                    missing.family
                )));
            }
            roles.insert(
                role,
                RoleRule {
                    order: r.order,
                    picks,
                },
            );
        }
        Ok(SuggestionTable {
            version: raw.version,
            families: raw.families,
            roles,
        })
    }

    /// The table shipped with the app.
    #[allow(clippy::expect_used)]
    pub fn shipped() -> &'static Self {
        static TABLE: OnceLock<SuggestionTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            // Checked by the `shipped_table_*` tests: a broken table never ships.
            SuggestionTable::parse(TABLE_JSON).expect("the shipped suggestions.json parses")
        })
    }

    fn family(&self, id: &str) -> Option<&Family> {
        self.families.iter().find(|f| f.id == id)
    }
}

/// One entry of a suggested ranking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuggestedEntry {
    pub instance_id: String,
    pub model: String,
}

/// What is suggested for one role. `family` is `None` when nothing in the table matched the
/// first entry ("no specific suggestion").
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Suggestion {
    pub entries: Vec<SuggestedEntry>,
    pub family: Option<String>,
    pub label: Option<String>,
    pub reason: Option<String>,
}

/// A listed model on a signed-in account.
struct Candidate<'a> {
    account: &'a ProviderInstance,
    /// The account's position in the signed-in order.
    rank: usize,
    model: String,
    /// The model as the price table names it (aliases resolved), else its normalized id.
    resolved: String,
    /// Output price, USD per million tokens, when known.
    output: Option<f64>,
}

impl Candidate<'_> {
    fn entry(&self) -> SuggestedEntry {
        SuggestedEntry {
            instance_id: self.account.instance_id.to_string(),
            model: self.model.clone(),
        }
    }

    fn same_account(&self, other: &Candidate<'_>) -> bool {
        self.account.instance_id.fold_key() == other.account.instance_id.fold_key()
    }

    /// Cheaper first; an unknown price after every known one.
    fn price_key(&self) -> u64 {
        self.output
            .filter(|p| p.is_finite() && *p >= 0.0)
            .map_or(u64::MAX, |p| (p * 1_000_000.0).round() as u64)
    }
}

fn candidates<'a>(accounts: &'a [ProviderInstance], pricing: &Pricing) -> Vec<Candidate<'a>> {
    let mut out: Vec<Candidate<'a>> = Vec::new();
    for (rank, account) in accounts.iter().enumerate() {
        for model in &account.models {
            if model.trim().is_empty() {
                continue;
            }
            let price = pricing.resolve(model);
            let resolved = price
                .as_ref()
                .map_or_else(|| normalize_model(model), |p| p.model.to_ascii_lowercase());
            // `opus` and `claude-opus-5-5` on one account are one model: keep the first listed.
            if out.iter().any(|c| c.rank == rank && c.resolved == resolved) {
                continue;
            }
            out.push(Candidate {
                account,
                rank,
                model: model.clone(),
                resolved,
                output: price.and_then(|p| p.prices.output),
            });
        }
    }
    out
}

/// Suggested rankings for every work role from `accounts` (signed in, in their preferred
/// order). Roles the table does not match get an empty suggestion.
pub fn suggest(
    table: &SuggestionTable,
    accounts: &[ProviderInstance],
    pricing: &Pricing,
) -> BTreeMap<String, Suggestion> {
    let cands = candidates(accounts, pricing);
    // Roles placed on each account so far (by its signed-in rank).
    let mut load: HashMap<usize, usize> = HashMap::new();
    let mut developer: Option<usize> = None;
    let mut out = BTreeMap::new();
    let roles = ROLE_ORDER
        .iter()
        .copied()
        .chain(WORK_ROLES.iter().map(|w| w.id))
        .filter(|r| table.roles.contains_key(*r));
    let mut done: Vec<&str> = Vec::new();
    for role in roles {
        if done.contains(&role) {
            continue;
        }
        done.push(role);
        let Some(rule) = table.roles.get(role) else {
            continue;
        };
        let (mut order, any) = rank_role(table, rule, &cands, &load);
        if role == "reviewer" {
            if let Some(dev) = developer.map(|d| &cands[d]) {
                // Never the developer's own account and model.
                order.retain(|&i| {
                    !(cands[i].same_account(dev) && cands[i].resolved == dev.resolved)
                });
                let author = [Author {
                    account: dev.account,
                    model: dev.model.clone(),
                }];
                order.sort_by_key(|&i| {
                    let c = &cands[i];
                    (class_of(c.account, &c.model, &author), c.same_account(dev))
                });
            }
        }
        let first = order.first().copied();
        let pick = first.and_then(|i| fit(table, rule, &cands[i]));
        if let Some(i) = first {
            if pick.is_some() {
                *load.entry(cands[i].rank).or_default() += 1;
                if role == "developer" {
                    developer = Some(i);
                }
            }
        }
        let suggestion = match pick {
            // Nothing in the table fits any signed-in model: the caller's signed-in order.
            None if !any => Suggestion::default(),
            // The first entry fits no family (a reviewer from another vendor the table does
            // not name): the order stands, without a specific suggestion.
            None => Suggestion {
                entries: order.iter().map(|&i| cands[i].entry()).collect(),
                ..Suggestion::default()
            },
            Some((index, family)) => Suggestion {
                entries: order.iter().map(|&i| cands[i].entry()).collect(),
                family: Some(family.id.clone()),
                label: Some(family.label.clone()),
                reason: Some(
                    rule.picks[index]
                        .reason
                        .clone()
                        .unwrap_or_else(|| family.reason.clone()),
                ),
            },
        };
        out.insert(role.to_owned(), suggestion);
    }
    out
}

/// The role's family (its position in the role's list) that `c` belongs to.
fn fit<'t>(
    table: &'t SuggestionTable,
    rule: &RoleRule,
    c: &Candidate<'_>,
) -> Option<(usize, &'t Family)> {
    rule.picks.iter().enumerate().find_map(|(i, p)| {
        table
            .family(&p.family)
            .filter(|f| f.matches(&c.resolved))
            .map(|f| (i, f))
    })
}

/// Every candidate in suggested order (indices into `cands`), and whether any matched.
fn rank_role(
    table: &SuggestionTable,
    rule: &RoleRule,
    cands: &[Candidate<'_>],
    load: &HashMap<usize, usize>,
) -> (Vec<usize>, bool) {
    let mut matched: Vec<(usize, usize)> = cands
        .iter()
        .enumerate()
        .filter_map(|(i, c)| fit(table, rule, c).map(|(f, _)| (i, f)))
        .collect();
    let load_of = |i: usize| load.get(&cands[i].rank).copied().unwrap_or(0);
    matched.sort_by_key(|&(i, f)| {
        let family_key = match rule.order {
            Order::Listed => (0, f),
            Order::Cheapest => (cands[i].price_key(), f),
        };
        (family_key, load_of(i), cands[i].rank, i)
    });
    let mut order: Vec<usize> = Vec::with_capacity(cands.len());
    if let Some(&(first, _)) = matched.first() {
        order.push(first);
        // The same model on the vendor's other accounts shares the quota first.
        let mut same: Vec<usize> = (0..cands.len())
            .filter(|&i| i != first && cands[i].resolved == cands[first].resolved)
            .collect();
        same.sort_by_key(|&i| (load_of(i), cands[i].rank));
        order.extend(same);
    }
    for &(i, _) in &matched {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let any = !matched.is_empty();
    let mut rest: Vec<usize> = (0..cands.len()).filter(|i| !order.contains(i)).collect();
    rest.sort_by_key(|&i| (cands[i].price_key(), cands[i].rank, i));
    order.extend(rest);
    (order, any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_table_parses_and_covers_every_work_role() {
        let table = SuggestionTable::parse(TABLE_JSON).unwrap();
        for work in WORK_ROLES {
            let rule = table.roles.get(work.id);
            assert!(rule.is_some_and(|r| !r.picks.is_empty()), "{}", work.id);
        }
        for role in table.roles.keys() {
            assert!(
                WORK_ROLES.iter().any(|w| w.id == role),
                "`{role}` is not a work role"
            );
        }
        for f in &table.families {
            assert!(!f.reason.trim().is_empty(), "{} has a reason", f.id);
        }
    }

    #[test]
    fn shipped_table_names_only_models_the_price_table_knows() {
        let table = SuggestionTable::parse(TABLE_JSON).unwrap();
        let pricing = Pricing::shipped();
        for f in &table.families {
            for m in &f.models {
                let price = pricing.resolve(m);
                assert_eq!(
                    price.map(|p| p.model),
                    Some(m.clone()),
                    "{}: `{m}` is a price-table id",
                    f.id
                );
            }
            for p in &f.prefixes {
                assert!(
                    pricing
                        .table()
                        .models
                        .iter()
                        .any(|m| m.model.starts_with(p.as_str())),
                    "{}: prefix `{p}` matches a priced model",
                    f.id
                );
            }
        }
    }

    #[test]
    fn a_role_naming_an_unknown_family_is_refused() {
        let json = r#"{"version": "x", "families": [], "roles": {"chat": {"order": "listed", "families": ["nope"]}}}"#;
        assert!(SuggestionTable::parse(json).is_err());
    }
}
