//! Hidden account history: which account an id meant at any moment.
//!
//! Removing an account frees its id, so the id alone no longer names one account forever. Each
//! account has a random nonce and, once known, a history key (a salted hash of the provider and
//! the signed-in login, see [`crate::setup::account_key`]). Removed accounts are kept here as
//! past-account records, and key changes (signing a folder into another login) are logged.
//!
//! An id has at most one live account at a time, so an event (which carries the id and its
//! recorded time) belongs to exactly one account: the one whose `created_at..removed_at` window
//! contains it. Nothing here is ever shown in the UI or sent off this machine, and none of it
//! blocks reusing an id.

use serde::{Deserialize, Serialize};

use crate::registry::{ProviderInstance, Registry};

/// A removed account (history only; it never blocks reusing the id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastAccount {
    pub instance_id: String,
    /// `None` for accounts removed before nonces existed.
    #[serde(default)]
    pub instance_nonce: Option<String>,
    /// The key it last had, if one was ever known.
    #[serde(default)]
    pub account_key: Option<String>,
    pub created_at_ms: i64,
    pub removed_at_ms: i64,
}

/// An account's history key changed (first known, or the folder signed in to another login).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyChange {
    pub instance_id: String,
    pub instance_nonce: String,
    pub account_key: Option<String>,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHistory {
    #[serde(default)]
    pub past: Vec<PastAccount>,
    #[serde(default)]
    pub key_changes: Vec<KeyChange>,
}

/// The account an id meant at some moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAt {
    pub instance_nonce: Option<String>,
    /// Its history key at that moment (`None` while it was not yet known).
    pub account_key: Option<String>,
    /// Whether that account has since been removed.
    pub removed: bool,
}

impl AccountHistory {
    pub fn record_removed(&mut self, inst: &ProviderInstance, removed_at_ms: i64) {
        self.past.push(PastAccount {
            instance_id: inst.instance_id.to_string(),
            instance_nonce: (!inst.instance_nonce.is_empty()).then(|| inst.instance_nonce.clone()),
            account_key: inst.account_key.clone(),
            created_at_ms: inst.created_at_ms,
            removed_at_ms,
        });
    }

    pub fn record_key(&mut self, inst: &ProviderInstance, at_ms: i64) {
        self.key_changes.push(KeyChange {
            instance_id: inst.instance_id.to_string(),
            instance_nonce: inst.instance_nonce.clone(),
            account_key: inst.account_key.clone(),
            at_ms,
        });
    }

    fn key_at(&self, nonce: Option<&str>, at_ms: i64) -> Option<Option<String>> {
        let nonce = nonce?;
        self.key_changes
            .iter()
            .filter(|c| c.instance_nonce == nonce && c.at_ms <= at_ms)
            .max_by_key(|c| c.at_ms)
            .map(|c| c.account_key.clone())
    }

    /// The account `instance_id` meant at `at_ms`: a removed one whose lifetime contains it, or
    /// the live one once it existed.
    pub fn account_at(
        &self,
        registry: &Registry,
        instance_id: &str,
        at_ms: i64,
    ) -> Option<AccountAt> {
        if let Some(past) = self
            .past
            .iter()
            .filter(|p| p.instance_id.eq_ignore_ascii_case(instance_id))
            .find(|p| p.created_at_ms <= at_ms && at_ms < p.removed_at_ms)
        {
            let key = self
                .key_at(past.instance_nonce.as_deref(), at_ms)
                // Accounts removed before key changes were logged keep their last key.
                .unwrap_or_else(|| past.account_key.clone());
            return Some(AccountAt {
                instance_nonce: past.instance_nonce.clone(),
                account_key: key,
                removed: true,
            });
        }
        let live = registry.live(instance_id).ok()?;
        if at_ms < live.created_at_ms {
            return None;
        }
        Some(AccountAt {
            instance_nonce: Some(live.instance_nonce.clone()),
            account_key: self
                .key_at(Some(&live.instance_nonce), at_ms)
                .unwrap_or(None),
            removed: false,
        })
    }
}
