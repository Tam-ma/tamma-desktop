//! Keyed HMACs of this computer's secrets and identity, for the curl/wget secret scan (H6).
//!
//! The HMAC key and the HMAC list are one OS keychain entry ([`SERVICE`], scoped to this
//! daemon's state root), never a file. A test binary keeps them in memory. What is HMAC'd:
//!
//! - device secrets: an account's secret variables (API keys), as they are saved or read for a
//!   launch ([`DigestingEnvSecrets`]);
//! - Tamma's own tokens: the Desktop session secret;
//! - who the caller is: user name, host name, git email (from `~/.gitconfig` and
//!   `$XDG_CONFIG_HOME/git/config`), IP addresses, MAC addresses (Linux) and this device's id.
//!
//! The key is loaded on a background thread after start-up (the macOS keychain waits for its
//! start-up check). Until then a temporary key is used and the values registered meanwhile are
//! kept in memory only, then HMAC'd again with the stored key and dropped.

use std::sync::{Arc, Mutex};

use tamma_decide::netscan::{DigestFile, DigestKind, Digests};
use tamma_providers::env_secrets::{EnvSecretKey, EnvSecretStore};
use tamma_providers::HubError;
use zeroize::Zeroizing;

pub(crate) const SERVICE: &str = "app.tamma.desktop.net-scan";

/// Where the key and the HMAC list are kept.
pub(crate) trait DigestVault: Send + Sync + std::fmt::Debug {
    fn load(&self) -> Result<Option<Zeroizing<String>>, ()>;
    fn save(&self, value: &str) -> Result<(), ()>;
}

/// The OS keychain, one entry per state root.
#[derive(Debug)]
pub(crate) struct KeychainVault {
    account: String,
}

impl KeychainVault {
    pub(crate) fn for_state_root(root: &std::path::Path) -> Self {
        use sha2::{Digest, Sha256};
        Self {
            account: format!(
                "{}/digests",
                hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()))
            ),
        }
    }
}

impl DigestVault for KeychainVault {
    fn load(&self) -> Result<Option<Zeroizing<String>>, ()> {
        crate::os_store::get(SERVICE, &self.account).map_err(|_| ())
    }
    fn save(&self, value: &str) -> Result<(), ()> {
        crate::os_store::set(SERVICE, &self.account, value).map_err(|_| ())
    }
}

/// Memory only (tests).
#[derive(Debug, Default)]
pub(crate) struct MemoryVault(Mutex<Option<String>>);

impl DigestVault for MemoryVault {
    fn load(&self) -> Result<Option<Zeroizing<String>>, ()> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .map(Zeroizing::new))
    }
    fn save(&self, value: &str) -> Result<(), ()> {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(value.to_owned());
        Ok(())
    }
}

/// A value registered before the stored key was loaded.
type Pending = (DigestKind, Zeroizing<String>);

/// The shared HMACs and their keychain entry.
#[derive(Debug)]
pub(crate) struct NetDigests {
    digests: Arc<Digests>,
    vault: Arc<dyn DigestVault>,
    /// Values registered before the stored key was loaded (memory only; dropped after).
    pending: Mutex<Option<Vec<Pending>>>,
}

impl NetDigests {
    pub(crate) fn new(vault: Arc<dyn DigestVault>) -> Arc<Self> {
        Arc::new(Self {
            digests: Arc::new(Digests::generate()),
            vault,
            pending: Mutex::new(Some(Vec::new())),
        })
    }

    pub(crate) fn digests(&self) -> Arc<Digests> {
        self.digests.clone()
    }

    /// Loads the stored key and HMACs (or saves a new key), then HMACs again what was
    /// registered meanwhile. Without a keychain the temporary key stays, in memory only.
    pub(crate) fn load(&self) {
        let stored = self
            .vault
            .load()
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str::<DigestFile>(&v).ok());
        let mut loading = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pending) = loading.take() else {
            return;
        };
        if let Some(file) = stored {
            self.digests.reset_from_and_register(
                &file,
                pending.iter().map(|(kind, value)| (*kind, value.as_str())),
            );
        }
        self.save();
    }

    /// Keeps the HMAC of `value`; saves the list when it is new.
    pub(crate) fn register(&self, kind: DigestKind, value: &str) {
        // The load, replay and keychain writes share this lock with registration.
        // This also prevents an older snapshot being saved after a newer one.
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if self.digests.register(kind, value) {
            if let Some(list) = pending.as_mut() {
                list.push((kind, Zeroizing::new(value.to_owned())));
            } else {
                self.save();
            }
        }
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_string(&self.digests.to_file()) {
            if self.vault.save(&json).is_err() {
                tracing::debug!("secret-scan HMACs kept in memory only: no keychain");
            }
        }
    }

    /// Who this computer and person are, HMAC'd as identity kinds.
    pub(crate) fn register_identity(&self, home: Option<&std::path::Path>) {
        for var in ["USER", "USERNAME", "LOGNAME"] {
            if let Ok(v) = std::env::var(var) {
                self.register(DigestKind::Username, &v);
            }
        }
        if let Some(h) = host_name() {
            self.register(DigestKind::Hostname, &h);
            if let Some(short) = h.split('.').next() {
                self.register(DigestKind::Hostname, short);
            }
        }
        for email in git_emails(home) {
            self.register(DigestKind::GitEmail, &email);
        }
        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            for i in ifaces.iter().filter(|i| !i.is_loopback()) {
                self.register(DigestKind::IpAddress, &i.ip().to_string());
            }
        }
        for mac in mac_addresses() {
            self.register(DigestKind::MacAddress, &mac);
        }
    }
}

