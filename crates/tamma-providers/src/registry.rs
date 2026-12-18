//! Provider instance registry (D3-1 AC1).
//!
//! Instances are keyed by a case-folded slug. Removal frees the slug; generations never repeat
//! for a slug and each account has its own nonce, so historical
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

pub use tamma_core::protocol::AccountHome;

/// Account settings that change which program Tamma runs for an account, or how: its own
/// program, arguments, sign-in status or sign-in command, bridge, extension or home folder.
pub const LAUNCH_CONFIG_KEYS: &[&str] = &[
    "binary",
    "args",
    "auth_status_args",
    "login_args",
    "bridge_command",
    "mcp_extension",
    "node_binary",
    "user_home",
];

/// Whether an account's `config` sets any of [`LAUNCH_CONFIG_KEYS`].
pub fn has_launch_overrides(config: &Value) -> bool {
    LAUNCH_CONFIG_KEYS
        .iter()
        .any(|k| config.get(k).is_some_and(|v| !v.is_null()))
}

/// One configured account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderInstance {
    #[serde(default)]
    pub account_home: crate::registry::AccountHome,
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
    /// User-added models preserved across discovery.
    #[serde(default)]
    pub custom_models: Vec<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub discovered_at_ms: Option<i64>,
    #[serde(default)]
    pub catalog_builtin: bool,
    #[serde(default)]
    pub discovery_error: Option<String>,
    /// Non-secret adapter configuration, round-tripped verbatim.
    #[serde(default)]
    pub config: Value,
    /// Explicit non-secret environment overrides (validated against the deny list).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The agent's secret variables (API keys): names and where each value is kept in the
    /// system keychain. Never the value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_env: BTreeMap<String, crate::env_secrets::SecretEnvRef>,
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
    /// Hash of the identity this account folder is signed in to, as last seen by a sign-in
    /// status check. Never the raw email or user id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_identity: Option<AuthIdentity>,
    /// Random id of this one account, made when it is added. A removed account's id can be
    /// reused; this tells the two apart in history. Never shown in the UI.
    #[serde(default)]
    pub instance_nonce: String,
    /// Hidden history key: a salted hash of the provider and the signed-in login (or of the
    /// API key's fingerprint), or a random id for a tool that reports neither. `None` until it
    /// is known. Never shown in the UI, never sent off this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
}

/// The signed-in identity of an account folder, valid for one credential generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthIdentity {
    pub hash: String,
    pub credential_generation: u64,
}

impl ProviderInstance {
    /// Whether every check of this account runs only Tamma's built-in commands: the vendor's
    /// own program from the search path (or the reviewed recipe of a registry agent), with
    /// the built-in arguments and no variables of the account's own. Only then may a quiet
    /// check run without sealing an unattended data folder (#246); anything else could run a
    /// model, a prompt or another program.
    pub fn runs_builtin_commands(&self) -> bool {
        !has_launch_overrides(&self.config) && self.env.is_empty() && self.secret_env.is_empty()
    }

    /// Whether routing may admit new work on this instance.
    pub fn admissible(&self) -> bool {
        self.enabled && self.state == InstanceState::Active && self.driver.is_known()
    }

    /// The model this account runs when a route asks for `requested`: the requested model when
    /// non-blank, else the account's `default_model`, else `config.model`, else `None` when the
    /// account leaves the model choice to its CLI.
    pub fn effective_model<'a>(&'a self, requested: &'a str) -> Option<&'a str> {
        let non_empty = |s: &'a str| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        non_empty(requested)
            .or_else(|| self.default_model.as_deref().and_then(non_empty))
            .or_else(|| {
                self.config
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .and_then(non_empty)
            })
    }

    /// The keychain address of one of this account's secret variables.
    pub fn secret_key(&self, var: &str, generation: u64) -> crate::env_secrets::EnvSecretKey {
        crate::env_secrets::EnvSecretKey {
            account: self.instance_id.fold_key(),
            nonce: self.instance_nonce.clone(),
            var: var.to_owned(),
            generation,
        }
    }

