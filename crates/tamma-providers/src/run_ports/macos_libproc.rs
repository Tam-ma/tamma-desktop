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
use std::mem::{size_of, size_of_val, MaybeUninit};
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

/// `SZOMB` in `<sys/proc.h>`: a process that has ended and waits for its parent to collect it.
const SZOMB: u32 = 5;

/// The `arg` with which `proc_pidinfo(PROC_PIDTBSDINFO)` answers for a zombie too. With 0 it
/// says there is no such process (`ESRCH`), although a signal still finds one.
const FIND_ZOMBIES: u64 = 1;

/// Whether `pid` is a zombie (`pbi_status` is `SZOMB`). `None` when the OS does not answer.
pub(super) fn is_zombie(pid: u32) -> Option<bool> {
    let pid_i = i32::try_from(pid).ok().filter(|p| *p > 0)?;
    let mut bsd = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let bsd_sz = size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: `bsd` is valid writable memory of size `bsd_sz` for `PROC_PIDTBSDINFO`.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid_i,
            libc::PROC_PIDTBSDINFO,
            FIND_ZOMBIES,
            bsd.as_mut_ptr().cast::<c_void>(),
            bsd_sz,
        )
    };
    if ret < bsd_sz {
        return None;
    }
    // SAFETY: `proc_pidinfo` initialized the full `proc_bsdinfo` struct.
    let bsd = unsafe { bsd.assume_init() };
    Some(bsd.pbi_status == SZOMB)
}

/// `PROC_PGRP_ONLY` in `<libproc.h>`: `proc_listpids` lists the members of one process group.
const PROC_PGRP_ONLY: u32 = 2;

/// What one `proc_listpids(PROC_PGRP_ONLY)` read gives: `ret` bytes of `pids`. A read of
/// nothing is an empty group only when there is no such group (`no_such_group`: `killpg` with
/// no signal says `ESRCH`); otherwise the OS did not answer. `None` for an error too.
fn group_listing(
    ret: c_int,
    pids: &[i32],
    no_such_group: impl FnOnce() -> bool,
) -> Option<Vec<u32>> {
    let n = usize::try_from(ret).ok()? / size_of::<i32>();
    if n == 0 {
        return no_such_group().then(Vec::new);
    }
    Some(
        pids.get(..n)?
            .iter()
            .filter_map(|p| u32::try_from(*p).ok().filter(|p| *p > 0))
            .collect(),
    )
}

