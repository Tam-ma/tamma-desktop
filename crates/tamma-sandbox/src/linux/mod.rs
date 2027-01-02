//! Linux backend: bubblewrap for namespaces and mounts, plus Landlock and seccomp, which the
//! probe applies to itself (`probe::self_confine` → [`confine::self_confine`]). See
//! `docs/architecture/SANDBOX-LINUX.md`.
//!
//! Two levels:
//!
//! - [`Level::Full`] ([`BackendKind::LinuxBwrap`]): `/usr/bin/bwrap` makes new user, mount,
//!   pid, network, IPC, UTS and cgroup namespaces. Only the policy's read roots (read-only),
//!   the probe, and the policy's writable folders (the run and scratch folders, or with
//!   [`Policy::write_roots`] those roots and the scratch folder while the run folder stays
//!   read-only) are mounted; the deny rules that fall inside a read root are covered with an
//!   empty file or folder; the run's `.git` is mounted read-only; `/` is read-only. The probe
//!   then adds Landlock (best effort, a second wall) and seccomp.
//! - [`Level::Reduced`] ([`BackendKind::LinuxLandlock`]): no bwrap or no user namespaces.
//!   The probe applies Landlock (ABI 3 or newer, required) as an allow-list and seccomp,
//!   which here also blocks every `socket()` call and System V IPC. Landlock can't take a
//!   path back below an allowed folder, so this level refuses any policy that needs that
//!   (`sandbox.policy_not_expressible`), including the run's read-only `.git`.
//!
//! Network: neither level can let only the run's loopback ports through yet (that needs the
//! run-port proxy forwarded into the namespace), so a policy with ports or a proxy is refused.
//! Local servers at the full level live in the turn's own network ([`run_net`],
//! [`LocalServerReach::Private`]): every command of the turn joins it, so a server and its
//! clients meet on its `lo` across commands, and nothing outside reaches it. A policy with
//! local servers ([`crate::Network::local_server`]) must name that network. The reduced level
//! blocks every `socket()` and has no namespace to keep a server private, so it can't give
//! local servers.

pub mod confine;
mod enforce;
pub mod run_net;

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tamma_core::process::Cmd;

use serde::{Deserialize, Serialize};

use crate::backend::{Backend, BackendKind, LocalServerReach, ProbeLaunch, Unavailable};
use crate::policy::{path_has_text_prefix, Deny, Policy};
use confine::{ConfineConfig, Namespaces};

pub use enforce::landlock_supported;
pub use run_net::{RunNetwork, RunNetworkId};

/// The only bwrap used: never one found through `PATH`, a project or `~/.tamma`.
pub const BWRAP_PATH: &str = "/usr/bin/bwrap";

/// The Linux confinement level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// bwrap namespaces and mounts, plus Landlock (best effort) and seccomp.
    Full,
    /// Landlock (ABI 3+, required) and seccomp only.
    Reduced,
}

/// Device files a command may read and write.
const DEV_FILES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/pts",
];

/// Device files at the reduced level, where /dev is the host's: no terminals.
const DEV_FILES_REDUCED: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// `/proc` at the reduced level, where there is no pid namespace: the command's own process
/// folder (`/proc/self` resolves to the probe, whose pid the command keeps) and machine-wide
/// information. Other processes' folders stay closed, so their command lines can't be read.
const PROC_REDUCED: &[&str] = &[
    "/proc/self",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/stat",
    "/proc/loadavg",
    "/proc/uptime",
    "/proc/version",
    "/proc/filesystems",
    "/proc/sys/kernel",
    "/proc/sys/vm",
];

/// `/sys` at the reduced level: CPU count and cgroup limits only.
const SYS_REDUCED: &[&str] = &["/sys/devices/system/cpu", "/sys/fs/cgroup"];

/// Top-level links that merged-`/usr` systems have (`/bin -> usr/bin`). The policy keeps
/// canonical read roots, so the links are recreated inside the sandbox.
const TOP_LINKS: &[&str] = &["/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32"];

/// Kernel file systems: never scanned for names, and mounted fresh at the full level.
const VIRTUAL_ROOTS: &[&str] = &["/proc", "/sys", "/dev"];

/// The most entries a name scan may visit in one root. Past this the rule can't be
/// enforced, so the policy is refused.
const SCAN_LIMIT: usize = 5_000_000;

/// The Linux backend at one level.
#[derive(Debug, Clone)]
pub struct LinuxBwrap {
    level: Level,
    bwrap: PathBuf,
}

impl LinuxBwrap {
    /// The full level with `/usr/bin/bwrap`.
    pub fn full() -> Self {
        Self {
            level: Level::Full,
            bwrap: PathBuf::from(BWRAP_PATH),
        }
    }

    /// The reduced level (Landlock and seccomp only).
    pub fn reduced() -> Self {
        Self {
            level: Level::Reduced,
            bwrap: PathBuf::from(BWRAP_PATH),
        }
    }

    pub fn level(&self) -> Level {
        self.level
    }

    /// The levels to try on this machine, best first. `Sandbox::start` keeps the first that
    /// passes the self-test.
    pub fn candidates() -> Vec<Arc<dyn Backend>> {
        vec![Arc::new(Self::full()), Arc::new(Self::reduced())]
    }
}

impl Backend for LinuxBwrap {
    fn kind(&self) -> BackendKind {
        match self.level {
            Level::Full => BackendKind::LinuxBwrap,
            Level::Reduced => BackendKind::LinuxLandlock,
        }
    }

    fn local_server(&self) -> LocalServerReach {
        match self.level {
            Level::Full => LocalServerReach::Private,
            Level::Reduced => LocalServerReach::Unsupported,
        }
    }

    fn write_roots(&self) -> bool {
        self.level == Level::Full
    }

