//! Listener identification and process-ancestry verification for local-host checks.
//!
//! Replaces the old `lsof`+`ps` port lister with a pluggable [`ListenerProbe`] trait:
//! - macOS: Darwin `libproc` (300 ms budget), falling back to `/usr/sbin/lsof` (2 s budget) on
//!   error/EPERM.
//! - Linux: `/proc/self/net/tcp{,6}` + `/proc/<pid>` (300 ms budget), falling back to
//!   `/usr/sbin/lsof` if available.
//! - Windows: fails closed until PR E adds `GetExtendedTcpTable` + Job Object ancestry.
//!
//! Implements:
//! - the **all-listeners and dual-stack rule** (exact address, same-family wildcard, `[::]`
//!   assumed to accept IPv4, both families for `localhost`, and no-listener -> unidentified);
//! - **ancestry from the run's agent PID** with start-time monotonicity (`parent <= child`) at
//!   every hop to catch reused PIDs;
//! - a **1-second full-record cache** of [`ProbeSnapshot`].

pub mod linux_procfs;
pub mod lsof_fallback;
#[cfg(target_os = "macos")]
mod macos_libproc;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Time budget for native OS probes (`libproc`, `procfs`, `GetExtendedTcpTable`).
pub const NATIVE_PROBE_BUDGET: Duration = Duration::from_millis(300);

/// Time budget for the `/usr/sbin/lsof` fallback probe.
pub const LSOF_PROBE_BUDGET: Duration = Duration::from_secs(2);

/// Time budget for decision-time DNS resolution.
pub const DNS_LOOKUP_BUDGET: Duration = Duration::from_secs(1);

/// How long one full [`ProbeSnapshot`] is cached for reuse within one approval burst.
const CACHE_TTL: Duration = Duration::from_secs(1);

/// Maximum parent-chain depth walked when checking ancestry.
const MAX_ANCESTRY_HOPS: usize = 64;

/// Which probe backend produced a lookup result (closed code for events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentBackend {
    Libproc,
    Procfs,
    Lsof,
    TcpTable,
    None,
}

impl IdentBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Libproc => "libproc",
            Self::Procfs => "procfs",
            Self::Lsof => "lsof",
            Self::TcpTable => "tcp_table",
            Self::None => "none",
        }
    }
}

/// Outcome of a listener lookup (closed code for events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentResult {
    Ok,
    Timeout,
    Denied,
    NoListener,
    Error,
}

impl IdentResult {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Timeout => "timeout",
            Self::Denied => "denied",
            Self::NoListener => "no_listener",
            Self::Error => "error",
        }
    }
}

/// Monotonic/wall-clock start time for PID-reuse verification.
///
/// Units are OS-specific (macOS: microseconds since Unix epoch from `proc_bsdinfo`; Linux:
/// kernel clock ticks since boot from `/proc/<pid>/stat` field 22). Comparisons are only made
/// between records produced by the same probe backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcStartTime(pub u64);

/// Anchor identifying a spawned process (`pid` + `start_time` recorded at spawn) to defend
/// against PID reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessAnchor {
    pub pid: u32,
    pub start_time: Option<ProcStartTime>,
}

impl ProcessAnchor {
    /// Creates an anchor with an explicit PID and start time (for tests and fixtures).
    pub const fn new(pid: u32, start_time: Option<ProcStartTime>) -> Self {
        Self { pid, start_time }
    }

    /// Captures `pid` and its current OS start time using `probe`.
    pub fn capture_with(pid: u32, probe: &dyn ListenerProbe) -> Self {
        let start_time = probe
            .process_info(pid, NATIVE_PROBE_BUDGET)
            .and_then(|p| p.start_time);
        Self { pid, start_time }
    }

    /// Captures `pid` and its current OS start time using [`OsListenerProbe`].
    pub fn capture(pid: u32) -> Self {
        Self::capture_with(pid, &OsListenerProbe)
    }

    /// Anchor for the current daemon process (`std::process::id()`).
    pub fn current_process() -> Self {
        Self::capture(std::process::id())
    }
}

/// Thread-safe slot holding the spawned agent process's [`ProcessAnchor`] for one live turn.
#[derive(Clone, Default)]
pub struct TurnAnchorSlot(Arc<Mutex<Option<ProcessAnchor>>>);

impl std::fmt::Debug for TurnAnchorSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnAnchorSlot")
            .field("recorded", &self.get().is_some())
            .finish()
    }
}

impl TurnAnchorSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Captures and stores `pid` + start time via [`ProcessAnchor::capture`].
    pub fn record(&self, pid: u32) {
        self.set(ProcessAnchor::capture(pid));
    }

    /// Stores an explicit [`ProcessAnchor`] (for tests or pre-captured anchors).
    pub fn set(&self, anchor: ProcessAnchor) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(anchor);
        }
    }

    pub fn get(&self) -> Option<ProcessAnchor> {
        self.0.lock().ok().and_then(|g| *g)
    }
}

/// Kernel-sourced metadata for one OS process. Kept strictly local; never emitted in events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: Option<u32>,
    pub start_time: Option<ProcStartTime>,
    pub exe: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
}

/// One TCP listening socket and its owning process metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerRecord {
    pub local_addr: IpAddr,
    pub port: u16,
    pub pid: u32,
    pub process: Option<ProcessInfo>,
}

/// Full listener snapshot cached for 1 second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeSnapshot {
    pub backend: IdentBackend,
    pub result: IdentResult,
    pub listeners: Vec<ListenerRecord>,
    pub processes: HashMap<u32, ProcessInfo>,
}

/// Target address a URL connects to, before applying the all-listeners & dual-stack rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetAddr {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    /// `localhost` — could connect over either IPv4 (`127.0.0.1`) or IPv6 (`::1`).
    Localhost,
}

/// Result of resolving every qualifying listener for a `(TargetAddr, port)` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetLookup {
    pub backend: IdentBackend,
    pub result: IdentResult,
    pub listeners: Vec<ListenerRecord>,
}