/// Whether there is no process group `group` (`killpg` with no signal says `ESRCH`).
fn no_such_group(group: u32) -> bool {
    let Ok(group) = i32::try_from(group) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only checks that the group exists.
    let ret = unsafe { libc::killpg(group, 0) };
    ret == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// The processes of group `group` that are not zombies. The listing counts bytes, and a read
/// that fills the buffer is read again with one twice as big. A member whose state cannot be
/// read is kept: whoever reads the list looks at each one again. `None` when the OS does not
/// answer.
pub(super) fn group_members(group: u32) -> Option<Vec<u32>> {
    let mut capacity = 64usize;
    for _ in 0..LIST_ATTEMPTS {
        let mut pids = vec![0i32; capacity];
        // SAFETY: `pids` is valid writable memory of `byte_len(&pids)` bytes.
        let ret = unsafe {
            libc::proc_listpids(
                PROC_PGRP_ONLY,
                group,
                pids.as_mut_ptr().cast::<c_void>(),
                byte_len(&pids),
            )
        };
        if usize::try_from(ret).is_ok_and(|n| n / size_of::<i32>() >= capacity) {
            capacity *= 2;
            continue;
        }
        let members = group_listing(ret, &pids, || no_such_group(group))?;
        return Some(
            members
                .into_iter()
                .filter(|p| is_zombie(*p) != Some(true))
                .collect(),
        );
    }
    None
}

/// This boot's id: the kernel's boot time (`kern.boottime`), as `seconds.microseconds`.
/// `None` when it cannot be read.
pub(super) fn boot_id() -> Option<String> {
    let mut boot = MaybeUninit::<libc::timeval>::zeroed();
    let mut size = size_of::<libc::timeval>();
    // SAFETY: the name is a NUL-terminated C string; `boot` is writable memory of `size` bytes
    // and `size` is updated with the bytes written.
    let ret = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            boot.as_mut_ptr().cast::<c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret != 0 || size != size_of::<libc::timeval>() {
        return None;
    }
    // SAFETY: `sysctlbyname` wrote the full `timeval`.
    let boot = unsafe { boot.assume_init() };
    (boot.tv_sec > 0).then(|| format!("{}.{:06}", boot.tv_sec, boot.tv_usec))
}

/// How many times a listing is read before giving up while every read fills its buffer.
const LIST_ATTEMPTS: usize = 8;
/// Extra PIDs on top of the size query, for processes that start before the read.
const PID_SLACK: usize = 64;
/// Extra FD entries on top of the size query, for FDs opened before the read.
const FD_SLACK: usize = 16;

/// What a libproc listing call returns when it succeeds.
#[derive(Debug, Clone, Copy)]
enum ListUnits {
    /// A count of entries (`proc_listallpids`).
    Entries,
    /// A count of bytes (`proc_pidinfo(PROC_PIDLISTFDS)`).
    Bytes,
}

impl ListUnits {
    /// How many `size`-byte entries a successful result `ret` stands for.
    fn entries(self, ret: usize, size: usize) -> usize {
        match self {
            Self::Entries => ret,
            Self::Bytes => ret / size,
        }
    }
}

/// One libproc listing call: `None` asks for the size, `Some(buf)` reads into `buf`. Returns
/// the raw libproc result: negative with errno set on failure.
type ListCall<'a, T> = dyn FnMut(Option<&mut [T]>) -> c_int + 'a;

fn os_error() -> IdentResult {
    match std::io::Error::last_os_error().kind() {
        std::io::ErrorKind::PermissionDenied => IdentResult::Denied,
        _ => IdentResult::Error,
    }
}

/// Maps a libproc result to a length. Only a negative result sets errno, so a zero is an
/// `Error` without reading a stale errno.
fn listing_len(ret: c_int, units: ListUnits, size: usize) -> Result<usize, IdentResult> {
    match ret {
        n if n < 0 => Err(os_error()),
        0 => Err(IdentResult::Error),
        n => Ok(units.entries(n as usize, size)),
    }
}

/// Reads a libproc listing. The size query gives a first buffer; a read that fills the buffer
/// may have been cut short (libproc keeps what fits and drops the rest), so it is read again
/// with a buffer twice as big, never returned.
fn read_listing<T: Copy>(
    units: ListUnits,
    slack: usize,
    blank: T,
    call: &mut ListCall<'_, T>,
) -> Result<Vec<T>, IdentResult> {
    let size = size_of::<T>();
    let mut capacity = listing_len(call(None), units, size)? + slack;
    for _ in 0..LIST_ATTEMPTS {
        // Keeps every buffer's byte length within `c_int`, as libproc takes it.
        if capacity > c_int::MAX as usize / size {
            return Err(IdentResult::Error);
        }
        let mut buf = vec![blank; capacity];
        let n = listing_len(call(Some(&mut buf)), units, size)?;
        if n < capacity {
            buf.truncate(n);
            return Ok(buf);
        }
        capacity *= 2;
    }
    Err(IdentResult::Error)
}

/// `buf`'s length in bytes. `read_listing` keeps it within `c_int`.
fn byte_len<T>(buf: &[T]) -> c_int {
    size_of_val(buf) as c_int
}

/// Lists every PID. `proc_listallpids` returns a PID count (not bytes) and lists the newest
/// processes first, so a short buffer would drop the oldest ones.
fn list_all_pids() -> Result<Vec<i32>, IdentResult> {
    read_listing(ListUnits::Entries, PID_SLACK, 0i32, &mut |buf| match buf {
        // SAFETY: a null buffer with size 0 queries the number of PIDs.
        None => unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) },
        // SAFETY: `buf` is valid writable memory of `byte_len(buf)` bytes.
        Some(buf) => unsafe {
            libc::proc_listallpids(buf.as_mut_ptr().cast::<c_void>(), byte_len(buf))
        },
    })
}

