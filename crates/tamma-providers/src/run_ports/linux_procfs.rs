//! Linux `/proc` listener and process probe (100% safe Rust).
//!
//! Reads `/proc/self/net/tcp` and `/proc/self/net/tcp6` (state `0A` = `TCP_LISTEN`), maps
//! socket inodes via `/proc/<pid>/fd/*`, and gathers process metadata from `/proc/<pid>/exe`,
//! `/proc/<pid>/cwd`, `/proc/<pid>/stat` (ppid = field 4, starttime = field 22), and
//! `/proc/<pid>/status` (`Uid:`).
//!
//! All parsers are compiled unconditionally so they can be verified on macOS and Windows with
//! captured Linux `/proc` fixtures.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::ProcStartTime;

/// Parses `/proc/self/net/tcp` into `(local_addr, port, inode)` triples for `TCP_LISTEN` (`0A`)
/// entries only.
pub fn parse_proc_net_tcp(text: &str) -> Vec<(IpAddr, u16, u64)> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        // State 0A is TCP_LISTEN.
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((hex_ip, hex_port)) = cols[1].split_once(':') else {
            continue;
        };
        if hex_ip.len() != 8 {
            continue;
        }
        let Ok(raw_ip) = u32::from_str_radix(hex_ip, 16) else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(hex_port, 16) else {
            continue;
        };
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        if port == 0 || inode == 0 {
            continue;
        }
        let bytes = raw_ip.to_ne_bytes();
        out.push((IpAddr::V4(Ipv4Addr::from(bytes)), port, inode));
    }
    out
}

/// Parses `/proc/self/net/tcp6` into `(local_addr, port, inode)` triples for `TCP_LISTEN` (`0A`)
/// entries only.
pub fn parse_proc_net_tcp6(text: &str) -> Vec<(IpAddr, u16, u64)> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((hex_ip, hex_port)) = cols[1].split_once(':') else {
            continue;
        };
        if hex_ip.len() != 32 {
            continue;
        }
        let mut octets = [0u8; 16];
        let mut ok = true;
        for word_idx in 0..4 {
            let chunk = &hex_ip[word_idx * 8..(word_idx + 1) * 8];
            let Ok(word) = u32::from_str_radix(chunk, 16) else {
                ok = false;
                break;
            };
            octets[word_idx * 4..(word_idx + 1) * 4].copy_from_slice(&word.to_ne_bytes());
        }
        if !ok {
            continue;
        }
        let Ok(port) = u16::from_str_radix(hex_port, 16) else {
            continue;
        };
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        if port == 0 || inode == 0 {
            continue;
        }
        out.push((IpAddr::V6(Ipv6Addr::from(octets)), port, inode));
    }
    out
}

/// Parses `/proc/<pid>/stat` for `(ppid, starttime)` (field 4 and field 22).
///
/// Uses `rfind(')')` so executable names containing spaces or parentheses cannot shift field
/// positions.
pub fn parse_proc_stat(text: &str) -> Option<(u32, ProcStartTime)> {
    let rparen = text.rfind(')')?;
    let after = text.get(rparen + 1..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    // Field 3 (`state`) is `fields[0]`; field 4 (`ppid`) is `fields[1]`;
    // field 22 (`starttime`, clock ticks since boot) is `fields[19]`.
    let ppid = fields.get(1)?.parse::<u32>().ok()?;
    let starttime = fields.get(19)?.parse::<u64>().ok()?;
    Some((ppid, ProcStartTime(starttime)))
}

/// Parses effective UID (second column of `Uid:`) from `/proc/<pid>/status`.
pub fn parse_proc_status_uid(text: &str) -> Option<u32> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut cols = rest.split_whitespace();
            let real = cols.next()?.parse::<u32>().ok()?;
            let eff = cols
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(real);
            return Some(eff);
        }
    }
    None
}

