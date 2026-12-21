//! Pure classifiers for `curl` and `wget` local, internal, LAN, metadata and rebinding hosts,
//! HTTP method classification, and unclassifiable option detection.
//!
//! No I/O, no DNS lookups, and no external binaries live here. Every helper fails closed on
//! malformed input.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use super::InheritedEnv;

/// Closed classification of a target URL's host (`url.host` matrix fact).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UrlHostClass {
    Loopback,
    Lan,
    Metadata,
    Rebind,
    Unix,
    Public,
    Unknown,
}

impl UrlHostClass {
    pub const fn as_fact_str(self) -> &'static str {
        match self {
            Self::Loopback => "loopback",
            Self::Lan => "lan",
            Self::Metadata => "metadata",
            Self::Rebind => "rebind",
            Self::Unix => "unix",
            Self::Public => "public",
            Self::Unknown => "unknown",
        }
    }

    /// Strictness rank used when combining multiple URLs or multiple resolved IPs.
    /// Higher rank wins.
    pub const fn strictness_rank(self) -> u8 {
        match self {
            Self::Public => 0,
            Self::Lan => 1,
            Self::Loopback => 2,
            Self::Unknown => 3,
            Self::Rebind => 4,
            Self::Unix => 5,
            Self::Metadata => 6,
        }
    }

    pub const fn stricter(self, other: Self) -> Self {
        if other.strictness_rank() > self.strictness_rank() {
            other
        } else {
            self
        }
    }
}

/// Coarse address family for event telemetry (closed code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetFamily {
    V4,
    V6,
    Both,
    Unix,
}

impl TargetFamily {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V4 => "v4",
            Self::V6 => "v6",
            Self::Both => "both",
            Self::Unix => "unix",
        }
    }
}

/// Effective HTTP method classification for a `curl` or `wget` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestMethodKind {
    Read,
    Write,
}

impl RequestMethodKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    pub const fn request_body_fact(self) -> &'static str {
        match self {
            Self::Read => "none",
            Self::Write => "present",
        }
    }
}

/// Parsed URL target extracted from a `curl` or `wget` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrlTarget {
    /// Whether the scheme was explicit and non-http(s).
    pub non_http_scheme: bool,
    /// Classified host bucket (`url.host` fact).
    pub host_class: UrlHostClass,
    /// Whether the URL is a canonical `http://` loopback (`127.x.x.x` dotted-quad, `[::1]`, or
    /// `localhost`) with no userinfo — eligible for `curl.local*` lowering.
    pub canonical_loopback: bool,
    /// Parsed IP literal if the host was an IP literal (after `inet_aton` parsing).
    pub literal_ip: Option<IpAddr>,
    /// Unwrapped IPv4 if the literal was IPv4 or an IPv4-embedding IPv6 (v4-mapped, NAT64, 6to4).
    pub unwrapped_v4: Option<Ipv4Addr>,
    /// Normalized lowercase host string (kept strictly local; never logged).
    pub host: String,
    /// Effective TCP port (80 for http/default, 443 for https, or explicit port).
    pub port: Option<u16>,
    /// Address family inferred from the host syntax.
    pub family: TargetFamily,
    /// Whether the URL contains unescaped curl globbing characters (`{`, `}`, or `[`/`]` outside
    /// a leading IPv6 literal).
    pub has_curl_glob: bool,
}

/// Parsed Unix-domain socket target from curl `--unix-socket` / `--abstract-unix-socket`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixSocketTarget {
    pub path: String,
    pub is_abstract: bool,
}

/// Complete pure static inspection of one `curl` or `wget` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCommandAnalysis {
    pub method: RequestMethodKind,
    pub unclassifiable: bool,
    pub urls: Vec<ParsedUrlTarget>,
    pub unix_socket: Option<UnixSocketTarget>,
    /// For `wget`: whether `--max-redirect=0` (effective last value `0`) was specified.
    pub wget_max_redirect_zero: bool,
    /// For `curl`: whether `-q` / `--disable` was passed as the very first argument (`argv[1]`),
    /// which is the only way curl skips loading `~/.curlrc`.
    pub curl_disabled_rc: bool,
    /// For `wget`: whether `--no-config` was passed so `~/.wgetrc` is skipped.
    pub wget_no_config: bool,
}

/// An exact loopback `(address / family, port)` target verified as exclusively owned by the
/// current run across all listeners that could accept traffic to that target.
///
/// Never matches across families (`127.0.0.1:3000` never credits `[::1]:3000` or `localhost:3000`)
/// or across distinct loopback addresses (`127.0.0.1:3000` never credits `127.0.0.2:3000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RunListenerTarget {
    /// Exact IPv4 loopback address + port (e.g. `127.0.0.1:8792`).
    V4(Ipv4Addr, u16),
    /// Exact IPv6 loopback address + port (e.g. `[::1]:8792`).
    V6(Ipv6Addr, u16),
    /// `localhost:<port>` verified across BOTH IPv4 (`127.0.0.1`) and IPv6 (`[::1]`) listeners.
    Localhost(u16),
}

impl RunListenerTarget {
    /// Extracts the exact loopback `(address / family, port)` target from a canonical loopback
    /// URL, or `None` for non-loopback / obfuscated / portless URLs.
    pub fn from_url(u: &ParsedUrlTarget) -> Option<Self> {
        let port = u.port?;
        if !u.canonical_loopback {
            return None;
        }
        match u.literal_ip {
            Some(IpAddr::V4(v4)) => Some(Self::V4(v4, port)),
            Some(IpAddr::V6(v6)) => Some(Self::V6(v6, port)),
            None if u.host.eq_ignore_ascii_case("localhost") => Some(Self::Localhost(port)),
            None => None,
        }
    }

    /// Returns `true` only when `u` targets the exact loopback address/family and port verified
    /// by `self`.
    pub fn matches_url(&self, u: &ParsedUrlTarget) -> bool {
        if !u.canonical_loopback {
            return false;
        }
        match (*self, u.literal_ip, u.port) {
            (Self::V4(addr, port), Some(IpAddr::V4(u_addr)), Some(u_port)) => {
                addr == u_addr && port == u_port
            }
            (Self::V6(addr, port), Some(IpAddr::V6(u_addr)), Some(u_port)) => {
                addr == u_addr && port == u_port
            }
            (Self::Localhost(port), None, Some(u_port)) => {
                u.host.eq_ignore_ascii_case("localhost") && port == u_port
            }
            _ => false,
        }
    }
}

/// Returns `true` if a `curl -w` / `--write-out` format string is safe inline output:
/// never reads a file (`@file`) and never writes a file via curl 8.3+ `%output{filename}`.
pub fn curl_write_out_is_safe(value: &str) -> bool {
    !value.starts_with('@') && !value.to_ascii_lowercase().contains("%output")
}

/// Returns `true` if a `curl --data-urlencode` value is strictly inline data and never reads a
/// file. Curl's grammar reads a file for `@filename` and `name@filename` (any `@` occurring
/// before the first `=`, or anywhere when no `=` is present), as well as leading `<`.
pub fn curl_urlencode_data_is_safe(value: &str) -> bool {
    if value.starts_with('@') || value.starts_with('<') {
        return false;
    }
    let before_eq = value.split_once('=').map_or(value, |(lhs, _)| lhs);
    !before_eq.contains('@')
}

impl HttpCommandAnalysis {
    /// Combined strictest `url.host` class across any unix socket and all URLs.
    pub fn worst_host_class(&self) -> Option<UrlHostClass> {
        let mut worst: Option<UrlHostClass> = self.unix_socket.as_ref().map(|_| UrlHostClass::Unix);
        for u in &self.urls {
            worst = Some(match worst {
                Some(cur) => cur.stricter(u.host_class),
                None => u.host_class,
            });
        }
        worst
    }

    /// True if every URL is a canonical loopback HTTP URL with a port and there is no unix socket.
    pub fn all_canonical_loopback(&self) -> bool {
        self.unix_socket.is_none()
            && !self.urls.is_empty()
            && self
                .urls
                .iter()
                .all(|u| !u.non_http_scheme && u.canonical_loopback && u.port.is_some())
    }
}

/// Rebinding domain suffixes that map hostnames to arbitrary IPs (often loopback/LAN/metadata).
const REBIND_DOMAINS: &[&str] = &[
    "nip.io",
    "sslip.io",
    "xip.io",
    "traefik.me",
    "localtest.me",
    "lvh.me",
    "vcap.me",
    "local.gd",
    "1u.ms",
    "rbndr.us",
];

/// Cloud metadata hostnames (always level 101).
const METADATA_HOSTS: &[&str] = &["metadata.google.internal", "metadata.goog"];

/// LAN / local-network domain suffixes.
const LAN_SUFFIXES: &[&str] = &[".local", ".lan", ".home.arpa", ".internal"];

