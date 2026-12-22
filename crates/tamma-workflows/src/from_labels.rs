//! On-device `from_labels` lookup tables (Engine 8 / `tamma#800`).
//!
//! A flow declares a `from_labels` mapping from issue label names to closed input values,
//! with a required `"*"` fallback entry used when no label matches. When several entries match
//! an issue's labels, the **first entry in the table's file order** wins.
//!
//! Evaluation happens strictly on this device: issue label text is never sent to Brain, logged,
//! or returned in errors. Only the closed mapped value is returned.

use std::collections::BTreeSet;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Serialize, Serializer};

use crate::error::{Result, WorkflowError};

/// Maximum number of entries allowed in a `from_labels` table.
pub const MAX_FROM_LABELS_ENTRIES: usize = 64;
/// Maximum byte length of a single label pattern or mapped value.
pub const MAX_ENTRY_LEN: usize = 64;
/// Required wildcard fallback key used when no local issue label matches.
pub const WILDCARD_KEY: &str = "*";

/// One ordered rule in a [`FromLabelsTable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FromLabelsEntry {
    pub pattern: String,
    pub value: String,
}

/// Ordered `from_labels` mapping preserving the exact file order of entries.
///
/// Deserializes from either a JSON/YAML object (`{"security": "p0", "bug": "p1", "*": "p2"}`,
/// preserving key order via [`MapAccess`]) or an explicit list of `{pattern, value}` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromLabelsTable {
    entries: Vec<FromLabelsEntry>,
}

impl FromLabelsTable {
    /// Builds and validates a `from_labels` table from ordered `(pattern, value)` pairs.
    pub fn new<I, K, V>(pairs: I) -> Result<Self>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let entries = pairs
            .into_iter()
            .map(|(pattern, value)| FromLabelsEntry {
                pattern: pattern.into(),
                value: value.into(),
            })
            .collect();
        let table = FromLabelsTable { entries };
        table.validate()?;
        Ok(table)
    }

    /// The ordered rules as declared in the table.
    pub fn entries(&self) -> &[FromLabelsEntry] {
        &self.entries
    }

    /// Validates that the table has a required `"*"` default entry, no empty or duplicate
    /// patterns, bounded size, and closed scalar values (never arbitrary free text).
    pub fn validate(&self) -> Result<()> {
        if self.entries.is_empty() || self.entries.len() > MAX_FROM_LABELS_ENTRIES {
            return Err(WorkflowError::invalid(format!(
                "from_labels table must contain 1..={MAX_FROM_LABELS_ENTRIES} entries"
            )));
        }
        let mut seen = BTreeSet::new();
        let mut has_wildcard = false;
        for entry in &self.entries {
            let pat = entry.pattern.trim();
            if pat.is_empty() || pat.len() > MAX_ENTRY_LEN || pat.chars().any(char::is_control) {
                return Err(WorkflowError::invalid(
                    "from_labels pattern must be a non-empty bounded label key",
                ));
            }
            if !is_closed_mapped_value(&entry.value) {
                return Err(WorkflowError::invalid(
                    "from_labels value must be a closed scalar token (1-64 lowercase alphanumeric/_.-:)",
                ));
            }
            let normalized = pat.to_ascii_lowercase();
            if !seen.insert(normalized) {
                return Err(WorkflowError::invalid(
                    "from_labels table must not contain duplicate patterns",
                ));
            }
            if pat == WILDCARD_KEY {
                has_wildcard = true;
            }
        }
        if !has_wildcard {
            return Err(WorkflowError::invalid(
                "from_labels table requires a \"*\" default entry",
            ));
        }
        Ok(())
    }

    /// Evaluates the table on-device against `local_labels`.
    ///
    /// Returns the mapped closed value for the first non-wildcard entry (in file order) that
    /// matches any label in `local_labels` (case-insensitive, trimmed), or the required `"*"`
    /// entry's value when no label matches. Label text never leaves this function.
    pub fn evaluate<'a>(&'a self, local_labels: &[String]) -> Result<&'a str> {
        self.validate()?;
        let mut wildcard_value: Option<&'a str> = None;
        for entry in &self.entries {
            let pat = entry.pattern.trim();
            if pat == WILDCARD_KEY {
                wildcard_value = Some(entry.value.as_str());
                continue;
            }
            if local_labels
                .iter()
                .any(|label| label.trim().eq_ignore_ascii_case(pat))
            {
                return Ok(entry.value.as_str());
            }
        }
        wildcard_value.ok_or_else(|| {
            WorkflowError::invalid("from_labels table requires a \"*\" default entry")
        })
    }
}

