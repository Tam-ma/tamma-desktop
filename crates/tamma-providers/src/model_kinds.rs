//! The three kinds of model a turn has, kept apart wherever one is stored.
//!
//! - **requested**: what the person or the ranking chose (empty: the account's default);
//! - **resolved**: what Tamma asked the tool for, as Tamma understands it (the request with an
//!   alias resolved, else the account default, else the account's first known model);
//! - **reported**: what the provider said ran.
//!
//! Only the reported model is "the model that ran". When nothing was reported it is empty and
//! shown as unknown; it is never filled from the requested or resolved model. A record written
//! before the kinds were named (one with none of these keys) reads as unknown.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Stored key of [`TurnModels::requested`].
pub const REQUESTED: &str = "model_requested";
/// Stored key of [`TurnModels::resolved`].
pub const RESOLVED: &str = "model_resolved";
/// Stored key of [`TurnModels::reported`].
pub const REPORTED: &str = "model_reported";

/// One turn's models, by kind. Stored flat under [`REQUESTED`], [`RESOLVED`] and
/// [`REPORTED`]; each is absent when not known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnModels {
    #[serde(
        rename = "model_requested",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub requested: Option<String>,
    #[serde(
        rename = "model_resolved",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved: Option<String>,
    #[serde(
        rename = "model_reported",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reported: Option<String>,
}

fn clean(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl TurnModels {
    /// Each kind, blank ones as unknown.
    pub fn new(requested: Option<&str>, resolved: Option<&str>, reported: Option<&str>) -> Self {
        Self {
            requested: clean(requested),
            resolved: clean(resolved),
            reported: clean(reported),
        }
    }

    /// The kinds stored in `v` (a hub turn result or a stored record). A record without them,
    /// whatever older `model` key it has, is unknown.
    pub fn read(v: &Value) -> Self {
        Self::new(
            v[REQUESTED].as_str(),
            v[RESOLVED].as_str(),
            v[REPORTED].as_str(),
        )
    }

    /// Writes the known kinds into the object `v`.
    pub fn write(&self, v: &mut Value) {
        for (key, value) in [
            (REQUESTED, &self.requested),
            (RESOLVED, &self.resolved),
            (REPORTED, &self.reported),
        ] {
            if let Some(m) = value {
                v[key] = Value::String(m.clone());
            }
        }
    }

    /// The model to ask for to reach the same model again: the reported one, else the
    /// resolved one. A routing input, never a claim about what ran.
    pub fn route(&self) -> Option<&str> {
        self.reported.as_deref().or(self.resolved.as_deref())
    }
}

/// One author of work under review: the account and its turn's models. Stored as
/// `provider_instance_id` beside the [`TurnModels`] keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnAuthor {
    pub provider_instance_id: String,
    #[serde(flatten)]
    pub models: TurnModels,
}

impl TurnAuthor {
    /// The author stored in `v`, when it names an account. Its models are unknown when it was
    /// stored before the kinds were named.
    pub fn read(v: &Value) -> Option<Self> {
        let id = v["provider_instance_id"]
            .as_str()
            .filter(|s| !s.is_empty())?;
        Some(Self {
            provider_instance_id: id.to_owned(),
            models: TurnModels::read(v),
        })
    }

    /// Same account (case-insensitive) and models.
    pub fn same(&self, other: &Self) -> bool {
        self.provider_instance_id
            .eq_ignore_ascii_case(&other.provider_instance_id)
            && self.models == other.models
    }
}

/// Authors as the parallel lists a review turn takes: account ids, resolved models and
/// reported models (empty = not known).
pub fn author_lists(authors: &[TurnAuthor]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let model = |m: &Option<String>| m.clone().unwrap_or_default();
    (
        authors
            .iter()
            .map(|a| a.provider_instance_id.clone())
            .collect(),
        authors.iter().map(|a| model(&a.models.resolved)).collect(),
        authors.iter().map(|a| model(&a.models.reported)).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_record_without_the_kinds_is_unknown_whatever_its_model_says() {
        let old = json!({"provider_instance_id": "a", "model": "claude-opus-4-1"});
        assert_eq!(TurnModels::read(&old), TurnModels::default());
        assert_eq!(TurnModels::read(&old).route(), None);
    }

    #[test]
    fn kinds_round_trip_and_blank_is_unknown() {
        let m = TurnModels::new(Some("sonnet"), Some("claude-sonnet-4-5"), Some("  "));
        let mut v = json!({});
        m.write(&mut v);
        assert_eq!(
            v,
            json!({"model_requested": "sonnet", "model_resolved": "claude-sonnet-4-5"})
        );
        assert_eq!(TurnModels::read(&v), m);
        assert_eq!(serde_json::to_value(&m).unwrap(), v);
        assert_eq!(m.route(), Some("claude-sonnet-4-5"));
        let ran = TurnModels::new(None, Some("claude-sonnet-4-5"), Some("claude-opus-4-1"));
        assert_eq!(ran.route(), Some("claude-opus-4-1"));
    }

    #[test]
    fn authors_read_their_account_and_kinds_and_list_in_parallel() {
        let old = json!({"provider_instance_id": "A", "model": "opus"});
        let new = json!({"provider_instance_id": "b", "model_resolved": "sonnet", "model_reported": "claude-sonnet-4-5"});
        let (a, b) = (
            TurnAuthor::read(&old).unwrap(),
            TurnAuthor::read(&new).unwrap(),
        );
        assert_eq!(a.models, TurnModels::default());
        assert!(TurnAuthor::read(&json!({"model": "opus"})).is_none());
        assert!(a.same(&TurnAuthor {
            provider_instance_id: "a".into(),
            ..Default::default()
        }));
        assert!(!a.same(&b));
        assert_eq!(serde_json::to_value(&b).unwrap(), new);
        assert_eq!(
            author_lists(&[a, b]),
            (
                vec!["A".to_owned(), "b".to_owned()],
                vec![String::new(), "sonnet".to_owned()],
                vec![String::new(), "claude-sonnet-4-5".to_owned()],
            )
        );
    }
}
