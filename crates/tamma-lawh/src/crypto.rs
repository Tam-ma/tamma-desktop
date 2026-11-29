//! Per-tenant key derivation, MACs and authenticated encryption.
//!
//! Each tenant owns a random 32-byte seed, stored only wrapped (XChaCha20-Poly1305) under the
//! host root key with the tenant id and generation bound as associated data. HKDF-SHA256
//! derives purpose-separated keys per `(tenant_id, epoch)`:
//!
//! | Purpose | Use |
//! |---|---|
//! | `contentKey` | signed content (version) URLs |
//! | `pepper` | agent-key verifiers and connect-code MACs |
//! | `liveKey` | single-use live tickets |
//! | `storageWrapKey` | wrapping per-blob data keys |
//!
//! Key material never implements `Display` and its `Debug` output is redacted.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::{LawhError, Result};
use crate::ids::random_bytes;

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;

/// A 32-byte secret key (redacted `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct Key(pub(crate) [u8; KEY_LEN]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

impl Key {
    pub fn random() -> Key {
        Key(random_bytes::<KEY_LEN>())
    }

    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Key {
        Key(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

/// Purpose-separated keys for one `(tenant, epoch)`.
#[derive(Clone)]
pub struct TenantKeys {
    pub epoch: u32,
    pub content_key: Key,
    pub pepper: Key,
    pub live_key: Key,
    pub storage_wrap_key: Key,
}

impl std::fmt::Debug for TenantKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantKeys")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// Versioned purpose labels (never reuse a label for a different purpose).
pub const PURPOSES: [&str; 4] = [
    "lawh/v1/contentKey",
    "lawh/v1/pepper",
    "lawh/v1/liveKey",
    "lawh/v1/storageWrapKey",
];

/// HKDF-SHA256 derivation over the tenant seed, canonical tenant id and epoch.
pub fn derive_tenant_keys(seed: &Key, tenant_id: &str, epoch: u32) -> TenantKeys {
    let salt = format!("tamma-lawh/tenant/v1|{tenant_id}|{epoch}");
    let hk = Hkdf::<Sha256>::new(Some(salt.as_bytes()), &seed.0);
    let expand = |purpose: &str| {
        let info = format!("{purpose}|{tenant_id}|{epoch}");
        // 32 bytes is far below the HKDF-SHA256 output limit, so expand cannot fail. The
        // buffer starts as CSPRNG output, never a constant: should expand ever fail, the key
        // is unpredictable and every MAC / unwrap under it fails closed.
        let mut okm = crate::ids::random_bytes::<KEY_LEN>();
        if hk.expand(info.as_bytes(), &mut okm).is_err() {
            tracing::error!("hkdf expand failed; derived key is unusable");
        }
        Key(okm)
    };
    TenantKeys {
        epoch,
        content_key: expand(PURPOSES[0]),
        pepper: expand(PURPOSES[1]),
        live_key: expand(PURPOSES[2]),
        storage_wrap_key: expand(PURPOSES[3]),
    }
}

/// HMAC-SHA256 over length-prefixed parts (unambiguous canonical encoding).
pub fn mac(key: &Key, parts: &[&[u8]]) -> [u8; 32] {
    let mut m = match <Hmac<Sha256> as Mac>::new_from_slice(&key.0) {
        Ok(m) => m,
        // HMAC accepts any key length, so this is unreachable; fail closed with an
        // unpredictable tag that can never verify.
        Err(_) => return crate::ids::random_bytes::<32>(),
    };
    for p in parts {
        m.update(&u64::try_from(p.len()).unwrap_or(u64::MAX).to_be_bytes());
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// Constant-time equality.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha256(bytes))
}

/// Seals `plaintext` with a random nonce: `nonce || ciphertext+tag`.
pub fn seal(key: &Key, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new((&key.0).into());
    let nonce = random_bytes::<NONCE_LEN>();
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| LawhError::internal("encryption failed"))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Opens a value produced by [`seal`] with the same key and associated data.
pub fn open(key: &Key, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN + 16 {
        return Err(LawhError::internal("sealed value truncated"));
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new((&key.0).into());
    cipher
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad })
        .map_err(|_| LawhError::internal("authentication failed"))
}

/// Wraps a tenant seed under the host root key, bound to `(tenant_id, generation)`.
pub fn wrap_seed(root: &Key, tenant_id: &str, generation: i64, seed: &Key) -> Result<Vec<u8>> {
    seal(root, &seed_aad(tenant_id, generation), &seed.0)
}

/// Unwraps a tenant seed (fails if moved to another tenant or generation).
pub fn unwrap_seed(root: &Key, tenant_id: &str, generation: i64, wrapped: &[u8]) -> Result<Key> {
    let raw = open(root, &seed_aad(tenant_id, generation), wrapped)?;
    let bytes: [u8; KEY_LEN] = raw
        .try_into()
        .map_err(|_| LawhError::internal("tenant seed has the wrong length"))?;
    Ok(Key(bytes))
}

fn seed_aad(tenant_id: &str, generation: i64) -> Vec<u8> {
    format!("lawh/tenant-seed/v1|{tenant_id}|{generation}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cross-language vectors shared with `@tamma/lawh-viewer` (`test/signed-url.test.ts`).
    #[test]
    fn typescript_vectors() {
        let mut raw = [0u8; 32];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap_or(0);
        }
        let canon = "lawh-content/v1|tn_a|pj_b|pg_c|3|1800000000000|1|lawh-content|7";
        assert!(
            hex::encode(mac(&Key(raw), &[canon.as_bytes()]))
                == "e04fac977d162362ce16da92277cb703980cba93c7ff94bf13a68d455be2bda0",
            "mac vector mismatch"
        );
        let keys = derive_tenant_keys(&Key([9u8; 32]), "tn_a", 1);
        assert!(
            hex::encode(keys.content_key.0)
                == "136c4c27965fa64948ea02e144906b2d3181aebfd9f101391ce197ac9c56dbc5",
            "content key vector mismatch"
        );
    }

    #[test]
    fn purposes_and_tenants_are_separated() {
        let seed = Key::from_bytes([7; 32]);
        let a = derive_tenant_keys(&seed, "tn_a", 1);
        let b = derive_tenant_keys(&seed, "tn_b", 1);
        let a2 = derive_tenant_keys(&seed, "tn_a", 2);
        let all = [
            &a.content_key,
            &a.pepper,
            &a.live_key,
            &a.storage_wrap_key,
            &b.content_key,
            &a2.content_key,
        ];
        for (i, x) in all.iter().enumerate() {
            for y in all.iter().skip(i + 1) {
                assert!(x.0 != y.0, "derived keys collide at index {i}");
            }
        }
        // Deterministic for the same coordinates.
        assert!(
            derive_tenant_keys(&seed, "tn_a", 1).pepper == a.pepper,
            "derivation is not deterministic"
        );
    }

    #[test]
    fn sealed_values_bind_associated_data() {
        let k = Key::random();
        let s = seal(&k, b"aad-1", b"hello").unwrap();
        assert_eq!(open(&k, b"aad-1", &s).unwrap(), b"hello");
        assert!(open(&k, b"aad-2", &s).is_err());
        let root = Key::random();
        let seed = Key::random();
        let w = wrap_seed(&root, "tn_a", 1, &seed).unwrap();
        assert!(unwrap_seed(&root, "tn_b", 1, &w).is_err());
        assert!(unwrap_seed(&root, "tn_a", 2, &w).is_err());
        assert!(
            unwrap_seed(&root, "tn_a", 1, &w).is_ok_and(|k| k == seed),
            "seed did not round-trip"
        );
    }

    #[test]
    fn mac_is_length_prefixed() {
        let k = Key::random();
        assert!(
            mac(&k, &[b"ab", b"c"]) != mac(&k, &[b"a", b"bc"]),
            "framing is ambiguous"
        );
    }
}
