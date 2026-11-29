//! RFC 9449 DPoP proofs: builder (phones, Rust clients, host→relay) and the host verifier.
//!
//! The builder emits exactly the bytes of `createDpopProof` in `@tamma/saqr-protocol`
//! (`typ` `dpop+jwt`, `alg` `EdDSA`, embedded public OKP JWK; payload `htm`, `htu`, `iat`,
//! `jti`, then optional `nonce` and `ath`). Ed25519 signatures are deterministic, so a proof
//! built from the same key and claims is identical in both languages (pinned by vectors).
//!
//! The verifier pins the JWK thumbprint to the approved device, checks `htm`, `htu`, `iat`,
//! `jti`, the server `nonce` and `ath` (here: the Noise channel binding), and records the `jti`
//! in a bounded replay cache that fails closed when full.

use std::collections::{HashMap, VecDeque};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::Serialize;
use serde_json::Value;

use crate::error::{codes, ErrorKind, Result, SaqrError};
use crate::util::{b64url, b64url_array, b64url_decode, sha256};

const MAX_PROOF_LEN: usize = 4096;

/// RFC 7638 thumbprint of an Ed25519 public key: `b64url(SHA-256({"crv","kty","x"}))`.
pub fn jwk_thumbprint(public_key: &[u8; 32]) -> String {
    let canonical = format!(
        "{{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"{}\"}}",
        b64url(public_key)
    );
    b64url(&sha256(canonical.as_bytes()))
}

/// `ath`: base64url SHA-256 of the bound value (an access token, or a channel binding).
pub fn ath_for(bound: &[u8]) -> String {
    b64url(&sha256(bound))
}

#[derive(Serialize)]
struct Jwk<'a> {
    kty: &'a str,
    crv: &'a str,
    x: String,
}

#[derive(Serialize)]
struct Header<'a> {
    typ: &'a str,
    alg: &'a str,
    jwk: Jwk<'a>,
}

#[derive(Serialize)]
struct Payload<'a> {
    htm: String,
    htu: &'a str,
    iat: u64,
    jti: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ath: Option<&'a str>,
}

/// Claims for one proof.
#[derive(Debug, Clone, Copy)]
pub struct ProofClaims<'a> {
    pub htm: &'a str,
    pub htu: &'a str,
    pub now_ms: u64,
    /// Unique per proof.
    pub jti: &'a str,
    pub nonce: Option<&'a str>,
    pub ath: Option<&'a str>,
}

/// Builds a compact-JWS DPoP proof signed with `key`.
pub fn build_proof(key: &SigningKey, claims: &ProofClaims<'_>) -> String {
    let header = Header {
        typ: "dpop+jwt",
        alg: "EdDSA",
        jwk: Jwk {
            kty: "OKP",
            crv: "Ed25519",
            x: b64url(&key.verifying_key().to_bytes()),
        },
    };
    let payload = Payload {
        htm: claims.htm.to_ascii_uppercase(),
        htu: claims.htu,
        iat: claims.now_ms / 1000,
        jti: claims.jti,
        nonce: claims.nonce,
        ath: claims.ath,
    };
    let h = serde_json::to_vec(&header).unwrap_or_default();
    let p = serde_json::to_vec(&payload).unwrap_or_default();
    let signing_input = format!("{}.{}", b64url(&h), b64url(&p));
    let sig = key.sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64url(&sig.to_bytes()))
}

/// `htu` comparison ignores query/fragment, lowercases scheme and authority and treats
/// `ws(s)` as `http(s)` (same rule as the relay's edge check).
pub fn normalize_htu(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "https" | "wss" => "https",
        "http" | "ws" => "http",
        _ => return None,
    };
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let rest = &rest[..end];
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!(
        "{scheme}://{}{path}",
        authority.to_ascii_lowercase()
    ))
}

/// What the verifier requires of a proof.
#[derive(Debug, Clone, Copy)]
pub struct VerifyOptions<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub now_ms: u64,
    pub max_age_ms: u64,
    pub max_future_skew_ms: u64,
    /// The approved device's pinned thumbprint (`None` only during provisional pairing, where
    /// the caller pins the key from the encrypted pairing request instead).
    pub expected_jkt: Option<&'a str>,
    pub expected_nonce: Option<&'a str>,
    pub expected_ath: Option<&'a str>,
}

