//! Per-install local HTTP proxy for sandboxed dependency installs (TAM-174).
//!
//! Each sandboxed dependency install gets its own short-lived proxy instance in the daemon:
//! - On macOS Seatbelt: listens on `127.0.0.1:<ephemeral>` (registered as a Tamma port so other
//!   local-server turns cannot reach it) and requires a fresh 256-bit one-time `Proxy-Authorization`
//!   credential on every request.
//! - On Linux bwrap (full): listens on an owner-only (`0600`) Unix socket inside a `0700` folder
//!   under `<state_root>/sandbox/`, bridged into the install's private network namespace by
//!   `tamma_sandbox::Sandbox::start_proxy_network`, while still requiring the one-time credential.
//! - Tunnels HTTPS (`CONNECT`) without decrypting or inspecting TLS payloads.
//! - Checks host name + port against the default public registry list (`REGISTRY_HOSTS`, HTTPS
//!   port 443 only) plus any person-added hosts (never read from repo files).
//! - Resolves DNS on the host, rejects private/loopback/link-local/Tamma-port addresses according
//!   to policy, and connects directly to the exact checked `SocketAddr` (no rebinding TOCTOU).
//! - Bounds concurrency, header size, idle timeout, and total tunnel lifetime so a slow or
//!   malicious install script cannot block the daemon.
//! - Never logs credentials or full URLs/query strings (host, port, reason, and sanitized
//!   product token only), and terminates immediately when dropped at the end of the install.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;
use tamma_core::tamma_ports::{register_tamma_port, registered_tamma_ports, TammaPortGuard};

/// Maximum simultaneous client connections handled by one per-install proxy.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 64;
/// Maximum total upstream connections allowed over the lifetime of one install.
pub const MAX_TOTAL_UPSTREAM_CONNECTIONS: usize = 2048;
/// Maximum HTTP request header block size accepted from a client (16 KiB).
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Timeout for reading the initial proxy request headers from a client.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for establishing an upstream TCP connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle read/write timeout on a tunneled connection (bidirectional).
pub const TUNNEL_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Hard cap on any single tunneled connection's lifetime (matches `SETUP_TIMEOUT`).
pub const MAX_CONNECTION_LIFETIME: Duration = Duration::from_secs(600);
/// Maximum distinct blocked hosts recorded for one install.
pub const MAX_RECORDED_BLOCKED: usize = 20;
/// Maximum plain-HTTP request body forwarded for a person-added host (64 MiB).
const MAX_PLAIN_HTTP_BODY: u64 = 64 * 1024 * 1024;
/// Poll interval while waiting for incoming connections so shutdown wakes promptly.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Backoff after a transient accept error (e.g. EMFILE/ENFILE) instead of terminating the loop.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
/// Maximum unread client bytes drained after sending an error/refusal response before closing,
/// preventing TCP RST from discarding the refusal when the client sent extra bytes.
const ERROR_CLOSE_DRAIN_MAX_BYTES: usize = 64 * 1024;
/// Total wall-clock budget for draining unread client bytes after sending an error/refusal.
const ERROR_CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_millis(50);

/// An approved destination for a sandboxed dependency install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedInstallHost {
    /// Normalized lowercase host name or IP literal (no brackets, no trailing dot).
    pub host: String,
    /// Allowed TCP port (`None` defaults to 443).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// True when explicitly added by the person on this computer.
    #[serde(default)]
    pub user_added: bool,
    /// True ONLY when the person explicitly approved private/internal network addresses for this
    /// host (e.g. an internal corporate registry). Allowing an ordinary public host keeps this
    /// `false` so DNS rebinding to LAN/RFC1918 remains blocked.
    #[serde(default)]
    pub allow_private: bool,
}

impl AllowedInstallHost {
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(443)
    }
}

/// Closed reason why the install proxy refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    /// Host is not on the approved package sites list.
    HostNotAllowed,
    /// Port is not allowed for this host.
    PortNotAllowed,
    /// Default public registries allow HTTPS CONNECT only, not plain HTTP.
    PlainHttpNotAllowed,
    /// Host resolved to a private/internal network address (RFC1918, ULA, CGNAT, or explicit
    /// loopback not yet marked `allow_private`). Can be allowed explicitly by the person.
    PrivateAddress,
    /// Host resolved to an address that adding the host can never permit (link-local, cloud
    /// metadata, reserved/unspecified/multicast, or loopback reached via an ordinary hostname).
    UnallowableAddress,
    /// Target is one of Tamma's own local ports (never allowed).
    TammaPort,
}

impl BlockedReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::HostNotAllowed => "host_not_allowed",
            Self::PortNotAllowed => "port_not_allowed",
            Self::PlainHttpNotAllowed => "plain_http_not_allowed",
            Self::PrivateAddress => "private_address",
            Self::UnallowableAddress => "unallowable_address",
            Self::TammaPort => "tamma_port",
        }
    }

    /// True when a person may explicitly add this host to allow it (Tamma's own ports and
    /// unallowable addresses like link-local/metadata/loopback-via-name can never be allowed).
    pub const fn can_user_allow(self) -> bool {
        !matches!(self, Self::TammaPort | Self::UnallowableAddress)
    }

    pub const fn plain_reason(self) -> &'static str {
        match self {
            Self::HostNotAllowed => "not on the approved package sites list",
            Self::PortNotAllowed => "port is not allowed for this site",
            Self::PlainHttpNotAllowed => "plain HTTP is not allowed for default package sites",
            Self::PrivateAddress => "resolved to a private or internal network address",
            Self::UnallowableAddress => {
                "resolved to a blocked local, link-local, metadata, or reserved address"
            }
            Self::TammaPort => "points to one of Tamma's own local ports",
        }
    }
}

/// One blocked network attempt observed by the per-install proxy (host/port/reason only — never
/// URLs, query strings, or credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedInstallHost {
    pub host: String,
    pub port: u16,
    pub reason: BlockedReason,
    /// Best-effort sanitized product token of what requested the host (e.g. `npm/10.9.0`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
}

/// Hostname resolution abstraction (real DNS in production, injectable in tests).
pub trait HostResolver: Send + Sync + std::fmt::Debug {
    fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>>;
}

/// System DNS resolver backed by [`std::net::ToSocketAddrs`].
#[derive(Debug, Default)]
pub struct SystemHostResolver;