#[cfg(unix)]
fn host_name() -> Option<String> {
    nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .filter(|s| !s.is_empty())
}

#[cfg(not(unix))]
fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty())
}

/// `user.email` from the person's own git config files (not a repository's).
fn git_emails(home: Option<&std::path::Path>) -> Vec<String> {
    let mut files = Vec::new();
    if let Some(h) = home {
        files.push(h.join(".gitconfig"));
        files.push(h.join(".config/git/config"));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        files.push(std::path::PathBuf::from(x).join("git/config"));
    }
    let mut out = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        out.extend(parse_git_emails(&text));
    }
    out.sort();
    out.dedup();
    out
}

fn parse_git_emails(text: &str) -> Vec<String> {
    let mut in_user = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if let Some(header) = l.strip_prefix('[') {
            in_user = header
                .split_once(']')
                .is_some_and(|(section, _)| section.trim().eq_ignore_ascii_case("user"));
            continue;
        }
        if !in_user {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            if k.trim().eq_ignore_ascii_case("email") {
                let v = v.trim().trim_matches('"');
                if v.contains('@') {
                    out.push(v.to_owned());
                }
            }
        }
    }
    out
}

/// MAC addresses: Linux lists them in `/sys/class/net`. Other systems: none here yet.
fn mac_addresses() -> Vec<String> {
    #[allow(unused_mut)]
    let mut out = Vec::new();
    #[cfg(target_os = "linux")]
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            if let Ok(mac) = std::fs::read_to_string(e.path().join("address")) {
                let mac = mac.trim();
                if !mac.is_empty() && mac != "00:00:00:00:00:00" {
                    out.push(mac.to_owned());
                }
            }
        }
    }
    out
}

/// An account secret store that HMACs every value it saves or reads (for a launch), so a
/// command sending that value is flagged. Errors and values pass through unchanged.
#[derive(Debug)]
pub(crate) struct DigestingEnvSecrets {
    pub(crate) inner: Arc<dyn EnvSecretStore>,
    pub(crate) digests: Arc<NetDigests>,
}

