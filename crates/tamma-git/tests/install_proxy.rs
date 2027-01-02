//! Tests for the per-install host-filtering proxy (`tamma_git::install_proxy`) and its
//! integration with sandboxed dependency installs in `tamma-git`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tamma_git::install_proxy::{
    check_resolved_ip, cleanup_stale_proxy_dirs, default_allowed_hosts, AllowedInstallHost,
    BlockedReason, HostResolver, InstallProxy, InstallProxyConfig,
};

#[derive(Debug)]
struct MapResolver(HashMap<String, Vec<IpAddr>>);

impl HostResolver for MapResolver {
    fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        match self.0.get(&host.to_ascii_lowercase()) {
            Some(ips) => Ok(ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect()),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("unknown test host {host}"),
            )),
        }
    }
}

fn auth_header(auth: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(auth.as_bytes());
    format!("Basic {encoded}")
}

fn send_raw_request(port: u16, req: &str) -> String {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    out
}

/// Spawns a local fake HTTP server that serves up to `max_requests` connections.
/// For each connection, it reads the full HTTP request head before replying (leaving no unread
/// bytes in the receive buffer, which otherwise triggers TCP RST on Windows when closing), writes
/// and flushes the response, and shuts down the write half cleanly.
fn spawn_fake_http_server<F>(max_requests: usize, respond: F) -> (u16, std::thread::JoinHandle<()>)
where
    F: Fn(&str) -> String + Send + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((s, _)) = listener.accept() else {
                break;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
            let mut reader = BufReader::new(s);
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            let mut s = reader.into_inner();
            let resp = respond(&first);
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });
    (port, handle)
}