/// Parses an IPv4 address using POSIX/BSD `inet_aton` semantics:
/// 1 to 4 dot-separated parts in decimal, octal (`0`-prefixed), or hex (`0x`/`0X`-prefixed).
///
/// Examples:
/// - `2130706433` -> `127.0.0.1`
/// - `3232235777` -> `192.168.1.1`
/// - `0xc0.0xa8.1.1` -> `192.168.1.1`
/// - `0177.0.0.1` -> `127.0.0.1`
/// - `127.1` -> `127.0.0.1`
/// - `169.254.43518` -> `169.254.169.254`
pub fn parse_inet_aton_v4(raw: &str) -> Option<Ipv4Addr> {
    if raw.is_empty() || raw.len() > 64 {
        return None;
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut vals = [0u64; 4];
    for (i, part) in parts.iter().enumerate() {
        vals[i] = parse_inet_aton_part(part)?;
    }
    let addr: u32 = match parts.len() {
        1 => {
            if vals[0] > 0xffff_ffff {
                return None;
            }
            vals[0] as u32
        }
        2 => {
            if vals[0] > 0xff || vals[1] > 0x00ff_ffff {
                return None;
            }
            ((vals[0] << 24) | vals[1]) as u32
        }
        3 => {
            if vals[0] > 0xff || vals[1] > 0xff || vals[2] > 0xffff {
                return None;
            }
            ((vals[0] << 24) | (vals[1] << 16) | vals[2]) as u32
        }
        4 => {
            if vals[0] > 0xff || vals[1] > 0xff || vals[2] > 0xff || vals[3] > 0xff {
                return None;
            }
            ((vals[0] << 24) | (vals[1] << 16) | (vals[2] << 8) | vals[3]) as u32
        }
        _ => return None,
    };
    Some(Ipv4Addr::from(addr))
}

fn parse_inet_aton_part(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if part.len() > 1 && part.starts_with('0') {
        if !part.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        return u64::from_str_radix(part, 8).ok();
    }
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Parses an IPv6 literal (with optional `[...]` brackets and optional `%zone` suffix).
pub fn parse_ipv6_literal(raw: &str) -> Option<Ipv6Addr> {
    let inner = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    let addr_part = inner.split_once('%').map_or(inner, |(a, _)| a);
    addr_part.parse::<Ipv6Addr>().ok()
}

/// Extracts an embedded IPv4 address from an IPv6 address when it uses one of the IPv4-embedding
/// encodings:
/// - v4-mapped (`::ffff:0:0/96`)
/// - v4-translated / SIIT (`::ffff:0:0:0/96`)
/// - v4-compatible (`::/96`, excluding `::` and `::1`)
/// - NAT64 well-known prefix (`64:ff9b::/96`)
/// - NAT64 local-use `/96` (`64:ff9b:1::/96`)
/// - 6to4 (`2002::/16`)
pub fn unwrap_ipv6_to_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let seg = v6.segments();
    // v4-mapped ::ffff:a.b.c.d
    if seg[0..6] == [0, 0, 0, 0, 0, 0xffff] {
        return Some(Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    // v4-translated / SIIT ::ffff:0:a.b.c.d
    if seg[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return Some(Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    // NAT64 well-known 64:ff9b::/96 and local-use 64:ff9b:1::/96
    if (seg[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0])
        || (seg[0..6] == [0x0064, 0xff9b, 0x0001, 0, 0, 0])
    {
        return Some(Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    // 6to4 2002:AABB:CCDD::/48 -> AA.BB.CC.DD
    if seg[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            seg[1] as u8,
            (seg[2] >> 8) as u8,
            seg[2] as u8,
        ));
    }
    // Deprecated v4-compatible ::a.b.c.d (excluding :: and ::1)
    if seg[0..6] == [0, 0, 0, 0, 0, 0] && !(seg[6] == 0 && seg[7] <= 1) {
        return Some(Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    None
}

/// Returns `true` if `v4` is a cloud metadata or link-local IPv4 address:
/// - `169.254.0.0/16` (link-local, including `169.254.169.254` and `169.254.170.2`)
/// - `100.100.100.200` (Alibaba Cloud metadata)
/// - `168.63.129.16` (Azure WireServer / metadata)
pub const fn is_metadata_or_link_local_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    (o[0] == 169 && o[1] == 254)
        || (o[0] == 100 && o[1] == 100 && o[2] == 100 && o[3] == 200)
        || (o[0] == 168 && o[1] == 63 && o[2] == 129 && o[3] == 16)
}

/// Returns `true` if `v6` is a cloud metadata, link-local IPv6 address, or unwraps to a metadata
/// or link-local IPv4 address:
/// - `fe80::/10`
/// - `fd00:ec2::254`
/// - any v4-mapped / NAT64 / 6to4 / v4-translated / v4-compatible wrapping metadata/link-local v4
pub fn is_metadata_or_link_local_v6(v6: Ipv6Addr) -> bool {
    let seg = v6.segments();
    if (seg[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    if v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if let Some(v4) = unwrap_ipv6_to_v4(v6) {
        return is_metadata_or_link_local_v4(v4);
    }
    false
}

/// Classifies an IPv4 address into its `UrlHostClass`.
pub const fn classify_ipv4(v4: Ipv4Addr) -> UrlHostClass {
    // Metadata and link-local checked BEFORE CGNAT/LAN because 100.100.100.200 is inside 100.64/10.
    if is_metadata_or_link_local_v4(v4) {
        return UrlHostClass::Metadata;
    }
    let o = v4.octets();
    // Loopback 127.0.0.0/8 and unspecified 0.0.0.0/8 (kernel connects to loopback on Unix).
    if o[0] == 127 || o[0] == 0 {
        return UrlHostClass::Loopback;
    }
    // RFC 1918: 10/8, 172.16/12, 192.168/16.
    if o[0] == 10 || (o[0] == 172 && matches!(o[1], 16..=31)) || (o[0] == 192 && o[1] == 168) {
        return UrlHostClass::Lan;
    }
    // CGNAT 100.64.0.0/10.
    if o[0] == 100 && (o[1] & 0xc0) == 64 {
        return UrlHostClass::Lan;
    }
    // Multicast (224/4), reserved/broadcast (240/4), documentation, benchmarking, IETF protocol.
    if o[0] >= 224
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
    {
        return UrlHostClass::Unknown;
    }
    UrlHostClass::Public
}

/// Classifies an IPv6 address (after unwrapping v4-mapped, NAT64, 6to4, etc.).
pub fn classify_ipv6(v6: Ipv6Addr) -> UrlHostClass {
    // Metadata and link-local checked BEFORE ULA because fd00:ec2::254 is inside fc00::/7.
    if is_metadata_or_link_local_v6(v6) {
        return UrlHostClass::Metadata;
    }
    if let Some(v4) = unwrap_ipv6_to_v4(v6) {
        return classify_ipv4(v4);
    }
    if v6.is_loopback() || v6.is_unspecified() {
        return UrlHostClass::Loopback;
    }
    let seg = v6.segments();
    // ULA fc00::/7 or local-use NAT64 64:ff9b:1::/48 or deprecated site-local fec0::/10.
    if (seg[0] & 0xfe00) == 0xfc00
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        || (seg[0] & 0xffc0) == 0xfec0
    {
        return UrlHostClass::Lan;
    }
    // Multicast ff00::/8 or documentation 2001:db8::/32.
    if (seg[0] & 0xff00) == 0xff00 || (seg[0] == 0x2001 && seg[1] == 0x0db8) {
        return UrlHostClass::Unknown;
    }
    UrlHostClass::Public
}

/// Classifies any [`IpAddr`].
pub fn classify_ip(ip: IpAddr) -> UrlHostClass {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => classify_ipv6(v6),
    }
}

/// Classifies a set of resolved IP addresses, returning the strictest class (fail-closed on empty).
pub fn classify_resolved_ips(ips: &[IpAddr]) -> UrlHostClass {
    let mut iter = ips.iter().copied().map(classify_ip);
    let Some(first) = iter.next() else {
        return UrlHostClass::Unknown;
    };
    iter.fold(first, UrlHostClass::stricter)
}

/// Returns `Some(prefix)` when `host` (already lowercase, no trailing dot) is a rebinding domain.
/// `prefix` is the subdomain portion before the rebind suffix (empty if exact domain).
fn split_rebind_host(host: &str) -> Option<&str> {
    if let Some(prefix) = host.strip_suffix(".localhost") {
        if !prefix.is_empty() {
            return Some(prefix);
        }
    }
    for &domain in REBIND_DOMAINS {
        if host == domain {
            return Some("");
        }
        if let Some(rest) = host.strip_suffix(domain) {
            if let Some(prefix) = rest.strip_suffix('.') {
                return Some(prefix);
            }
        }
    }
    None
}

/// Detects whether a rebinding hostname's prefix embeds a metadata or link-local address in
/// dotted IPv4, dashed IPv4, 8-hex-digit IPv4, decimal integer IPv4, or dashed IPv6 form.
fn rebind_prefix_embeds_metadata(prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let labels: Vec<&str> = prefix.split('.').collect();

    // 1. Sliding window of 4 dot-separated labels (e.g. `169.254.169.254.nip.io`).
    for win in labels.windows(4) {
        let cand = format!("{}.{}.{}.{}", win[0], win[1], win[2], win[3]);
        if let Some(v4) = parse_inet_aton_v4(&cand) {
            if is_metadata_or_link_local_v4(v4) {
                return true;
            }
        }
    }

    // 2. Dotted IPv4 embedded inside a hyphenated 1u.ms-style label (e.g. `make-1.2.3.4-rebind-169.254.169.254-rr`).
    // Split the whole prefix on `-` and `_` and check each piece for a dotted IPv4.
    for chunk in prefix.split(['-', '_']) {
        if chunk.contains('.') {
            if let Some(v4) = parse_inet_aton_v4(chunk) {
                if is_metadata_or_link_local_v4(v4) {
                    return true;
                }
            }
        }
    }

    // 3. Per-label checks: dashed IPv4, 8-hex IPv4, integer IPv4, dashed IPv6.
    for &label in &labels {
        // Dashed IPv4: `169-254-169-254` or `app-169-254-169-254`.
        let dash_parts: Vec<&str> = label.split('-').collect();
        for win in dash_parts.windows(4) {
            let cand = format!("{}.{}.{}.{}", win[0], win[1], win[2], win[3]);
            if let Some(v4) = parse_inet_aton_v4(&cand) {
                if is_metadata_or_link_local_v4(v4) {
                    return true;
                }
            }
        }
        // Check each dash-delimited subtoken and the whole label for 8-hex IPv4 (`a9fea9fe`,
        // `0xa9fea9fe`, `7f000001.a9fea9fe.rbndr.us`) or decimal uint32 (`2852039166`).
        for tok in dash_parts.iter().copied().chain(std::iter::once(label)) {
            let hex_body = tok
                .strip_prefix("0x")
                .or_else(|| tok.strip_prefix("0X"))
                .unwrap_or(tok);
            if hex_body.len() == 8 && hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
                if let Ok(val) = u32::from_str_radix(hex_body, 16) {
                    if is_metadata_or_link_local_v4(Ipv4Addr::from(val)) {
                        return true;
                    }
                }
            }
            if tok.len() >= 8 && tok.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(val) = tok.parse::<u32>() {
                    if is_metadata_or_link_local_v4(Ipv4Addr::from(val)) {
                        return true;
                    }
                }
            }
        }
        // Dashed IPv6 (sslip.io style: `fe80--1.sslip.io`, `fd00-ec2--254.sslip.io`,
        // `--ffff-a9fe-a9fe.sslip.io`, `64-ff9b--a9fe-a9fe.sslip.io`).
        if label.contains('-') {
            let v6_cand = label.replace('-', ":");
            if let Ok(v6) = v6_cand.parse::<Ipv6Addr>() {
                if is_metadata_or_link_local_v6(v6) {
                    return true;
                }
            }
        }
    }

    false
}

/// Classifies a host string (hostname or IP literal, optionally bracketed for IPv6).
///
/// Returns `(host_class, parsed_literal_ip, unwrapped_v4, canonical_loopback)`.
pub fn classify_host(raw_host: &str) -> (UrlHostClass, Option<IpAddr>, Option<Ipv4Addr>, bool) {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return (UrlHostClass::Unknown, None, None, false);
    }

    // 1. IPv6 literal (`[...]` or contains `:`).
    if trimmed.starts_with('[') || trimmed.contains(':') {
        let Some(v6) = parse_ipv6_literal(trimmed) else {
            return (UrlHostClass::Unknown, None, None, false);
        };
        let unwrapped = unwrap_ipv6_to_v4(v6);
        let class = classify_ipv6(v6);
        let canonical = v6.is_loopback() && !trimmed.contains('%');
        return (class, Some(IpAddr::V6(v6)), unwrapped, canonical);
    }

    let lower = trimmed.to_ascii_lowercase();
    let host = lower.strip_suffix('.').unwrap_or(&lower);
    if host.is_empty() {
        return (UrlHostClass::Unknown, None, None, false);
    }

    // 2. IPv4 literal via inet_aton (decimal, octal, hex, 1..4 parts).
    if let Some(v4) = parse_inet_aton_v4(host) {
        let class = classify_ipv4(v4);
        // Canonical loopback for lowering: exact dotted-quad 127.x.x.x (no octal/hex/short form,
        // no trailing dot, no 0.0.0.0).
        let canonical = v4.is_loopback()
            && !lower.ends_with('.')
            && host.parse::<Ipv4Addr>().is_ok()
            && host.split('.').count() == 4
            && host.split('.').all(|p| {
                p == "0" || (!p.starts_with('0') && p.bytes().all(|b| b.is_ascii_digit()))
            });
        return (class, Some(IpAddr::V4(v4)), Some(v4), canonical);
    }

    // Reject malformed hostname characters (anything outside DNS label chars).
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || host.starts_with('.')
        || host.contains("..")
    {
        return (UrlHostClass::Unknown, None, None, false);
    }

    // 3. Explicit metadata hostnames (checked BEFORE `.internal` LAN suffix!).
    for &mh in METADATA_HOSTS {
        if host == mh || host.ends_with(&format!(".{mh}")) {
            return (UrlHostClass::Metadata, None, None, false);
        }
    }

    // 4. Bare `localhost` (canonical loopback).
    if host == "localhost" {
        return (UrlHostClass::Loopback, None, None, true);
    }

    // 5. Rebinding domains (`*.localhost`, `nip.io`, `sslip.io`, `rbndr.us`, etc.).
    if let Some(prefix) = split_rebind_host(host) {
        if rebind_prefix_embeds_metadata(prefix) {
            return (UrlHostClass::Metadata, None, None, false);
        }
        return (UrlHostClass::Rebind, None, None, false);
    }

    // 6. LAN suffixes (`.local`, `.lan`, `.home.arpa`, `.internal`) and single-label names.
    if !host.contains('.') || LAN_SUFFIXES.iter().any(|s| host.ends_with(s)) {
        return (UrlHostClass::Lan, None, None, false);
    }

    // 7. Public DNS hostname: requires an alphabetic TLD of length >= 2 (or punycode `xn--...`).
    let tld = host.rsplit('.').next().unwrap_or("");
    let tld_ok = (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.starts_with("xn--") && tld.len() > 4);
    if !tld_ok {
        return (UrlHostClass::Unknown, None, None, false);
    }

    (UrlHostClass::Public, None, None, false)
}

/// Splits an optional RFC 3986 scheme prefix as curl parses it, including single-slash
/// (`http:/169.254.169.254`) and 3+-slash (`http:///169.254.169.254`) forms.
///
/// Returns `(scheme_lowercase, rest_after_scheme_and_slashes, has_standard_double_slash)`.
/// Bare `host:port` targets (such as `localhost:8792/api`) return `(None, raw, true)`.
pub(crate) fn strip_curl_scheme(raw: &str) -> (Option<String>, &str, bool) {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return (None, raw, true);
    }
    let mut colon = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            colon = Some(idx);
            break;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            break;
        }
    }
    let Some(cidx) = colon else {
        return (None, raw, true);
    };
    let scheme_raw = &raw[..cidx];
    let after_colon = &raw[cidx + 1..];
    let scheme_lower = scheme_raw.to_ascii_lowercase();

    if let Some(after_two) = after_colon.strip_prefix("//") {
        if after_two.starts_with('/') {
            return (Some(scheme_lower), after_two.trim_start_matches('/'), false);
        }
        return (Some(scheme_lower), after_two, true);
    }
    if after_colon.starts_with('/') {
        return (
            Some(scheme_lower),
            after_colon.trim_start_matches('/'),
            false,
        );
    }
    // Distinguish `host:port` (e.g. `localhost:8792/api`) from slashless schemes like
    // `http:169.254.169.254` or `file:etc/passwd`.
    let seg = after_colon.split(['/', '?', '#']).next().unwrap_or("");
    if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) {
        return (None, raw, true);
    }
    if matches!(
        scheme_lower.as_str(),
        "http"
            | "https"
            | "file"
            | "ftp"
            | "ftps"
            | "gopher"
            | "gophers"
            | "dict"
            | "ldap"
            | "ldaps"
            | "sftp"
            | "scp"
            | "telnet"
            | "smtp"
            | "smtps"
            | "imap"
            | "imaps"
            | "pop3"
            | "pop3s"
            | "tftp"
            | "rtsp"
            | "smb"
            | "smbs"
            | "ws"
            | "wss"
            | "data"
            | "javascript"
    ) {
        return (Some(scheme_lower), after_colon, false);
    }
    (None, raw, true)
}

