//! The policy model: what one confined command may read, write and reach.
//!
//! A [`Policy`] is built for one command from the run's folders ([`RunPaths`]) and what the
//! command is for ([`Purpose`]). Every path in it is absolute and canonical. Backends turn it into
//! OS rules and must keep this precedence, from weakest to strongest:
//!
//! 1. Everything is denied.
//! 2. [`Policy::read_roots`] are readable (system folders, toolchains, the probe).
//! 3. [`Policy::deny_read`] is unreadable, even inside a read root (secrets, other apps, Tamma's
//!    state root).
//! 4. The run folder and its scratch folder are readable and writable, even inside a denied
//!    region (runs live under the state root). With [`Policy::write_roots`]
//!    (`TAMMA_SANDBOX_WRITE_ROOTS`) the run folder is only readable, and the writable folders
//!    are those roots and the scratch folder ([`Policy::writable_dirs`]).
//! 5. [`Policy::write_files`] are writable (single files, such as a hook's message file).
//! 6. [`Policy::deny_write`] is not writable, even inside the run folder (its `.git`).
//! 7. Network: outbound only to loopback on [`Network::loopback_ports`] and the proxy port.
//!    With [`Network::local_server`] (`net.listen.local`: every agent command of a turn, while
//!    the person's local-servers setting is on) the command may also run local servers and
//!    reach them: see [`crate::LocalServerReach`] for what that reaches on each backend.
//!
//! A backend that cannot express a rule must refuse the policy
//! ([`crate::Unavailable::PolicyNotExpressible`]), never drop the rule.

use std::path::{Path, PathBuf};

/// What the command is for. It sets the environment defaults; the limits are the same for all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Purpose {
    /// A shell command an agent asked for (provider CLI shell, `shell.run.sandboxed`).
    AgentCommand,
    /// A git hook Tamma's own git operation would run.
    GitHook,
    /// A workspace setup step.
    SetupStep,
    /// A dependency install (`npm ci`, `pip install`, `cargo fetch`). Reaches the network only
    /// through the proxy, and only to the hosts it allows.
    DependencyInstall,
}

impl Purpose {
    /// Closed code for events and logs.
    pub fn code(self) -> &'static str {
        match self {
            Purpose::AgentCommand => "agent_command",
            Purpose::GitHook => "git_hook",
            Purpose::SetupStep => "setup_step",
            Purpose::DependencyInstall => "dependency_install",
        }
    }
}

/// The run's folders. All must exist; they are canonicalized when the policy is built.
#[derive(Debug, Clone)]
pub struct RunPaths {
    /// The run folder (a managed worktree). Readable and writable.
    pub run_root: PathBuf,
    /// The run's scratch folder (`Workspace::scratch_dir`): `TMPDIR`. Readable and writable.
    pub scratch: PathBuf,
    /// The person's home folder.
    pub home: PathBuf,
    /// Tamma's state root (`~/.tamma` by default). Unreadable except the run and scratch folders.
    pub state_root: PathBuf,
}

/// A rule that makes paths unreadable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deny {
    /// This path and everything under it.
    Path(PathBuf),
    /// Every path whose text starts with this one (`~/.claude` covers `~/.claude.json` and
    /// `~/.claude-work/`).
    Prefix(PathBuf),
    /// Every file or folder whose name starts with this text (`.env` covers `.env.local`),
    /// anywhere outside the run and scratch folders.
    Name(String),
}

/// The proxy a confined command may use for the network.
#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    /// Loopback port Tamma's proxy (or Linux in-namespace proxy bridge) listens on.
    pub port: u16,
    /// Host names the proxy lets through. The OS rules only allow the proxy port; the proxy
    /// enforces the hosts.
    pub hosts: Vec<String>,
    /// Optional one-time `user:pass` credential embedded in the proxy URL. Redacted in `Debug`.
    pub auth: Option<String>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy")
            .field("port", &self.port)
            .field("hosts", &self.hosts)
            .field("has_auth", &self.auth.is_some())
            .finish()
    }
}

/// Network limits. With no ports and no proxy the command has no network at all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Network {
    /// Loopback ports the run owns (`run_ports::listening`) the command may connect to.
    pub loopback_ports: Vec<u16>,
    /// The proxy, if the command may use one.
    pub proxy: Option<Proxy>,
    /// The command may run local servers and reach them (`net.listen.local`): listen on any
    /// port, including one the kernel picks (`listen(0)`), and connect to it, over TCP and
    /// UDP, and use Unix sockets in the run and scratch folders. What it reaches depends on the
    /// backend ([`crate::Backend::local_server`]). Outbound past this computer is unchanged.
    pub local_server: bool,
    /// Loopback ports Tamma itself listens on (its gateway, sign-in callbacks, previews:
    /// `register_tamma_port`), read when the turn starts. A command never connects to them, even
    /// with [`Network::local_server`]: opening local servers for the app being built must not
    /// open Tamma itself to the agent.
    pub tamma_ports: Vec<u16>,
    /// Allow macOS FSEvents file-watching (`com.apple.FSEvents`) for confined preview dev servers
    /// only (requires [`Network::local_server`]). Ordinary shell commands and project checks keep
    /// this `false`.
    pub file_watch: bool,
    /// Outbound internet for `Purpose::DependencyInstall` only. On macOS Seatbelt, localhost
    /// and Unix sockets (except `/private/var/run/mDNSResponder`) remain blocked while LAN is
    /// not blocked. On Linux bwrap, the host network namespace is shared so outbound internet
    /// works while filesystem paths (other projects, tokens, Docker/SSH sockets) remain closed
    /// via mount namespace and Landlock (localhost and LAN are not blocked).
    pub outbound_internet: bool,
    /// The turn's own network that the command joins (Linux bwrap,
    /// [`crate::LocalServerReach::Private`]), so a server one command starts is reachable from
    /// the next. Set with [`PolicyBuilder::run_network`].
    #[cfg(target_os = "linux")]
    pub run_network: Option<crate::linux::RunNetworkId>,
    /// Private network namespace hosting the TCP-to-Unix proxy bridge for a sandboxed dependency
    /// install (Linux bwrap full). Set with [`PolicyBuilder::proxy_network`].
    #[cfg(target_os = "linux")]
    pub proxy_network: Option<crate::linux::RunNetworkId>,
}

impl Network {
    /// Every loopback port the command may connect to (run ports, then the proxy).
    pub fn allowed_ports(&self) -> Vec<u16> {
        let mut ports = self.loopback_ports.clone();
        if let Some(p) = &self.proxy {
            ports.push(p.port);
        }
        ports.sort_unstable();
        ports.dedup();
        ports
    }
}

