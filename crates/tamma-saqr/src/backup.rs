//! D7-6 host identity recovery: Argon2id + XChaCha20-Poly1305 (MOBILE-REMOTE §3).
//!
//! ```text
//! container
//! offset  size  field
//! 0       4     magic "TSQB"
//! 4       1     container version (1)
//! 5       4     Argon2id memory (KiB, u32 BE)
//! 9       4     Argon2id passes (u32 BE)
//! 13      4     Argon2id lanes (u32 BE)
//! 17      16    salt (fresh random)
//! 33      24    nonce (fresh random)
//! 57      ...   XChaCha20-Poly1305(bundle JSON) ‖ tag      AAD = bytes [0, 57)
//! ```
//!
//! * Only user-selected host identity material (and, optionally, a host-signed approval
//!   registry) is exported, encrypted on-device. The passphrase, raw keys and live session
//!   keys are never uploaded, stored or logged.
//! * KDF parameters are versioned in the header and **capped before deriving** so a hostile
//!   container cannot demand unbounded memory or time.
//! * A wrong passphrase and a damaged container fail identically (`BACKUP.UNLOCK_FAILED`) — no
//!   oracle about which byte was wrong.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{codes, Result, SaqrError};
use crate::keys::HostIdentity;
use crate::util::{b64url, b64url_array, random_bytes};

pub const MAGIC: &[u8; 4] = b"TSQB";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 57;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
/// Minimum passphrase length (characters).
pub const MIN_PASSPHRASE_CHARS: usize = 10;
const REGISTRY_CONTEXT: &[u8] = b"tamma-saqr/registry/v1\0";

/// Argon2id parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KdfParams {
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl KdfParams {
    /// Evaluation starting point: 64 MiB, three passes, one lane.
    pub const DEFAULT: KdfParams = KdfParams {
        memory_kib: 64 * 1024,
        passes: 3,
        lanes: 1,
    };
    /// Floor (also the fastest parameters tests may use).
    pub const MIN: KdfParams = KdfParams {
        memory_kib: 8 * 1024,
        passes: 1,
        lanes: 1,
    };
    /// Cap for untrusted (container-supplied) parameters.
    pub const MAX: KdfParams = KdfParams {
        memory_kib: 256 * 1024,
        passes: 8,
        lanes: 4,
    };

    /// Rejects parameters outside `[MIN, MAX]` before any derivation runs.
    pub fn validate(&self) -> Result<()> {
        let within = |v: u32, lo: u32, hi: u32| (lo..=hi).contains(&v);
        if within(self.memory_kib, Self::MIN.memory_kib, Self::MAX.memory_kib)
            && within(self.passes, Self::MIN.passes, Self::MAX.passes)
            && within(self.lanes, Self::MIN.lanes, Self::MAX.lanes)
            && self.memory_kib >= 8 * self.lanes
        {
            Ok(())
        } else {
            Err(SaqrError::invalid(
                codes::BACKUP_PARAMS,
                "key-derivation parameters are outside the supported range",
            ))
        }
    }
}

fn derive(passphrase: &str, salt: &[u8], params: KdfParams) -> Result<Zeroizing<[u8; 32]>> {
    params.validate()?;
    let p =
        Params::new(params.memory_kib, params.passes, params.lanes, Some(32)).map_err(|_| {
            SaqrError::invalid(
                codes::BACKUP_PARAMS,
                "key-derivation parameters are invalid",
            )
        })?;
    let mut out = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, p)
        .hash_password_into(passphrase.as_bytes(), salt, out.as_mut_slice())
        .map_err(|_| SaqrError::internal("key derivation failed"))?;
    Ok(out)
}