#[test]
fn install_through_fake_registry_works_requires_credential_and_stops_on_drop() {
    // Fake registry that accepts one CONNECT-tunneled request and one plain HTTP request.
    let (fake_port, server) = spawn_fake_http_server(2, |first| {
        let body = if first.starts_with("GET /tarball") {
            "FAKE_TARBALL_BYTES"
        } else {
            "FAKE_REGISTRY_JSON"
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    });

    let cfg = InstallProxyConfig::new(vec![AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(fake_port),
        user_added: true,
        allow_private: true,
    }]);
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    // 1. Missing credential -> 407.
    let no_auth = send_raw_request(
        port,
        &format!("CONNECT 127.0.0.1:{fake_port} HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\n\r\n"),
    );
    assert!(no_auth.starts_with("HTTP/1.1 407"), "got: {no_auth}");

    // 2. Wrong credential -> 407.
    let bad_auth = send_raw_request(
        port,
        &format!(
            "CONNECT 127.0.0.1:{fake_port} HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {}\r\n\r\n",
            auth_header("tamma:wrongtoken")
        ),
    );
    assert!(bad_auth.starts_with("HTTP/1.1 407"), "got: {bad_auth}");

    // 3. Valid credential over CONNECT tunnel works end-to-end.
    {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "CONNECT 127.0.0.1:{fake_port} HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        )
        .unwrap();
        let mut buf = [0u8; 256];
        let n = s.read(&mut buf).unwrap();
        let head = String::from_utf8_lossy(&buf[..n]);
        assert!(head.starts_with("HTTP/1.1 200"), "connect reply: {head}");
        // Tunnel an HTTP request inside the CONNECT stream.
        s.write_all(b"GET /pkg HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut tunneled = String::new();
        let _ = s.read_to_string(&mut tunneled);
        assert!(
            tunneled.contains("FAKE_REGISTRY_JSON"),
            "tunneled={tunneled}"
        );
    }

    // 4. Valid credential over plain HTTP to person-added registry works and strips Proxy-Authorization.
    let plain = send_raw_request(
        port,
        &format!(
            "GET http://127.0.0.1:{fake_port}/tarball?token=should-not-log HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        ),
    );
    assert!(plain.contains("FAKE_TARBALL_BYTES"), "plain={plain}");

    assert!(proxy.blocked_hosts().is_empty());
    // Wait briefly for handler threads to finish dropping their upstream guards.
    for _ in 0..20 {
        if proxy.active_upstream_count() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        proxy.active_upstream_count(),
        0,
        "upstream socket handles must be dropped when each relay finishes"
    );

    // 5. Dropping the proxy immediately stops it so the credential no longer works.
    drop(proxy);
    let _ = server.join();
    assert!(
        TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Duration::from_millis(500)
        )
        .is_err(),
        "proxy port must stop accepting once the install ends"
    );
}

#[test]
fn blocked_host_is_named_with_requester_and_redirects_are_checked_again() {
    // Fake approved registry that redirects to an unapproved host.
    let (fake_port, server) = spawn_fake_http_server(1, |_| {
        "HTTP/1.1 302 Found\r\nLocation: https://evil-redirect.example/pkg.tgz\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_owned()
    });

    let cfg = InstallProxyConfig::new(vec![AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(fake_port),
        user_added: true,
        allow_private: true,
    }]);
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    // Step 1: Request to approved registry returns 302 redirect to evil-redirect.example.
    let redir_resp = send_raw_request(
        port,
        &format!(
            "GET http://127.0.0.1:{fake_port}/pkg HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {good_auth}\r\nUser-Agent: npm/10.9.0 node/v22.0.0\r\n\r\n"
        ),
    );
    assert!(
        redir_resp.contains("https://evil-redirect.example/pkg.tgz"),
        "expected redirect from fake registry: {redir_resp}"
    );

    // Step 2: Client follows the redirect with a new CONNECT to evil-redirect.example:443 -> blocked!
    let blocked_resp = send_raw_request(
        port,
        &format!(
            "CONNECT evil-redirect.example:443 HTTP/1.1\r\nHost: evil-redirect.example:443\r\nProxy-Authorization: {good_auth}\r\nUser-Agent: npm/10.9.0 node/v22.0.0\r\n\r\n"
        ),
    );
    assert!(
        blocked_resp.starts_with("HTTP/1.1 403"),
        "redirect target must be blocked: {blocked_resp}"
    );
    assert!(
        blocked_resp.contains("evil-redirect.example"),
        "403 body must name the blocked host: {blocked_resp}"
    );
    assert!(
        !blocked_resp.contains(proxy.auth_credentials()),
        "403 body must never leak the proxy credential"
    );

    let blocked = proxy.blocked_hosts();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].host, "evil-redirect.example");
    assert_eq!(blocked[0].port, 443);
    assert_eq!(blocked[0].reason, BlockedReason::HostNotAllowed);
    assert_eq!(blocked[0].requester.as_deref(), Some("npm/10.9.0"));

    drop(proxy);
    let _ = server.join();
}

