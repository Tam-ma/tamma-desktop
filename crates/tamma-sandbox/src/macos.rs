//! macOS backend: `sandbox-exec` (Seatbelt) with a deny-by-default profile.
//!
//! `sandbox-exec` has been marked deprecated since macOS 10.8 but ships and works on every
//! macOS Tamma supports (checked again by the self-test on each start). Seatbelt is inherited
//! across `fork` and `exec` and cannot be lifted by the confined process.
//!
//! What the profile allows (everything else is denied):
//! - reading the policy's read roots and the probe binary, never the deny rules, and the
//!   metadata of the folders above them (path lookups; no listing);
//! - reading and writing the run and scratch folders, except writing the run's `.git`; with
//!   write roots ([`Policy::write_roots`], `TAMMA_SANDBOX_WRITE_ROOTS`), reading the run folder
//!   and reading and writing only those roots and the scratch folder;
//! - a few device files (`/dev/null`, `/dev/zero`, `/dev/random`, `/dev/urandom`,
//!   `/dev/fd/*`); never `/dev/tty` or other terminals;
//! - `fork`/`exec`, signals and process info only within the same sandbox;
//! - a short list of system services (directory lookups, logging, notifications, trust
//!   evaluation); no keychain service, no DNS (`mDNSResponder`), no other IPC;
//! - outbound TCP only to `localhost` on the policy's allowed ports. No listening, no UDP,
//!   no pseudo-terminals, no POSIX semaphores; `sysctl` reads from a short list.
//!
//! A policy with local servers ([`crate::Network::local_server`]) also gets, over TCP and UDP,
//! bind and inbound on any port and outbound to any `localhost` port, plus Unix sockets
//! (bind, listen, connect) inside the writable folders only. Outbound to any other
//! address stays refused, and so does every Unix socket elsewhere (Tamma's own, Docker's).
//! Measured on macOS: `(local ip "localhost:0")` does not compile and port ranges don't
//! either, and a bind to port 0 is checked as port 0, so no port list covers the port the
//! kernel picks for `listen(0)`. `(local ... "localhost:N")` checks only the port, so a bind
//! to `0.0.0.0` or the LAN address passes too: Seatbelt can't keep a listener on loopback.
//! Tamma's own listeners ([`crate::Network::tamma_ports`]) are denied after that, by port: the
//! last matching rule wins.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use tamma_core::process::Cmd;

use crate::backend::{Backend, BackendKind, LocalServerReach, ProbeLaunch, Unavailable};
use crate::policy::{Deny, Policy};

/// The only `sandbox-exec` used: never one found through `PATH` or a project.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// System services a toolchain needs. No `com.apple.SecurityServer` / `securityd` (keychain),
/// no `com.apple.dnssd.service` (DNS).
const MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.notification_center",
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.trustd.agent",
];

/// The Seatbelt backend.
#[derive(Debug, Clone)]
pub struct Seatbelt {
    tool: PathBuf,
}

impl Seatbelt {
    /// Uses `/usr/bin/sandbox-exec`.
    pub fn system() -> Self {
        Self {
            tool: PathBuf::from(SANDBOX_EXEC),
        }
    }
}

impl Backend for Seatbelt {
    fn kind(&self) -> BackendKind {
        BackendKind::Seatbelt
    }

    fn local_server(&self) -> LocalServerReach {
        LocalServerReach::HostLoopback
    }

    fn write_roots(&self) -> bool {
        true
    }

    fn read_only_run_root(&self) -> bool {
        true
    }

    fn supports_proxy(&self) -> bool {
        true
    }

    fn outbound_internet(&self) -> bool {
        true
    }

    fn outbound_internet_blocks_loopback(&self) -> bool {
        true
    }

    fn check_available(&self) -> Result<(), Unavailable> {
        match std::fs::metadata(&self.tool) {
            Ok(m) if m.is_file() => Ok(()),
            _ => Err(Unavailable::ToolMissing),
        }
    }

    fn wrap(&self, policy: &Policy, probe: ProbeLaunch) -> Result<Cmd, Unavailable> {
        let profile = render(policy, probe.program())?;
        let mut cmd = Cmd::new(&self.tool);
        cmd.arg("-p")
            .arg(profile)
            .arg("--")
            .arg(probe.program())
            .args(probe.args());
        Ok(cmd)
    }
}

/// System links a path lookup follows.
const SYSTEM_LINKS: &[&str] = &[
    "/var",
    "/etc",
    "/tmp",
    "/private/var/db/xcode_select_link",
    "/private/var/select/developer_dir",
    "/private/var/select/sh",
];

