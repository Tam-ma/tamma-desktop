//! Single-owner attempt fencing and immutable binary version leases (D3-1 AC5, D3-4 AC3).
//!
//! * [`AttemptCoordinator`] guarantees at most one live provider attempt per workflow. Every
//!   attempt carries a fence `(workflow, generation, attempt_id)`; a callback whose fence no
//!   longer matches (the attempt was superseded or the workflow re-fenced) has no effect.
//! * [`InstallationManager`] stages harness binaries into immutable version directories,
//!   promotes a `current` pointer atomically, and hands out leases. A running helper keeps
//!   version A after B is promoted; collection only deletes versions that are neither current
//!   nor leased, and leases of dead owners are reconciled on restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::HubError;

/// Proof of attempt ownership handed to the dispatcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptFence {
    pub workflow_id: String,
    pub generation: u64,
    pub attempt_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActiveAttempt {
    pub attempt_id: String,
    pub instance_id: String,
    pub model: String,
    pub started_at_ms: i64,
}

#[derive(Debug, Default, Clone)]
struct Slot {
    generation: u64,
    active: Option<ActiveAttempt>,
}

/// In-memory coordinator (attempts do not survive a daemon restart; their budget holds do).
#[derive(Debug, Default)]
pub struct AttemptCoordinator {
    slots: BTreeMap<String, Slot>,
}

impl AttemptCoordinator {
    /// Admits a new attempt, failing with `Conflict` while another one is live.
    pub fn begin(
        &mut self,
        workflow_id: &str,
        instance_id: &str,
        model: &str,
        now_ms: i64,
    ) -> Result<AttemptFence, HubError> {
        let slot = self.slots.entry(workflow_id.to_owned()).or_default();
        if let Some(a) = &slot.active {
            return Err(HubError::conflict(format!(
                "workflow `{workflow_id}` already has a live attempt on `{}`",
                a.instance_id
            ))
            .with_data(serde_json::json!({"attempt_id": a.attempt_id})));
        }
        slot.generation += 1;
        let attempt_id = uuid::Uuid::now_v7().to_string();
        slot.active = Some(ActiveAttempt {
            attempt_id: attempt_id.clone(),
            instance_id: instance_id.to_owned(),
            model: model.to_owned(),
            started_at_ms: now_ms,
        });
        Ok(AttemptFence {
            workflow_id: workflow_id.to_owned(),
            generation: slot.generation,
            attempt_id,
        })
    }

    /// Whether `fence` still owns its workflow.
    pub fn validate(&self, fence: &AttemptFence) -> bool {
        self.slots.get(&fence.workflow_id).is_some_and(|s| {
            s.generation == fence.generation
                && s.active
                    .as_ref()
                    .is_some_and(|a| a.attempt_id == fence.attempt_id)
        })
    }

    /// Settles the owning attempt. A stale fence is rejected and changes nothing.
    pub fn finish(&mut self, fence: &AttemptFence) -> Result<(), HubError> {
        if !self.validate(fence) {
            return Err(HubError::conflict(
                "stale attempt callback: the attempt was superseded",
            ));
        }
        if let Some(slot) = self.slots.get_mut(&fence.workflow_id) {
            slot.active = None;
        }
        Ok(())
    }

    /// Fences the workflow: any live attempt becomes stale. Returns the new generation.
    pub fn fence(&mut self, workflow_id: &str) -> u64 {
        let slot = self.slots.entry(workflow_id.to_owned()).or_default();
        slot.generation += 1;
        slot.active = None;
        slot.generation
    }

    pub fn active(&self, workflow_id: &str) -> Option<&ActiveAttempt> {
        self.slots.get(workflow_id).and_then(|s| s.active.as_ref())
    }

    /// Workflows whose live attempt runs on `instance_id` (routed and pinned turns alike).
    pub fn workflows_on(&self, instance_id: &str) -> Vec<String> {
        self.slots
            .iter()
            .filter(|(_, s)| {
                s.active
                    .as_ref()
                    .is_some_and(|a| a.instance_id.eq_ignore_ascii_case(instance_id))
            })
            .map(|(wf, _)| wf.clone())
            .collect()
    }

