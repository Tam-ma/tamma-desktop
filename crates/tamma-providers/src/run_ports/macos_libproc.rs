//! Audited macOS `libproc` listener and process probe.
//!
//! Uses only Darwin kernel-backed `libproc` APIs:
//! - `proc_listallpids` -> `proc_pidinfo(PROC_PIDLISTFDS)` -> `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`
//! - `proc_pidpath`, `proc_pidinfo(PROC_PIDTBSDINFO)`, `proc_pidinfo(PROC_PIDVNODEPATHINFO)`
//!
//! Every struct offset is verified against `<sys/proc_info.h>` (macOS arm64 & x86_64) and tested
//! against live bound `TcpListener` sockets.

#![cfg(target_os = "macos")]
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::mem::{size_of, MaybeUninit};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::time::Instant;

use super::{IdentBackend, IdentResult, ListenerRecord, ProbeSnapshot, ProcStartTime, ProcessInfo};

// Verified against macOS SDK `<sys/proc_info.h>`.
const PROC_PIDFDSOCKETINFO: c_int = 3;
const PROX_FDTYPE_SOCKET: u32 = 2;
const SOCKINFO_TCP: i32 = 2;
const TSI_S_LISTEN: i32 = 1;
const INI_IPV4: u8 = 0x1;
const INI_IPV6: u8 = 0x2;

// Verified `sizeof(struct socket_fdinfo)` and field offsets on macOS (arm64 & x86_64).
const SOCKET_FDINFO_SIZE: usize = 792;
const OFF_SOI_KIND: usize = 256;
const OFF_INSI_LPORT: usize = 268;
const OFF_INSI_VFLAG: usize = 288;
const OFF_INSI_LADDR: usize = 312;
const OFF_INSI_LADDR_V4: usize = 324;
const OFF_TCPSI_STATE: usize = 344;

#[repr(C, align(8))]
struct RawSocketFdInfo([u8; SOCKET_FDINFO_SIZE]);

fn read_i32_ne(buf: &[u8; SOCKET_FDINFO_SIZE], off: usize) -> i32 {
    i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn c_chars_to_path(buf: &[libc::c_char]) -> Option<PathBuf> {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if len == 0 {
        return None;
    }
    let bytes: Vec<u8> = buf[..len].iter().map(|&b| b as u8).collect();
    let s = String::from_utf8(bytes).ok()?;
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// Queries kernel-sourced process metadata for `pid` via `libproc`.
pub(super) fn process_info(pid: u32) -> Option<ProcessInfo> {
    let pid_i = i32::try_from(pid).ok()?;
    if pid_i <= 0 {
        return None;
    }

    let mut bsd = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let bsd_sz = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: `bsd` is valid writable memory of size `bsd_sz` for `PROC_PIDTBSDINFO`.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid_i,
            libc::PROC_PIDTBSDINFO,
            0,
            bsd.as_mut_ptr().cast::<c_void>(),
            bsd_sz,
        )
    };
    if ret < bsd_sz {
        return None;
    }
    // SAFETY: `proc_pidinfo` initialized the full `proc_bsdinfo` struct.
    let bsd = unsafe { bsd.assume_init() };

    let start_us = bsd
        .pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(bsd.pbi_start_tvusec);

    // Executable path via `proc_pidpath`.
    let mut path_buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `path_buf` has capacity `PROC_PIDPATHINFO_MAXSIZE` bytes.
    let path_len = unsafe {
        libc::proc_pidpath(
            pid_i,
            path_buf.as_mut_ptr().cast::<c_void>(),
            path_buf.len() as u32,
        )
    };
    let exe = if path_len > 0 {
        let slice = &path_buf[..(path_len as usize).min(path_buf.len())];
        String::from_utf8(slice.to_vec())
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    } else {
        None
    };

    // Working directory via `PROC_PIDVNODEPATHINFO`.
    let mut vnode = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let vnode_sz = size_of::<libc::proc_vnodepathinfo>() as c_int;
    // SAFETY: `vnode` is valid writable memory of size `vnode_sz` for `PROC_PIDVNODEPATHINFO`.
    let vret = unsafe {
        libc::proc_pidinfo(
            pid_i,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            vnode.as_mut_ptr().cast::<c_void>(),
            vnode_sz,
        )
    };
    let cwd = if vret >= vnode_sz {
        // SAFETY: `proc_pidinfo` initialized the full `proc_vnodepathinfo` struct.
        let vnode = unsafe { vnode.assume_init() };
        c_chars_to_path(vnode.pvi_cdir.vip_path.as_flattened())
    } else {
        None
    };

    Some(ProcessInfo {
        pid,
        ppid: bsd.pbi_ppid,
        uid: Some(bsd.pbi_uid),
        start_time: Some(ProcStartTime(start_us)),
        exe,
        cwd,
    })
}

