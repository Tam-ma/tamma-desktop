//! Which TCP peers the LAN gateway serves: this computer, private networks, link-local
//! addresses and the CGNAT range Tailscale uses. Every other peer is closed before a byte is read.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};

/// True for loopback, RFC 1918, IPv6 ULA (fc00::/7), link-local (169.254/16, fe80::/10) and
/// CGNAT/Tailscale (100.64/10). IPv4-mapped IPv6 addresses are judged as IPv4.
pub(super) fn allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => allowed_v4(v4),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| allowed_v6(v6), allowed_v4),
    }
}

fn allowed_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let cgnat = a == 100 && (64..128).contains(&b);
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || cgnat
}

fn allowed_v6(ip: Ipv6Addr) -> bool {
    let head = ip.segments()[0];
    let unique_local = head & 0xfe00 == 0xfc00;
    let link_local = head & 0xffc0 == 0xfe80;
    ip.is_loopback() || unique_local || link_local
}

/// The address to advertise for pairing, from this computer's interface addresses: a private
/// network (RFC 1918, IPv6 ULA) first, then CGNAT/Tailscale, then IPv4 link-local as a last
/// resort. IPv6 link-local is never advertised (a URL cannot carry its zone), nor is any address
/// the gateway would refuse.
pub(super) fn pick_advertised(candidates: &[IpAddr]) -> Option<IpAddr> {
    candidates
        .iter()
        .filter_map(|ip| advertise_rank(*ip).map(|rank| (rank, *ip)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, ip)| ip)
}

fn advertise_rank(ip: IpAddr) -> Option<u8> {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) if v4.is_private() => Some(0),
        IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]) => Some(1),
        IpAddr::V4(v4) if v4.is_link_local() => Some(2),
        IpAddr::V6(v6) if v6.segments()[0] & 0xfe00 == 0xfc00 => Some(0),
        _ => None,
    }
}

static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Counts a refused connection. Logs a fixed message with the running count (never the
/// address), and only at powers of two so a scan cannot flood the log.
pub(super) fn note_refused() {
    let refused = REFUSED.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if refused.is_power_of_two() {
        tracing::warn!(
            refused,
            "LAN gateway closed a connection from outside the local network"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{allowed, pick_advertised};
    use std::net::IpAddr;

    fn ok(s: &str) -> bool {
        allowed(s.parse::<IpAddr>().unwrap())
    }

    #[test]
    fn local_and_private_ranges_are_allowed() {
        for ip in [
            // loopback
            "127.0.0.1",
            "127.255.255.254",
            "::1",
            // RFC 1918
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            // link-local
            "169.254.0.1",
            "169.254.255.255",
            "fe80::1",
            "febf:ffff::1",
            // CGNAT / Tailscale
            "100.64.0.0",
            "100.100.100.100",
            "100.127.255.255",
            // ULA, including Tailscale's fd7a:115c:a1e0::/48
            "fc00::1",
            "fd00::1",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fd7a:115c:a1e0::1",
            // IPv4-mapped forms of allowed addresses
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "::ffff:172.16.0.1",
            "::ffff:192.168.1.9",
            "::ffff:169.254.1.1",
            "::ffff:100.64.0.1",
        ] {
            assert!(ok(ip), "{ip} should be allowed");
        }
    }

    #[test]
    fn public_and_edge_addresses_are_refused() {
        for ip in [
            // public IPv4
            "8.8.8.8",
            "1.1.1.1",
            "203.0.113.7",
            "11.0.0.1",
            "9.255.255.255",
            // just outside 172.16/12
            "172.15.255.255",
            "172.32.0.0",
            // just outside 192.168/16 and 169.254/16
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            // just outside 100.64/10
            "100.63.255.255",
            "100.128.0.0",
            // not a peer address
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            // public and special IPv6
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
            "::",
            "fbff:ffff::1",
            "fe00::1",
            "fec0::1",
            "ff02::1",
            // IPv4-mapped forms of refused addresses
            "::ffff:8.8.8.8",
            "::ffff:172.32.0.1",
            "::ffff:172.15.0.1",
            "::ffff:100.63.255.255",
            "::ffff:100.128.0.0",
            // IPv4-compatible (deprecated) forms are not unmapped
            "::8.8.8.8",
            "::10.0.0.1",
            // NAT64 of a private address is still a public source
            "64:ff9b::a00:1",
            // 6to4 and Teredo wrapping a private address
            "2002:0a00:0001::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
            // SIIT (::ffff:0:0/96) is not IPv4-mapped
            "::ffff:0:10.0.0.1",
            // just below fe80::/10
            "fe7f:ffff::1",
            // just outside 127/8
            "126.255.255.255",
            "128.0.0.0",
            // IPv4-mapped forms of special addresses
            "::ffff:0.0.0.0",
            "::ffff:224.0.0.1",
            "::ffff:255.255.255.255",
        ] {
            assert!(!ok(ip), "{ip} should be refused");
        }
    }

    fn pick(list: &[&str]) -> Option<String> {
        let ips: Vec<IpAddr> = list.iter().map(|s| s.parse().unwrap()).collect();
        pick_advertised(&ips).map(|ip| ip.to_string())
    }

    #[test]
    fn advertises_a_private_address_first() {
        assert_eq!(
            pick(&["8.8.8.8", "192.168.1.9"]).as_deref(),
            Some("192.168.1.9")
        );
        assert_eq!(
            pick(&["169.254.3.4", "10.0.0.2"]).as_deref(),
            Some("10.0.0.2")
        );
        assert_eq!(
            pick(&["100.64.0.7", "172.16.0.5"]).as_deref(),
            Some("172.16.0.5")
        );
        assert_eq!(
            pick(&["169.254.3.4", "100.100.1.1"]).as_deref(),
            Some("100.100.1.1")
        );
        assert_eq!(
            pick(&["fe80::1", "fd7a:115c:a1e0::1"]).as_deref(),
            Some("fd7a:115c:a1e0::1")
        );
    }

    #[test]
    fn link_local_v4_only_as_a_last_resort() {
        assert_eq!(
            pick(&["8.8.8.8", "169.254.3.4"]).as_deref(),
            Some("169.254.3.4")
        );
    }

    #[test]
    fn never_advertises_public_or_v6_link_local() {
        assert_eq!(pick(&["8.8.8.8", "2001:4860:4860::8888"]), None);
        assert_eq!(pick(&["fe80::1"]), None);
        assert_eq!(pick(&[]), None);
    }
}