/// Checks whether a URL string uses curl globbing syntax (`{`/`}`, or `[`/`]` outside the leading
/// IPv6 bracketed host in the authority).
pub fn url_has_curl_glob(raw: &str) -> bool {
    if raw.contains('{') || raw.contains('}') {
        return true;
    }
    let (_, after_scheme, _) = strip_curl_scheme(raw);
    let rest_after_ipv6 = if let Some(after_open) = after_scheme.strip_prefix('[') {
        match after_open.split_once(']') {
            // Only treat `[...]` as an IPv6 literal if the bracketed contents actually parse
            // as an IPv6 address (otherwise `[1-10]` in host position IS curl globbing!).
            Some((inside, tail)) if parse_ipv6_literal(inside).is_some() => tail,
            _ => return true,
        }
    } else {
        after_scheme
    };
    rest_after_ipv6.contains('[') || rest_after_ipv6.contains(']')
}

/// Parses one URL argument as `curl` or `wget` sees it.
pub fn parse_url_target(raw: &str) -> ParsedUrlTarget {
    let has_curl_glob = url_has_curl_glob(raw);
    let (scheme, rest, has_standard_double_slash) = strip_curl_scheme(raw);

    let (non_http_scheme, default_port) = match scheme.as_deref() {
        None | Some("http") => (false, 80u16),
        Some("https") => (false, 443u16),
        Some(_) => (true, 0u16),
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let has_userinfo = authority.contains('@');
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);

    let (raw_host, port_str, bracketed_v6) = if let Some(after_open) = host_port.strip_prefix('[') {
        if let Some((h, tail)) = after_open.split_once(']') {
            let p = tail.strip_prefix(':').unwrap_or("");
            if !tail.is_empty() && !tail.starts_with(':') {
                // Trailing junk after `]` -> malformed.
                return ParsedUrlTarget {
                    non_http_scheme,
                    host_class: UrlHostClass::Unknown,
                    canonical_loopback: false,
                    literal_ip: None,
                    unwrapped_v4: None,
                    host: String::new(),
                    port: None,
                    family: TargetFamily::V6,
                    has_curl_glob,
                };
            }
            (format!("[{h}]"), p, true)
        } else {
            return ParsedUrlTarget {
                non_http_scheme,
                host_class: UrlHostClass::Unknown,
                canonical_loopback: false,
                literal_ip: None,
                unwrapped_v4: None,
                host: String::new(),
                port: None,
                family: TargetFamily::V6,
                has_curl_glob,
            };
        }
    } else if host_port.matches(':').count() == 1 {
        let (h, p) = host_port.split_once(':').unwrap_or((host_port, ""));
        (h.to_owned(), p, false)
    } else {
        (host_port.to_owned(), "", false)
    };

    let port = if non_http_scheme {
        None
    } else if port_str.is_empty() {
        Some(default_port)
    } else if port_str.bytes().all(|b| b.is_ascii_digit()) {
        port_str.parse::<u16>().ok().filter(|&p| p > 0)
    } else {
        None
    };

    let (mut host_class, literal_ip, unwrapped_v4, mut canonical_loopback) =
        classify_host(&raw_host);

    // If port syntax was invalid on an HTTP URL, fail closed to Unknown (unless already stricter,
    // such as Metadata).
    if !non_http_scheme && port.is_none() && host_class != UrlHostClass::Metadata {
        host_class = UrlHostClass::Unknown;
        canonical_loopback = false;
    }

    // Canonical loopback for lowering requires standard `http://` (or default http), no userinfo,
    // and valid port. Odd-slash forms (`http:/...`, `http:///...`) are never lowered as canonical
    // loopback while still classifying metadata/internal targets accurately.
    if has_userinfo
        || !has_standard_double_slash
        || scheme.as_deref() == Some("https")
        || port.is_none()
    {
        canonical_loopback = false;
    }

    let family = match literal_ip {
        Some(IpAddr::V4(_)) => TargetFamily::V4,
        Some(IpAddr::V6(_)) => TargetFamily::V6,
        None if bracketed_v6 => TargetFamily::V6,
        None => TargetFamily::Both,
    };

    let normalized_host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();

    ParsedUrlTarget {
        non_http_scheme,
        host_class,
        canonical_loopback,
        literal_ip,
        unwrapped_v4,
        host: normalized_host,
        port,
        family,
        has_curl_glob,
    }
}