    fn read_only_run_root(&self) -> bool {
        self.level == Level::Full
    }

    fn supports_proxy(&self) -> bool {
        self.level == Level::Full
    }

    fn outbound_internet(&self) -> bool {
        self.level == Level::Full
    }

    fn outbound_internet_blocks_loopback(&self) -> bool {
        false
    }

    fn check_available(&self) -> Result<(), Unavailable> {
        if !matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
            return Err(Unavailable::UnsupportedOs);
        }
        match self.level {
            Level::Full => {
                let bwrap = trusted_bwrap(&self.bwrap)?;
                if user_namespaces_disabled_by_sysctl(&bwrap) {
                    return Err(Unavailable::ToolMissing);
                }
                Ok(())
            }
            Level::Reduced if landlock_supported() => Ok(()),
            Level::Reduced => Err(Unavailable::ToolMissing),
        }
    }

    fn wrap(&self, policy: &Policy, mut probe: ProbeLaunch) -> Result<Cmd, Unavailable> {
        let run_network = policy.network().run_network;
        let proxy_network = policy.network().proxy_network;
        let proxy_mode = policy.network().proxy.is_some();
        if proxy_mode {
            // Proxy mode is only for dependency installs inside a private proxy-bridge network
            // namespace at the full level (never sharing the host network or local servers).
            if self.level != Level::Full
                || policy.purpose() != crate::policy::Purpose::DependencyInstall
                || !policy.network().loopback_ports.is_empty()
                || policy.network().local_server
                || policy.network().outbound_internet
                || run_network.is_some()
                || proxy_network.is_none()
            {
                return Err(Unavailable::PolicyNotExpressible);
            }
        } else if !policy.network().allowed_ports().is_empty() || proxy_network.is_some() {
            // Loopback to the run's ports needs the proxy forwarded into the namespace; until
            // then any non-proxy port is a rule this backend can't keep.
            return Err(Unavailable::PolicyNotExpressible);
        }
        // Local servers need the turn's own network (only the full level gets here with them:
        // `Sandbox::command` refuses them where this backend can't give them).
        if policy.network().local_server && run_network.is_none() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let outbound_internet = policy.network().outbound_internet;
        if outbound_internet
            && (self.level != Level::Full
                || policy.purpose() != crate::policy::Purpose::DependencyInstall
                || run_network.is_some()
                || proxy_network.is_some())
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        // Landlock alone cannot take write rights back below an allowed folder (e.g. `.git`)
        // and does not advertise write roots or read-only run roots; refuse before `Plan::new`
        // scans every read root (`/usr`, `/opt`, toolchains) for masks.
        // Note: symlinked `deny_write` entries at the Full level are handled in `bwrap_args`,
        // which allows them inside read-only folders and refuses them inside writable folders
        // with a specific error naming `.claude`, `.mcp.json`, or `.tamma`.
        if self.level == Level::Reduced
            && (policy.write_roots().is_some()
                || policy.is_read_only_run_root()
                || !policy.deny_write().is_empty())
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let plan = Plan::new(policy)?;
        let probe_path = probe.program().to_path_buf();
        if self.level == Level::Reduced && !plan.masks.is_empty() {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let config = plan.confine_config(self.level, policy, &probe_path);
        let json = serde_json::to_string(&config).map_err(|_| Unavailable::PolicyInvalid)?;
        probe.push_backend_arg(json);
        let join_network = run_network.or(proxy_network);
        match self.level {
            Level::Full => {
                let bwrap = trusted_bwrap(&self.bwrap)?;
                let bwrap_args = plan.bwrap_args(
                    policy,
                    &probe_path,
                    join_network.is_some() || outbound_internet,
                )?;
                let mut cmd = match join_network {
                    // The probe joins the private network namespace unconfined, then execs bwrap.
                    Some(id) => {
                        let mut cmd = Cmd::new(&probe_path);
                        cmd.args(run_net::join_args(id)).arg(bwrap);
                        cmd
                    }
                    None => Cmd::new(bwrap),
                };
                cmd.args(bwrap_args).arg(&probe_path).args(probe.args());
                Ok(cmd)
            }
            Level::Reduced => {
                let mut cmd = Cmd::new(&probe_path);
                cmd.args(probe.args());
                Ok(cmd)
            }
        }
    }
}

/// The probe's Landlock and seccomp config for `policy` at `level`, as `wrap` passes it.
/// Public so the reduced level's mechanism can be tested directly, since that level refuses
/// the default policies (see the module docs).
pub fn confine_config(
    level: Level,
    policy: &Policy,
    probe: &Path,
) -> Result<ConfineConfig, Unavailable> {
    Ok(Plan::new(policy)?.confine_config(level, policy, probe))
}

/// What a policy turns into on Linux.
#[derive(Debug, Default)]
struct Plan {
    /// Read roots to mount or allow (not inside a denied path).
    roots: Vec<PathBuf>,
    /// Denied paths inside a read root, to cover (full level) or refuse (reduced).
    masks: Vec<PathBuf>,
}