/// Package registries a dependency install may reach through the proxy by default (HTTPS port
/// 443 only, public IP addresses only).
///
/// Notes:
/// - `crates.io` is omitted because Cargo's sparse index (`index.crates.io/config.json`) points
///   crate downloads directly to `static.crates.io`, leaving `crates.io` only for publish/API.
/// - `index.rubygems.org` is Bundler's read-only compact index CDN.
/// - `nodejs.org` serves read-only official Node.js headers needed by `node-gyp` native builds.
/// - `upload.pypi.org`, GitHub (`github.com`, `objects.githubusercontent.com`, etc.), and cloud
///   storage / third-party binary CDNs are excluded because hosts where anyone can upload are a
///   data-exfiltration path through an opaque HTTPS tunnel.
/// - `registry.npmjs.org` and `rubygems.org` serve both downloads and publishing on the same host
///   and the proxy tunnels HTTPS without opening it, so the allowlist greatly narrows exfiltration
///   without completely closing it on those hosts.
pub const REGISTRY_HOSTS: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "nodejs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "index.crates.io",
    "static.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
    "rubygems.org",
    "index.rubygems.org",
    "repo.maven.apache.org",
];

/// Why a policy could not be built. Closed codes only: no paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PolicyError {
    #[error("policy.path_missing")]
    PathMissing,
    #[error("policy.path_not_absolute")]
    NotAbsolute,
    /// The run or scratch folder, or a write root, is `/`, the home folder, the state root, or
    /// holds one of them.
    #[error("policy.root_too_broad")]
    RootTooBroad,
    /// The run or scratch folder, or a write root, is inside a denied region (other than one
    /// that holds the state root, when the folder is inside the state root), or holds a denied
    /// path.
    #[error("policy.root_in_denied")]
    RootInDenied,
    /// An extra read root is `/`, the home folder or holds it, or holds the state root.
    #[error("policy.read_root_too_broad")]
    ReadRootTooBroad,
    /// A writable file is a folder, or in a denied region.
    #[error("policy.write_file_rejected")]
    WriteFileRejected,
    /// A run path is not a folder.
    #[error("policy.not_a_directory")]
    NotADirectory,
    /// Port 0 in the loopback ports or the proxy.
    #[error("policy.bad_port")]
    BadPort,
    /// Proxy credential contains characters unsafe for a proxy URL.
    #[error("policy.invalid_proxy_auth")]
    InvalidProxyAuth,
    /// Outbound internet was requested for a purpose other than `Purpose::DependencyInstall`.
    #[error("policy.outbound_internet_not_allowed")]
    OutboundInternetNotAllowed,
}

impl PolicyError {
    pub fn code(self) -> &'static str {
        match self {
            PolicyError::PathMissing => "policy.path_missing",
            PolicyError::NotAbsolute => "policy.path_not_absolute",
            PolicyError::RootTooBroad => "policy.root_too_broad",
            PolicyError::RootInDenied => "policy.root_in_denied",
            PolicyError::ReadRootTooBroad => "policy.read_root_too_broad",
            PolicyError::WriteFileRejected => "policy.write_file_rejected",
            PolicyError::NotADirectory => "policy.not_a_directory",
            PolicyError::BadPort => "policy.bad_port",
            PolicyError::InvalidProxyAuth => "policy.invalid_proxy_auth",
            PolicyError::OutboundInternetNotAllowed => "policy.outbound_internet_not_allowed",
        }
    }
}

/// The limits for one confined command. Built with [`Policy::builder`].
#[derive(Clone)]
pub struct Policy {
    purpose: Purpose,
    run_root: PathBuf,
    scratch: PathBuf,
    home: PathBuf,
    state_root: PathBuf,
    read_roots: Vec<PathBuf>,
    read_links: Vec<PathBuf>,
    deny_read: Vec<Deny>,
    write_files: Vec<PathBuf>,
    write_roots: Option<Vec<PathBuf>>,
    read_only_run_root: bool,
    deny_write: Vec<PathBuf>,
    network: Network,
    env: Vec<(String, String)>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let auth = self.network.proxy.as_ref().and_then(|p| p.auth.as_deref());
        let redacted_env: Vec<(&str, String)> = self
            .env
            .iter()
            .map(|(k, v)| {
                let shown = match auth {
                    Some(secret) if !secret.is_empty() && v.contains(secret) => {
                        v.replace(secret, "<redacted>")
                    }
                    _ => v.clone(),
                };
                (k.as_str(), shown)
            })
            .collect();
        f.debug_struct("Policy")
            .field("purpose", &self.purpose)
            .field("run_root", &self.run_root)
            .field("scratch", &self.scratch)
            .field("home", &self.home)
            .field("state_root", &self.state_root)
            .field("read_roots", &self.read_roots)
            .field("read_links", &self.read_links)
            .field("deny_read", &self.deny_read)
            .field("write_files", &self.write_files)
            .field("write_roots", &self.write_roots)
            .field("read_only_run_root", &self.read_only_run_root)
            .field("deny_write", &self.deny_write)
            .field("network", &self.network)
            .field("env", &redacted_env)
            .finish()
    }
}

impl Policy {
    pub fn builder(purpose: Purpose, paths: RunPaths) -> PolicyBuilder {
        PolicyBuilder {
            purpose,
            paths,
            read_roots: Vec::new(),
            write_files: Vec::new(),
            write_roots: None,
            read_only_run_root: false,
            network: Network::default(),
            toolchains: true,
            self_test_probe: None,
        }
    }

