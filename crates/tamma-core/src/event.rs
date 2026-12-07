//! The immutable DCB event envelope.
//!
//! Every state transition is recorded as an event whose type follows the
//! `AGGREGATE.ACTION.STATUS` grammar (for example `DOCUMENT.VALIDATE.FAILED`). Events carry a set
//! of indexed [`Tag`]s (`workflowId`, `repoId`, `issueId`, `providerInstanceId`, …) that define
//! Dynamic Consistency Boundaries and drive cursor filtering.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::error::CoreError;
use crate::seq::Seq;
use crate::MAX_EVENT_PAYLOAD_BYTES;

/// Maximum length of each `AGGREGATE`, `ACTION` and `STATUS` segment.
const MAX_SEGMENT_LEN: usize = 48;
/// Maximum tags per event; keeps the tag index bounded.
pub const MAX_TAGS_PER_EVENT: usize = 32;
const MAX_TAG_KEY_LEN: usize = 64;
const MAX_TAG_VALUE_LEN: usize = 256;

/// Well-known tag keys. Tags are free-form, but these stable keys are what the projections and
/// selectors use.
pub mod tag_keys {
    pub const ISSUE_ID: &str = "issueId";
    pub const WORKFLOW_ID: &str = "workflowId";
    pub const REPO_ID: &str = "repoId";
    pub const PROJECT_ID: &str = "projectId";
    pub const PROVIDER_INSTANCE_ID: &str = "providerInstanceId";
    pub const DOCUMENT_ID: &str = "documentId";
    pub const APPROVAL_ID: &str = "approvalId";
    pub const DEVICE_ID: &str = "deviceId";
}

/// A validated `AGGREGATE.ACTION.STATUS` event type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct EventType(String);

impl EventType {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let segments: Vec<&str> = raw.split('.').collect();
        let valid = segments.len() == 3
            && segments.iter().all(|s| {
                !s.is_empty()
                    && s.len() <= MAX_SEGMENT_LEN
                    && s.as_bytes()[0].is_ascii_uppercase()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            });
        if valid {
            Ok(EventType(raw.to_owned()))
        } else {
            Err(CoreError::InvalidEventType(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn segment(&self, idx: usize) -> &str {
        // Invariant: parse() guarantees exactly three segments.
        self.0.split('.').nth(idx).unwrap_or_default()
    }

    /// The `AGGREGATE` segment, e.g. `WORKFLOW`.
    pub fn aggregate(&self) -> &str {
        self.segment(0)
    }

    /// The `ACTION` segment, e.g. `START`.
    pub fn action(&self) -> &str {
        self.segment(1)
    }

    /// The `STATUS` segment, e.g. `COMPLETED`.
    pub fn status(&self) -> &str {
        self.segment(2)
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for EventType {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        EventType::parse(s)
    }
}

impl<'de> Deserialize<'de> for EventType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        EventType::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// An indexed `(key, value)` pair attached to an event.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Tag {
    pub key: String,
    pub value: String,
}

impl Tag {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Result<Self, CoreError> {
        let tag = Tag {
            key: key.into(),
            value: value.into(),
        };
        tag.validate()?;
        Ok(tag)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        let key_ok = !self.key.is_empty()
            && self.key.len() <= MAX_TAG_KEY_LEN
            && self.key.as_bytes()[0].is_ascii_alphabetic()
            && self
                .key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !key_ok {
            return Err(CoreError::InvalidTag(format!(
                "key `{}` must be 1-{MAX_TAG_KEY_LEN} ASCII alphanumerics starting with a letter",
                self.key
            )));
        }
        if self.value.is_empty() || self.value.len() > MAX_TAG_VALUE_LEN {
            return Err(CoreError::InvalidTag(format!(
                "value for `{}` must be 1-{MAX_TAG_VALUE_LEN} bytes",
                self.key
            )));
        }
        if self.value.chars().any(char::is_control) {
            return Err(CoreError::InvalidTag(format!(
                "value for `{}` contains control characters",
                self.key
            )));
        }
        Ok(())
    }
}

fn default_schema_version() -> u32 {
    1
}

/// An event proposed by a command, before the writer assigns identity and sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    #[serde(rename = "type")]
    pub event_type: EventType,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub tags: Vec<Tag>,
    /// Groups the events of one logical operation; defaults to the command's correlation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<Uuid>,
    /// Explicit causal parent event ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<Uuid>,
}

impl NewEvent {
    pub fn new(event_type: EventType, payload: serde_json::Value) -> Self {
        NewEvent {
            event_type,
            schema_version: 1,
            payload,
            tags: Vec::new(),
            correlation_id: None,
            causation_id: None,
        }
    }

    pub fn with_tag(mut self, key: &str, value: &str) -> Result<Self, CoreError> {
        self.tags.push(Tag::new(key, value)?);
        Ok(self)
    }

    /// Validates bounds and normalizes tags (sorted, de-duplicated) before append.
    pub fn validate(&mut self) -> Result<(), CoreError> {
        if self.schema_version == 0 {
            return Err(CoreError::InvalidEvent(
                "schema_version must be >= 1".into(),
            ));
        }
        if !self.payload.is_object() && !self.payload.is_null() {
            return Err(CoreError::InvalidEvent(
                "payload must be a JSON object".into(),
            ));
        }
        let size = serde_json::to_vec(&self.payload)?.len();
        if size > MAX_EVENT_PAYLOAD_BYTES {
            return Err(CoreError::PayloadTooLarge {
                size,
                limit: MAX_EVENT_PAYLOAD_BYTES,
            });
        }
        for tag in &self.tags {
            tag.validate()?;
        }
        if self.tags.len() > MAX_TAGS_PER_EVENT
            && self.tags.iter().collect::<BTreeSet<_>>().len() > MAX_TAGS_PER_EVENT
        {
            return Err(CoreError::InvalidEvent(format!(
                "at most {MAX_TAGS_PER_EVENT} tags per event"
            )));
        }
        self.tags.sort_unstable();
        self.tags.dedup();
        Ok(())
    }
}

/// A committed, immutable event as read back from the store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredEvent {
    pub seq: Seq,
    pub event_id: Uuid,
    #[serde(rename = "type")]
    pub event_type: EventType,
    pub schema_version: u32,
    pub recorded_at: String,
    pub correlation_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<Uuid>,
    pub payload: serde_json::Value,
    pub tags: Vec<Tag>,
}

impl StoredEvent {
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.value.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_type_grammar() {
        let t = EventType::parse("DOCUMENT.VALIDATE.FAILED").unwrap();
        assert_eq!(
            (t.aggregate(), t.action(), t.status()),
            ("DOCUMENT", "VALIDATE", "FAILED")
        );
        for bad in [
            "",
            "DOCUMENT",
            "DOCUMENT.VALIDATE",
            "DOCUMENT.VALIDATE.FAILED.EXTRA",
            "document.validate.failed",
            "DOCUMENT..FAILED",
            "1DOC.VALIDATE.FAILED",
            "DOC-UMENT.VALIDATE.FAILED",
        ] {
            assert!(EventType::parse(bad).is_err(), "{bad} should be rejected");
        }
        assert!(serde_json::from_value::<EventType>(json!("bad")).is_err());
    }