/// A verified proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProof {
    pub jkt: String,
    pub public_key: [u8; 32],
    pub jti: String,
    pub iat_ms: u64,
}

fn err(code: &'static str, message: &'static str) -> SaqrError {
    SaqrError::unauthenticated(code, message)
}

fn json_segment(segment: &str) -> Option<serde_json::Map<String, Value>> {
    let bytes = b64url_decode(segment)?;
    match serde_json::from_slice::<Value>(&bytes).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Verifies signature and claims (replay is checked separately by [`ReplayCache`]).
pub fn verify_proof(proof: &str, opts: &VerifyOptions<'_>) -> Result<VerifiedProof> {
    let malformed = || err(codes::DPOP_MALFORMED, "the DPoP proof is malformed");
    if proof.is_empty() || proof.len() > MAX_PROOF_LEN {
        return Err(malformed());
    }
    let mut parts = proof.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(malformed());
    };
    let header = json_segment(h).ok_or_else(malformed)?;
    let payload = json_segment(p).ok_or_else(malformed)?;
    let sig: [u8; 64] = b64url_array(s).ok_or_else(malformed)?;

    if header.get("typ").and_then(Value::as_str) != Some("dpop+jwt") {
        return Err(malformed());
    }
    match header.get("alg").and_then(Value::as_str) {
        Some("EdDSA" | "Ed25519") => {}
        _ => {
            return Err(err(
                codes::DPOP_UNSUPPORTED_ALG,
                "only EdDSA (Ed25519) DPoP proofs are accepted by the host",
            ))
        }
    }
    let bad_jwk = || {
        err(
            codes::DPOP_BAD_JWK,
            "the DPoP proof carries an invalid public key",
        )
    };
    let jwk = header
        .get("jwk")
        .and_then(Value::as_object)
        .ok_or_else(bad_jwk)?;
    if jwk.contains_key("d")
        || jwk.get("kty").and_then(Value::as_str) != Some("OKP")
        || jwk.get("crv").and_then(Value::as_str) != Some("Ed25519")
    {
        return Err(bad_jwk());
    }
    let public_key: [u8; 32] = jwk
        .get("x")
        .and_then(Value::as_str)
        .and_then(b64url_array)
        .ok_or_else(bad_jwk)?;
    let vk = VerifyingKey::from_bytes(&public_key).map_err(|_| bad_jwk())?;
    let jkt = jwk_thumbprint(&public_key);
    if let Some(expected) = opts.expected_jkt {
        if !bool::from(subtle::ConstantTimeEq::ct_eq(
            expected.as_bytes(),
            jkt.as_bytes(),
        )) {
            return Err(err(
                codes::DPOP_KEY_MISMATCH,
                "the DPoP key is not the approved device key",
            ));
        }
    }
    let signing_input = &proof[..h.len() + 1 + p.len()];
    vk.verify(signing_input.as_bytes(), &Signature::from_bytes(&sig))
        .map_err(|_| err(codes::DPOP_BAD_SIGNATURE, "the DPoP signature is invalid"))?;

    if payload.get("htm").and_then(Value::as_str) != Some(&opts.method.to_ascii_uppercase()) {
        return Err(err(
            codes::DPOP_HTM,
            "the DPoP proof is bound to another method",
        ));
    }
    let expected_htu = normalize_htu(opts.url);
    let htu = payload
        .get("htu")
        .and_then(Value::as_str)
        .and_then(normalize_htu);
    if expected_htu.is_none() || htu != expected_htu {
        return Err(err(
            codes::DPOP_HTU,
            "the DPoP proof is bound to another URL",
        ));
    }
    let iat_s = payload
        .get("iat")
        .and_then(Value::as_u64)
        .ok_or_else(|| err(codes::DPOP_STALE, "the DPoP proof has no valid iat"))?;
    let iat_ms = iat_s.saturating_mul(1000);
    // `iat` has one-second resolution: allow the sub-second truncation in the age check.
    if opts.now_ms.saturating_sub(iat_ms) > opts.max_age_ms + 999
        || iat_ms.saturating_sub(opts.now_ms) > opts.max_future_skew_ms
    {
        return Err(err(
            codes::DPOP_STALE,
            "the DPoP proof is stale or from the future",
        ));
    }
    let jti = payload
        .get("jti")
        .and_then(Value::as_str)
        .filter(|j| (8..=128).contains(&j.len()))
        .ok_or_else(|| err(codes::DPOP_BAD_JTI, "the DPoP proof has no valid jti"))?;
    if let Some(expected) = opts.expected_nonce {
        if payload.get("nonce").and_then(Value::as_str) != Some(expected) {
            return Err(err(
                codes::DPOP_NONCE,
                "the DPoP proof does not carry the current nonce",
            ));
        }
    }
    if let Some(expected) = opts.expected_ath {
        if payload.get("ath").and_then(Value::as_str) != Some(expected) {
            return Err(err(
                codes::DPOP_ATH,
                "the DPoP proof is not bound to this channel",
            ));
        }
    }
    Ok(VerifiedProof {
        jkt,
        public_key,
        jti: jti.to_owned(),
        iat_ms,
    })
}

