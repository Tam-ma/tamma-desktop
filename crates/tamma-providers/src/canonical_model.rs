//! Canonical model identity, normalization, and deterministic provider variant selection (Epic D13).
//!
//! Recognizes equivalent wire model IDs across drivers (for example `claude-opus-5-5`, `opus`,
//! `claude-opus-5-5[1m]`, `claude-opus-5-5-20260801`, `claude-opus-5-5-high`,
//! `opencode/claude-opus-5-5`, and `anthropic/claude-opus-5-5`) without merging distinct priced
//! models (`gpt-5.1-codex` vs `gpt-5.1-codex-max`, `gpt-5-chat-latest`, `kimi-k3.1-pro-highspeed`)
//! and without letting local models collide with hosted models.

use serde::{Deserialize, Serialize};

use crate::pricing::{ModelPrice, Pricing};
use crate::registry::ProviderInstance;
use crate::suggestions::{local_endpoint, LOCAL_PREFIXES};

/// Stable canonical model identity independent of provider wire formatting.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CanonicalModelId {
    /// Owning model vendor / native company (`"anthropic"`, `"openai"`, `"google"`, `"moonshot"`,
    /// `"zhipu"`, `"local"`, …).
    pub vendor: String,
    /// Model family within the vendor (e.g. `"claude-opus"`, `"gpt-astra"`, `"gemini-neon"`,
    /// `"kimi-k"`).
    pub family: String,
    /// Normalized version string when present (e.g. `"5.5"`, `"6.2"`, `"4"`, `"3.1-pro"`).
    pub version: Option<String>,
    /// Stable canonical key used in storage, UI, and lookup:
    /// - Shipped table model: exact table `model` (e.g. `"claude-opus-5-5"`, `"gpt-5.1-codex-max"`).
    /// - Local model: always namespaced `"local:<normalized_base>"` (e.g. `"local:qwen2.5:7b"`).
    /// - Unknown hosted model: namespaced `"<vendor>:<normalized_base>"`
    ///   (e.g. `"deepseek:deepseek-r2"`).
    pub slug: String,
}

/// Ordered canonical reasoning effort scale (`Minimal < Low < Medium < High < Xhigh < Max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    /// Canonical lowercase wire string for this effort level.
    pub const fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Minimal => "minimal",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh => "xhigh",
            ReasoningEffort::Max => "max",
        }
    }

    /// Parses a case-insensitive effort token.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" => Some(ReasoningEffort::Minimal),
            "low" => Some(ReasoningEffort::Low),
            "medium" => Some(ReasoningEffort::Medium),
            "high" => Some(ReasoningEffort::High),
            "xhigh" => Some(ReasoningEffort::Xhigh),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }
}

/// How [`resolve_effort_level`] satisfied a requested effort against a provider's supported list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortFallback {
    /// The requested effort level is directly supported.
    Exact,
    /// Fell back to the highest supported level below the requested effort.
    HighestAtOrBelow,
    /// No supported level is at or below the requested effort; picked the lowest supported level
    /// so the caller can log the upward fallback.
    LowestSupported,
}

impl EffortFallback {
    /// Returns `true` when the resolved level differs from the requested level.
    pub const fn is_fallback(self) -> bool {
        !matches!(self, EffortFallback::Exact)
    }
}

/// Provider-specific variant qualifiers separated from the canonical model identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelVariant {
    /// Effort suffix when encoded in the provider wire ID (`"minimal"` | `"low"` | `"medium"` |
    /// `"high"` | `"xhigh"` | `"max"`).
    pub effort: Option<String>,
    /// Context window tag stripped from brackets (e.g. `"1m"` from `"[1m]"`).
    pub context_tag: Option<String>,
    /// Release date or `-latest` suffix stripped during normalization (e.g. `"20260801"`,
    /// `"2026-09-01"`, `"latest"`).
    pub release_date: Option<String>,
}

/// Parsed representation of one provider wire model ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedModel {
    pub canonical: CanonicalModelId,
    pub variant: ModelVariant,
    /// Exact provider-native ID sent to the driver on turn dispatch.
    pub provider_id: String,
}

/// Resolves a requested [`ReasoningEffort`] against `supported`:
/// 1. Exact match when present ([`EffortFallback::Exact`]).
/// 2. Highest supported level strictly below `requested` ([`EffortFallback::HighestAtOrBelow`]).
/// 3. Lowest supported level when every supported level is above `requested`
///    ([`EffortFallback::LowestSupported`], flagged so the caller logs it).
/// 4. `None` when `supported` is empty.
pub fn resolve_effort_level(
    requested: ReasoningEffort,
    supported: &[ReasoningEffort],
) -> Option<(ReasoningEffort, EffortFallback)> {
    if supported.is_empty() {
        return None;
    }
    if supported.contains(&requested) {
        return Some((requested, EffortFallback::Exact));
    }
    if let Some(&best_below) = supported.iter().filter(|&&lvl| lvl < requested).max() {
        return Some((best_below, EffortFallback::HighestAtOrBelow));
    }
    supported
        .iter()
        .min()
        .copied()
        .map(|lowest| (lowest, EffortFallback::LowestSupported))
}

