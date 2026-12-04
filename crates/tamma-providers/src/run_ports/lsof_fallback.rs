//! Fixed-path `/usr/sbin/lsof` fallback probe.
//!
//! Never resolves `lsof` or `ps` through `PATH`, the project, or the worktree.
//! `lsof` is ONLY `/usr/sbin/lsof`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Instant;

/// Fixed absolute system path for `lsof` (never PATH, never `/usr/bin/lsof`).
#[cfg(unix)]
pub(super) const LSOF_PATH: &str = "/usr/sbin/lsof";
/// Fixed absolute system path for `ps` used only when native process metadata is unavailable.
#[cfg(unix)]
const PS_PATH: &str = "/bin/ps";

/// Parses `lsof -nP -iTCP -sTCP:LISTEN -Fpnt` output into `(pid, local_addr, port)` triples.
///
/// Format:
/// - `p<pid>` selects the current process
/// - `tIPv4` / `tIPv6` selects the current socket family
/// - `n<host>:<port>` names the bound address (`*` becomes `0.0.0.0` for `tIPv4` or `::` for
///   `tIPv6` / unknown family so dual-stack wildcards fail safe).
pub fn parse_lsof_listeners(text: &str) -> Vec<(u32, IpAddr, u16)> {
    let mut pid: Option<u32> = None;
    let mut is_v6: Option<bool> = None;
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
            is_v6 = None;
        } else if let Some(t) = line.strip_prefix('t') {
            is_v6 = match t {
                "IPv4" => Some(false),
                "IPv6" => Some(true),
                _ => None,
            };
        } else if let (Some(addr_str), Some(pid)) = (line.strip_prefix('n'), pid) {
            let Some((host, port_s)) = addr_str.rsplit_once(':') else {
                continue;
            };
            let Ok(port) = port_s.parse::<u16>() else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let ip = if host == "*" {
                match is_v6 {
                    Some(false) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    // Unknown or IPv6 wildcard: treat as `[::]` (accepts both v4 and v6 under the
                    // dual-stack rule).
                    Some(true) | None => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                }
            } else if let Some(v6_inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            {
                let clean = v6_inner.split_once('%').map_or(v6_inner, |(a, _)| a);
                match clean.parse::<Ipv6Addr>() {
                    Ok(v6) => IpAddr::V6(v6),
                    Err(_) => continue,
                }
            } else if host.eq_ignore_ascii_case("localhost") {
                match is_v6 {
                    Some(true) => IpAddr::V6(Ipv6Addr::LOCALHOST),
                    _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
                }
            } else if let Ok(v4) = host.parse::<Ipv4Addr>() {
                IpAddr::V4(v4)
            } else if let Ok(v6) = host.parse::<Ipv6Addr>() {
                IpAddr::V6(v6)
            } else {
                continue;
            };
            out.push((pid, ip, port));
        }
    }
    out
}

/// Runs `cmd` with a cleared environment and returns its standard output, or `None` when it fails
/// to start or is still running at `deadline` (in which case it is killed and reaped off-thread).
#[cfg(unix)]
pub(super) fn output_by(mut cmd: Command, deadline: Instant) -> Option<Vec<u8>> {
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
            // `lsof` exits 1 when it finds nothing: the output decides, not the exit status.
            Ok(Some(_)) => return reader.join().ok().flatten(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return None;
            }
        }
    }
}

