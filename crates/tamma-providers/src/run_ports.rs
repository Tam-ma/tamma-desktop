//! Ports a run's own processes listen on (B8): a request to loopback counts as local only on
//! one of these.
//!
//! A port belongs to the run when the listening process descends from this daemon and works in
//! the run folder or its scratch folder. Anything else (another run's server, a database the
//! person started, a LAN address) is not the run's. Listing fails closed: no tool, an error, an
//! unsupported platform, or a lookup past its time budget gives no ports, so the request asks.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

use tamma_decide::matrix::RunListenerTarget;

/// Fixed system locations only: never a tool found through `PATH` or the project.
#[cfg(unix)]
const LSOF: &[&str] = &["/usr/sbin/lsof", "/usr/bin/lsof"];
#[cfg(unix)]
const PS: &[&str] = &["/bin/ps", "/usr/bin/ps"];

/// Whether a command names a loopback address at all; the port lookup runs only then.
pub fn mentions_loopback(command: &str) -> bool {
    command.contains("localhost") || command.contains("127.") || command.contains("[::1]")
}

/// The last lookup, reused for a second: one approval asks for the ports several times.
#[cfg(unix)]
type Recent = Option<(
    PathBuf,
    Option<PathBuf>,
    std::time::Instant,
    Vec<RunListenerTarget>,
)>;
#[cfg(unix)]
static RECENT: std::sync::Mutex<Recent> = std::sync::Mutex::new(None);

/// Exact loopback `(address / family, port)` targets that processes started by this daemon
/// exclusively listen on, from inside `root` or `scratch`.
pub fn listening_targets(root: &Path, scratch: Option<&Path>) -> Vec<RunListenerTarget> {
    #[cfg(unix)]
    {
        let fresh = std::time::Duration::from_secs(1);
        if let Ok(guard) = RECENT.lock() {
            if let Some((r, s, at, targets)) = guard.as_ref() {
                if r == root && s.as_deref() == scratch && at.elapsed() < fresh {
                    return targets.clone();
                }
            }
        }
        let targets = listening_unix(root, scratch);
        if let Ok(mut guard) = RECENT.lock() {
            *guard = Some((
                root.to_path_buf(),
                scratch.map(Path::to_path_buf),
                std::time::Instant::now(),
                targets.clone(),
            ));
        }
        targets
    }
    #[cfg(not(unix))]
    {
        let _ = (root, scratch);
        Vec::new()
    }
}

#[cfg(unix)]
fn tool(candidates: &'static [&'static str]) -> Option<&'static str> {
    candidates.iter().copied().find(|p| Path::new(p).is_file())
}