    #[test]
    fn tag_validation() {
        assert!(Tag::new("workflowId", "wf-1").is_ok());
        assert!(Tag::new("", "x").is_err());
        assert!(Tag::new("1abc", "x").is_err());
        assert!(Tag::new("k", "").is_err());
        assert!(Tag::new("k", "a\nb").is_err());
        assert!(Tag::new("k", "x".repeat(257)).is_err());
    }

    #[test]
    fn new_event_normalizes_tags_and_bounds_payload() {
        let mut e = NewEvent::new(
            EventType::parse("WORKFLOW.START.COMPLETED").unwrap(),
            json!({"workflow_id": "wf"}),
        )
        .with_tag("workflowId", "wf")
        .unwrap()
        .with_tag("repoId", "r")
        .unwrap()
        .with_tag("workflowId", "wf")
        .unwrap();
        e.validate().unwrap();
        assert_eq!(e.tags.len(), 2);
        assert_eq!(e.tags[0].key, "repoId");

        let mut big = NewEvent::new(
            EventType::parse("LOG.WRITE.COMPLETED").unwrap(),
            json!({"blob": "x".repeat(MAX_EVENT_PAYLOAD_BYTES)}),
        );
        assert!(matches!(
            big.validate(),
            Err(CoreError::PayloadTooLarge { .. })
        ));

        let mut not_object = NewEvent::new(
            EventType::parse("LOG.WRITE.COMPLETED").unwrap(),
            json!([1, 2]),
        );
        assert!(not_object.validate().is_err());
    }

    #[test]
    fn tag_limit_error_preserves_original_tags() {
        let mut event = NewEvent::new(
            EventType::parse("WORKFLOW.START.COMPLETED").unwrap(),
            json!({}),
        );
        event.tags = (0..=MAX_TAGS_PER_EVENT)
            .rev()
            .map(|i| Tag::new("scope", i.to_string()).unwrap())
            .collect();
        let original_tags = event.tags.clone();

        for _ in 0..2 {
            assert!(matches!(event.validate(), Err(CoreError::InvalidEvent(_))));
            assert_eq!(event.tags, original_tags);
        }

        event.tags.pop();
        event.tags.push(event.tags[0].clone());
        event.validate().unwrap();
        assert_eq!(event.tags.len(), MAX_TAGS_PER_EVENT);
    }
}