impl Plan {
    fn new(policy: &Policy) -> Result<Self, Unavailable> {
        let writable = policy.merged_writable_dirs();
        let free = |p: &Path| {
            !p.starts_with(policy.run_root())
                && !writable.iter().any(|d| p.starts_with(d))
                && !policy.write_files().iter().any(|f| f == p)
        };
        // Denied paths both as written and where they really are (a link to a denied
        // folder is denied where it points).
        let mut denied: Vec<PathBuf> = Vec::new();
        let mut prefixes: Vec<&Path> = Vec::new();
        for rule in policy.deny_read() {
            match rule {
                Deny::Path(p) => {
                    denied.push(p.clone());
                    denied.push(resolve(p));
                }
                Deny::Prefix(p) => {
                    prefixes.push(p);
                    let (Some(parent), Some(stem)) = (p.parent(), p.file_name()) else {
                        continue;
                    };
                    let stem = stem.as_encoded_bytes();
                    // Names only: nothing in the matching folders is opened.
                    if let Ok(entries) = std::fs::read_dir(parent) {
                        for e in entries.flatten() {
                            if e.file_name().as_encoded_bytes().starts_with(stem) {
                                denied.push(e.path());
                                denied.push(resolve(&e.path()));
                            }
                        }
                    }
                }
                Deny::Name(_) => {}
            }
        }
        // A read root inside a denied path is left out: the deny rule wins. The prefix is
        // checked on the text too, in case its folder could not be listed.
        let mut roots: Vec<PathBuf> = policy
            .read_roots()
            .iter()
            .filter(|r| !denied.iter().any(|d| r.starts_with(d)))
            .filter(|r| !prefixes.iter().any(|p| path_has_text_prefix(r, p)))
            .cloned()
            .collect();
        // A root inside another root is already there (merged /usr: /usr and /usr/bin).
        roots.sort();
        roots.dedup();
        let mut outer: Vec<PathBuf> = Vec::new();
        for r in roots {
            if !outer.iter().any(|o| r.starts_with(o)) {
                outer.push(r);
            }
        }
        let roots = outer;

        let inside_root = |p: &Path| roots.iter().any(|r| p.starts_with(r) && p != r);
        // Masks are real files and folders only: a link (dangling or not) is judged where
        // it points, which is either masked itself, outside the mounts, or allowed.
        let real = |p: &Path| {
            p.symlink_metadata()
                .is_ok_and(|m| !m.file_type().is_symlink())
        };
        let mut masks: Vec<PathBuf> = denied
            .into_iter()
            .filter(|d| real(d) && inside_root(d) && free(d))
            .collect();
        let name_rules: Vec<&str> = policy
            .deny_read()
            .iter()
            .filter_map(|rule| match rule {
                Deny::Name(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let scannable_roots: Vec<&Path> = roots
            .iter()
            .map(PathBuf::as_path)
            .filter(|root| !VIRTUAL_ROOTS.iter().any(|v| root.starts_with(v)))
            .collect();
        for name in name_rules {
            let results: Vec<Option<Arc<Vec<PathBuf>>>> = if scannable_roots.len() > 1 {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = scannable_roots
                        .iter()
                        .map(|&root| scope.spawn(move || scan_names(root, name)))
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().ok().flatten())
                        .collect()
                })
            } else {
                scannable_roots
                    .iter()
                    .map(|&root| scan_names(root, name))
                    .collect()
            };
            for found in results {
                let found = found.ok_or(Unavailable::PolicyNotExpressible)?;
                masks.extend(found.iter().filter(|p| free(p)).cloned());
            }
        }
        masks.sort();
        masks.dedup();
        // A mask inside another mask is already covered.
        let mut kept: Vec<PathBuf> = Vec::new();
        for m in masks {
            if !kept.iter().any(|k| m.starts_with(k)) {
                kept.push(m);
            }
        }
        Ok(Self { roots, masks: kept })
    }

    fn confine_config(&self, level: Level, policy: &Policy, probe: &Path) -> ConfineConfig {
        let mut read: Vec<PathBuf> = match level {
            Level::Full => self.roots.clone(),
            Level::Reduced => self
                .roots
                .iter()
                .filter(|r| !VIRTUAL_ROOTS.iter().any(|v| r.starts_with(v)))
                .cloned()
                .chain(PROC_REDUCED.iter().chain(SYS_REDUCED).map(PathBuf::from))
                .filter(|p| p.exists())
                .collect(),
        };
        if level == Level::Full {
            // Always mounted fresh at the full level (see `bwrap_args`).
            read.extend(["/proc", "/dev"].map(PathBuf::from));
        }
        read.push(probe.to_path_buf());
        let mut write: Vec<PathBuf> = policy
            .merged_writable_dirs()
            .into_iter()
            .map(Path::to_path_buf)
            .collect();
        if !write.iter().any(|w| policy.run_root().starts_with(w)) {
            read.push(policy.run_root().to_path_buf());
        }
        write.extend(policy.write_files().iter().cloned());
        let dev: &[&str] = match level {
            // A private /dev with its own devpts, and no controlling terminal
            // (`--new-session`).
            Level::Full => DEV_FILES,
            // The host's /dev: no terminals at all, or the command could read or type into
            // the person's other terminals.
            Level::Reduced => DEV_FILES_REDUCED,
        };
        ConfineConfig {
            level,
            read,
            write,
            dev: dev.iter().map(PathBuf::from).collect(),
            host_ns: Namespaces::current(),
            // Filters this process already has are inherited and count too.
            min_filters: host_seccomp_filters() + enforce::filter_count(),
            share_host_net: level == Level::Full && policy.network().outbound_internet,
        }
    }

