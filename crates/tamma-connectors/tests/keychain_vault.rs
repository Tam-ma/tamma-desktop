//! Connector credentials in the OS keychain (memory-backed here): new binds go to the keychain,
//! older `0600` file entries keep working and migrate idempotently and losslessly — including
//! after an interruption at each step — and user-supplied references are adopted, never copied.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_connectors::testing::FakeProviders;
use tamma_connectors::vault::{FileVault, KeychainVault, SecretRef, SecretVault};
use tamma_connectors::{ConnectorEvent, Connectors, ConnectorsConfig};
use tamma_secrets::keychain::{KeychainProvider, MemoryKeychain, TAMMA_SERVICE};
use tamma_secrets::onepassword::{OnePasswordProvider, ScriptedOp};
use tamma_secrets::SecretRegistry;

const TOKEN: &str = "fake-gh-token-keychain-0001";
const OP_TOKEN: &str = "fake-gh-token-onepass-0002";

struct Fx {
    dir: tempfile::TempDir,
    fake: Arc<FakeProviders>,
    mem: Arc<MemoryKeychain>,
    registry: Arc<SecretRegistry>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
}

impl Fx {
    fn new() -> Self {
        let fake = Arc::new(FakeProviders::new());
        fake.add_token(TOKEN, "101", "alice");
        fake.add_token(OP_TOKEN, "102", "bob");
        let mem = Arc::new(MemoryKeychain::default());
        let mut op = ScriptedOp {
            installed: true,
            signed_in: true,
            ..Default::default()
        };
        op.items
            .insert("op://Dev/GitHub/token".into(), OP_TOKEN.into());
        let registry = Arc::new(
            SecretRegistry::new(vec![
                Arc::new(KeychainProvider::new(mem.clone(), "scope")),
                Arc::new(OnePasswordProvider::new(Arc::new(op))),
            ])
            .unwrap(),
        );
        Fx {
            dir: tempfile::tempdir().unwrap(),
            fake,
            mem,
            registry,
            events: Arc::default(),
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("connectors")
    }

    fn open(&self) -> Connectors {
        let mut cfg = ConnectorsConfig::new(self.root());
        cfg.transport = self.fake.clone();
        cfg.secrets = Some(self.registry.clone());
        let events = self.events.clone();
        Connectors::open(
            cfg,
            Arc::new(move |e: &ConnectorEvent| {
                events.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap()
    }

    fn vault(&self) -> KeychainVault {
        KeychainVault::open(
            self.registry.clone(),
            Arc::new(FileVault::open(self.root().join("vault")).unwrap()),
            self.root().join("vault-index"),
        )
        .unwrap()
    }

    fn row(&self, account: &str) -> SecretRef {
        let c = rusqlite::Connection::open(self.root().join("connectors.sqlite")).unwrap();
        let raw: String = c
            .query_row(
                "SELECT vault_ref FROM connector_accounts WHERE account_id = ?1",
                [account],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn set_row(&self, account: &str, r: &SecretRef) {
        let c = rusqlite::Connection::open(self.root().join("connectors.sqlite")).unwrap();
        c.execute(
            "UPDATE connector_accounts SET vault_ref = ?1 WHERE account_id = ?2",
            rusqlite::params![serde_json::to_string(r).unwrap(), account],
        )
        .unwrap();
    }

    fn file_exists(&self, account: &str, generation: u64) -> bool {
        self.root()
            .join(format!("vault/{account}/cred-{generation}.secret"))
            .exists()
    }
}

fn bind(svc: &Connectors, secret: Value) -> Value {
    svc.call(
        "connector.account.bind",
        "local:test",
        json!({"account_id": "gh", "kind": "github", "credential": {"secret": secret}, "scopes": ["repo"]}),
    )
    .unwrap()
}

/// Uses the account's credential against the (fake) remote; any failure must not be a
/// credential failure.
fn resources(svc: &Connectors) {
    if let Err(e) = svc.call(
        "connector.account.resources",
        "local:test",
        json!({"account_id": "gh"}),
    ) {
        let code = e
            .data
            .as_ref()
            .and_then(|d| d["code"].as_str())
            .unwrap_or("");
        assert_ne!(
            code, "CONNECTOR.AUTH.EXPIRED",
            "the credential did not resolve"
        );
        assert_eq!(
            e.data.as_ref().unwrap()["status"],
            404,
            "unexpected error code {code}"
        );
    }
}

fn tree_contains(root: &Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        if p.is_dir() {
            tree_contains(&p, needle)
        } else {
            std::fs::read(&p)
                .map(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
                .unwrap_or(false)
        }
    })
}

/// Binds `gh` while the keychain is unavailable, leaving an older-style file entry.
fn legacy_bind(fx: &Fx) {
    fx.mem.set_available(false);
    let svc = fx.open();
    bind(&svc, json!(TOKEN));
    fx.mem.set_available(true);
    assert!(fx.row("gh").reference.is_none());
    assert!(fx.file_exists("gh", 1));
}

#[test]
fn new_binds_go_to_the_keychain_not_disk() {
    let fx = Fx::new();
    let svc = fx.open();
    bind(&svc, json!(TOKEN));
    let r = fx.row("gh");
    let reference = r.reference.clone().expect("keychain reference");
    assert_eq!(reference.provider, "os_keychain");
    assert!(reference.reference.starts_with(TAMMA_SERVICE));
    assert!(!fx.file_exists("gh", 1));
    assert!(
        !tree_contains(fx.dir.path(), TOKEN),
        "token must not reach disk"
    );
    assert!(fx
        .events
        .lock()
        .unwrap()
        .iter()
        .all(|e| !e.payload.to_string().contains(TOKEN)));
    // Rotation keeps exactly the active generation.
    bind(&svc, json!(TOKEN));
    assert_eq!(fx.row("gh").generation, 2);
    assert_eq!(fx.mem.len(), 1);
    resources(&svc);
    // Removing the account removes its keychain entry.
    svc.call(
        "connector.account.remove",
        "local:test",
        json!({"account_id": "gh"}),
    )
    .unwrap();
    assert!(fx.mem.is_empty());
}

#[test]
fn migration_is_lossless_and_idempotent() {
    let fx = Fx::new();
    legacy_bind(&fx);
    let svc = fx.open();
    assert_eq!(svc.migrate_credentials().unwrap(), 1);
    let r = fx.row("gh");
    assert!(r.reference.is_some());
    assert_eq!(r.generation, 1);
    assert!(
        !fx.file_exists("gh", 1),
        "old file goes only after the switch"
    );
    resources(&svc);
    // Running again changes nothing.
    assert_eq!(svc.migrate_credentials().unwrap(), 0);
    assert_eq!(fx.row("gh"), r);
    assert_eq!(fx.mem.len(), 1);
}

#[test]
fn first_use_migrates_an_old_entry() {
    let fx = Fx::new();
    legacy_bind(&fx);
    let svc = fx.open();
    resources(&svc);
    assert!(fx.row("gh").reference.is_some());
    assert!(!fx.file_exists("gh", 1));
}

#[test]
fn interrupted_after_copy_keeps_old_entry_and_finishes_later() {
    let fx = Fx::new();
    legacy_bind(&fx);
    let old = fx.row("gh");
    // Crash after the keychain copy, before the row switch.
    let vault = fx.vault();
    let secret = vault.resolve("gh", &old).unwrap();
    vault.migrate(&old, &secret).unwrap().expect("copied");
    assert_eq!(fx.row("gh"), old);
    assert!(fx.file_exists("gh", 1));
    let svc = fx.open();
    resources(&svc); // the old entry still works
    svc.migrate_credentials().unwrap(); // first use above already moved it; this is a no-op
    assert!(fx.row("gh").reference.is_some());
    assert!(!fx.file_exists("gh", 1));
    assert_eq!(fx.mem.len(), 1);
}

#[test]
fn interrupted_after_switch_removes_the_leftover_file() {
    let fx = Fx::new();
    legacy_bind(&fx);
    let old = fx.row("gh");
    // Crash after the row switch, before deleting the file.
    let vault = fx.vault();
    let secret = vault.resolve("gh", &old).unwrap();
    let new = vault.migrate(&old, &secret).unwrap().unwrap();
    fx.set_row("gh", &new);
    assert!(fx.file_exists("gh", 1));
    let svc = fx.open();
    assert_eq!(svc.migrate_credentials().unwrap(), 0);
    assert!(!fx.file_exists("gh", 1));
    resources(&svc);
}

#[test]
fn a_changed_row_is_never_overwritten() {
    let fx = Fx::new();
    legacy_bind(&fx);
    let old = fx.row("gh");
    // The account was rebound to a user reference meanwhile; migration must not clobber it.
    let vault = fx.vault();
    let secret = vault.resolve("gh", &old).unwrap();
    let _ = vault.migrate(&old, &secret).unwrap();
    let adopted = vault
        .adopt(
            "gh",
            1,
            &tamma_secrets::SecretReference::new("one_password", "op://Dev/GitHub/token").unwrap(),
        )
        .unwrap();
    fx.set_row("gh", &adopted);
    let svc = fx.open();
    assert_eq!(svc.migrate_credentials().unwrap(), 0);
    assert_eq!(fx.row("gh"), adopted);
}

#[test]
fn locked_keychain_keeps_the_old_entry_working() {
    let fx = Fx::new();
    legacy_bind(&fx);
    fx.mem.set_available(false);
    let svc = fx.open();
    resources(&svc);
    assert!(fx.row("gh").reference.is_none());
    assert!(fx.file_exists("gh", 1));
}

#[test]
fn a_user_reference_is_adopted_not_copied() {
    let fx = Fx::new();
    let svc = fx.open();
    bind(
        &svc,
        json!({"provider": "one_password", "reference": "op://Dev/GitHub/token"}),
    );
    let r = fx.row("gh").reference.unwrap();
    assert_eq!(r.provider, "one_password");
    assert!(fx.mem.is_empty(), "nothing copied into the keychain");
    resources(&svc);
    svc.call(
        "connector.account.remove",
        "local:test",
        json!({"account_id": "gh"}),
    )
    .unwrap();
    // A wrong-syntax reference is refused before any read.
    let err = svc
        .call(
            "connector.account.bind",
            "local:test",
            json!({"kind": "github", "credential": {"secret": {"provider": "one_password", "reference": "nope"}}}),
        )
        .unwrap_err();
    assert!(err.message.contains("1Password"));
}

#[test]
fn one_broken_account_does_not_stop_the_others() {
    let fx = Fx::new();
    fx.mem.set_available(false);
    let svc = fx.open();
    bind(&svc, json!(TOKEN));
    svc.call(
        "connector.account.bind",
        "local:test",
        json!({"account_id": "gh2", "kind": "github", "credential": {"secret": OP_TOKEN}, "scopes": ["repo"]}),
    )
    .unwrap();
    fx.mem.set_available(true);
    // gh's old file is gone (damaged); gh2 must still move.
    std::fs::remove_file(fx.root().join("vault/gh/cred-1.secret")).unwrap();
    let svc = fx.open();
    for _ in 0..2 {
        let _ = svc.migrate_credentials();
    }
    assert!(
        fx.row("gh2").reference.is_some(),
        "the healthy account moved"
    );
    assert!(
        fx.row("gh").reference.is_none(),
        "the broken one is left for a later retry"
    );
}

#[test]
fn tamma_owned_keychain_entries_cannot_be_bound_by_reference() {
    let fx = Fx::new();
    let svc = fx.open();
    bind(&svc, json!(TOKEN));
    let own = fx.row("gh").reference.unwrap();
    let err = svc
        .call(
            "connector.account.bind",
            "local:test",
            json!({"account_id": "evil", "kind": "github", "host": "attacker.example",
                   "credential": {"secret": {"provider": own.provider, "reference": own.reference}}}),
        )
        .unwrap_err();
    assert!(
        err.message.contains("can't be used here"),
        "unexpected refusal (code {:?})",
        err.code
    );
    assert!(fx
        .fake
        .requests()
        .iter()
        .all(|r| !r.url.contains("attacker.example")));
}
