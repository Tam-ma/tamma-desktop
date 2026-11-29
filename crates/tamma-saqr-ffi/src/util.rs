#![deny(unsafe_code)]
//! Boundary conversions: caller-owned byte buffers → fixed-size, zeroizing arrays.

use serde_json::Value;
use zeroize::Zeroizing;

use crate::error::{codes, FfiResult, SaqrFfiError};

/// Copies a 32-byte buffer into a zeroizing array and wipes the source buffer.
pub(crate) fn take_array32(
    mut bytes: Vec<u8>,
    what: &'static str,
) -> FfiResult<Zeroizing<[u8; 32]>> {
    let out = <[u8; 32]>::try_from(bytes.as_slice())
        .map(Zeroizing::new)
        .map_err(|_| SaqrFfiError::new(codes::KEY_LENGTH, what));
    zeroize::Zeroize::zeroize(&mut bytes);
    out
}

/// A public 32-byte value (no wiping needed).
pub(crate) fn public32(bytes: &[u8], what: &'static str) -> FfiResult<[u8; 32]> {
    <[u8; 32]>::try_from(bytes).map_err(|_| SaqrFfiError::new(codes::KEY_LENGTH, what))
}

/// Parses caller JSON (`null` when empty).
pub(crate) fn parse_json(raw: &str) -> FfiResult<Value> {
    if raw.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(raw)
        .map_err(|_| SaqrFfiError::new(codes::INVALID_JSON, "params are not valid JSON"))
}