    /// The bwrap arguments up to `--` (inclusive). The probe program follows. Refuses when a
    /// path it would mount on is a link, since bwrap would follow it.
    /// With `share_net`, the spawn keeps the network it starts in: the turn's own, which the
    /// probe joined before bwrap ([`run_net`]).
    fn bwrap_args(
        &self,
        policy: &Policy,
        probe: &Path,
        share_net: bool,
    ) -> Result<Vec<PathBuf>, Unavailable> {
        let mut writable: Vec<&Path> = policy.merged_writable_dirs();
        writable.sort();
        if !policy.is_read_only_run_root()
            && policy
                .write_roots()
                .is_some_and(|roots| roots.iter().any(|r| probe.starts_with(r)))
        {
            return Err(Unavailable::ProbeInWriteRoot);
        }
        let probe_in_writable = writable.iter().any(|w| probe.starts_with(w));
        let pinned = policy.pinned_dirs_with_probe(probe_in_writable.then_some(probe));
        if is_link(probe) || policy.write_files().iter().any(|f| is_link(f)) {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if !crate::policy::resolves_to_self(policy.run_root())
            || !crate::policy::resolves_to_self(policy.scratch())
            || writable.iter().any(|d| !crate::policy::resolves_to_self(d))
            || pinned.iter().any(|d| !crate::policy::resolves_to_self(d))
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        let mut a: Vec<PathBuf> = Vec::new();
        let mut add = |items: &[&Path]| a.extend(items.iter().map(|p| p.to_path_buf()));
        let s = Path::new;
        // `--new-session`: no controlling terminal, so the host's terminal can't be read
        // or typed into through /dev/tty.
        // `--die-with-parent`: kills PID 1 inside `--unshare-all`'s PID namespace (and therefore
        // every descendant in the sandbox) if the launcher or `bwrap` itself is terminated.
        add(&[s("--unshare-all")]);
        if share_net {
            add(&[s("--share-net")]);
        }
        add(&[
            s("--cap-drop"),
            s("ALL"),
            s("--new-session"),
            s("--die-with-parent"),
        ]);
        for root in &self.roots {
            if VIRTUAL_ROOTS.iter().any(|v| root.starts_with(v)) {
                continue;
            }
            add(&[s("--ro-bind"), root, root]);
        }
        add(&[s("--proc"), s("/proc"), s("--dev"), s("/dev")]);
        if self.roots.iter().any(|r| r == Path::new("/sys")) {
            add(&[s("--ro-bind"), s("/sys"), s("/sys")]);
        }
        for link in TOP_LINKS {
            let link = Path::new(link);
            if !is_link(link) {
                continue;
            }
            let (Ok(target), Ok(real)) = (std::fs::read_link(link), std::fs::canonicalize(link))
            else {
                continue;
            };
            if self.roots.iter().any(|r| real.starts_with(r)) {
                add(&[s("--symlink"), &target, link]);
            }
        }
        if !probe_in_writable {
            add(&[s("--ro-bind"), probe, probe]);
        }
        // Keep the run folder read-only unless a writable root covers it; mount it before
        // writable dirs so a writable subdir (or scratch inside the run folder) layers on top.
        if !writable.iter().any(|w| policy.run_root().starts_with(w)) {
            add(&[s("--ro-bind"), policy.run_root(), policy.run_root()]);
        }
        for &dir in &writable {
            add(&[s("--bind"), dir, dir]);
        }
        // Pin every folder strictly below a writable root down to `run_root`, `scratch`, and any
        // `deny_write` parent as its own mount point so renaming or removing it fails with EBUSY.
        for dir in &pinned {
            add(&[s("--bind"), dir, dir]);
        }
        for f in policy.write_files() {
            add(&[s("--bind"), f, f]);
        }
        for m in &self.masks {
            match m.symlink_metadata() {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(Unavailable::PolicyNotExpressible)
                }
                Ok(meta) if meta.is_dir() => add(&[s("--tmpfs"), m, s("--remount-ro"), m]),
                Ok(_) => add(&[s("--ro-bind"), s("/dev/null"), m]),
                // Gone since the plan: nothing left to hide.
                Err(_) => {}
            }
        }
        for d in policy.deny_write() {
            // Skip any denied path that isn't under a mounted folder (e.g. a shared `.git`
            // inside an inactive write root when `read_only_run_root` is set).
            let under_mount = d.starts_with(policy.run_root())
                || writable.iter().any(|w| d.starts_with(w))
                || self.roots.iter().any(|r| d.starts_with(r));
            if !under_mount {
                continue;
            }
            let in_writable = writable.iter().any(|w| d.starts_with(w));
            match d.symlink_metadata() {
                Ok(meta) if meta.file_type().is_symlink() => {
                    if !in_writable {
                        // The parent folder is mounted read-only, so confined commands cannot
                        // unlink or replace this symlink; any target inside a writable folder is
                        // protected by its own canonical `deny_write` entry.
                        continue;
                    }
                    return Err(symlink_deny_write_unavailable(d));
                }
                Ok(_) => add(&[s("--ro-bind"), d, d]),
                Err(_) => append_missing_deny_write_bwrap_args(&mut add, d, &writable),
            }
        }
        if probe_in_writable {
            // When the run folder itself holds the running dev probe binary, re-bind the binary
            // read-only on top of the writable run folder (its parents are pinned above).
            add(&[s("--ro-bind"), probe, probe]);
        }
        add(&[s("--remount-ro"), s("/"), s("--")]);
        Ok(a)
    }
}

/// How Linux bwrap handles a `deny_write` path that does not exist on disk yet.
///
/// Kept as a single separate function so the missing-path policy for `.git`, `.claude`,
/// `.mcp.json`, and `.tamma` inside `run_root` and active `write_roots` can be changed in one
/// place without touching the rest of `bwrap_args`.
fn append_missing_deny_write_bwrap_args(
    add: &mut impl FnMut(&[&Path]),
    path: &Path,
    writable: &[&Path],
) {
    // Skip when `path` is not inside any writable bind (e.g. a read-only run folder, where
    // creating the mount point would fail with EROFS and writes are already blocked).
    if !writable.iter().any(|w| path.starts_with(w)) {
        return;
    }
    let s = Path::new;
    add(&[s("--tmpfs"), path, s("--remount-ro"), path]);
}