/// Effort suffixes unconditionally stripped when exact lookup misses (`-max` is handled
/// separately and only stripped if the stem matches a known shipped model).
const STANDARD_EFFORT_SUFFIXES: &[(&str, &str)] = &[
    ("-xhigh", "xhigh"),
    ("-high", "high"),
    ("-medium", "medium"),
    ("-low", "low"),
    ("-minimal", "minimal"),
];

/// Parses `raw_id` for `account` using `pricing`'s shipped table and aliases.
///
/// Exact table / alias lookup always runs BEFORE stripping dates or effort suffixes so distinct
/// priced models (`gpt-5.1-codex` vs `gpt-5.1-codex-max`, `gpt-5-chat-latest`,
/// `kimi-k3.1-pro-highspeed`) are never merged. Local runtimes and loopback/private `base_url`
/// accounts always namespace under `local:<base>` and never collide with hosted models.
pub fn parse_model(raw_id: &str, account: &ProviderInstance, pricing: &Pricing) -> ParsedModel {
    let provider_id = raw_id.trim().to_owned();
    let lower = provider_id.to_ascii_lowercase();

    // Step 2: Local endpoint short-circuit (Ollama, LM Studio, loopback/private `base_url`, or
    // explicit local runtime prefix like `ollama/`).
    if local_endpoint(account) || LOCAL_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        let base = strip_local_prefix(&lower).to_owned();
        return ParsedModel {
            canonical: CanonicalModelId {
                vendor: "local".to_owned(),
                family: base.clone(),
                version: None,
                slug: format!("local:{base}"),
            },
            variant: ModelVariant::default(),
            provider_id,
        };
    }

    // Step 3: Strip context bracket tag (`[1m]`).
    let mut variant = ModelVariant::default();
    let without_ctx = strip_context_tag(&lower, &mut variant);

    // Step 4: Strip provider routing prefix (`opencode/claude-opus-5-5`,
    // `openrouter/anthropic/claude-opus-5-5`, `kimi-code/k3.1-pro`).
    let (vendor_hint, base) = split_provider_prefix(&without_ctx);

    // Step 5: Exact-ID / alias match FIRST before stripping ANY suffix.
    if let Some(row) = lookup_exact(pricing, base) {
        return ParsedModel {
            canonical: canonical_from_price_row(row),
            variant,
            provider_id,
        };
    }

    // Step 6: Date / `-latest` stripping + re-lookup.
    let mut working = base;
    if let Some((stem, date_tag)) = strip_date_or_latest(working) {
        variant.release_date = Some(date_tag.to_owned());
        working = stem;
        if let Some(row) = lookup_exact(pricing, working) {
            return ParsedModel {
                canonical: canonical_from_price_row(row),
                variant,
                provider_id,
            };
        }
    }

    // Step 7: Effort suffix stripping + re-lookup (`-max` only when stem matches a known model).
    if let Some((stem, effort)) = strip_standard_effort(working) {
        variant.effort = Some(effort.to_owned());
        working = stem;
        if let Some(row) = lookup_exact(pricing, working) {
            return ParsedModel {
                canonical: canonical_from_price_row(row),
                variant,
                provider_id,
            };
        }
        // Also handle `<model>-<date>-<effort>` where date preceded the effort suffix.
        if variant.release_date.is_none() {
            if let Some((date_stem, date_tag)) = strip_date_or_latest(working) {
                if let Some(row) = lookup_exact(pricing, date_stem) {
                    variant.release_date = Some(date_tag.to_owned());
                    return ParsedModel {
                        canonical: canonical_from_price_row(row),
                        variant,
                        provider_id,
                    };
                }
            }
        }
    } else if let Some(stem) = working.strip_suffix("-max").filter(|s| !s.is_empty()) {
        if let Some(row) = lookup_exact(pricing, stem) {
            variant.effort = Some("max".to_owned());
            return ParsedModel {
                canonical: canonical_from_price_row(row),
                variant,
                provider_id,
            };
        }
    }

    // Step 8: Unknown hosted model — namespace under `<vendor>:<base>` so distinct vendors never
    // collide.
    let vendor = vendor_hint.unwrap_or_else(|| account.driver.vendor());
    let normalized_base = working.to_owned();
    ParsedModel {
        canonical: CanonicalModelId {
            slug: format!("{vendor}:{normalized_base}"),
            vendor,
            family: normalized_base,
            version: None,
        },
        variant,
        provider_id,
    }
}

