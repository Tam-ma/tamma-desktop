//! Host and device key material.
//!
//! The host identity is an Ed25519 signing key (bundle signatures, relay DPoP) plus an X25519
//! static Noise key. The phone pins both through the QR fingerprints and then fetches the
//! **authenticated host key bundle**: the raw public keys signed by the host signing key, so a
//! substituted Noise key fails before any handshake starts.
//!
//! All secrets come from the OS CSPRNG (or a recovery bundle); `Debug` output is redacted.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::error::{codes, Result, SaqrError};
use crate::util::{b64url, b64url_array, fingerprint, is_handle, random_bytes, random_id};

const BUNDLE_CONTEXT: &[u8] = b"tamma-saqr/host-bundle/v1\0";
const ATTESTATION_CONTEXT: &[u8] = b"tamma-saqr/account-attestation/v1\0";
const ATTESTATION_MAX_FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;

/// Cryptographically signed proof that a desktop peer (`device_id`, `remote_host_id`, `jkt`)
/// belongs to `account_subject`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountAttestation {
    pub account_subject: String,
    pub device_id: String,
    pub remote_host_id: String,
    pub jkt: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub signature: String,
}

fn attestation_message(
    account_subject: &str,
    device_id: &str,
    remote_host_id: &str,
    jkt: &str,
    issued_at_ms: u64,
    expires_at_ms: u64,
) -> Vec<u8> {
    let mut m = Vec::with_capacity(
        ATTESTATION_CONTEXT.len()
            + account_subject.len()
            + device_id.len()
            + remote_host_id.len()
            + jkt.len()
            + 24,
    );
    m.extend_from_slice(ATTESTATION_CONTEXT);
    for field in [account_subject, device_id, remote_host_id, jkt] {
        m.extend_from_slice(&u16::try_from(field.len()).unwrap_or(u16::MAX).to_be_bytes());
        m.extend_from_slice(field.as_bytes());
    }
    m.extend_from_slice(&issued_at_ms.to_be_bytes());
    m.extend_from_slice(&expires_at_ms.to_be_bytes());
    m
}

impl AccountAttestation {
    /// Signs a same-account desktop peer attestation using `issuer`.
    pub fn sign(
        issuer: &SigningKey,
        account_subject: impl Into<String>,
        device_id: impl Into<String>,
        remote_host_id: impl Into<String>,
        jkt: impl Into<String>,
        issued_at_ms: u64,
        expires_at_ms: u64,
    ) -> Self {
        let account_subject = account_subject.into();
        let device_id = device_id.into();
        let remote_host_id = remote_host_id.into();
        let jkt = jkt.into();
        let msg = attestation_message(
            &account_subject,
            &device_id,
            &remote_host_id,
            &jkt,
            issued_at_ms,
            expires_at_ms,
        );
        let sig = issuer.sign(&msg);
        AccountAttestation {
            account_subject,
            device_id,
            remote_host_id,
            jkt,
            issued_at_ms,
            expires_at_ms,
            signature: b64url(&sig.to_bytes()),
        }
    }

    /// Verifies the Ed25519 signature, validity window, and device/key/host bindings.
    pub fn verify(
        &self,
        verifier: &VerifyingKey,
        expected_device_id: &str,
        expected_remote_host_id: &str,
        expected_jkt: &str,
        now_ms: u64,
    ) -> Result<&str> {
        let bad = || {
            SaqrError::forbidden(
                codes::PEER_OWNER_MISMATCH,
                "account attestation failed verification",
            )
        };
        if !is_handle(&self.account_subject, 8, 128)
            || self.device_id != expected_device_id
            || self.remote_host_id != expected_remote_host_id
            || self.jkt != expected_jkt
            || self.issued_at_ms > now_ms.saturating_add(ATTESTATION_MAX_FUTURE_SKEW_MS)
            || self.expires_at_ms <= now_ms
            || self.expires_at_ms <= self.issued_at_ms
        {
            return Err(bad());
        }
        let sig: [u8; 64] = b64url_array(&self.signature).ok_or_else(bad)?;
        let msg = attestation_message(
            &self.account_subject,
            &self.device_id,
            &self.remote_host_id,
            &self.jkt,
            self.issued_at_ms,
            self.expires_at_ms,
        );
        verifier
            .verify_strict(&msg, &Signature::from_bytes(&sig))
            .map_err(|_| bad())?;
        Ok(&self.account_subject)
    }
}