impl HostResolver for SystemHostResolver {
    fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        (host, port).to_socket_addrs().map(Iterator::collect)
    }
}

/// Returns the default public package registry allowlist derived from
/// [`tamma_sandbox::policy::REGISTRY_HOSTS`].
pub fn default_allowed_hosts() -> Vec<AllowedInstallHost> {
    tamma_sandbox::policy::REGISTRY_HOSTS
        .iter()
        .map(|host| AllowedInstallHost {
            host: (*host).to_owned(),
            port: Some(443),
            user_added: false,
            allow_private: false,
        })
        .collect()
}

/// Callback type used to fetch person-added install hosts for `(worktree_id, workflow_id, project_root)`.
pub type InstallHostLookup = dyn Fn(&str, &str, &Path) -> Vec<AllowedInstallHost> + Send + Sync;

/// Collects the effective allowlist for one install: built-in [`default_allowed_hosts`] plus
/// person-added hosts from `provider` (never from repository files or environment variables).
pub fn collect_allowed_hosts(
    worktree_id: &str,
    workflow_id: &str,
    project_root: &Path,
    provider: Option<&InstallHostLookup>,
) -> Vec<AllowedInstallHost> {
    let mut hosts = default_allowed_hosts();
    if let Some(get_extra) = provider {
        for mut entry in get_extra(worktree_id, workflow_id, project_root) {
            if let Some(norm) = normalize_host(&entry.host) {
                entry.host = norm;
                entry.user_added = true;
                if let Some(existing) = hosts
                    .iter_mut()
                    .find(|h| h.host == entry.host && h.effective_port() == entry.effective_port())
                {
                    existing.user_added = true;
                    existing.allow_private |= entry.allow_private;
                } else {
                    hosts.push(entry);
                }
            }
        }
    }
    hosts
}

/// Returns `true` when the daemon process itself has an outbound HTTP/HTTPS/ALL proxy configured
/// in its environment (which the per-install proxy does not yet chain through).
pub fn daemon_has_outbound_proxy() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| {
        tamma_core::tool_path::var_os(k)
            .and_then(|v| v.into_string().ok())
            .is_some_and(|s| !s.trim().is_empty())
    })
}

/// Parses and validates a person-supplied host specification (`host`, `host:port`, `10.0.0.5:4873`,
/// or `[fd00::1]:8443`). Rejects wildcards, schemes, paths, userinfo, control characters, and
/// port 0. Returns `(normalized_host, optional_explicit_port)`.
pub fn parse_user_host_input(raw: &str) -> Result<(String, Option<u16>), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 260 {
        return Err("Host must be 1-260 characters.");
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('@')
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(
            "Enter a host name or host:port only (no scheme, path, wildcard, or credentials).",
        );
    }

    let (host_part, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip_str, after)) = rest.split_once(']') else {
            return Err("Invalid IPv6 host syntax.");
        };
        let port = if after.is_empty() {
            None
        } else if let Some(p_str) = after.strip_prefix(':') {
            let p = p_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or("Port must be between 1 and 65535.")?;
            Some(p)
        } else {
            return Err("Invalid port after IPv6 address.");
        };
        (ip_str, port)
    } else if let Ok(v6) = trimmed.parse::<Ipv6Addr>() {
        return Ok((v6.to_string(), None));
    } else if let Some((h, p_str)) = trimmed.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .ok_or("Port must be between 1 and 65535.")?;
        (h, Some(p))
    } else {
        (trimmed, None)
    };

    let host = normalize_host(host_part).ok_or("Enter a valid host name or IP address.")?;
    Ok((host, port))
}

/// Normalizes a host name or IP literal to lowercase without a trailing dot.
pub fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    if trimmed.starts_with('-')
        || trimmed.ends_with('-')
        || trimmed.starts_with('.')
        || trimmed.contains("..")
    {
        return None;
    }
    for label in trimmed.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
    }
    Some(trimmed)
}

fn is_explicit_loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Checks whether connecting to `(ip, port)` is permitted for `entry`.
///
/// - Canonicalizes IPv4-mapped IPv6 (`::ffff:a.b.c.d`) and decodes IPv4 embedded in NAT64
///   (`64:ff9b::/96`, `64:ff9b:1::/48`), 6to4 (`2002::/16`), IPv4-compatible (`::a.b.c.d`), and
///   Teredo (`2001:0000::/32`) addresses so embedded private/loopback/metadata IPv4 cannot bypass
///   policy while IPv6-only NAT64 networks reaching public sites keep working.
/// - Always refuses Tamma's own registered ports and the proxy's own port (`BlockedReason::TammaPort`).
/// - Always refuses unspecified, multicast, broadcast, `192.0.0.0/24`, link-local, and cloud
///   metadata (`BlockedReason::UnallowableAddress`, `can_allow = false`).
/// - Refuses loopback reached via an ordinary hostname (`BlockedReason::UnallowableAddress`,
///   `can_allow = false`); allows explicit loopback host/IP (`localhost`/`127.0.0.1`/`::1`) only
///   when `entry.user_added && entry.allow_private` (otherwise `BlockedReason::PrivateAddress`).
/// - Refuses private/RFC1918/ULA/CGNAT unless `entry.user_added && entry.allow_private`
///   (`BlockedReason::PrivateAddress`, `can_allow = true`).
pub fn check_resolved_ip(
    ip: IpAddr,
    port: u16,
    entry: &AllowedInstallHost,
    tamma_ports: &[u16],
    self_proxy_port: Option<u16>,
) -> Result<(), BlockedReason> {
    let ip = ip.to_canonical();
    if let IpAddr::V6(v6) = ip {
        if let Some(embedded) = extract_embedded_ipv4(v6) {
            return check_resolved_ip(
                IpAddr::V4(embedded),
                port,
                entry,
                tamma_ports,
                self_proxy_port,
            );
        }
    }
    if ip.is_loopback() {
        if tamma_ports.contains(&port) || self_proxy_port == Some(port) {
            return Err(BlockedReason::TammaPort);
        }
        if is_explicit_loopback_host(&entry.host) {
            if entry.user_added && entry.allow_private {
                return Ok(());
            }
            return Err(BlockedReason::PrivateAddress);
        }
        // Loopback reached through an ordinary hostname can never be fixed by allowing that name.
        return Err(BlockedReason::UnallowableAddress);
    }
    if is_always_blocked_ip(ip) {
        return Err(BlockedReason::UnallowableAddress);
    }
    if is_private_or_internal_ip(ip) {
        if entry.user_added && entry.allow_private {
            return Ok(());
        }
        return Err(BlockedReason::PrivateAddress);
    }
    Ok(())
}