    pub fn in_flight(&self, workflow_id: &str) -> bool {
        self.active(workflow_id).is_some()
    }
}

/// Identity of a lease owner: pid plus process birth marker so pid reuse is detected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerIdentity {
    pub pid: u32,
    pub birth: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryLease {
    pub lease_id: String,
    pub version: String,
    pub executable: PathBuf,
    pub digest: String,
    pub owner: OwnerIdentity,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct InstallState {
    current: Option<String>,
    /// version → sha256 digest of the executable.
    versions: BTreeMap<String, String>,
    leases: BTreeMap<String, BinaryLease>,
}

/// Immutable versioned installs for one driver under `providers/installations/<driver>/`.
#[derive(Debug)]
pub struct InstallationManager {
    root: PathBuf,
    binary_name: String,
    state: InstallState,
}

fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        && !v.starts_with('.')
}

fn digest_file(path: &Path) -> Result<String, HubError> {
    let bytes = std::fs::read(path)?;
    Ok(hex::encode(Sha256::digest(&bytes)))
}

impl InstallationManager {
    /// Opens (or creates) the install root and loads the persisted pointer and leases.
    pub fn open(root: PathBuf, binary_name: &str) -> Result<Self, HubError> {
        std::fs::create_dir_all(root.join("versions"))?;
        let state = match std::fs::read(root.join("install.json")) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => InstallState::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(InstallationManager {
            root,
            binary_name: binary_name.to_owned(),
            state,
        })
    }

    fn save(&self) -> Result<(), HubError> {
        crate::persist::write_atomic(&self.root.join("install.json"), &self.state)
    }

    fn version_exe(&self, version: &str) -> PathBuf {
        self.root
            .join("versions")
            .join(version)
            .join(&self.binary_name)
    }

    pub fn current(&self) -> Option<&str> {
        self.state.current.as_deref()
    }