/// Picks the strongest parameters (from [`KdfParams::DEFAULT`] downwards) whose derivation
/// stays within `budget_ms` on this device, never below [`KdfParams::MIN`].
pub fn calibrate(budget_ms: u64) -> KdfParams {
    let mut p = KdfParams::DEFAULT;
    loop {
        let started = std::time::Instant::now();
        let _ = derive("calibration-probe", &random_bytes::<SALT_LEN>(), p);
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if took <= budget_ms || p == KdfParams::MIN {
            return p;
        }
        if p.memory_kib / 2 >= KdfParams::MIN.memory_kib {
            p.memory_kib /= 2;
        } else if p.passes > KdfParams::MIN.passes {
            p.memory_kib = KdfParams::MIN.memory_kib;
            p.passes -= 1;
        } else {
            return KdfParams::MIN;
        }
    }
}

/// One device in a host-signed approval registry snapshot (public data only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistryDevice {
    pub device_id: String,
    pub label: String,
    pub platform: String,
    pub jkt: String,
    pub signing_public: String,
    pub noise_public: String,
    pub generation: u64,
}

/// A host-signed approval registry (restorable only after signature verification).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistrySnapshot {
    pub generation: u64,
    pub taken_at_ms: u64,
    pub devices: Vec<RegistryDevice>,
    pub signature: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RegistrySigned<'a> {
    generation: u64,
    taken_at_ms: u64,
    devices: &'a [RegistryDevice],
}

fn registry_message(
    host_id: &str,
    generation: u64,
    taken_at_ms: u64,
    devices: &[RegistryDevice],
) -> Vec<u8> {
    let body = serde_json::to_vec(&RegistrySigned {
        generation,
        taken_at_ms,
        devices,
    })
    .unwrap_or_default();
    let mut m = Vec::with_capacity(REGISTRY_CONTEXT.len() + host_id.len() + 1 + body.len());
    m.extend_from_slice(REGISTRY_CONTEXT);
    m.extend_from_slice(host_id.as_bytes());
    m.push(0);
    m.extend_from_slice(&body);
    m
}

impl RegistrySnapshot {
    /// Signs a snapshot with the host identity.
    pub fn sign(
        identity: &HostIdentity,
        generation: u64,
        taken_at_ms: u64,
        devices: Vec<RegistryDevice>,
    ) -> Self {
        let sig = identity.sign(&registry_message(
            identity.host_id(),
            generation,
            taken_at_ms,
            &devices,
        ));
        RegistrySnapshot {
            generation,
            taken_at_ms,
            devices,
            signature: b64url(&sig),
        }
    }

    /// Verifies the signature against the (restored) host signing key.
    pub fn verify(&self, identity: &HostIdentity) -> Result<()> {
        use ed25519_dalek::{Signature, Verifier};
        let bad = || {
            SaqrError::unauthenticated(
                codes::BACKUP_REGISTRY,
                "the approval registry signature is invalid",
            )
        };
        let sig: [u8; 64] = b64url_array(&self.signature).ok_or_else(bad)?;
        identity
            .signing_key()
            .verifying_key()
            .verify(
                &registry_message(
                    identity.host_id(),
                    self.generation,
                    self.taken_at_ms,
                    &self.devices,
                ),
                &Signature::from_bytes(&sig),
            )
            .map_err(|_| bad())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BundleWire {
    v: u8,
    host_id: String,
    signing_seed: String,
    noise_secret: String,
    created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registry: Option<RegistrySnapshot>,
}

impl Drop for BundleWire {
    fn drop(&mut self) {
        self.signing_seed.zeroize();
        self.noise_secret.zeroize();
    }
}

/// A decrypted recovery bundle.
#[derive(Debug)]
pub struct RecoveryBundle {
    pub identity: HostIdentity,
    pub created_at_ms: u64,
    pub registry: Option<RegistrySnapshot>,
}

fn check_passphrase(passphrase: &str) -> Result<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(SaqrError::invalid(
            codes::BACKUP_WEAK_PASSPHRASE,
            "recovery passphrases need at least 10 characters",
        ));
    }
    Ok(())
}