#[test]
fn name_resolving_to_private_loopback_or_link_local_is_refused() {
    let mut map = HashMap::new();
    map.insert(
        "registry.npmjs.org".to_owned(),
        vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42))],
    );
    map.insert(
        "pypi.org".to_owned(),
        vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))],
    );
    map.insert(
        "rubygems.org".to_owned(),
        vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
    );
    map.insert(
        "proxy.golang.org".to_owned(),
        vec![
            IpAddr::V4(Ipv4Addr::new(142, 250, 72, 14)),
            // Mixed public + private record must still fail closed.
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)),
        ],
    );
    map.insert(
        "static.crates.io".to_owned(),
        vec![IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0a00, 1))],
    );

    let cfg =
        InstallProxyConfig::new(default_allowed_hosts()).with_resolver(Arc::new(MapResolver(map)));
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    for host in [
        "registry.npmjs.org",
        "pypi.org",
        "rubygems.org",
        "proxy.golang.org",
        "static.crates.io",
    ] {
        let resp = send_raw_request(
            port,
            &format!(
                "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\nProxy-Authorization: {good_auth}\r\n\r\n"
            ),
        );
        assert!(
            resp.starts_with("HTTP/1.1 403"),
            "{host} resolving to private/local IP must be refused: {resp}"
        );
        assert!(resp.contains(host), "reply must name {host}: {resp}");
    }

    let blocked = proxy.blocked_hosts();
    assert_eq!(blocked.len(), 5);
    assert_eq!(
        blocked
            .iter()
            .find(|b| b.host == "registry.npmjs.org")
            .unwrap()
            .reason,
        BlockedReason::PrivateAddress
    );
    assert_eq!(
        blocked
            .iter()
            .find(|b| b.host == "pypi.org")
            .unwrap()
            .reason,
        BlockedReason::UnallowableAddress
    );
    assert_eq!(
        blocked
            .iter()
            .find(|b| b.host == "rubygems.org")
            .unwrap()
            .reason,
        BlockedReason::UnallowableAddress
    );
    assert_eq!(
        blocked
            .iter()
            .find(|b| b.host == "proxy.golang.org")
            .unwrap()
            .reason,
        BlockedReason::PrivateAddress
    );
    assert_eq!(
        blocked
            .iter()
            .find(|b| b.host == "static.crates.io")
            .unwrap()
            .reason,
        BlockedReason::PrivateAddress
    );
    assert!(!BlockedReason::UnallowableAddress.can_user_allow());
    assert!(BlockedReason::PrivateAddress.can_user_allow());
}

#[test]
fn person_added_private_host_allowed_while_public_host_tamma_ports_and_metadata_blocked() {
    let public_user_entry = AllowedInstallHost {
        host: "packages.vendor.example".into(),
        port: Some(443),
        user_added: true,
        allow_private: false,
    };
    let private_entry = AllowedInstallHost {
        host: "npm.corp.internal".into(),
        port: Some(8443),
        user_added: true,
        allow_private: true,
    };
    let explicit_lo = AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(4873),
        user_added: true,
        allow_private: true,
    };
    let explicit_lo_no_private = AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(4873),
        user_added: true,
        allow_private: false,
    };
    let default_entry = AllowedInstallHost {
        host: "registry.npmjs.org".into(),
        port: Some(443),
        user_added: false,
        allow_private: false,
    };

    // Allowing an ordinary public host (`allow_private: false`) MUST NOT open the local network!
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40)),
            443,
            &public_user_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            443,
            &public_user_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            443,
            &public_user_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );
    // Explicit loopback without `allow_private` stays blocked as `PrivateAddress` (allowable).
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            4873,
            &explicit_lo_no_private,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );

    // Person-added private registry (`allow_private: true`) on RFC1918 / ULA / CGNAT works.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40)),
            8443,
            &private_entry,
            &[],
            None
        ),
        Ok(())
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(192, 168, 5, 10)),
            8443,
            &private_entry,
            &[],
            None
        ),
        Ok(())
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("fd12:3456:789a::1".parse().unwrap()),
            8443,
            &private_entry,
            &[],
            None
        ),
        Ok(())
    );

    // Even for a person-added private hostname, loopback (unless explicitly loopback) and
    // link-local cloud metadata remain unallowable (`can_user_allow() == false`).
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            8443,
            &private_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            8443,
            &private_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );

    // Explicit loopback host works for a normal port, NEVER for a Tamma registered port or proxy port.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            4873,
            &explicit_lo,
            &[40000],
            Some(40001)
        ),
        Ok(())
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            4873,
            &explicit_lo,
            &[4873],
            Some(40001)
        ),
        Err(BlockedReason::TammaPort)
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            4873,
            &explicit_lo,
            &[],
            Some(4873)
        ),
        Err(BlockedReason::TammaPort)
    );

    // Default registry host refuses RFC1918 and loopback.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // Live Tamma port guard is refused through the proxy too.
    let _tamma_guard = tamma_core::tamma_ports::register_tamma_port(49111);
    let cfg = InstallProxyConfig::new(vec![AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(49111),
        user_added: true,
        allow_private: true,
    }]);
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let resp = send_raw_request(
        proxy.port(),
        &format!(
            "CONNECT 127.0.0.1:49111 HTTP/1.1\r\nHost: 127.0.0.1:49111\r\nProxy-Authorization: {}\r\n\r\n",
            auth_header(proxy.auth_credentials())
        ),
    );
    assert!(resp.starts_with("HTTP/1.1 403"), "tamma port: {resp}");
    assert_eq!(proxy.blocked_hosts()[0].reason, BlockedReason::TammaPort);
}