/// Validates a closed mapped value: 1..=64 ASCII lowercase alphanumeric or `_`, `-`, `.`, `:`,
/// starting with an ASCII lowercase letter or digit (never free text or whitespace).
pub fn is_closed_mapped_value(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ENTRY_LEN {
        return false;
    }
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b':')
        })
}

impl Serialize for FromLabelsTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.entries.len()))?;
        for entry in &self.entries {
            seq.serialize_element(entry)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for FromLabelsTable {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct TableVisitor;

        impl<'de> Visitor<'de> for TableVisitor {
            type Value = FromLabelsTable;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a from_labels mapping object or array of {pattern, value} entries")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut entries = Vec::new();
                while let Some((pattern, value)) = map.next_entry::<String, String>()? {
                    if entries.len() >= MAX_FROM_LABELS_ENTRIES {
                        return Err(de::Error::custom(format!(
                            "from_labels table exceeds {MAX_FROM_LABELS_ENTRIES} entries"
                        )));
                    }
                    entries.push(FromLabelsEntry { pattern, value });
                }
                let table = FromLabelsTable { entries };
                table.validate().map_err(de::Error::custom)?;
                Ok(table)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element::<FromLabelsEntry>()? {
                    if entries.len() >= MAX_FROM_LABELS_ENTRIES {
                        return Err(de::Error::custom(format!(
                            "from_labels table exceeds {MAX_FROM_LABELS_ENTRIES} entries"
                        )));
                    }
                    entries.push(entry);
                }
                let table = FromLabelsTable { entries };
                table.validate().map_err(de::Error::custom)?;
                Ok(table)
            }
        }

        deserializer.deserialize_any(TableVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_labels_requires_wildcard_and_uses_first_match_in_file_order() {
        // Parse directly from raw JSON text so map keys arrive in exact file order
        // ("zeta" BEFORE "alpha" — proves alphabetical sorting is never used!).
        let raw = r#"{
            "zeta": "urgent",
            "alpha": "normal",
            "*": "default"
        }"#;
        let table: FromLabelsTable = serde_json::from_str(raw).unwrap();
        assert_eq!(table.entries()[0].pattern, "zeta");
        assert_eq!(table.entries()[1].pattern, "alpha");

        // Both labels present -> first entry in file order ("zeta") wins, regardless of issue label order.
        let both = vec!["alpha".to_owned(), "zeta".to_owned()];
        assert_eq!(table.evaluate(&both).unwrap(), "urgent");

        // Case-insensitive + trimmed match.
        let alpha_only = vec!["  ALPHA ".to_owned()];
        assert_eq!(table.evaluate(&alpha_only).unwrap(), "normal");

        // No match -> required "*" fallback wins, even if local labels contain sensitive text.
        let unmatched = vec!["internal-customer-acme-secret".to_owned()];
        assert_eq!(table.evaluate(&unmatched).unwrap(), "default");
        assert_eq!(table.evaluate(&[]).unwrap(), "default");
    }

    #[test]
    fn from_labels_wildcard_before_specific_still_only_applies_when_no_label_matches() {
        let raw = r#"{
            "*": "fallback",
            "security": "p0"
        }"#;
        let table: FromLabelsTable = serde_json::from_str(raw).unwrap();
        assert_eq!(table.evaluate(&["security".into()]).unwrap(), "p0");
        assert_eq!(table.evaluate(&["other".into()]).unwrap(), "fallback");
    }

    #[test]
    fn from_labels_rejects_missing_wildcard_duplicates_and_free_text_values() {
        let no_star = r#"{"bug": "p1"}"#;
        assert!(serde_json::from_str::<FromLabelsTable>(no_star).is_err());

        let free_text = r#"{"bug": "please fix quickly", "*": "p2"}"#;
        assert!(serde_json::from_str::<FromLabelsTable>(free_text).is_err());

        let dup = FromLabelsTable::new([("Bug", "p1"), ("bug", "p2"), ("*", "p3")]);
        assert!(dup.is_err());

        let empty_key = FromLabelsTable::new([("", "p1"), ("*", "p2")]);
        assert!(empty_key.is_err());
    }
}
