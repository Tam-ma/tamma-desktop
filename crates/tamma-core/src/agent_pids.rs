//! Live registry of OS process IDs spawned for provider/agent turns and workflow tool runners.
//!
//! `tammad` consults this registry when verifying peer PIDs on governance/policy IPC calls so
//! no process descended from a launched provider or workflow runner can alter automation levels
//! or approve actions on the user's behalf.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// Environment marker injected into every provider/agent process launched by `tammad`.
/// Governance CLI commands refuse to execute whenever this marker is present, regardless of TTY.
pub const AGENT_SESSION_ENV: &str = "TAMMA_AGENT_SESSION";

fn registry() -> &'static Mutex<HashMap<u32, usize>> {
    static PIDS: OnceLock<Mutex<HashMap<u32, usize>>> = OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// RAII registration of one spawned provider/agent child PID.
///
/// Hold this guard until after the child process has been waited on / reaped so OS PID reuse
/// cannot collide with an active registration.
#[derive(Debug)]
pub struct AgentPidGuard {
    pid: u32,
}

impl AgentPidGuard {
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for AgentPidGuard {
    fn drop(&mut self) {
        let mut map = registry().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(count) = map.get_mut(&self.pid) {
            if *count <= 1 {
                map.remove(&self.pid);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Records `pid` as a launched provider/agent process until the returned guard is dropped.
pub fn register(pid: u32) -> AgentPidGuard {
    let mut map = registry().lock().unwrap_or_else(|p| p.into_inner());
    *map.entry(pid).or_insert(0) += 1;
    AgentPidGuard { pid }
}

/// Returns `true` if `pid` is currently registered as a launched provider/agent process.
pub fn contains(pid: u32) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains_key(&pid)
}

/// Snapshot of all currently registered provider/agent child PIDs.
pub fn snapshot() -> HashSet<u32> {
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .keys()
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_registers_and_unregisters_with_refcounting() {
        let pid = 4_000_001;
        assert!(!contains(pid));
        let g1 = register(pid);
        assert!(contains(pid));
        let g2 = register(pid);
        assert!(contains(pid));
        drop(g1);
        assert!(contains(pid));
        drop(g2);
        assert!(!contains(pid));
    }
}
