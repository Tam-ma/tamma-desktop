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
//!   fewest roles so far goes first, so several accounts of one vendor share the work (the
//!   orchestrator is placed before the developer, so the two land on different accounts when
//!   they can).
//! - Fallbacks follow: the same model on the vendor's other accounts, then the other matching
//!   families (best fit first), then every other listed model, cheapest first.
//! - The reviewer is ordered by the review-identity rule ([`crate::roles`]) against the
//!   developer's first entry: a different vendor first, else a different model on another
//!   account. The developer's own account and model is never suggested to review. The
//!   developer is the saved one when the person saved a developer ranking, else the suggested
//!   one, else the signed-in fallback's first account on its default model. When nothing in
//!   the table fits the reviewer, the signed-in accounts are ordered the same way.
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
use crate::roles::{class_of, Author, CanonicalRole};

/// The shipped rule table (`roles/suggestions.json`).
pub const TABLE_JSON: &str = include_str!("../roles/suggestions.json");

/// The order roles are suggested in: the orchestrator before the developer (they go on
/// different accounts), the developer before the reviewer (the reviewer is chosen against the
/// developer). Other roles follow in [`CanonicalRole::ALL`]'s order.
const ROLE_ORDER: &[&str] = &[
    "orchestrator",
    "developer",
    "reviewer",
    "architect",
    "product_owner",
    "researcher",
    "tester",
    "tech_writer",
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
    /// The family's context window in tokens (input and reply together).
    #[serde(default)]
    pub context_tokens: Option<u64>,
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

/// The developer the reviewer is checked against: an account and the model it runs (empty:
/// the account's default).
#[derive(Debug, Clone, Copy)]
pub struct Developer<'a> {
    pub account: &'a ProviderInstance,
    pub model: &'a str,
}

/// `model` as the price table names it (aliases resolved), the account's default for an
/// empty model, else its normalized id: two spellings of one model compare equal.
pub(crate) fn canonical(pricing: &Pricing, account: &ProviderInstance, model: &str) -> String {
    let model = if model.trim().is_empty() {
        account.default_model.as_deref().unwrap_or_default()
    } else {
        model
    };
    if model.trim().is_empty() {
        return String::new();
    }
    pricing
        .resolve(model)
        .map_or_else(|| normalize_model(model), |p| p.model.to_ascii_lowercase())
}

/// Whether `account` on `model` (empty: the account's default) is a model the shipped table
/// lists for some kind of work: the models Tamma has looked at and suggests. An unknown model
/// (a local model, or a default the account never names) is not. Aliases resolve through the
/// shipped price table, as the suggestions themselves do.
///
/// An empty model on an account that names no default runs whatever the tool picks: it counts
/// as listed when the account offers a listed model and no weak one ([`weak_model`]), as a
/// Claude or Codex sign-in does, since its tool's default is then one of those.
pub fn listed_model(account: &ProviderInstance, model: &str) -> bool {
    let resolved = canonical(shipped_pricing(), account, model);
    if resolved.is_empty() {
        let offered = || account.models.iter().filter(|m| !m.trim().is_empty());
        return offered().any(|m| table_lists(&canonical(shipped_pricing(), account, m)))
            && !offered().any(|m| weak_model(account, m));
    }
    table_lists(&resolved)
}

fn shipped_pricing() -> &'static Pricing {
    static PRICING: OnceLock<Pricing> = OnceLock::new();
    PRICING.get_or_init(Pricing::shipped)
}

fn table_lists(resolved: &str) -> bool {
    SuggestionTable::shipped()
        .families
        .iter()
        .any(|f| f.matches(resolved))
}

/// The context window, in tokens, assumed for a model whose size Tamma does not know and that
/// may run on this computer: small, so a local model never gets a prompt it would silently cut.
pub const UNKNOWN_CONTEXT_TOKENS: u64 = 8_192;

/// Room left in a context window for the reply when a turn names no output cap.
pub const REPLY_RESERVE_TOKENS: u64 = 2_048;

/// The largest context window a person may set for an account (`config.context_tokens`);
/// anything larger is refused, so a typo can never switch the check off.
pub const MAX_CONTEXT_TOKENS: u64 = 10_000_000;