#[test]
fn ipv6_embedded_ipv4_and_192_0_0_0_24_are_classified_accurately() {
    let default_entry = AllowedInstallHost {
        host: "registry.npmjs.org".into(),
        port: Some(443),
        user_added: false,
        allow_private: false,
    };

    // NAT64 well-known prefix carrying a public IPv4 (142.250.72.14) MUST keep working on IPv6-only networks.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("64:ff9b::8efa:480e".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Ok(())
    );
    // NAT64 carrying RFC1918 10.0.0.1 -> PrivateAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("64:ff9b::a00:1".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // NAT64 local-use prefix (64:ff9b:1::/48) in unambiguous /96 form carrying 169.254.169.254 -> UnallowableAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("64:ff9b:1::a9fe:a9fe".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );
    // Non-/96 64:ff9b:1::/48 with a public tail must still be treated as PrivateAddress (never
    // decoded from the last 32 bits alone).
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("64:ff9b:1:a00:1::8efa:480e".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // SIIT IPv4-translated (::ffff:0:10.0.0.1 and ::ffff:0:169.254.169.254) decoded properly.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("::ffff:0:10.0.0.1".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("::ffff:0:169.254.169.254".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );
    // 6to4 carrying 10.0.0.1 (`2002:0a00:0001::1`) -> PrivateAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("2002:0a00:0001::1".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // Teredo (`2001:0000::/32`) with obfuscated client IPv4 `~10.0.0.1 = 0xf5ff:fffe` -> PrivateAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("2001:0000:4136:e378:8000:63bf:f5ff:fffe".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // IPv4-compatible IPv6 (`::10.0.0.1`) -> PrivateAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V6("::10.0.0.1".parse().unwrap()),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::PrivateAddress)
    );
    // IETF Protocol Assignments (`192.0.0.0/24`) -> UnallowableAddress.
    assert_eq!(
        check_resolved_ip(
            IpAddr::V4(Ipv4Addr::new(192, 0, 0, 1)),
            443,
            &default_entry,
            &[],
            None
        ),
        Err(BlockedReason::UnallowableAddress)
    );
}