/// Extracts the socket inode number from a `/proc/<pid>/fd/<n>` symlink target (`socket:[12345]`).
pub fn parse_socket_inode_link(target: &str) -> Option<u64> {
    target
        .strip_prefix("socket:[")
        .and_then(|s| s.strip_suffix(']'))
        .and_then(|n| n.parse::<u64>().ok())
}

#[cfg(target_os = "linux")]
pub(super) fn process_info(pid: u32) -> Option<super::ProcessInfo> {
    if pid == 0 {
        return None;
    }
    let proc_dir = std::path::PathBuf::from(format!("/proc/{pid}"));
    let stat_text = std::fs::read_to_string(proc_dir.join("stat")).ok()?;
    let (ppid, start_time) = parse_proc_stat(&stat_text)?;
    let uid = std::fs::read_to_string(proc_dir.join("status"))
        .ok()
        .and_then(|s| parse_proc_status_uid(&s));
    let exe = std::fs::read_link(proc_dir.join("exe")).ok();
    let cwd = std::fs::read_link(proc_dir.join("cwd")).ok();
    Some(super::ProcessInfo {
        pid,
        ppid,
        uid,
        start_time: Some(start_time),
        exe,
        cwd,
    })
}

#[cfg(target_os = "linux")]
pub(super) fn snapshot(deadline: std::time::Instant) -> super::ProbeSnapshot {
    use super::{IdentBackend, IdentResult, ListenerRecord, ProbeSnapshot};
    use std::collections::HashMap;

    let tcp4 = match std::fs::read_to_string("/proc/self/net/tcp") {
        Ok(s) => s,
        Err(e) => {
            let result = if e.kind() == std::io::ErrorKind::PermissionDenied {
                IdentResult::Denied
            } else {
                IdentResult::Error
            };
            return ProbeSnapshot {
                backend: IdentBackend::Procfs,
                result,
                listeners: Vec::new(),
                processes: HashMap::new(),
            };
        }
    };
    let tcp6 = std::fs::read_to_string("/proc/self/net/tcp6").unwrap_or_default();

    let mut by_inode: HashMap<u64, Vec<(IpAddr, u16)>> = HashMap::new();
    for (addr, port, inode) in parse_proc_net_tcp(&tcp4)
        .into_iter()
        .chain(parse_proc_net_tcp6(&tcp6))
    {
        by_inode.entry(inode).or_default().push((addr, port));
    }

    let mut processes = HashMap::new();
    let mut listeners = Vec::new();

    if by_inode.is_empty() {
        return ProbeSnapshot {
            backend: IdentBackend::Procfs,
            result: IdentResult::Ok,
            listeners,
            processes,
        };
    }

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return ProbeSnapshot {
            backend: IdentBackend::Procfs,
            result: IdentResult::Error,
            listeners: Vec::new(),
            processes: HashMap::new(),
        };
    };

    for entry in entries.flatten() {
        if std::time::Instant::now() >= deadline {
            return ProbeSnapshot {
                backend: IdentBackend::Procfs,
                result: IdentResult::Timeout,
                listeners: Vec::new(),
                processes: HashMap::new(),
            };
        }
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let mut matched: Vec<(IpAddr, u16)> = Vec::new();
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(inode) = target.to_str().and_then(parse_socket_inode_link) else {
                continue;
            };
            if let Some(addrs) = by_inode.get(&inode) {
                matched.extend_from_slice(addrs);
            }
        }
        if matched.is_empty() {
            continue;
        }
        let info = processes.entry(pid).or_insert_with(|| {
            process_info(pid).unwrap_or(super::ProcessInfo {
                pid,
                ppid: 0,
                uid: None,
                start_time: None,
                exe: None,
                cwd: None,
            })
        });
        let info_clone = info.clone();
        for (addr, port) in matched {
            listeners.push(ListenerRecord {
                local_addr: addr,
                port,
                pid,
                process: Some(info_clone.clone()),
            });
        }
    }

    ProbeSnapshot {
        backend: IdentBackend::Procfs,
        result: IdentResult::Ok,
        listeners,
        processes,
    }
}