/// Decodes IPv4 addresses embedded inside IPv6 transition mechanisms:
/// - NAT64 well-known prefix (`64:ff9b::/96`) and `/96` form of local-use (`64:ff9b:1::w.x.y.z`;
///   any other `64:ff9b:1::/48` address falls through to [`is_private_or_internal_ip`])
/// - SIIT IPv4-translated (`::ffff:0:a.b.c.d`)
/// - 6to4 (`2002::/16`)
/// - IPv4-compatible (`::a.b.c.d`, excluding `::` and `::1`)
/// - Teredo (`2001:0000::/32`, XORing the last 32 bits with `0xffff_ffff`)
fn extract_embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let seg = v6.segments();
    let v4_from = |hi: u16, lo: u16| {
        let a = hi.to_be_bytes();
        let b = lo.to_be_bytes();
        Ipv4Addr::new(a[0], a[1], b[0], b[1])
    };
    // NAT64 well-known (64:ff9b::/96) and unambiguous /96 local-use (64:ff9b:1::w.x.y.z).
    // Non-/96 64:ff9b:1::/48 forms are NOT decoded from the tail alone and are treated as private.
    if seg[0] == 0x0064
        && seg[1] == 0xff9b
        && (seg[2] == 0 || seg[2] == 0x0001)
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
    {
        return Some(v4_from(seg[6], seg[7]));
    }
    // RFC 2765 SIIT IPv4-translated (::ffff:0:a.b.c.d)
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0xffff && seg[5] == 0 {
        return Some(v4_from(seg[6], seg[7]));
    }
    // 6to4 (2002::/16)
    if seg[0] == 0x2002 {
        return Some(v4_from(seg[1], seg[2]));
    }
    // Teredo (2001:0000::/32): client IPv4 is obfuscated with bitwise NOT in seg[6..8]
    if seg[0] == 0x2001 && seg[1] == 0x0000 {
        return Some(v4_from(!seg[6], !seg[7]));
    }
    // Deprecated IPv4-compatible (::a.b.c.d), excluding unspecified (::) and loopback (::1)
    if seg[0] == 0
        && seg[1] == 0
        && seg[2] == 0
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
        && !(seg[6] == 0 && seg[7] <= 1)
    {
        return Some(v4_from(seg[6], seg[7]));
    }
    None
}

fn is_always_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_link_local()
                // 0.0.0.0/8 ("this network")
                || o[0] == 0
                // 192.0.0.0/24 IETF protocol assignments (RFC 6890)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                // 240.0.0.0/4 reserved
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            v6.is_unspecified()
                || v6.is_multicast()
                // fe80::/10 link-local
                || (seg[0] & 0xffc0) == 0xfe80
                // AWS IMDSv2 IPv6 endpoint fd00:ec2::254
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
        }
    }
}

fn is_private_or_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                // 100.64.0.0/10 shared/CGNAT (Tailscale, corporate overlays)
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                // 198.18.0.0/15 benchmarking
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            // fc00::/7 unique local addresses (ULA), plus any non-/96 RFC 8215 local-use NAT64
            // (64:ff9b:1::/48) that did not safely decode above.
            (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        }
    }
}

/// Configuration for starting one per-install proxy.
#[derive(Debug, Clone)]
pub struct InstallProxyConfig {
    pub allowed_hosts: Vec<AllowedInstallHost>,
    pub resolver: Arc<dyn HostResolver>,
    pub log_path: Option<PathBuf>,
    /// Fallback requester name (e.g. package manager binary name) when `User-Agent` is absent.
    pub default_requester: Option<String>,
    /// Whether the daemon itself has an outbound proxy configured in its environment.
    pub daemon_has_outbound_proxy: bool,
    /// Hard cap on total upstream connections established over this install's lifetime.
    pub max_total_upstreams: usize,
}

impl InstallProxyConfig {
    pub fn new(allowed_hosts: Vec<AllowedInstallHost>) -> Self {
        Self {
            allowed_hosts,
            resolver: Arc::new(SystemHostResolver),
            log_path: None,
            default_requester: None,
            daemon_has_outbound_proxy: daemon_has_outbound_proxy(),
            max_total_upstreams: MAX_TOTAL_UPSTREAM_CONNECTIONS,
        }
    }

    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.resolver = resolver;
        self
    }

    pub fn with_log_path(mut self, path: PathBuf) -> Self {
        self.log_path = Some(path);
        self
    }

    pub fn with_default_requester(mut self, requester: impl Into<String>) -> Self {
        self.default_requester = Some(requester.into());
        self
    }

    pub fn with_daemon_outbound_proxy(mut self, has_proxy: bool) -> Self {
        self.daemon_has_outbound_proxy = has_proxy;
        self
    }

    pub fn with_max_total_upstreams(mut self, cap: usize) -> Self {
        self.max_total_upstreams = cap;
        self
    }
}

struct SharedState {
    allowed_hosts: Vec<AllowedInstallHost>,
    resolver: Arc<dyn HostResolver>,
    /// SHA-256 of the expected `Proxy-Authorization` header value (`Basic <b64>`).
    expected_auth_sha256: [u8; 32],
    self_proxy_port: Option<u16>,
    log_path: Option<PathBuf>,
    default_requester: Option<String>,
    daemon_has_outbound_proxy: bool,
    max_total_upstreams: usize,
    shutdown: AtomicBool,
    active_conns: AtomicUsize,
    total_upstreams: AtomicUsize,
    next_upstream_id: AtomicU64,
    blocked: Mutex<Vec<BlockedInstallHost>>,
    active_upstreams: Mutex<HashMap<u64, TcpStream>>,
    upstream_connect_failures: AtomicUsize,
    upstream_connect_successes: AtomicUsize,
}

impl std::fmt::Debug for SharedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedState")
            .field("allowed_hosts_len", &self.allowed_hosts.len())
            .field("self_proxy_port", &self.self_proxy_port)
            .field("shutdown", &self.shutdown.load(Ordering::Relaxed))
            .finish()
    }
}

/// Removes an upstream socket from `SharedState::active_upstreams` as soon as the connection
/// finishes, preventing file-descriptor accumulation across long installs.
struct ActiveUpstreamGuard<'a> {
    state: &'a SharedState,
    id: u64,
}