/// The window assumed for a hosted model Tamma knows nothing more about.
const HOSTED_CONTEXT_TOKENS: u64 = 128_000;

/// The smallest context window a hosted vendor's current models have, for a model of that
/// vendor the shipped table does not list (an older or newer Claude, a Codex model by alias,
/// `anthropic/…` in OpenCode or OpenRouter). `None` for a model that may run locally.
fn vendor_context_tokens(account: &ProviderInstance, model: &str) -> Option<u64> {
    use crate::ids::DriverKind as D;
    if local_endpoint(account) {
        return None;
    }
    let lower = model.trim().to_ascii_lowercase();
    let by_prefix = [
        ("anthropic/", 200_000),
        ("google/", 1_000_000),
        ("vertex/", 1_000_000),
        ("moonshotai/", 131_072),
        ("kimi/", 131_072),
    ]
    .iter()
    .find(|(p, _)| lower.starts_with(p))
    .map(|(_, w)| *w)
    .or_else(|| {
        HOSTED_PREFIXES
            .iter()
            .any(|p| lower.starts_with(p))
            .then_some(HOSTED_CONTEXT_TOKENS)
    });
    match &account.driver {
        D::ClaudeAgent | D::AnthropicApi => Some(200_000),
        D::Codex | D::OpenAiApi => Some(128_000),
        D::Antigravity | D::Gemini => Some(1_000_000),
        D::AcpRegistry(_) => Some(131_072),
        D::Cursor | D::OpenRouter => by_prefix.or(Some(HOSTED_CONTEXT_TOKENS)),
        _ => by_prefix,
    }
}

/// The person's own window for `model` on `account`: `config.context_tokens`, a number for
/// every model of the account or an object of model ids to numbers.
fn configured_context_tokens(account: &ProviderInstance, model: &str) -> Option<u64> {
    let set = account.config.get("context_tokens")?;
    set.as_u64()
        .or_else(|| set.get(model.trim()).and_then(serde_json::Value::as_u64))
        .filter(|w| (1..=MAX_CONTEXT_TOKENS).contains(w))
}

/// The context window of `account` on `model` (empty: the account's default): the person's
/// own setting ([`configured_context_tokens`]), else the shipped table. A model the table does
/// not list gets its hosted vendor's smallest window ([`vendor_context_tokens`]), and
/// [`UNKNOWN_CONTEXT_TOKENS`] when it may run locally. An empty model with no default that
/// counts as listed ([`listed_model`]) has the smallest window among the listed models the
/// account offers.
pub fn context_tokens(account: &ProviderInstance, model: &str) -> u64 {
    if let Some(window) = configured_context_tokens(account, model) {
        return window;
    }
    // A model on a local endpoint is small whatever it is called (`claude-opus-5-5` on
    // Ollama is not Claude's window).
    if local_endpoint(account) {
        return UNKNOWN_CONTEXT_TOKENS;
    }
    let known = |m: &str| {
        let resolved = canonical(shipped_pricing(), account, m);
        SuggestionTable::shipped()
            .families
            .iter()
            .find(|f| f.matches(&resolved))
            .and_then(|f| f.context_tokens)
    };
    let window = if canonical(shipped_pricing(), account, model).is_empty() {
        listed_model(account, model)
            .then(|| account.models.iter().filter_map(|m| known(m)).min())
            .flatten()
    } else {
        known(model)
    };
    window
        .or_else(|| vendor_context_tokens(account, model))
        .unwrap_or(UNKNOWN_CONTEXT_TOKENS)
}

/// The largest model, in billions of parameters, that counts as small (7B-class and its near
/// neighbours): such a model never plans or implements unless the person ranked it by name.
pub const SMALL_MODEL_MAX_BILLIONS: f64 = 14.0;

/// Local inference runtimes, as a model id's provider prefix names them (`ollama/qwen2.5:7b`).
pub(crate) const LOCAL_PREFIXES: &[&str] = &[
    "ollama/",
    "lmstudio/",
    "lm-studio/",
    "llama.cpp/",
    "llamacpp/",
    "local/",
    "jan/",
    "localai/",
    "vllm/",
    "mlx/",
];

