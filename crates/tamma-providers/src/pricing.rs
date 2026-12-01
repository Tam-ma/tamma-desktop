//! The versioned API list-price table shipped with the app, plus per-install overrides.
//!
//! Prices are public pay-as-you-go API rates in USD per million tokens. They price what a turn
//! *would* cost at API rates (its "equivalent cost"); they never change a cash budget. Every
//! turn record stores the table version and the unit prices it used, so a newer table never
//! re-prices history.
//!
//! Lookup order for a model id: per-install override → exact table model → table alias →
//! longest family prefix. Overrides and exact matches are list prices; a family match is an
//! estimate. Model ids are normalized first: lower-cased, provider prefix (`anthropic/…`,
//! `kimi-code/…`) and context suffix (`[1m]`) removed, and a trailing release date
//! (`-20250929`, `-2025-08-07`) or `-latest` dropped.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::HubError;

/// The shipped table (`pricing/prices.json`).
pub const TABLE_JSON: &str = include_str!("../pricing/prices.json");

/// File name of the per-install override list, under the providers directory.
pub const OVERRIDES_FILE: &str = "price_overrides.json";

/// USD per million tokens for each kind of token. `None` means that kind is not billed
/// separately for the model (for example cache writes on OpenAI models).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct UnitPrices {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

impl UnitPrices {
    fn validate(&self, what: &str) -> Result<(), HubError> {
        let ok = [self.input, self.output, self.cache_read, self.cache_write]
            .into_iter()
            .flatten()
            .all(|p| p.is_finite() && (0.0..=1_000_000.0).contains(&p));
        if ok {
            Ok(())
        } else {
            Err(HubError::invalid(format!(
                "{what}: prices must be finite, non-negative USD per million tokens"
            )))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(flatten)]
    pub prices: UnitPrices,
    /// Kinds whose price is derived from the input price, not published
    /// (`cache_read`, `cache_write`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived: Vec<String>,
    /// Higher prices for long prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<LongContext>,
}

/// A long-prompt price tier: applies to a request whose prompt exceeds `above_prompt_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LongContext {
    pub above_prompt_tokens: u64,
    #[serde(flatten)]
    pub prices: UnitPrices,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Family {
    pub prefix: String,
    pub model: String,
    /// The family's price is the list price for every version (e.g. a service priced per
    /// product, not per release), so a match is not an estimate.
    #[serde(default)]
    pub exact: bool,
}

/// One released version of the table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceTable {
    pub version: String,
    #[serde(default)]
    pub note: String,
    pub models: Vec<ModelPrice>,
    #[serde(default)]
    pub families: Vec<Family>,
}

impl PriceTable {
    pub fn parse(json: &str) -> Result<Self, HubError> {
        let t: PriceTable = serde_json::from_str(json)
            .map_err(|e| HubError::invalid(format!("price table: {e}")))?;
        if t.version.trim().is_empty() {
            return Err(HubError::invalid("price table needs a version"));
        }
        for m in &t.models {
            m.prices.validate(&m.model)?;
            if let Some(lc) = &m.long_context {
                lc.prices.validate(&m.model)?;
            }
        }
        Ok(t)
    }

    /// The table shipped with this build.
    pub fn shipped() -> Self {
        Self::parse(TABLE_JSON).expect("the shipped price table is valid")
    }
}

/// One per-install price, recorded on every turn it prices as an override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceOverride {
    pub model: String,
    #[serde(flatten)]
    pub prices: UnitPrices,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct OverridesFile {
    #[serde(default)]
    models: Vec<PriceOverride>,
}

/// Where a turn's unit prices came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    Table,
    Override,
}

/// The prices chosen for one model id.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPrice {
    /// The table (or override) model whose prices were used.
    pub model: String,
    pub prices: UnitPrices,
    /// `false` for a family fallback (the price is an estimate).
    pub exact: bool,
    pub source: PriceSource,
    /// Kinds whose price is derived rather than published.
    pub derived: Vec<String>,
    pub long_context: Option<LongContext>,
}

/// The table plus this install's overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct Pricing {
    table: PriceTable,
    overrides: Vec<PriceOverride>,
}

impl Default for Pricing {
    fn default() -> Self {
        Self::shipped()
    }
}

impl Pricing {
    pub fn shipped() -> Self {
        Self::new(PriceTable::shipped(), Vec::new())
    }

    pub fn new(table: PriceTable, overrides: Vec<PriceOverride>) -> Self {
        Pricing { table, overrides }
    }

