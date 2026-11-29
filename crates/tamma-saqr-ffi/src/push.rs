#![deny(unsafe_code)]
//! Content-free push (UX §7, D7-3 AC8): the APNs/FCM data payload is exactly `{ "wakeCode" }`.
//! Any other field — even alongside a valid code — means content leaked into the push channel
//! and the payload is refused (`PUSH.NOT_CONTENT_FREE`); nothing from it may be displayed.

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

use crate::error::{codes, FfiResult, SaqrFfiError};

/// Upper bound on a raw push data payload.
pub const WAKE_PAYLOAD_MAX_BYTES: u32 = 1024;

/// A validated, content-free wake.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrWakePayload {
    pub wake_code: String,
}

/// Every key/value pair in document order (duplicates preserved so they can be refused).
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Entries;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    out.push((k, v));
                }
                Ok(Entries(out))
            }
        }
        d.deserialize_map(V)
    }
}

fn is_wake_code(s: &str) -> bool {
    (8..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn malformed() -> SaqrFfiError {
    SaqrFfiError::new(codes::PUSH_MALFORMED, "push payload is not a wake")
}

/// Validates a raw push data payload (JSON text).
#[uniffi::export]
pub fn validate_wake_payload(raw_json: String) -> FfiResult<SaqrWakePayload> {
    if raw_json.len() > WAKE_PAYLOAD_MAX_BYTES as usize {
        return Err(malformed());
    }
    let Entries(entries) = serde_json::from_str(&raw_json).map_err(|_| malformed())?;
    let has_code = entries.iter().any(|(k, _)| k == "wakeCode");
    if entries.len() != 1 {
        return Err(if has_code {
            SaqrFfiError::new(
                codes::PUSH_NOT_CONTENT_FREE,
                "push payload carries more than a wake code",
            )
        } else {
            malformed()
        });
    }
    match entries.into_iter().next() {
        Some((k, Value::String(code))) if k == "wakeCode" && is_wake_code(&code) => {
            Ok(SaqrWakePayload { wake_code: code })
        }
        _ => Err(malformed()),
    }
}