/// Abstraction over OS socket & process inspection.
pub trait ListenerProbe: std::fmt::Debug + Send + Sync {
    /// Lists all visible TCP listening sockets and their process metadata within `budget`.
    fn snapshot(&self, budget: Duration) -> ProbeSnapshot;

    /// Queries metadata for a single PID (used for ancestor hops not already in `snapshot`).
    fn process_info(&self, pid: u32, budget: Duration) -> Option<ProcessInfo>;

    /// Whether nothing is bound to TCP `port` on any local address right now, checked live and
    /// never from `snapshot` ([`crate::local_service::port_unbound_now`]).
    fn port_unbound_now(&self, port: u16) -> bool {
        crate::local_service::port_unbound_now(port)
    }
}

/// Whether `pid` is a zombie: it has ended and waits for its parent to collect it, so it runs
/// no code and holds its id only until then. `None` when the OS cannot say (Windows).
pub fn process_is_zombie(pid: u32) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        macos_libproc::is_zombie(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux_procfs::is_zombie(pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// The processes of group `group` that are not zombies (a zombie runs no code and only waits to
/// be collected). `None` when the OS cannot say (Windows, or the process list could not be
/// read): never an empty group on a guess.
pub fn process_group_members(group: u32) -> Option<Vec<u32>> {
    #[cfg(target_os = "macos")]
    {
        macos_libproc::group_members(group)
    }
    #[cfg(target_os = "linux")]
    {
        linux_procfs::group_members(group)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = group;
        None
    }
}

/// An id of this boot of the machine: a process id and start time recorded under another boot
/// never name a process now. Linux: `/proc/sys/kernel/random/boot_id`; macOS: the kernel's
/// boot time. `None` when it cannot be read (Windows).
pub fn boot_id() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos_libproc::boot_id()
    }
    #[cfg(target_os = "linux")]
    {
        linux_procfs::boot_id()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Production OS probe:
/// - macOS: Darwin `libproc` (300 ms), falling back to `/usr/sbin/lsof` (2 s) on error/EPERM;
/// - Linux: `/proc` (300 ms), falling back to `/usr/sbin/lsof` (2 s) on error/EPERM;
/// - Windows/other: fail-closed stub (`IdentBackend::None`, `IdentResult::Error`) until PR E.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsListenerProbe;

impl ListenerProbe for OsListenerProbe {
    fn snapshot(&self, budget: Duration) -> ProbeSnapshot {
        #[cfg(target_os = "macos")]
        {
            let native_deadline = Instant::now() + budget.min(NATIVE_PROBE_BUDGET);
            let snap = macos_libproc::snapshot(native_deadline);
            if snap.result == IdentResult::Ok {
                return snap;
            }
            // Fall back to `/usr/sbin/lsof` on error or EPERM (never on timeout, or keep
            // fail-closed if lsof also fails).
            if matches!(snap.result, IdentResult::Denied | IdentResult::Error) {
                let lsof_deadline = Instant::now() + LSOF_PROBE_BUDGET;
                let fb = lsof_fallback::snapshot(lsof_deadline);
                if fb.result == IdentResult::Ok {
                    return fb;
                }
            }
            snap
        }
        #[cfg(target_os = "linux")]
        {
            let native_deadline = Instant::now() + budget.min(NATIVE_PROBE_BUDGET);
            let snap = linux_procfs::snapshot(native_deadline);
            if snap.result == IdentResult::Ok {
                return snap;
            }
            if matches!(snap.result, IdentResult::Denied | IdentResult::Error) {
                let lsof_deadline = Instant::now() + LSOF_PROBE_BUDGET;
                let fb = lsof_fallback::snapshot(lsof_deadline);
                if fb.result == IdentResult::Ok {
                    return fb;
                }
            }
            snap
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = budget;
            ProbeSnapshot {
                backend: IdentBackend::None,
                result: IdentResult::Error,
                listeners: Vec::new(),
                processes: HashMap::new(),
            }
        }
    }

    fn process_info(&self, pid: u32, budget: Duration) -> Option<ProcessInfo> {
        #[cfg(target_os = "macos")]
        {
            let _ = budget;
            macos_libproc::process_info(pid)
                .or_else(|| lsof_fallback::process_info_ps(pid, Instant::now() + LSOF_PROBE_BUDGET))
        }
        #[cfg(target_os = "linux")]
        {
            let _ = budget;
            linux_procfs::process_info(pid)
                .or_else(|| lsof_fallback::process_info_ps(pid, Instant::now() + LSOF_PROBE_BUDGET))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (pid, budget);
            None
        }
    }
}

/// Deterministic in-memory [`ListenerProbe`] for unit and integration tests (no Docker or OS
/// syscalls required). Its live port check reads its own table too: a port is bound when one of
/// its listeners, or one of its unseen sockets ([`FakeProbe::with_unseen_socket`]), holds it.
#[derive(Debug, Clone)]
pub struct FakeProbe {
    pub backend: IdentBackend,
    pub result: IdentResult,
    pub listeners: Vec<ListenerRecord>,
    pub processes: HashMap<u32, ProcessInfo>,
    /// Ports held by a socket the snapshot does not list (another user's or root's listener,
    /// which macOS `libproc` is refused), so only the live check finds them bound.
    pub unseen_sockets: BTreeSet<u16>,
}

impl FakeProbe {
    pub fn new(backend: IdentBackend) -> Self {
        Self {
            backend,
            result: IdentResult::Ok,
            listeners: Vec::new(),
            processes: HashMap::new(),
            unseen_sockets: BTreeSet::new(),
        }
    }

    pub fn failing(backend: IdentBackend, result: IdentResult) -> Self {
        Self {
            backend,
            result,
            listeners: Vec::new(),
            processes: HashMap::new(),
            unseen_sockets: BTreeSet::new(),
        }
    }

    pub fn with_process(mut self, info: ProcessInfo) -> Self {
        self.processes.insert(info.pid, info);
        self
    }

    /// A socket on `port` that the snapshot does not list: the live check finds the port bound.
    pub fn with_unseen_socket(mut self, port: u16) -> Self {
        self.unseen_sockets.insert(port);
        self
    }

    pub fn with_listener(mut self, local_addr: IpAddr, port: u16, pid: u32) -> Self {
        let process = self.processes.get(&pid).cloned();
        self.listeners.push(ListenerRecord {
            local_addr,
            port,
            pid,
            process,
        });
        self
    }
}

impl ListenerProbe for FakeProbe {
    fn snapshot(&self, _budget: Duration) -> ProbeSnapshot {
        let listeners = self
            .listeners
            .iter()
            .map(|l| ListenerRecord {
                local_addr: l.local_addr,
                port: l.port,
                pid: l.pid,
                process: l
                    .process
                    .clone()
                    .or_else(|| self.processes.get(&l.pid).cloned()),
            })
            .collect();
        ProbeSnapshot {
            backend: self.backend,
            result: self.result,
            listeners,
            processes: self.processes.clone(),
        }
    }

    fn process_info(&self, pid: u32, _budget: Duration) -> Option<ProcessInfo> {
        self.processes.get(&pid).cloned()
    }

    fn port_unbound_now(&self, port: u16) -> bool {
        !self.unseen_sockets.contains(&port) && !self.listeners.iter().any(|l| l.port == port)
    }
}

/// 1-second cache of full [`ProbeSnapshot`] records.
#[derive(Debug, Default)]
pub struct SnapshotCache {
    entry: Mutex<Option<(Instant, ProbeSnapshot)>>,
}

impl SnapshotCache {
    pub const fn new() -> Self {
        Self {
            entry: Mutex::new(None),
        }
    }

    pub fn get_or_refresh(&self, probe: &dyn ListenerProbe, budget: Duration) -> ProbeSnapshot {
        if let Ok(guard) = self.entry.lock() {
            if let Some((at, snap)) = guard.as_ref() {
                if at.elapsed() < CACHE_TTL {
                    return snap.clone();
                }
            }
        }
        let snap = probe.snapshot(budget);
        if let Ok(mut guard) = self.entry.lock() {
            *guard = Some((Instant::now(), snap.clone()));
        }
        snap
    }

    #[cfg(test)]
    pub fn clear(&self) {
        if let Ok(mut guard) = self.entry.lock() {
            *guard = None;
        }
    }
}

static GLOBAL_CACHE: SnapshotCache = SnapshotCache::new();

/// Returns a cached (1 s TTL) full [`ProbeSnapshot`] from [`OsListenerProbe`].
pub fn cached_os_snapshot() -> ProbeSnapshot {
    GLOBAL_CACHE.get_or_refresh(&OsListenerProbe, NATIVE_PROBE_BUDGET)
}

/// Returns `true` if a TCP socket listening on `(listener_addr, listener_port)` could accept a
/// connection sent to `(target, target_port)` under the all-listeners and dual-stack rule:
/// - exact address match;
/// - wildcard of the same family (`0.0.0.0` for v4, `::` for v6);
/// - for an IPv4 target, `[::]` wildcard (always assumed to accept v4 because `IPV6_V6ONLY`
///   cannot be read reliably across processes);
/// - for `localhost`, check both families (`127.0.0.1` + `::1` + wildcards).
pub fn socket_can_accept(
    listener_addr: IpAddr,
    listener_port: u16,
    target: TargetAddr,
    target_port: u16,
) -> bool {
    if listener_port != target_port {
        return false;
    }

    let v4_matches = |l_addr: IpAddr, t_v4: Ipv4Addr| -> bool {
        match l_addr {
            IpAddr::V4(l_v4) => {
                l_v4 == t_v4
                    || l_v4.is_unspecified()
                    || (t_v4.is_unspecified() && l_v4.is_loopback())
            }
            IpAddr::V6(l_v6) => {
                // Assume `[::]` wildcard accepts IPv4 (V6ONLY cannot be read).
                if l_v6.is_unspecified() {
                    return true;
                }
                if let Some(mapped) = l_v6.to_ipv4_mapped() {
                    return mapped == t_v4
                        || mapped.is_unspecified()
                        || (t_v4.is_unspecified() && mapped.is_loopback());
                }
                false
            }
        }
    };

    let v6_matches = |l_addr: IpAddr, t_v6: Ipv6Addr| -> bool {
        if let Some(mapped) = t_v6.to_ipv4_mapped() {
            return v4_matches(l_addr, mapped);
        }
        match l_addr {
            IpAddr::V6(l_v6) => {
                l_v6 == t_v6
                    || l_v6.is_unspecified()
                    || (t_v6.is_unspecified() && l_v6.is_loopback())
            }
            IpAddr::V4(_) => false,
        }
    };

    match target {
        TargetAddr::V4(t_v4) => v4_matches(listener_addr, t_v4),
        TargetAddr::V6(t_v6) => v6_matches(listener_addr, t_v6),
        TargetAddr::Localhost => {
            v4_matches(listener_addr, Ipv4Addr::LOCALHOST)
                || v6_matches(listener_addr, Ipv6Addr::LOCALHOST)
        }
    }
}

/// Finds **every** listening socket in `snapshot` that could accept a connection to
/// `(target, port)`. Returns `IdentResult::NoListener` when no socket matches (fail closed:
/// Docker can DNAT with no host listener).
pub fn listeners_for_target(
    snapshot: &ProbeSnapshot,
    target: TargetAddr,
    port: u16,
) -> TargetLookup {
    if snapshot.result != IdentResult::Ok {
        return TargetLookup {
            backend: snapshot.backend,
            result: snapshot.result,
            listeners: Vec::new(),
        };
    }
    let matched: Vec<ListenerRecord> = snapshot
        .listeners
        .iter()
        .filter(|l| socket_can_accept(l.local_addr, l.port, target, port))
        .cloned()
        .collect();
    if matched.is_empty() {
        return TargetLookup {
            backend: snapshot.backend,
            result: IdentResult::NoListener,
            listeners: Vec::new(),
        };
    }
    TargetLookup {
        backend: snapshot.backend,
        result: IdentResult::Ok,
        listeners: matched,
    }
}

/// Verifies that `child_pid` descends from `anchor` (or equals `anchor`), checking
/// `parent.start_time <= child.start_time` at every hop and exact `anchor.start_time` at the
/// anchor to defeat PID reuse.
pub fn descends_from_anchor(
    child_pid: u32,
    anchor: ProcessAnchor,
    snapshot: &ProbeSnapshot,
    probe: &dyn ListenerProbe,
    budget: Duration,
) -> bool {
    if child_pid == 0 || anchor.pid == 0 {
        return false;
    }
    let deadline = Instant::now() + budget;
    let lookup = |pid: u32| -> Option<ProcessInfo> {
        if let Some(p) = snapshot.processes.get(&pid) {
            return Some(p.clone());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return None;
        }
        probe.process_info(pid, rem)
    };

    let Some(mut cur) = lookup(child_pid) else {
        return false;
    };
    let require_start_times = anchor.start_time.is_some();
    let mut visited = HashSet::new();
    visited.insert(cur.pid);

    for _ in 0..MAX_ANCESTRY_HOPS {
        if cur.pid == anchor.pid {
            return match anchor.start_time {
                Some(expected) => cur.start_time == Some(expected),
                None => true,
            };
        }
        if cur.ppid == 0 || cur.ppid == cur.pid || !visited.insert(cur.ppid) {
            return false;
        }
        let Some(parent) = lookup(cur.ppid) else {
            return false;
        };
        match (parent.start_time, cur.start_time) {
            (Some(p_start), Some(c_start)) => {
                if p_start > c_start {
                    // Parent started AFTER child -> PID was reused.
                    return false;
                }
            }
            _ if require_start_times => {
                // Missing start time when anchor enforces start-time verification -> fail closed.
                return false;
            }
            _ => {}
        }
        cur = parent;
    }
    false
}

/// Whether a command mentions a loopback or local address that requires listener lookup.
pub fn mentions_loopback(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.contains("localhost")
        || lower.contains("127.")
        || lower.contains("[::1]")
        || lower.contains("0.0.0.0")
        || lower.contains("[::]")
        || lower.contains("::ffff:")
        || lower.contains("--unix-socket")
        || lower.contains("--abstract-unix-socket")
}

/// Returns whether `dir` is inside `root` or `scratch` (canonicalizing when present on disk).
pub fn path_inside(dir: &Path, root: &Path, scratch: Option<&Path>) -> bool {
    let canon_dir = tamma_core::paths::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let canon_root = tamma_core::paths::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if canon_dir.starts_with(&canon_root) {
        return true;
    }
    if let Some(s) = scratch {
        let canon_s = tamma_core::paths::canonicalize(s).unwrap_or_else(|_| s.to_path_buf());
        if canon_dir.starts_with(&canon_s) {
            return true;
        }
    }
    false
}

/// Computes exact loopback `(address / family, port)` targets owned exclusively by `anchor`
/// (descends from `anchor` with start-time verification, started at or after `anchor.start_time`,
/// and `cwd` inside `root` or `scratch`) under the all-listeners & dual-stack rule.
pub fn run_owned_targets_with(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    root: &Path,
    scratch: Option<&Path>,
    anchor: ProcessAnchor,
) -> Vec<tamma_decide::matrix::RunListenerTarget> {
    use tamma_decide::matrix::RunListenerTarget;

    if snapshot.result != IdentResult::Ok {
        return Vec::new();
    }

    let is_run_rec = |rec: &ListenerRecord| -> bool {
        let Some(ref proc_info) = rec.process else {
            return false;
        };
        let Some(ref cwd) = proc_info.cwd else {
            return false;
        };
        if let (Some(a_start), Some(l_start)) = (anchor.start_time, proc_info.start_time) {
            if l_start < a_start {
                return false;
            }
        }
        path_inside(cwd, root, scratch)
            && descends_from_anchor(rec.pid, anchor, snapshot, probe, NATIVE_PROBE_BUDGET)
    };

    let mut ports: BTreeSet<u16> = BTreeSet::new();
    let mut v4_targets: BTreeSet<(Ipv4Addr, u16)> = BTreeSet::new();
    for l in &snapshot.listeners {
        match l.local_addr {
            IpAddr::V4(v4) if v4.is_loopback() => {
                ports.insert(l.port);
                v4_targets.insert((v4, l.port));
            }
            IpAddr::V4(v4) if v4.is_unspecified() => {
                ports.insert(l.port);
                v4_targets.insert((Ipv4Addr::LOCALHOST, l.port));
            }
            IpAddr::V6(v6) if v6.is_loopback() => {
                ports.insert(l.port);
            }
            IpAddr::V6(v6) if v6.is_unspecified() => {
                ports.insert(l.port);
                v4_targets.insert((Ipv4Addr::LOCALHOST, l.port));
            }
            _ => {}
        }
    }

    let mut owned = Vec::new();
    for (v4, port) in v4_targets {
        let lookup = listeners_for_target(snapshot, TargetAddr::V4(v4), port);
        if lookup.result == IdentResult::Ok
            && !lookup.listeners.is_empty()
            && lookup.listeners.iter().all(is_run_rec)
        {
            owned.push(RunListenerTarget::V4(v4, port));
        }
    }
    for port in ports {
        let v6_lookup = listeners_for_target(snapshot, TargetAddr::V6(Ipv6Addr::LOCALHOST), port);
        if v6_lookup.result == IdentResult::Ok
            && !v6_lookup.listeners.is_empty()
            && v6_lookup.listeners.iter().all(is_run_rec)
        {
            owned.push(RunListenerTarget::V6(Ipv6Addr::LOCALHOST, port));
        }
        let lo_lookup = listeners_for_target(snapshot, TargetAddr::Localhost, port);
        if lo_lookup.result == IdentResult::Ok
            && !lo_lookup.listeners.is_empty()
            && lo_lookup.listeners.iter().all(is_run_rec)
        {
            owned.push(RunListenerTarget::Localhost(port));
        }
    }
    owned
}

/// Computes loopback TCP ports owned exclusively by `anchor` (descends from `anchor` with
/// start-time verification, started at or after `anchor.start_time`, and `cwd` inside `root` or
/// `scratch`) under the all-listeners & dual-stack rule.
pub fn run_owned_ports_with(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    root: &Path,
    scratch: Option<&Path>,
    anchor: ProcessAnchor,
) -> Vec<u16> {
    if snapshot.result != IdentResult::Ok {
        return Vec::new();
    }
    // Gather all ports that have at least one loopback-accepting socket.
    let candidate_ports: BTreeSet<u16> = snapshot
        .listeners
        .iter()
        .filter(|l| socket_can_accept(l.local_addr, l.port, TargetAddr::Localhost, l.port))
        .map(|l| l.port)
        .collect();

    let mut owned = Vec::new();
    for port in candidate_ports {
        let lookup = listeners_for_target(snapshot, TargetAddr::Localhost, port);
        if lookup.result != IdentResult::Ok || lookup.listeners.is_empty() {
            continue;
        }
        // All-listeners rule: EVERY socket that could accept a localhost connection on `port`
        // must belong to this run's anchor and work inside `root` or `scratch`.
        let all_ok = lookup.listeners.iter().all(|rec| {
            let Some(ref proc_info) = rec.process else {
                return false;
            };
            let Some(ref cwd) = proc_info.cwd else {
                return false;
            };
            if let (Some(a_start), Some(l_start)) = (anchor.start_time, proc_info.start_time) {
                if l_start < a_start {
                    return false;
                }
            }
            path_inside(cwd, root, scratch)
                && descends_from_anchor(rec.pid, anchor, snapshot, probe, NATIVE_PROBE_BUDGET)
        });
        if all_ok {
            owned.push(port);
        }
    }
    owned
}

/// TCP ports that processes descending from `anchor` (or this daemon when `anchor` is `None`)
/// listen on from inside `root` or `scratch`, using the cached OS probe snapshot.
pub fn listening_for_anchor(
    root: &Path,
    scratch: Option<&Path>,
    anchor: Option<ProcessAnchor>,
) -> Vec<u16> {
    let snap = cached_os_snapshot();
    let eff_anchor = anchor.unwrap_or_else(ProcessAnchor::current_process);
    run_owned_ports_with(&OsListenerProbe, &snap, root, scratch, eff_anchor)
}

/// TCP ports that processes started by this daemon listen on, from inside `root` or `scratch`.
pub fn listening(root: &Path, scratch: Option<&Path>) -> Vec<u16> {
    listening_for_anchor(root, scratch, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_info(pid: u32, ppid: u32, start: u64, exe: &str, cwd: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            uid: Some(501),
            start_time: Some(ProcStartTime(start)),
            exe: Some(PathBuf::from(exe)),
            cwd: Some(PathBuf::from(cwd)),
        }
    }

    #[test]
    fn dual_stack_and_all_listeners_rule() {
        let v4_loop = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v4_wild = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let v6_loop = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let v6_wild = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        let lan = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5));

        // Exact + same-family wildcard + [::] accepts v4.
        assert!(socket_can_accept(
            v4_loop,
            8080,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));
        assert!(socket_can_accept(
            v4_wild,
            8080,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));
        assert!(socket_can_accept(
            v6_wild,
            8080,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));
        assert!(!socket_can_accept(
            v6_loop,
            8080,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));
        assert!(!socket_can_accept(
            lan,
            8080,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));
        assert!(!socket_can_accept(
            v4_loop,
            8081,
            TargetAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        ));

        // IPv6 target: exact + [::], NOT IPv4.
        assert!(socket_can_accept(
            v6_loop,
            8080,
            TargetAddr::V6(Ipv6Addr::LOCALHOST),
            8080
        ));
        assert!(socket_can_accept(
            v6_wild,
            8080,
            TargetAddr::V6(Ipv6Addr::LOCALHOST),
            8080
        ));
        assert!(!socket_can_accept(
            v4_loop,
            8080,
            TargetAddr::V6(Ipv6Addr::LOCALHOST),
            8080
        ));
        assert!(!socket_can_accept(
            v4_wild,
            8080,
            TargetAddr::V6(Ipv6Addr::LOCALHOST),
            8080
        ));

        // `localhost` checks BOTH families.
        assert!(socket_can_accept(
            v4_loop,
            8080,
            TargetAddr::Localhost,
            8080
        ));
        assert!(socket_can_accept(
            v4_wild,
            8080,
            TargetAddr::Localhost,
            8080
        ));
        assert!(socket_can_accept(
            v6_loop,
            8080,
            TargetAddr::Localhost,
            8080
        ));
        assert!(socket_can_accept(
            v6_wild,
            8080,
            TargetAddr::Localhost,
            8080
        ));
        assert!(!socket_can_accept(lan, 8080, TargetAddr::Localhost, 8080));
    }

    #[test]
    fn no_listener_returns_no_listener_never_ok() {
        let probe = FakeProbe::new(IdentBackend::Libproc);
        let snap = probe.snapshot(NATIVE_PROBE_BUDGET);
        let res = listeners_for_target(&snap, TargetAddr::Localhost, 3000);
        assert_eq!(res.result, IdentResult::NoListener);
        assert!(res.listeners.is_empty());
    }

    #[test]
    fn dual_stack_hijack_rejects_port_when_second_listener_is_untrusted() {
        // Run's node server listens on 127.0.0.1:3000, while an unrelated process listens on
        // [::]:3000. Under the all-listeners rule, port 3000 MUST NOT qualify as run-owned!
        let probe = FakeProbe::new(IdentBackend::Libproc)
            .with_process(proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"))
            .with_process(proc_info(200, 100, 1500, "/usr/bin/node", "/home/dev/run"))
            .with_process(proc_info(999, 1, 500, "/usr/bin/other", "/home/dev/other"))
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000, 200)
            .with_listener(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 3000, 999)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3001, 200);
        let snap = probe.snapshot(NATIVE_PROBE_BUDGET);
        let anchor = ProcessAnchor::new(100, Some(ProcStartTime(1000)));

        let ports = run_owned_ports_with(&probe, &snap, Path::new("/home/dev/run"), None, anchor);
        assert_eq!(ports, vec![3001]);

        // Both listeners are returned for IPv4 127.0.0.1:3000 (because [::] may accept v4).
        let lookup = listeners_for_target(&snap, TargetAddr::V4(Ipv4Addr::LOCALHOST), 3000);
        assert_eq!(lookup.result, IdentResult::Ok);
        assert_eq!(lookup.listeners.len(), 2);

        // Split loopback: run owns 127.0.0.1:3002, unrelated owns [::1]:3002 and 127.0.0.2:3002.
        // Only `V4(127.0.0.1, 3002)` qualifies — never `[::1]`, `127.0.0.2`, or `localhost`!
        let split_probe = FakeProbe::new(IdentBackend::Libproc)
            .with_process(proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"))
            .with_process(proc_info(200, 100, 1500, "/usr/bin/node", "/home/dev/run"))
            .with_process(proc_info(999, 1, 500, "/usr/bin/other", "/home/dev/other"))
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3002, 200)
            .with_listener(IpAddr::V6(Ipv6Addr::LOCALHOST), 3002, 999)
            .with_listener(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 3002, 999);
        let split_snap = split_probe.snapshot(NATIVE_PROBE_BUDGET);
        let targets = run_owned_targets_with(
            &split_probe,
            &split_snap,
            Path::new("/home/dev/run"),
            None,
            anchor,
        );
        assert_eq!(
            targets,
            vec![tamma_decide::matrix::RunListenerTarget::V4(
                Ipv4Addr::LOCALHOST,
                3002
            )]
        );
    }

    #[test]
    fn ancestry_enforces_start_time_monotonicity_against_pid_reuse() {
        // Valid chain: agent (100, t=1000) -> shell (150, t=1200) -> server (200, t=1500).
        let valid = FakeProbe::new(IdentBackend::Procfs)
            .with_process(proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"))
            .with_process(proc_info(150, 100, 1200, "/bin/sh", "/home/dev/run"))
            .with_process(proc_info(200, 150, 1500, "/usr/bin/node", "/home/dev/run"));
        let snap = valid.snapshot(NATIVE_PROBE_BUDGET);
        let anchor = ProcessAnchor::new(100, Some(ProcStartTime(1000)));
        assert!(descends_from_anchor(
            200,
            anchor,
            &snap,
            &valid,
            NATIVE_PROBE_BUDGET
        ));

        // Reused intermediate PID: parent 150 started AFTER child 200 (t=2000 > t=1500).
        let reused_mid = FakeProbe::new(IdentBackend::Procfs)
            .with_process(proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"))
            .with_process(proc_info(150, 100, 2000, "/bin/sh", "/home/dev/run"))
            .with_process(proc_info(200, 150, 1500, "/usr/bin/node", "/home/dev/run"));
        let snap_mid = reused_mid.snapshot(NATIVE_PROBE_BUDGET);
        assert!(!descends_from_anchor(
            200,
            anchor,
            &snap_mid,
            &reused_mid,
            NATIVE_PROBE_BUDGET
        ));

        // Reused anchor PID: pid 100 now has a different start time (t=1050 != 1000).
        let reused_anchor = FakeProbe::new(IdentBackend::Procfs)
            .with_process(proc_info(100, 1, 1050, "/usr/bin/other", "/home/dev/other"))
            .with_process(proc_info(200, 100, 1500, "/usr/bin/node", "/home/dev/run"));
        let snap_anchor = reused_anchor.snapshot(NATIVE_PROBE_BUDGET);
        assert!(!descends_from_anchor(
            200,
            anchor,
            &snap_anchor,
            &reused_anchor,
            NATIVE_PROBE_BUDGET
        ));
    }

    #[test]
    fn failed_or_timed_out_probe_fails_closed() {
        for res in [
            IdentResult::Timeout,
            IdentResult::Denied,
            IdentResult::Error,
        ] {
            let probe = FakeProbe::failing(IdentBackend::Libproc, res);
            let snap = probe.snapshot(NATIVE_PROBE_BUDGET);
            let lookup = listeners_for_target(&snap, TargetAddr::Localhost, 8792);
            assert_eq!(lookup.result, res);
            assert!(lookup.listeners.is_empty());
            let ports = run_owned_ports_with(
                &probe,
                &snap,
                Path::new("/home/dev/run"),
                None,
                ProcessAnchor::new(100, Some(ProcStartTime(1))),
            );
            assert!(ports.is_empty());
        }
    }

    #[test]
    fn linux_procfs_fixture_parsers() {
        // Captured Linux /proc/self/net/tcp fixture (little-endian hex IPs).
        // 0100007F:2258 -> 127.0.0.1:8792 (state 0A = LISTEN)
        // 00000000:0BB8 -> 0.0.0.0:3000   (state 0A = LISTEN)
        // 0100007F:1F90 -> 127.0.0.1:8080 (state 01 = ESTABLISHED -> ignored)
        let tcp4 = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:2258 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 54321 1 0000000000000000 100 0 0 10 0
   1: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 54322 1 0000000000000000 100 0 0 10 0
   2: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 54323 1 0000000000000000 100 0 0 10 0
";
        let rows4 = linux_procfs::parse_proc_net_tcp(tcp4);
        assert_eq!(
            rows4,
            vec![
                (IpAddr::V4(Ipv4Addr::LOCALHOST), 8792, 54321),
                (IpAddr::V4(Ipv4Addr::UNSPECIFIED), 3000, 54322),
            ]
        );

        // Captured Linux /proc/self/net/tcp6 fixture.
        // ::1 port 3199 (0x0C7F) and :: port 5173 (0x1435).
        let tcp6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:0C7F 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 60001 1 0000000000000000 100 0 0 10 0
   1: 00000000000000000000000000000000:1435 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 60002 1 0000000000000000 100 0 0 10 0
";
        let rows6 = linux_procfs::parse_proc_net_tcp6(tcp6);
        assert_eq!(
            rows6,
            vec![
                (IpAddr::V6(Ipv6Addr::LOCALHOST), 3199, 60001),
                (IpAddr::V6(Ipv6Addr::UNSPECIFIED), 5173, 60002),
            ]
        );

        // `/proc/<pid>/stat` with spaces AND parentheses inside `(comm)`!
        let stat = "4242 (my (tricky) srv) S 1010 4242 1010 0 -1 4194304 100 0 0 0 1 2 0 0 20 0 1 0 987654 102400 500";
        assert_eq!(
            linux_procfs::parse_proc_stat(stat),
            Some((1010, ProcStartTime(987654)))
        );
        // The state after the last `)`: a `Z` in the name is not a zombie; a `Z` state is.
        assert_eq!(linux_procfs::parse_proc_stat_zombie(stat), Some(false));
        let zombie = "4243 (Z (Z) Z) Z 1010 4243 1010 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 987655";
        assert_eq!(linux_procfs::parse_proc_stat_zombie(zombie), Some(true));
        assert_eq!(linux_procfs::parse_proc_stat_zombie("no paren"), None);
        // The process id, its group (field 5) and whether it is a zombie.
        assert_eq!(
            linux_procfs::parse_proc_stat_member(stat),
            Some((4242, 4242, false))
        );
        assert_eq!(
            linux_procfs::parse_proc_stat_member(zombie),
            Some((4243, 4243, true))
        );
        assert_eq!(linux_procfs::parse_proc_stat_member("no paren"), None);

        let status = "Name:\tnode\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(linux_procfs::parse_proc_status_uid(status), Some(1000));
        assert_eq!(
            linux_procfs::parse_socket_inode_link("socket:[54321]"),
            Some(54321)
        );
        assert_eq!(linux_procfs::parse_socket_inode_link("pipe:[999]"), None);
    }

    #[test]
    fn lsof_fixture_parser_handles_v4_v6_and_wildcards() {
        let text = "\
p10
tIPv4
n127.0.0.1:8787
tIPv4
n192.168.1.5:9000
tIPv4
n*:4000
p11
tIPv6
n[::1]:3199
tIPv6
n*:4001
";
        assert_eq!(
            lsof_fallback::parse_lsof_listeners(text),
            vec![
                (10, IpAddr::V4(Ipv4Addr::LOCALHOST), 8787),
                (10, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)), 9000),
                (10, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4000),
                (11, IpAddr::V6(Ipv6Addr::LOCALHOST), 3199),
                (11, IpAddr::V6(Ipv6Addr::UNSPECIFIED), 4001),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_lsof_helper_stops_at_its_deadline() {
        let started = Instant::now();
        let mut cmd = tamma_core::process::Cmd::new("/bin/sleep");
        cmd.arg("30");
        let out = lsof_fallback::output_by(cmd, started + Duration::from_millis(200));
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
        let mut echo = tamma_core::process::Cmd::new("/bin/echo");
        echo.arg("p1");
        let out = lsof_fallback::output_by(echo, Instant::now() + LSOF_PROBE_BUDGET);
        assert_eq!(out.as_deref(), Some(&b"p1\n"[..]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_libproc_finds_live_bound_v4_and_v6_listeners_and_self_metadata() {
        let l4 = std::net::TcpListener::bind("127.0.0.1:0").expect("bind v4");
        let p4 = l4.local_addr().expect("addr4").port();
        let l6 = std::net::TcpListener::bind("[::1]:0").expect("bind v6");
        let p6 = l6.local_addr().expect("addr6").port();
        let me = std::process::id();

        let snap = OsListenerProbe.snapshot(NATIVE_PROBE_BUDGET);
        assert_eq!(snap.backend, IdentBackend::Libproc);
        assert_eq!(snap.result, IdentResult::Ok);

        let r4 = listeners_for_target(&snap, TargetAddr::V4(Ipv4Addr::LOCALHOST), p4);
        assert_eq!(r4.result, IdentResult::Ok);
        assert!(r4.listeners.iter().any(|l| l.pid == me && l.port == p4));

        let r6 = listeners_for_target(&snap, TargetAddr::V6(Ipv6Addr::LOCALHOST), p6);
        assert_eq!(r6.result, IdentResult::Ok);
        assert!(r6.listeners.iter().any(|l| l.pid == me && l.port == p6));

        let info = OsListenerProbe
            .process_info(me, NATIVE_PROBE_BUDGET)
            .expect("self process_info");
        assert_eq!(info.pid, me);
        assert!(info.start_time.is_some());
        assert!(info.uid.is_some());
        assert!(info.exe.is_some());
        assert!(info.cwd.is_some());

        // Anchor ancestry on self succeeds and matches live start time.
        let anchor = ProcessAnchor::capture(me);
        assert!(anchor.start_time.is_some());
        assert!(descends_from_anchor(
            me,
            anchor,
            &snap,
            &OsListenerProbe,
            NATIVE_PROBE_BUDGET
        ));

        drop(l4);
        drop(l6);
    }

    #[test]
    fn cache_reuses_snapshot_within_ttl() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Debug)]
        struct CountingProbe(AtomicUsize);
        impl ListenerProbe for CountingProbe {
            fn snapshot(&self, _budget: Duration) -> ProbeSnapshot {
                self.0.fetch_add(1, Ordering::SeqCst);
                ProbeSnapshot {
                    backend: IdentBackend::Libproc,
                    result: IdentResult::Ok,
                    listeners: Vec::new(),
                    processes: HashMap::new(),
                }
            }
            fn process_info(&self, _pid: u32, _budget: Duration) -> Option<ProcessInfo> {
                None
            }
        }
        let cache = SnapshotCache::new();
        let probe = CountingProbe(AtomicUsize::new(0));
        let _ = cache.get_or_refresh(&probe, NATIVE_PROBE_BUDGET);
        let _ = cache.get_or_refresh(&probe, NATIVE_PROBE_BUDGET);
        assert_eq!(probe.0.load(Ordering::SeqCst), 1);
        cache.clear();
        let _ = cache.get_or_refresh(&probe, NATIVE_PROBE_BUDGET);
        assert_eq!(probe.0.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn linux_procfs_keeps_unattributed_listeners_and_fails_closed_on_unreadable_tcp6() {
        // 1. Run owns 127.0.0.1:3000 (inode 11111), while an unreadable root/other-user listener
        //    owns [::]:3000 (inode 99999, NOT in `inode_owners`).
        //    `build_snapshot_from_tables` MUST retain [::]:3000 as an unattributed listener so it
        //    blocks exclusive run ownership on 127.0.0.1:3000 and localhost:3000!
        let tcp4 = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11111 1 0 100 0 0 10 0\n"
            .to_owned();
        let tcp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 99999 1 0 100 0 0 10 0\n"
            .to_owned();
        let mut owners = HashMap::new();
        owners.insert(11111u64, vec![200u32]);
        let mut procs = HashMap::new();
        procs.insert(
            100,
            proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"),
        );
        procs.insert(
            200,
            proc_info(200, 100, 1500, "/usr/bin/node", "/home/dev/run"),
        );

        let snap = linux_procfs::build_snapshot_from_tables(
            Ok(tcp4.clone()),
            Ok(tcp6),
            &owners,
            procs.clone(),
        );
        assert_eq!(snap.result, IdentResult::Ok);
        assert_eq!(snap.listeners.len(), 2);
        let unattributed = snap
            .listeners
            .iter()
            .find(|l| l.pid == 0 && l.process.is_none());
        assert!(
            unattributed.is_some(),
            "unowned socket must stay in snapshot"
        );

        let probe = FakeProbe::new(IdentBackend::Procfs)
            .with_process(proc_info(100, 1, 1000, "/usr/bin/agent", "/home/dev/run"))
            .with_process(proc_info(200, 100, 1500, "/usr/bin/node", "/home/dev/run"));
        let anchor = ProcessAnchor::new(100, Some(ProcStartTime(1000)));
        let targets =
            run_owned_targets_with(&probe, &snap, Path::new("/home/dev/run"), None, anchor);
        assert!(
            targets.is_empty(),
            "unattributed [::]:3000 must block exclusive run ownership: {targets:?}"
        );

        // 2. `/proc/self/net/tcp6` returning PermissionDenied must fail closed (`Denied`).
        let denied = linux_procfs::build_snapshot_from_tables(
            Ok(tcp4.clone()),
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "EACCES",
            )),
            &owners,
            procs.clone(),
        );
        assert_eq!(denied.result, IdentResult::Denied);
        assert!(denied.listeners.is_empty());

        // 3. `/proc/self/net/tcp6` returning NotFound (IPv6 disabled) succeeds with v4 only.
        let no_v6 = linux_procfs::build_snapshot_from_tables(
            Ok(tcp4),
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "ENOENT")),
            &owners,
            procs,
        );
        assert_eq!(no_v6.result, IdentResult::Ok);
        let v4_targets =
            run_owned_targets_with(&probe, &no_v6, Path::new("/home/dev/run"), None, anchor);
        assert!(
            v4_targets.contains(&tamma_decide::matrix::RunListenerTarget::V4(
                Ipv4Addr::LOCALHOST,
                3000
            ))
        );
    }

    #[test]
    fn loopback_mentions() {
        assert!(mentions_loopback("curl -s http://127.0.0.1:8787/x"));
        assert!(mentions_loopback("curl localhost:3000"));
        assert!(mentions_loopback(
            "curl --unix-socket /var/run/docker.sock http://x"
        ));
        assert!(!mentions_loopback("curl https://example.com"));
    }

    /// #965 review: the group listing over `/proc` texts, on every platform.
    #[test]
    fn a_group_listing_says_its_running_members_and_never_guesses() {
        use std::io::{Error, ErrorKind};
        let line = |pid: u32, state: &str, group: u32| {
            format!("{pid} (my (tricky) srv) {state} 1 {group} {group} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 987654")
        };
        let ok = |t: String| -> std::io::Result<String> { Ok(t) };
        // A running member.
        assert_eq!(
            linux_procfs::live_group_members([ok(line(10, "S", 7)), ok(line(11, "S", 8))], 7),
            Some(vec![10])
        );
        // Only a zombie left: no running member.
        assert_eq!(
            linux_procfs::live_group_members([ok(line(10, "Z", 7))], 7),
            Some(Vec::new())
        );
        // A process that ended before its line was read is not a member.
        assert_eq!(
            linux_procfs::live_group_members(
                [Err(Error::from(ErrorKind::NotFound)), ok(line(12, "R", 7))],
                7
            ),
            Some(vec![12])
        );
        // #965 review 3: nor is one whose read says `ESRCH` (it was exiting), which Rust does
        // not map to `NotFound`.
        #[cfg(unix)]
        assert_eq!(
            linux_procfs::live_group_members(
                [
                    Err(Error::from_raw_os_error(nix::errno::Errno::ESRCH as i32)),
                    ok(line(12, "R", 7))
                ],
                7
            ),
            Some(vec![12])
        );
        // A listing or read error, or a line that does not parse: the OS did not say.
        assert_eq!(
            linux_procfs::live_group_members(
                [
                    ok(line(10, "S", 7)),
                    Err(Error::from(ErrorKind::PermissionDenied))
                ],
                7
            ),
            None
        );
        assert_eq!(
            linux_procfs::live_group_members([ok("garbage".to_owned())], 7),
            None
        );
    }
}
