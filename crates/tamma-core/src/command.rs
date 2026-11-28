//! Idempotent command identity and Dynamic Consistency Boundary selectors.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::CoreError;
use crate::event::{EventType, StoredEvent, Tag};
use crate::seq::Seq;

/// Client-generated, time-ordered command identifier. Must be a UUIDv7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct CommandId(Uuid);

impl CommandId {
    /// Generates a fresh UUIDv7 command id.
    pub fn generate() -> Self {
        CommandId(Uuid::now_v7())
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let uuid = Uuid::parse_str(raw).map_err(|_| CoreError::InvalidCommandId(raw.into()))?;
        Self::from_uuid(uuid)
    }

    pub fn from_uuid(uuid: Uuid) -> Result<Self, CoreError> {
        if uuid.get_version_num() == 7 {
            Ok(CommandId(uuid))
        } else {
            Err(CoreError::InvalidCommandId(uuid.to_string()))
        }
    }

    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'de> Deserialize<'de> for CommandId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        CommandId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// The authenticated principal a command is attributed to. Derived from transport credentials
/// (for example `local-uid:501`), never from request parameters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PrincipalId(String);

impl PrincipalId {
    pub fn new(raw: impl Into<String>) -> Result<Self, CoreError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > 128 || raw.chars().any(char::is_control) {
            return Err(CoreError::InvalidPrincipal(raw));
        }
        Ok(PrincipalId(raw))
    }

    /// The principal for a local OS account.
    pub fn local_user(uid: impl fmt::Display) -> Self {
        PrincipalId(format!("local-uid:{uid}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// SHA-256 over the canonical JSON encoding of a command's method and normalized params.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestDigest(String);

impl RequestDigest {
    /// Digest of `method` + canonical JSON `params` (object keys sorted recursively, no
    /// insignificant whitespace), so semantically equal requests always collide.
    pub fn compute(method: &str, params: &serde_json::Value) -> Self {
        let mut buf = Vec::with_capacity(256);
        buf.extend_from_slice(method.as_bytes());
        buf.push(0);
        write_canonical(params, &mut buf);
        RequestDigest(hex::encode(Sha256::digest(&buf)))
    }

    pub fn from_hex(raw: impl Into<String>) -> Self {
        RequestDigest(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Writes RFC 8785-style canonical JSON (sorted keys; serde_json number/string encoding).
pub fn write_canonical(value: &serde_json::Value, out: &mut Vec<u8>) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push(b'{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                // Serializing a &String cannot fail.
                out.extend_from_slice(serde_json::to_string(k).unwrap_or_default().as_bytes());
                out.push(b':');
                write_canonical(v, out);
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(v, out);
            }
            out.push(b']');
        }
        scalar => out.extend_from_slice(scalar.to_string().as_bytes()),
    }
}

/// One selector: an event matches when its type is in `types` (or `types` is empty) **and** it
/// carries **every** tag in `tags` (intersection).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<EventType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
}

impl EventFilter {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn tagged(key: &str, value: &str) -> Result<Self, CoreError> {
        Ok(EventFilter {
            types: Vec::new(),
            tags: vec![Tag::new(key, value)?],
        })
    }

    pub fn is_unfiltered(&self) -> bool {
        self.types.is_empty() && self.tags.is_empty()
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.types.len() > 64 || self.tags.len() > 16 {
            return Err(CoreError::InvalidEvent(
                "filter supports at most 64 types and 16 tags".into(),
            ));
        }
        self.tags.iter().try_for_each(Tag::validate)
    }

    /// In-memory evaluation, mirroring the SQL predicate used by the store.
    pub fn matches(&self, event: &StoredEvent) -> bool {
        (self.types.is_empty() || self.types.contains(&event.event_type))
            && self.tags.iter().all(|t| event.tags.contains(t))
    }
}

/// A DCB precondition: none of the `selectors` (a disjunction of [`EventFilter`]s) may match an
/// event committed after the command's observed head `after_seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boundary {
    pub selectors: Vec<EventFilter>,
    pub after_seq: Seq,
}

impl Boundary {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.selectors.is_empty() || self.selectors.len() > 16 {
            return Err(CoreError::InvalidEvent(
                "boundary needs 1-16 selector groups".into(),
            ));
        }
        self.selectors.iter().try_for_each(EventFilter::validate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_id_requires_v7() {
        let v7 = CommandId::generate();
        assert_eq!(CommandId::parse(&v7.to_string()).unwrap(), v7);
        let v4 = Uuid::new_v4().to_string();
        assert!(CommandId::parse(&v4).is_err());
        assert!(serde_json::from_value::<CommandId>(json!(v4)).is_err());
        assert!(CommandId::parse("nope").is_err());
    }

    #[test]
    fn digest_is_key_order_independent() {
        let a = RequestDigest::compute(
            "command.submit",
            &json!({"a": 1, "b": {"y": 2, "x": [1, "s"]}}),
        );
        let b = RequestDigest::compute(
            "command.submit",
            &json!({"b": {"x": [1, "s"], "y": 2}, "a": 1}),
        );
        let c = RequestDigest::compute(
            "command.submit",
            &json!({"a": 2, "b": {"x": [1, "s"], "y": 2}}),
        );
        let d = RequestDigest::compute(
            "other.method",
            &json!({"a": 1, "b": {"y": 2, "x": [1, "s"]}}),
        );
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.as_str().len(), 64);
    }

    #[test]
    fn principal_validation() {
        assert_eq!(PrincipalId::local_user(501).as_str(), "local-uid:501");
        assert!(PrincipalId::new("").is_err());
        assert!(PrincipalId::new("a\u{0}b").is_err());
    }
}