/// Hosted services, as a model id's provider prefix names them in a tool that may also run
/// local models (`anthropic/claude-…` in OpenCode).
const HOSTED_PREFIXES: &[&str] = &[
    "anthropic/",
    "openai/",
    "google/",
    "vertex/",
    "azure/",
    "amazon-bedrock/",
    "openrouter/",
    "opencode/",
    "github-copilot/",
    "moonshotai/",
    "kimi/",
    "xai/",
    "deepseek/",
    "mistral/",
    "groq/",
    "zai/",
];

/// Whether `account` talks to a model server on this computer or its network: a local runtime,
/// or an API account whose `config.base_url` names a local host.
pub(crate) fn local_endpoint(account: &ProviderInstance) -> bool {
    if account.driver.family() == crate::ids::DriverFamily::LocalInference {
        return true;
    }
    let Some(url) = account.config.get("base_url").and_then(|v| v.as_str()) else {
        return false;
    };
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.find(['/', '?', '#']).map_or(rest, |end| &rest[..end]);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host.strip_prefix('[') {
        v6.split_once(']').map_or(v6, |(h, _)| h)
    } else {
        host.split_once(':').map_or(host, |(h, _)| h)
    }
    .to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host == "::1"
        || host == "0.0.0.0"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_private() || ip.is_link_local())
}

/// Whether `account` may run a model on this computer: a local endpoint, or a tool (OpenCode,
/// Pi) that runs whatever model it is given, local ones included.
fn runs_any_model(account: &ProviderInstance) -> bool {
    use crate::ids::DriverKind as D;
    local_endpoint(account) || matches!(account.driver, D::OpenCode | D::Pi | D::Unknown(_))
}

/// Whether `account` on `model` (empty: the account's default) is a weak model: one the shipped
/// table does not list that is small by its name (at most [`SMALL_MODEL_MAX_BILLIONS`], such as
/// `qwen2.5:7b`, `mistral7b`, `gemma3n:e4b`, `smollm2:135m`), or that may run locally with no
/// known size. This fails closed: on a local endpoint, or in a tool that runs any model, an
/// unlisted model counts as weak unless its provider prefix names a hosted service. An empty
/// model with no default is weak there too, and elsewhere when the account offers a weak model
/// its tool may pick by default.
pub fn weak_model(account: &ProviderInstance, model: &str) -> bool {
    let named = if model.trim().is_empty() {
        account.default_model.as_deref().unwrap_or_default()
    } else {
        model
    };
    if named.trim().is_empty() {
        return runs_any_model(account)
            || account
                .models
                .iter()
                .any(|m| !m.trim().is_empty() && weak_model(account, m));
    }
    if table_lists(&canonical(shipped_pricing(), account, named)) {
        return false;
    }
    let lower = named.trim().to_ascii_lowercase();
    if let Some(b) = billions_in_name(&lower) {
        return b <= SMALL_MODEL_MAX_BILLIONS;
    }
    if LOCAL_PREFIXES.iter().any(|p| lower.starts_with(p)) || local_endpoint(account) {
        return true;
    }
    runs_any_model(account) && !HOSTED_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// The parameter count a model id states, in billions: `qwen2.5:7b` → 7, `llama-3.1-8b` → 8,
/// `mixtral-8x7b` → 56, `phi3:3.8b-mini` → 3.8, `mistral7b` → 7, `gemma3n:e4b` → 4,
/// `smollm2:135m` → 0.135. `None` when the name states none.
fn billions_in_name(model: &str) -> Option<f64> {
    let base = model.rsplit_once('/').map_or(model, |(_, tail)| tail);
    base.split([':', '-', '_', ' '])
        .filter_map(size_of_token)
        .find(|b| b.is_finite() && *b > 0.0)
}

/// The size one token of a model id states: digits ending in `b` (billions) or `m` (millions),
/// after any letters (`mistral7b`, `e4b`), or `NxMb` for a mixture.
fn size_of_token(token: &str) -> Option<f64> {
    let (count, scale) = if let Some(c) = token.strip_suffix('b') {
        (c, 1.0)
    } else {
        (token.strip_suffix('m')?, 0.001)
    };
    let digits_from = count
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_digit() || *c == '.' || *c == 'x')
        .last()
        .map(|(i, _)| i)?;
    let (letters, digits) = count.split_at(digits_from);
    // `135m` and `e4b` state a size; `k2m` or `v3m` are a version and a letter.
    if scale < 1.0 && !letters.is_empty() {
        return None;
    }
    let value = match digits.split_once('x') {
        Some((n, each)) => n.parse::<f64>().ok()? * each.parse::<f64>().ok()?,
        None => digits.parse::<f64>().ok()?,
    };
    Some(value * scale)
}

