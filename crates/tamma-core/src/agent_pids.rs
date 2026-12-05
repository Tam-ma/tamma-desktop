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
    /// Set by the first [`ensure_sealed`](Self::ensure_sealed) (every launch calls it) and
    /// never cleared, even when sealing failed.
    ever: Arc<AtomicBool>,
    /// The seal hook succeeded (or none is set): later launches skip it.
    sealed: Arc<AtomicBool>,
    seal_lock: Arc<Mutex<()>>,
    seal_hook: Arc<OnceLock<SealHook>>,
    /// False for the [`for_quiet_checks`](Self::for_quiet_checks) view: its launches are
    /// tracked like any other but never seal, and never count as an agent having run.
    seals: bool,
}

type SealHook = Box<dyn Fn() -> std::io::Result<()> + Send + Sync>;

impl std::fmt::Debug for AgentPidRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentPidRegistry")
            .field("pids", &self.pids)
            .field("ever_registered", &self.ever_registered())
            .field("sealed", &self.sealed.load(Ordering::SeqCst))
            .field("seals", &self.seals)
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
            sealed: Arc::new(AtomicBool::new(false)),
            seal_lock: Arc::new(Mutex::new(())),
            seal_hook: Arc::new(OnceLock::new()),
            seals: true,
        }
    }

    /// The same registry for a quiet check Tamma runs itself (a sign-in status command, a
    /// model list, a version check): no model, no prompt, no tools. Its processes are tracked
    /// (an agent check refuses them and their children while they run), but launching one
    /// never seals an unattended data folder nor counts as an agent having run. Never hand
    /// this view to anything that starts a turn, an agent or a terminal.
    pub fn for_quiet_checks(&self) -> Self {
        Self {
            seals: false,
            ..self.clone()
        }
    }

    /// Whether launches through this handle seal (false only for
    /// [`for_quiet_checks`](Self::for_quiet_checks)).
    pub fn seals(&self) -> bool {
        self.seals
    }

    /// Whether an agent launch or provider turn has ever begun here (live or since ended).
    pub fn ever_registered(&self) -> bool {
        self.ever.load(Ordering::SeqCst)
    }

    /// Sets the step [`ensure_sealed`](Self::ensure_sealed) runs before the first launch (at
    /// most one; later calls are ignored). Set it before anything can launch.
    pub fn set_seal_hook(&self, hook: impl Fn() -> std::io::Result<()> + Send + Sync + 'static) {
        let _ = self.seal_hook.set(Box::new(hook));
    }

    /// The pre-launch step every agent process, terminal and provider turn takes **before**
    /// it starts: the first call runs the seal hook (an unattended data folder closes its
    /// setup); later calls return at once. On `Err` nothing may launch, and the next launch
    /// tries again.
    ///
    /// A no-op on the [`for_quiet_checks`](Self::for_quiet_checks) view.
    pub fn ensure_sealed(&self) -> std::io::Result<()> {
        if !self.seals {
            return Ok(());
        }
        self.ever.store(true, Ordering::SeqCst);
        if self.sealed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let _guard = self.seal_lock.lock().unwrap_or_else(|p| p.into_inner());
        if self.sealed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(hook) = self.seal_hook.get() {
            hook()?;
        }
        self.sealed.store(true, Ordering::SeqCst);
        Ok(())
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
        {
            let mut map = self.pids.lock().unwrap_or_else(|p| p.into_inner());
            *map.entry(pid).or_insert(0) += 1;
        }
        // Backstop for a launch that skipped the pre-launch step: the PID is already tracked,
        // and `ever` is set even if sealing fails here, which keeps setup refused in memory.
        let _ = self.ensure_sealed();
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
    fn sealing_runs_once_before_launch_and_fails_closed() {
        use std::sync::atomic::AtomicUsize;
        let reg = AgentPidRegistry::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(true));
        let (r, f) = (runs.clone(), fail.clone());
        reg.set_seal_hook(move || {
            r.fetch_add(1, Ordering::SeqCst);
            if f.load(Ordering::SeqCst) {
                Err(std::io::Error::other("disk full"))
            } else {
                Ok(())
            }
        });
        assert!(!reg.ever_registered());
        // A failed seal refuses the launch, yet counts as a launch attempt.
        assert!(reg.ensure_sealed().is_err());
        assert!(reg.ever_registered());
        fail.store(false, Ordering::SeqCst);
        reg.ensure_sealed().unwrap();
        reg.clone().ensure_sealed().unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        drop(reg.register(4_000_003));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn register_tracks_the_pid_before_the_seal_hook_runs() {
        let reg = AgentPidRegistry::new();
        let seen = Arc::new(Mutex::new(None));
        let (r, s) = (reg.clone(), seen.clone());
        reg.set_seal_hook(move || {
            *s.lock().unwrap() = Some(r.contains(4_000_004));
            Ok(())
        });
        let guard = reg.register(4_000_004);
        assert_eq!(*seen.lock().unwrap(), Some(true));
        drop(guard);
        assert!(reg.ever_registered());
    }

    #[test]
    fn quiet_checks_are_tracked_but_never_seal() {
        use std::sync::atomic::AtomicUsize;
        let reg = AgentPidRegistry::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        reg.set_seal_hook(move || {
            r.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let quiet = reg.for_quiet_checks();
        assert!(!quiet.seals() && reg.seals());
        quiet.ensure_sealed().unwrap();
        let guard = quiet.register(4_000_005);
        // Tracked in the shared registry: an agent check refuses the process and its children.
        assert!(reg.contains(4_000_005));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(!reg.ever_registered());
        drop(guard);
        assert!(!reg.contains(4_000_005));
        // The full registry still seals on the first real launch.
        drop(reg.register(4_000_006));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(reg.ever_registered());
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

#[cfg(test)]
#[test]
fn global_helpers_share_the_guard_registration() {
    let guard = register(4_100_003);
    assert!(contains(guard.pid()));
    assert!(snapshot().contains(&guard.pid()));
    drop(guard);
    assert!(!contains(4_100_003));
}

#[cfg(test)]
#[path = "../tests/unit/interrupted_registration.rs"]
mod interrupted_registration;