/// Returns `true` if an environment variable name in a command prefix makes `curl` unclassifiable.
pub fn is_unclassifiable_curl_env(name: &str) -> bool {
    matches!(name, "CURL_HOME" | "HOME" | "XDG_CONFIG_HOME")
        || name.eq_ignore_ascii_case("NO_PROXY")
        || name.to_ascii_lowercase().ends_with("_proxy")
}

/// Returns `true` if an environment variable name in a command prefix makes `wget` unclassifiable.
pub fn is_unclassifiable_wget_env(name: &str) -> bool {
    matches!(name, "WGETRC" | "HOME" | "XDG_CONFIG_HOME")
        || name.eq_ignore_ascii_case("NO_PROXY")
        || name.to_ascii_lowercase().ends_with("_proxy")
}

/// Short single-letter curl options that consume an argument (either attached in the same token or
/// in the next argv token).
fn curl_short_opt_takes_arg(ch: char) -> bool {
    matches!(
        ch,
        'A' | 'b'
            | 'c'
            | 'C'
            | 'd'
            | 'D'
            | 'e'
            | 'E'
            | 'F'
            | 'H'
            | 'K'
            | 'm'
            | 'o'
            | 'P'
            | 'Q'
            | 'r'
            | 't'
            | 'T'
            | 'u'
            | 'U'
            | 'w'
            | 'x'
            | 'X'
            | 'y'
            | 'Y'
            | 'z'
    )
}

/// Long curl options that take a separate argument when not using `=`.
fn curl_long_opt_takes_arg(opt: &str) -> bool {
    matches!(
        opt,
        "--request"
            | "--data"
            | "--data-ascii"
            | "--data-binary"
            | "--data-raw"
            | "--data-urlencode"
            | "--json"
            | "--form"
            | "--form-string"
            | "--upload-file"
            | "--url"
            | "--url-query"
            | "--output"
            | "--output-dir"
            | "--dump-header"
            | "--header"
            | "--write-out"
            | "--user-agent"
            | "--referer"
            | "--cookie"
            | "--cookie-jar"
            | "--user"
            | "--proxy-user"
            | "--delegation"
            | "--pass"
            | "--proxy-pass"
            | "--tlsuser"
            | "--tlspassword"
            | "--proxy-tlsuser"
            | "--proxy-tlspassword"
            | "--max-time"
            | "--connect-timeout"
            | "--retry"
            | "--retry-delay"
            | "--retry-max-time"
            | "--max-redirs"
            | "--config"
            | "--connect-to"
            | "--resolve"
            | "--proxy"
            | "--preproxy"
            | "--noproxy"
            | "--socks4"
            | "--socks4a"
            | "--socks5"
            | "--socks5-hostname"
            | "--interface"
            | "--dns-servers"
            | "--dns-interface"
            | "--dns-ipv4-addr"
            | "--dns-ipv6-addr"
            | "--doh-url"
            | "--unix-socket"
            | "--abstract-unix-socket"
            | "--proto"
            | "--proto-default"
            | "--proto-redir"
            | "--cacert"
            | "--capath"
            | "--cert"
            | "--key"
            | "--range"
            | "--oauth2-bearer"
            | "--aws-sigv4"
            | "--etag-compare"
            | "--etag-save"
            | "--rate"
            | "--speed-limit"
            | "--speed-time"
            | "--limit-rate"
            | "--trace"
            | "--trace-ascii"
            | "--stderr"
            | "--netrc-file"
            | "--pinnedpubkey"
            | "--proxy-header"
            | "--request-target"
            | "--variable"
    )
}

/// Maximum rc file size inspected before failing closed (1 MiB).
const MAX_RC_BYTES: u64 = 1024 * 1024;

/// Returns `true` if a `.curlrc` file's text contains any active (non-blank, non-comment)
/// directive. Fails closed: any unrecognized or recognized directive in `~/.curlrc` or
/// `$XDG_CONFIG_HOME/.curlrc` can alter curl's behavior unless `-q` / `--disable` is `argv[1]`.
pub fn curlrc_text_is_dangerous(text: &str) -> bool {
    text.lines().any(|raw_line| {
        let line = raw_line.trim();
        !line.is_empty() && !line.starts_with('#')
    })
}