/// Refuses a symlinked `deny_write` path inside a writable Linux bind mount (Linux `mount(2)`
/// always follows symlinks at the mount point, so `bwrap` cannot prevent `unlink`/`rename` on
/// the link itself). Names the fixed protected checkout entry when applicable.
fn symlink_deny_write_unavailable(path: &Path) -> Unavailable {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(".claude") => Unavailable::ProtectedSymlink(".claude"),
        Some(".mcp.json") => Unavailable::ProtectedSymlink(".mcp.json"),
        Some(".tamma") => Unavailable::ProtectedSymlink(".tamma"),
        _ => Unavailable::PolicyNotExpressible,
    }
}

/// `true` when `p` itself is a symbolic link.
fn is_link(p: &Path) -> bool {
    p.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
}

/// `Seccomp_filters` of this process (inherited by every child). 0 when unknown.
fn host_seccomp_filters() -> u32 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    confine::parse_proc_status(&status).2
}

/// The real path of `p` when it exists (a link to a denied folder is denied where it
/// points), else `p`.
fn resolve(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

type ScanCache = Mutex<HashMap<(PathBuf, String), Arc<Vec<PathBuf>>>>;

/// Every file or folder below `root` whose name starts with `prefix`. Never follows links,
/// and a link with a matching name is not a match (what it points to is judged on its own).
/// Roots only root can change are scanned once per process; the rest on every spawn.
/// `None` when the root is too big to scan.
fn scan_names(root: &Path, prefix: &str) -> Option<Arc<Vec<PathBuf>>> {
    static CACHE: OnceLock<ScanCache> = OnceLock::new();
    let system = std::fs::metadata(root).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0);
    let key = (root.to_path_buf(), prefix.to_owned());
    if system {
        if let Ok(cache) = CACHE.get_or_init(Default::default).lock() {
            if let Some(hit) = cache.get(&key) {
                return Some(hit.clone());
            }
        }
    }
    let found = Arc::new(walk_names(root, prefix.as_bytes())?);
    if system {
        if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() {
            cache.insert(key, found.clone());
        }
    }
    Some(found)
}

fn walk_names(root: &Path, prefix: &[u8]) -> Option<Vec<PathBuf>> {
    walk_names_with_limit(root, prefix, SCAN_LIMIT)
}

/// Walks `root` for entries whose name starts with `prefix`, enforcing `limit` across all visited
/// entries. Fans out top-level subdirectories across up to 4 scoped threads on large roots so cold
/// filesystem scans stay fast.
fn walk_names_with_limit(root: &Path, prefix: &[u8], limit: usize) -> Option<Vec<PathBuf>> {
    const MAX_WORKERS: usize = 4;
    let seen = AtomicUsize::new(0);
    let mut out = Vec::new();
    let mut subdirs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            if seen.fetch_add(1, Ordering::Relaxed) >= limit {
                return None;
            }
            // The entry's own type: links are not followed.
            let Ok(kind) = e.file_type() else {
                continue;
            };
            if e.file_name().as_encoded_bytes().starts_with(prefix) {
                if !kind.is_symlink() {
                    out.push(e.path());
                }
                continue;
            }
            if kind.is_dir() {
                subdirs.push(e.path());
            }
        }
    }
    if subdirs.len() < MAX_WORKERS {
        walk_stack(subdirs, prefix, &seen, limit, &mut out)?;
        return Some(out);
    }
    let work = Mutex::new(subdirs);
    let results: Vec<Option<Vec<PathBuf>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..MAX_WORKERS)
            .map(|_| {
                scope.spawn(|| {
                    let mut local_out = Vec::new();
                    loop {
                        if seen.load(Ordering::Relaxed) > limit {
                            return None;
                        }
                        let next = work.lock().ok()?.pop();
                        let Some(dir) = next else {
                            break;
                        };
                        walk_stack(vec![dir], prefix, &seen, limit, &mut local_out)?;
                    }
                    Some(local_out)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });
    for partial in results {
        out.extend(partial?);
    }
    Some(out)
}

fn walk_stack(
    mut stack: Vec<PathBuf>,
    prefix: &[u8],
    seen: &AtomicUsize,
    limit: usize,
    out: &mut Vec<PathBuf>,
) -> Option<()> {
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if seen.fetch_add(1, Ordering::Relaxed) >= limit {
                return None;
            }
            // The entry's own type: links are not followed.
            let Ok(kind) = e.file_type() else {
                continue;
            };
            if e.file_name().as_encoded_bytes().starts_with(prefix) {
                if !kind.is_symlink() {
                    out.push(e.path());
                }
                continue;
            }
            if kind.is_dir() {
                stack.push(e.path());
            }
        }
    }
    Some(())
}

/// Fast, zero-spawn sysctl check for kernels where `bwrap` cannot create a user namespace.
///
/// `user.max_user_namespaces == 0` blocks every caller (including root).
/// `kernel.unprivileged_userns_clone == 0` only blocks unprivileged callers, so a setuid `bwrap`
/// (e.g. `bubblewrap-suid` on `linux-hardened`) or root-owned daemon still works.
fn user_namespaces_disabled_by_sysctl(bwrap: &Path) -> bool {
    let is_zero = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .is_some_and(|s| s.trim() == "0")
    };
    if is_zero("/proc/sys/user/max_user_namespaces") {
        return true;
    }
    if is_zero("/proc/sys/kernel/unprivileged_userns_clone") {
        let is_setuid = std::fs::metadata(bwrap).is_ok_and(|m| m.mode() & 0o4000 != 0);
        let is_root = nix::unistd::geteuid().as_raw() == 0;
        return !is_setuid && !is_root;
    }
    false
}