impl Drop for ActiveUpstreamGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .active_upstreams
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(&self.id);
    }
}

impl SharedState {
    fn verify_auth(&self, presented: Option<&str>) -> bool {
        let Some(presented) = presented else {
            return false;
        };
        let digest = Sha256::digest(presented.trim().as_bytes());
        bool::from(digest.as_slice().ct_eq(&self.expected_auth_sha256))
    }

    fn record_blocked(&self, entry: BlockedInstallHost) {
        let inserted = {
            let mut guard = self.blocked.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() >= MAX_RECORDED_BLOCKED
                || guard.iter().any(|b| {
                    b.host == entry.host && b.port == entry.port && b.reason == entry.reason
                })
            {
                false
            } else {
                guard.push(entry.clone());
                true
            }
        };
        // Log only the first occurrence of each distinct (host, port, reason) up to the cap so a
        // noisy retry loop cannot flood the setup log.
        if inserted {
            if let Some(log_path) = &self.log_path {
                let req_note = entry
                    .requester
                    .as_deref()
                    .map(|r| format!(" (requested by {r})"))
                    .unwrap_or_default();
                let line = format!(
                    "[tamma] blocked host during dependency install: {}:{} ({}){req_note}\n",
                    entry.host,
                    entry.port,
                    entry.reason.plain_reason()
                );
                append_log_best_effort(log_path, &line);
            }
        }
    }

    fn register_upstream(&self, stream: &TcpStream) -> Option<ActiveUpstreamGuard<'_>> {
        let cloned = stream.try_clone().ok()?;
        let id = self.next_upstream_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .active_upstreams
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(id, cloned);
        Some(ActiveUpstreamGuard { state: self, id })
    }

    fn shutdown_all(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let streams: Vec<TcpStream> = {
            let mut guard = self
                .active_upstreams
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.drain().map(|(_, s)| s).collect()
        };
        for s in streams {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn suspected_upstream_proxy(&self) -> bool {
        self.daemon_has_outbound_proxy
            && self.upstream_connect_failures.load(Ordering::Relaxed) > 0
            && self.upstream_connect_successes.load(Ordering::Relaxed) == 0
    }
}

/// Running per-install local proxy. Stops accepting and tears down active tunnels on [`Drop`].
pub struct InstallProxy {
    port: u16,
    auth: String,
    allowed_host_names: Vec<String>,
    state: Arc<SharedState>,
    _tamma_port_guard: Option<TammaPortGuard>,
    #[cfg(target_os = "linux")]
    linux_bridge: Option<tamma_sandbox::linux::RunNetwork>,
    #[cfg(target_os = "linux")]
    sock_dir: Option<PathBuf>,
    listener_thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for InstallProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallProxy")
            .field("port", &self.port)
            .field("allowed_hosts_len", &self.allowed_host_names.len())
            .finish()
    }
}

impl InstallProxy {
    /// Starts a loopback TCP proxy (used on macOS Seatbelt and in tests).
    pub fn start_loopback(cfg: InstallProxyConfig) -> std::io::Result<Self> {
        let (auth, expected_auth_sha256) = generate_auth()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let tamma_guard = register_tamma_port(port);
        let allowed_host_names = unique_host_names(&cfg.allowed_hosts);
        let state = Arc::new(SharedState {
            allowed_hosts: cfg.allowed_hosts,
            resolver: cfg.resolver,
            expected_auth_sha256,
            self_proxy_port: Some(port),
            log_path: cfg.log_path,
            default_requester: cfg.default_requester,
            daemon_has_outbound_proxy: cfg.daemon_has_outbound_proxy,
            max_total_upstreams: cfg.max_total_upstreams,
            shutdown: AtomicBool::new(false),
            active_conns: AtomicUsize::new(0),
            total_upstreams: AtomicUsize::new(0),
            next_upstream_id: AtomicU64::new(1),
            blocked: Mutex::new(Vec::new()),
            active_upstreams: Mutex::new(HashMap::new()),
            upstream_connect_failures: AtomicUsize::new(0),
            upstream_connect_successes: AtomicUsize::new(0),
        });
        let thread_state = Arc::clone(&state);
        let listener_thread = std::thread::Builder::new()
            .name("tamma-install-proxy".into())
            .spawn(move || accept_tcp_loop(listener, thread_state))?;
        Ok(Self {
            port,
            auth,
            allowed_host_names,
            state,
            _tamma_port_guard: Some(tamma_guard),
            #[cfg(target_os = "linux")]
            linux_bridge: None,
            #[cfg(target_os = "linux")]
            sock_dir: None,
            listener_thread: Some(listener_thread),
        })
    }

