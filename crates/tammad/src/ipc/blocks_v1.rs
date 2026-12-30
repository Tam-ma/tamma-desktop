//! Daemon IPC surface for `blocks.v1` status and gating.
//!
//! While `SUPPORTED_BLOCKS_V1_PIECE == 0`, `blocks_v1.start` always refuses with
//! `UNSUPPORTED_MESSAGE` so no `blocks.v1` flow can start prematurely.

use serde_json::{json, Value};

use tamma_core::ErrorCode;
use tamma_workflows::blocks_v1::{
    FORM_NAME, FORM_VERSION, SUPPORTED_BLOCKS_V1_PIECE, UNSUPPORTED_MESSAGE,
};

use super::rpc::RpcError;

const fn is_piece_enabled(piece: u32) -> bool {
    piece >= 1
}

pub fn handles(method: &str) -> bool {
    matches!(method, "blocks_v1.status" | "blocks_v1.start")
}

pub async fn dispatch(method: &str, _raw: Option<Value>) -> Result<Value, RpcError> {
    match method {
        "blocks_v1.status" => Ok(json!({
            "form": FORM_NAME,
            "form_version": FORM_VERSION,
            "supported_piece": SUPPORTED_BLOCKS_V1_PIECE,
            "enabled": is_piece_enabled(SUPPORTED_BLOCKS_V1_PIECE),
        })),
        "blocks_v1.start" => Err(RpcError::new(
            ErrorCode::InvalidRequest,
            UNSUPPORTED_MESSAGE,
        )),
        _ => Err(RpcError::new(
            ErrorCode::NotFound,
            "unknown blocks_v1 method",
        )),
    }
}