/// Encrypts the host identity (and optional registry) into a recovery container.
pub fn export(
    identity: &HostIdentity,
    registry: Option<RegistrySnapshot>,
    passphrase: &str,
    params: KdfParams,
    now_ms: u64,
) -> Result<Vec<u8>> {
    check_passphrase(passphrase)?;
    params.validate()?;
    let (seed, noise) = identity.secret_parts();
    let wire = BundleWire {
        v: 1,
        host_id: identity.host_id().to_owned(),
        signing_seed: b64url(seed.as_slice()),
        noise_secret: b64url(noise.as_slice()),
        created_at_ms: now_ms,
        registry,
    };
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&wire).map_err(|_| SaqrError::internal("bundle encoding failed"))?,
    );
    let salt = random_bytes::<SALT_LEN>();
    let nonce = random_bytes::<NONCE_LEN>();
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(MAGIC);
    header.push(VERSION);
    header.extend_from_slice(&params.memory_kib.to_be_bytes());
    header.extend_from_slice(&params.passes.to_be_bytes());
    header.extend_from_slice(&params.lanes.to_be_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&nonce);
    let wrapping = derive(passphrase, &salt, params)?;
    let ct = XChaCha20Poly1305::new(wrapping.as_slice().into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &header,
            },
        )
        .map_err(|_| SaqrError::internal("backup encryption failed"))?;
    let mut out = header;
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Reads the (unauthenticated) parameters from a container header, validated against the caps.
pub fn inspect(container: &[u8]) -> Result<KdfParams> {
    let malformed = || {
        SaqrError::invalid(
            codes::BACKUP_MALFORMED,
            "this is not a Tamma recovery backup",
        )
    };
    if container.len() < HEADER_LEN + 16 || &container[..4] != MAGIC || container[4] != VERSION {
        return Err(malformed());
    }
    let u32_at = |o: usize| {
        u32::from_be_bytes([
            container[o],
            container[o + 1],
            container[o + 2],
            container[o + 3],
        ])
    };
    let params = KdfParams {
        memory_kib: u32_at(5),
        passes: u32_at(9),
        lanes: u32_at(13),
    };
    params.validate()?;
    Ok(params)
}