    /// Starts the appropriate proxy for `sandbox`:
    /// - On macOS: loopback TCP listener registered as a Tamma port.
    /// - On Linux: owner-only Unix socket bridged into a private `RunNetwork` namespace.
    pub fn start_for_sandbox(
        sandbox: &tamma_sandbox::Sandbox,
        cfg: InstallProxyConfig,
    ) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Self::start_linux_unix_bridge(sandbox, cfg)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = sandbox;
            Self::start_loopback(cfg)
        }
    }

    #[cfg(target_os = "linux")]
    fn start_linux_unix_bridge(
        sandbox: &tamma_sandbox::Sandbox,
        cfg: InstallProxyConfig,
    ) -> std::io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        use std::os::unix::net::UnixListener;

        let (auth, expected_auth_sha256) = generate_auth()?;
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).map_err(|_| std::io::Error::other("rng failed"))?;
        // Keep the socket path short so it stays well within Linux's 108-byte `sun_path` limit.
        let sock_dir = sandbox
            .state_root()
            .join("sandbox")
            .join(format!("p-{}", hex::encode(nonce)));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sock_dir)?;
        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700))?;
        let sock_path = sock_dir.join("s");
        let listener = match UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&sock_dir);
                return Err(e);
            }
        };
        if let Err(e) = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
        {
            drop(listener);
            let _ = std::fs::remove_dir_all(&sock_dir);
            return Err(e);
        }
        listener.set_nonblocking(true)?;
        let (bridge, bridge_port) = match sandbox.start_proxy_network(&sock_path) {
            Ok(pair) => pair,
            Err(e) => {
                drop(listener);
                let _ = std::fs::remove_dir_all(&sock_dir);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("linux proxy network bridge failed: {e}"),
                ));
            }
        };
        let allowed_host_names = unique_host_names(&cfg.allowed_hosts);
        let state = Arc::new(SharedState {
            allowed_hosts: cfg.allowed_hosts,
            resolver: cfg.resolver,
            expected_auth_sha256,
            self_proxy_port: None,
            log_path: cfg.log_path,
            default_requester: cfg.default_requester,
            daemon_has_outbound_proxy: cfg.daemon_has_outbound_proxy,
            max_total_upstreams: cfg.max_total_upstreams,
            shutdown: AtomicBool::new(false),
            active_conns: AtomicUsize::new(0),
            total_upstreams: AtomicUsize::new(0),
            next_upstream_id: AtomicU64::new(1),
            blocked: Mutex::new(Vec::new()),
            active_upstreams: Mutex::new(HashMap::new()),
            upstream_connect_failures: AtomicUsize::new(0),
            upstream_connect_successes: AtomicUsize::new(0),
        });
        let thread_state = Arc::clone(&state);
        let listener_thread = std::thread::Builder::new()
            .name("tamma-install-proxy".into())
            .spawn(move || accept_unix_loop(listener, thread_state))?;
        Ok(Self {
            port: bridge_port,
            auth,
            allowed_host_names,
            state,
            _tamma_port_guard: None,
            linux_bridge: Some(bridge),
            sock_dir: Some(sock_dir),
            listener_thread: Some(listener_thread),
        })
    }

    /// Loopback port inside the sandbox that package managers connect to.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// One-time `tamma:<hex>` proxy credential for this install only.
    pub fn auth_credentials(&self) -> &str {
        &self.auth
    }

    /// Host names passed to `PolicyBuilder::proxy_with_auth`.
    pub fn allowed_host_names(&self) -> Vec<String> {
        self.allowed_host_names.clone()
    }

    /// Linux private network namespace ID hosting the proxy bridge, if active.
    #[cfg(target_os = "linux")]
    pub fn linux_proxy_network(&self) -> Option<tamma_sandbox::linux::RunNetworkId> {
        self.linux_bridge.as_ref().map(|b| b.id())
    }

    /// Snapshot of distinct blocked hosts observed during this install.
    pub fn blocked_hosts(&self) -> Vec<BlockedInstallHost> {
        self.state
            .blocked
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Number of currently tracked live upstream sockets (used in tests to confirm zero FD leaks).
    pub fn active_upstream_count(&self) -> usize {
        self.state
            .active_upstreams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// Number of client connection handlers currently running (used in tests to confirm
    /// connection slots are released promptly after refusals).
    pub fn active_connection_count(&self) -> usize {
        self.state.active_conns.load(Ordering::Acquire)
    }

    /// True when the daemon has an outbound proxy configured AND direct upstream connects failed
    /// with zero successes.
    pub fn suspected_upstream_proxy(&self) -> bool {
        self.state.suspected_upstream_proxy()
    }

    /// Immediately stops accepting new connections and terminates active tunnels.
    pub fn stop(&self) {
        self.state.shutdown_all();
    }
}

impl Drop for InstallProxy {
    fn drop(&mut self) {
        self.state.shutdown_all();
        #[cfg(target_os = "linux")]
        {
            // Drop the bridge first so the private netns stops forwarding immediately.
            drop(self.linux_bridge.take());
        }
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        #[cfg(target_os = "linux")]
        if let Some(dir) = self.sock_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn unique_host_names(hosts: &[AllowedInstallHost]) -> Vec<String> {
    let mut names: Vec<String> = hosts.iter().map(|h| h.host.clone()).collect();
    names.sort();
    names.dedup();
    names
}

fn generate_auth() -> std::io::Result<(String, [u8; 32])> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).map_err(|_| std::io::Error::other("rng failed"))?;
    let auth = format!("tamma:{}", hex::encode(raw));
    let header_val = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(auth.as_bytes())
    );
    let sha = Sha256::digest(header_val.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&sha);
    Ok((auth, out))
}

fn accept_tcp_loop(listener: TcpListener, state: Arc<SharedState>) {
    while !state.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if state.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                if state.active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_CONNECTIONS {
                    state.active_conns.fetch_sub(1, Ordering::AcqRel);
                    drop(stream);
                    continue;
                }
                let conn_state = Arc::clone(&state);
                let spawned = std::thread::Builder::new()
                    .name("tamma-install-proxy-conn".into())
                    .spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        handle_client(ClientStream::Tcp(stream), &conn_state);
                        conn_state.active_conns.fetch_sub(1, Ordering::AcqRel);
                    });
                if spawned.is_err() {
                    state.active_conns.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(_) => {
                std::thread::sleep(ACCEPT_ERROR_BACKOFF);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn accept_unix_loop(listener: std::os::unix::net::UnixListener, state: Arc<SharedState>) {
    while !state.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if state.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                if state.active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_CONNECTIONS {
                    state.active_conns.fetch_sub(1, Ordering::AcqRel);
                    drop(stream);
                    continue;
                }
                let conn_state = Arc::clone(&state);
                let spawned = std::thread::Builder::new()
                    .name("tamma-install-proxy-conn".into())
                    .spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        handle_client(ClientStream::Unix(stream), &conn_state);
                        conn_state.active_conns.fetch_sub(1, Ordering::AcqRel);
                    });
                if spawned.is_err() {
                    state.active_conns.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(_) => {
                std::thread::sleep(ACCEPT_ERROR_BACKOFF);
            }
        }
    }
}

/// Removes stale `<state_root>/sandbox/p-<16-hex>` socket folders left behind after a daemon
/// crash. Never follows symlinks and touches only Tamma's own owner-owned `p-*` directories and
/// their inner `s` socket file.
pub fn cleanup_stale_proxy_dirs(state_root: &Path) {
    let sandbox_dir = state_root.join("sandbox");
    let Ok(sb_meta) = std::fs::symlink_metadata(&sandbox_dir) else {
        return;
    };
    if sb_meta.file_type().is_symlink() || !sb_meta.is_dir() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if sb_meta.uid() != nix::unistd::geteuid().as_raw() {
            return;
        }
    }
    let Ok(entries) = std::fs::read_dir(&sandbox_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(hex_part) = name_str.strip_prefix("p-") else {
            continue;
        };
        if hex_part.len() != 16 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let dir_path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&dir_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if meta.uid() != nix::unistd::geteuid().as_raw() {
                continue;
            }
        }
        let sock_path = dir_path.join("s");
        if let Ok(sock_meta) = std::fs::symlink_metadata(&sock_path) {
            if !sock_meta.file_type().is_symlink() && !sock_meta.is_dir() {
                let _ = std::fs::remove_file(&sock_path);
            }
        }
        // Only removes the directory if empty (never recurses into anything unexpected).
        let _ = std::fs::remove_dir(&dir_path);
    }
}