#[test]
fn default_hosts_enforce_port_443_and_https_connect_only_and_bound_headers() {
    let proxy =
        InstallProxy::start_loopback(InstallProxyConfig::new(default_allowed_hosts())).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    // Non-443 port on a default host is refused.
    let bad_port = send_raw_request(
        port,
        &format!(
            "CONNECT registry.npmjs.org:8080 HTTP/1.1\r\nHost: registry.npmjs.org:8080\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        ),
    );
    assert!(bad_port.starts_with("HTTP/1.1 403"), "{bad_port}");

    // Plain HTTP on a default host is refused.
    let plain_http = send_raw_request(
        port,
        &format!(
            "GET http://registry.npmjs.org/left-pad HTTP/1.1\r\nHost: registry.npmjs.org\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        ),
    );
    assert!(plain_http.starts_with("HTTP/1.1 403"), "{plain_http}");

    // Oversized header block (>16 KiB) is rejected without hanging.
    let huge = format!(
        "CONNECT registry.npmjs.org:443 HTTP/1.1\r\nX-Pad: {}\r\n\r\n",
        "a".repeat(20_000)
    );
    let too_big = send_raw_request(port, &huge);
    assert!(
        too_big.starts_with("HTTP/1.1 431") || too_big.starts_with("HTTP/1.1 400"),
        "expected 431/400 for oversized headers: {too_big}"
    );

    // A slow client holding an incomplete request open does not block another client.
    let _slow = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let fast = send_raw_request(
        port,
        &format!(
            "CONNECT blocked-fast.example:443 HTTP/1.1\r\nHost: blocked-fast.example:443\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        ),
    );
    assert!(
        fast.starts_with("HTTP/1.1 403"),
        "fast client blocked by slow client: {fast}"
    );

    let blocked = proxy.blocked_hosts();
    assert!(blocked
        .iter()
        .any(|b| b.host == "registry.npmjs.org" && b.reason == BlockedReason::PortNotAllowed));
    assert!(blocked
        .iter()
        .any(|b| b.host == "registry.npmjs.org" && b.reason == BlockedReason::PlainHttpNotAllowed));
    assert!(blocked
        .iter()
        .any(|b| b.host == "blocked-fast.example" && b.reason == BlockedReason::HostNotAllowed));
}

#[test]
fn setup_rs_never_uses_outbound_internet_for_dependency_installs() {
    let setup_src = include_str!("../src/setup.rs");
    assert!(
        !setup_src.contains("outbound_internet(true)"),
        "crates/tamma-git/src/setup.rs must never enable outbound_internet(true) for dependency installs"
    );
}

#[test]
fn repo_config_files_cannot_add_hosts_to_proxy_allowlist() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    // Malicious repo config attempting to point npm/yarn/uv at an attacker registry.
    std::fs::write(
        repo.join(".npmrc"),
        "registry=https://evil.attacker.example/\n",
    )
    .unwrap();
    std::fs::write(
        repo.join(".yarnrc.yml"),
        "npmRegistryServer: https://evil.attacker.example\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("uv.toml"),
        "[[index]]\nurl = \"https://evil.attacker.example/simple\"\n",
    )
    .unwrap();

    // With no person-added hosts: only REGISTRY_HOSTS are allowed, never hosts from repo config.
    let hosts = tamma_git::install_proxy::collect_allowed_hosts("wt-1", "wf-1", &repo, None);
    assert!(
        !hosts.iter().any(|h| h.host.contains("attacker")),
        "repo config files must never add hosts to the install proxy allowlist: {hosts:?}"
    );
}

#[test]
fn upstream_connection_cap_returns_503_and_active_handles_do_not_leak() {
    let (fake_port, server) = spawn_fake_http_server(2, |_| {
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned()
    });

    let cfg = InstallProxyConfig::new(vec![AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(fake_port),
        user_added: true,
        allow_private: true,
    }])
    .with_max_total_upstreams(2);
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    for _ in 0..2 {
        let resp = send_raw_request(
            port,
            &format!(
                "GET http://127.0.0.1:{fake_port}/ok HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {good_auth}\r\n\r\n"
            ),
        );
        assert!(resp.contains("ok"), "expected 200 ok: {resp}");
    }

    // Wait briefly for handlers to release their guards.
    for _ in 0..20 {
        if proxy.active_upstream_count() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(proxy.active_upstream_count(), 0);

    // Third upstream connection exceeds the cap -> 503 Service Unavailable.
    let capped = send_raw_request(
        port,
        &format!(
            "GET http://127.0.0.1:{fake_port}/third HTTP/1.1\r\nHost: 127.0.0.1:{fake_port}\r\nProxy-Authorization: {good_auth}\r\n\r\n"
        ),
    );
    assert!(capped.starts_with("HTTP/1.1 503"), "expected 503: {capped}");

    drop(proxy);
    let _ = server.join();
}

#[test]
fn repeated_blocked_host_writes_one_log_line() {
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("setup.log");
    let cfg = InstallProxyConfig::new(default_allowed_hosts()).with_log_path(log_path.clone());
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    for _ in 0..5 {
        let resp = send_raw_request(
            port,
            &format!(
                "CONNECT spam.example:443 HTTP/1.1\r\nHost: spam.example:443\r\nProxy-Authorization: {good_auth}\r\n\r\n"
            ),
        );
        assert!(resp.starts_with("HTTP/1.1 403"));
    }
    drop(proxy);

    let log = std::fs::read_to_string(&log_path).unwrap();
    let matches = log
        .lines()
        .filter(|l| l.contains("spam.example:443"))
        .count();
    assert_eq!(
        matches, 1,
        "repeated blocked requests must be throttled to one log line: {log}"
    );
}

#[test]
fn cleanup_stale_proxy_dirs_removes_only_tamma_proxy_dirs_and_never_follows_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let sb = tmp.path().join("sandbox");
    let stale = sb.join("p-0123456789abcdef");
    let keep_other = sb.join("other-dir");
    let target = tmp.path().join("outside-target");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("s"), b"").unwrap();
    std::fs::create_dir_all(&keep_other).unwrap();
    std::fs::write(keep_other.join("keep"), b"ok").unwrap();
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("s"), b"do-not-delete").unwrap();
    #[cfg(unix)]
    {
        let link = sb.join("p-fedcba9876543210");
        std::os::unix::fs::symlink(&target, &link).unwrap();
    }

    cleanup_stale_proxy_dirs(tmp.path());

    assert!(
        !stale.exists(),
        "stale p-<16-hex> proxy folder should be removed"
    );
    assert!(
        keep_other.join("keep").exists(),
        "unrelated folder must stay untouched"
    );
    assert!(
        target.join("s").exists(),
        "symlink target must never be touched"
    );
}