/// The host's long-lived identity.
pub struct HostIdentity {
    host_id: String,
    signing: SigningKey,
    noise: StaticSecret,
}

impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostIdentity")
            .field("host_id", &self.host_id)
            .field("signing_fingerprint", &self.signing_fingerprint())
            .field("noise_fingerprint", &self.noise_fingerprint())
            .finish_non_exhaustive()
    }
}

impl HostIdentity {
    /// A fresh identity from the OS CSPRNG.
    pub fn generate() -> Self {
        let seed = Zeroizing::new(random_bytes::<32>());
        let noise = Zeroizing::new(random_bytes::<32>());
        HostIdentity {
            host_id: random_id::<18>(),
            signing: SigningKey::from_bytes(&seed),
            noise: StaticSecret::from(*noise),
        }
    }

    /// Rebuilds an identity from caller-held secret material (unwrapped storage, recovery).
    pub fn from_secrets(host_id: &str, signing_seed: &[u8; 32], noise_secret: &[u8; 32]) -> Self {
        HostIdentity {
            host_id: host_id.to_owned(),
            signing: SigningKey::from_bytes(signing_seed),
            noise: StaticSecret::from(*noise_secret),
        }
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing
    }

    pub fn noise_secret(&self) -> &StaticSecret {
        &self.noise
    }

    pub fn signing_public(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    pub fn noise_public(&self) -> [u8; 32] {
        PublicKey::from(&self.noise).to_bytes()
    }

    pub fn signing_fingerprint(&self) -> String {
        fingerprint(&self.signing_public())
    }

    pub fn noise_fingerprint(&self) -> String {
        fingerprint(&self.noise_public())
    }

    /// Secret material for wrapping at rest or exporting into a recovery bundle.
    pub(crate) fn secret_parts(&self) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
        (
            Zeroizing::new(self.signing.to_bytes()),
            Zeroizing::new(self.noise.to_bytes()),
        )
    }

    /// The signed public key bundle served to pairing phones.
    pub fn bundle(&self) -> HostKeyBundle {
        let signing_public = self.signing_public();
        let noise_public = self.noise_public();
        let sig = self.signing.sign(&bundle_message(
            &self.host_id,
            &signing_public,
            &noise_public,
        ));
        HostKeyBundle {
            v: 1,
            host_id: self.host_id.clone(),
            signing_key: b64url(&signing_public),
            noise_key: b64url(&noise_public),
            signature: b64url(&sig.to_bytes()),
        }
    }

    /// Signs arbitrary context-separated bytes (registry snapshots).
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }
}

fn bundle_message(host_id: &str, signing: &[u8; 32], noise: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(BUNDLE_CONTEXT.len() + host_id.len() + 66);
    m.extend_from_slice(BUNDLE_CONTEXT);
    m.extend_from_slice(
        &u16::try_from(host_id.len())
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    m.extend_from_slice(host_id.as_bytes());
    m.extend_from_slice(signing);
    m.extend_from_slice(noise);
    m
}

/// The authenticated host key bundle (public data only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostKeyBundle {
    pub v: u8,
    pub host_id: String,
    pub signing_key: String,
    pub noise_key: String,
    pub signature: String,
}

/// Public keys from a verified bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedHostKeys {
    pub signing: [u8; 32],
    pub noise: [u8; 32],
}