enum ClientStream {
    Tcp(TcpStream),
    #[cfg(target_os = "linux")]
    Unix(std::os::unix::net::UnixStream),
}

impl ClientStream {
    fn set_read_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(dur),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.set_read_timeout(dur),
        }
    }

    fn set_write_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(dur),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.set_write_timeout(dur),
        }
    }

    fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(s) => Ok(Self::Tcp(s.try_clone()?)),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => Ok(Self::Unix(s.try_clone()?)),
        }
    }

    fn shutdown(&self, how: Shutdown) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.shutdown(how),
        }
    }
}

impl Read for ClientStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for ClientStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            #[cfg(target_os = "linux")]
            Self::Unix(s) => s.flush(),
        }
    }
}

struct ParsedRequest {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    extra_bytes: Vec<u8>,
}

enum HeaderReadError {
    TooLarge,
    Malformed,
    Io,
}

fn read_http_head(stream: &mut ClientStream) -> Result<ParsedRequest, HeaderReadError> {
    let deadline = Instant::now() + HEADER_READ_TIMEOUT;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        if Instant::now() >= deadline {
            return Err(HeaderReadError::Io);
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Err(HeaderReadError::Io),
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    break pos;
                }
                if buf.len() > MAX_HEADER_BYTES {
                    return Err(HeaderReadError::TooLarge);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return Err(HeaderReadError::Io),
        }
    };
    if head_end > MAX_HEADER_BYTES {
        return Err(HeaderReadError::TooLarge);
    }
    let head_str = std::str::from_utf8(&buf[..head_end]).map_err(|_| HeaderReadError::Malformed)?;
    let extra_bytes = buf[head_end + 4..].to_vec();
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().ok_or(HeaderReadError::Malformed)?;
    let mut parts = req_line.split(' ');
    let method = parts.next().ok_or(HeaderReadError::Malformed)?.to_owned();
    let target = parts.next().ok_or(HeaderReadError::Malformed)?.to_owned();
    let version = parts.next().ok_or(HeaderReadError::Malformed)?.to_owned();
    if parts.next().is_some()
        || method.is_empty()
        || target.is_empty()
        || !matches!(version.as_str(), "HTTP/1.0" | "HTTP/1.1")
    {
        return Err(HeaderReadError::Malformed);
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (k, v) = line.split_once(':').ok_or(HeaderReadError::Malformed)?;
        let name = k.trim();
        if name.is_empty()
            || name
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(HeaderReadError::Malformed);
        }
        headers.push((name.to_owned(), v.trim().to_owned()));
    }
    Ok(ParsedRequest {
        method,
        target,
        version,
        headers,
        extra_bytes,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn handle_client(mut client: ClientStream, state: &SharedState) {
    let _ = client.set_write_timeout(Some(HEADER_READ_TIMEOUT));
    let req = match read_http_head(&mut client) {
        Ok(r) => r,
        Err(HeaderReadError::TooLarge) => {
            let _ = write_error(
                &mut client,
                state,
                "431 Request Header Fields Too Large",
                "Proxy request headers exceed 16 KiB limit.\n",
            );
            return;
        }
        Err(HeaderReadError::Malformed) => {
            let _ = write_error(
                &mut client,
                state,
                "400 Bad Request",
                "Malformed proxy request.\n",
            );
            return;
        }
        Err(HeaderReadError::Io) => return,
    };

    // Reject duplicate Proxy-Authorization or Host headers.
    let mut auth_values = req
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
        .map(|(_, v)| v.as_str());
    let presented_auth = auth_values.next();
    if auth_values.next().is_some() {
        let _ = write_error(
            &mut client,
            state,
            "400 Bad Request",
            "Duplicate Proxy-Authorization.\n",
        );
        return;
    }
    let host_count = req
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
        .count();
    if host_count > 1 {
        let _ = write_error(
            &mut client,
            state,
            "400 Bad Request",
            "Duplicate Host header.\n",
        );
        return;
    }

    if !state.verify_auth(presented_auth) {
        let _ = write_response_and_close(
            &mut client,
            state,
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\
              Proxy-Authenticate: Basic realm=\"tamma-install\"\r\n\
              Content-Type: text/plain\r\n\
              Content-Length: 31\r\n\
              Connection: close\r\n\r\n\
              Proxy authentication required.\n",
        );
        return;
    }

    let requester = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .and_then(|(_, v)| sanitize_requester(v))
        .or_else(|| state.default_requester.clone());

    if req.method.eq_ignore_ascii_case("CONNECT") {
        handle_connect(client, &req, requester, state);
    } else {
        handle_plain_http(client, &req, requester, state);
    }
}

/// Extracts only the first product token from `User-Agent` (e.g. `npm/10.9.0`), capped and
/// sanitized so no credentials, URLs, or arbitrary text are ever stored or logged.
fn sanitize_requester(ua: &str) -> Option<String> {
    let token = ua.split_whitespace().next()?;
    let clean: String = token
        .chars()
        .take(64)
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_'))
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn parse_connect_authority(target: &str) -> Option<(String, u16)> {
    if target.contains('@')
        || target.contains('/')
        || target.contains('\\')
        || target
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    let (host_raw, port_str) = if let Some(rest) = target.strip_prefix('[') {
        let (ip, after) = rest.split_once("]:")?;
        (ip, after)
    } else {
        target.rsplit_once(':')?
    };
    let port: u16 = port_str.parse().ok().filter(|&p| p != 0)?;
    let host = normalize_host(host_raw)?;
    Some((host, port))
}

fn parse_http_proxy_target(target: &str) -> Option<(String, u16, String)> {
    let rest = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("HTTP://"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.contains('@')
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    let (host_raw, port) = if let Some(v6_rest) = authority.strip_prefix('[') {
        let (ip, after) = v6_rest.split_once(']')?;
        let port = if after.is_empty() {
            80
        } else {
            after
                .strip_prefix(':')?
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)?
        };
        (ip, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str.parse::<u16>().ok().filter(|&p| p != 0)?;
        (h, port)
    } else {
        (authority, 80)
    };
    let host = normalize_host(host_raw)?;
    Some((host, port, path.to_owned()))
}

fn find_allowed_entry<'a>(
    state: &'a SharedState,
    host: &str,
    port: u16,
    is_connect: bool,
) -> Result<&'a AllowedInstallHost, BlockedReason> {
    let matching_host: Vec<&AllowedInstallHost> = state
        .allowed_hosts
        .iter()
        .filter(|h| h.host == host)
        .collect();
    if matching_host.is_empty() {
        return Err(BlockedReason::HostNotAllowed);
    }
    if !is_connect && !matching_host.iter().any(|h| h.user_added) {
        return Err(BlockedReason::PlainHttpNotAllowed);
    }
    // Prefer a user-added entry matching this exact port, then any entry matching this port.
    if let Some(entry) = matching_host
        .iter()
        .copied()
        .find(|h| h.user_added && h.effective_port() == port)
    {
        return Ok(entry);
    }
    if let Some(entry) = matching_host
        .iter()
        .copied()
        .find(|h| h.effective_port() == port && (is_connect || h.user_added))
    {
        return Ok(entry);
    }
    Err(BlockedReason::PortNotAllowed)
}

fn resolve_and_connect<'a>(
    state: &'a SharedState,
    entry: &AllowedInstallHost,
    host: &str,
    port: u16,
) -> Result<(TcpStream, Option<ActiveUpstreamGuard<'a>>), ConnectFailure> {
    if state.total_upstreams.fetch_add(1, Ordering::AcqRel) >= state.max_total_upstreams {
        state.total_upstreams.fetch_sub(1, Ordering::AcqRel);
        return Err(ConnectFailure::LimitExceeded);
    }
    let addrs = state
        .resolver
        .resolve(host, port)
        .map_err(|_| ConnectFailure::UpstreamFailed)?;
    if addrs.is_empty() {
        return Err(ConnectFailure::UpstreamFailed);
    }
    let tamma_ports = registered_tamma_ports();
    // Validate EVERY returned address before connecting to ANY of them (fail closed against
    // mixed public+private DNS responses).
    for addr in &addrs {
        check_resolved_ip(
            addr.ip(),
            addr.port(),
            entry,
            &tamma_ports,
            state.self_proxy_port,
        )
        .map_err(ConnectFailure::Blocked)?;
    }
    // Connect directly to the exact checked SocketAddr (no second DNS resolution).
    let mut last_err = None;
    for addr in &addrs {
        if state.shutdown.load(Ordering::Relaxed) {
            return Err(ConnectFailure::UpstreamFailed);
        }
        match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                state
                    .upstream_connect_successes
                    .fetch_add(1, Ordering::Relaxed);
                let guard = state.register_upstream(&stream);
                return Ok((stream, guard));
            }
            Err(e) => last_err = Some(e),
        }
    }
    let _ = last_err;
    state
        .upstream_connect_failures
        .fetch_add(1, Ordering::Relaxed);
    Err(ConnectFailure::UpstreamFailed)
}