    pub fn purpose(&self) -> Purpose {
        self.purpose
    }
    /// The run folder: readable and writable.
    pub fn run_root(&self) -> &Path {
        &self.run_root
    }
    /// The scratch folder (`TMPDIR`): readable and writable.
    pub fn scratch(&self) -> &Path {
        &self.scratch
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    /// Tamma's state root: denied, except the run and scratch folders inside it.
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }
    /// Readable folders (system, toolchains, extras). Existing paths only.
    pub fn read_roots(&self) -> &[PathBuf] {
        &self.read_roots
    }
    /// Links (not followed here) on the way to a read root, such as a linked `~/.cargo`. Only
    /// the link itself is readable, so it can be followed; the target is a read root.
    pub fn read_links(&self) -> &[PathBuf] {
        &self.read_links
    }
    /// Unreadable paths; beat [`Self::read_roots`], lose to the run and scratch folders.
    pub fn deny_read(&self) -> &[Deny] {
        &self.deny_read
    }
    /// Single writable files outside the run folder.
    pub fn write_files(&self) -> &[PathBuf] {
        &self.write_files
    }
    /// The only folders writable besides the scratch folder, when the policy names them
    /// (`TAMMA_SANDBOX_WRITE_ROOTS`): the run folder is then only readable, unless it is inside
    /// one. `None`: the run folder is writable, as always.
    pub fn write_roots(&self) -> Option<&[PathBuf]> {
        self.write_roots.as_deref()
    }
    /// True when the run folder is mounted/permitted read-only (only `scratch` is writable).
    pub fn is_read_only_run_root(&self) -> bool {
        self.read_only_run_root
    }
    /// The folders a command may write in (before [`Self::deny_write`]): the run folder and the
    /// scratch folder, or with [`Self::write_roots`] those roots and the scratch folder, or with
    /// [`Self::is_read_only_run_root`] only the scratch folder.
    pub fn writable_dirs(&self) -> Vec<&Path> {
        if self.read_only_run_root {
            return vec![self.scratch.as_path()];
        }
        match &self.write_roots {
            None => vec![self.run_root.as_path(), self.scratch.as_path()],
            Some(roots) => roots
                .iter()
                .map(PathBuf::as_path)
                .chain(std::iter::once(self.scratch.as_path()))
                .collect(),
        }
    }
    /// Outermost writable directories from [`Self::writable_dirs`], preserving order.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) fn merged_writable_dirs(&self) -> Vec<&Path> {
        let dirs = self.writable_dirs();
        let mut out: Vec<&Path> = Vec::new();
        for &d in &dirs {
            if out.iter().any(|&o| within(d, o)) {
                continue;
            }
            out.retain(|&o| !within(o, d));
            out.push(d);
        }
        out
    }

    /// Existing folders strictly below an outermost writable directory on the path to
    /// `run_root`, `scratch`, any `deny_write` entry, or `probe` (parent-before-child). Pinning
    /// these prevents a confined command from renaming, removing, or symlink-swapping the run
    /// folder, scratch folder, `.git` parent, probe parent, or any intermediate ancestor to
    /// bypass write limits.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) fn pinned_dirs_with_probe(&self, probe: Option<&Path>) -> Vec<PathBuf> {
        let writable = self.merged_writable_dirs();
        let mut out: Vec<PathBuf> = Vec::new();
        let mut pin = |target: &Path| {
            for &w in &writable {
                if !within(target, w) || within(w, target) {
                    continue;
                }
                let mut cur = Some(target);
                while let Some(dir) = cur {
                    if within(w, dir) {
                        break;
                    }
                    if !self.deny_write.iter().any(|dw| within(dir, dw)) {
                        out.push(dir.to_path_buf());
                    }
                    cur = dir.parent();
                }
            }
        };
        pin(&self.run_root);
        pin(&self.scratch);
        for d in &self.deny_write {
            if let Some(parent) = d.parent() {
                pin(parent);
            }
        }
        if let Some(probe) = probe {
            if let Some(parent) = probe.parent() {
                pin(parent);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    pub(crate) fn pinned_dirs(&self) -> Vec<PathBuf> {
        self.pinned_dirs_with_probe(None)
    }

    /// Paths inside the run folder (or active write roots / scratch) that stay unwritable:
    /// `.git` (plus worktree gitdir/commondir), `.claude`, `.mcp.json`, `.tamma`, and any
    /// symlink targets they resolve to inside writable folders.
    pub fn deny_write(&self) -> &[PathBuf] {
        &self.deny_write
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn clear_deny_write_for_test(&mut self) {
        self.deny_write.clear();
    }
    pub fn network(&self) -> &Network {
        &self.network
    }
    /// Variables the sandbox sets on the command, last, over the caller's.
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// Whether `path` is in a region the run may write (one of [`Self::writable_dirs`], outside
    /// [`Self::deny_write`], or one of [`Self::write_files`]).
    pub fn may_write(&self, path: &Path) -> bool {
        if self.deny_write.iter().any(|d| path.starts_with(d)) {
            return false;
        }
        self.write_files.iter().any(|f| f == path)
            || self.writable_dirs().iter().any(|d| path.starts_with(d))
    }
}

/// Builds a [`Policy`]. Defaults: no network, the platform's system read roots and the
/// toolchain folders under home that exist.
#[derive(Debug)]
pub struct PolicyBuilder {
    purpose: Purpose,
    paths: RunPaths,
    read_roots: Vec<PathBuf>,
    write_files: Vec<PathBuf>,
    write_roots: Option<Vec<PathBuf>>,
    read_only_run_root: bool,
    network: Network,
    toolchains: bool,
    self_test_probe: Option<PathBuf>,
}

impl PolicyBuilder {
    /// Loopback ports the run owns. Snapshot at spawn time.
    pub fn loopback_ports(mut self, ports: Vec<u16>) -> Self {
        self.network.loopback_ports = ports;
        self
    }

    /// Lets the command run local servers and reach them ([`Network::local_server`]), on a
    /// backend that shares this computer's loopback (macOS Seatbelt).
    pub fn local_servers(mut self) -> Self {
        self.network.local_server = true;
        self
    }

    /// Loopback ports Tamma itself listens on, which the command never connects to
    /// ([`Network::tamma_ports`]).
    pub fn tamma_ports(mut self, ports: Vec<u16>) -> Self {
        self.network.tamma_ports = ports;
        self
    }

    /// Lets the command run local servers in the turn's own network and reach them there
    /// ([`Network::run_network`], Linux bwrap).
    #[cfg(target_os = "linux")]
    pub fn run_network(mut self, network: crate::linux::RunNetworkId) -> Self {
        self.network.local_server = true;
        self.network.run_network = Some(network);
        self
    }

    /// Lets a confined preview dev server use macOS FSEvents file watching (`com.apple.FSEvents`)
    /// in addition to [`Self::local_servers`]. Not set for ordinary shell commands or checks.
    pub fn file_watch(mut self) -> Self {
        self.network.file_watch = true;
        self
    }

    /// Network through Tamma's proxy on `port`, to `hosts` only.
    pub fn proxy(mut self, port: u16, hosts: Vec<String>) -> Self {
        self.network.proxy = Some(Proxy {
            port,
            hosts,
            auth: None,
        });
        self
    }

    /// Network through Tamma's proxy on `port`, to `hosts` only, using a one-time `user:pass`
    /// credential embedded in the proxy URL.
    pub fn proxy_with_auth(mut self, port: u16, hosts: Vec<String>, auth: String) -> Self {
        self.network.proxy = Some(Proxy {
            port,
            hosts,
            auth: Some(auth),
        });
        self
    }

    /// Joins the private network namespace hosting a dependency install's proxy bridge (Linux
    /// bwrap full). Does not enable [`Network::local_server`].
    #[cfg(target_os = "linux")]
    pub fn proxy_network(mut self, network: crate::linux::RunNetworkId) -> Self {
        self.network.proxy_network = Some(network);
        self
    }

    /// Allows outbound internet for `Purpose::DependencyInstall` only. Any other purpose fails
    /// closed with [`PolicyError::OutboundInternetNotAllowed`].
    pub fn outbound_internet(mut self, allow: bool) -> Self {
        self.network.outbound_internet = allow;
        self
    }

    /// An extra read-only folder (a toolchain in an unusual place, the repository's shared git
    /// folder). Must exist.
    pub fn read_only(mut self, path: impl Into<PathBuf>) -> Self {
        self.read_roots.push(path.into());
        self
    }

    /// A single extra writable file (a hook's message file). Must exist and not be a folder.
    pub fn write_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.write_files.push(path.into());
        self
    }

    /// The only folders writable besides the scratch folder (`TAMMA_SANDBOX_WRITE_ROOTS`). Each
    /// must be an absolute, existing folder, and is held to the same limits as the run folder
    /// (not `/`, home or the state root, nor holding them; not in a denied region). The run
    /// folder stays readable, and writable only inside one of them. A backend that cannot
    /// express this refuses the policy.
    pub fn write_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.write_roots = Some(roots);
        self
    }

    /// Keep the run folder read-only; only the scratch folder is writable.
    pub fn read_only_run_root(mut self) -> Self {
        self.read_only_run_root = true;
        self
    }

    /// Leave out the default toolchain folders under home (tests, or a caller that lists its
    /// own with [`Self::read_only`]).
    pub fn without_home_toolchains(mut self) -> Self {
        self.toolchains = false;
        self
    }

    /// Minimal read roots for `Sandbox::start_with`'s `Mode::Noop` self-test: omits home
    /// toolchains and heavy non-library system trees on Linux while keeping every deny rule.
    pub(crate) fn for_self_test(mut self, probe: PathBuf) -> Self {
        self.toolchains = false;
        self.self_test_probe = Some(probe);
        self
    }

    pub fn build(self) -> Result<Policy, PolicyError> {
        let run_root = canonical_dir(&self.paths.run_root)?;
        let scratch = canonical_dir(&self.paths.scratch)?;
        let home = canonical_dir(&self.paths.home)?;
        let state_root = canonical_dir(&self.paths.state_root)?;
        if self.network.allowed_ports().contains(&0) {
            return Err(PolicyError::BadPort);
        }
        if let Some(auth) = self.network.proxy.as_ref().and_then(|p| p.auth.as_deref()) {
            let valid = !auth.is_empty()
                && auth.len() <= 256
                && auth
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-' || b == b'_');
            if !valid {
                return Err(PolicyError::InvalidProxyAuth);
            }
        }
        if self.network.outbound_internet
            && (self.purpose != Purpose::DependencyInstall
                || self.network.local_server
                || !self.network.allowed_ports().is_empty())
        {
            return Err(PolicyError::OutboundInternetNotAllowed);
        }

        let write_roots = match &self.write_roots {
            None => None,
            // Named but empty would mean "the scratch folder only": refused, never guessed.
            Some(roots) if roots.is_empty() => return Err(PolicyError::PathMissing),
            Some(roots) => {
                let mut out: Vec<PathBuf> = Vec::new();
                for r in roots {
                    let r = canonical_dir(r)?;
                    if !out.contains(&r) {
                        out.push(r);
                    }
                }
                Some(out)
            }
        };

        let deny_read = crate::defaults::deny_read(&home, &state_root);
        for (root, is_write_root) in [(&run_root, false), (&scratch, false)]
            .into_iter()
            .chain(write_roots.iter().flatten().map(|r| (r, true)))
        {
            if root.parent().is_none() || home.starts_with(root) || state_root.starts_with(root) {
                return Err(PolicyError::RootTooBroad);
            }
            #[cfg(target_os = "linux")]
            if is_write_root && is_linux_shared_socket_root(root) {
                return Err(PolicyError::RootTooBroad);
            }
            // Inside the state root is expected (managed worktrees, scratch), even when the
            // state root itself sits in a denied folder (`~/Library/Application Support`).
            let in_state = root.starts_with(&state_root);
            let conflicts = deny_read.iter().any(|d| match d {
                Deny::Path(p) => {
                    // Holding a denied path would re-allow it (the run beats the deny rules).
                    within(p, root) || (within(root, p) && !(in_state && within(&state_root, p)))
                }
                Deny::Prefix(p) => {
                    within(p, root)
                        || (path_has_text_prefix(root, p)
                            && !(in_state && path_has_text_prefix(&state_root, p)))
                }
                Deny::Name(n) => {
                    is_write_root
                        && root.components().any(|c| match c.as_os_str().to_str() {
                            Some(c) => name_matches(c, n),
                            None => true,
                        })
                }
            });
            if conflicts {
                return Err(PolicyError::RootInDenied);
            }
            if is_write_root {
                // Only inspect segments outside `state_root` so a write root inside
                // `~/.tamma/...` is not rejected for `state_root`'s own `.tamma` segment.
                let checked = if in_state {
                    root.strip_prefix(&state_root).unwrap_or(root)
                } else {
                    root.as_path()
                };
                let hits_protected = checked.components().any(|c| match c.as_os_str().to_str() {
                    Some(s) => is_protected_checkout_component(s),
                    None => true,
                });
                if hits_protected {
                    return Err(PolicyError::RootInDenied);
                }
            }
        }
        // Merge nested write roots after validating every entry, keeping only the outermost.
        let write_roots = write_roots.map(|roots| {
            roots
                .iter()
                .filter(|r| !roots.iter().any(|o| o != *r && within(r, o)))
                .cloned()
                .collect::<Vec<_>>()
        });

        let too_broad =
            |r: &Path| r.parent().is_none() || home.starts_with(r) || state_root.starts_with(r);
        let mut read_roots = match &self.self_test_probe {
            Some(probe) => crate::defaults::self_test_system_read_roots(probe),
            None => crate::defaults::system_read_roots(),
        };
        let mut read_links = Vec::new();
        if self.toolchains {
            read_links = crate::defaults::home_toolchain_links(&home);
            // A toolchain folder that leads to home or above is left out, not followed.
            read_roots.extend(
                crate::defaults::home_toolchains(&home)
                    .into_iter()
                    .filter(|t| !too_broad(t)),
            );
        }
        for extra in &self.read_roots {
            let extra = canonical(extra)?;
            if too_broad(&extra) {
                return Err(PolicyError::ReadRootTooBroad);
            }
            read_roots.push(extra);
        }
        read_roots.sort();
        read_roots.dedup();

        let mut write_files = Vec::new();
        for f in &self.write_files {
            let f = canonical(f)?;
            let denied = f.is_dir()
                || f.starts_with(&state_root)
                || deny_read.iter().any(|d| match d {
                    Deny::Path(p) => within(&f, p),
                    Deny::Prefix(p) => path_has_text_prefix(&f, p),
                    Deny::Name(n) => f.components().any(|c| match c.as_os_str().to_str() {
                        Some(c) => name_matches(c, n),
                        None => true,
                    }),
                });
            if denied {
                return Err(PolicyError::WriteFileRejected);
            }
            write_files.push(f);
        }

        let effective_write_roots = if self.read_only_run_root {
            None
        } else {
            write_roots.as_deref()
        };
        let deny_write = checkout_deny_write(&run_root, &scratch, effective_write_roots);
        if let Some(roots) = effective_write_roots {
            if roots
                .iter()
                .any(|r| deny_write.iter().any(|dw| within(r, dw)))
            {
                return Err(PolicyError::RootInDenied);
            }
        }
        let env = default_env(&scratch, &self.network);
        Ok(Policy {
            purpose: self.purpose,
            run_root,
            scratch,
            home,
            state_root,
            read_roots,
            read_links,
            deny_read,
            write_files,
            write_roots,
            read_only_run_root: self.read_only_run_root,
            deny_write,
            network: self.network,
            env,
        })
    }
}

