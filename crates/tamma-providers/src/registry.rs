//! Provider instance registry (D3-1 AC1).
//!
//! Instances are keyed by a case-folded immutable slug. Removal leaves a tombstone so historical
//! usage, lineage and ledger rows can never re-attach to a different account that later reuses
//! the name. Every mutation is compare-and-set on `config_generation`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::HubError;
use crate::ids::{Billing, DriverKind, ProviderInstanceId};
use crate::launch_env;
use crate::usage::PlanLimit;

/// Opaque reference to an instance-scoped secret. Carries no secret bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRef {
    /// Storage backend (`file`: owner-only file inside the instance's private profile).
    pub backend: String,
    /// The owning instance; resolution through any other instance fails.
    pub instance_id: ProviderInstanceId,
    /// Monotonic credential generation the secret was staged under.
    pub generation: u64,
}

/// How an instance obtains its credential. Absence means the official harness owns its own
/// login inside the isolated profile (subscription CLIs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum CredentialBinding {
    /// A secret stored in the instance vault.
    Vault { reference: CredentialRef },
    /// Explicit opt-in to read one named ambient variable at launch.
    AmbientEnv { var: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Active,
    /// Admission closed; helpers draining before credential cleanup.
    SignOutPending,
    /// The account needs an explicit re-login (a verified auth failure was observed).
    AuthRequired,
    /// Tombstone: the id is retired forever.
    Removed,
}

/// One configured account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderInstance {
    pub instance_id: ProviderInstanceId,
    pub driver: DriverKind,
    pub display_name: String,
    /// User-facing account label (e.g. `work`, `personal`).
    pub account_label: String,
    pub plan: String,
    pub billing: Billing,
    #[serde(default)]
    pub accent_color: Option<String>,
    pub enabled: bool,
    /// Model ids (`provider/model` or bare) this account can serve.
    #[serde(default)]
    pub models: Vec<String>,
    /// Non-secret adapter configuration, round-tripped verbatim.
    #[serde(default)]
    pub config: Value,
    /// Explicit non-secret environment overrides (validated against the deny list).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub credential: Option<CredentialBinding>,
    /// User-configured Tier-3 plan caps.
    #[serde(default)]
    pub plan_limits: Vec<PlanLimit>,
    pub config_generation: u64,
    pub credential_generation: u64,
    pub state: InstanceState,
    pub created_at_ms: i64,
    #[serde(default)]
    pub removed_at_ms: Option<i64>,
    /// Profile/credential cleanup still owed after removal (retryable).
    #[serde(default)]
    pub pending_cleanup: bool,
}

impl ProviderInstance {
    /// Whether routing may admit new work on this instance.
    pub fn admissible(&self) -> bool {
        self.enabled && self.state == InstanceState::Active && self.driver.is_known()
    }
}

/// Fields accepted when creating an instance.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSpec {
    pub instance_id: String,
    pub driver: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub billing: Option<Billing>,
    #[serde(default)]
    pub accent_color: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub config: Option<Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub plan_limits: Vec<PlanLimit>,
}

/// The persisted registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registry {
    /// Keyed by [`ProviderInstanceId::fold_key`].
    instances: BTreeMap<String, ProviderInstance>,
}

fn bounded(field: &str, value: &str, max: usize) -> Result<(), HubError> {
    if value.len() > max || value.chars().any(char::is_control) {
        return Err(HubError::invalid(format!(
            "`{field}` must be at most {max} bytes without control characters"
        )));
    }
    Ok(())
}

impl Registry {
    /// Validates and inserts a new instance. Ids colliding case-insensitively with any live or
    /// tombstoned instance are rejected.
    pub fn create(
        &mut self,
        spec: InstanceSpec,
        now_ms: i64,
    ) -> Result<&ProviderInstance, HubError> {
        let id = ProviderInstanceId::parse(&spec.instance_id)?;
        let driver = DriverKind::parse(&spec.driver)?;
        if let Some(existing) = self.instances.get(&id.fold_key()) {
            let why = if existing.state == InstanceState::Removed {
                "was removed and its id is retired (tombstone)"
            } else {
                "already exists"
            };
            return Err(HubError::conflict(format!(
                "provider instance `{}` {why}; ids are compared case-insensitively",
                existing.instance_id
            ))
            .with_data(serde_json::json!({"existing": existing.instance_id})));
        }
        let display_name = spec.display_name.unwrap_or_else(|| id.to_string());
        let account_label = spec.account.unwrap_or_default();
        let plan = spec.plan.unwrap_or_default();
        bounded("display_name", &display_name, 128)?;
        bounded("account", &account_label, 128)?;
        bounded("plan", &plan, 64)?;
        if spec.models.len() > 256 {
            return Err(HubError::invalid("at most 256 models per account"));
        }
        for m in &spec.models {
            if m.is_empty() {
                return Err(HubError::invalid("model ids must be non-empty"));
            }
            bounded("models[]", m, 128)?;
        }
        launch_env::validate_overrides(&spec.env)?;
        for limit in &spec.plan_limits {
            limit.validate()?;
        }
        // Unknown drivers round-trip as disabled configuration.
        let enabled = driver.is_known() && spec.enabled.unwrap_or(true);
        let instance = ProviderInstance {
            billing: spec.billing.unwrap_or_else(|| driver.default_billing()),
            instance_id: id.clone(),
            driver,
            display_name,
            account_label,
            plan,
            accent_color: spec.accent_color,
            enabled,
            models: spec.models,
            config: spec.config.unwrap_or(Value::Null),
            env: spec.env,
            credential: None,
            plan_limits: spec.plan_limits,
            config_generation: 1,
            credential_generation: 1,
            state: InstanceState::Active,
            created_at_ms: now_ms,
            removed_at_ms: None,
            pending_cleanup: false,
        };
        let key = id.fold_key();
        self.instances.insert(key.clone(), instance);
        self.instances
            .get(&key)
            .ok_or_else(|| HubError::internal("registry insert lost"))
    }