enum ConnectFailure {
    Blocked(BlockedReason),
    LimitExceeded,
    UpstreamFailed,
}

fn handle_connect(
    mut client: ClientStream,
    req: &ParsedRequest,
    requester: Option<String>,
    state: &SharedState,
) {
    let Some((host, port)) = parse_connect_authority(&req.target) else {
        let _ = write_error(
            &mut client,
            state,
            "400 Bad Request",
            "Invalid CONNECT target.\n",
        );
        return;
    };
    let entry = match find_allowed_entry(state, &host, port, true) {
        Ok(e) => e,
        Err(reason) => {
            reject_blocked(&mut client, state, host, port, reason, requester);
            return;
        }
    };
    let (mut upstream, _upstream_guard) = match resolve_and_connect(state, entry, &host, port) {
        Ok(pair) => pair,
        Err(ConnectFailure::Blocked(reason)) => {
            reject_blocked(&mut client, state, host, port, reason, requester);
            return;
        }
        Err(ConnectFailure::LimitExceeded) => {
            let _ = write_error(
                &mut client,
                state,
                "503 Service Unavailable",
                "Install proxy connection limit reached.\n",
            );
            return;
        }
        Err(ConnectFailure::UpstreamFailed) => {
            let msg = if state.daemon_has_outbound_proxy {
                format!(
                    "Could not connect directly to {host}:{port}. Your computer has an outbound proxy configured, which Tamma's install proxy does not chain through yet.\n"
                )
            } else {
                format!("Could not connect to {host}:{port}.\n")
            };
            let _ = write_error(&mut client, state, "502 Bad Gateway", &msg);
            return;
        }
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        return;
    }
    if !req.extra_bytes.is_empty() && upstream.write_all(&req.extra_bytes).is_err() {
        return;
    }
    relay_bidirectional(client, upstream, state);
}