/// `sysctl` names a toolchain reads (CPU count, OS version, limits). Nothing else.
const SYSCTL_PREFIXES: &[&str] = &["hw.", "machdep.cpu."];
const SYSCTL_NAMES: &[&str] = &[
    "kern.ostype",
    "kern.osrelease",
    "kern.osversion",
    "kern.osproductversion",
    "kern.version",
    "kern.hostname",
    "kern.argmax",
    "kern.ngroups",
    "kern.maxfilesperproc",
    "kern.maxfiles",
    "kern.clockrate",
    "kern.boottime",
    "kern.secure_kernel",
    "kern.usrstack64",
    "kern.pagesize",
    "sysctl.proc_translated",
    "vm.pagesize",
];

/// The Seatbelt profile for `policy`. Later rules win over earlier ones, which is how the
/// policy's precedence is kept. Seatbelt matches the resolved, stored-case path.
pub fn render(policy: &Policy, probe: &Path) -> Result<String, Unavailable> {
    let mut p = String::new();
    p.push_str("(version 1)\n(deny default)\n");
    p.push_str("(allow process-fork)\n(allow process-exec)\n");
    p.push_str("(allow signal (target same-sandbox))\n");
    p.push_str("(allow process-info* (target same-sandbox))\n");
    p.push_str("(allow sysctl-read");
    for s in SYSCTL_PREFIXES {
        let _ = write!(p, " (sysctl-name-prefix {})", lit_str(s)?);
    }
    for s in SYSCTL_NAMES {
        let _ = write!(p, " (sysctl-name {})", lit_str(s)?);
    }
    p.push_str(")\n");
    p.push_str("(allow mach-lookup");
    for s in MACH_SERVICES {
        let _ = write!(p, " (global-name {})", lit_str(s)?);
    }
    p.push_str(")\n");

    // Lookups of the folders above everything allowed (no listing, no reading).
    let roots = [policy.run_root(), policy.scratch()];
    let write_roots = policy.write_roots().unwrap_or(&[]);
    // Outermost writable folders: run + scratch, or write roots + scratch, or scratch only.
    let writable = policy.merged_writable_dirs();
    if !policy.is_read_only_run_root()
        && policy
            .write_roots()
            .is_some_and(|roots| roots.iter().any(|r| crate::policy::within(probe, r)))
    {
        return Err(Unavailable::ProbeInWriteRoot);
    }
    let mut ancestors: Vec<PathBuf> = Vec::new();
    for r in roots
        .iter()
        .copied()
        .chain(write_roots.iter().map(PathBuf::as_path))
        .chain(policy.write_files().iter().map(PathBuf::as_path))
        .chain(policy.read_roots().iter().map(PathBuf::as_path))
        .chain(policy.read_links().iter().map(PathBuf::as_path))
        .chain(std::iter::once(probe))
    {
        ancestors.extend(r.ancestors().skip(1).map(Path::to_path_buf));
    }
    ancestors.sort();
    ancestors.dedup();

    // 2. Read roots, and metadata of the folders above them. The system links themselves
    // (`/var`, `/etc`, `/tmp`, the developer folder link) must be readable to be followed.
    p.push_str("(allow file-read* (literal \"/\")");
    for l in SYSTEM_LINKS {
        let _ = write!(p, " (literal {})", lit_str(l)?);
    }
    for r in policy.read_roots() {
        let _ = write!(p, " (subpath {})", lit(r)?);
    }
    for l in policy.read_links() {
        let _ = write!(p, " (literal {})", lit(l)?);
    }
    p.push_str(")\n");
    p.push_str("(allow file-read-metadata");
    for a in &ancestors {
        let _ = write!(p, " (literal {})", lit(a)?);
    }
    p.push_str(")\n");

    // 3. Deny rules, metadata included. Name and prefix rules ignore case.
    p.push_str("(deny file-read*");
    for d in policy.deny_read() {
        match d {
            Deny::Path(path) => {
                let _ = write!(p, " (subpath {})", lit(path)?);
            }
            Deny::Prefix(path) => {
                let _ = write!(p, " (regex #\"^{}\")", regex_ci(path_str(path)?)?);
            }
            Deny::Name(name) => {
                // The name as a file, or as a folder anywhere above.
                let _ = write!(p, " (regex #\"/{}[^/]*(/|$)\")", regex_ci(name)?);
            }
        }
    }
    p.push_str(")\n");

    // The probe, wherever `tammad` is installed (it may sit under a denied folder).
    let _ = writeln!(
        p,
        "(allow file-read* file-map-executable (literal {}))",
        lit(probe)?
    );

    // 4. The run and scratch folders (and write roots), and lookups of the folders above them.
    p.push_str("(allow file-read-metadata");
    for r in roots
        .iter()
        .copied()
        .chain(write_roots.iter().map(PathBuf::as_path))
        .chain(policy.write_files().iter().map(PathBuf::as_path))
    {
        for a in r.ancestors().skip(1) {
            let _ = write!(p, " (literal {})", lit(a)?);
        }
    }
    p.push_str(")\n");
    if policy.write_roots().is_some() || policy.is_read_only_run_root() {
        // Write roots or read-only run root: the run folder is read only, unless a root below
        // holds it.
        let _ = writeln!(
            p,
            "(allow file-read* (subpath {}))",
            lit(policy.run_root())?
        );
    }
    p.push_str("(allow file-read* file-write*");
    for r in &writable {
        let _ = write!(p, " (subpath {})", lit(r)?);
    }
    p.push_str(")\n");

    // 5. Single writable files, and a few device files (never other terminals).
    if !policy.write_files().is_empty() {
        p.push_str("(allow file-read* file-write*");
        for f in policy.write_files() {
            let _ = write!(p, " (literal {})", lit(f)?);
        }
        p.push_str(")\n");
    }
    p.push_str("(allow file-read* file-write-data file-ioctl");
    for d in crate::defaults::DEVICE_FILES {
        let _ = write!(p, " (literal {})", lit_str(d)?);
    }
    p.push_str(" (regex #\"^/dev/fd/[0-9]+$\"))\n");

    // 6. Unwritable paths inside the run folder (and worktree shared git folders), plus literal
    //    pins on intermediate folders below a writable root (including the probe binary and its
    //    parents when a dev checkout's run folder holds it) so `run_root`, `scratch`, `.git`,
    //    the probe, and their ancestors cannot be renamed, removed, or symlink-swapped.
    if !policy.deny_write().is_empty() {
        p.push_str("(deny file-write*");
        for d in policy.deny_write() {
            let _ = write!(p, " (subpath {})", lit(d)?);
        }
        p.push_str(")\n");
    }
    let probe_in_writable = writable.iter().any(|w| crate::policy::within(probe, w));
    let pinned = policy.pinned_dirs_with_probe(probe_in_writable.then_some(probe));
    if !pinned.is_empty() || probe_in_writable {
        p.push_str("(deny file-write*");
        for dir in &pinned {
            let _ = write!(p, " (literal {})", lit(dir)?);
        }
        if probe_in_writable {
            let _ = write!(p, " (literal {})", lit(probe)?);
        }
        p.push_str(")\n");
    }

    // 7. Network: nothing but TCP to loopback on the allowed ports, or outbound internet for
    // `Purpose::DependencyInstall` (with localhost and all non-DNS Unix sockets still blocked).
    if policy.network().outbound_internet {
        if policy.purpose() != crate::policy::Purpose::DependencyInstall
            || policy.network().local_server
            || !policy.network().allowed_ports().is_empty()
        {
            return Err(Unavailable::PolicyNotExpressible);
        }
        p.push_str("(allow mach-lookup (global-name \"com.apple.dnssd.service\"))\n");
        p.push_str(
            "(allow network-outbound (remote unix-socket (literal \"/private/var/run/mDNSResponder\")))\n",
        );
        p.push_str("(allow network-outbound (remote ip))\n");
        p.push_str("(deny network-outbound (remote ip \"localhost:*\"))\n");
    }
    let ports = policy.network().allowed_ports();
    if ports.contains(&0) {
        return Err(Unavailable::PolicyNotExpressible);
    }
    if !ports.is_empty() {
        p.push_str("(allow network-outbound");
        for port in ports {
            let _ = write!(p, " (remote tcp \"localhost:{port}\")");
        }
        p.push_str(")\n");
    }
    if policy.network().local_server {
        if policy.network().file_watch {
            // Preview dev servers (Vite, Next.js, chokidar, Node `fs.watch(..., { recursive: true })`)
            // require macOS FSEvents; without it, `fs.watch` fails at startup with EMFILE.
            // Scoped strictly to preview launches (never ordinary checks/turns), and live
            // CoreServices FSEvents tests confirm `fseventsd` enforces Seatbelt's `file-read*`
            // rules so file names outside readable roots do not leak.
            p.push_str("(allow mach-lookup (global-name \"com.apple.FSEvents\"))\n");
        }
        // Local servers: bind and accept on any port (the kernel picks it for `listen(0)`),
        // connect to any port on this computer's loopback, over TCP and UDP. Unix sockets only
        // inside the writable folders (the run and scratch folders, or the write roots and
        // the scratch folder).
        p.push_str(
            "(allow network-bind network-inbound (local tcp \"localhost:*\") \
             (local udp \"localhost:*\"))\n",
        );
        p.push_str(
            "(allow network-outbound (remote tcp \"localhost:*\") (remote udp \"localhost:*\"))\n",
        );
        p.push_str("(allow network-bind network-inbound network-outbound");
        for r in &writable {
            let _ = write!(
                p,
                " (local unix-socket (subpath {0})) (remote unix-socket (subpath {0}))",
                lit(r)?
            );
        }
        p.push_str(")\n");
        // Last, so it wins over `localhost:*`: never Tamma's own listeners. A port 0 means a
        // broken registry, never "no port".
        let tamma = &policy.network().tamma_ports;
        if tamma.contains(&0) {
            return Err(Unavailable::PolicyNotExpressible);
        }
        if !tamma.is_empty() {
            p.push_str("(deny network-outbound");
            for port in tamma {
                let _ = write!(
                    p,
                    " (remote tcp \"localhost:{port}\") (remote udp \"localhost:{port}\")"
                );
            }
            p.push_str(")\n");
        }
    }
    Ok(p)
}

