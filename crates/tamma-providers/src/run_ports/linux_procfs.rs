//! Linux `/proc` listener and process probe (100% safe Rust).
//!
//! Reads `/proc/self/net/tcp` and `/proc/self/net/tcp6` (state `0A` = `TCP_LISTEN`), maps
//! socket inodes via `/proc/<pid>/fd/*`, and gathers process metadata from `/proc/<pid>/exe`,
//! `/proc/<pid>/cwd`, `/proc/<pid>/stat` (ppid = field 4, starttime = field 22), and
//! `/proc/<pid>/status` (`Uid:`).
//!
//! All parsers are compiled unconditionally so they can be verified on macOS and Windows with
//! captured Linux `/proc` fixtures.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{IdentBackend, IdentResult, ListenerRecord, ProbeSnapshot, ProcStartTime, ProcessInfo};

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
        if port == 0 {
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
        if port == 0 {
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

/// Whether a `/proc/<pid>/stat` line says the process is a zombie (state `Z`): it has ended and
/// waits for its parent to collect it. `None` when the line does not parse.
pub fn parse_proc_stat_zombie(text: &str) -> Option<bool> {
    let rparen = text.rfind(')')?;
    let state = text.get(rparen + 1..)?.split_whitespace().next()?;
    Some(state == "Z")
}

/// Whether `pid` is a zombie, from `/proc/<pid>/stat`; `None` when it cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn is_zombie(pid: u32) -> Option<bool> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat_zombie(&text)
}

/// The process id (field 1), process group (field 5) and whether the process is a zombie, from
/// a `/proc/<pid>/stat` line. `None` when the line does not parse.
pub fn parse_proc_stat_member(text: &str) -> Option<(u32, u32, bool)> {
    let pid = text.split_whitespace().next()?.parse::<u32>().ok()?;
    let rparen = text.rfind(')')?;
    let mut fields = text.get(rparen + 1..)?.split_whitespace();
    let state = fields.next()?;
    let group = fields.nth(1)?.parse::<u32>().ok()?;
    Some((pid, group, state == "Z"))
}

/// The processes of group `group` that are not zombies (a zombie runs no code), from the
/// `/proc/<pid>/stat` text of every process. `None` when the listing or a read failed, or a
/// line does not parse: the OS did not say. A process that ended before its line was read
/// (`NotFound`, or `ESRCH` from one that was exiting) is not a member. The listing is not one
/// snapshot: a process can start or end while it is read.
pub fn live_group_members<I>(stats: I, group: u32) -> Option<Vec<u32>>
where
    I: IntoIterator<Item = std::io::Result<String>>,
{
    let mut members = Vec::new();
    for stat in stats {
        let text = match stat {
            Ok(text) => text,
            Err(e) if ended_while_read(&e) => continue,
            Err(_) => return None,
        };
        let (pid, in_group, zombie) = parse_proc_stat_member(&text)?;
        if in_group == group && !zombie {
            members.push(pid);
        }
    }
    Some(members)
}

/// Whether a read of `/proc/<pid>/stat` failed because the process ended: `NotFound`, or
/// `ESRCH` (no such process), which Rust does not map to `NotFound`.
fn ended_while_read(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32) {
        return true;
    }
    e.kind() == std::io::ErrorKind::NotFound
}

/// [`live_group_members`] over `/proc`.
#[cfg(target_os = "linux")]
pub(super) fn group_members(group: u32) -> Option<Vec<u32>> {
    let dir = std::fs::read_dir("/proc").ok()?;
    let stats = dir.filter_map(|entry| match entry {
        Err(e) => Some(Err(e)),
        Ok(entry) => {
            let name = entry.file_name();
            let pid = name.to_str()?;
            pid.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| std::fs::read_to_string(format!("/proc/{pid}/stat")))
        }
    });
    live_group_members(stats, group)
}

/// This boot's id (`/proc/sys/kernel/random/boot_id`); `None` when it cannot be read.
#[cfg(target_os = "linux")]
pub(super) fn boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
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