    /// Looks up an instance by id (case-insensitive), including tombstones.
    pub fn get(&self, id: &str) -> Option<&ProviderInstance> {
        self.instances.get(&id.to_ascii_lowercase())
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ProviderInstance> {
        self.instances.get_mut(&id.to_ascii_lowercase())
    }

    /// Looks up a non-removed instance or fails with `NotFound`.
    pub fn live(&self, id: &str) -> Result<&ProviderInstance, HubError> {
        match self.get(id) {
            Some(i) if i.state != InstanceState::Removed => Ok(i),
            _ => Err(HubError::not_found(format!(
                "unknown provider instance `{id}`"
            ))),
        }
    }

    pub fn live_mut(&mut self, id: &str) -> Result<&mut ProviderInstance, HubError> {
        match self.get_mut(id) {
            Some(i) if i.state != InstanceState::Removed => Ok(i),
            _ => Err(HubError::not_found(format!(
                "unknown provider instance `{id}`"
            ))),
        }
    }

    /// All instances in id order; tombstones only when asked.
    pub fn list(&self, include_removed: bool) -> Vec<&ProviderInstance> {
        self.instances
            .values()
            .filter(|i| include_removed || i.state != InstanceState::Removed)
            .collect()
    }

    /// Fails with `Conflict` when the caller observed an older generation.
    pub fn check_generation(&self, id: &str, expected: Option<u64>) -> Result<(), HubError> {
        let inst = self.live(id)?;
        match expected {
            Some(g) if g != inst.config_generation => Err(HubError::conflict(format!(
                "stale mutation: `{id}` is at generation {}, not {g}",
                inst.config_generation
            ))
            .with_data(serde_json::json!({"current_generation": inst.config_generation}))),
            _ => Ok(()),
        }
    }

    /// Retires an instance: closes admission, drops credential bindings and leaves a tombstone.
    /// Profile cleanup is the caller's job and is tracked by `pending_cleanup`.
    pub fn tombstone(
        &mut self,
        id: &str,
        expected: Option<u64>,
        now_ms: i64,
    ) -> Result<&ProviderInstance, HubError> {
        self.check_generation(id, expected)?;
        let inst = self.live_mut(id)?;
        inst.state = InstanceState::Removed;
        inst.enabled = false;
        inst.credential = None;
        inst.removed_at_ms = Some(now_ms);
        inst.pending_cleanup = true;
        inst.config_generation += 1;
        inst.credential_generation += 1;
        Ok(inst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(id: &str, driver: &str) -> InstanceSpec {
        InstanceSpec {
            instance_id: id.into(),
            driver: driver.into(),
            ..InstanceSpec::default()
        }
    }

    #[test]
    fn account_identity_and_update_conflicts() {
        let mut r = Registry::default();
        r.create(spec("claude-work", "claude"), 1).unwrap();
        r.create(spec("claude-personal", "claude"), 1).unwrap();
        // Two accounts, one driver, independent records.
        assert_eq!(r.list(false).len(), 2);
        // Case-colliding alias is rejected.
        let err = r.create(spec("Claude-Work", "claude"), 2).unwrap_err();
        assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
        // Stale generation is rejected.
        let err = r.tombstone("claude-work", Some(7), 3).unwrap_err();
        assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
        let removed = r.tombstone("claude-work", Some(1), 3).unwrap();
        assert_eq!(removed.state, InstanceState::Removed);
        assert!(removed.pending_cleanup);
        // Tombstone keeps history and blocks reuse.
        assert_eq!(r.list(false).len(), 1);
        assert_eq!(r.list(true).len(), 2);
        let err = r.create(spec("CLAUDE-work", "codex"), 4).unwrap_err();
        assert!(err.message.contains("retired"));
        assert!(r.live("claude-work").is_err());
    }

    #[test]
    fn unknown_driver_round_trips_disabled() {
        let mut r = Registry::default();
        let mut s = spec("future", "quantumAgent");
        s.enabled = Some(true);
        s.config = Some(serde_json::json!({"opaque": {"nested": [1, 2]}}));
        let inst = r.create(s, 1).unwrap().clone();
        assert!(!inst.enabled);
        assert!(!inst.admissible());
        let json = serde_json::to_string(&r).unwrap();
        let back: Registry = serde_json::from_str(&json).unwrap();
        let again = back.get("future").unwrap();
        assert_eq!(again.driver.wire(), "quantumAgent");
        assert_eq!(again.config["opaque"]["nested"][1], 2);
    }

    #[test]
    fn rejects_credential_overrides() {
        let mut r = Registry::default();
        let mut s = spec("api", "anthropicApi");
        s.env.insert("anthropic_api_key".into(), "x".into());
        assert!(r.create(s, 1).is_err());
    }
}