    /// Keychain addresses of every secret variable this account has saved (a variable that
    /// points at a reference the person keeps elsewhere has none).
    pub fn secret_keys(&self) -> Vec<crate::env_secrets::EnvSecretKey> {
        self.secret_env
            .iter()
            .filter(|(_, r)| r.reference.is_none())
            .map(|(var, r)| self.secret_key(var, r.generation))
            .collect()
    }

    /// The signed-in identity hash, if it was seen for the current credentials.
    pub fn identity(&self) -> Option<&str> {
        self.auth_identity
            .as_ref()
            .filter(|a| a.credential_generation == self.credential_generation)
            .map(|a| a.hash.as_str())
    }
}

/// Fields accepted when creating an instance.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSpec {
    #[serde(default)]
    pub account_home: crate::registry::AccountHome,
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

/// Fields accepted when updating an existing provider instance.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceUpdateSpec {
    pub account_home: Option<AccountHome>,
    pub instance_id: String,
    #[serde(default)]
    pub expected_generation: Option<u64>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// `Some("")` clears the accent color; `Some("#rrggbb")` sets it; `None` leaves unchanged.
    #[serde(default)]
    pub accent_color: Option<String>,
    /// `Some("")` clears the custom binary path override; `Some(path)` sets `config.binary`.
    #[serde(default)]
    pub binary: Option<String>,
    #[serde(default)]
    pub models: Option<Vec<String>>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// The context window, in tokens, Tamma assumes for every model of this account:
    /// `Some(0)` clears it; `Some(n)` sets `config.context_tokens`; `None` leaves it unchanged.
    #[serde(default)]
    pub context_tokens: Option<u64>,
}

/// The persisted registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registry {
    /// Keyed by [`ProviderInstanceId::fold_key`].
    #[serde(deserialize_with = "load_accounts")]
    instances: BTreeMap<String, ProviderInstance>,
    /// Per id, the first generation a new account under that id may use: generations never
    /// repeat for an id, so work started for a removed account can never pass the checks of a
    /// new account that reuses its id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    generation_floor: BTreeMap<String, u64>,
}