impl HostKeyBundle {
    /// Verifies the bundle against the QR-pinned host id and fingerprints and its own signature.
    pub fn verify(
        &self,
        host_id: &str,
        signing_fingerprint: &str,
        noise_fingerprint: &str,
    ) -> Result<VerifiedHostKeys> {
        let bad = || {
            SaqrError::unauthenticated(codes::BUNDLE_INVALID, "host key bundle failed verification")
        };
        if self.v != 1 || self.host_id != host_id {
            return Err(bad());
        }
        let signing: [u8; 32] = b64url_array(&self.signing_key).ok_or_else(bad)?;
        let noise: [u8; 32] = b64url_array(&self.noise_key).ok_or_else(bad)?;
        if fingerprint(&signing) != signing_fingerprint || fingerprint(&noise) != noise_fingerprint
        {
            return Err(bad());
        }
        let sig: [u8; 64] = b64url_array(&self.signature).ok_or_else(bad)?;
        let vk = VerifyingKey::from_bytes(&signing).map_err(|_| bad())?;
        vk.verify(
            &bundle_message(host_id, &signing, &noise),
            &Signature::from_bytes(&sig),
        )
        .map_err(|_| bad())?;
        Ok(VerifiedHostKeys { signing, noise })
    }
}

/// A device's key pair set (phone side; also used by Rust remote clients and tests). On a
/// phone these live in the Secure Enclave / Android Keystore.
pub struct DeviceKeys {
    pub device_id: String,
    signing: SigningKey,
    noise: StaticSecret,
}

impl std::fmt::Debug for DeviceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceKeys")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl DeviceKeys {
    pub fn generate() -> Self {
        let seed = Zeroizing::new(random_bytes::<32>());
        let noise = Zeroizing::new(random_bytes::<32>());
        DeviceKeys {
            device_id: random_id::<16>(),
            signing: SigningKey::from_bytes(&seed),
            noise: StaticSecret::from(*noise),
        }
    }

    /// Deterministic keys from caller-supplied seeds (cross-language test vectors).
    pub fn from_seeds(device_id: &str, signing_seed: &[u8; 32], noise_secret: &[u8; 32]) -> Self {
        DeviceKeys {
            device_id: device_id.to_owned(),
            signing: SigningKey::from_bytes(signing_seed),
            noise: StaticSecret::from(*noise_secret),
        }
    }

    pub fn signing_key(&self) -> &SigningKey {
        &self.signing
    }

    pub fn noise_secret(&self) -> &StaticSecret {
        &self.noise
    }

    pub fn signing_public(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    pub fn noise_public(&self) -> [u8; 32] {
        PublicKey::from(&self.noise).to_bytes()
    }

    /// RFC 7638 thumbprint of the DPoP key.
    pub fn jkt(&self) -> String {
        crate::dpop::jwk_thumbprint(&self.signing_public())
    }

    pub fn noise_fingerprint(&self) -> String {
        fingerprint(&self.noise_public())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_verifies_and_detects_substitution() {
        let host = HostIdentity::generate();
        let bundle = host.bundle();
        let noise_matches = bundle
            .verify(
                host.host_id(),
                &host.signing_fingerprint(),
                &host.noise_fingerprint(),
            )
            .map(|k| k.noise == host.noise_public());
        assert_eq!(noise_matches, Ok(true));

        // Attacker swaps in their own Noise key (re-signing is impossible without the host key).
        let attacker = HostIdentity::generate();
        let mut forged = bundle.clone();
        forged.noise_key = b64url(&attacker.noise_public());
        let err = forged
            .verify(
                host.host_id(),
                &host.signing_fingerprint(),
                &host.noise_fingerprint(),
            )
            .map_err(|e| e.code);
        assert_eq!(err, Err(codes::BUNDLE_INVALID));

        // A bundle validly signed by another host fails the QR fingerprint pin.
        let other = attacker.bundle();
        let err = other
            .verify(
                host.host_id(),
                &host.signing_fingerprint(),
                &host.noise_fingerprint(),
            )
            .map_err(|e| e.code);
        assert_eq!(err, Err(codes::BUNDLE_INVALID));
    }

    #[test]
    fn debug_output_is_redacted() {
        let host = HostIdentity::generate();
        let (seed, _) = host.secret_parts();
        let shown = format!("{host:?}");
        assert!(!shown.contains(&b64url(seed.as_slice())));
        assert!(shown.contains("signing_fingerprint"));
    }
}