/// bwrap must be a root-owned regular file at its fixed system path, not writable by group
/// or others, in root-owned folders nobody else can write to.
pub fn trusted_bwrap(path: &Path) -> Result<PathBuf, Unavailable> {
    let real = std::fs::canonicalize(path).map_err(|_| Unavailable::ToolMissing)?;
    let locked = |m: &std::fs::Metadata| m.uid() == 0 && m.mode() & 0o022 == 0;
    let meta = std::fs::metadata(&real).map_err(|_| Unavailable::ToolMissing)?;
    if !meta.is_file() || !locked(&meta) {
        return Err(Unavailable::ToolMissing);
    }
    // The folders on the way to the path as given and to its real location.
    let parents_ok = path
        .ancestors()
        .skip(1)
        .chain(real.ancestors().skip(1))
        .all(|d| std::fs::metadata(d).is_ok_and(|m| m.is_dir() && locked(&m)));
    if !parents_ok {
        return Err(Unavailable::ToolMissing);
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_scan_finds_prefixes_without_following_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        std::fs::create_dir_all(root.join("a/b/.env.d")).expect("mkdir");
        std::fs::write(root.join("a/.env"), "x").expect("write");
        std::fs::write(root.join("a/b/.env.d/inner"), "x").expect("write");
        std::fs::write(root.join("a/b/env"), "x").expect("write");
        std::os::unix::fs::symlink("/", root.join("a/up")).expect("link");
        // Links named like a secret are not masks (dangling or not).
        std::os::unix::fs::symlink("/nonexistent", root.join("a/.env.dangling")).expect("link");
        std::os::unix::fs::symlink(root.join("a/b/env"), root.join("a/.env.link")).expect("link");
        let mut found = walk_names(&root, b".env").expect("scan");
        found.sort();
        assert_eq!(found, vec![root.join("a/.env"), root.join("a/b/.env.d")]);
    }

    #[test]
    fn a_missing_or_user_owned_bwrap_is_not_trusted() {
        assert_eq!(
            trusted_bwrap(Path::new("/nonexistent/bwrap")),
            Err(Unavailable::ToolMissing)
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("bwrap");
        std::fs::write(&fake, "#!/bin/sh\n").expect("write");
        // Owned by the test user, not root (tests never run as root).
        if std::fs::metadata(&fake).is_ok_and(|m| m.uid() != 0) {
            assert_eq!(trusted_bwrap(&fake), Err(Unavailable::ToolMissing));
        }
    }

    #[test]
    fn parallel_name_scan_matches_rules_and_enforces_exact_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        // 6 top-level subdirs exercises the parallel worker path (>= 4 subdirs).
        let mut expected = Vec::new();
        for i in 0..6 {
            let sub = root.join(format!("sub-{i}"));
            std::fs::create_dir_all(sub.join("nested")).expect("mkdir");
            let env_file = sub.join("nested/.env.local");
            std::fs::write(&env_file, "secret").expect("write");
            expected.push(env_file);
            std::fs::write(sub.join("plain.txt"), "ok").expect("write");
            std::os::unix::fs::symlink(sub.join("plain.txt"), sub.join(".env.link"))
                .expect("symlink");
        }
        expected.sort();
        let mut found = walk_names(&root, b".env").expect("scan");
        found.sort();
        assert_eq!(found, expected);

        // Exact entry count: 6 subdirs + 6 * (nested + plain.txt + .env.link + .env.local) = 30.
        let mut at_limit = walk_names_with_limit(&root, b".env", 30).expect("at exact limit");
        at_limit.sort();
        assert_eq!(at_limit, expected);
        assert_eq!(walk_names_with_limit(&root, b".env", 29), None);
    }

    #[test]
    fn read_only_run_root_keeps_run_root_out_of_landlock_writes_and_skips_missing_git_tmpfs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = root.join("project");
        let scratch = state.join("scratch");
        let probe = root.join("probe");
        std::fs::create_dir_all(&run).expect("run");
        std::fs::create_dir_all(&scratch).expect("scratch");
        std::fs::write(&probe, b"").expect("probe");

        let policy = crate::Policy::builder(
            crate::Purpose::AgentCommand,
            crate::RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home,
                state_root: state,
            },
        )
        .read_only_run_root()
        .build()
        .expect("policy");

        let plan = Plan {
            roots: vec![PathBuf::from("/usr")],
            masks: Vec::new(),
        };
        let cfg = plan.confine_config(Level::Full, &policy, &probe);
        assert!(cfg.read.contains(&run), "run_root must be in Landlock read");
        assert!(
            !cfg.write.contains(&run),
            "run_root must NOT be in Landlock write"
        );
        assert!(
            cfg.write.contains(&scratch),
            "scratch must remain in Landlock write"
        );

        // No `.git` exists in `run`: bwrap_args must mount `run` with `--ro-bind` and must NOT
        // try to mount `--tmpfs` over `<run>/.git` inside the read-only bind.
        let args = plan.bwrap_args(&policy, &probe, false).expect("bwrap_args");
        let run_git = run.join(".git");
        assert!(
            args.windows(3)
                .any(|w| w == [Path::new("--ro-bind"), run.as_path(), run.as_path()]),
            "run_root must be mounted --ro-bind"
        );
        assert!(
            !args
                .windows(2)
                .any(|w| w == [Path::new("--tmpfs"), run_git.as_path()]),
            "missing .git under read-only run_root must not emit --tmpfs"
        );
        assert!(LinuxBwrap::full().read_only_run_root());
        assert!(!LinuxBwrap::reduced().read_only_run_root());
    }

    #[test]
    fn write_roots_configure_bwrap_binds_landlock_rules_and_reduced_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let workspace = root.join("workspace");
        let run = workspace.join("project");
        let sub = run.join("allowed");
        let out = root.join("bench-out");
        let scratch = state.join("scratch");
        let probe = root.join("probe");
        for d in [&sub, &out, &scratch] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(&probe, b"").expect("probe");

        let builder = || {
            crate::Policy::builder(
                crate::Purpose::AgentCommand,
                crate::RunPaths {
                    run_root: run.clone(),
                    scratch: scratch.clone(),
                    home: home.clone(),
                    state_root: state.clone(),
                },
            )
            .without_home_toolchains()
        };
        let plan = Plan {
            roots: vec![PathBuf::from("/usr")],
            masks: Vec::new(),
        };
        let has_bind = |args: &[PathBuf], flag: &str, path: &Path| {
            args.windows(3).any(|w| w == [Path::new(flag), path, path])
        };

        // 1. Disjoint write root, no `.git` in `run`: `run` is read-only, `out` and `scratch` are
        //    writable, and no `--tmpfs` is emitted for missing `<run>/.git`.
        let disjoint = builder().write_roots(vec![out.clone()]).build().expect("p");
        let cfg = plan.confine_config(Level::Full, &disjoint, &probe);
        assert!(cfg.read.contains(&run));
        assert!(!cfg.write.contains(&run));
        assert!(cfg.write.contains(&out));
        assert!(cfg.write.contains(&scratch));
        let args = plan.bwrap_args(&disjoint, &probe, false).expect("args");
        let run_git = run.join(".git");
        assert!(has_bind(&args, "--ro-bind", &run));
        assert!(!has_bind(&args, "--bind", &run));
        assert!(has_bind(&args, "--bind", &out));
        assert!(has_bind(&args, "--bind", &scratch));
        assert!(
            !args
                .windows(2)
                .any(|w| w == [Path::new("--tmpfs"), run_git.as_path()]),
            "missing .git under read-only run_root must not emit --tmpfs"
        );

        // 2. Write root inside `run`: `--ro-bind run` must precede `--bind run/allowed`.
        let subdir = builder().write_roots(vec![sub.clone()]).build().expect("p");
        let cfg = plan.confine_config(Level::Full, &subdir, &probe);
        assert!(cfg.read.contains(&run));
        assert!(!cfg.write.contains(&run));
        assert!(cfg.write.contains(&sub));
        let args = plan.bwrap_args(&subdir, &probe, false).expect("args");
        let ro_pos = args
            .windows(3)
            .position(|w| w == [Path::new("--ro-bind"), run.as_path(), run.as_path()])
            .expect("ro-bind run");
        let rw_pos = args
            .windows(3)
            .position(|w| w == [Path::new("--bind"), sub.as_path(), sub.as_path()])
            .expect("bind sub");
        assert!(ro_pos < rw_pos, "run_root must be ro-bound before subdir");

        // 3. Write root containing `run` (ancestor) and `scratch`: `workspace` is `--bind`,
        //    `run` is not re-bound read-only, intermediate folders down to `run` and `scratch`
        //    are pinned as mount points, and missing `<run>/.git` gets `--tmpfs ... --remount-ro`.
        let mid = workspace.join("a");
        let deep_run = mid.join("repo");
        let scratch_mid = workspace.join("tmp-parent");
        let deep_scratch = scratch_mid.join("scratch");
        for d in [&deep_run, &deep_scratch] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let ancestor = crate::Policy::builder(
            crate::Purpose::AgentCommand,
            crate::RunPaths {
                run_root: deep_run.clone(),
                scratch: deep_scratch.clone(),
                home: home.clone(),
                state_root: state.clone(),
            },
        )
        .without_home_toolchains()
        .write_roots(vec![workspace.clone()])
        .build()
        .expect("p");
        let cfg = plan.confine_config(Level::Full, &ancestor, &probe);
        assert!(!cfg.read.contains(&deep_run));
        assert!(cfg.write.contains(&workspace));
        let args = plan.bwrap_args(&ancestor, &probe, false).expect("args");
        assert!(!has_bind(&args, "--ro-bind", &deep_run));
        let bind_pos = |path: &Path| {
            args.windows(3)
                .position(|w| w == [Path::new("--bind"), path, path])
                .unwrap_or_else(|| panic!("missing --bind {}", path.display()))
        };
        let ws_pos = bind_pos(&workspace);
        assert!(ws_pos < bind_pos(&mid));
        assert!(bind_pos(&mid) < bind_pos(&deep_run));
        assert!(ws_pos < bind_pos(&scratch_mid));
        assert!(bind_pos(&scratch_mid) < bind_pos(&deep_scratch));
        let deep_git = deep_run.join(".git");
        assert!(args
            .windows(2)
            .any(|w| w == [Path::new("--tmpfs"), deep_git.as_path()]));

        // 4. Nested write roots merge to outermost (only one `--bind out`, no `--bind out/nested`).
        let nested_out = out.join("nested/leaf");
        std::fs::create_dir_all(&nested_out).expect("nested");
        let nested = builder()
            .write_roots(vec![nested_out.clone(), out.clone()])
            .build()
            .expect("p");
        let args = plan.bwrap_args(&nested, &probe, false).expect("args");
        assert!(has_bind(&args, "--bind", &out));
        assert!(!has_bind(&args, "--bind", &nested_out));

        // 5. `read_only_run_root` combined with `write_roots`: only `scratch` is writable
        //    (matching `Policy::writable_dirs` and Seatbelt).
        let both = builder()
            .write_roots(vec![out.clone()])
            .read_only_run_root()
            .build()
            .expect("p");
        let cfg = plan.confine_config(Level::Full, &both, &probe);
        assert!(cfg.read.contains(&run));
        assert!(!cfg.write.contains(&out));
        assert!(cfg.write.contains(&scratch));
        let args = plan.bwrap_args(&both, &probe, false).expect("args");
        assert!(has_bind(&args, "--ro-bind", &run));
        assert!(!has_bind(&args, "--bind", &out));
        assert!(has_bind(&args, "--bind", &scratch));

        // 6. Symlinked write root (direct or intermediate ancestor replaced after `Policy::build`)
        //    and a write root holding the probe binary are all refused.
        let swapped = root.join("swapped");
        std::fs::create_dir_all(&swapped).expect("swapped");
        let symlinked = builder()
            .write_roots(vec![swapped.clone()])
            .build()
            .expect("p");
        std::fs::remove_dir(&swapped).expect("rm");
        std::os::unix::fs::symlink(&out, &swapped).expect("symlink");
        assert_eq!(
            plan.bwrap_args(&symlinked, &probe, false),
            Err(Unavailable::PolicyNotExpressible)
        );
        let anc_parent = root.join("anc-parent");
        let anc_leaf = anc_parent.join("leaf");
        let anc_decoy = root.join("anc-decoy");
        std::fs::create_dir_all(&anc_leaf).expect("anc_leaf");
        std::fs::create_dir_all(anc_decoy.join("leaf")).expect("decoy");
        let anc_policy = builder().write_roots(vec![anc_leaf]).build().expect("p");
        std::fs::remove_dir_all(&anc_parent).expect("rm anc_parent");
        std::os::unix::fs::symlink(&anc_decoy, &anc_parent).expect("symlink anc");
        assert_eq!(
            plan.bwrap_args(&anc_policy, &probe, false),
            Err(Unavailable::PolicyNotExpressible)
        );
        let probe_inside_out = out.join("probe-in-root");
        std::fs::write(&probe_inside_out, b"").expect("probe-in-root");
        assert_eq!(
            plan.bwrap_args(&disjoint, &probe_inside_out, false),
            Err(Unavailable::ProbeInWriteRoot)
        );

        // 6b. When `run_root` itself holds the probe binary (no write roots), it is NOT refused:
        //     the binary's parents below `run_root` are pinned and the binary is re-bound RO last.
        let run_probe_dir = run.join("target/debug");
        std::fs::create_dir_all(&run_probe_dir).expect("target/debug");
        let run_probe = run_probe_dir.join("tammad");
        std::fs::write(&run_probe, b"").expect("tammad");
        let plain = builder().build().expect("plain");
        let args = plan.bwrap_args(&plain, &run_probe, false).expect("args");
        let bind_pos_plain = |path: &Path| {
            args.windows(3)
                .position(|w| w == [Path::new("--bind"), path, path])
                .unwrap_or_else(|| panic!("missing --bind {}", path.display()))
        };
        let ro_probe_pos = args
            .windows(3)
            .position(|w| {
                w == [
                    Path::new("--ro-bind"),
                    run_probe.as_path(),
                    run_probe.as_path(),
                ]
            })
            .expect("ro-bind probe");
        let run_pos = bind_pos_plain(&run);
        let target_pos = bind_pos_plain(&run.join("target"));
        let debug_pos = bind_pos_plain(&run_probe_dir);
        assert!(run_pos < target_pos && target_pos < debug_pos && debug_pos < ro_probe_pos);

        // 6c. `read_only_run_root` + `write_roots` with a worktree shared `.git` inside the
        //     inactive write root must not mount that unmounted `.git`.
        let ro_wt = root.join("ro-wt");
        let ro_ws = root.join("ro-ws");
        let ro_shared_git = ro_ws.join("repo/.git");
        let ro_wt_git = ro_shared_git.join("worktrees/ro-wt");
        for d in [&ro_wt, &ro_wt_git] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(
            ro_wt.join(".git"),
            format!("gitdir: {}\n", ro_wt_git.display()),
        )
        .expect("git");
        std::fs::write(ro_wt_git.join("commondir"), "../..\n").expect("commondir");
        let ro_wt_policy = crate::Policy::builder(
            crate::Purpose::AgentCommand,
            crate::RunPaths {
                run_root: ro_wt,
                scratch: scratch.clone(),
                home: home.clone(),
                state_root: state.clone(),
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ro_ws])
        .read_only_run_root()
        .build()
        .expect("ro_wt_policy");
        let args = plan
            .bwrap_args(&ro_wt_policy, &probe, false)
            .expect("ro_wt args");
        assert!(
            !has_bind(&args, "--ro-bind", &ro_shared_git),
            "inactive write root's shared .git must not be mounted"
        );

        // 7. Capabilities and Landlock-only (`Level::Reduced`) refusal that exercises the
        //    write-roots and read-only clauses independently of `deny_write`.
        assert!(LinuxBwrap::full().write_roots());
        assert!(!LinuxBwrap::reduced().write_roots());
        let mut control = builder()
            .for_self_test(probe.clone())
            .build()
            .expect("control");
        control.clear_deny_write_for_test();
        let control_plan = Plan::new(&control).expect("control plan");
        if control_plan.masks.is_empty() {
            assert!(
                LinuxBwrap::reduced()
                    .wrap(&control, ProbeLaunch::new(probe.clone(), Vec::new()))
                    .is_ok(),
                "control policy without deny_write/masks must pass Reduced::wrap"
            );
        }
        let mut reduced_wr = disjoint.clone();
        reduced_wr.clear_deny_write_for_test();
        assert_eq!(
            LinuxBwrap::reduced()
                .wrap(&reduced_wr, ProbeLaunch::new(probe.clone(), Vec::new()))
                .err(),
            Some(Unavailable::PolicyNotExpressible)
        );
        let mut reduced_ro = builder().read_only_run_root().build().expect("ro");
        reduced_ro.clear_deny_write_for_test();
        assert_eq!(
            LinuxBwrap::reduced()
                .wrap(&reduced_ro, ProbeLaunch::new(probe, Vec::new()))
                .err(),
            Some(Unavailable::PolicyNotExpressible)
        );
    }
}