#[cfg(unix)]
fn cwd_of_lsof(pid: u32, deadline: Instant) -> Option<PathBuf> {
    let mut cmd = Command::new(LSOF_PATH);
    cmd.args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"]);
    let out = output_by(cmd, deadline)?;
    String::from_utf8_lossy(&out)
        .lines()
        .find_map(|l| l.strip_prefix('n'))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[cfg(unix)]
fn exe_of_lsof(pid: u32, deadline: Instant) -> Option<PathBuf> {
    let mut cmd = Command::new(LSOF_PATH);
    cmd.args(["-n", "-P", "-a", "-p", &pid.to_string(), "-d", "txt", "-Fn"]);
    let out = output_by(cmd, deadline)?;
    String::from_utf8_lossy(&out)
        .lines()
        .find_map(|l| l.strip_prefix('n'))
        .filter(|s| s.starts_with('/'))
        .map(PathBuf::from)
}

#[cfg(unix)]
pub(super) fn process_info_ps(pid: u32, deadline: Instant) -> Option<super::ProcessInfo> {
    if !Path::new(PS_PATH).is_file() {
        return None;
    }
    let mut cmd = Command::new(PS_PATH);
    cmd.args(["-o", "ppid=,uid=", "-p", &pid.to_string()]);
    let out = output_by(cmd, deadline)?;
    let text = String::from_utf8_lossy(&out);
    let mut cols = text.split_whitespace();
    let ppid = cols.next()?.parse::<u32>().ok()?;
    let uid = cols.next().and_then(|s| s.parse::<u32>().ok());
    let cwd = if Path::new(LSOF_PATH).is_file() {
        cwd_of_lsof(pid, deadline)
    } else {
        None
    };
    let exe = if Path::new(LSOF_PATH).is_file() {
        exe_of_lsof(pid, deadline)
    } else {
        None
    };
    Some(super::ProcessInfo {
        pid,
        ppid,
        uid,
        // `ps` fallback has no monotonic kernel start time; ancestry check fails closed if the
        // anchor requires start-time verification.
        start_time: None,
        exe,
        cwd,
    })
}

/// Runs `/usr/sbin/lsof` within `deadline` (2 s budget) and enriches each listening PID with
/// native process info where available, else `/bin/ps` + `/usr/sbin/lsof`.
#[cfg(unix)]
pub(super) fn snapshot(deadline: Instant) -> super::ProbeSnapshot {
    use super::{IdentBackend, IdentResult, ListenerRecord, ProbeSnapshot};
    use std::collections::HashMap;

    if !Path::new(LSOF_PATH).is_file() {
        return ProbeSnapshot {
            backend: IdentBackend::Lsof,
            result: IdentResult::Error,
            listeners: Vec::new(),
            processes: HashMap::new(),
        };
    }

    let mut cmd = Command::new(LSOF_PATH);
    cmd.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpnt"]);
    let Some(out) = output_by(cmd, deadline) else {
        let timed_out = Instant::now() >= deadline;
        return ProbeSnapshot {
            backend: IdentBackend::Lsof,
            result: if timed_out {
                IdentResult::Timeout
            } else {
                IdentResult::Error
            },
            listeners: Vec::new(),
            processes: HashMap::new(),
        };
    };

    let parsed = parse_lsof_listeners(&String::from_utf8_lossy(&out));
    let mut processes = HashMap::new();
    let mut listeners = Vec::new();

    for (pid, addr, port) in parsed {
        if Instant::now() >= deadline {
            return ProbeSnapshot {
                backend: IdentBackend::Lsof,
                result: IdentResult::Timeout,
                listeners: Vec::new(),
                processes: HashMap::new(),
            };
        }
        let info = processes
            .entry(pid)
            .or_insert_with(|| {
                #[cfg(target_os = "macos")]
                if let Some(p) = super::macos_libproc::process_info(pid) {
                    return p;
                }
                #[cfg(target_os = "linux")]
                if let Some(p) = super::linux_procfs::process_info(pid) {
                    return p;
                }
                process_info_ps(pid, deadline).unwrap_or(super::ProcessInfo {
                    pid,
                    ppid: 0,
                    uid: None,
                    start_time: None,
                    exe: None,
                    cwd: None,
                })
            })
            .clone();
        listeners.push(ListenerRecord {
            local_addr: addr,
            port,
            pid,
            process: Some(info),
        });
    }

    ProbeSnapshot {
        backend: IdentBackend::Lsof,
        result: IdentResult::Ok,
        listeners,
        processes,
    }
}
