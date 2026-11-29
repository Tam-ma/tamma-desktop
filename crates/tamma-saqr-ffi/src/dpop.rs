#![deny(unsafe_code)]
//! RFC 9449 DPoP proofs (EdDSA / Ed25519 compact JWS) signed with the device key.

use tamma_saqr::dpop::{ath_for, build_proof, jwk_thumbprint, ProofClaims};

use crate::error::FfiResult;
use crate::keys::SaqrDeviceKeys;
use crate::util::public32;

/// Claims for one proof.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrDpopClaims {
    pub htm: String,
    pub htu: String,
    pub now_ms: u64,
    /// Unique per proof.
    pub jti: String,
    pub nonce: Option<String>,
    pub ath: Option<String>,
}

/// Signs a DPoP proof with the device's Ed25519 key (deterministic for fixed claims).
#[uniffi::export]
pub fn build_dpop_proof(device: std::sync::Arc<SaqrDeviceKeys>, claims: SaqrDpopClaims) -> String {
    build_proof(
        device.inner.signing_key(),
        &ProofClaims {
            htm: &claims.htm,
            htu: &claims.htu,
            now_ms: claims.now_ms,
            jti: &claims.jti,
            nonce: claims.nonce.as_deref(),
            ath: claims.ath.as_deref(),
        },
    )
}

/// The `ath` claim (base64url SHA-256) for a bound value.
#[uniffi::export]
pub fn dpop_ath(bound: Vec<u8>) -> String {
    ath_for(&bound)
}

/// RFC 7638 thumbprint of an Ed25519 public key.
#[uniffi::export]
pub fn dpop_jwk_thumbprint(public_key: Vec<u8>) -> FfiResult<String> {
    Ok(jwk_thumbprint(&public32(
        &public_key,
        "Ed25519 public keys are 32 bytes",
    )?))
}

/// The in-channel `htu` for a host endpoint (`pair`, `session` or `rpc`).
#[uniffi::export]
pub fn saqr_htu(host_id: String, endpoint: String) -> String {
    tamma_saqr::client::htu(&host_id, &endpoint)
}
