//! Live registry of OS process IDs spawned for provider/agent turns and workflow tool runners.
//!
//! `tammad` consults this registry when verifying peer PIDs on governance/policy IPC calls so
//! no process descended from a launched provider or workflow runner can alter automation levels
//! or approve actions on the user's behalf.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};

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
/// Per pid: how many guards hold it, and the provider turn it was started for.
type PidEntries = HashMap<u32, (usize, Option<String>)>;

#[derive(Debug, Clone)]
pub struct AgentPidRegistry {
    pids: Arc<Mutex<PidEntries>>,
}

thread_local! {
    static CURRENT_TURN: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// While held, processes registered on this thread are recorded as started for that turn.
#[derive(Debug)]
pub struct TurnScope {
    previous: Option<String>,
}

impl Drop for TurnScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_TURN.with(|c| *c.borrow_mut() = previous);
    }
}

/// Marks the current thread as running provider turn `turn_id` (see
/// [`AgentPidRegistry::turn_of`]).
pub fn enter_turn(turn_id: &str) -> TurnScope {
    let previous = CURRENT_TURN.with(|c| c.borrow_mut().replace(turn_id.to_owned()));
    TurnScope { previous }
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
        let turn = CURRENT_TURN.with(|c| c.borrow().clone());
        let mut map = self.pids.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(pid).or_insert((0, None));
        entry.0 += 1;
        if turn.is_some() {
            entry.1 = turn;
        }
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

    /// The provider turn a registered process was started for, when known.
    pub fn turn_of(&self, pid: u32) -> Option<String> {
        self.pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&pid)
            .and_then(|(_, t)| t.clone())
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
        if let Some((count, _)) = map.get_mut(&self.pid) {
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
    fn separate_registries_are_isolated() {
        let reg_a = AgentPidRegistry::new();
        let reg_b = AgentPidRegistry::new();
        let pid = 4_000_002;
        let _guard = reg_a.register(pid);
        assert!(reg_a.contains(pid));
        assert!(!reg_b.contains(pid));
        assert!(!contains(pid));
    }

    #[test]
    fn processes_remember_the_turn_they_were_started_for() {
        let reg = AgentPidRegistry::new();
        let (pid, other) = (4_000_003, 4_000_004);
        let g = {
            let _scope = enter_turn("turn-a");
            reg.register(pid)
        };
        let o = reg.register(other);
        assert_eq!(reg.turn_of(pid).as_deref(), Some("turn-a"));
        assert_eq!(reg.turn_of(other), None);
        assert_eq!(AgentPidRegistry::new().turn_of(pid), None, "per daemon");
        drop((g, o));
        assert_eq!(reg.turn_of(pid), None);
    }
}
