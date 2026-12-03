//! Live registry of OS process IDs spawned for provider/agent turns and workflow tool runners.
//!
//! `tammad` consults this registry when verifying peer PIDs on governance/policy IPC calls so
//! no process descended from a launched provider or workflow runner can alter automation levels
//! or approve actions on the user's behalf.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Environment marker injected into every provider/agent process launched by `tammad`.
/// Governance CLI commands refuse to execute whenever this marker is present, regardless of TTY.
pub const AGENT_SESSION_ENV: &str = "TAMMA_AGENT_SESSION";

/// Refcounted registry of live provider/agent child OS process IDs.
///
/// Each `tammad` daemon instance owns its own [`AgentPidRegistry::new`] so multiple in-process
/// daemon instances (e.g. parallel integration tests) never leak tracked PIDs into each other.
/// Intentionally does NOT implement `Default` (and exposes no global fallback outside `#[cfg(test)]`)
/// so any new spawn site that forgets to thread the daemon's registry fails to compile instead of
/// failing open.
#[derive(Clone)]
pub struct AgentPidRegistry {
    pids: Arc<Mutex<HashMap<u32, usize>>>,
    /// Set by the first [`register`](Self::register) and never cleared.
    ever: Arc<AtomicBool>,
    /// Runs once, inside the first `register` (before it returns).
    on_first: Arc<OnceLock<FirstHook>>,
}

type FirstHook = Box<dyn Fn() + Send + Sync>;

impl std::fmt::Debug for AgentPidRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentPidRegistry")
            .field("pids", &self.pids)
            .field("ever_registered", &self.ever_registered())
            .finish_non_exhaustive()
    }
}

impl AgentPidRegistry {
    /// Creates an isolated registry scoped to one daemon instance.
    ///
    /// A daemon should construct one registry in its `ServerState` and pass clones of that same
    /// handle to every process-spawning subsystem (rather than calling `new()` per subsystem).
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            pids: Arc::new(Mutex::new(HashMap::new())),
            ever: Arc::new(AtomicBool::new(false)),
            on_first: Arc::new(OnceLock::new()),
        }
    }

    /// Whether any agent process was ever registered here (live or since exited).
    pub fn ever_registered(&self) -> bool {
        self.ever.load(Ordering::SeqCst)
    }

    /// Sets `hook` to run inside the first [`register`](Self::register), before it returns
    /// (at most one hook; later calls are ignored). Runs at once when an agent already ran.
    pub fn on_first_register(&self, hook: impl Fn() + Send + Sync + 'static) {
        if self.on_first.set(Box::new(hook)).is_ok() && self.ever_registered() {
            if let Some(hook) = self.on_first.get() {
                hook();
            }
        }
    }

    /// Returns a process-global registry for unit tests inside `tamma-core`.
    #[cfg(test)]
    fn global() -> Self {
        static GLOBAL: OnceLock<AgentPidRegistry> = OnceLock::new();
        GLOBAL.get_or_init(Self::new).clone()
    }

    /// Records `pid` as a launched provider/agent process in this registry until the returned
    /// guard is dropped.
    pub fn register(&self, pid: u32) -> AgentPidGuard {
        if !self.ever.swap(true, Ordering::SeqCst) {
            if let Some(hook) = self.on_first.get() {
                hook();
            }
        }
        let mut map = self.pids.lock().unwrap_or_else(|p| p.into_inner());
        *map.entry(pid).or_insert(0) += 1;
        AgentPidGuard {
            pid,
            registry: self.clone(),
        }
    }

    /// Returns `true` if `pid` is currently registered in this registry.
    pub fn contains(&self, pid: u32) -> bool {
        self.pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&pid)
    }

    /// Snapshot of all currently registered provider/agent child PIDs in this registry.
    pub fn snapshot(&self) -> HashSet<u32> {
        self.pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .copied()
            .collect()
    }
}

/// RAII registration of one spawned provider/agent child PID.
///
/// Hold this guard until after the child process has been waited on / reaped so OS PID reuse
/// cannot collide with an active registration.
#[derive(Debug)]
pub struct AgentPidGuard {
    pid: u32,
    registry: AgentPidRegistry,
}

impl AgentPidGuard {
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for AgentPidGuard {
    fn drop(&mut self) {
        let mut map = self.registry.pids.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(count) = map.get_mut(&self.pid) {
            if *count <= 1 {
                map.remove(&self.pid);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Records `pid` in the test-only process-global registry until the returned guard is dropped.
#[cfg(test)]
pub fn register(pid: u32) -> AgentPidGuard {
    AgentPidRegistry::global().register(pid)
}

/// Returns `true` if `pid` is currently registered in the test-only process-global registry.
#[cfg(test)]
pub fn contains(pid: u32) -> bool {
    AgentPidRegistry::global().contains(pid)
}

/// Snapshot of all currently registered provider/agent child PIDs in the test-only global registry.
#[cfg(test)]
pub fn snapshot() -> HashSet<u32> {
    AgentPidRegistry::global().snapshot()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_registers_and_unregisters_with_refcounting() {
        let reg = AgentPidRegistry::new();
        let pid = 4_000_001;
        assert!(!reg.contains(pid));
        let g1 = reg.register(pid);
        assert!(reg.contains(pid));
        let g2 = reg.register(pid);
        assert!(reg.contains(pid));
        drop(g1);
        assert!(reg.contains(pid));
        drop(g2);
        assert!(!reg.contains(pid));
    }

    #[test]
    fn the_first_registration_runs_the_hook_once_and_is_remembered() {
        use std::sync::atomic::AtomicUsize;
        let reg = AgentPidRegistry::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        reg.on_first_register(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!reg.ever_registered());
        drop(reg.register(4_000_003));
        drop(reg.clone().register(4_000_004));
        assert!(reg.ever_registered());
        assert!(reg.snapshot().is_empty());
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // A hook set after an agent already ran runs at once.
        let late = AgentPidRegistry::new();
        drop(late.register(4_000_005));
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        late.on_first_register(move || {
            r.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn separate_registries_are_isolated() {
        let reg_a = AgentPidRegistry::new();
        let reg_b = AgentPidRegistry::new();
        let pid = 4_000_002;
        let _guard = reg_a.register(pid);
        assert!(reg_a.contains(pid));
        assert!(!reg_b.contains(pid));
        assert!(!contains(pid));
    }
}