/// Selects the deterministic provider wire ID from `candidates` (assumed to represent the same
/// canonical model on one account) for `requested_effort`:
///
/// 1. If `requested_effort` is `Some(req)` and any candidate encodes an effort suffix, picks the
///    highest supported level at or below `req` (exact match wins; `xhigh`/`max` → `high`; `high`
///    over `[low, max]` → `low`); if none is at or below `req`, picks the lowest supported level
///    and logs the fallback.
/// 2. Otherwise prefers an exact non-dated, non-effort full ID (`claude-opus-5-5`) over a short
///    alias (`opus`), then any other non-dated, non-effort variant.
/// 3. If the provider only exposes effort-suffixed IDs and `requested_effort` is `None`, picks
///    deterministically: `medium` → `high` → `low` → `xhigh` → `minimal` → `max` → first listed.
/// 4. If only dated snapshots exist, picks the newest date.
pub fn select_provider_variant(
    candidates: &[ParsedModel],
    requested_effort: Option<ReasoningEffort>,
) -> Option<&ParsedModel> {
    if candidates.is_empty() {
        return None;
    }

    // 1. Explicit requested effort against effort-suffixed candidates (e.g. Antigravity).
    if let Some(req) = requested_effort {
        let effort_candidates: Vec<(&ParsedModel, ReasoningEffort)> = candidates
            .iter()
            .filter_map(|c| {
                c.variant
                    .effort
                    .as_deref()
                    .and_then(ReasoningEffort::parse)
                    .map(|lvl| (c, lvl))
            })
            .collect();
        if !effort_candidates.is_empty() {
            let supported: Vec<ReasoningEffort> =
                effort_candidates.iter().map(|(_, lvl)| *lvl).collect();
            if let Some((chosen, fallback)) = resolve_effort_level(req, &supported) {
                if fallback.is_fallback() {
                    tracing::debug!(
                        requested = req.as_str(),
                        chosen = chosen.as_str(),
                        fallback = ?fallback,
                        slug = %candidates[0].canonical.slug,
                        "provider effort fallback selected"
                    );
                }
                return effort_candidates
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (_, lvl))| *lvl == chosen)
                    .min_by(|(idx_a, (a, _)), (idx_b, (b, _))| {
                        (
                            a.variant.release_date.is_some(),
                            a.variant.context_tag.is_some(),
                            std::cmp::Reverse(date_sort_key(a.variant.release_date.as_deref())),
                            *idx_a,
                        )
                            .cmp(&(
                                b.variant.release_date.is_some(),
                                b.variant.context_tag.is_some(),
                                std::cmp::Reverse(date_sort_key(b.variant.release_date.as_deref())),
                                *idx_b,
                            ))
                    })
                    .map(|(_, (c, _))| c);
            }
        }
    }

    // 2. Prefer non-dated, non-effort candidates: exact full ID before short alias, non-context
    //    before context-tagged.
    let plain: Vec<&ParsedModel> = candidates
        .iter()
        .filter(|c| c.variant.effort.is_none() && c.variant.release_date.is_none())
        .collect();
    if !plain.is_empty() {
        if let Some(exact_full) = plain
            .iter()
            .copied()
            .find(|c| is_exact_full_id(c) && c.variant.context_tag.is_none())
        {
            return Some(exact_full);
        }
        if let Some(full_with_ctx) = plain.iter().copied().find(|c| is_exact_full_id(c)) {
            return Some(full_with_ctx);
        }
        if let Some(no_ctx) = plain
            .iter()
            .copied()
            .find(|c| c.variant.context_tag.is_none())
        {
            return Some(no_ctx);
        }
        return plain.first().copied();
    }

    // 3. Only effort-suffixed candidates (when `requested_effort` is `None`):
    //    `medium -> high -> low -> xhigh -> minimal -> max -> first listed`.
    const DEFAULT_EFFORT_ORDER: &[ReasoningEffort] = &[
        ReasoningEffort::Medium,
        ReasoningEffort::High,
        ReasoningEffort::Low,
        ReasoningEffort::Xhigh,
        ReasoningEffort::Minimal,
        ReasoningEffort::Max,
    ];
    let has_effort = candidates.iter().any(|c| {
        c.variant
            .effort
            .as_deref()
            .and_then(ReasoningEffort::parse)
            .is_some()
    });
    if has_effort {
        for &target in DEFAULT_EFFORT_ORDER {
            if let Some(hit) = candidates.iter().find(|c| {
                c.variant.effort.as_deref().and_then(ReasoningEffort::parse) == Some(target)
                    && c.variant.release_date.is_none()
            }) {
                return Some(hit);
            }
        }
        for &target in DEFAULT_EFFORT_ORDER {
            if let Some(hit) = candidates.iter().find(|c| {
                c.variant.effort.as_deref().and_then(ReasoningEffort::parse) == Some(target)
            }) {
                return Some(hit);
            }
        }
    }

    // 4. Only dated snapshots exist: pick the newest release date (`-latest` sorts ahead of
    //    numeric dates; numeric dates compare lexicographically as `YYYYMMDD`).
    candidates
        .iter()
        .enumerate()
        .max_by(|(idx_a, a), (idx_b, b)| {
            date_sort_key(a.variant.release_date.as_deref())
                .cmp(&date_sort_key(b.variant.release_date.as_deref()))
                .then_with(|| idx_b.cmp(idx_a))
        })
        .map(|(_, c)| c)
}

fn is_exact_full_id(parsed: &ParsedModel) -> bool {
    let lower = parsed.provider_id.trim().to_ascii_lowercase();
    let without_ctx = lower.split('[').next().unwrap_or(&lower);
    let tail = without_ctx.rsplit_once('/').map_or(without_ctx, |(_, t)| t);
    tail == parsed.canonical.slug
        || parsed
            .canonical
            .slug
            .split_once(':')
            .is_some_and(|(_, base)| tail == base)
}