/// Combines parsed `/proc/self/net/tcp` and `/proc/self/net/tcp6` results with discovered
/// `inode -> owning pids` mappings into a [`ProbeSnapshot`].
///
/// Security invariants (fail-closed):
/// - `/proc/self/net/tcp6` is treated as empty ONLY on `ErrorKind::NotFound` (IPv6 disabled);
///   any permission or I/O error fails closed (`Denied` / `Error`).
/// - Every listening socket whose inode cannot be attributed to a readable `/proc/<pid>/fd/*`
///   (e.g., root or another user's listener, or `inode == 0`) is retained as an unattributed
///   foreign listener (`pid: 0, process: None`) so it ALWAYS blocks exclusive run ownership!
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn build_snapshot_from_tables(
    tcp4_res: std::io::Result<String>,
    tcp6_res: std::io::Result<String>,
    inode_owners: &HashMap<u64, Vec<u32>>,
    processes: HashMap<u32, ProcessInfo>,
) -> ProbeSnapshot {
    let tcp4 = match tcp4_res {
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
    let tcp6 = match tcp6_res {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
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

    let mut listeners = Vec::new();
    for (addr, port, inode) in parse_proc_net_tcp(&tcp4)
        .into_iter()
        .chain(parse_proc_net_tcp6(&tcp6))
    {
        let owners = if inode != 0 {
            inode_owners.get(&inode).map(Vec::as_slice).unwrap_or(&[])
        } else {
            &[]
        };
        if owners.is_empty() {
            // Keep unattributed socket as foreign/unknown-owner so it blocks exclusive run
            // ownership on `(addr, port)` (e.g. root/other-user listener on the same port).
            listeners.push(ListenerRecord {
                local_addr: addr,
                port,
                pid: 0,
                process: None,
            });
        } else {
            for &pid in owners {
                listeners.push(ListenerRecord {
                    local_addr: addr,
                    port,
                    pid,
                    process: processes.get(&pid).cloned(),
                });
            }
        }
    }

    ProbeSnapshot {
        backend: IdentBackend::Procfs,
        result: IdentResult::Ok,
        listeners,
        processes,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn snapshot(deadline: std::time::Instant) -> ProbeSnapshot {
    use std::collections::HashSet;

    let tcp4_res = std::fs::read_to_string("/proc/self/net/tcp");
    let tcp6_res = std::fs::read_to_string("/proc/self/net/tcp6");

    let (tcp4_text, tcp6_text) = match (&tcp4_res, &tcp6_res) {
        (Ok(t4), Ok(t6)) => (t4.as_str(), t6.as_str()),
        (Ok(t4), Err(e)) if e.kind() == std::io::ErrorKind::NotFound => (t4.as_str(), ""),
        _ => {
            return build_snapshot_from_tables(tcp4_res, tcp6_res, &HashMap::new(), HashMap::new());
        }
    };

    let wanted_inodes: HashSet<u64> = parse_proc_net_tcp(tcp4_text)
        .into_iter()
        .chain(parse_proc_net_tcp6(tcp6_text))
        .map(|(_, _, inode)| inode)
        .filter(|&inode| inode != 0)
        .collect();

    if wanted_inodes.is_empty() {
        return build_snapshot_from_tables(tcp4_res, tcp6_res, &HashMap::new(), HashMap::new());
    }

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return ProbeSnapshot {
            backend: IdentBackend::Procfs,
            result: IdentResult::Error,
            listeners: Vec::new(),
            processes: HashMap::new(),
        };
    };

    let mut inode_owners: HashMap<u64, Vec<u32>> = HashMap::new();
    let mut processes: HashMap<u32, ProcessInfo> = HashMap::new();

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
        let mut matched_inodes = Vec::new();
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(inode) = target.to_str().and_then(parse_socket_inode_link) else {
                continue;
            };
            if wanted_inodes.contains(&inode) {
                matched_inodes.push(inode);
            }
        }
        if matched_inodes.is_empty() {
            continue;
        }
        processes.entry(pid).or_insert_with(|| {
            process_info(pid).unwrap_or(ProcessInfo {
                pid,
                ppid: 0,
                uid: None,
                start_time: None,
                exe: None,
                cwd: None,
            })
        });
        for inode in matched_inodes {
            let list = inode_owners.entry(inode).or_default();
            if !list.contains(&pid) {
                list.push(pid);
            }
        }
    }

    build_snapshot_from_tables(tcp4_res, tcp6_res, &inode_owners, processes)
}