/// Decrypts a recovery container.
pub fn open(container: &[u8], passphrase: &str) -> Result<RecoveryBundle> {
    let params = inspect(container)?; // caps checked before deriving
    let unlock =
        || SaqrError::unauthenticated(codes::BACKUP_UNLOCK, "wrong passphrase or damaged backup");
    let (header, ct) = container.split_at(HEADER_LEN);
    let wrapping = derive(passphrase, &header[17..33], params)?;
    let plaintext = Zeroizing::new(
        XChaCha20Poly1305::new(wrapping.as_slice().into())
            .decrypt(
                XNonce::from_slice(&header[33..57]),
                Payload {
                    msg: ct,
                    aad: header,
                },
            )
            .map_err(|_| unlock())?,
    );
    let wire: BundleWire = serde_json::from_slice(&plaintext).map_err(|_| unlock())?;
    if wire.v != 1 || !crate::util::is_handle(&wire.host_id, 16, 128) {
        return Err(unlock());
    }
    let seed = Zeroizing::new(b64url_array::<32>(&wire.signing_seed).ok_or_else(unlock)?);
    let noise = Zeroizing::new(b64url_array::<32>(&wire.noise_secret).ok_or_else(unlock)?);
    let identity = HostIdentity::from_secrets(&wire.host_id, &seed, &noise);
    Ok(RecoveryBundle {
        identity,
        created_at_ms: wire.created_at_ms,
        registry: wire.registry.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrase() -> String {
        // Test passphrases are generated, never literals.
        format!("pp-{}", crate::util::random_id::<12>())
    }

    #[test]
    fn round_trip_preserves_identity() {
        let host = HostIdentity::generate();
        let pass = phrase();
        let c = export(&host, None, &pass, KdfParams::MIN, 1).unwrap();
        let b = open(&c, &pass).unwrap();
        assert_eq!(b.identity.host_id(), host.host_id());
        assert_eq!(b.identity.signing_public(), host.signing_public());
        assert_eq!(b.identity.noise_public(), host.noise_public());
        assert_eq!(inspect(&c), Ok(KdfParams::MIN));
    }

    #[test]
    fn wrong_passphrase_and_tampering_fail_identically_without_oracle() {
        let host = HostIdentity::generate();
        let pass = phrase();
        let c = export(&host, None, &pass, KdfParams::MIN, 1).unwrap();
        assert_eq!(
            open(&c, &phrase()).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_UNLOCK)
        );
        let mut t = c.clone();
        let last = t.len() - 1;
        t[last] ^= 1;
        assert_eq!(
            open(&t, &pass).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_UNLOCK)
        );
        // Header (AAD) tamper: flipping a salt byte also fails the same way.
        let mut h = c.clone();
        h[20] ^= 1;
        assert_eq!(
            open(&h, &pass).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_UNLOCK)
        );
    }

    #[test]
    fn hostile_parameters_are_capped_before_deriving() {
        let host = HostIdentity::generate();
        let pass = phrase();
        let mut c = export(&host, None, &pass, KdfParams::MIN, 1).unwrap();
        c[5..9].copy_from_slice(&(4u32 * 1024 * 1024).to_be_bytes()); // 4 GiB
        assert_eq!(
            open(&c, &pass).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_PARAMS)
        );
        c[5..9].copy_from_slice(&KdfParams::MIN.memory_kib.to_be_bytes());
        c[9..13].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(
            open(&c, &pass).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_PARAMS)
        );
        assert_eq!(
            open(b"not a backup", &pass).map(|_| ()).map_err(|e| e.code),
            Err(codes::BACKUP_MALFORMED)
        );
        assert_eq!(
            export(&host, None, "short", KdfParams::MIN, 1)
                .map(|_| ())
                .map_err(|e| e.code),
            Err(codes::BACKUP_WEAK_PASSPHRASE)
        );
    }

    #[test]
    fn registry_signature_binds_to_the_host() {
        let host = HostIdentity::generate();
        let dev = RegistryDevice {
            device_id: "device_01".into(),
            label: "Phone".into(),
            platform: "ios".into(),
            jkt: "j".repeat(43),
            signing_public: "s".into(),
            noise_public: "n".into(),
            generation: 1,
        };
        let snap = RegistrySnapshot::sign(&host, 3, 10, vec![dev]);
        assert_eq!(snap.verify(&host), Ok(()));
        let mut forged = snap.clone();
        forged.devices[0].generation = 9;
        assert_eq!(
            forged.verify(&host).map_err(|e| e.code),
            Err(codes::BACKUP_REGISTRY)
        );
        assert_eq!(
            snap.verify(&HostIdentity::generate()).map_err(|e| e.code),
            Err(codes::BACKUP_REGISTRY)
        );
    }

    #[test]
    fn authenticated_unreadable_bundle_is_reported_as_an_unlock_failure() {
        let pass = phrase();
        let p = KdfParams::MIN;
        assert_eq!(
            derive(&pass, &random_bytes::<7>(), p).unwrap_err().message,
            "key derivation failed"
        );
        let mut container = export(&HostIdentity::generate(), None, &pass, p, 0).unwrap();
        container.truncate(HEADER_LEN);
        container[33..57].copy_from_slice(&random_bytes::<NONCE_LEN>());
        let key = derive(&pass, &container[17..33], p).unwrap();
        let ciphertext = XChaCha20Poly1305::new(key.as_slice().into())
            .encrypt(
                XNonce::from_slice(&container[33..57]),
                Payload {
                    aad: &container,
                    msg: b"invalid bundle",
                },
            )
            .unwrap();
        container.extend(ciphertext);
        assert_eq!(
            open(&container, &pass).err().unwrap().code,
            codes::BACKUP_UNLOCK
        );
    }

    #[test]
    fn calibration_respects_the_floor() {
        assert_eq!(calibrate(0), KdfParams::MIN);
    }
}
