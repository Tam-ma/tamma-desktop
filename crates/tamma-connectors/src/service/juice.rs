//! `connector.juice.*`: the person's Juice sign-in. These methods only connect, disconnect and
//! report; design work goes through the governed designer tools.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::{parse, Connectors};
use crate::error::{codes, ConnectorError, Result};
use crate::juice::{Juice, JuiceStatus, SignInError};

/// No parameters: only an object (or nothing) is accepted.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

fn sign_in_error(error: SignInError) -> ConnectorError {
    let code = match error {
        SignInError::InvalidKey => ErrorCode::InvalidParams,
        _ => ErrorCode::Internal,
    };
    ConnectorError::coded(code, codes::JUICE_SIGN_IN, error.message())
        .with_detail(json!({"reason": error.as_str()}))
}

fn status_value(status: &JuiceStatus) -> Value {
    json!({
        "connected": status.connected,
        "method": status.method,
        "sign_in": status.sign_in,
        "sign_in_error": status.sign_in_error.map(SignInError::as_str),
        "sign_in_message": status.sign_in_error.map(SignInError::message),
        "store_available": status.store_available,
    })
}

impl Connectors {
    /// The Juice connector runtime.
    pub fn juice(&self) -> &Arc<Juice> {
        &self.juice
    }

    pub(super) fn juice_status(&self, raw: Value) -> Result<Value> {
        parse::<NoParams>(raw)?;
        Ok(status_value(&self.juice.status()))
    }

    pub(super) fn juice_sign_in_start(&self, raw: Value) -> Result<Value> {
        parse::<NoParams>(raw)?;
        let url = self.juice.sign_in_start().map_err(sign_in_error)?;
        Ok(json!({"authorize_url": url, "status": status_value(&self.juice.status())}))
    }

    pub(super) fn juice_sign_in_cancel(&self, raw: Value) -> Result<Value> {
        parse::<NoParams>(raw)?;
        Ok(status_value(&self.juice.sign_in_cancel()))
    }

    pub(super) fn juice_key_set(&self, raw: Value) -> Result<Value> {
        // Read by hand: a parse error must never repeat what was sent, which may be the key.
        let key = raw
            .as_object()
            .filter(|map| map.len() == 1)
            .and_then(|map| map.get("key"))
            .and_then(Value::as_str)
            .ok_or_else(|| ConnectorError::invalid("invalid params: expected {\"key\": string}"))?;
        let status = self.juice.set_api_key(key).map_err(sign_in_error)?;
        Ok(status_value(&status))
    }

    pub(super) fn juice_sign_out(&self, raw: Value) -> Result<Value> {
        parse::<NoParams>(raw)?;
        let status = self.juice.sign_out().map_err(sign_in_error)?;
        Ok(status_value(&status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sign_in_error_is_a_coded_rpc_error_with_its_reason() {
        for error in SignInError::ALL {
            let rpc = sign_in_error(error);
            assert_eq!(rpc.stable_code(), Some(codes::JUICE_SIGN_IN));
            assert_eq!(rpc.data.as_ref().unwrap()["reason"], error.as_str());
            assert_eq!(rpc.message, error.message());
            let expected = if error == SignInError::InvalidKey {
                ErrorCode::InvalidParams
            } else {
                ErrorCode::Internal
            };
            assert_eq!(rpc.code, expected, "{error:?}");
        }
    }

    #[test]
    fn a_status_never_carries_more_than_its_fixed_fields() {
        let status = JuiceStatus {
            connected: true,
            method: Some("oauth"),
            sign_in: "failed",
            sign_in_error: Some(SignInError::Denied),
            store_available: true,
        };
        assert_eq!(
            status_value(&status),
            json!({
                "connected": true,
                "method": "oauth",
                "sign_in": "failed",
                "sign_in_error": "denied",
                "sign_in_message": SignInError::Denied.message(),
                "store_available": true,
            })
        );
    }
}
