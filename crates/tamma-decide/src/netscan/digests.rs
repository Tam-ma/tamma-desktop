//! Keyed HMACs of values this computer must not send unasked: device secrets (an account's
//! API keys), Tamma's own tokens, and who the caller is (user name, host name, git email, IP
//! and MAC addresses, device id).
//!
//! Only the HMAC is kept, never the value. The key and the HMAC list live in the OS keychain
//! (`tammad` stores them; tests use memory). A command's words are HMAC'd with the same key and
//! looked up, so a match says "this word is that kind of value" without the value being stored.
//! `Debug` never prints the key or an HMAC.

use std::collections::HashMap;
use std::sync::RwLock;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// What a stored HMAC stands for. Its code is the `secret_kind` events carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestKind {
    /// A secret value saved on this computer (an account's API key).
    DeviceSecret,
    /// One of Tamma's own tokens (the Desktop session secret, an agent's token).
    TammaToken,
    Username,
    Hostname,
    GitEmail,
    IpAddress,
    MacAddress,
    DeviceId,
}

impl DigestKind {
    pub const ALL: [DigestKind; 8] = [
        Self::DeviceSecret,
        Self::TammaToken,
        Self::Username,
        Self::Hostname,
        Self::GitEmail,
        Self::IpAddress,
        Self::MacAddress,
        Self::DeviceId,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::DeviceSecret => "device_secret",
            Self::TammaToken => "tamma_token",
            Self::Username => "username",
            Self::Hostname => "hostname",
            Self::GitEmail => "git_email",
            Self::IpAddress => "ip_address",
            Self::MacAddress => "mac_address",
            Self::DeviceId => "device_id",
        }
    }

    /// Identity values compare without case (host names, emails, MAC addresses); secrets
    /// compare exactly.
    fn folds_case(self) -> bool {
        !matches!(self, Self::DeviceSecret | Self::TammaToken)
    }

    /// Shortest value worth keeping: a shorter one matches ordinary words.
    fn min_len(self) -> usize {
        match self {
            Self::DeviceSecret | Self::TammaToken => 8,
            _ => 4,
        }
    }
}

/// The stored form: the key and the HMACs, hex. Lives in the keychain as one entry.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DigestFile {
    pub key: String,
    #[serde(default)]
    pub entries: Vec<DigestEntry>,
}

impl std::fmt::Debug for DigestFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DigestFile(<{} entries>)", self.entries.len())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestEntry {
    pub kind: DigestKind,
    pub mac: String,
}

impl std::fmt::Debug for DigestEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DigestEntry({})", self.kind.code())
    }
}

/// The key and HMACs in memory. Shared by every check; registering a value later (a secret
/// saved or read for a launch) takes effect for the next check.
pub struct Digests {
    key: RwLock<[u8; 32]>,
    entries: RwLock<HashMap<[u8; 32], DigestKind>>,
}

impl std::fmt::Debug for Digests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Digests(<{} entries>)", self.len())
    }
}

type HmacSha256 = Hmac<Sha256>;

impl Digests {
    /// A fresh random key and no entries.
    pub fn generate() -> Self {
        let mut key = [0u8; 32];
        rand::Rng::fill(&mut rand::rng(), &mut key);
        Self::with_key(key)
    }

    pub fn with_key(key: [u8; 32]) -> Self {
        Self {
            key: RwLock::new(key),
            entries: RwLock::new(HashMap::new()),
        }
    }

    /// Replaces the key and the HMACs with the stored ones (the keychain entry loaded after
    /// start-up). HMACs made with the old key are dropped: register their values again.
    /// Returns false (and changes nothing) when the stored key is not 32 hex bytes.
    pub fn reset_from(&self, file: &DigestFile) -> bool {
        let Some(loaded) = Self::from_file(file) else {
            return false;
        };
        let key = *loaded.key.read().unwrap_or_else(|p| p.into_inner());
        let entries = std::mem::take(&mut *loaded.write());
        *self.key.write().unwrap_or_else(|p| p.into_inner()) = key;
        *self.write() = entries;
        true
    }

