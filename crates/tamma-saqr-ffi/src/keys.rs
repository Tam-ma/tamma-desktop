#![deny(unsafe_code)]
//! Device key material. On iOS the Ed25519 DPoP seed and X25519 Noise secret are generated
//! here and persisted only wrapped under a Secure Enclave P-256 key (the enclave cannot hold
//! Curve25519 keys directly); the Android companion wraps them under the Keystore.

use std::sync::Arc;

use tamma_saqr::keys::DeviceKeys;
use tamma_saqr::util::{b64url, is_handle};

use crate::error::{FfiResult, SaqrFfiError};
use crate::util::take_array32;

/// Raw secret material for at-rest wrapping by the platform keystore. Never log or display it.
#[derive(uniffi::Record, Clone, PartialEq, Eq)]
pub struct SaqrSecretMaterial {
    pub device_id: String,
    pub signing_seed: Vec<u8>,
    pub noise_secret: Vec<u8>,
}

impl std::fmt::Debug for SaqrSecretMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrSecretMaterial")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

/// The phone's DPoP signing key and Noise static key.
#[derive(uniffi::Object)]
pub struct SaqrDeviceKeys {
    pub(crate) inner: DeviceKeys,
}

impl std::fmt::Debug for SaqrDeviceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrDeviceKeys")
            .field("device_id", &self.inner.device_id)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl SaqrDeviceKeys {
    /// Fresh keys from the OS CSPRNG with a random device id.
    #[uniffi::constructor]
    pub fn generate() -> Arc<Self> {
        Arc::new(SaqrDeviceKeys {
            inner: DeviceKeys::generate(),
        })
    }

    /// Restores keys unwrapped from the platform keystore.
    #[uniffi::constructor]
    pub fn restore(material: SaqrSecretMaterial) -> FfiResult<Arc<Self>> {
        if !is_handle(&material.device_id, 8, 128) {
            return Err(SaqrFfiError::new(
                tamma_saqr::codes::INVALID_PARAMS,
                "device id must be an 8–128 character handle",
            ));
        }
        let SaqrSecretMaterial {
            device_id,
            signing_seed,
            noise_secret,
        } = material;
        let signing = take_array32(signing_seed, "signing seed must be 32 bytes")?;
        let noise = take_array32(noise_secret, "noise secret must be 32 bytes")?;
        Ok(Arc::new(SaqrDeviceKeys {
            inner: DeviceKeys::from_seeds(&device_id, &signing, &noise),
        }))
    }

    pub fn device_id(&self) -> String {
        self.inner.device_id.clone()
    }

    pub fn signing_public(&self) -> Vec<u8> {
        self.inner.signing_public().to_vec()
    }

    pub fn noise_public(&self) -> Vec<u8> {
        self.inner.noise_public().to_vec()
    }

    /// The base64url Ed25519 public key (`jwk.x`).
    pub fn signing_public_b64url(&self) -> String {
        b64url(&self.inner.signing_public())
    }

    /// RFC 7638 thumbprint of the DPoP key.
    pub fn jkt(&self) -> String {
        self.inner.jkt()
    }

    pub fn noise_fingerprint(&self) -> String {
        self.inner.noise_fingerprint()
    }

    /// Exports the secrets for keystore wrapping (the only way they leave Rust).
    pub fn export_for_keystore(&self) -> SaqrSecretMaterial {
        SaqrSecretMaterial {
            device_id: self.inner.device_id.clone(),
            signing_seed: self.inner.signing_key().to_bytes().to_vec(),
            noise_secret: self.inner.noise_secret().to_bytes().to_vec(),
        }
    }
}

impl SaqrDeviceKeys {
    /// An owned copy for long-lived protocol state.
    pub(crate) fn clone_keys(&self) -> DeviceKeys {
        let signing = zeroize::Zeroizing::new(self.inner.signing_key().to_bytes());
        let noise = zeroize::Zeroizing::new(self.inner.noise_secret().to_bytes());
        DeviceKeys::from_seeds(&self.inner.device_id, &signing, &noise)
    }
}