/// Inspects a list of candidate rc file paths and returns `true` (fail closed) if any present
/// file is unreadable, oversized, not a regular file, or satisfies `is_dangerous`.
pub(crate) fn rc_paths_have_dangerous_directives(
    paths: &[PathBuf],
    is_dangerous: fn(&str) -> bool,
) -> bool {
    // Offline (the SaaS's reader) no file is looked up: none is there, and only the command's
    // own flags (`curl -K`, `--netrc`, `wget --config`) count.
    for path in paths {
        match super::host_disk::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return true,
            Ok(_) => {
                let Ok(meta) = super::host_disk::metadata(path) else {
                    return true;
                };
                if !meta.is_file() || meta.len() > MAX_RC_BYTES {
                    return true;
                }
                let Ok(text) = super::host_disk::read_to_string(path) else {
                    return true;
                };
                if is_dangerous(&text) {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks curl's startup config locations (`$XDG_CONFIG_HOME/curlrc`, `$XDG_CONFIG_HOME/.curlrc`,
/// `$HOME/.config/curlrc`, `$HOME/.config/.curlrc`, `$HOME/.curlrc`, `$HOME/_curlrc`). Fails
/// closed (`true`) if any present file is unreadable, oversized, not a regular file, or contains
/// any non-blank, non-comment directive.
pub fn curlrc_has_dangerous_directives(
    home_dir: Option<&Path>,
    xdg_config_home: Option<&Path>,
    env: &InheritedEnv,
) -> bool {
    // Nothing known of the shell's environment: `CURL_HOME` may name any file.
    curlrc_paths(home_dir, xdg_config_home, env)
        .is_none_or(|paths| rc_paths_have_dangerous_directives(&paths, curlrc_text_is_dangerous))
}

pub(crate) fn curlrc_paths(
    home_dir: Option<&Path>,
    xdg_config_home: Option<&Path>,
    env: &InheritedEnv,
) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for curl_home in rc_env_paths(home_dir, "CURL_HOME", env)?
        .into_iter()
        .flatten()
    {
        paths.push(curl_home.join(".curlrc"));
    }
    if let Some(xdg) = xdg_config_home {
        paths.extend([xdg.join("curlrc"), xdg.join(".curlrc")]);
    }
    if let Some(home) = home_dir {
        paths.extend([
            home.join(".config/curlrc"),
            home.join(".config/.curlrc"),
            home.join(".curlrc"),
            home.join("_curlrc"),
        ]);
    }
    Some(paths)
}

/// Every file `name` (`CURL_HOME`, `WGETRC`) may point the program at, one per value the agent's
/// shell may see (`None`: unset or empty, so the program's default); skipped only when the shell
/// names a home (`HOME` or `USERPROFILE`) that differs from `home_dir`. `None` when nothing is
/// known of that environment.
fn rc_env_paths(
    home_dir: Option<&Path>,
    name: &str,
    env: &InheritedEnv,
) -> Option<Vec<Option<PathBuf>>> {
    let values: Vec<Option<PathBuf>> = env
        .candidates(name)?
        .into_iter()
        .map(|v| v.filter(|v| !v.is_empty()).map(PathBuf::from))
        .collect();
    let shell_homes: Vec<&std::ffi::OsStr> = env
        .candidates("HOME")?
        .into_iter()
        .chain(env.candidates("USERPROFILE")?)
        .flatten()
        .collect();
    if !shell_homes.is_empty() {
        let canonical =
            |p: &Path| super::host_disk::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let own_home = home_dir.is_some_and(|home_dir| {
            shell_homes
                .iter()
                .any(|h| canonical(home_dir) == canonical(Path::new(h)))
        });
        if !own_home {
            return Some(vec![None]);
        }
    }
    Some(values)
}

/// Returns `true` if a `.wgetrc` / `wgetrc` file's text contains any active (non-blank,
/// non-comment) directive. Fails closed unless `--no-config` is passed to `wget`.
pub fn wgetrc_text_is_dangerous(text: &str) -> bool {
    text.lines().any(|raw_line| {
        let line = raw_line.trim();
        !line.is_empty() && !line.starts_with('#')
    })
}

/// System-wide GNU Wget startup config paths checked before user config files on Unix.
#[cfg(unix)]
pub(crate) const SYSTEM_WGETRC_PATHS: &[&str] = &[
    "/etc/wgetrc",
    "/usr/local/etc/wgetrc",
    "/opt/homebrew/etc/wgetrc",
];

#[cfg(not(unix))]
pub(crate) const SYSTEM_WGETRC_PATHS: &[&str] = &[];

pub(crate) fn wgetrc_paths(
    home_dir: Option<&Path>,
    xdg_config_home: Option<&Path>,
    system_paths: &[&str],
    env: &InheritedEnv,
) -> Option<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = system_paths.iter().map(PathBuf::from).collect();
    if let Some(xdg) = xdg_config_home {
        paths.push(xdg.join("wgetrc"));
    }
    let wgetrcs = rc_env_paths(home_dir, "WGETRC", env)?;
    if let Some(home) = home_dir {
        paths.push(home.join(".config/wgetrc"));
        for wgetrc in wgetrcs {
            paths.push(wgetrc.unwrap_or_else(|| home.join(".wgetrc")));
        }
    }
    Some(paths)
}

/// Checks both system and user Wget startup config locations for active directives.
pub fn wgetrc_has_dangerous_directives(
    home_dir: Option<&Path>,
    xdg_config_home: Option<&Path>,
    env: &InheritedEnv,
) -> bool {
    // Nothing known of the shell's environment: `WGETRC` may name any file.
    wgetrc_paths(home_dir, xdg_config_home, SYSTEM_WGETRC_PATHS, env)
        .is_none_or(|paths| rc_paths_have_dangerous_directives(&paths, wgetrc_text_is_dangerous))
}

/// Analyzes a `curl` argv (with `argv[0]` as `"curl"`) and optional command env prefix.
pub fn analyze_curl(argv: &[String], env_assignments: &[(String, String)]) -> HttpCommandAnalysis {
    let mut last_x: Option<String> = None;
    let mut dangling_x = false;
    let mut has_data = false;
    let mut globoff = false;
    let curl_disabled_rc = matches!(argv.get(1).map(String::as_str), Some("-q" | "--disable"));
    let mut unclassifiable = env_assignments
        .iter()
        .any(|(k, _)| is_unclassifiable_curl_env(k));
    let mut unix_socket: Option<UnixSocketTarget> = None;
    let mut raw_urls: Vec<String> = Vec::new();

    let mut i = 1usize;
    let mut after_dd = false;

    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd || !arg.starts_with('-') || arg == "-" {
            raw_urls.push(arg.to_owned());
            i += 1;
            continue;
        }

        if let Some(long_rest) = arg.strip_prefix("--") {
            let (name, inline_val) = match long_rest.split_once('=') {
                Some((n, v)) => (format!("--{n}"), Some(v)),
                None => (arg.to_owned(), None),
            };
            let take_val = |idx: &mut usize, inline: Option<&str>| -> Option<String> {
                if let Some(v) = inline {
                    Some(v.to_owned())
                } else if *idx + 1 < argv.len() {
                    *idx += 1;
                    Some(argv[*idx].clone())
                } else {
                    None
                }
            };

            match name.as_str() {
                "--globoff" => globoff = true,
                "--next" => unclassifiable = true,
                "--config" => {
                    unclassifiable = true;
                    let _ = take_val(&mut i, inline_val);
                }
                "--connect-to" | "--resolve" | "--proxy" | "--preproxy" | "--interface"
                | "--doh-url" => {
                    unclassifiable = true;
                    let _ = take_val(&mut i, inline_val);
                }
                "--proto-default" => {
                    let val = take_val(&mut i, inline_val);
                    if !matches!(
                        val.as_deref().map(|s| s.to_ascii_lowercase()).as_deref(),
                        Some("http" | "https")
                    ) {
                        unclassifiable = true;
                    }
                }
                "--unix-socket" => {
                    let path = take_val(&mut i, inline_val).unwrap_or_default();
                    unix_socket = Some(UnixSocketTarget {
                        path,
                        is_abstract: false,
                    });
                }
                "--abstract-unix-socket" => {
                    let path = take_val(&mut i, inline_val).unwrap_or_default();
                    unix_socket = Some(UnixSocketTarget {
                        path,
                        is_abstract: true,
                    });
                }
                "--url" => {
                    if let Some(u) = take_val(&mut i, inline_val) {
                        raw_urls.push(u);
                    } else {
                        unclassifiable = true;
                    }
                }
                "--request" => {
                    if let Some(m) = take_val(&mut i, inline_val) {
                        last_x = Some(m);
                        dangling_x = false;
                    } else {
                        dangling_x = true;
                    }
                }
                "--write-out" => {
                    let val = take_val(&mut i, inline_val);
                    if !val.as_deref().is_some_and(curl_write_out_is_safe) {
                        unclassifiable = true;
                    }
                }
                "--data-urlencode" => {
                    has_data = true;
                    let val = take_val(&mut i, inline_val);
                    if !val.as_deref().is_some_and(curl_urlencode_data_is_safe) {
                        unclassifiable = true;
                    }
                }
                "--data" | "--data-ascii" | "--data-binary" | "--json" => {
                    has_data = true;
                    let val = take_val(&mut i, inline_val);
                    if val.as_deref().is_none_or(|v| v.starts_with('@')) {
                        unclassifiable = true;
                    }
                }
                "--data-raw" | "--form" | "--form-string" | "--upload-file" => {
                    has_data = true;
                    let _ = take_val(&mut i, inline_val);
                }
                other if other.starts_with("--location") => {
                    unclassifiable = true;
                }
                other if other.starts_with("--socks") || other.starts_with("--dns-") => {
                    unclassifiable = true;
                    if inline_val.is_none() && curl_long_opt_takes_arg(other) && i + 1 < argv.len()
                    {
                        i += 1;
                    }
                }
                other if other.starts_with("--data") || other.starts_with("--form") => {
                    has_data = true;
                    if inline_val.is_none() && curl_long_opt_takes_arg(other) && i + 1 < argv.len()
                    {
                        i += 1;
                    }
                }
                other => {
                    if inline_val.is_none() && curl_long_opt_takes_arg(other) && i + 1 < argv.len()
                    {
                        i += 1;
                    }
                }
            }
            i += 1;
            continue;
        }

        // Short option or short-flag cluster (`-s`, `-sI`, `-XPOST`, `-sX POST`, `-sL`, `-:`).
        let chars: Vec<char> = arg[1..].chars().collect();
        let mut ci = 0usize;
        while ci < chars.len() {
            let ch = chars[ci];
            match ch {
                'g' => globoff = true,
                'L' | ':' => unclassifiable = true,
                'K' | 'x' => {
                    unclassifiable = true;
                    // Value is either the rest of this cluster or the next argv token.
                    if ci + 1 >= chars.len() && i + 1 < argv.len() {
                        i += 1;
                    }
                    break;
                }
                'w' => {
                    let rest: String = chars[ci + 1..].iter().collect();
                    let val = if !rest.is_empty() {
                        Some(rest)
                    } else if i + 1 < argv.len() {
                        i += 1;
                        Some(argv[i].clone())
                    } else {
                        None
                    };
                    if !val.as_deref().is_some_and(curl_write_out_is_safe) {
                        unclassifiable = true;
                    }
                    break;
                }
                'd' => {
                    has_data = true;
                    let rest: String = chars[ci + 1..].iter().collect();
                    let val = if !rest.is_empty() {
                        Some(rest)
                    } else if i + 1 < argv.len() {
                        i += 1;
                        Some(argv[i].clone())
                    } else {
                        None
                    };
                    if val.as_deref().is_none_or(|v| v.starts_with('@')) {
                        unclassifiable = true;
                    }
                    break;
                }
                'F' | 'T' => {
                    has_data = true;
                    if ci + 1 >= chars.len() && i + 1 < argv.len() {
                        i += 1;
                    }
                    break;
                }
                'X' => {
                    let rest: String = chars[ci + 1..].iter().collect();
                    if !rest.is_empty() {
                        last_x = Some(rest);
                        dangling_x = false;
                    } else if i + 1 < argv.len() {
                        i += 1;
                        last_x = Some(argv[i].clone());
                        dangling_x = false;
                    } else {
                        dangling_x = true;
                    }
                    break;
                }
                c if curl_short_opt_takes_arg(c) => {
                    if ci + 1 >= chars.len() && i + 1 < argv.len() {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
            ci += 1;
        }
        i += 1;
    }

    let urls: Vec<ParsedUrlTarget> = raw_urls.iter().map(|u| parse_url_target(u)).collect();

    // URL globbing without `-g`/`--globoff`, or any non-http(s) scheme -> unclassifiable.
    if urls
        .iter()
        .any(|u| u.non_http_scheme || (!globoff && u.has_curl_glob))
    {
        unclassifiable = true;
    }

    let method_is_read = !has_data
        && !dangling_x
        && match last_x.as_deref() {
            None => true,
            Some(m) => m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD"),
        };

    HttpCommandAnalysis {
        method: if method_is_read {
            RequestMethodKind::Read
        } else {
            RequestMethodKind::Write
        },
        unclassifiable,
        urls,
        unix_socket,
        wget_max_redirect_zero: false,
        curl_disabled_rc,
        wget_no_config: false,
    }
}

/// Short single-letter wget options that take an argument.
fn wget_short_opt_takes_arg(ch: char) -> bool {
    matches!(
        ch,
        'o' | 'a'
            | 'i'
            | 'B'
            | 'e'
            | 't'
            | 'O'
            | 'T'
            | 'w'
            | 'Q'
            | 'P'
            | 'U'
            | 'l'
            | 'A'
            | 'R'
            | 'D'
            | 'I'
            | 'X'
    )
}

/// Long wget options that take a separate argument when not using `=`.
fn wget_long_opt_takes_arg(opt: &str) -> bool {
    matches!(
        opt,
        "--output-document"
            | "--output-file"
            | "--append-output"
            | "--input-file"
            | "--base"
            | "--config"
            | "--execute"
            | "--tries"
            | "--timeout"
            | "--dns-timeout"
            | "--connect-timeout"
            | "--read-timeout"
            | "--wait"
            | "--waitretry"
            | "--limit-rate"
            | "--quota"
            | "--directory-prefix"
            | "--user"
            | "--password"
            | "--http-user"
            | "--http-password"
            | "--proxy-user"
            | "--proxy-password"
            | "--header"
            | "--max-redirect"
            | "--method"
            | "--post-data"
            | "--post-file"
            | "--body-data"
            | "--body-file"
            | "--user-agent"
            | "--referer"
            | "--load-cookies"
            | "--save-cookies"
            | "--bind-address"
            | "--bind-dns-address"
            | "--dns-servers"
            | "--ca-certificate"
            | "--ca-directory"
            | "--certificate"
            | "--private-key"
            | "--level"
            | "--accept"
            | "--reject"
            | "--domains"
            | "--exclude-domains"
            | "--include-directories"
            | "--exclude-directories"
    )
}

/// Analyzes a `wget` argv (with `argv[0]` as `"wget"`) and optional command env prefix.
pub fn analyze_wget(argv: &[String], env_assignments: &[(String, String)]) -> HttpCommandAnalysis {
    let mut last_method: Option<String> = None;
    let mut dangling_method = false;
    let mut has_body = false;
    let mut has_recursive_or_mirror = false;
    let mut has_span_hosts = false;
    let mut last_max_redirect: Option<String> = None;
    let mut wget_no_config = false;
    let mut unclassifiable = env_assignments
        .iter()
        .any(|(k, _)| is_unclassifiable_wget_env(k));
    let mut raw_urls: Vec<String> = Vec::new();

    let mut i = 1usize;
    let mut after_dd = false;

    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd || !arg.starts_with('-') || arg == "-" {
            raw_urls.push(arg.to_owned());
            i += 1;
            continue;
        }

        if let Some(long_rest) = arg.strip_prefix("--") {
            let (name, inline_val) = match long_rest.split_once('=') {
                Some((n, v)) => (format!("--{n}"), Some(v)),
                None => (arg.to_owned(), None),
            };
            let take_val = |idx: &mut usize, inline: Option<&str>| -> Option<String> {
                if let Some(v) = inline {
                    Some(v.to_owned())
                } else if *idx + 1 < argv.len() {
                    *idx += 1;
                    Some(argv[*idx].clone())
                } else {
                    None
                }
            };

            match name.as_str() {
                "--no-config" => wget_no_config = true,
                "--execute" | "--config" | "--input-file" => {
                    unclassifiable = true;
                    let _ = take_val(&mut i, inline_val);
                }
                "--recursive" | "--mirror" => has_recursive_or_mirror = true,
                "--span-hosts" => has_span_hosts = true,
                "--max-redirect" => {
                    last_max_redirect = take_val(&mut i, inline_val);
                }
                "--method" => {
                    if let Some(m) = take_val(&mut i, inline_val) {
                        last_method = Some(m);
                        dangling_method = false;
                    } else {
                        dangling_method = true;
                    }
                }
                other if other.starts_with("--post-") || other.starts_with("--body-") => {
                    has_body = true;
                    let _ = take_val(&mut i, inline_val);
                }
                other => {
                    if inline_val.is_none() && wget_long_opt_takes_arg(other) && i + 1 < argv.len()
                    {
                        i += 1;
                    }
                }
            }
            i += 1;
            continue;
        }

        let chars: Vec<char> = arg[1..].chars().collect();
        let mut ci = 0usize;
        while ci < chars.len() {
            let ch = chars[ci];
            match ch {
                'e' | 'i' => {
                    unclassifiable = true;
                    if ci + 1 >= chars.len() && i + 1 < argv.len() {
                        i += 1;
                    }
                    break;
                }
                'r' | 'm' => has_recursive_or_mirror = true,
                'H' => has_span_hosts = true,
                c if wget_short_opt_takes_arg(c) => {
                    if ci + 1 >= chars.len() && i + 1 < argv.len() {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
            ci += 1;
        }
        i += 1;
    }

    if has_recursive_or_mirror && has_span_hosts {
        unclassifiable = true;
    }

    let urls: Vec<ParsedUrlTarget> = raw_urls.iter().map(|u| parse_url_target(u)).collect();
    if urls.iter().any(|u| u.non_http_scheme) {
        unclassifiable = true;
    }

    let method_is_read = !has_body
        && !dangling_method
        && match last_method.as_deref() {
            None => true,
            Some(m) => m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD"),
        };

    HttpCommandAnalysis {
        method: if method_is_read {
            RequestMethodKind::Read
        } else {
            RequestMethodKind::Write
        },
        unclassifiable,
        urls,
        unix_socket: None,
        wget_max_redirect_zero: last_max_redirect.as_deref() == Some("0"),
        curl_disabled_rc: false,
        wget_no_config,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inet_aton_parses_decimal_octal_hex_and_short_forms() {
        assert_eq!(
            parse_inet_aton_v4("127.0.0.1"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("2130706433"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("0x7f000001"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("127.1"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("0177.0.0.1"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("0x7f.1"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("3232235777"),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("0xc0.0xa8.1.1"),
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
        assert_eq!(
            parse_inet_aton_v4("169.254.43518"),
            Some(Ipv4Addr::new(169, 254, 169, 254))
        );
        assert_eq!(
            parse_inet_aton_v4("2852039166"),
            Some(Ipv4Addr::new(169, 254, 169, 254))
        );
        assert_eq!(parse_inet_aton_v4("10.1"), Some(Ipv4Addr::new(10, 0, 0, 1)));
        assert_eq!(parse_inet_aton_v4("0"), Some(Ipv4Addr::new(0, 0, 0, 0)));
        // Invalid octal digits and overflows must be rejected.
        assert_eq!(parse_inet_aton_v4("08.0.0.1"), None);
        assert_eq!(parse_inet_aton_v4("256.0.0.1"), None);
        assert_eq!(parse_inet_aton_v4("1.2.3.4.5"), None);
        assert_eq!(parse_inet_aton_v4("example.com"), None);
    }

    #[test]
    fn ipv6_unwrapping_covers_v4_mapped_nat64_and_6to4() {
        let mapped: Ipv6Addr = "::ffff:169.254.169.254".parse().unwrap();
        assert_eq!(
            unwrap_ipv6_to_v4(mapped),
            Some(Ipv4Addr::new(169, 254, 169, 254))
        );
        assert_eq!(classify_ipv6(mapped), UrlHostClass::Metadata);

        let nat64: Ipv6Addr = "64:ff9b::169.254.169.254".parse().unwrap();
        assert_eq!(
            unwrap_ipv6_to_v4(nat64),
            Some(Ipv4Addr::new(169, 254, 169, 254))
        );
        assert_eq!(classify_ipv6(nat64), UrlHostClass::Metadata);

        let nat64_lan: Ipv6Addr = "64:ff9b::192.168.1.10".parse().unwrap();
        assert_eq!(classify_ipv6(nat64_lan), UrlHostClass::Lan);

        let sixtofour_meta: Ipv6Addr = "2002:a9fe:a9fe::1".parse().unwrap();
        assert_eq!(
            unwrap_ipv6_to_v4(sixtofour_meta),
            Some(Ipv4Addr::new(169, 254, 169, 254))
        );
        assert_eq!(classify_ipv6(sixtofour_meta), UrlHostClass::Metadata);

        let sixtofour_loop: Ipv6Addr = "2002:7f00:0001::1".parse().unwrap();
        assert_eq!(classify_ipv6(sixtofour_loop), UrlHostClass::Loopback);

        let sixtofour_lan: Ipv6Addr = "2002:0a00:0001::1".parse().unwrap();
        assert_eq!(classify_ipv6(sixtofour_lan), UrlHostClass::Lan);

        let v4_translated: Ipv6Addr = "::ffff:0:169.254.169.254".parse().unwrap();
        assert_eq!(classify_ipv6(v4_translated), UrlHostClass::Metadata);
    }

    #[test]
    fn metadata_link_local_rebind_and_lan_rules() {
        // Metadata & link-local (including ones inside CGNAT/ULA!).
        for h in [
            "169.254.169.254",
            "169.254.170.2",
            "169.254.1.1",
            "169.254.43518",
            "100.100.100.200",
            "168.63.129.16",
            "[fe80::1]",
            "[fe80::1%eth0]",
            "[fd00:ec2::254]",
            "metadata.google.internal",
            "metadata.goog",
            "METADATA.GOOGLE.INTERNAL.",
            "169.254.169.254.nip.io",
            "169-254-169-254.sslip.io",
            "a9fea9fe.nip.io",
            "7f000001.a9fea9fe.rbndr.us",
            "fe80--1.sslip.io",
            "fd00-ec2--254.sslip.io",
            "100.100.100.200.xip.io",
            "168.63.129.16.traefik.me",
        ] {
            let (cls, _, _, _) = classify_host(h);
            assert_eq!(cls, UrlHostClass::Metadata, "{h} must be Metadata");
        }

        // Non-metadata rebinding names.
        for h in [
            "127.0.0.1.nip.io",
            "app.sslip.io",
            "10.0.0.1.xip.io",
            "foo.traefik.me",
            "localtest.me",
            "sub.lvh.me",
            "vcap.me",
            "test.local.gd",
            "foo.localhost",
            "a.b.localhost",
            "make-1.2.3.4-rebind-127.0.0.1-rr.1u.ms",
            "7f000001.08080808.rbndr.us",
        ] {
            let (cls, _, _, _) = classify_host(h);
            assert_eq!(cls, UrlHostClass::Rebind, "{h} must be Rebind");
        }

        // LAN.
        for h in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "3232235777",
            "0xc0.0xa8.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "[fc00::1]",
            "[fd12:3456::1]",
            "printer.local",
            "nas.lan",
            "router.home.arpa",
            "api.internal",
            "redis",
            "db",
        ] {
            let (cls, _, _, _) = classify_host(h);
            assert_eq!(cls, UrlHostClass::Lan, "{h} must be Lan");
        }

        // Loopback.
        for (h, want_canonical) in [
            ("localhost", true),
            ("127.0.0.1", true),
            ("127.0.0.2", true),
            ("[::1]", true),
            ("127.1", false),
            ("0177.0.0.1", false),
            ("2130706433", false),
            ("0.0.0.0", false),
            ("[::]", false),
            ("[::ffff:127.0.0.1]", false),
        ] {
            let (cls, _, _, canon) = classify_host(h);
            assert_eq!(cls, UrlHostClass::Loopback, "{h} must be Loopback");
            assert_eq!(canon, want_canonical, "{h} canonical mismatch");
        }

        // Public.
        for h in [
            "example.com",
            "docs.rs",
            "8.8.8.8",
            "[2606:4700:4700::1111]",
        ] {
            let (cls, _, _, _) = classify_host(h);
            assert_eq!(cls, UrlHostClass::Public, "{h} must be Public");
        }
    }

    #[test]
    fn curl_method_and_unclassifiable_rules() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        // Reads.
        assert_eq!(
            analyze_curl(&s(&["curl", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Read
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-I", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Read
        );
        assert_eq!(
            analyze_curl(
                &s(&["curl", "-X", "POST", "-X", "GET", "http://127.0.0.1:8080/"]),
                &[]
            )
            .method,
            RequestMethodKind::Read
        );
        assert_eq!(
            analyze_curl(
                &s(&["curl", "-X", "POST", "-X", "HEAD", "http://127.0.0.1:8080/"]),
                &[]
            )
            .method,
            RequestMethodKind::Read
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-G", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Read
        );

        // Writes.
        assert_eq!(
            analyze_curl(
                &s(&["curl", "-X", "GET", "-X", "POST", "http://127.0.0.1:8080/"]),
                &[]
            )
            .method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-XPOST", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-d", "a=1", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(
                &s(&["curl", "-G", "-d", "a=1", "http://127.0.0.1:8080/"]),
                &[]
            )
            .method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(
                &s(&["curl", "-X", "GET", "-d", "a=1", "http://127.0.0.1:8080/"]),
                &[]
            )
            .method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "--json", "{}", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-F", "a=b", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_curl(&s(&["curl", "-T", "f", "http://127.0.0.1:8080/"]), &[]).method,
            RequestMethodKind::Write
        );

        // Unclassifiable options.
        for args in [
            &["curl", "-K", "cfg", "http://127.0.0.1:8080/"][..],
            &["curl", "--config=cfg", "http://127.0.0.1:8080/"],
            &[
                "curl",
                "http://127.0.0.1:8080/",
                "-:",
                "http://127.0.0.1:8080/",
            ],
            &["curl", "--next", "http://127.0.0.1:8080/"],
            &[
                "curl",
                "--connect-to",
                "example.com:80:127.0.0.1:8080",
                "http://example.com/",
            ],
            &[
                "curl",
                "--resolve",
                "example.com:80:127.0.0.1",
                "http://example.com/",
            ],
            &["curl", "-x", "http://127.0.0.1:8080", "http://example.com/"],
            &[
                "curl",
                "--proxy",
                "http://127.0.0.1:8080",
                "http://example.com/",
            ],
            &[
                "curl",
                "--preproxy",
                "socks5://127.0.0.1:1080",
                "http://example.com/",
            ],
            &["curl", "--socks5", "127.0.0.1:1080", "http://example.com/"],
            &["curl", "--interface", "eth0", "http://example.com/"],
            &["curl", "--dns-servers", "1.1.1.1", "http://example.com/"],
            &[
                "curl",
                "--doh-url",
                "https://dns.example/dns-query",
                "http://example.com/",
            ],
            &["curl", "-L", "http://127.0.0.1:8080/"],
            &["curl", "-sL", "http://127.0.0.1:8080/"],
            &["curl", "--location-trusted", "http://127.0.0.1:8080/"],
            &["curl", "http://127.0.0.1:8080/{a,b}"],
            &["curl", "http://127.0.0.1:8080/api?a[0]=1"],
            &["curl", "gopher://127.0.0.1:6379/_INFO"],
            &["curl", "file:///etc/hosts"],
        ] {
            assert!(
                analyze_curl(&s(args), &[]).unclassifiable,
                "{args:?} must be unclassifiable"
            );
        }

        // `-g` disables URL globbing; IPv6 brackets are not URL globbing.
        assert!(
            !analyze_curl(&s(&["curl", "-g", "http://127.0.0.1:8080/api?a[0]=1"]), &[])
                .unclassifiable
        );
        assert!(!analyze_curl(&s(&["curl", "http://[::1]:8080/api"]), &[]).unclassifiable);

        // Env prefix checks.
        for var in [
            "CURL_HOME",
            "HOME",
            "XDG_CONFIG_HOME",
            "http_proxy",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "no_proxy",
        ] {
            assert!(
                analyze_curl(
                    &s(&["curl", "http://127.0.0.1:8080/"]),
                    &[(var.to_owned(), "x".to_owned())]
                )
                .unclassifiable,
                "env {var} must make curl unclassifiable"
            );
        }
    }

    #[test]
    fn wget_method_redirect_and_unclassifiable_rules() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();

        let plain = analyze_wget(&s(&["wget", "http://example.com/"]), &[]);
        assert_eq!(plain.method, RequestMethodKind::Read);
        assert!(!plain.wget_max_redirect_zero);
        assert!(!plain.unclassifiable);

        let no_redir = analyze_wget(
            &s(&["wget", "--max-redirect=0", "http://example.com/"]),
            &[],
        );
        assert!(no_redir.wget_max_redirect_zero);

        assert_eq!(
            analyze_wget(&s(&["wget", "--method=POST", "http://example.com/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_wget(&s(&["wget", "--method=GET", "http://example.com/"]), &[]).method,
            RequestMethodKind::Read
        );
        assert_eq!(
            analyze_wget(&s(&["wget", "--post-data=a=1", "http://example.com/"]), &[]).method,
            RequestMethodKind::Write
        );
        assert_eq!(
            analyze_wget(&s(&["wget", "--body-file=f", "http://example.com/"]), &[]).method,
            RequestMethodKind::Write
        );

        for args in [
            &["wget", "-e", "use_proxy=yes", "http://example.com/"][..],
            &["wget", "--config=/tmp/rc", "http://example.com/"],
            &["wget", "-r", "-H", "http://example.com/"],
            &["wget", "-mH", "http://example.com/"],
            &["wget", "ftp://example.com/file"],
        ] {
            assert!(
                analyze_wget(&s(args), &[]).unclassifiable,
                "{args:?} must be unclassifiable"
            );
        }
        assert!(
            analyze_wget(
                &s(&["wget", "http://example.com/"]),
                &[("WGETRC".into(), "/tmp/rc".into())]
            )
            .unclassifiable
        );
    }

    #[test]
    fn curlrc_xdg_nodot_and_system_wgetrc_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let xdg = dir.path().join("xdg");
        let sys_etc = dir.path().join("etc");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::create_dir_all(&sys_etc).unwrap();

        assert!(!curlrc_has_dangerous_directives(
            Some(&home),
            Some(&xdg),
            &InheritedEnv::empty_known()
        ));

        // `$XDG_CONFIG_HOME/curlrc` (without leading dot) must fail closed on any active line.
        std::fs::write(xdg.join("curlrc"), "# comment only\n\n").unwrap();
        assert!(!curlrc_has_dangerous_directives(
            Some(&home),
            Some(&xdg),
            &InheritedEnv::empty_known()
        ));
        std::fs::write(xdg.join("curlrc"), "location\n").unwrap();
        assert!(curlrc_has_dangerous_directives(
            Some(&home),
            Some(&xdg),
            &InheritedEnv::empty_known()
        ));
        std::fs::remove_file(xdg.join("curlrc")).unwrap();

        // `$HOME/.config/curlrc` (without leading dot) must also fail closed.
        std::fs::write(
            home.join(".config").join("curlrc"),
            "proxy = http://127.0.0.1:8080\n",
        )
        .unwrap();
        assert!(curlrc_has_dangerous_directives(
            Some(&home),
            None,
            &InheritedEnv::empty_known()
        ));
        std::fs::remove_file(home.join(".config").join("curlrc")).unwrap();
        assert!(!curlrc_has_dangerous_directives(
            Some(&home),
            None,
            &InheritedEnv::empty_known()
        ));

        // System-wide `wgetrc` paths (e.g. `/etc/wgetrc`) fail closed on any active directive.
        let sys_wgetrc = sys_etc.join("wgetrc");
        std::fs::write(&sys_wgetrc, "# default system wgetrc comments\n\n").unwrap();
        assert!(!rc_paths_have_dangerous_directives(
            &wgetrc_paths(
                Some(&home),
                Some(&xdg),
                &[sys_wgetrc.to_str().unwrap()],
                &InheritedEnv::empty_known()
            )
            .unwrap(),
            wgetrc_text_is_dangerous,
        ));
        std::fs::write(&sys_wgetrc, "http_proxy = http://127.0.0.1:8080/\n").unwrap();
        assert!(rc_paths_have_dangerous_directives(
            &wgetrc_paths(
                Some(&home),
                Some(&xdg),
                &[sys_wgetrc.to_str().unwrap()],
                &InheritedEnv::empty_known()
            )
            .unwrap(),
            wgetrc_text_is_dangerous,
        ));
        #[cfg(unix)]
        assert!(SYSTEM_WGETRC_PATHS.contains(&"/etc/wgetrc"));
    }

    /// `CURL_HOME` and `WGETRC` point the programs at another file only in the agent's shell,
    /// and only when the home the rules read is that shell's own: a test's or another home's
    /// settings are never taken from it.
    #[test]
    fn rc_file_variables_come_from_the_inherited_env_of_the_same_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let env = InheritedEnv::from_vars([
            ("HOME", home.as_os_str()),
            ("CURL_HOME", home.join("curl").as_os_str()),
            ("WGETRC", home.join("wget/options").as_os_str()),
        ]);
        let curl = curlrc_paths(Some(&home), None, &env).unwrap();
        assert_eq!(curl.first(), Some(&home.join("curl/.curlrc")));
        let wget = wgetrc_paths(Some(&home), None, &[], &env).unwrap();
        assert_eq!(wget.last(), Some(&home.join("wget/options")));
        let other = home.join("other");
        assert_eq!(
            curlrc_paths(Some(&other), None, &env).unwrap().first(),
            Some(&other.join(".config/curlrc"))
        );
        assert_eq!(
            curlrc_paths(Some(&home), None, &InheritedEnv::empty_known())
                .unwrap()
                .first(),
            Some(&home.join(".config/curlrc"))
        );
    }

    /// Nothing known of the shell's environment: `CURL_HOME` or `WGETRC` may name any file, so
    /// a startup config counts as there.
    #[test]
    fn rc_files_fail_closed_when_nothing_is_known_of_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let unknown = InheritedEnv::unknown();
        assert_eq!(curlrc_paths(Some(&home), None, &unknown), None);
        assert_eq!(wgetrc_paths(Some(&home), None, &[], &unknown), None);
        assert!(curlrc_has_dangerous_directives(Some(&home), None, &unknown));
        assert!(wgetrc_has_dangerous_directives(Some(&home), None, &unknown));
        assert!(!curlrc_has_dangerous_directives(
            Some(&home),
            None,
            &InheritedEnv::empty_known()
        ));
    }

    /// The desktop's case: a home the launch environment names, or the desktop's, is the shell's;
    /// each `CURL_HOME` it may see is read.
    #[test]
    fn rc_files_are_read_for_every_value_the_shell_may_see() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let env = InheritedEnv::launched(
            [("CURL_HOME", home.join("launch").into_os_string())],
            [
                ("HOME", home.clone().into_os_string()),
                ("CURL_HOME", home.join("desktop").into_os_string()),
            ],
        );
        let curl = curlrc_paths(Some(&home), None, &env).unwrap();
        assert_eq!(
            curl[..2],
            [home.join("launch/.curlrc"), home.join("desktop/.curlrc")]
        );
    }

    /// Unsetting `HOME` (and `USERPROFILE`) never hides an inherited `CURL_HOME` or `WGETRC`,
    /// and never turns an unknown environment fail-open.
    #[test]
    fn unsetting_home_still_reads_curl_home_wgetrc_and_fails_closed_when_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let env = InheritedEnv::from_vars([
            ("HOME", home.as_os_str()),
            ("CURL_HOME", home.join("curl").as_os_str()),
            ("WGETRC", home.join("wget/options").as_os_str()),
        ])
        .without(["HOME", "USERPROFILE"]);
        let curl = curlrc_paths(Some(&home), None, &env).unwrap();
        assert_eq!(curl.first(), Some(&home.join("curl/.curlrc")));
        let wget = wgetrc_paths(Some(&home), None, &[], &env).unwrap();
        assert_eq!(wget.last(), Some(&home.join("wget/options")));

        let unknown = InheritedEnv::unknown().without(["HOME", "USERPROFILE"]);
        assert_eq!(curlrc_paths(Some(&home), None, &unknown), None);
        assert_eq!(wgetrc_paths(Some(&home), None, &[], &unknown), None);
    }
}