/// How many times a listing is re-read with a bigger buffer when it filled the last one.
const LIST_ATTEMPTS: usize = 8;

fn listing_error() -> IdentResult {
    match std::io::Error::last_os_error().kind() {
        std::io::ErrorKind::PermissionDenied => IdentResult::Denied,
        _ => IdentResult::Error,
    }
}

/// Lists every PID. `proc_listallpids` returns a PID *count* (not bytes), and when the buffer is
/// short it keeps the newest processes and drops the oldest. Processes start between the size
/// query and the read, so a listing that fills the buffer is read again with a bigger one.
fn list_all_pids() -> Result<Vec<i32>, IdentResult> {
    // SAFETY: passing null buffer with size 0 queries the number of PIDs.
    let est = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if est <= 0 {
        return Err(listing_error());
    }
    let mut capacity = est as usize + 64;
    for _ in 0..LIST_ATTEMPTS {
        let mut pids = vec![0i32; capacity];
        let buf_bytes =
            c_int::try_from(capacity * size_of::<i32>()).map_err(|_| IdentResult::Error)?;
        // SAFETY: `pids` is valid writable memory of `buf_bytes` bytes.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), buf_bytes) };
        if n <= 0 {
            return Err(listing_error());
        }
        let n = n as usize;
        if n < capacity {
            pids.truncate(n);
            return Ok(pids);
        }
        capacity *= 2;
    }
    Err(IdentResult::Error)
}

/// Lists `pid`'s open FDs. `proc_pidinfo(PROC_PIDLISTFDS)` returns bytes; when the buffer is short
/// it drops the highest-numbered FDs, so a listing that fills the buffer is read again with a
/// bigger one.
fn list_pid_fds(pid: i32) -> Option<Vec<libc::proc_fdinfo>> {
    // SAFETY: null buffer with size 0 queries the FD buffer size for `pid`.
    let est = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if est <= 0 {
        return None;
    }
    let fd_size = size_of::<libc::proc_fdinfo>();
    let mut capacity = (est as usize) / fd_size + 16;
    for _ in 0..LIST_ATTEMPTS {
        let mut fds = vec![
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0,
            };
            capacity
        ];
        let buf_bytes = c_int::try_from(capacity * fd_size).ok()?;
        // SAFETY: `fds` is valid writable memory of `buf_bytes` bytes.
        let actual = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast::<c_void>(),
                buf_bytes,
            )
        };
        if actual <= 0 {
            return None;
        }
        let n = actual as usize / fd_size;
        if n < capacity {
            fds.truncate(n);
            return Some(fds);
        }
        capacity *= 2;
    }
    None
}