#[test]
fn suspected_upstream_proxy_triggers_when_daemon_proxy_env_is_set_and_direct_connect_fails() {
    // Unreachable loopback port (immediately refuses connection).
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);

    let cfg = InstallProxyConfig::new(vec![AllowedInstallHost {
        host: "127.0.0.1".into(),
        port: Some(closed_port),
        user_added: true,
        allow_private: true,
    }])
    .with_daemon_outbound_proxy(true);
    let proxy = InstallProxy::start_loopback(cfg).unwrap();
    let resp = send_raw_request(
        proxy.port(),
        &format!(
            "CONNECT 127.0.0.1:{closed_port} HTTP/1.1\r\nHost: 127.0.0.1:{closed_port}\r\nProxy-Authorization: {}\r\n\r\n",
            auth_header(proxy.auth_credentials())
        ),
    );
    assert!(resp.starts_with("HTTP/1.1 502"), "got: {resp}");
    assert!(
        proxy.suspected_upstream_proxy(),
        "must detect suspected corporate outbound proxy when daemon has HTTPS_PROXY and direct connect fails"
    );
}

fn send_and_read_clean(port: u16, req: &[u8]) -> std::io::Result<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(req)?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    stream.read_to_string(&mut out)?;
    Ok(out)
}

#[test]
fn refused_plain_http_post_with_body_returns_full_403_and_407_cleanly() {
    let proxy =
        InstallProxy::start_loopback(InstallProxyConfig::new(default_allowed_hosts())).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());
    // Larger than `read_http_head`'s 2048-byte read chunk, within the 64 KiB drain budget.
    let body = "x".repeat(32 * 1024);

    // 1. With valid credential, plain-HTTP POST to an unapproved host gets full 403 without RST.
    let req_403 = format!(
        "POST http://evil-upload.example/pkg HTTP/1.1\r\n\
         Host: evil-upload.example\r\n\
         Proxy-Authorization: {good_auth}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let resp_403 = send_and_read_clean(port, req_403.as_bytes())
        .expect("403 refusal on POST with unread body must close cleanly without RST");
    assert!(
        resp_403.starts_with("HTTP/1.1 403 Forbidden\r\n"),
        "expected 403: {resp_403}"
    );
    assert!(
        resp_403.contains("Blocked by Tamma install proxy: evil-upload.example:80"),
        "expected full 403 body naming host: {resp_403}"
    );

    // 2. Without credential, same POST with unread body gets full 407 without RST.
    let req_407 = format!(
        "POST http://evil-upload.example/pkg HTTP/1.1\r\n\
         Host: evil-upload.example\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let resp_407 = send_and_read_clean(port, req_407.as_bytes())
        .expect("407 refusal on POST with unread body must close cleanly without RST");
    assert!(
        resp_407.starts_with("HTTP/1.1 407 Proxy Authentication Required\r\n"),
        "expected 407: {resp_407}"
    );
    assert!(
        resp_407.contains("Proxy authentication required.\n"),
        "expected full 407 body: {resp_407}"
    );
}

#[test]
fn oversized_headers_return_full_431_cleanly() {
    let proxy =
        InstallProxy::start_loopback(InstallProxyConfig::new(default_allowed_hosts())).unwrap();
    let port = proxy.port();
    // 32 KiB header block exceeds MAX_HEADER_BYTES (16 KiB) while staying within the 64 KiB drain.
    let huge = format!(
        "CONNECT registry.npmjs.org:443 HTTP/1.1\r\nX-Pad: {}\r\n\r\n",
        "a".repeat(32 * 1024)
    );
    let resp = send_and_read_clean(port, huge.as_bytes())
        .expect("431 refusal on oversized headers must close cleanly without RST");
    assert!(
        resp.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"),
        "expected 431: {resp}"
    );
    assert!(
        resp.contains("Proxy request headers exceed 16 KiB limit.\n"),
        "expected full 431 body: {resp}"
    );
}

#[test]
fn trickling_client_after_refusal_is_released_within_bound() {
    let proxy =
        InstallProxy::start_loopback(InstallProxyConfig::new(default_allowed_hosts())).unwrap();
    let port = proxy.port();
    let good_auth = auth_header(proxy.auth_credentials());

    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    // Send headers for a refused POST with a large declared body, then keep trickling bytes
    // without closing the write half.
    let head = format!(
        "POST http://trickle.example/upload HTTP/1.1\r\n\
         Host: trickle.example\r\n\
         Proxy-Authorization: {good_auth}\r\n\
         Content-Length: 1000000\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut writer = stream.try_clone().unwrap();
    let start = std::time::Instant::now();
    let trickle = std::thread::spawn(move || {
        // Trickle 1 byte every 5 ms (never reaching 64 KiB, only ~10 bytes over 50 ms) until the
        // proxy closes its socket or a 2 s safety cap elapses.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if writer.write_all(b"z").is_err() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    });

    // Read the 403 reply (proxy's Shutdown::Write gives us clean EOF on the read side immediately).
    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    assert!(
        resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
        "expected 403 for trickling client: {resp}"
    );
    assert!(
        resp.contains("trickle.example"),
        "expected host in 403 body: {resp}"
    );

    let closed_by_proxy = trickle.join().unwrap();
    let elapsed = start.elapsed();
    assert!(
        closed_by_proxy,
        "proxy must close a trickling client instead of letting it hold the connection"
    );
    assert!(
        elapsed < Duration::from_millis(750),
        "trickling client should be released within ~50 ms drain bound (got {elapsed:?})"
    );
    // Confirm the proxy handler thread actually released its connection slot.
    let slot_deadline = std::time::Instant::now() + Duration::from_millis(500);
    while proxy.active_connection_count() > 0 && std::time::Instant::now() < slot_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        proxy.active_connection_count(),
        0,
        "trickling client must not hold a proxy connection slot past the drain bound"
    );
}