    /// Stages `source` as an immutable `version`, verifies its digest and promotes it.
    pub fn install_and_promote(
        &mut self,
        version: &str,
        source: &Path,
    ) -> Result<String, HubError> {
        if !valid_version(version) {
            return Err(HubError::invalid(format!("invalid version `{version}`")));
        }
        if self.state.versions.contains_key(version) {
            return Err(HubError::conflict(format!(
                "version `{version}` is already installed (versions are immutable)"
            )));
        }
        let expected = digest_file(source)?;
        let staging = self.root.join(format!(".staging-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&staging)?;
        let staged = staging.join(&self.binary_name);
        std::fs::copy(source, &staged)?;
        if digest_file(&staged)? != expected {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(HubError::internal("staged binary failed verification"));
        }
        let final_dir = self.root.join("versions").join(version);
        std::fs::rename(&staging, &final_dir)?;
        self.state
            .versions
            .insert(version.to_owned(), expected.clone());
        self.state.current = Some(version.to_owned());
        self.save()?;
        Ok(expected)
    }

    /// Pins the current version for a new helper.
    pub fn acquire(&mut self, owner: OwnerIdentity) -> Result<BinaryLease, HubError> {
        let version = self
            .state
            .current
            .clone()
            .ok_or_else(|| HubError::not_found("no installed version"))?;
        let digest = self
            .state
            .versions
            .get(&version)
            .cloned()
            .unwrap_or_default();
        let lease = BinaryLease {
            lease_id: uuid::Uuid::now_v7().to_string(),
            executable: self.version_exe(&version),
            version,
            digest,
            owner,
        };
        self.state
            .leases
            .insert(lease.lease_id.clone(), lease.clone());
        self.save()?;
        Ok(lease)
    }

    pub fn release(&mut self, lease_id: &str) -> Result<bool, HubError> {
        let removed = self.state.leases.remove(lease_id).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    /// Drops leases whose owners are gone (restart reconciliation). Unknown owners stay leased.
    pub fn reconcile(&mut self, alive: impl Fn(&OwnerIdentity) -> bool) -> Result<usize, HubError> {
        let before = self.state.leases.len();
        self.state.leases.retain(|_, l| alive(&l.owner));
        let dropped = before - self.state.leases.len();
        if dropped > 0 {
            self.save()?;
        }
        Ok(dropped)
    }

    /// Deletes versions that are neither current nor leased. Returns the collected versions.
    pub fn collect(&mut self) -> Result<Vec<String>, HubError> {
        let leased: Vec<&str> = self
            .state
            .leases
            .values()
            .map(|l| l.version.as_str())
            .collect();
        let victims: Vec<String> = self
            .state
            .versions
            .keys()
            .filter(|v| {
                Some(v.as_str()) != self.state.current.as_deref() && !leased.contains(&v.as_str())
            })
            .cloned()
            .collect();
        for v in &victims {
            let _ = std::fs::remove_dir_all(self.root.join("versions").join(v));
            self.state.versions.remove(v);
        }
        if !victims.is_empty() {
            self.save()?;
        }
        Ok(victims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn competing_switch_and_late_callback() {
        let mut c = AttemptCoordinator::default();
        let f1 = c.begin("wf", "claude-work", "m", 1).unwrap();
        // A second attempt cannot start while the first is live.
        assert!(c.begin("wf", "codex-work", "m", 2).is_err());
        // A quota signal fences the workflow; the late callback has no effect.
        c.fence("wf");
        assert!(!c.validate(&f1));
        assert!(c.finish(&f1).is_err());
        let f2 = c.begin("wf", "codex-work", "m", 3).unwrap();
        assert!(c.validate(&f2));
        assert!(c.finish(&f1).is_err(), "stale fence still rejected");
        c.finish(&f2).unwrap();
        assert!(!c.in_flight("wf"));
        // Workflows are independent.
        c.begin("a", "x", "m", 1).unwrap();
        c.begin("b", "x", "m", 1).unwrap();
    }

    #[test]
    fn version_promote_lease_race() {
        let tmp = tempfile::tempdir().unwrap();
        let src_a = tmp.path().join("a.bin");
        let src_b = tmp.path().join("b.bin");
        std::fs::write(&src_a, b"version-a").unwrap();
        std::fs::write(&src_b, b"version-b").unwrap();
        let root = tmp.path().join("installs").join("claude");
        let owner = OwnerIdentity {
            pid: 42,
            birth: "boot-1".into(),
        };
        let mut m = InstallationManager::open(root.clone(), "claude").unwrap();
        m.install_and_promote("1.0.0", &src_a).unwrap();
        let lease_a = m.acquire(owner.clone()).unwrap();
        assert_eq!(lease_a.version, "1.0.0");
        m.install_and_promote("1.1.0", &src_b).unwrap();
        assert!(m.install_and_promote("1.1.0", &src_b).is_err(), "immutable");
        let lease_b = m.acquire(owner.clone()).unwrap();
        assert_eq!(lease_b.version, "1.1.0", "new calls start on B");
        // A is leased: not collected.
        assert!(m.collect().unwrap().is_empty());
        assert_eq!(std::fs::read(&lease_a.executable).unwrap(), b"version-a");

        // Restart: state survives; the dead owner's lease is reconciled, then A is collected.
        drop(m);
        let mut m = InstallationManager::open(root, "claude").unwrap();
        assert_eq!(m.current(), Some("1.1.0"));
        assert!(m.collect().unwrap().is_empty(), "leases persisted");
        let dropped = m.reconcile(|o| o.birth != "boot-1").unwrap();
        assert_eq!(dropped, 2);
        assert_eq!(m.collect().unwrap(), vec!["1.0.0".to_owned()]);
        assert!(!lease_a.executable.exists());
        assert!(lease_b.executable.exists(), "current is never collected");
        assert!(!m.release(&lease_b.lease_id).unwrap());
    }
}