fn date_sort_key(tag: Option<&str>) -> (u8, String) {
    match tag {
        Some("latest") => (2, String::new()),
        Some(raw) => {
            let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
            (1, digits)
        }
        None => (0, String::new()),
    }
}

fn strip_local_prefix(lower: &str) -> &str {
    for prefix in LOCAL_PREFIXES {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return rest;
        }
    }
    lower
}

fn strip_context_tag(lower: &str, variant: &mut ModelVariant) -> String {
    if let (Some(open), Some(close)) = (lower.find('['), lower.rfind(']')) {
        if close > open {
            let tag = lower[open + 1..close].trim();
            if !tag.is_empty() {
                variant.context_tag = Some(tag.to_owned());
            }
            let mut out = String::with_capacity(lower.len());
            out.push_str(lower[..open].trim_end());
            out.push_str(lower[close + 1..].trim_start());
            return out;
        }
    }
    lower.to_owned()
}

fn split_provider_prefix(s: &str) -> (Option<String>, &str) {
    let Some((prefix_chain, base)) = s.rsplit_once('/') else {
        return (None, s);
    };
    let mut vendor_hint = None;
    for seg in prefix_chain.split('/').rev() {
        let seg = seg.trim();
        if seg.is_empty() || is_router_prefix(seg) {
            continue;
        }
        vendor_hint = Some(normalize_vendor_segment(seg).to_owned());
        break;
    }
    (vendor_hint, base)
}

/// Pure routing / aggregator prefixes that do not own a model vendor.
fn is_router_prefix(seg: &str) -> bool {
    matches!(
        seg,
        "openrouter" | "opencode" | "azure" | "amazon-bedrock" | "vertex" | "github-copilot"
    )
}

fn normalize_vendor_segment(seg: &str) -> &str {
    match seg {
        "anthropic" => "anthropic",
        "openai" => "openai",
        "google" | "gemini" => "google",
        "moonshot" | "moonshotai" | "kimi" | "kimi-code" => "moonshot",
        "zhipu" | "zai" | "z-ai" => "zhipu",
        "deepseek" => "deepseek",
        "mistral" | "mistralai" => "mistral",
        "xai" | "x-ai" => "xai",
        "qwen" | "alibaba" => "alibaba",
        "meta" | "meta-llama" => "meta",
        "groq" => "groq",
        "cohere" => "cohere",
        // Unknown non-router vendor prefixes (e.g. `acme`, `perplexity`) keep their own
        // namespace so distinct unknown vendors on aggregators never collide.
        other => other,
    }
}

fn lookup_exact<'a>(pricing: &'a Pricing, candidate: &str) -> Option<&'a ModelPrice> {
    if candidate.is_empty() {
        return None;
    }
    pricing
        .table()
        .models
        .iter()
        .find(|m| m.model.eq_ignore_ascii_case(candidate))
        .or_else(|| {
            pricing
                .table()
                .models
                .iter()
                .find(|m| m.aliases.iter().any(|a| a.eq_ignore_ascii_case(candidate)))
        })
}

fn strip_date_or_latest(s: &str) -> Option<(&str, &str)> {
    if let Some(stem) = s.strip_suffix("-latest").filter(|st| !st.is_empty()) {
        return Some((stem, "latest"));
    }
    let bytes = s.as_bytes();
    let n = bytes.len();
    let all_digits = |r: std::ops::Range<usize>| bytes[r].iter().all(u8::is_ascii_digit);
    if n > 9 && bytes[n - 9] == b'-' && all_digits(n - 8..n) {
        return Some((&s[..n - 9], &s[n - 8..]));
    }
    if n > 11
        && bytes[n - 11] == b'-'
        && all_digits(n - 10..n - 6)
        && bytes[n - 6] == b'-'
        && all_digits(n - 5..n - 3)
        && bytes[n - 3] == b'-'
        && all_digits(n - 2..n)
    {
        return Some((&s[..n - 11], &s[n - 10..]));
    }
    None
}

fn strip_standard_effort(s: &str) -> Option<(&str, &'static str)> {
    for &(suffix, label) in STANDARD_EFFORT_SUFFIXES {
        if let Some(stem) = s.strip_suffix(suffix).filter(|st| !st.is_empty()) {
            return Some((stem, label));
        }
    }
    None
}

fn canonical_from_price_row(row: &ModelPrice) -> CanonicalModelId {
    let slug = row.model.to_ascii_lowercase();
    let vendor = row.provider.to_ascii_lowercase();
    let (family, version) = split_family_version(&slug);
    CanonicalModelId {
        vendor,
        family,
        version,
        slug,
    }
}

