//! Live registry of OS process IDs spawned for provider/agent turns and workflow tool runners.
//!
//! `tammad` consults this registry when verifying peer PIDs on governance/policy IPC calls so
//! no process descended from a launched provider or workflow runner can alter automation levels
//! or approve actions on the user's behalf.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Environment marker injected into every provider/agent process launched by `tammad`.
/// Governance CLI commands refuse to execute whenever this marker is present, regardless of TTY.
pub const AGENT_SESSION_ENV: &str = "TAMMA_AGENT_SESSION";

/// Per pid: how many guards hold it, the provider turn it was started for, and its start time
/// when registered ([`AgentPidRegistry::set_start_probe`]).
type PidEntries = HashMap<u32, (usize, Option<String>, Option<u64>)>;

/// Reads a process's start time (the probe's own units); `None` when the OS cannot say.
type StartProbe = Box<dyn Fn(u32) -> Option<u64> + Send + Sync>;

/// Refcounted registry of live provider/agent child OS process IDs.
///
/// Each `tammad` daemon instance owns its own [`AgentPidRegistry::new`] so multiple in-process
/// daemon instances (e.g. parallel integration tests) never leak tracked PIDs into each other.
/// Intentionally does NOT implement `Default` (and exposes no global fallback outside `#[cfg(test)]`)
/// so any new spawn site that forgets to thread the daemon's registry fails to compile instead of
/// failing open.
#[derive(Clone)]
pub struct AgentPidRegistry {
    pids: Arc<Mutex<PidEntries>>,
    /// Set by the first [`ensure_sealed`](Self::ensure_sealed) (every launch calls it) and
    /// never cleared, even when sealing failed.
    ever: Arc<AtomicBool>,
    /// The seal hook succeeded (or none is set): later launches skip it.
    sealed: Arc<AtomicBool>,
    seal_lock: Arc<Mutex<()>>,
    seal_hook: Arc<OnceLock<SealHook>>,
    start_probe: Arc<OnceLock<StartProbe>>,
    /// Lets a caller stop new launches for a moment ([`hold_launches`](Self::hold_launches)).
    gate: Arc<LaunchGate>,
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
            ever: Arc::new(AtomicBool::new(false)),
            sealed: Arc::new(AtomicBool::new(false)),
            seal_lock: Arc::new(Mutex::new(())),
            seal_hook: Arc::new(OnceLock::new()),
            start_probe: Arc::new(OnceLock::new()),
            gate: Arc::default(),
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

    /// Sets how a registered process's start time is read (at most one; later calls are
    /// ignored), so [`turn_if_started`](Self::turn_if_started) can tell a process from a later
    /// one that reuses its id.
    pub fn set_start_probe(&self, probe: impl Fn(u32) -> Option<u64> + Send + Sync + 'static) {
        let _ = self.start_probe.set(Box::new(probe));
    }

    /// The pre-launch step every agent process, terminal and provider turn takes **before**
    /// it starts: the first call runs the seal hook (an unattended data folder closes its
    /// setup); later calls return at once. On `Err` nothing may launch, and the next launch
    /// tries again.
    ///
    /// A no-op on the [`for_quiet_checks`](Self::for_quiet_checks) view.
    ///
    /// While a [`LaunchHold`] is held this waits for it to be released, so nothing launches
    /// while something that must not race a launch (clearing a tool's cache) runs.
    pub fn ensure_sealed(&self) -> std::io::Result<()> {
        self.gate.admit();
        self.seal()
    }

    fn seal(&self) -> std::io::Result<()> {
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
        let turn = CURRENT_TURN.with(|c| c.borrow().clone());
        let start = self.start_probe.get().and_then(|probe| probe(pid));
        {
            let mut map = self.pids.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map.entry(pid).or_insert((0, None, start));
            entry.0 += 1;
            if turn.is_some() {
                entry.1 = turn;
            }
        }
        // Backstop for a launch that skipped the pre-launch step: the PID is already tracked,
        // and `ever` is set even if sealing fails here, which keeps setup refused in memory.
        // The process already runs, so this never waits for a launch hold.
        self.gate.note_launch();
        let _ = self.seal();
        AgentPidGuard {
            pid,
            registry: self.clone(),
        }
    }