/// Lists `pid`'s open FDs, or none if they can't be read. `proc_pidinfo(PROC_PIDLISTFDS)`
/// returns bytes, and a short buffer would drop the highest-numbered FDs.
fn list_pid_fds(pid: i32) -> Vec<libc::proc_fdinfo> {
    fds_from(&mut |buf| match buf {
        // SAFETY: a null buffer with size 0 queries the FD buffer size for `pid`.
        None => unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
        },
        // SAFETY: `buf` is valid writable memory of `byte_len(buf)` bytes.
        Some(buf) => unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                buf.as_mut_ptr().cast::<c_void>(),
                byte_len(buf),
            )
        },
    })
}

fn fds_from(call: &mut ListCall<'_, libc::proc_fdinfo>) -> Vec<libc::proc_fdinfo> {
    let blank = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    read_listing(ListUnits::Bytes, FD_SLACK, blank, call).unwrap_or_default()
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
        let fds = list_pid_fds(pid);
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

    /// #965 review: a read of nothing is an empty group only when the group is not there.
    #[test]
    fn an_empty_group_listing_is_gone_only_when_no_such_group_exists() {
        assert_eq!(group_listing(0, &[0; 4], || true), Some(Vec::new()));
        assert_eq!(group_listing(0, &[0; 4], || false), None);
        assert_eq!(group_listing(-1, &[0; 4], || true), None);
        assert_eq!(group_listing(8, &[5, 6, 0, 0], || false), Some(vec![5, 6]));
        // A byte count past the buffer is not read past it.
        assert_eq!(group_listing(64, &[5, 6], || false), None);
    }

    #[test]
    fn a_child_that_ended_is_a_zombie_until_it_is_collected() {
        let mut child = tamma_core::process::Cmd::new("/bin/sleep")
            .arg("600")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        assert_eq!(is_zombie(pid), Some(false));
        child.kill().expect("kill sleep");
        // Returns once the child has ended, and leaves it uncollected.
        let mut info = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: `info` is valid writable memory for one `siginfo_t`.
        let ret = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(ret, 0);
        assert_eq!(is_zombie(pid), Some(true));
        child.wait().expect("collect sleep");
        assert_eq!(is_zombie(pid), None);
    }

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

    #[test]
    fn fd_list_holds_each_open_socket_once_and_no_padding() {
        use std::os::fd::AsRawFd as _;
        let socks: Vec<std::net::UdpSocket> = (0..3)
            .map(|_| std::net::UdpSocket::bind("127.0.0.1:0").expect("bind udp"))
            .collect();
        let fds = list_pid_fds(std::process::id() as i32);
        for sock in &socks {
            let fd = sock.as_raw_fd();
            let entry = fds.iter().find(|f| f.proc_fd == fd);
            assert_eq!(
                entry.map(|f| f.proc_fdtype),
                Some(PROX_FDTYPE_SOCKET),
                "fd {fd}"
            );
        }
        // Each FD appears once: a byte count read as an entry count would pad the list with
        // zeroed `fd 0` entries.
        let mut numbers: Vec<i32> = fds.iter().map(|f| f.proc_fd).collect();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), fds.len());
    }

    /// A scripted libproc: the size query returns `size`, then each read returns the next
    /// result, where `FULL` means "filled the whole buffer" in the call's units.
    const FULL: c_int = c_int::MIN;

    struct Fake {
        size: c_int,
        reads: Vec<c_int>,
        units: ListUnits,
        seen: Vec<usize>,
    }

    impl Fake {
        fn new(units: ListUnits, size: c_int, reads: &[c_int]) -> Self {
            Self {
                size,
                reads: reads.iter().rev().copied().collect(),
                units,
                seen: Vec::new(),
            }
        }

        fn call<T>(&mut self, buf: Option<&mut [T]>) -> c_int {
            let Some(buf) = buf else {
                return self.size;
            };
            self.seen.push(buf.len());
            match self.reads.pop().expect("an unscripted read") {
                FULL => match self.units {
                    ListUnits::Entries => buf.len() as c_int,
                    ListUnits::Bytes => byte_len(buf),
                },
                n => n,
            }
        }
    }

    fn set_errno(code: c_int) {
        // SAFETY: `__error` returns this thread's errno slot.
        unsafe { *libc::__error() = code };
    }

    fn pids(fake: &mut Fake) -> Result<Vec<i32>, IdentResult> {
        read_listing(ListUnits::Entries, PID_SLACK, 0i32, &mut |b| fake.call(b))
    }

    #[test]
    fn a_full_read_is_read_again_with_a_doubled_buffer_never_returned() {
        let mut fake = Fake::new(ListUnits::Entries, 10, &[FULL, FULL, FULL, 5]);
        assert_eq!(pids(&mut fake).map(|p| p.len()), Ok(5));
        assert_eq!(fake.seen, vec![74, 148, 296, 592]);
    }

    #[test]
    fn a_read_one_short_of_the_buffer_is_kept() {
        let mut fake = Fake::new(ListUnits::Entries, 10, &[73]);
        assert_eq!(pids(&mut fake).map(|p| p.len()), Ok(73));
        assert_eq!(fake.seen, vec![74]);
    }

    #[test]
    fn a_listing_that_stays_full_gives_up_after_the_attempt_cap() {
        let mut fake = Fake::new(ListUnits::Entries, 10, &[FULL; LIST_ATTEMPTS]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Error));
        assert_eq!(fake.seen.len(), LIST_ATTEMPTS);
        assert_eq!(fake.seen.last(), Some(&(74 << (LIST_ATTEMPTS - 1))));

        let mut ok_on_last = vec![FULL; LIST_ATTEMPTS - 1];
        ok_on_last.push(1);
        let mut fake = Fake::new(ListUnits::Entries, 10, &ok_on_last);
        assert_eq!(pids(&mut fake).map(|p| p.len()), Ok(1));
    }

    #[test]
    fn a_zero_result_is_an_error_without_reading_a_stale_errno() {
        set_errno(libc::EPERM);
        let mut fake = Fake::new(ListUnits::Entries, 0, &[]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Error));
        set_errno(libc::EPERM);
        let mut fake = Fake::new(ListUnits::Entries, 10, &[0]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Error));
    }

    #[test]
    fn a_negative_result_reports_errno() {
        set_errno(libc::EPERM);
        let mut fake = Fake::new(ListUnits::Entries, -1, &[]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Denied));
        let mut fake = Fake::new(ListUnits::Entries, 10, &[-1]);
        set_errno(libc::EIO);
        assert_eq!(pids(&mut fake), Err(IdentResult::Error));
        set_errno(libc::EPERM);
        let mut fake = Fake::new(ListUnits::Entries, 10, &[-1]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Denied));
    }

    #[test]
    fn a_buffer_past_c_int_bytes_is_an_error_before_any_read() {
        let mut fake = Fake::new(ListUnits::Entries, c_int::MAX, &[]);
        assert_eq!(pids(&mut fake), Err(IdentResult::Error));
        assert!(fake.seen.is_empty());
    }

    #[test]
    fn fd_listings_count_bytes_and_come_back_empty_when_unreadable() {
        let entry = size_of::<libc::proc_fdinfo>() as c_int;
        let mut fake = Fake::new(ListUnits::Bytes, 10 * entry, &[FULL, 3 * entry]);
        assert_eq!(fds_from(&mut |b| fake.call(b)).len(), 3);
        assert_eq!(fake.seen, vec![26, 52]);

        let mut fake = Fake::new(ListUnits::Bytes, 10 * entry, &[FULL; LIST_ATTEMPTS]);
        assert!(fds_from(&mut |b| fake.call(b)).is_empty());
        assert_eq!(fake.seen.len(), LIST_ATTEMPTS);

        let mut fake = Fake::new(ListUnits::Bytes, -1, &[]);
        assert!(fds_from(&mut |b| fake.call(b)).is_empty());
    }
}