/// Extracts `(family, version)` from a shipped canonical model slug using structured vendor rules:
/// - `claude-<tier>-<major>-<minor>` / `claude-<major>-<minor>-<tier>` → `("claude-<tier>", Some("<major>.<minor>"))`
/// - `gpt-<ver>-<line>` / `gpt-<ver>` → `("gpt-<line>", Some("<ver>"))` / `("gpt", Some("<ver>"))`
/// - `gemini-<ver>-<line>` → `("gemini-<line>", Some("<ver>"))`
/// - `kimi-k<ver>` → `("kimi-k", Some("<ver>"))`
/// - `glm-<ver>` → `("glm", Some("<ver>"))`
/// - fallback → `(slug, None)`
fn split_family_version(slug: &str) -> (String, Option<String>) {
    if let Some(rest) = slug.strip_prefix("claude-") {
        let parts: Vec<&str> = rest.split('-').collect();
        // e.g. `claude-opus-5-5`, `claude-sonnet-4-6`, `claude-fable-5-2`
        if parts.len() >= 2 && is_version_token(parts[parts.len() - 1]) {
            if parts.len() >= 3
                && parts[parts.len() - 2].bytes().all(|b| b.is_ascii_digit())
                && parts[parts.len() - 1].bytes().all(|b| b.is_ascii_digit())
            {
                let tier = parts[..parts.len() - 2].join("-");
                let ver = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
                return (format!("claude-{tier}"), Some(ver));
            }
            let tier = parts[..parts.len() - 1].join("-");
            let ver = parts[parts.len() - 1].to_owned();
            return (format!("claude-{tier}"), Some(ver));
        }
        // e.g. `claude-3-5-sonnet`, `claude-3.5-sonnet`, `claude-3-opus`
        if parts.len() >= 2 && is_version_token(parts[0]) {
            if parts.len() >= 3
                && parts[0].bytes().all(|b| b.is_ascii_digit())
                && parts[1].bytes().all(|b| b.is_ascii_digit())
            {
                let ver = format!("{}.{}", parts[0], parts[1]);
                let tier = parts[2..].join("-");
                return (format!("claude-{tier}"), Some(ver));
            }
            let ver = parts[0].to_owned();
            let tier = parts[1..].join("-");
            return (format!("claude-{tier}"), Some(ver));
        }
    }

    if let Some(rest) = slug.strip_prefix("gpt-") {
        if let Some((ver, line)) = rest.split_once('-') {
            if is_version_token(ver) && !line.is_empty() {
                return (format!("gpt-{line}"), Some(ver.to_owned()));
            }
        } else if is_version_token(rest) {
            return ("gpt".to_owned(), Some(rest.to_owned()));
        }
    }

    if let Some(rest) = slug.strip_prefix("gemini-") {
        if let Some((ver, line)) = rest.split_once('-') {
            if is_version_token(ver) && !line.is_empty() {
                return (format!("gemini-{line}"), Some(ver.to_owned()));
            }
        }
    }

    if let Some(rest) = slug.strip_prefix("kimi-k") {
        if !rest.is_empty() && rest.as_bytes()[0].is_ascii_digit() {
            return ("kimi-k".to_owned(), Some(rest.to_owned()));
        }
    }

    if let Some(rest) = slug.strip_prefix("glm-") {
        if !rest.is_empty() && rest.as_bytes()[0].is_ascii_digit() {
            return ("glm".to_owned(), Some(rest.to_owned()));
        }
    }

    (slug.to_owned(), None)
}