fn path_str(path: &Path) -> Result<&str, Unavailable> {
    path.to_str().ok_or(Unavailable::PolicyNotExpressible)
}

/// A Seatbelt string literal for `path`.
fn lit(path: &Path) -> Result<String, Unavailable> {
    lit_str(path_str(path)?)
}

/// A Seatbelt string literal. Text that would need escaping is refused rather than escaped.
fn lit_str(s: &str) -> Result<String, Unavailable> {
    if s.is_empty() || s.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(Unavailable::PolicyNotExpressible);
    }
    Ok(format!("\"{s}\""))
}

/// `s` as a literal inside a Seatbelt `#"..."` regex, matching any letter case.
fn regex_ci(s: &str) -> Result<String, Unavailable> {
    if s.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(Unavailable::PolicyNotExpressible);
    }
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            out.push('[');
            out.push(c.to_ascii_lowercase());
            out.push(c.to_ascii_uppercase());
            out.push(']');
        } else if ".^$|()[]{}*+?".contains(c) {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_refuse_what_needs_escaping() {
        assert!(lit_str("/a/b c").is_ok());
        assert_eq!(lit_str("/a\"b"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(lit_str("/a\\b"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(lit_str("/a\nb"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(regex_ci("a+b(1)").unwrap(), "[aA]\\+[bB]\\(1\\)");
        assert_eq!(regex_ci("/a\"b"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(regex_ci("/.Env1").unwrap(), "/\\.[eE][nN][vV]1");
    }

    #[test]
    fn only_a_local_server_policy_listens_and_reaches_local_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (home, state) = (root.join("home"), root.join("home/.tamma"));
        let (run, tmp) = (state.join("run"), state.join("tmp"));
        for d in [&run, &tmp] {
            std::fs::create_dir_all(d).unwrap();
        }
        let builder = || {
            crate::Policy::builder(
                crate::Purpose::AgentCommand,
                crate::RunPaths {
                    run_root: run.clone(),
                    scratch: tmp.clone(),
                    home: home.clone(),
                    state_root: state.clone(),
                },
            )
            .without_home_toolchains()
        };
        let probe = Path::new("/usr/bin/true");
        let plain = render(&builder().build().unwrap(), probe).unwrap();
        let open = render(&builder().local_servers().build().unwrap(), probe).unwrap();
        let preview = render(
            &builder().local_servers().file_watch().build().unwrap(),
            probe,
        )
        .unwrap();
        let fsevents = "(allow mach-lookup (global-name \"com.apple.FSEvents\"))";
        assert!(!plain.contains(fsevents), "plain must not allow FSEvents");
        assert!(
            !open.contains(fsevents),
            "ordinary local_servers policy must not allow FSEvents"
        );
        assert!(
            preview.contains(fsevents),
            "preview file_watch policy must allow FSEvents"
        );
        let unix = |dir: &Path| format!("(local unix-socket (subpath \"{}\"))", dir.display());
        for rule in [
            "network-bind".to_owned(),
            "network-inbound".to_owned(),
            "(remote tcp \"localhost:*\")".to_owned(),
            "(local udp \"localhost:*\")".to_owned(),
            "(remote udp \"localhost:*\")".to_owned(),
            unix(&run),
            unix(&tmp),
        ] {
            assert!(!plain.contains(&rule), "{rule}");
            assert!(open.contains(&rule), "{rule}");
            assert!(preview.contains(&rule), "{rule}");
        }
        // Every outbound rule names localhost or a Unix socket in the run or scratch folder.
        for line in open.lines().filter(|l| l.contains("network-outbound")) {
            assert!(
                !line.contains("(remote ip") && !line.contains("\"*:"),
                "{line}"
            );
        }
        // Links stay allowed: `python3 -m venv` and npm's `.bin` need them.
        assert!(!open.contains("SYMLINK"));
    }
}