    /// Shipped table plus the override file in `dir`, when present. A malformed override file
    /// is ignored (logged by the caller) rather than blocking turns.
    pub fn load(dir: &Path) -> Result<Self, HubError> {
        let overrides = match std::fs::read(dir.join(OVERRIDES_FILE)) {
            Ok(bytes) => {
                let f: OverridesFile = serde_json::from_slice(&bytes)
                    .map_err(|e| HubError::invalid(format!("{OVERRIDES_FILE}: {e}")))?;
                for o in &f.models {
                    o.prices.validate(&o.model)?;
                }
                f.models
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(HubError::internal(format!("{OVERRIDES_FILE}: {e}"))),
        };
        Ok(Self::new(PriceTable::shipped(), overrides))
    }

    pub fn version(&self) -> &str {
        &self.table.version
    }

    pub fn table(&self) -> &PriceTable {
        &self.table
    }

    pub fn overrides(&self) -> &[PriceOverride] {
        &self.overrides
    }

    /// Prices for `model`, or `None` when nothing in the table or overrides matches.
    pub fn resolve(&self, model: &str) -> Option<ResolvedPrice> {
        let key = normalize_model(model);
        if key.is_empty() {
            return None;
        }
        if let Some(o) = self
            .overrides
            .iter()
            .find(|o| normalize_model(&o.model) == key || o.model.eq_ignore_ascii_case(model))
        {
            return Some(ResolvedPrice {
                model: o.model.clone(),
                prices: o.prices,
                exact: true,
                source: PriceSource::Override,
                derived: Vec::new(),
                long_context: None,
            });
        }
        let by_name = |name: &str| {
            self.table
                .models
                .iter()
                .find(|m| m.model == name || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
        };
        if let Some(m) = by_name(&key) {
            return Some(ResolvedPrice {
                model: m.model.clone(),
                prices: m.prices,
                exact: true,
                source: PriceSource::Table,
                derived: m.derived.clone(),
                long_context: m.long_context,
            });
        }
        self.table
            .families
            .iter()
            .filter(|f| key.starts_with(&f.prefix))
            .max_by_key(|f| f.prefix.len())
            .and_then(|f| by_name(&f.model).map(|m| (f, m)))
            .map(|(f, m)| ResolvedPrice {
                model: m.model.clone(),
                prices: m.prices,
                exact: f.exact,
                source: PriceSource::Table,
                derived: m.derived.clone(),
                long_context: m.long_context,
            })
    }
}

/// Canonical lookup key for a model id (see the module docs).
pub fn normalize_model(model: &str) -> String {
    let mut s = model.trim().to_ascii_lowercase();
    if let Some(i) = s.find('[') {
        s.truncate(i);
    }
    if let Some((_, tail)) = s.rsplit_once('/') {
        s = tail.to_owned();
    }
    if let Some(stripped) = s.strip_suffix("-latest") {
        s = stripped.to_owned();
    }
    // Trailing release dates: `-20250929` or `-2025-08-07`.
    let bytes = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| bytes[r].iter().all(u8::is_ascii_digit);
    let n = bytes.len();
    if n > 9 && bytes[n - 9] == b'-' && digits(n - 8..n) {
        s.truncate(n - 9);
    } else if n > 11
        && bytes[n - 11] == b'-'
        && digits(n - 10..n - 6)
        && bytes[n - 6] == b'-'
        && digits(n - 5..n - 3)
        && bytes[n - 3] == b'-'
        && digits(n - 2..n)
    {
        s.truncate(n - 11);
    }
    s
}

/// USD-per-million-token price → micro-USD per million tokens.
pub(crate) fn micros_per_mtok(usd: f64) -> i64 {
    (usd * 1_000_000.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_table_parses_and_has_a_version() {
        let p = Pricing::shipped();
        assert!(!p.version().is_empty());
        assert!(p.table().models.len() > 10);
    }

    #[test]
    fn normalizes_provider_prefix_dates_and_context_suffix() {
        assert_eq!(
            normalize_model("anthropic/claude-sonnet-4-5-20250929"),
            "claude-sonnet-4-5"
        );
        assert_eq!(normalize_model("claude-opus-4-5[1m]"), "claude-opus-4-5");
        assert_eq!(normalize_model("gpt-4.1-2025-04-14"), "gpt-4.1");
        assert_eq!(normalize_model("kimi-code/k3.1-pro"), "k3.1-pro");
        assert_eq!(normalize_model("  GPT-5  "), "gpt-5");
    }

    #[test]
    fn exact_alias_family_and_unknown() {
        let p = Pricing::shipped();
        let exact = p.resolve("claude-sonnet-4-5-20250929").unwrap();
        assert!(exact.exact);
        assert_eq!(exact.prices.input, Some(3.0));
        // Claude Code aliases resolve to the current generation.
        assert_eq!(p.resolve("sonnet").unwrap().model, "claude-sonnet-5-5");
        assert_eq!(p.resolve("opus").unwrap().model, "claude-opus-5-5");
        assert_eq!(p.resolve("haiku").unwrap().model, "claude-haiku-5-5");
        assert_eq!(p.resolve("fable").unwrap().model, "claude-fable-5-2");
        // No guessed family prices: an unpublished model is unknown.
        assert!(p.resolve("claude-opus-9-9").is_none());
        assert!(p.resolve("gpt-6.2-astra").is_none());
        let jev = p.resolve("jev-1.14.0").unwrap();
        assert!(jev.exact, "Jev is priced per service, not per release");
        let haiku = p.resolve("claude-haiku-5-5").unwrap();
        assert_eq!(haiku.derived, vec!["cache_read", "cache_write"]);
        assert_eq!(haiku.long_context.unwrap().above_prompt_tokens, 100_000);
        assert!(p.resolve("totally-unknown-model").is_none());
        assert!(p.resolve("").is_none());
    }

    #[test]
    fn overrides_win_and_are_marked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(OVERRIDES_FILE),
            r#"{"models":[{"model":"claude-sonnet-4-5","input":1,"output":2,"cache_read":null,"cache_write":null}]}"#,
        )
        .unwrap();
        let p = Pricing::load(dir.path()).unwrap();
        let r = p.resolve("claude-sonnet-4-5").unwrap();
        assert_eq!(r.source, PriceSource::Override);
        assert_eq!(r.prices.input, Some(1.0));
        std::fs::write(
            dir.path().join(OVERRIDES_FILE),
            r#"{"models":[{"model":"x","input":-1}]}"#,
        )
        .unwrap();
        assert!(
            Pricing::load(dir.path()).is_err(),
            "negative prices refused"
        );
    }
}