fn inspect_tcp_listener_fd(pid: i32, fd: i32) -> Option<(IpAddr, u16)> {
    let mut raw = RawSocketFdInfo([0u8; SOCKET_FDINFO_SIZE]);
    // SAFETY: `raw` is 8-byte aligned and sized to `sizeof(struct socket_fdinfo)` (792 bytes).
    let ret = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDSOCKETINFO,
            (&raw mut raw.0).cast::<c_void>(),
            SOCKET_FDINFO_SIZE as c_int,
        )
    };
    if ret < SOCKET_FDINFO_SIZE as c_int {
        return None;
    }
    let soi_kind = read_i32_ne(&raw.0, OFF_SOI_KIND);
    if soi_kind != SOCKINFO_TCP {
        return None;
    }
    let tcp_state = read_i32_ne(&raw.0, OFF_TCPSI_STATE);
    if tcp_state != TSI_S_LISTEN {
        return None;
    }
    let lport_raw = read_i32_ne(&raw.0, OFF_INSI_LPORT);
    let port = u16::from_be((lport_raw & 0xffff) as u16);
    if port == 0 {
        return None;
    }
    let vflag = raw.0[OFF_INSI_VFLAG];
    let addr = if (vflag & INI_IPV6) != 0 {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&raw.0[OFF_INSI_LADDR..OFF_INSI_LADDR + 16]);
        IpAddr::V6(Ipv6Addr::from(octets))
    } else if (vflag & INI_IPV4) != 0 {
        let octets = [
            raw.0[OFF_INSI_LADDR_V4],
            raw.0[OFF_INSI_LADDR_V4 + 1],
            raw.0[OFF_INSI_LADDR_V4 + 2],
            raw.0[OFF_INSI_LADDR_V4 + 3],
        ];
        IpAddr::V4(Ipv4Addr::from(octets))
    } else {
        return None;
    };
    Some((addr, port))
}

/// Captures a snapshot of all visible TCP listening sockets via Darwin `libproc`.
pub(super) fn snapshot(deadline: Instant) -> ProbeSnapshot {
    let me = std::process::id();
    let Some(self_info) = process_info(me) else {
        return ProbeSnapshot {
            backend: IdentBackend::Libproc,
            result: IdentResult::Denied,
            listeners: Vec::new(),
            processes: HashMap::new(),
        };
    };

    let pids = match list_all_pids() {
        Ok(pids) => pids,
        Err(result) => {
            return ProbeSnapshot {
                backend: IdentBackend::Libproc,
                result,
                listeners: Vec::new(),
                processes: HashMap::new(),
            };
        }
    };

    let mut processes = HashMap::new();
    processes.insert(me, self_info);
    let mut listeners = Vec::new();

    for pid in pids {
        if pid <= 0 {
            continue;
        }
        if Instant::now() >= deadline {
            return ProbeSnapshot {
                backend: IdentBackend::Libproc,
                result: IdentResult::Timeout,
                listeners: Vec::new(),
                processes: HashMap::new(),
            };
        }
        let Some(fds) = list_pid_fds(pid) else {
            continue;
        };
        let mut pid_listeners = Vec::new();
        for fd in fds {
            if fd.proc_fdtype != PROX_FDTYPE_SOCKET {
                continue;
            }
            if let Some((addr, port)) = inspect_tcp_listener_fd(pid, fd.proc_fd) {
                pid_listeners.push((addr, port));
            }
        }
        if pid_listeners.is_empty() {
            continue;
        }
        let pid_u = pid as u32;
        let info = processes
            .entry(pid_u)
            .or_insert_with(|| {
                process_info(pid_u).unwrap_or(ProcessInfo {
                    pid: pid_u,
                    ppid: 0,
                    uid: None,
                    start_time: None,
                    exe: None,
                    cwd: None,
                })
            })
            .clone();
        for (addr, port) in pid_listeners {
            listeners.push(ListenerRecord {
                local_addr: addr,
                port,
                pid: pid_u,
                process: Some(info.clone()),
            });
        }
    }

    ProbeSnapshot {
        backend: IdentBackend::Libproc,
        result: IdentResult::Ok,
        listeners,
        processes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `proc_listallpids` lists the newest processes first, so a list cut short drops the oldest
    /// ones: launchd (PID 1) is always the oldest, and a long-running dev server goes with it.
    #[test]
    fn pid_list_covers_every_process_from_launchd_to_self() {
        let pids = list_all_pids().expect("list pids");
        assert!(
            pids.contains(&1),
            "launchd missing from {} pids",
            pids.len()
        );
        let me = std::process::id() as i32;
        assert!(pids.contains(&me), "self missing from {} pids", pids.len());
    }
}