/// Bounded in-memory `jti` replay cache keyed by thumbprint. Entries older than the proof
/// window are pruned (after a restart the `iat` window does the work); a key whose cache is
/// full of live entries fails closed rather than evicting a replayable `jti`.
#[derive(Debug)]
pub struct ReplayCache {
    window_ms: u64,
    max_per_key: usize,
    max_keys: usize,
    entries: HashMap<String, VecDeque<(String, u64)>>,
}

impl ReplayCache {
    pub fn new(window_ms: u64, max_per_key: usize, max_keys: usize) -> Self {
        ReplayCache {
            window_ms,
            max_per_key,
            max_keys,
            entries: HashMap::new(),
        }
    }

    fn prune(&mut self, now_ms: u64) {
        let horizon = now_ms.saturating_sub(self.window_ms + 1000);
        self.entries.retain(|_, q| {
            while q.front().is_some_and(|(_, seen)| *seen < horizon) {
                q.pop_front();
            }
            !q.is_empty()
        });
    }

    /// Records `jti` for `jkt`, refusing a repeat within the window.
    pub fn check_and_record(&mut self, jkt: &str, jti: &str, now_ms: u64) -> Result<()> {
        self.prune(now_ms);
        if !self.entries.contains_key(jkt) && self.entries.len() >= self.max_keys {
            return Err(SaqrError::new(
                ErrorKind::RateLimited,
                codes::DPOP_CACHE_FULL,
                "too many distinct DPoP keys in the replay window",
            ));
        }
        let q = self.entries.entry(jkt.to_owned()).or_default();
        if q.iter().any(|(seen, _)| seen == jti) {
            return Err(err(codes::DPOP_REPLAY, "the DPoP proof was already used"));
        }
        if q.len() >= self.max_per_key {
            return Err(SaqrError::new(
                ErrorKind::RateLimited,
                codes::DPOP_CACHE_FULL,
                "too many DPoP proofs for this key in the replay window",
            ));
        }
        q.push_back((jti.to_owned(), now_ms));
        Ok(())
    }

    /// Drops a revoked key's entries (its future proofs fail the registry pin anyway).
    pub fn forget(&mut self, jkt: &str) {
        self.entries.remove(jkt);
    }

    pub fn len(&self) -> usize {
        self.entries.values().map(VecDeque::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::DeviceKeys;

    const URL: &str = "https://saqr.tamma.invalid/v1/hosts/h/rpc";

    fn opts<'a>(jkt: &'a str, now_ms: u64) -> VerifyOptions<'a> {
        VerifyOptions {
            method: "POST",
            url: URL,
            now_ms,
            max_age_ms: 60_000,
            max_future_skew_ms: 5_000,
            expected_jkt: Some(jkt),
            expected_nonce: Some("nonce-1"),
            expected_ath: Some("ath-1"),
        }
    }

