//! Ports a run's own processes listen on (B8): a request to loopback counts as local only on
//! one of these.
//!
//! A port belongs to the run when the listening process descends from this daemon and works in
//! the run folder or its scratch folder. Anything else (another run's server, a database the
//! person started, a LAN address) is not the run's. Listing fails closed: no tool, an error, or
//! an unsupported platform gives no ports, so the request asks.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

/// Fixed system locations only: never a tool found through `PATH` or the project.
#[cfg(unix)]
const LSOF: &[&str] = &["/usr/sbin/lsof", "/usr/bin/lsof"];
#[cfg(unix)]
const PS: &[&str] = &["/bin/ps", "/usr/bin/ps"];

/// Whether a command names a loopback address at all; the port lookup runs only then.
pub fn mentions_loopback(command: &str) -> bool {
    command.contains("localhost") || command.contains("127.") || command.contains("[::1]")
}

/// TCP ports that processes started by this daemon listen on, from inside `root` or `scratch`.
pub fn listening(root: &Path, scratch: Option<&Path>) -> Vec<u16> {
    #[cfg(unix)]
    {
        listening_unix(root, scratch)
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

#[cfg(unix)]
fn listening_unix(root: &Path, scratch: Option<&Path>) -> Vec<u16> {
    let Some(lsof) = tool(LSOF) else {
        return Vec::new();
    };
    let Ok(out) = Command::new(lsof)
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpn"])
        .env_clear()
        .output()
    else {
        return Vec::new();
    };
    let me = std::process::id();
    let mut ports = Vec::new();
    for (pid, port) in parse_listeners(&String::from_utf8_lossy(&out.stdout)) {
        if ports.contains(&port) {
            continue;
        }
        if descends_from(pid, me) && cwd_of(lsof, pid).is_some_and(|c| inside(&c, root, scratch)) {
            ports.push(port);
        }
    }
    ports
}

/// `(pid, port)` pairs from `lsof -F pn` output: a `p<pid>` line, then `n<addr>:<port>` lines.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_listeners(text: &str) -> Vec<(u32, u16)> {
    let mut pid = None;
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
        } else if let (Some(addr), Some(pid)) = (line.strip_prefix('n'), pid) {
            let Some((host, port)) = addr.rsplit_once(':') else {
                continue;
            };
            let loopback = matches!(host, "127.0.0.1" | "[::1]" | "localhost" | "*" | "[::]")
                || host.starts_with("127.");
            if let (true, Ok(port)) = (loopback, port.parse::<u16>()) {
                out.push((pid, port));
            }
        }
    }
    out
}

#[cfg(unix)]
fn descends_from(mut pid: u32, ancestor: u32) -> bool {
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
        let Ok(out) = Command::new(ps)
            .args(["-o", "ppid=", "-p", &pid.to_string()])
            .env_clear()
            .output()
        else {
            return false;
        };
        match String::from_utf8_lossy(&out.stdout).trim().parse::<u32>() {
            Ok(parent) => pid = parent,
            Err(_) => return false,
        }
    }
    false
}

#[cfg(unix)]
fn cwd_of(lsof: &str, pid: u32) -> Option<PathBuf> {
    let out = Command::new(lsof)
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .env_clear()
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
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
            vec![(10, 8787), (11, 3199), (11, 4000)]
        );
    }

    #[test]
    fn loopback_mentions() {
        assert!(mentions_loopback("curl -s http://127.0.0.1:8787/x"));
        assert!(mentions_loopback("curl localhost:3000"));
        assert!(!mentions_loopback("curl https://example.com"));
    }
}