/// How long one lookup may take in all. `lsof` can block for minutes on a busy machine or a
/// stalled mount; an approval must not wait on it.
#[cfg(unix)]
const LOOKUP_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Runs `cmd` and returns its standard output, or `None` when it fails to start or is still
/// running at `deadline` (it is then killed).
#[cfg(unix)]
fn output_by(mut cmd: Command, deadline: std::time::Instant) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).ok().map(|_| buf)
    });
    loop {
        match child.try_wait() {
            // `lsof` exits 1 when it finds nothing: the output decides, not the status.
            Ok(Some(_)) => return reader.join().ok().flatten(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                // Reap it off this thread: a process stuck in the kernel may take a while.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return None;
            }
        }
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundAddr {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    AnyV4,
    AnyV6,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl BoundAddr {
    fn accepts_v4(self, target: Ipv4Addr) -> bool {
        match self {
            Self::V4(ip) => ip == target,
            Self::AnyV4 | Self::AnyV6 => true,
            Self::V6(_) => false,
        }
    }

    fn accepts_v6(self, target: Ipv6Addr) -> bool {
        match self {
            Self::V6(ip) => ip == target,
            Self::AnyV6 => true,
            Self::V4(_) | Self::AnyV4 => false,
        }
    }
}

#[cfg(unix)]
fn listening_unix(root: &Path, scratch: Option<&Path>) -> Vec<RunListenerTarget> {
    let Some(lsof) = tool(LSOF) else {
        return Vec::new();
    };
    let deadline = std::time::Instant::now() + LOOKUP_BUDGET;
    let mut cmd = Command::new(lsof);
    cmd.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"]);
    let Some(out) = output_by(cmd, deadline) else {
        return Vec::new();
    };
    let me = std::process::id();
    let entries = parse_listeners(&String::from_utf8_lossy(&out));
    let mut owned_pids: BTreeSet<u32> = BTreeSet::new();
    let mut checked_pids: BTreeSet<u32> = BTreeSet::new();
    for &(pid, _, _) in &entries {
        if checked_pids.insert(pid)
            && descends_from(pid, me, deadline)
            && cwd_of(lsof, pid, deadline).is_some_and(|c| inside(&c, root, scratch))
        {
            owned_pids.insert(pid);
        }
    }
    targets_from_listeners(&entries, |pid| owned_pids.contains(&pid))
}

#[cfg_attr(not(unix), allow(dead_code))]
fn targets_from_listeners(
    entries: &[(u32, BoundAddr, u16)],
    is_run_pid: impl Fn(u32) -> bool,
) -> Vec<RunListenerTarget> {
    let mut ports: BTreeSet<u16> = BTreeSet::new();
    let mut v4_addrs: BTreeSet<(Ipv4Addr, u16)> = BTreeSet::new();
    for &(_, addr, port) in entries {
        ports.insert(port);
        if let BoundAddr::V4(ip) = addr {
            v4_addrs.insert((ip, port));
        } else {
            v4_addrs.insert((Ipv4Addr::LOCALHOST, port));
        }
    }

    let mut targets = Vec::new();
    for &(ip, port) in &v4_addrs {
        let matching: Vec<u32> = entries
            .iter()
            .filter(|(_, a, p)| *p == port && a.accepts_v4(ip))
            .map(|(pid, _, _)| *pid)
            .collect();
        if !matching.is_empty() && matching.iter().all(|&pid| is_run_pid(pid)) {
            targets.push(RunListenerTarget::V4(ip, port));
        }
    }
    for &port in &ports {
        let matching_v6: Vec<u32> = entries
            .iter()
            .filter(|(_, a, p)| *p == port && a.accepts_v6(Ipv6Addr::LOCALHOST))
            .map(|(pid, _, _)| *pid)
            .collect();
        if !matching_v6.is_empty() && matching_v6.iter().all(|&pid| is_run_pid(pid)) {
            targets.push(RunListenerTarget::V6(Ipv6Addr::LOCALHOST, port));
        }
        let matching_localhost: Vec<u32> = entries
            .iter()
            .filter(|(_, a, p)| {
                *p == port
                    && (a.accepts_v4(Ipv4Addr::LOCALHOST) || a.accepts_v6(Ipv6Addr::LOCALHOST))
            })
            .map(|(pid, _, _)| *pid)
            .collect();
        if !matching_localhost.is_empty() && matching_localhost.iter().all(|&pid| is_run_pid(pid)) {
            targets.push(RunListenerTarget::Localhost(port));
        }
    }
    targets
}

/// `(pid, bound_addr, port)` entries from `lsof -F pn` output: a `p<pid>` line, then `n<addr>:<port>` lines.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_listeners(text: &str) -> Vec<(u32, BoundAddr, u16)> {
    let mut pid = None;
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
        } else if let (Some(addr), Some(pid)) = (line.strip_prefix('n'), pid) {
            let Some((host, port)) = addr.rsplit_once(':') else {
                continue;
            };
            let Ok(port) = port.parse::<u16>() else {
                continue;
            };
            let bound = match host {
                "*" => Some(BoundAddr::AnyV4),
                "[::]" | "[::0]" => Some(BoundAddr::AnyV6),
                "localhost" => Some(BoundAddr::V4(Ipv4Addr::LOCALHOST)),
                _ if host.starts_with('[') && host.ends_with(']') => host[1..host.len() - 1]
                    .parse::<Ipv6Addr>()
                    .ok()
                    .filter(|ip| ip.is_loopback() || ip.is_unspecified())
                    .map(|ip| {
                        if ip.is_unspecified() {
                            BoundAddr::AnyV6
                        } else {
                            BoundAddr::V6(ip)
                        }
                    }),
                _ => host.parse::<IpAddr>().ok().and_then(|ip| match ip {
                    IpAddr::V4(v4) if v4.is_unspecified() => Some(BoundAddr::AnyV4),
                    IpAddr::V4(v4) if v4.is_loopback() => Some(BoundAddr::V4(v4)),
                    IpAddr::V6(v6) if v6.is_unspecified() => Some(BoundAddr::AnyV6),
                    IpAddr::V6(v6) if v6.is_loopback() => Some(BoundAddr::V6(v6)),
                    _ => None,
                }),
            };
            if let Some(bound) = bound {
                out.push((pid, bound, port));
            }
        }
    }
    out
}