fn is_version_token(tok: &str) -> bool {
    !tok.is_empty()
        && tok.as_bytes()[0].is_ascii_digit()
        && tok
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b.is_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::DriverKind;
    use crate::registry::{InstanceSpec, ProviderInstance, Registry};

    fn account(driver: DriverKind) -> ProviderInstance {
        let mut reg = Registry::default();
        let mut inst = reg
            .create(
                InstanceSpec {
                    instance_id: "acct-test".to_owned(),
                    driver: driver.wire(),
                    ..InstanceSpec::default()
                },
                0,
            )
            .expect("valid test account")
            .clone();
        inst.enabled = true;
        inst
    }

    #[test]
    fn mapping_table_rows_match_architecture_spec() {
        let pricing = Pricing::shipped();

        // Cross-driver Anthropic Claude Opus 5.5 equivalence (D13-1.AC1).
        let claude = account(DriverKind::ClaudeAgent);
        let anthropic_api = account(DriverKind::AnthropicApi);
        let agy = account(DriverKind::Antigravity);
        let opencode = account(DriverKind::OpenCode);
        let openrouter = account(DriverKind::OpenRouter);

        let opus_cases: &[(&ProviderInstance, &str, ModelVariant)] = &[
            (&claude, "claude-opus-5-5", ModelVariant::default()),
            (&claude, "opus", ModelVariant::default()),
            (
                &claude,
                "claude-opus-5-5[1m]",
                ModelVariant {
                    context_tag: Some("1m".to_owned()),
                    ..ModelVariant::default()
                },
            ),
            (
                &anthropic_api,
                "claude-opus-5-5-20260801",
                ModelVariant {
                    release_date: Some("20260801".to_owned()),
                    ..ModelVariant::default()
                },
            ),
            (
                &agy,
                "claude-opus-5-5-high",
                ModelVariant {
                    effort: Some("high".to_owned()),
                    ..ModelVariant::default()
                },
            ),
            (
                &agy,
                "claude-opus-5-5-medium",
                ModelVariant {
                    effort: Some("medium".to_owned()),
                    ..ModelVariant::default()
                },
            ),
            (
                &opencode,
                "opencode/claude-opus-5-5",
                ModelVariant::default(),
            ),
            (
                &opencode,
                "anthropic/claude-opus-5-5",
                ModelVariant::default(),
            ),
            (
                &openrouter,
                "anthropic/claude-opus-5-5",
                ModelVariant::default(),
            ),
        ];

        for (acct, raw, expected_variant) in opus_cases {
            let parsed = parse_model(raw, acct, &pricing);
            assert_eq!(parsed.canonical.slug, "claude-opus-5-5", "raw={raw}");
            assert_eq!(parsed.canonical.vendor, "anthropic", "raw={raw}");
            assert_eq!(parsed.canonical.family, "claude-opus", "raw={raw}");
            assert_eq!(
                parsed.canonical.version.as_deref(),
                Some("5.5"),
                "raw={raw}"
            );
            assert_eq!(parsed.variant, *expected_variant, "raw={raw}");
            assert_eq!(parsed.provider_id, *raw);
        }

        // Antigravity Gemini Neon with effort suffix.
        let neon = parse_model("gemini-4-neon-high", &agy, &pricing);
        assert_eq!(neon.canonical.slug, "gemini-4-neon");
        assert_eq!(neon.canonical.vendor, "google");
        assert_eq!(neon.canonical.family, "gemini-neon");
        assert_eq!(neon.canonical.version.as_deref(), Some("4"));
        assert_eq!(neon.variant.effort.as_deref(), Some("high"));

        // Codex GPT models.
        let codex = account(DriverKind::Codex);
        let astra = parse_model("gpt-6.2-astra", &codex, &pricing);
        assert_eq!(astra.canonical.slug, "gpt-6.2-astra");
        assert_eq!(astra.canonical.vendor, "openai");
        assert_eq!(astra.canonical.family, "gpt-astra");
        assert_eq!(astra.canonical.version.as_deref(), Some("6.2"));

        // ACP Registry Kimi & GLM.
        let kimi = account(DriverKind::AcpRegistry("kimi-code".to_owned()));
        let kimi_parsed = parse_model("kimi-code/k3.1-pro", &kimi, &pricing);
        assert_eq!(kimi_parsed.canonical.slug, "kimi-k3.1-pro");
        assert_eq!(kimi_parsed.canonical.vendor, "moonshot");
        assert_eq!(kimi_parsed.canonical.family, "kimi-k");
        assert_eq!(kimi_parsed.canonical.version.as_deref(), Some("3.1-pro"));

        let glm = account(DriverKind::AcpRegistry("glm-acp-agent".to_owned()));
        for raw in ["glm-4.7", "zhipu/glm-4.7"] {
            let parsed = parse_model(raw, &glm, &pricing);
            assert_eq!(parsed.canonical.slug, "glm-4.7", "raw={raw}");
            assert_eq!(parsed.canonical.vendor, "zhipu", "raw={raw}");
            assert_eq!(parsed.canonical.family, "glm", "raw={raw}");
            assert_eq!(
                parsed.canonical.version.as_deref(),
                Some("4.7"),
                "raw={raw}"
            );
        }

        // Unknown hosted model on OpenRouter.
        let deepseek = parse_model("deepseek/deepseek-r2", &openrouter, &pricing);
        assert_eq!(deepseek.canonical.slug, "deepseek:deepseek-r2");
        assert_eq!(deepseek.canonical.vendor, "deepseek");
        assert_eq!(deepseek.canonical.family, "deepseek-r2");
        assert_eq!(deepseek.canonical.version, None);
    }

    #[test]
    fn exact_id_lookup_prevents_false_merges_and_unknown_max_stripping() {
        let pricing = Pricing::shipped();
        let codex = account(DriverKind::Codex);
        let kimi = account(DriverKind::AcpRegistry("kimi-code".to_owned()));

        let codex_base = parse_model("gpt-5.1-codex", &codex, &pricing);
        let codex_max = parse_model("gpt-5.1-codex-max", &codex, &pricing);
        assert_eq!(codex_base.canonical.slug, "gpt-5.1-codex");
        assert_eq!(codex_base.canonical.family, "gpt-codex");
        assert_eq!(codex_base.canonical.version.as_deref(), Some("5.1"));
        assert_eq!(codex_max.canonical.slug, "gpt-5.1-codex-max");
        assert_eq!(codex_max.canonical.family, "gpt-codex-max");
        assert_eq!(codex_max.canonical.version.as_deref(), Some("5.1"));
        assert_eq!(codex_max.variant.effort, None);
        assert_ne!(codex_base.canonical, codex_max.canonical);

        // `gpt-5-chat-latest` stays distinct (exact match before `-latest` stripping).
        let chat_latest = parse_model("gpt-5-chat-latest", &codex, &pricing);
        assert_eq!(chat_latest.canonical.slug, "gpt-5-chat-latest");
        assert_eq!(chat_latest.variant.release_date, None);

        // `kimi-k3.1-pro-highspeed` stays distinct from `kimi-k3.1-pro`.
        let kimi_pro = parse_model("kimi-k3.1-pro", &kimi, &pricing);
        let kimi_hs = parse_model("kimi-k3.1-pro-highspeed", &kimi, &pricing);
        assert_eq!(kimi_hs.canonical.slug, "kimi-k3.1-pro-highspeed");
        assert_ne!(kimi_pro.canonical, kimi_hs.canonical);

        // Unknown `foo-max` must NOT collapse into `foo`.
        let openrouter = account(DriverKind::OpenRouter);
        let foo = parse_model("acme/foo", &openrouter, &pricing);
        let foo_max = parse_model("acme/foo-max", &openrouter, &pricing);
        assert_eq!(foo.canonical.vendor, "acme");
        assert_eq!(foo.canonical.slug, "acme:foo");
        assert_eq!(foo_max.canonical.vendor, "acme");
        assert_eq!(foo_max.canonical.slug, "acme:foo-max");
        assert_ne!(foo.canonical.slug, foo_max.canonical.slug);
        assert_eq!(foo_max.variant.effort, None);

        // Distinct unknown vendors on an aggregator must NEVER collide.
        let other_foo = parse_model("other/foo", &openrouter, &pricing);
        let nested_acme = parse_model("openrouter/acme/foo", &openrouter, &pricing);
        let nested_other = parse_model("openrouter/other/foo", &openrouter, &pricing);
        assert_eq!(other_foo.canonical.vendor, "other");
        assert_eq!(other_foo.canonical.slug, "other:foo");
        assert_eq!(nested_acme.canonical.slug, "acme:foo");
        assert_eq!(nested_other.canonical.slug, "other:foo");
        assert_ne!(foo.canonical.slug, other_foo.canonical.slug);
        assert_ne!(nested_acme.canonical.slug, nested_other.canonical.slug);

        // Multi-segment known vendor prefix (`openrouter/anthropic/claude-opus-5-5`).
        let nested_opus = parse_model(
            "openrouter/anthropic/claude-opus-5-5",
            &openrouter,
            &pricing,
        );
        assert_eq!(nested_opus.canonical.slug, "claude-opus-5-5");
        assert_eq!(nested_opus.canonical.vendor, "anthropic");

        // Hyphenated ISO date (`-YYYY-MM-DD`) and `-latest` stripping when exact lookup misses.
        let api = account(DriverKind::AnthropicApi);
        let hyphen_date = parse_model("claude-opus-5-5-2026-08-01", &api, &pricing);
        assert_eq!(hyphen_date.canonical.slug, "claude-opus-5-5");
        assert_eq!(
            hyphen_date.variant.release_date.as_deref(),
            Some("2026-08-01")
        );
        let opus_latest = parse_model("claude-opus-5-5-latest", &api, &pricing);
        assert_eq!(opus_latest.canonical.slug, "claude-opus-5-5");
        assert_eq!(opus_latest.variant.release_date.as_deref(), Some("latest"));

        // Known model with `-max` suffix (not in table as `-max`) extracts effort `max`.
        let agy = account(DriverKind::Antigravity);
        let opus_max = parse_model("claude-opus-5-5-max", &agy, &pricing);
        assert_eq!(opus_max.canonical.slug, "claude-opus-5-5");
        assert_eq!(opus_max.variant.effort.as_deref(), Some("max"));
    }

    #[test]
    fn local_models_and_loopback_base_urls_never_collide_with_hosted() {
        let pricing = Pricing::shipped();

        let ollama = account(DriverKind::Ollama);
        let qwen = parse_model("qwen2.5:7b", &ollama, &pricing);
        assert_eq!(qwen.canonical.vendor, "local");
        assert_eq!(qwen.canonical.family, "qwen2.5:7b");
        assert_eq!(qwen.canonical.version, None);
        assert_eq!(qwen.canonical.slug, "local:qwen2.5:7b");

        let lmstudio = account(DriverKind::LmStudio);
        let lm_opus = parse_model("claude-opus-5-5", &lmstudio, &pricing);
        assert_eq!(lm_opus.canonical.vendor, "local");
        assert_eq!(lm_opus.canonical.slug, "local:claude-opus-5-5");

        let local_opus = parse_model("claude-opus-5-5", &ollama, &pricing);
        assert_eq!(local_opus.canonical.vendor, "local");
        assert_eq!(local_opus.canonical.slug, "local:claude-opus-5-5");

        // Empty/whitespace input produces an empty normalized base without panicking.
        let blank = parse_model("   ", &ollama, &pricing);
        assert_eq!(blank.provider_id, "");
        assert_eq!(blank.canonical.slug, "local:");

        // OpenAI-compatible API pointing to loopback base_url is isolated as local.
        let mut local_api = account(DriverKind::OpenAiApi);
        local_api.config = serde_json::json!({"base_url": "http://127.0.0.1:8000"});
        let api_local_opus = parse_model("claude-opus-5-5", &local_api, &pricing);
        assert_eq!(api_local_opus.canonical.vendor, "local");
        assert_eq!(api_local_opus.canonical.slug, "local:claude-opus-5-5");

        // OpenCode referencing `ollama/claude-opus-5-5` also isolates under `local:`.
        let opencode = account(DriverKind::OpenCode);
        let opencode_local = parse_model("ollama/claude-opus-5-5", &opencode, &pricing);
        assert_eq!(opencode_local.canonical.vendor, "local");
        assert_eq!(opencode_local.canonical.slug, "local:claude-opus-5-5");

        let claude = account(DriverKind::ClaudeAgent);
        let hosted_opus = parse_model("claude-opus-5-5", &claude, &pricing);
        assert_ne!(hosted_opus.canonical, local_opus.canonical);
        assert_ne!(hosted_opus.canonical, api_local_opus.canonical);
    }

    #[test]
    fn resolve_effort_level_follows_highest_at_or_below_and_lowest_fallback() {
        use EffortFallback::*;
        use ReasoningEffort::*;

        assert_eq!(resolve_effort_level(High, &[]), None);
        assert_eq!(
            resolve_effort_level(High, &[Low, Medium, High]),
            Some((High, Exact))
        );
        assert_eq!(
            resolve_effort_level(Xhigh, &[Low, Medium, High]),
            Some((High, HighestAtOrBelow))
        );
        assert_eq!(
            resolve_effort_level(Max, &[Low, Medium, High]),
            Some((High, HighestAtOrBelow))
        );
        // `high` over `[low, max]` -> `low` (never upgrades when a lower level exists).
        assert_eq!(
            resolve_effort_level(High, &[Low, Max]),
            Some((Low, HighestAtOrBelow))
        );
        // `minimal` over `[low, medium, high]` -> `low` with `LowestSupported` fallback flag.
        assert_eq!(
            resolve_effort_level(Minimal, &[Low, Medium, High]),
            Some((Low, LowestSupported))
        );
        assert!(LowestSupported.is_fallback());
        assert!(HighestAtOrBelow.is_fallback());
        assert!(!Exact.is_fallback());
    }

    #[test]
    fn select_provider_variant_is_deterministic_across_efforts_aliases_and_dates() {
        let pricing = Pricing::shipped();

        // Antigravity effort-suffixed variants.
        let agy = account(DriverKind::Antigravity);
        let agy_variants: Vec<ParsedModel> = [
            "claude-opus-5-5-low",
            "claude-opus-5-5-medium",
            "claude-opus-5-5-high",
        ]
        .iter()
        .map(|id| parse_model(id, &agy, &pricing))
        .collect();

        assert_eq!(
            select_provider_variant(&agy_variants, Some(ReasoningEffort::High))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-high")
        );
        assert_eq!(
            select_provider_variant(&agy_variants, Some(ReasoningEffort::Xhigh))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-high")
        );
        assert_eq!(
            select_provider_variant(&agy_variants, Some(ReasoningEffort::Max))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-high")
        );
        assert_eq!(
            select_provider_variant(&agy_variants, Some(ReasoningEffort::Minimal))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-low")
        );
        // Default effort preference when requested_effort is None: medium first.
        assert_eq!(
            select_provider_variant(&agy_variants, None).map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-medium")
        );

        // `[low, max]` with requested `high` picks `low`.
        let sparse: Vec<ParsedModel> = ["claude-opus-5-5-low", "claude-opus-5-5-max"]
            .iter()
            .map(|id| parse_model(id, &agy, &pricing))
            .collect();
        assert_eq!(
            select_provider_variant(&sparse, Some(ReasoningEffort::High))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-low")
        );

        // Claude Code: full ID beats short alias regardless of order.
        let claude = account(DriverKind::ClaudeAgent);
        let claude_variants: Vec<ParsedModel> = ["opus", "claude-opus-5-5[1m]", "claude-opus-5-5"]
            .iter()
            .map(|id| parse_model(id, &claude, &pricing))
            .collect();
        assert_eq!(
            select_provider_variant(&claude_variants, None).map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5")
        );

        // Dated snapshots: newest date wins.
        let api = account(DriverKind::AnthropicApi);
        let dated: Vec<ParsedModel> = [
            "claude-opus-5-5-20260115",
            "claude-opus-5-5-20260901",
            "claude-opus-5-5-20260801",
        ]
        .iter()
        .map(|id| parse_model(id, &api, &pricing))
        .collect();
        assert_eq!(
            select_provider_variant(&dated, None).map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-20260901")
        );

        // Same-effort dated tie-break: newest date wins.
        let dated_effort: Vec<ParsedModel> = [
            "claude-opus-5-5-20260115-high",
            "claude-opus-5-5-20260901-high",
        ]
        .iter()
        .map(|id| parse_model(id, &agy, &pricing))
        .collect();
        assert_eq!(
            select_provider_variant(&dated_effort, Some(ReasoningEffort::High))
                .map(|m| m.provider_id.as_str()),
            Some("claude-opus-5-5-20260901-high")
        );

        // Empty slice returns None.
        assert_eq!(select_provider_variant(&[], None), None);
    }
}