impl EnvSecretStore for DigestingEnvSecrets {
    fn backend(&self) -> &'static str {
        self.inner.backend()
    }
    fn set(&self, key: &EnvSecretKey, value: &str) -> Result<(), HubError> {
        self.inner.set(key, value)?;
        self.digests.register(DigestKind::DeviceSecret, value);
        Ok(())
    }
    fn get(&self, key: &EnvSecretKey) -> Result<Option<String>, HubError> {
        let v = self.inner.get(key)?;
        if let Some(value) = &v {
            self.digests.register(DigestKind::DeviceSecret, value);
        }
        Ok(v)
    }
    fn delete(&self, key: &EnvSecretKey) -> Result<(), HubError> {
        self.inner.delete(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_registered_before_the_load_are_kept_under_the_stored_key() {
        let vault = Arc::new(MemoryVault::default());
        // An earlier run saved a key.
        let earlier = Digests::with_key([4; 32]);
        earlier.register(DigestKind::GitEmail, "old@example.test");
        vault
            .save(&serde_json::to_string(&earlier.to_file()).unwrap())
            .unwrap();
        let d = NetDigests::new(vault.clone());
        d.register(DigestKind::DeviceSecret, "zz-secret-registered-early");
        assert_eq!(
            d.digests().lookup("zz-secret-registered-early"),
            Some(DigestKind::DeviceSecret)
        );
        d.load();
        let all = d.digests();
        assert_eq!(all.lookup("old@example.test"), Some(DigestKind::GitEmail));
        assert_eq!(
            all.lookup("zz-secret-registered-early"),
            Some(DigestKind::DeviceSecret)
        );
        // Saved with the stored key, as HMACs only.
        let saved = vault.load().unwrap().unwrap();
        assert!(!saved.contains("zz-secret") && !saved.contains("old@"));
        assert!(saved.contains(&hex::encode([4u8; 32])));
        // A value registered after the load is saved straight away.
        d.register(DigestKind::Username, "laterperson");
        let reread = Digests::from_file(
            &serde_json::from_str::<DigestFile>(&vault.load().unwrap().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(reread.lookup("laterperson"), Some(DigestKind::Username));
    }

    #[test]
    fn registrations_during_load_are_replayed_and_saved_with_the_stored_key() {
        #[derive(Debug)]
        struct LoadingVault {
            memory: MemoryVault,
            entered: std::sync::Barrier,
            resume: std::sync::Barrier,
        }

        impl DigestVault for LoadingVault {
            fn load(&self) -> Result<Option<Zeroizing<String>>, ()> {
                self.entered.wait();
                self.resume.wait();
                self.memory.load()
            }

            fn save(&self, value: &str) -> Result<(), ()> {
                self.memory.save(value)
            }
        }

        let vault = Arc::new(LoadingVault {
            memory: MemoryVault::default(),
            entered: std::sync::Barrier::new(2),
            resume: std::sync::Barrier::new(2),
        });
        let earlier = Digests::with_key([5; 32]);
        earlier.register(DigestKind::Username, "earlier-user");
        vault
            .save(&serde_json::to_string(&earlier.to_file()).unwrap())
            .unwrap();
        let live = NetDigests::new(vault.clone());
        std::thread::scope(|threads| {
            threads.spawn(|| live.load());
            vault.entered.wait();
            live.register(DigestKind::Username, "during-load");
            vault.resume.wait();
            for index in 0..32 {
                threads.spawn({
                    let live = &live;
                    move || live.register(DigestKind::Username, &format!("test-user-{index}"))
                });
            }
        });

        let saved = vault.memory.load().unwrap().unwrap();
        let file: DigestFile = serde_json::from_str(&saved).unwrap();
        assert_eq!(file.key, hex::encode([5u8; 32]));
        let saved = Digests::from_file(&file).unwrap();
        for user in ["earlier-user", "during-load"] {
            assert_eq!(saved.lookup(user), Some(DigestKind::Username), "{user}");
        }
        for index in 0..32 {
            let user = format!("test-user-{index}");
            assert_eq!(live.digests().lookup(&user), Some(DigestKind::Username));
            assert_eq!(saved.lookup(&user), Some(DigestKind::Username));
        }
    }

    #[test]
    fn a_first_run_saves_a_new_key() {
        let vault = Arc::new(MemoryVault::default());
        let d = NetDigests::new(vault.clone());
        d.register(DigestKind::Hostname, "devbox-one");
        d.load();
        let file: DigestFile = serde_json::from_str(&vault.load().unwrap().unwrap()).unwrap();
        assert_eq!(
            Digests::from_file(&file).unwrap().lookup("DEVBOX-ONE"),
            Some(DigestKind::Hostname)
        );
    }

    #[test]
    fn account_secrets_are_hmacd_when_saved_or_read() {
        let store = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        let d = NetDigests::new(Arc::new(MemoryVault::default()));
        let s = DigestingEnvSecrets {
            inner: store.clone(),
            digests: d.clone(),
        };
        let key = EnvSecretKey {
            account: "a".into(),
            nonce: "n".into(),
            var: "X_API_KEY".into(),
            generation: 1,
        };
        s.set(&key, "zz-account-secret-value-1").unwrap();
        assert_eq!(
            d.digests().lookup("zz-account-secret-value-1"),
            Some(DigestKind::DeviceSecret)
        );
        // One saved before this build: HMAC'd when it is read for a launch.
        let key2 = EnvSecretKey {
            var: "Y_API_KEY".into(),
            ..key
        };
        store.set(&key2, "zz-account-secret-value-2").unwrap();
        assert_eq!(d.digests().lookup("zz-account-secret-value-2"), None);
        assert_eq!(
            s.get(&key2).unwrap().as_deref(),
            Some("zz-account-secret-value-2")
        );
        assert_eq!(
            d.digests().lookup("zz-account-secret-value-2"),
            Some(DigestKind::DeviceSecret)
        );
    }

    #[test]
    fn git_emails_come_from_the_user_section_only() {
        let text = r#"
            [user]
                email = dev@example.test
            [userinterface]
                email = service@example.test
            [user "work"]
                email = work@example.test
            [user.work]
                email = old-work@example.test
            [USER] # Case-insensitive section name
                EMAIL = another@example.test
        "#;
        assert_eq!(
            parse_git_emails(text),
            ["dev@example.test", "another@example.test"]
        );
    }
}

#[cfg(test)]
#[path = "net_digests/tests/git_config.rs"]
mod git_config_tests;