fn load_accounts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ProviderInstance>, D::Error> {
    let rows = BTreeMap::<String, Value>::deserialize(deserializer)?;
    let mut accounts = Vec::with_capacity(rows.len());
    for (key, row) in rows {
        let legacy = row.get("account_home").is_none();
        let account: ProviderInstance =
            serde_json::from_value(row).map_err(serde::de::Error::custom)?;
        accounts.push((key, account, legacy));
    }
    accounts.sort_by_key(|(_, account, _)| account.created_at_ms);
    let mut last_removal = BTreeMap::<String, i64>::new();
    let mut result = BTreeMap::new();
    for (key, mut account, legacy) in accounts {
        let until = last_removal
            .entry(account.driver.wire())
            .or_insert(i64::MIN);
        if legacy && account.created_at_ms < *until {
            account.account_home = AccountHome::Isolated;
        }
        *until = (*until).max(account.removed_at_ms.unwrap_or(i64::MAX));
        result.insert(key, account);
    }
    Ok(result)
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
    /// instance are rejected.
    pub fn create(
        &mut self,
        spec: InstanceSpec,
        now_ms: i64,
    ) -> Result<&ProviderInstance, HubError> {
        let id = ProviderInstanceId::parse(&spec.instance_id)?;
        let driver = DriverKind::parse(&spec.driver)?;
        if let Some(existing) = self.instances.get(&id.fold_key()) {
            return Err(HubError::conflict(format!(
                "provider instance `{}` already exists; ids are compared case-insensitively",
                existing.instance_id
            ))
            .with_data(serde_json::json!({"existing": existing.instance_id})));
        }
        let first_generation = self
            .generation_floor
            .get(&id.fold_key())
            .copied()
            .unwrap_or(1)
            .max(1);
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
            account_home: spec.account_home,
            billing: spec.billing.unwrap_or_else(|| driver.default_billing()),
            instance_id: id.clone(),
            driver,
            display_name,
            account_label,
            plan,
            accent_color: spec.accent_color,
            enabled,
            custom_models: spec.models.clone(),
            default_model: None,
            discovered_at_ms: None,
            catalog_builtin: false,
            discovery_error: None,
            models: spec.models,
            config: spec.config.unwrap_or(Value::Null),
            env: spec.env,
            secret_env: BTreeMap::new(),
            credential: None,
            plan_limits: spec.plan_limits,
            config_generation: first_generation,
            credential_generation: first_generation,
            state: InstanceState::Active,
            created_at_ms: now_ms,
            removed_at_ms: None,
            pending_cleanup: false,
            auth_identity: None,
            instance_nonce: uuid::Uuid::new_v4().to_string(),
            account_key: None,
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

    /// Updates mutable display/runtime fields on a live instance (compare-and-set on
    /// `config_generation`).
    pub fn update(&mut self, spec: InstanceUpdateSpec) -> Result<&ProviderInstance, HubError> {
        self.check_generation(&spec.instance_id, spec.expected_generation)?;
        if let Some(name) = &spec.display_name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(HubError::invalid("`display_name` must not be empty"));
            }
            bounded("display_name", trimmed, 128)?;
        }
        if let Some(color) = &spec.accent_color {
            let trimmed = color.trim();
            if !trimmed.is_empty() {
                let hex_ok = trimmed.len() == 7
                    && trimmed.starts_with('#')
                    && trimmed.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit);
                if !hex_ok {
                    return Err(HubError::invalid(
                        "`accent_color` must be `#rrggbb` or empty to clear",
                    ));
                }
            }
        }
        if let Some(bin) = &spec.binary {
            let trimmed = bin.trim();
            if !trimmed.is_empty() {
                bounded("binary", trimmed, 1024)?;
                if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
                    return Err(HubError::invalid("`binary` must not contain `..`"));
                }
            }
        }
        if spec
            .context_tokens
            .is_some_and(|w| w > crate::suggestions::MAX_CONTEXT_TOKENS)
        {
            return Err(HubError::invalid(format!(
                "`context_tokens` must be at most {}",
                crate::suggestions::MAX_CONTEXT_TOKENS
            )));
        }
        if let Some(models) = &spec.models {
            if models.len() > 256 {
                return Err(HubError::invalid("at most 256 models per account"));
            }
            for m in models {
                if m.trim().is_empty() {
                    return Err(HubError::invalid("model ids must be non-empty"));
                }
                bounded("models[]", m.trim(), 128)?;
            }
        }
        let inst = self.live_mut(&spec.instance_id)?;
        let catalog = spec
            .models
            .map(|models| {
                models
                    .into_iter()
                    .map(|m| m.trim().to_owned())
                    .collect::<Vec<_>>()
            })
            .filter(|models| *models != inst.models)
            .map(|models| {
                let custom = inst
                    .custom_models
                    .iter()
                    .filter(|model| models.contains(model))
                    .chain(models.iter().filter(|model| !inst.models.contains(model)))
                    .cloned()
                    .collect::<Vec<_>>();
                (models, custom)
            });
        let (models, custom) = match &catalog {
            Some((models, custom)) => (models, custom),
            None => (&inst.models, &inst.custom_models),
        };
        let mut append_default = false;
        if let Some(model) = spec.default_model.as_deref().filter(|m| !m.is_empty()) {
            if !crate::probers::valid_model_id(model) {
                return Err(HubError::invalid(
                    "model IDs must be 1-128 bytes without control characters",
                ));
            }
            if inst.billing == Billing::Subscription {
                crate::drivers::harness::safe_token("model", model)
                    .map_err(|_| HubError::invalid("invalid CLI model ID"))?;
            }
            append_default = !models.iter().any(|m| m == model);
        }
        if (catalog.is_some() || append_default) && custom.len() + usize::from(append_default) > 256
        {
            return Err(HubError::invalid("at most 256 custom models per account"));
        }
        let mut changed = false;
        if let Some(home) = spec.account_home {
            if home != inst.account_home {
                inst.account_home = home;
                inst.credential_generation += 1;
                changed = true;
            }
        }
        if let Some(name) = spec.display_name {
            let trimmed = name.trim().to_owned();
            if inst.display_name != trimmed {
                inst.display_name = trimmed;
                changed = true;
            }
        }
        if let Some(enabled) = spec.enabled {
            let effective = inst.driver.is_known() && enabled;
            if inst.enabled != effective {
                inst.enabled = effective;
                changed = true;
            }
        }
        if let Some(color) = spec.accent_color {
            let trimmed = color.trim();
            let next = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_ascii_lowercase())
            };
            if inst.accent_color != next {
                inst.accent_color = next;
                changed = true;
            }
        }
        if let Some(bin) = spec.binary {
            let trimmed = bin.trim();
            let current = inst.config.get("binary").and_then(Value::as_str);
            if trimmed.is_empty() {
                if current.is_some() {
                    if let Some(obj) = inst.config.as_object_mut() {
                        obj.remove("binary");
                    }
                    changed = true;
                }
            } else if current != Some(trimmed) {
                if !inst.config.is_object() {
                    inst.config = serde_json::json!({});
                }
                if let Some(obj) = inst.config.as_object_mut() {
                    obj.insert("binary".into(), Value::String(trimmed.to_owned()));
                }
                changed = true;
            }
        }
        if let Some(window) = spec.context_tokens {
            let current = inst.config.get("context_tokens").cloned();
            let next = (window > 0).then(|| Value::from(window));
            if current != next {
                // A config that is not an object starts over as one.
                let mut obj = match std::mem::take(&mut inst.config) {
                    Value::Object(obj) => obj,
                    _ => serde_json::Map::new(),
                };
                match next {
                    Some(v) => obj.insert("context_tokens".into(), v),
                    None => obj.remove("context_tokens"),
                };
                inst.config = Value::Object(obj);
                changed = true;
            }
        }
        if let Some((models, custom)) = catalog {
            inst.models = models;
            inst.custom_models = custom;
            changed = true;
        }
        if let Some(model) = spec.default_model {
            if append_default {
                inst.custom_models.push(model.clone());
                inst.models.push(model.clone());
                changed = true;
            }
            let next = (!model.is_empty()).then_some(model);
            changed |= inst.default_model != next;
            inst.default_model = next;
        } else if inst
            .default_model
            .as_ref()
            .is_some_and(|m| !inst.models.contains(m))
        {
            inst.default_model = None;
            changed = true;
        }
        if changed {
            inst.config_generation += 1;
        }
        Ok(inst)
    }

    /// Removes an account and frees its id. Its generations are remembered so a new account
    /// under the same id starts above them. Profile cleanup is the caller's job.
    pub fn remove(
        &mut self,
        id: &str,
        expected: Option<u64>,
    ) -> Result<ProviderInstance, HubError> {
        self.check_generation(id, expected)?;
        let key = self.live(id)?.instance_id.fold_key();
        let inst = self
            .instances
            .remove(&key)
            .ok_or_else(|| HubError::internal("registry remove lost"))?;
        self.retire_generations(&key, &inst);
        Ok(inst)
    }

    fn retire_generations(&mut self, key: &str, inst: &ProviderInstance) {
        let next = inst.config_generation.max(inst.credential_generation) + 1;
        let floor = self.generation_floor.entry(key.to_owned()).or_insert(1);
        *floor = (*floor).max(next);
    }

    /// Upgrade from saved state where removal left a tombstone: takes the tombstones out (their
    /// ids become free) and returns them for the history. Live accounts get their nonce.
    pub(crate) fn take_tombstones(&mut self) -> Vec<ProviderInstance> {
        let keys: Vec<String> = self
            .instances
            .iter()
            .filter(|(_, i)| i.state == InstanceState::Removed)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for key in keys {
            if let Some(inst) = self.instances.remove(&key) {
                self.retire_generations(&key, &inst);
                out.push(inst);
            }
        }
        for inst in self.instances.values_mut() {
            if inst.instance_nonce.is_empty() {
                inst.instance_nonce = uuid::Uuid::new_v4().to_string();
            }
        }
        out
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
    fn legacy_additional_accounts_keep_their_private_login() {
        let mut registry = Registry::default();
        for (i, id) in ["first", "second", "explicit"].iter().enumerate() {
            registry.create(spec(id, "codex"), i as i64).unwrap();
        }
        let mut old = serde_json::to_value(registry).unwrap();
        for id in ["first", "second"] {
            old["instances"][id]
                .as_object_mut()
                .unwrap()
                .remove("account_home");
        }
        let migrated: Registry = serde_json::from_value(old).unwrap();
        assert_eq!(
            migrated.get("first").unwrap().account_home,
            AccountHome::System
        );
        assert_eq!(
            migrated.get("second").unwrap().account_home,
            AccountHome::Isolated
        );
        assert_eq!(
            migrated.get("explicit").unwrap().account_home,
            AccountHome::System
        );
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
        let err = r.remove("claude-work", Some(7)).unwrap_err();
        assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
        let removed = r.remove("claude-work", Some(1)).unwrap();
        assert_eq!(removed.instance_id.as_str(), "claude-work");
        // Removal frees the id; a new account under it starts above the old generations.
        assert_eq!(r.list(true).len(), 1);
        assert!(r.live("claude-work").is_err());
        let again = r.create(spec("CLAUDE-work", "codex"), 4).unwrap();
        assert_eq!(again.config_generation, 2);
        assert_eq!(again.credential_generation, 2);
        assert_ne!(again.instance_nonce, removed.instance_nonce);
        assert!(!again.instance_nonce.is_empty());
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
    fn secret_variables_round_trip_as_names_only() {
        let mut r = Registry::default();
        r.create(spec("glm", "acpRegistry:glm-acp-agent"), 1)
            .unwrap();
        let inst = r.get_mut("glm").unwrap();
        inst.secret_env.insert(
            "Z_AI_API_KEY".into(),
            crate::env_secrets::SecretEnvRef {
                backend: "os-keychain".into(),
                generation: 2,
                reference: None,
            },
        );
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(
            json["instances"]["glm"]["secret_env"],
            serde_json::json!({"Z_AI_API_KEY": {"backend": "os-keychain", "generation": 2}})
        );
        let back: Registry = serde_json::from_value(json.clone()).unwrap();
        let again = back.get("glm").unwrap();
        assert_eq!(again.secret_env["Z_AI_API_KEY"].generation, 2);
        let key = again.secret_key("Z_AI_API_KEY", 2);
        assert_eq!(key.account, "glm");
        assert_eq!(key.nonce, again.instance_nonce);
        // Saved before this field existed: no secret variables.
        let mut old = json;
        old["instances"]["glm"]
            .as_object_mut()
            .unwrap()
            .remove("secret_env");
        let legacy: Registry = serde_json::from_value(old).unwrap();
        assert!(legacy.get("glm").unwrap().secret_env.is_empty());
        // An account without any is saved without the field.
        let mut plain = Registry::default();
        plain.create(spec("other", "codex"), 1).unwrap();
        assert!(!serde_json::to_string(&plain)
            .unwrap()
            .contains("secret_env"));
    }

    #[test]
    fn rejects_credential_overrides() {
        let mut r = Registry::default();
        let mut s = spec("api", "anthropicApi");
        s.env.insert("anthropic_api_key".into(), "x".into());
        assert!(r.create(s, 1).is_err());
    }

    #[test]
    fn a_full_catalog_can_be_replaced_alongside_its_default() {
        let mut registry = Registry::default();
        let mut account = spec("work", "codex");
        account.models = (0..256).map(|n| format!("model-{n}")).collect();
        registry.create(account, 1).unwrap();

        let updated = registry
            .update(InstanceUpdateSpec {
                instance_id: "work".into(),
                models: Some(vec![" new ".into()]),
                default_model: Some("new".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.custom_models, ["new"]);
        assert_eq!(updated.models, ["new"]);
        assert_eq!(updated.default_model.as_deref(), Some("new"));
    }

    #[test]
    fn a_default_that_overflows_the_replacement_leaves_the_account_intact() {
        let mut registry = Registry::default();
        registry.create(spec("work", "codex"), 1).unwrap();
        let before = serde_json::to_value(&registry).unwrap();
        let err = registry
            .update(InstanceUpdateSpec {
                instance_id: "work".into(),
                models: Some((0..256).map(|n| format!("model-{n}")).collect()),
                default_model: Some("extra".into()),
                display_name: Some("Changed".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.message.contains("256 custom models"));
        assert_eq!(serde_json::to_value(&registry).unwrap(), before);
    }

    #[test]
    fn updates_display_enabled_accent_binary_and_models_with_cas() {
        let mut r = Registry::default();
        r.create(spec("claude-work", "claudeAgent"), 1).unwrap();
        let updated = r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                account_home: None,
                expected_generation: Some(1),
                default_model: None,
                display_name: Some("Claude Work".into()),
                enabled: Some(false),
                accent_color: Some("#2563EB".into()),
                binary: Some("/opt/homebrew/bin/claude".into()),
                models: Some(vec!["claude-sonnet-4-6".into()]),
                context_tokens: Some(32_768),
            })
            .unwrap();
        assert_eq!(updated.display_name, "Claude Work");
        assert!(!updated.enabled);
        assert_eq!(updated.accent_color.as_deref(), Some("#2563eb"));
        assert_eq!(
            updated.config.get("binary").and_then(Value::as_str),
            Some("/opt/homebrew/bin/claude")
        );
        assert_eq!(updated.models, vec!["claude-sonnet-4-6"]);
        assert_eq!(updated.config["context_tokens"], 32_768);
        assert_eq!(updated.config_generation, 2);

        // Stale generation is rejected.
        assert!(r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                expected_generation: Some(1),
                display_name: Some("Stale".into()),
                ..Default::default()
            })
            .is_err());

        // Invalid hex accent color is rejected.
        assert!(r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                expected_generation: Some(2),
                accent_color: Some("not-a-hex".into()),
                ..Default::default()
            })
            .is_err());

        // Empty strings clear accent color and binary override.
        let cleared = r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                expected_generation: Some(2),
                accent_color: Some("".into()),
                binary: Some("".into()),
                context_tokens: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cleared.accent_color, None);
        assert_eq!(cleared.config.get("binary"), None);
        assert_eq!(cleared.config.get("context_tokens"), None);
        assert_eq!(cleared.config_generation, 3);
        // Past the largest allowed window: refused, nothing changes.
        let err = r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                context_tokens: Some(u64::MAX),
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.message.contains("at most 10000000"), "{}", err.message);
        // The same window again changes nothing.
        let same = r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                context_tokens: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(same.config_generation, 3);
    }

    #[test]
    fn a_window_on_a_config_that_is_not_an_object_starts_one() {
        let mut r = Registry::default();
        r.create(spec("claude-work", "claudeAgent"), 1).unwrap();
        r.get_mut("claude-work").unwrap().config = Value::from("not an object");
        let updated = r
            .update(InstanceUpdateSpec {
                instance_id: "claude-work".into(),
                context_tokens: Some(32_768),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            updated.config,
            serde_json::json!({ "context_tokens": 32_768 })
        );
    }
}