/// Whether `account` on `model` is the developer's own account and model.
fn is_developer(
    pricing: &Pricing,
    dev: &Developer<'_>,
    account: &ProviderInstance,
    model: &str,
) -> bool {
    account.instance_id.fold_key() == dev.account.instance_id.fold_key()
        && canonical(pricing, account, model) == canonical(pricing, dev.account, dev.model)
}

/// Suggested rankings for every work role from `accounts` (signed in, in their preferred
/// order). Roles the table does not match get an empty suggestion, except the reviewer, which
/// then gets the signed-in accounts ordered against the developer.
///
/// `saved_developer`: the first entry of the person's saved developer ranking, when there is
/// one; the reviewer is checked against it instead of the suggested developer.
pub fn suggest(
    table: &SuggestionTable,
    accounts: &[ProviderInstance],
    pricing: &Pricing,
    saved_developer: Option<Developer<'_>>,
) -> BTreeMap<String, Suggestion> {
    let cands = candidates(accounts, pricing);
    // Roles placed on each account so far (by its signed-in rank).
    let mut load: HashMap<usize, usize> = HashMap::new();
    // The suggested developer: its pick, else the signed-in fallback's first account on its
    // default model (what the caller shows when nothing in the table fits).
    let mut developer: Option<Developer<'_>> = None;
    let mut out = BTreeMap::new();
    let roles = ROLE_ORDER
        .iter()
        .copied()
        .chain(CanonicalRole::ALL.iter().map(|r| r.as_str()))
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
        let reviewer_of = (role == "reviewer")
            .then(|| saved_developer.or(developer))
            .flatten();
        if let Some(dev) = &reviewer_of {
            // Never the developer's own account and model.
            order.retain(|&i| !is_developer(pricing, dev, cands[i].account, &cands[i].model));
            let author = [Author {
                account: dev.account,
                model: canonical(pricing, dev.account, dev.model),
            }];
            let same_account = |a: &ProviderInstance| {
                a.instance_id.fold_key() == dev.account.instance_id.fold_key()
            };
            order.sort_by_key(|&i| {
                let c = &cands[i];
                (
                    class_of(c.account, &c.resolved, &author),
                    same_account(c.account),
                )
            });
        }
        let first = order.first().copied();
        let pick = first.and_then(|i| fit(table, rule, &cands[i]));
        if let Some(i) = first {
            if pick.is_some() {
                *load.entry(cands[i].rank).or_default() += 1;
                if role == "developer" {
                    developer = Some(Developer {
                        account: cands[i].account,
                        model: &cands[i].model,
                    });
                }
            }
        }
        if role == "developer" && pick.is_none() {
            developer = accounts
                .first()
                .map(|account| Developer { account, model: "" });
        }
        if order.is_empty() || !any {
            if let Some(dev) = &reviewer_of {
                // Nothing listed fits: the signed-in accounts on their defaults, ordered
                // against the developer, never its own account and model while another exists.
                out.insert(role.to_owned(), reviewer_fallback(pricing, accounts, dev));
                continue;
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

/// The reviewer's suggestion when no listed model is left: every signed-in account on its
/// default model, a different vendor than the developer first, then another account of the
/// developer's vendor. The developer's own account and model only when nothing else is
/// signed in.
fn reviewer_fallback(
    pricing: &Pricing,
    accounts: &[ProviderInstance],
    dev: &Developer<'_>,
) -> Suggestion {
    let author = [Author {
        account: dev.account,
        model: canonical(pricing, dev.account, dev.model),
    }];
    let mut order: Vec<(usize, &ProviderInstance)> = accounts.iter().enumerate().collect();
    if order
        .iter()
        .any(|(_, a)| !is_developer(pricing, dev, a, ""))
    {
        order.retain(|(_, a)| !is_developer(pricing, dev, a, ""));
    }
    order.sort_by_key(|&(rank, a)| {
        (
            class_of(a, &canonical(pricing, a, ""), &author),
            a.instance_id.fold_key() == dev.account.instance_id.fold_key(),
            rank,
        )
    });
    Suggestion {
        entries: order
            .into_iter()
            .map(|(_, a)| SuggestedEntry {
                instance_id: a.instance_id.to_string(),
                model: String::new(),
            })
            .collect(),
        ..Suggestion::default()
    }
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
    fn shipped_table_parses_and_names_only_canonical_roles() {
        let table = SuggestionTable::parse(TABLE_JSON).unwrap();
        // Every role the grouped Roles page covered keeps a suggestion of its own.
        for role in [
            "orchestrator",
            "product_owner",
            "researcher",
            "architect",
            "developer",
            "devops",
            "tester",
            "reviewer",
            "pentester",
            "tech_writer",
            "ux_designer",
        ] {
            let rule = table.roles.get(role);
            assert!(rule.is_some_and(|r| !r.picks.is_empty()), "{role}");
        }
        for role in table.roles.keys() {
            assert!(
                CanonicalRole::parse(role).is_some(),
                "`{role}` is not a canonical role"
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

    fn account(id: &str, driver: &str, models: &[&str], default: Option<&str>) -> ProviderInstance {
        let mut reg = crate::registry::Registry::default();
        let mut inst = reg
            .create(
                crate::registry::InstanceSpec {
                    instance_id: id.into(),
                    driver: driver.into(),
                    ..crate::registry::InstanceSpec::default()
                },
                0,
            )
            .unwrap()
            .clone();
        inst.models = models.iter().map(|m| (*m).to_owned()).collect();
        inst.default_model = default.map(str::to_owned);
        inst
    }

    #[test]
    fn listed_model_resolves_spellings_of_a_suggested_model() {
        let claude = account("c", "claude", &[], None);
        for model in [
            "claude-sonnet-5-5",
            "anthropic/claude-sonnet-5-5-20261201",
            "Claude-Opus-5-5",
            "sonnet[1m]",
            "claude-opus-5-5-latest",
            "opus",
        ] {
            assert!(listed_model(&claude, model), "{model}");
        }
        // By name alone, whatever the account: a local Kimi K2 matches the `kimi-k2` prefix.
        let opencode = account("o", "opencode", &[], None);
        assert!(listed_model(&opencode, "ollama/kimi-k2:latest"));
    }

    #[test]
    fn listed_model_is_false_for_models_the_table_does_not_name() {
        let opencode = account("o", "opencode", &[], None);
        assert!(!listed_model(&opencode, "ollama/qwen2.5:7b"));
        // Newer than the shipped table: unlisted until the table names it.
        let claude = account("c", "claude", &[], None);
        assert!(!listed_model(&claude, "claude-opus-5-6"));
        // No model and no default to resolve it to.
        assert!(!listed_model(&opencode, ""));
        // No model: the account's default decides.
        let defaulted = account("d", "claude", &[], Some("claude-sonnet-5-5"));
        assert!(listed_model(&defaulted, ""));
    }

    #[test]
    fn an_unnamed_default_is_listed_only_on_an_account_offering_listed_and_no_weak_models() {
        // Claude Code's default is one of its models, all of which Tamma knows or are large.
        let claude = account("c", "claude", &["claude-opus-5-5", "haiku"], None);
        assert!(listed_model(&claude, ""));
        // OpenCode may default to a local 7B model it offers.
        let opencode = account(
            "o",
            "opencode",
            &["claude-opus-5-5", "ollama/qwen2.5:7b"],
            None,
        );
        assert!(!listed_model(&opencode, ""));
        // Nothing listed offered: unknown.
        let unknown = account("u", "opencode", &["mystery-model"], None);
        assert!(!listed_model(&unknown, ""));
    }

    #[test]
    fn weak_models_are_small_or_local_and_never_listed() {
        let opencode = account("o", "opencode", &[], None);
        for model in [
            "ollama/qwen2.5:7b",
            "ollama/llama3.2:3b",
            "phi3:3.8b-mini",
            "llama-3.1-8b-instruct",
            "lmstudio/some-local-model",
            "lm-studio/some-local-model",
            "local/anything",
            "jan/anything",
            // No size and no hosted prefix in a tool that runs any model: fails closed.
            "llama3.2:latest",
            "phi4-mini",
            "mystery-model",
            // Sizes written without a separator.
            "mistral7b",
            "gemma3n:e4b",
            "smollm2:135m",
        ] {
            assert!(weak_model(&opencode, model), "{model}");
        }
        for model in [
            "ollama/llama3.3:70b",
            "mixtral-8x7b",
            "ollama/kimi-k2:latest",
            "claude-opus-5-5",
            "openai/mystery-cloud-model",
        ] {
            assert!(!weak_model(&opencode, model), "{model}");
        }
        // A hosted tool's unlisted model is weak only when its name says it is small.
        let codex = account("x", "codex", &[], None);
        assert!(!weak_model(&codex, "o3-mini"));
        assert!(weak_model(&codex, "tiny-7b"));
        // A local runtime's model with no size in its name is weak.
        let ollama = account("l", "ollama", &[], None);
        assert!(weak_model(&ollama, "some-model"));
        assert!(weak_model(&ollama, ""));
        // An API account pointed at this computer is a local runtime.
        let mut local_api = account("a", "openaiApi", &[], None);
        local_api.config = serde_json::json!({"base_url": "http://127.0.0.1:1234/v1"});
        assert!(weak_model(&local_api, "some-model"));
        // An unnamed default: the account's default decides, else the models it offers.
        let defaulted = account("d", "opencode", &[], Some("ollama/qwen2.5:7b"));
        assert!(weak_model(&defaulted, ""));
        let offers_weak = account("w", "claude", &["", "tiny-7b"], None);
        assert!(weak_model(&offers_weak, ""));
        // OpenCode with no models found and no default may run anything: weak.
        assert!(weak_model(&opencode, ""));
        let claude = account("c", "claude", &["claude-opus-5-5", "haiku"], None);
        assert!(!weak_model(&claude, ""));
    }

    #[test]
    fn local_endpoints_are_read_from_the_base_url() {
        for (url, local) in [
            ("http://localhost:11434/v1", true),
            // No path, query or fragment: the whole rest is the authority.
            ("http://localhost:11434", true),
            ("http://localhost?x=1", true),
            ("http://user@box.local/v1", true),
            ("http://[::1]:8080", true),
            // An IPv6 host with no closing bracket is read up to the end.
            ("http://[::1", true),
            // No port: the whole host.
            ("http://0.0.0.0", true),
            ("http://192.168.1.4:8080/v1", true),
            ("https://api.openai.com/v1", false),
            ("https://8.8.8.8/v1", false),
        ] {
            let mut api = account("a", "openaiApi", &[], None);
            api.config = serde_json::json!({ "base_url": url });
            assert_eq!(local_endpoint(&api), local, "{url}");
        }
        let mut odd = account("a", "openaiApi", &[], None);
        odd.config = serde_json::json!({ "base_url": 3 });
        assert!(!local_endpoint(&odd));
    }

    #[test]
    fn a_models_size_is_read_from_its_name() {
        assert_eq!(billions_in_name("ollama/qwen2.5:7b"), Some(7.0));
        assert_eq!(billions_in_name("mixtral-8x7b"), Some(56.0));
        assert_eq!(billions_in_name("phi3:3.8b-mini"), Some(3.8));
        assert_eq!(billions_in_name("mistral7b"), Some(7.0));
        assert_eq!(billions_in_name("gemma3n:e4b"), Some(4.0));
        assert_eq!(billions_in_name("smollm2:135m"), Some(0.135));
        assert_eq!(billions_in_name("claude-opus-5-5"), None);
        // `0b`, an unparsable count, a word ending in `b` and a version before `m` are no size.
        assert_eq!(billions_in_name("model-0b"), None);
        assert_eq!(billions_in_name("model-axb"), None);
        assert_eq!(billions_in_name("model-x7b"), None);
        assert_eq!(billions_in_name("model-web"), None);
        assert_eq!(billions_in_name("model-v3m"), None);
    }

    #[test]
    fn context_windows_come_from_the_table_then_the_vendor_and_are_small_when_unknown() {
        let claude = account("c", "claude", &["claude-opus-5-5"], None);
        assert_eq!(context_tokens(&claude, "claude-opus-5-5"), 200_000);
        // An unnamed default that counts as listed: the smallest listed window offered.
        assert_eq!(context_tokens(&claude, ""), 200_000);
        // Unlisted on a hosted vendor: that vendor's smallest current window.
        assert_eq!(context_tokens(&claude, "claude-haiku-4-5"), 200_000);
        let codex = account("x", "codex", &[], None);
        assert_eq!(context_tokens(&codex, "m"), 128_000);
        let gemini = account("g", "gemini", &[], None);
        assert_eq!(context_tokens(&gemini, "m"), 1_000_000);
        let kimi = account("k", "acpRegistry:kimi-code", &[], None);
        assert_eq!(context_tokens(&kimi, "m"), 131_072);
        // A tool that runs any model, or a local endpoint: small unless the table knows it.
        let opencode = account("o", "opencode", &[], None);
        assert_eq!(
            context_tokens(&opencode, "ollama/qwen2.5:7b"),
            UNKNOWN_CONTEXT_TOKENS
        );
        assert_eq!(context_tokens(&opencode, ""), UNKNOWN_CONTEXT_TOKENS);
        let mut local_api = account("a", "anthropicApi", &[], None);
        local_api.config = serde_json::json!({"base_url": "http://localhost:8080"});
        assert_eq!(context_tokens(&local_api, "m"), UNKNOWN_CONTEXT_TOKENS);
        // A local endpoint's model is small whatever its name: the table and prefixes do not
        // apply to it.
        let ollama = account("l", "ollama", &[], None);
        let lmstudio = account("s", "lmstudio", &[], None);
        for (local, model) in [
            (&ollama, "claude-opus-5-5"),
            (&ollama, "anthropic/claude-sonnet-4-5"),
            (&lmstudio, "gpt-6.2-sol"),
            (&local_api, "claude-opus-5-5"),
        ] {
            assert_eq!(
                context_tokens(local, model),
                UNKNOWN_CONTEXT_TOKENS,
                "{model}"
            );
        }
        // A hosted model in a tool that runs any model: its vendor's window.
        assert_eq!(
            context_tokens(&opencode, "anthropic/claude-sonnet-4-5"),
            200_000
        );
        assert_eq!(context_tokens(&opencode, "google/gemini-x"), 1_000_000);
        assert_eq!(context_tokens(&opencode, "moonshotai/kimi-x"), 131_072);
        assert_eq!(context_tokens(&opencode, "openai/gpt-x"), 128_000);
        // Hosted-only tools: by prefix, else a hosted default.
        let openrouter = account("r", "openrouter", &[], None);
        assert_eq!(context_tokens(&openrouter, "anthropic/claude-x"), 200_000);
        assert_eq!(context_tokens(&openrouter, "mystery/x"), 128_000);
        let cursor = account("u", "cursor", &[], None);
        assert_eq!(context_tokens(&cursor, "m"), 128_000);
    }

    #[test]
    fn the_persons_context_setting_wins() {
        let mut opencode = account("o", "opencode", &[], None);
        opencode.config = serde_json::json!({"context_tokens": 32_768});
        assert_eq!(context_tokens(&opencode, "ollama/qwen2.5:7b"), 32_768);
        opencode.config =
            serde_json::json!({"context_tokens": {"ollama/qwen2.5:7b": 65_536, "other": 0}});
        assert_eq!(context_tokens(&opencode, "ollama/qwen2.5:7b"), 65_536);
        // Past the largest allowed window: ignored, never "no limit".
        opencode.config = serde_json::json!({"context_tokens": u64::MAX});
        assert_eq!(
            context_tokens(&opencode, "ollama/qwen2.5:7b"),
            UNKNOWN_CONTEXT_TOKENS
        );
        opencode.config =
            serde_json::json!({"context_tokens": {"ollama/qwen2.5:7b": 65_536, "other": 0}});
        // Unset for this model, or zero: the usual lookup.
        assert_eq!(
            context_tokens(&opencode, "ollama/llama3.2:3b"),
            UNKNOWN_CONTEXT_TOKENS
        );
        assert_eq!(context_tokens(&opencode, "other"), UNKNOWN_CONTEXT_TOKENS);
    }

    fn pairs(s: &Suggestion) -> Vec<(&str, &str)> {
        s.entries
            .iter()
            .map(|e| (e.instance_id.as_str(), e.model.as_str()))
            .collect()
    }

    /// The developer takes the only listed model, so none is left for the reviewer: the
    /// signed-in accounts follow, another vendor first, never the developer's own.
    #[test]
    fn a_reviewer_with_no_listed_model_left_falls_back_to_another_vendor_first() {
        let accounts = [
            account("claude", "claude", &["opus"], Some("opus")),
            account("codex", "codex", &[], None),
        ];
        let out = suggest(
            SuggestionTable::shipped(),
            &accounts,
            &Pricing::shipped(),
            None,
        );
        assert_eq!(pairs(&out["developer"]), [("claude", "opus")]);
        assert_eq!(pairs(&out["reviewer"]), [("codex", "")]);
        assert_eq!(out["reviewer"].family, None);
    }

    /// With only the developer's account signed in, its default is all there is.
    #[test]
    fn a_lone_account_still_gets_a_reviewer_fallback() {
        let accounts = [account("claude", "claude", &["opus"], Some("opus"))];
        let out = suggest(
            SuggestionTable::shipped(),
            &accounts,
            &Pricing::shipped(),
            None,
        );
        assert_eq!(pairs(&out["reviewer"]), [("claude", "")]);
    }

    /// A developer on its default model is compared as that model: a different model on its
    /// account goes before the same model on another account, in the list and the fallback.
    #[test]
    fn a_developer_on_its_default_model_is_compared_as_that_model() {
        let accounts = [
            account("claude-1", "claude", &["opus", "fable"], Some("opus")),
            account("claude-2", "claude", &["opus"], None),
        ];
        let saved = Developer {
            account: &accounts[0],
            model: "",
        };
        let out = suggest(
            SuggestionTable::shipped(),
            &accounts,
            &Pricing::shipped(),
            Some(saved),
        );
        let reviewer = pairs(&out["reviewer"]);
        assert_eq!(reviewer[0], ("claude-1", "fable"), "{reviewer:?}");
        assert!(out["reviewer"].family.is_some());

        let defaults = [
            account("claude-1", "claude", &[], Some("opus")),
            account("claude-2", "claude", &[], Some("opus")),
            account("claude-3", "claude", &[], Some("fable")),
        ];
        let saved = Developer {
            account: &defaults[0],
            model: "",
        };
        let out = suggest(
            SuggestionTable::shipped(),
            &defaults,
            &Pricing::shipped(),
            Some(saved),
        );
        assert_eq!(
            pairs(&out["reviewer"]),
            [("claude-3", ""), ("claude-2", "")],
            "a different default before the same one"
        );
    }

    /// An alias of the saved developer's model is the same model: it never reviews.
    #[test]
    fn the_saved_developer_is_compared_after_aliases() {
        let accounts = [
            account("claude", "claude", &["claude-opus-5-5", "fable"], None),
            account("claude-2", "claude", &["opus"], None),
        ];
        let saved = Developer {
            account: &accounts[0],
            model: "opus",
        };
        let out = suggest(
            SuggestionTable::shipped(),
            &accounts,
            &Pricing::shipped(),
            Some(saved),
        );
        let reviewer = pairs(&out["reviewer"]);
        assert!(
            !reviewer.contains(&("claude", "claude-opus-5-5")),
            "{reviewer:?}"
        );
        // A different model before the same model on another account.
        assert_eq!(reviewer[0], ("claude", "fable"), "{reviewer:?}");
    }

    #[test]
    fn a_role_naming_an_unknown_family_is_refused() {
        let json = r#"{"version": "x", "families": [], "roles": {"chat": {"order": "listed", "families": ["nope"]}}}"#;
        assert!(SuggestionTable::parse(json).is_err());
    }
}
