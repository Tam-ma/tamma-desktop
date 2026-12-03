//! The Saqr root key in the OS keychain: a [`tamma_saqr::RootKeyStore`] over one vault slot.
//!
//! The daemon uses the keychain vault ([`crate::decisions::keychain::Keychain::saqr`]); test
//! binaries use an in-memory vault (`DaemonConfig::saqr_vault`), never the real keychain.

use std::sync::Arc;

use tamma_connectors::vault::{Secret, SecretRef, SecretVault};
use tamma_core::ErrorCode;
use tamma_saqr::{RootKeyStore, SaqrError};
use zeroize::Zeroizing;

/// The vault slot (account) of the Saqr root key.
pub(crate) const SLOT: &str = "saqr";

/// The root key stored hex-encoded as generation 1 of [`SLOT`].
#[derive(Debug)]
pub(crate) struct VaultRootKey(pub Arc<dyn SecretVault>);

impl VaultRootKey {
    fn reference(&self) -> SecretRef {
        SecretRef {
            backend: self.0.backend().into(),
            account_id: SLOT.into(),
            generation: 1,
        }
    }
}

fn unavailable() -> SaqrError {
    SaqrError::internal("the keychain is unavailable for the Saqr root key")
}

impl RootKeyStore for VaultRootKey {
    fn load(&self) -> tamma_saqr::Result<Option<Zeroizing<Vec<u8>>>> {
        match self.0.resolve(SLOT, &self.reference()) {
            Ok(secret) => hex::decode(secret.expose())
                .map(|bytes| Some(Zeroizing::new(bytes)))
                .map_err(|_| SaqrError::internal("the stored Saqr root key is malformed")),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    fn save(&self, key: &[u8]) -> tamma_saqr::Result<()> {
        let secret = Secret::new(hex::encode(key)).map_err(|_| unavailable())?;
        self.0
            .stage(SLOT, 1, &secret)
            .map(|_| ())
            .map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use tamma_connectors::vault::MemoryVault;

    #[test]
    fn the_root_key_round_trips_through_a_vault_slot() {
        let vault = Arc::new(MemoryVault::new());
        let keys = VaultRootKey(vault.clone());
        assert!(keys.load().unwrap().is_none());
        keys.save(&[9u8; 32]).unwrap();
        assert_eq!(keys.load().unwrap().unwrap().as_slice(), &[9u8; 32]);
        assert_eq!(vault.generations(SLOT), vec![1]);
    }

    #[test]
    fn a_locked_keychain_is_an_error_not_a_missing_key() {
        let vault = Arc::new(MemoryVault::new());
        let keys = VaultRootKey(vault.clone());
        vault.set_locked(true);
        assert!(keys.load().is_err());
        assert!(keys.save(&[9u8; 32]).is_err());
    }
}