    fn proof(device: &DeviceKeys, now_ms: u64, jti: &str) -> String {
        build_proof(
            device.signing_key(),
            &ProofClaims {
                htm: "post",
                htu: URL,
                now_ms,
                jti,
                nonce: Some("nonce-1"),
                ath: Some("ath-1"),
            },
        )
    }

    #[test]
    fn valid_proof_verifies_with_pinned_thumbprint() {
        let d = DeviceKeys::generate();
        let now = 1_800_000_000_000;
        let jkt = d.jkt();
        let v = verify_proof(&proof(&d, now, "jti-00000001"), &opts(&jkt, now));
        assert_eq!(v.map(|p| p.jkt == jkt), Ok(true));
    }

    #[test]
    fn typed_failures() {
        let d = DeviceKeys::generate();
        let other = DeviceKeys::generate();
        let now = 1_800_000_000_000;
        let jkt = d.jkt();
        let p = proof(&d, now, "jti-00000001");
        let code = |r: Result<VerifiedProof>| r.map(|_| ()).map_err(|e| e.code);

        assert_eq!(
            code(verify_proof(&p, &opts(&other.jkt(), now))),
            Err(codes::DPOP_KEY_MISMATCH)
        );
        assert_eq!(
            code(verify_proof(&p, &opts(&jkt, now + 120_000))),
            Err(codes::DPOP_STALE)
        );
        let mut o = opts(&jkt, now);
        o.method = "GET";
        assert_eq!(code(verify_proof(&p, &o)), Err(codes::DPOP_HTM));
        let mut o = opts(&jkt, now);
        o.url = "https://saqr.tamma.invalid/v1/hosts/other/rpc";
        assert_eq!(code(verify_proof(&p, &o)), Err(codes::DPOP_HTU));
        let mut o = opts(&jkt, now);
        o.expected_nonce = Some("nonce-2");
        assert_eq!(code(verify_proof(&p, &o)), Err(codes::DPOP_NONCE));
        let mut o = opts(&jkt, now);
        o.expected_ath = Some("ath-2");
        assert_eq!(code(verify_proof(&p, &o)), Err(codes::DPOP_ATH));

        // Tampered payload → signature failure.
        let parts: Vec<&str> = p.split('.').collect();
        let forged_payload = b64url(br#"{"htm":"POST","htu":"https://saqr.tamma.invalid/v1/hosts/h/rpc","iat":1800000000,"jti":"jti-99999999","nonce":"nonce-1","ath":"ath-1"}"#);
        let forged = format!("{}.{}.{}", parts[0], forged_payload, parts[2]);
        assert_eq!(
            code(verify_proof(&forged, &opts(&jkt, now))),
            Err(codes::DPOP_BAD_SIGNATURE)
        );
        assert_eq!(
            code(verify_proof("a.b", &opts(&jkt, now))),
            Err(codes::DPOP_MALFORMED)
        );
    }

    #[test]
    fn replay_cache_rejects_repeats_and_fails_closed_when_full() {
        let mut cache = ReplayCache::new(60_000, 2, 8);
        let now = 1_000_000;
        assert!(cache.check_and_record("k", "jti-1", now).is_ok());
        assert_eq!(
            cache
                .check_and_record("k", "jti-1", now + 1)
                .map_err(|e| e.code),
            Err(codes::DPOP_REPLAY)
        );
        assert!(cache.check_and_record("k", "jti-2", now + 2).is_ok());
        assert_eq!(
            cache
                .check_and_record("k", "jti-3", now + 3)
                .map_err(|e| e.code),
            Err(codes::DPOP_CACHE_FULL)
        );
        // After the window the old entries prune and new proofs are accepted.
        assert!(cache.check_and_record("k", "jti-3", now + 62_000).is_ok());
        cache.forget("k");
        assert!(cache.is_empty());
    }

    #[test]
    fn htu_normalization_matches_the_relay_rule() {
        assert_eq!(
            normalize_htu("WSS://Relay.Example.invalid/v1/hosts/x/connect?role=device#f"),
            Some("https://relay.example.invalid/v1/hosts/x/connect".into())
        );
        assert_eq!(normalize_htu("ftp://x/y"), None);
        assert_eq!(
            normalize_htu("https://example.invalid"),
            Some("https://example.invalid/".into())
        );
    }
}