/// Whether a file or folder name matches a [`Deny::Name`] rule. Case-insensitive where the
/// file system usually is (macOS, Windows).
pub(crate) fn name_matches(component: &str, name: &str) -> bool {
    if case_insensitive_fs() {
        component.to_lowercase().starts_with(&name.to_lowercase())
    } else {
        component.starts_with(name)
    }
}

/// Top-level checkout entries that confined shell commands may never modify or create
/// (beside `.git`): writing or planting them alters harness or tool settings; normal edits go
/// through the file-edit tool, which asks.
const PROTECTED_CHECKOUT_NAMES: &[&str] = &[".claude", ".mcp.json", ".tamma"];

fn is_protected_checkout_component(component: &str) -> bool {
    let check = |name: &str| {
        if case_insensitive_fs() {
            component.eq_ignore_ascii_case(name)
        } else {
            component == name
        }
    };
    check(".git") || PROTECTED_CHECKOUT_NAMES.iter().any(|&n| check(n))
}

/// Reads the first trimmed non-empty line of a small regular file (at most 4 KiB) without
/// following symlinks or blocking on FIFOs/devices.
fn read_small_line(path: &Path) -> Option<String> {
    use std::io::Read;
    const LIMIT: u64 = 4096;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
            .open(path)
            .ok()?
    };
    #[cfg(not(unix))]
    let file = {
        if !std::fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        std::fs::File::open(path).ok()?
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut buf).ok()?;
    if buf.len() > LIMIT as usize {
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Paths inside `run_root` and every active write root that confined shell commands may never
/// modify or create:
/// - `.git` (plus symlink targets, worktree `gitdir:` files, and shared `commondir` whenever
///   they resolve inside `run_root`, `scratch`, or any active write root): writing any of these
///   would plant hooks or config that Tamma's own git later runs unconfined.
/// - `.claude`, `.mcp.json`, and `.tamma` (plus symlink targets of those entries or their
///   settings files when they resolve inside any writable folder): writing or planting them
///   would alter harness or tool settings; normal edits go through the file-edit tool, which asks.
fn checkout_deny_write(
    run_root: &Path,
    scratch: &Path,
    write_roots: Option<&[PathBuf]>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let inside = |p: &Path| {
        within(p, run_root)
            || within(p, scratch)
            || write_roots.into_iter().flatten().any(|r| within(p, r))
    };

    for root in
        std::iter::once(run_root).chain(write_roots.into_iter().flatten().map(PathBuf::as_path))
    {
        let dot_git = root.join(".git");
        out.push(dot_git.clone());
        if let Ok(real) = std::fs::canonicalize(&dot_git) {
            if real != dot_git && inside(&real) {
                out.push(real.clone());
            }
            // A worktree's `.git` file: `gitdir: <path>`. Read the resolved `real` path (so a
            // `.git` symlink to a regular worktree file still protects its `gitdir:`/`commondir`
            // on macOS); `read_small_line` enforces regular files only, 4 KiB cap, and
            // non-blocking open.
            if let Some(dir) = read_small_line(&real)
                .as_deref()
                .and_then(|l| l.strip_prefix("gitdir:"))
                .map(str::trim)
            {
                let dir = Path::new(dir);
                let dir = if dir.is_absolute() {
                    dir.to_path_buf()
                } else {
                    root.join(dir)
                };
                if let Some(r) = crate::defaults::resolve(&dir) {
                    if inside(&r) {
                        out.push(r.clone());
                    }
                    // Also protect the shared Git directory (`commondir`) if it lives inside any
                    // writable folder: that is where worktree hooks and shared config live.
                    if let Some(common_raw) = read_small_line(&r.join("commondir")) {
                        let common = Path::new(&common_raw);
                        let common = if common.is_absolute() {
                            common.to_path_buf()
                        } else {
                            r.join(common)
                        };
                        if let Some(c) = crate::defaults::resolve(&common) {
                            if inside(&c) {
                                out.push(c);
                            }
                        }
                    }
                }
            }
        }

        for &name in PROTECTED_CHECKOUT_NAMES {
            let p = root.join(name);
            out.push(p.clone());
            if let Ok(real) = std::fs::canonicalize(&p) {
                if real != p && inside(&real) {
                    out.push(real);
                }
            }
            if std::fs::symlink_metadata(&p)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
            {
                let subfiles: &[&str] = match name {
                    ".claude" => &["settings.json", "settings.local.json"],
                    ".tamma" => &["local.toml", "config.json"],
                    _ => &[],
                };
                for &sub in subfiles {
                    let sp = p.join(sub);
                    if std::fs::symlink_metadata(&sp).is_ok_and(|m| m.file_type().is_symlink()) {
                        if let Ok(real) = std::fs::canonicalize(&sp) {
                            if inside(&real) && !within(&real, &p) {
                                out.push(real);
                            }
                        }
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    // Keep only outermost paths (e.g. a shared `.git` covers its `worktrees/<name>` child).
    let mut kept: Vec<PathBuf> = Vec::new();
    for p in out {
        if !kept.iter().any(|k| within(&p, k)) {
            kept.push(p);
        }
    }
    kept
}

/// Whether `path` still exists as a real directory and resolves to itself (no component was
/// replaced by a symlink since the policy was built).
pub(crate) fn resolves_to_self(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        && std::fs::canonicalize(path).is_ok_and(|real| real == path)
}

#[cfg(target_os = "linux")]
fn is_linux_shared_socket_root(root: &Path) -> bool {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    linux_shared_socket_root(root, xdg.as_deref())
}

/// On Linux, `/tmp`, `/run`, `/dev/shm`, `/var/run`, and `$XDG_RUNTIME_DIR` host other
/// processes' Unix sockets (`ssh-agent`, `tmux`, `docker.sock`, D-Bus), which seccomp's
/// `AF_UNIX` allowance reaches whenever mounted. Refuse those shared folders themselves (and
/// ancestors holding them) as write roots; folders below them stay allowed.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn linux_shared_socket_root(root: &Path, xdg_runtime_dir: Option<&Path>) -> bool {
    let mut shared: Vec<PathBuf> = ["/tmp", "/run", "/dev/shm", "/var/run"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    if let Some(xdg) = xdg_runtime_dir.filter(|p| p.is_absolute()) {
        shared.push(xdg.to_path_buf());
    }
    let extra: Vec<PathBuf> = shared
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect();
    shared.extend(extra);
    shared.iter().any(|s| s.starts_with(root))
}

fn canonical(p: &Path) -> Result<PathBuf, PolicyError> {
    if !p.is_absolute() {
        return Err(PolicyError::NotAbsolute);
    }
    std::fs::canonicalize(p).map_err(|_| PolicyError::PathMissing)
}

fn canonical_dir(p: &Path) -> Result<PathBuf, PolicyError> {
    let c = canonical(p)?;
    if c.is_dir() {
        Ok(c)
    } else {
        Err(PolicyError::NotADirectory)
    }
}

/// Whether `path`'s text starts with `prefix`'s text (not only at a component boundary).
/// Ignores letter case where the file system usually does (macOS, Windows).
pub(crate) fn path_has_text_prefix(path: &Path, prefix: &Path) -> bool {
    if case_insensitive_fs() {
        match (path.to_str(), prefix.to_str()) {
            (Some(a), Some(b)) => return a.to_lowercase().starts_with(&b.to_lowercase()),
            // Not text: treat as matching, so the check fails closed.
            _ => return true,
        }
    }
    path.as_os_str()
        .as_encoded_bytes()
        .starts_with(prefix.as_os_str().as_encoded_bytes())
}

/// Whether `path` is `base` or inside it, by whole components. Ignores letter case where the
/// file system usually does (macOS, Windows).
pub(crate) fn within(path: &Path, base: &Path) -> bool {
    if !case_insensitive_fs() {
        return path.starts_with(base);
    }
    let mut p = path.components();
    for b in base.components() {
        let Some(c) = p.next() else {
            return false;
        };
        let same = match (c.as_os_str().to_str(), b.as_os_str().to_str()) {
            (Some(x), Some(y)) => x.to_lowercase() == y.to_lowercase(),
            _ => c == b,
        };
        if !same {
            return false;
        }
    }
    true
}

fn case_insensitive_fs() -> bool {
    cfg!(any(target_os = "macos", windows))
}

/// The environment every confined command gets, set over the caller's.
fn default_env(scratch: &Path, network: &Network) -> Vec<(String, String)> {
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let tmp = s(scratch.to_path_buf());
    let mut env = vec![
        ("TMPDIR".to_owned(), tmp.clone()),
        ("TMP".to_owned(), tmp.clone()),
        ("TEMP".to_owned(), tmp),
        // zsh ignores `TMPDIR` for heredocs (`<<'EOF'`) and `=(...)` process substitution and
        // defaults `TMPPREFIX` to `/tmp/zsh`, which the sandbox denies.
        ("TMPPREFIX".to_owned(), s(scratch.join("zsh"))),
        // Tools that cache under home write to the run's scratch folder instead (home is not
        // writable). npm writes logs to its cache even for `npm run`.
        ("XDG_CACHE_HOME".to_owned(), s(scratch.join("cache"))),
        ("npm_config_cache".to_owned(), s(scratch.join("npm-cache"))),
        ("PIP_CACHE_DIR".to_owned(), s(scratch.join("pip-cache"))),
        (
            "YARN_CACHE_FOLDER".to_owned(),
            s(scratch.join("yarn-cache")),
        ),
        // The person's git config is unreadable (it can hold credential helpers and tokens);
        // without this git stops at the first read error.
        (
            "GIT_CONFIG_GLOBAL".to_owned(),
            crate::defaults::NULL_DEVICE.to_owned(),
        ),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
    ];
    if let Some(proxy) = &network.proxy {
        let url = match &proxy.auth {
            Some(auth) => format!("http://{auth}@127.0.0.1:{}", proxy.port),
            None => format!("http://127.0.0.1:{}", proxy.port),
        };
        for k in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "npm_config_proxy",
            "npm_config_https_proxy",
            "YARN_HTTP_PROXY",
            "YARN_HTTPS_PROXY",
            "PIP_PROXY",
            "CARGO_HTTP_PROXY",
        ] {
            env.push((k.to_owned(), url.clone()));
        }
        env.push(("NO_PROXY".to_owned(), String::new()));
        env.push(("no_proxy".to_owned(), String::new()));
        env.push(("npm_config_noproxy".to_owned(), String::new()));
        env.push(("NODE_USE_ENV_PROXY".to_owned(), "1".to_owned()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_policy_omits_home_toolchains_while_keeping_deny_rules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("sandbox/self-test/run");
        let scratch = state.join("sandbox/self-test/tmp");
        let cargo_bin = home.join(".cargo/bin");
        let probe = root.join("tammad");
        for d in [&run, &scratch, &cargo_bin] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(&probe, "probe").expect("write");

        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home: home.clone(),
                state_root: state.clone(),
            },
        )
        .for_self_test(probe)
        .build()
        .expect("self-test policy");

        assert!(
            !policy.read_roots().iter().any(|r| r.starts_with(&home)),
            "self-test policy must not scan home toolchains: {:?}",
            policy.read_roots()
        );
        assert!(policy.read_links().is_empty());
        assert!(policy.deny_write().contains(&run.join(".git")));
        assert!(policy.deny_write().contains(&run.join(".claude")));
        assert!(policy.deny_write().contains(&run.join(".mcp.json")));
        assert!(policy.deny_write().contains(&run.join(".tamma")));
        assert!(policy.deny_read().contains(&Deny::Path(state)));
        assert!(policy.deny_read().contains(&Deny::Name(".env".to_owned())));
        assert!(
            policy
                .env()
                .iter()
                .any(|(k, v)| k == "TMPPREFIX" && v == &scratch.join("zsh").to_string_lossy()),
            "default_env must set TMPPREFIX inside scratch so zsh heredocs stay confined: {:?}",
            policy.env()
        );
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for skipped in ["/opt", "/snap", "/usr", "/usr/share", "/usr/local"] {
                assert!(
                    !policy.read_roots().iter().any(|r| r == Path::new(skipped)),
                    "Linux self-test policy must omit heavy non-library root {skipped}: {:?}",
                    policy.read_roots()
                );
            }
        }
    }

    #[test]
    fn nested_write_roots_are_merged_and_env_folders_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("run");
        let scratch = state.join("tmp");
        let w1 = root.join("w1");
        let inner = w1.join("x/y");
        let w2 = root.join("w2");
        let env_dir = root.join(".env.d/out");
        let env_root = root.join(".env-out");
        for d in [&run, &scratch, &inner, &w2, &env_dir, &env_root] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let builder = || {
            Policy::builder(
                Purpose::AgentCommand,
                RunPaths {
                    run_root: run.clone(),
                    scratch: scratch.clone(),
                    home: home.clone(),
                    state_root: state.clone(),
                },
            )
            .without_home_toolchains()
        };

        // Nested roots merge to outermost regardless of input order, preserving order of kept roots.
        let p1 = builder()
            .write_roots(vec![w1.clone(), inner.clone(), w2.clone()])
            .build()
            .expect("p1");
        assert_eq!(p1.write_roots(), Some(&[w1.clone(), w2.clone()][..]));

        let p2 = builder()
            .write_roots(vec![inner.clone(), w2.clone(), w1.clone()])
            .build()
            .expect("p2");
        assert_eq!(p2.write_roots(), Some(&[w2.clone(), w1.clone()][..]));

        // Inner invalid entries are still validated before merging.
        assert_eq!(
            builder()
                .write_roots(vec![w1.clone(), w1.join("missing")])
                .build()
                .unwrap_err(),
            PolicyError::PathMissing
        );
        let env_inside_w1 = w1.join(".env.local/sub");
        std::fs::create_dir_all(&env_inside_w1).expect("mkdir");
        assert_eq!(
            builder()
                .write_roots(vec![w1.clone(), env_inside_w1])
                .build()
                .unwrap_err(),
            PolicyError::RootInDenied
        );

        // Write roots under or named like `.env*` are refused clearly.
        assert_eq!(
            builder().write_roots(vec![env_dir]).build().unwrap_err(),
            PolicyError::RootInDenied
        );
        assert_eq!(
            builder().write_roots(vec![env_root]).build().unwrap_err(),
            PolicyError::RootInDenied
        );
    }

    #[test]
    fn worktree_shared_gitdir_inside_write_root_is_denied_and_pinned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("worktrees/wt1");
        let scratch = state.join("scratch/wt1");
        let ws = root.join("workspace");
        let main_git = ws.join("repos/main/.git");
        let wt_git = main_git.join("worktrees/wt1");
        for d in [&run, &scratch, &wt_git] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(run.join(".git"), format!("gitdir: {}\n", wt_git.display())).expect("git");
        std::fs::write(wt_git.join("commondir"), "../..\n").expect("commondir");

        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home,
                state_root: state,
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ws.clone()])
        .build()
        .expect("policy");

        assert!(
            policy.deny_write().contains(&main_git),
            "shared .git must be in deny_write: {:?}",
            policy.deny_write()
        );
        assert!(
            !policy.deny_write().contains(&wt_git),
            "nested worktree gitdir should merge into outermost shared .git: {:?}",
            policy.deny_write()
        );
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!(
            policy.pinned_dirs(),
            vec![ws.join("repos"), ws.join("repos/main")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn linux_shared_socket_dirs_are_refused_while_subfolders_stay_allowed() {
        let xdg = Path::new("/run/user/1000");
        for refused in [
            "/tmp",
            "/run",
            "/dev/shm",
            "/var/run",
            "/run/user/1000",
            "/var",
            "/dev",
        ] {
            assert!(
                linux_shared_socket_root(Path::new(refused), Some(xdg)),
                "{refused} must be refused"
            );
        }
        for allowed in [
            "/tmp/bench-1",
            "/run/user/1000/bench-1",
            "/dev/shm/bench-1",
            "/var/tmp/bench-1",
        ] {
            assert!(
                !linux_shared_socket_root(Path::new(allowed), Some(xdg)),
                "{allowed} below a shared folder must stay allowed"
            );
        }
    }

    #[test]
    fn read_small_line_rejects_oversized_symlink_and_fifo_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let ok_file = root.join("ok");
        std::fs::write(&ok_file, "gitdir: /some/path\n").expect("write");
        assert_eq!(
            read_small_line(&ok_file).as_deref(),
            Some("gitdir: /some/path")
        );

        let too_big = root.join("big");
        std::fs::write(&too_big, vec![b'a'; 4097]).expect("write big");
        assert_eq!(read_small_line(&too_big), None);

        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&ok_file, &link).expect("symlink");
            assert_eq!(read_small_line(&link), None);

            let fifo = root.join("commondir.fifo");
            let status = std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo");
            assert!(status.success());
            assert_eq!(read_small_line(&fifo), None);
        }
    }

    #[test]
    fn read_only_run_root_ignores_shared_git_in_inactive_write_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("worktrees/wt1");
        let scratch = state.join("scratch/wt1");
        let ws = root.join("workspace");
        let main_git = ws.join("repos/main/.git");
        let wt_git = main_git.join("worktrees/wt1");
        for d in [&run, &scratch, &wt_git] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(run.join(".git"), format!("gitdir: {}\n", wt_git.display())).expect("git");
        std::fs::write(wt_git.join("commondir"), "../..\n").expect("commondir");

        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home,
                state_root: state,
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ws])
        .read_only_run_root()
        .build()
        .expect("policy");

        assert!(
            !policy.deny_write().contains(&main_git),
            "inactive write root's shared .git must not enter deny_write: {:?}",
            policy.deny_write()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_dot_git_to_worktree_file_protects_gitdir_and_commondir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("worktrees/wt-link");
        let scratch = state.join("scratch/wt-link");
        let ws = root.join("workspace");
        let main_git = ws.join("repos/main/.git");
        let wt_git = main_git.join("worktrees/wt-link");
        for d in [&run, &scratch, &wt_git] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(wt_git.join("commondir"), "../..\n").expect("commondir");

        // Case 1: `.git` is a symlink to a regular worktree file inside the write root.
        let linked_file = ws.join("linked-gitfile");
        std::fs::write(&linked_file, format!("gitdir: {}\n", wt_git.display())).expect("gitfile");
        std::os::unix::fs::symlink(&linked_file, run.join(".git")).expect("symlink");

        let policy = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home: home.clone(),
                state_root: state.clone(),
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ws.clone()])
        .build()
        .expect("policy");

        assert!(
            policy.deny_write().contains(&linked_file),
            "resolved .git target inside write root must be denied: {:?}",
            policy.deny_write()
        );
        assert!(
            policy.deny_write().contains(&main_git),
            "shared .git via symlinked worktree .git file must be denied: {:?}",
            policy.deny_write()
        );

        // Case 2: `.git` is a symlink to a worktree file outside writable folders, whose `gitdir:`
        // still lands inside the write root.
        let outside_file = root.join("outside-gitfile");
        std::fs::write(&outside_file, format!("gitdir: {}\n", wt_git.display())).expect("gitfile");
        std::fs::remove_file(run.join(".git")).expect("rm link");
        std::os::unix::fs::symlink(&outside_file, run.join(".git")).expect("symlink2");

        let policy2 = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch: scratch.clone(),
                home: home.clone(),
                state_root: state.clone(),
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ws.clone()])
        .build()
        .expect("policy2");

        assert!(
            policy2.deny_write().contains(&main_git),
            "shared .git must still be denied when linked .git file lives outside write root: {:?}",
            policy2.deny_write()
        );

        // Case 3: `.git` is a symlink to a FIFO: must not block.
        let fifo = root.join("dotgit.fifo");
        let status = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        std::fs::remove_file(run.join(".git")).expect("rm link2");
        std::os::unix::fs::symlink(&fifo, run.join(".git")).expect("symlink fifo");

        let policy3 = Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: run.clone(),
                scratch,
                home,
                state_root: state,
            },
        )
        .without_home_toolchains()
        .write_roots(vec![ws.clone()])
        .build()
        .expect("policy3");
        assert!(policy3.deny_write().contains(&run.join(".git")));
        assert!(!policy3.deny_write().contains(&fifo));
        assert!(!policy3.deny_write().contains(&main_git));
        for name in [".git", ".claude", ".mcp.json", ".tamma"] {
            assert!(policy3.deny_write().contains(&run.join(name)));
            assert!(policy3.deny_write().contains(&ws.join(name)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn protected_checkout_names_cover_write_roots_symlinks_pinning_and_reject_nested_write_roots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("worktrees/wt-prot");
        let scratch = state.join("scratch/wt-prot");
        let ws = root.join("workspace");
        let linked_claude_target = ws.join("shared/cfg/claude-real");
        let linked_settings_target = ws.join("shared/sub/settings-target.json");
        for d in [
            &run,
            &scratch,
            &linked_claude_target,
            linked_settings_target.parent().unwrap(),
        ] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(&linked_settings_target, "{}").expect("write");
        // Symlinked `.claude` in `run_root` pointing into `ws`, plus a symlinked
        // `.claude/settings.json` inside `ws/.claude` pointing to a sibling subfolder in `ws`.
        std::os::unix::fs::symlink(&linked_claude_target, run.join(".claude")).expect("link1");
        std::fs::create_dir_all(ws.join(".claude")).expect("ws .claude");
        std::os::unix::fs::symlink(&linked_settings_target, ws.join(".claude/settings.json"))
            .expect("link2");

        let builder = || {
            Policy::builder(
                Purpose::AgentCommand,
                RunPaths {
                    run_root: run.clone(),
                    scratch: scratch.clone(),
                    home: home.clone(),
                    state_root: state.clone(),
                },
            )
            .without_home_toolchains()
        };

        let policy = builder()
            .write_roots(vec![ws.clone()])
            .build()
            .expect("policy");
        for name in [".git", ".claude", ".mcp.json", ".tamma"] {
            assert!(policy.deny_write().contains(&run.join(name)));
            assert!(policy.deny_write().contains(&ws.join(name)));
        }
        assert!(
            policy.deny_write().contains(&linked_claude_target),
            "symlinked .claude target inside write root must be denied: {:?}",
            policy.deny_write()
        );
        assert!(
            policy.deny_write().contains(&linked_settings_target),
            "symlinked .claude/settings.json target inside write root must be denied: {:?}",
            policy.deny_write()
        );
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let pinned = policy.pinned_dirs();
            for anc in [
                ws.join("shared"),
                ws.join("shared/cfg"),
                ws.join("shared/sub"),
            ] {
                assert!(
                    pinned.contains(&anc),
                    "intermediate ancestor {anc:?} must be pinned: {pinned:?}"
                );
            }
        }

        // Inactive write roots under `read_only_run_root` must not leak into `deny_write`.
        let ro_policy = builder()
            .write_roots(vec![ws.clone()])
            .read_only_run_root()
            .build()
            .expect("ro_policy");
        assert!(!ro_policy.deny_write().contains(&ws.join(".claude")));
        assert!(!ro_policy.deny_write().contains(&linked_claude_target));

        // Write roots on or inside `.git`, `.claude`, `.tamma`, or a symlinked target are refused.
        for bad in [
            ws.join(".claude"),
            ws.join(".tamma/sub"),
            ws.join(".git/hooks"),
            linked_claude_target.clone(),
        ] {
            std::fs::create_dir_all(&bad).expect("mkdir bad");
            assert_eq!(
                builder()
                    .write_roots(vec![bad.clone()])
                    .build()
                    .unwrap_err(),
                PolicyError::RootInDenied,
                "write root {bad:?} must be refused"
            );
        }

        // A write root under `state_root` (`~/.tamma/out`) is NOT rejected for `state_root`'s own
        // `.tamma` segment.
        let in_state_out = state.join("out");
        std::fs::create_dir_all(&in_state_out).expect("mkdir out");
        assert!(builder().write_roots(vec![in_state_out]).build().is_ok());
    }
}