#[cfg(unix)]
fn descends_from(mut pid: u32, ancestor: u32, deadline: std::time::Instant) -> bool {
    let Some(ps) = tool(PS) else {
        return false;
    };
    for _ in 0..64 {
        if pid == ancestor {
            return true;
        }
        if pid <= 1 {
            return false;
        }
        let mut cmd = Command::new(ps);
        cmd.args(["-o", "ppid=", "-p", &pid.to_string()]);
        let Some(out) = output_by(cmd, deadline) else {
            return false;
        };
        match String::from_utf8_lossy(&out).trim().parse::<u32>() {
            Ok(parent) => pid = parent,
            Err(_) => return false,
        }
    }
    false
}

#[cfg(unix)]
fn cwd_of(lsof: &str, pid: u32, deadline: std::time::Instant) -> Option<PathBuf> {
    let mut cmd = Command::new(lsof);
    cmd.args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"]);
    let out = output_by(cmd, deadline)?;
    String::from_utf8_lossy(&out)
        .lines()
        .find_map(|l| l.strip_prefix('n'))
        .map(PathBuf::from)
}

#[cfg_attr(not(unix), allow(dead_code))]
fn inside(dir: &Path, root: &Path, scratch: Option<&Path>) -> bool {
    let dir = tamma_core::paths::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.starts_with(root) || scratch.is_some_and(|s| dir.starts_with(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_listeners_count() {
        let text = "p10\nn127.0.0.1:8787\nn192.168.1.5:9000\np11\nn[::1]:3199\nn*:4000\n";
        assert_eq!(
            parse_listeners(text),
            vec![
                (10, BoundAddr::V4(Ipv4Addr::LOCALHOST), 8787),
                (11, BoundAddr::V6(Ipv6Addr::LOCALHOST), 3199),
                (11, BoundAddr::AnyV4, 4000),
            ]
        );
        // Split dual-stack: PID 10 (run) on 127.0.0.1:3000, PID 99 (other) on [::1]:3000.
        let split = parse_listeners("p10\nn127.0.0.1:3000\np99\nn[::1]:3000\n");
        let targets = targets_from_listeners(&split, |pid| pid == 10);
        assert!(targets.contains(&RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 3000)));
        assert!(!targets.contains(&RunListenerTarget::V6(Ipv6Addr::LOCALHOST, 3000)));
        assert!(!targets.contains(&RunListenerTarget::Localhost(3000)));
    }

    /// A lookup that hangs (a stalled `lsof`) is cut off at its deadline: the approval does not
    /// wait on it, and no port counts.
    #[cfg(unix)]
    #[test]
    fn a_hung_lookup_stops_at_its_deadline() {
        let started = std::time::Instant::now();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30");
        let out = output_by(cmd, started + std::time::Duration::from_millis(200));
        assert!(out.is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let mut echo = Command::new("/bin/echo");
        echo.arg("p1");
        let out = output_by(echo, std::time::Instant::now() + LOOKUP_BUDGET);
        assert_eq!(out.as_deref(), Some(&b"p1\n"[..]));
    }

    #[test]
    fn loopback_mentions() {
        assert!(mentions_loopback("curl -s http://127.0.0.1:8787/x"));
        assert!(mentions_loopback("curl localhost:3000"));
        assert!(!mentions_loopback("curl https://example.com"));
    }
}