fn handle_plain_http(
    mut client: ClientStream,
    req: &ParsedRequest,
    requester: Option<String>,
    state: &SharedState,
) {
    let Some((host, port, origin_path)) = parse_http_proxy_target(&req.target) else {
        let _ = write_error(
            &mut client,
            state,
            "400 Bad Request",
            "Proxy requires HTTPS CONNECT or an absolute http:// URL.\n",
        );
        return;
    };
    let entry = match find_allowed_entry(state, &host, port, false) {
        Ok(e) => e,
        Err(reason) => {
            reject_blocked(&mut client, state, host, port, reason, requester);
            return;
        }
    };

    // Rewrite request with origin-form target, strip proxy headers, and enforce body size cap
    // BEFORE establishing any outbound connection.
    let mut out_head = format!("{} {} {}\r\n", req.method, origin_path, req.version);
    let mut content_length: u64 = 0;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("proxy-authorization")
            || k.eq_ignore_ascii_case("proxy-connection")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if k.eq_ignore_ascii_case("content-length") {
            content_length = v.parse::<u64>().unwrap_or(0);
        }
        out_head.push_str(k);
        out_head.push_str(": ");
        out_head.push_str(v);
        out_head.push_str("\r\n");
    }
    if content_length > MAX_PLAIN_HTTP_BODY {
        let _ = write_error(
            &mut client,
            state,
            "413 Payload Too Large",
            "Request body too large.\n",
        );
        return;
    }
    out_head.push_str("Connection: close\r\n\r\n");

    let (mut upstream, _upstream_guard) = match resolve_and_connect(state, entry, &host, port) {
        Ok(pair) => pair,
        Err(ConnectFailure::Blocked(reason)) => {
            reject_blocked(&mut client, state, host, port, reason, requester);
            return;
        }
        Err(ConnectFailure::LimitExceeded) => {
            let _ = write_error(
                &mut client,
                state,
                "503 Service Unavailable",
                "Install proxy connection limit reached.\n",
            );
            return;
        }
        Err(ConnectFailure::UpstreamFailed) => {
            let _ = write_error(
                &mut client,
                state,
                "502 Bad Gateway",
                &format!("Could not connect to {host}:{port}.\n"),
            );
            return;
        }
    };

    let _ = upstream.set_write_timeout(Some(TUNNEL_IDLE_TIMEOUT));
    let _ = upstream.set_read_timeout(Some(TUNNEL_IDLE_TIMEOUT));
    let _ = client.set_read_timeout(Some(TUNNEL_IDLE_TIMEOUT));
    let _ = client.set_write_timeout(Some(TUNNEL_IDLE_TIMEOUT));

    if upstream.write_all(out_head.as_bytes()).is_err() {
        return;
    }
    let already_sent = req.extra_bytes.len() as u64;
    if !req.extra_bytes.is_empty() && upstream.write_all(&req.extra_bytes).is_err() {
        return;
    }
    if content_length > already_sent {
        let remaining = content_length - already_sent;
        if std::io::copy(&mut (&mut client).take(remaining), &mut upstream).is_err() {
            return;
        }
    }
    let _ = upstream.shutdown(Shutdown::Write);
    let _ = copy_bounded(
        &mut upstream,
        &mut client,
        state,
        Instant::now() + MAX_CONNECTION_LIFETIME,
    );
}

fn relay_bidirectional(mut client: ClientStream, mut upstream: TcpStream, state: &SharedState) {
    let start = Instant::now();
    let deadline = start + MAX_CONNECTION_LIFETIME;
    let last_activity_ms = Arc::new(AtomicU64::new(0));
    let _ = client.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = client.set_write_timeout(Some(TUNNEL_IDLE_TIMEOUT));
    let _ = upstream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = upstream.set_write_timeout(Some(TUNNEL_IDLE_TIMEOUT));

    let (Ok(mut c_read), Ok(mut u_write)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    let shutdown_flag = &state.shutdown;
    let act_c2u = Arc::clone(&last_activity_ms);
    let act_u2c = Arc::clone(&last_activity_ms);
    std::thread::scope(|scope| {
        let c2u = scope.spawn(move || {
            let _ = copy_bounded_shared(
                &mut c_read,
                &mut u_write,
                shutdown_flag,
                start,
                &act_c2u,
                deadline,
            );
            let _ = u_write.shutdown(Shutdown::Write);
        });
        let _ = copy_bounded_shared(
            &mut upstream,
            &mut client,
            shutdown_flag,
            start,
            &act_u2c,
            deadline,
        );
        let _ = client.shutdown(Shutdown::Write);
        let _ = c2u.join();
    });
}

fn copy_bounded(
    src: &mut impl Read,
    dst: &mut impl Write,
    state: &SharedState,
    deadline: Instant,
) -> std::io::Result<()> {
    let start = Instant::now();
    let last_activity_ms = AtomicU64::new(0);
    copy_bounded_shared(
        src,
        dst,
        &state.shutdown,
        start,
        &last_activity_ms,
        deadline,
    )
}

fn copy_bounded_shared(
    src: &mut impl Read,
    dst: &mut impl Write,
    shutdown: &AtomicBool,
    start: Instant,
    last_activity_ms: &AtomicU64,
    deadline: Instant,
) -> std::io::Result<()> {
    let mut buf = [0u8; 16 * 1024];
    let idle_limit_ms = TUNNEL_IDLE_TIMEOUT.as_millis() as u64;
    loop {
        if shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Ok(());
        }
        match src.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let now_ms = start.elapsed().as_millis() as u64;
                last_activity_ms.fetch_max(now_ms, Ordering::Relaxed);
                dst.write_all(&buf[..n])?;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                let now_ms = start.elapsed().as_millis() as u64;
                let last_ms = last_activity_ms.load(Ordering::Relaxed);
                if now_ms.saturating_sub(last_ms) >= idle_limit_ms {
                    return Ok(());
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn reject_blocked(
    client: &mut ClientStream,
    state: &SharedState,
    host: String,
    port: u16,
    reason: BlockedReason,
    requester: Option<String>,
) {
    let body = format!(
        "Blocked by Tamma install proxy: {host}:{port} ({}).\n",
        reason.plain_reason()
    );
    state.record_blocked(BlockedInstallHost {
        host,
        port,
        reason,
        requester,
    });
    let _ = write_error(client, state, "403 Forbidden", &body);
}

fn write_error(
    client: &mut ClientStream,
    state: &SharedState,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    write_response_and_close(client, state, resp.as_bytes())
}

/// Writes an HTTP error/refusal response, flushes, half-closes the write side (`Shutdown::Write`),
/// and drains unread client bytes up to [`ERROR_CLOSE_DRAIN_MAX_BYTES`] within
/// [`ERROR_CLOSE_DRAIN_TIMEOUT`] overall (stopping immediately on EOF, error, or proxy shutdown).
/// Drained bytes are discarded without forwarding, parsing, or logging.
fn write_response_and_close(
    client: &mut ClientStream,
    state: &SharedState,
    raw_response: &[u8],
) -> std::io::Result<()> {
    client.write_all(raw_response)?;
    let _ = client.flush();
    let _ = client.shutdown(Shutdown::Write);

    let deadline = Instant::now() + ERROR_CLOSE_DRAIN_TIMEOUT;
    let mut drained = 0usize;
    let mut buf = [0u8; 4096];
    while drained < ERROR_CLOSE_DRAIN_MAX_BYTES && !state.shutdown.load(Ordering::Relaxed) {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let slice = remaining
            .min(Duration::from_millis(10))
            .max(Duration::from_millis(1));
        if client.set_read_timeout(Some(slice)).is_err() {
            break;
        }
        let to_read = buf.len().min(ERROR_CLOSE_DRAIN_MAX_BYTES - drained);
        match client.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => drained += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    Ok(())
}

fn append_log_best_effort(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(text.as_bytes());
    }
}