    /// Stops new launches until the returned hold is dropped: every launch's pre-launch step
    /// ([`ensure_sealed`](Self::ensure_sealed)) waits. Holds are taken one at a time.
    pub fn hold_launches(&self) -> LaunchHold {
        let mut state = self.gate.lock();
        while state.held {
            state = self
                .gate
                .changed
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
        state.held = true;
        LaunchHold {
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
            .and_then(|(_, t, _)| t.clone())
    }

    /// For a registered process that is still the one registered (its start time read then is
    /// `start`): `Some` with the provider turn it was started for, when known. `None` for an id
    /// not registered, or registered without a start time, or now used by a later process.
    pub fn turn_if_started(&self, pid: u32, start: u64) -> Option<Option<String>> {
        self.pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&pid)
            .filter(|(_, _, s)| *s == Some(start))
            .map(|(_, t, _)| t.clone())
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

#[derive(Debug, Default)]
struct LaunchGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    held: bool,
    /// When a launch last passed its pre-launch step.
    last_launch: Option<Instant>,
}

impl LaunchGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Waits out a hold, then notes the launch.
    fn admit(&self) {
        let mut state = self.lock();
        while state.held {
            state = self.changed.wait(state).unwrap_or_else(|p| p.into_inner());
        }
        state.last_launch = Some(Instant::now());
    }

    fn note_launch(&self) {
        self.lock().last_launch = Some(Instant::now());
    }
}

/// While held, nothing new launches through the registry (see
/// [`AgentPidRegistry::hold_launches`]).
#[derive(Debug)]
pub struct LaunchHold {
    registry: AgentPidRegistry,
}

impl LaunchHold {
    /// Whether no provider or agent process runs and none started within `settle`. A launch
    /// registers its process right after its pre-launch step; `settle` covers that gap, so a
    /// launch that passed the step just before the hold still counts as running.
    pub fn idle(&self, settle: Duration) -> bool {
        let recent = self
            .registry
            .gate
            .lock()
            .last_launch
            .is_some_and(|at| at.elapsed() < settle);
        !recent && self.registry.snapshot().is_empty()
    }
}

impl Drop for LaunchHold {
    fn drop(&mut self) {
        self.registry.gate.lock().held = false;
        self.registry.gate.changed.notify_all();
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
        if let Some((count, ..)) = map.get_mut(&self.pid) {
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
    fn a_launch_hold_stops_new_launches_and_sees_recent_ones() {
        let reg = AgentPidRegistry::new();
        let settle = Duration::from_secs(60);
        {
            let hold = reg.hold_launches();
            assert!(hold.idle(settle), "nothing ran yet");
            // A process that already started registers without waiting, and counts.
            let guard = reg.register(4_000_010);
            assert!(!hold.idle(settle));
            drop(guard);
            assert!(!hold.idle(settle), "it started within the settle time");
            assert!(hold.idle(Duration::ZERO));
            // A new launch waits until the hold is released.
            let (tx, rx) = std::sync::mpsc::channel();
            let launcher = reg.clone();
            let waiting = std::thread::spawn(move || {
                launcher.ensure_sealed().unwrap();
                tx.send(()).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
            // A second hold waits for the first too.
            let (htx, hrx) = std::sync::mpsc::channel();
            let holder = reg.clone();
            let second = std::thread::spawn(move || {
                let _hold = holder.hold_launches();
                htx.send(()).unwrap();
            });
            assert!(hrx.recv_timeout(Duration::from_millis(200)).is_err());
            drop(hold);
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            hrx.recv_timeout(Duration::from_secs(5)).unwrap();
            waiting.join().unwrap();
            second.join().unwrap();
        }
        assert!(
            !reg.hold_launches().idle(settle),
            "the launch was just admitted"
        );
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

    #[test]
    fn a_process_is_tied_to_its_turn_only_while_its_start_time_matches() {
        let reg = AgentPidRegistry::new();
        let (pid, unprobed) = (4_000_005, 4_000_006);
        // Registered before any probe: no start time, so never tied by one.
        let u = reg.register(unprobed);
        reg.set_start_probe(move |p| (p == pid).then_some(77));
        let g = {
            let _scope = enter_turn("turn-b");
            reg.register(pid)
        };
        assert_eq!(reg.turn_if_started(pid, 77), Some(Some("turn-b".into())));
        assert_eq!(
            reg.turn_if_started(pid, 78),
            None,
            "a later process with the id"
        );
        assert_eq!(reg.turn_if_started(unprobed, 77), None);
        drop((g, u));
        assert_eq!(reg.turn_if_started(pid, 77), None);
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
