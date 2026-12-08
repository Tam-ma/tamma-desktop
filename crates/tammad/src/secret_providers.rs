//! The daemon's secret providers (`tamma_secrets`): this computer's keychain and 1Password.
//!
//! The keychain provider stores through [`crate::os_store`], the same OS credential store as
//! the daemon's other keys: on macOS the login keychain through the Security framework, with
//! Tamma-only access lists and the start-up access check ([`crate::keychain_acl`]); elsewhere
//! Windows Credential Manager or the Secret Service. A test harness
//! ([`tamma_core::os_keychain::is_test_harness`]) gets an in-memory keychain and no `op`, so a
//! test never reaches the person's real keychain or 1Password.

use std::io::Read;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use tamma_secrets::keychain::{KeychainBackend, KeychainProvider, MemoryKeychain};
use tamma_secrets::onepassword::{CommandOutput, CommandRunner, OnePasswordProvider, ScriptedOp};
use tamma_secrets::{Result, SecretError, SecretProvider, SecretRegistry, SecretValue};

use crate::os_store::StoreError;

/// The registry for one state root. `scope` separates this state root's keychain entries.
pub(crate) fn registry(scope: &str, test_harness: bool) -> SecretRegistry {
    let (keychain, op): (Arc<dyn KeychainBackend>, Arc<dyn CommandRunner>) = if test_harness {
        (
            Arc::new(MemoryKeychain::default()),
            Arc::new(ScriptedOp::default()),
        )
    } else {
        (Arc::new(OsStoreKeychain), Arc::new(SystemOp))
    };
    let providers: Vec<Arc<dyn SecretProvider>> = vec![
        Arc::new(KeychainProvider::new(keychain, scope)),
        Arc::new(OnePasswordProvider::new(op)),
    ];
    // The two ids differ, so this never falls back.
    SecretRegistry::new(providers).unwrap_or_else(|_| SecretRegistry::empty())
}

/// The real `op` binary on `PATH`. The run is recorded as `fs.read.secrets` (reading a secret's
/// value); the act names only the program and subcommand, never the reference. Stderr is
/// dropped and stdout stays in zeroized memory.
#[derive(Debug, Default)]
pub(crate) struct SystemOp;

impl CommandRunner for SystemOp {
    fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CommandOutput> {
        let mut child = tamma_core::process::Cmd::new("op")
            .args(args)
            .act_as("fs.read.secrets")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let reader = std::thread::spawn(move || {
            let mut buf = Zeroizing::new(Vec::new());
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let stdout = reader.join().unwrap_or_default();
        Ok(CommandOutput {
            success: status.is_some_and(|s| s.success()),
            stdout,
        })
    }
}

/// [`crate::os_store`] as a `tamma_secrets` keychain. Errors never carry a value.
#[derive(Debug)]
pub(crate) struct OsStoreKeychain;

fn error(e: StoreError) -> SecretError {
    match e {
        StoreError::TooLong => SecretError::invalid("the secret is too long for this keychain"),
        StoreError::Unavailable => {
            SecretError::unavailable("this computer's credential store is not available")
        }
    }
}

impl KeychainBackend for OsStoreKeychain {
    fn available(&self) -> bool {
        // A missing probe entry proves the store answers.
        crate::os_store::get(tamma_secrets::keychain::TAMMA_SERVICE, "availability-probe").is_ok()
    }
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretValue>> {
        match crate::os_store::get(service, account).map_err(error)? {
            Some(value) => SecretValue::new(value.as_str()).map(Some),
            None => Ok(None),
        }
    }
    fn set(&self, service: &str, account: &str, value: &SecretValue) -> Result<()> {
        crate::os_store::set(service, account, value.expose()).map_err(error)
    }
    fn delete(&self, service: &str, account: &str) -> Result<()> {
        crate::os_store::delete(service, account).map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_store_keychain_round_trips_through_the_os_store() {
        crate::os_store::memory::install();
        let k = OsStoreKeychain;
        assert!(k.available());
        let service = tamma_secrets::keychain::TAMMA_SERVICE;
        let value = SecretValue::new("os-store-round-trip-61").unwrap();
        k.set(service, "scope:k", &value).unwrap();
        // Compared without printing: a failed assertion never shows the value.
        let read = k.get(service, "scope:k").unwrap().unwrap();
        assert!(
            read.expose() == value.expose(),
            "the stored value reads back"
        );
        k.delete(service, "scope:k").unwrap();
        assert!(k.get(service, "scope:k").unwrap().is_none());
    }

    #[test]
    fn a_test_harness_gets_an_in_memory_keychain_and_no_1password() {
        let reg = registry("scope", true);
        let r = reg
            .store("k", &SecretValue::new("harness-memory-62").unwrap())
            .unwrap();
        assert!(
            reg.resolve(&r).unwrap().expose() == "harness-memory-62",
            "the stored value resolves"
        );
        let op =
            tamma_secrets::SecretReference::new("one_password", "op://Dev/Item/field").unwrap();
        assert!(reg.resolve_user_reference(&op).is_err());
    }
}