    /// Reads the stored form. `None` when the key is not 32 hex bytes; bad entries are skipped.
    pub fn from_file(file: &DigestFile) -> Option<Self> {
        let key: [u8; 32] = hex::decode(&file.key).ok()?.try_into().ok()?;
        let me = Self::with_key(key);
        {
            let mut map = me.write();
            for e in &file.entries {
                if let Some(mac) = hex::decode(&e.mac)
                    .ok()
                    .and_then(|m| <[u8; 32]>::try_from(m).ok())
                {
                    map.insert(mac, e.kind);
                }
            }
        }
        Some(me)
    }

    /// The stored form, to save in the keychain.
    pub fn to_file(&self) -> DigestFile {
        let mut entries: Vec<DigestEntry> = self
            .read()
            .iter()
            .map(|(mac, kind)| DigestEntry {
                kind: *kind,
                mac: hex::encode(mac),
            })
            .collect();
        entries.sort_by(|a, b| a.mac.cmp(&b.mac));
        DigestFile {
            key: hex::encode(*self.key.read().unwrap_or_else(|p| p.into_inner())),
            entries,
        }
    }

    pub fn len(&self) -> usize {
        self.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Keeps the HMAC of `value` as `kind`. Returns whether it was new. Too-short values are
    /// not kept (they would match ordinary words).
    pub fn register(&self, kind: DigestKind, value: &str) -> bool {
        let v = value.trim();
        if v.chars().count() < kind.min_len() {
            return false;
        }
        let normalized = if kind.folds_case() {
            v.to_lowercase()
        } else {
            v.to_owned()
        };
        let mac = self.mac(&normalized);
        let mut map = self.write();
        // A secret wins over an identity value with the same HMAC.
        match map.get(&mac) {
            Some(existing) if *existing == kind => false,
            Some(DigestKind::TammaToken) => false,
            _ => {
                map.insert(mac, kind);
                true
            }
        }
    }

    /// The kind of `word`, if its HMAC (as written, or lowercased) is stored.
    pub fn lookup(&self, word: &str) -> Option<DigestKind> {
        let w = word.trim();
        if w.len() < 4 {
            return None;
        }
        let map = self.read();
        if map.is_empty() {
            return None;
        }
        if let Some(kind) = map.get(&self.mac(w)) {
            return Some(*kind);
        }
        let lower = w.to_lowercase();
        if lower != w {
            if let Some(kind) = map.get(&self.mac(&lower)).filter(|k| k.folds_case()) {
                return Some(*kind);
            }
        }
        None
    }

    fn mac(&self, value: &str) -> [u8; 32] {
        let key = *self.key.read().unwrap_or_else(|p| p.into_inner());
        let mut m = <HmacSha256 as Mac>::new_from_slice(&key).expect("HMAC takes any key");
        m.update(value.as_bytes());
        m.finalize().into_bytes().into()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<[u8; 32], DigestKind>> {
        self.entries.read().unwrap_or_else(|p| p.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<[u8; 32], DigestKind>> {
        self.entries.write().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_value_matches_by_hmac_and_is_never_stored() {
        let d = Digests::with_key([7; 32]);
        assert!(d.register(DigestKind::DeviceSecret, "zz-canary-device-secret-0001"));
        assert!(d.register(DigestKind::GitEmail, "Dev@Example.TEST"));
        assert_eq!(
            d.lookup("zz-canary-device-secret-0001"),
            Some(DigestKind::DeviceSecret)
        );
        assert_eq!(d.lookup("ZZ-CANARY-DEVICE-SECRET-0001"), None);
        assert_eq!(d.lookup("dev@example.test"), Some(DigestKind::GitEmail));
        assert_eq!(d.lookup("DEV@example.test"), Some(DigestKind::GitEmail));
        let file = serde_json::to_string(&d.to_file()).unwrap();
        assert!(!file.contains("canary") && !file.to_lowercase().contains("example"));
        assert!(!format!("{d:?}{:?}", d.to_file()).contains(&hex::encode([7u8; 32])));
        let back = Digests::from_file(&d.to_file()).unwrap();
        assert_eq!(back.lookup("dev@example.test"), Some(DigestKind::GitEmail));
    }

    #[test]
    fn short_values_are_not_kept() {
        let d = Digests::with_key([1; 32]);
        assert!(!d.register(DigestKind::Username, "dev"));
        assert!(!d.register(DigestKind::DeviceSecret, "short"));
        assert_eq!(d.lookup("dev"), None);
    }
}
