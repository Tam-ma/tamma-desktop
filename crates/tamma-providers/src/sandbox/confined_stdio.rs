//! The confined command's stdin and stderr, relayed through pipes the launcher owns.
//!
//! The sandbox denies the confined command any look at a file outside the folders it may use,
//! and on macOS that includes `fstat(2)` on a descriptor it inherited when the descriptor names
//! such a file. Claude Code hands each command a named FIFO in its private temp folder as
//! stderr (and may as stdin): passed through as is, every `fstat` on it failed with `EPERM`,
//! and node, which checks its standard descriptors as it starts, aborted (exit 134,
//! `InitializeOncePerProcess`; gridcalc v0.1.60). So:
//!
//! * stderr is always a pipe ([`StderrRelay`]): a thread copies it to the launcher's own
//!   stderr while the command runs. Once the command has exited, what it left in the pipe is
//!   copied too. When a child the command left running still holds the pipe (`cmd &`), the
//!   command still returns at once: a small process forked from the launcher carries the rest
//!   until the last writer closes it, holding nothing but the pipe and the launcher's stderr,
//!   so nothing written is lost and nothing waits on it.
//! * stdin is relayed the same way only when it names a file outside the folders the command
//!   may read ([`stdin_needs_relay`]); a terminal, `/dev/null` or an unnamed pipe is passed
//!   through. The relay thread is never joined: a writer that never closes the FIFO never holds
//!   up the command.
#![allow(unsafe_code)]

use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};

/// How often the stderr thread looks whether the command has exited, at most.
const STOP_POLL_MS: u16 = 50;

/// The confined command's stderr, relayed to the launcher's own while the command runs.
#[derive(Debug)]
pub(super) struct StderrRelay {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Option<OwnedFd>>,
}

impl StderrRelay {
    /// Starts copying `pipe` (the read end of the command's stderr) to fd 2.
    pub(super) fn start(pipe: OwnedFd) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || relay_until_stopped(pipe, &flag));
        Self { stop, thread }
    }

    /// Once the command has exited: copies what it left in the pipe, and when a child it left
    /// running still holds the pipe, hands the pipe to a forked relay and returns at once.
    pub(super) fn finish(self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(Some(held)) = self.thread.join() {
            hand_off(held);
        }
    }
}

/// Copies `pipe` to fd 2 until its last writer closes it (`None`), or until `stop` is set and
/// nothing is left to read right now: then the pipe comes back, still open.
fn relay_until_stopped(pipe: OwnedFd, stop: &AtomicBool) -> Option<OwnedFd> {
    let mut buf = [0u8; 8192];
    let mut out_ok = true;
    loop {
        let stopping = stop.load(Ordering::SeqCst);
        let timeout = if stopping {
            PollTimeout::ZERO
        } else {
            PollTimeout::from(STOP_POLL_MS)
        };
        let mut fds = [PollFd::new(pipe.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            Ok(0) if stopping => return Some(pipe),
            Ok(0) | Err(Errno::EINTR) => continue,
            Ok(_) => {}
            Err(_) => return None,
        }
        match nix::unistd::read(pipe.as_raw_fd(), &mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                // A closed stderr: keep draining, so the command never blocks on a full pipe.
                out_ok = out_ok && write_all(stderr_fd(), &buf[..n]);
            }
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(_) => return None,
        }
    }
}

/// The launcher's own stderr.
fn stderr_fd() -> BorrowedFd<'static> {
    // SAFETY: fd 2 stays open for the life of the process; it is only borrowed here.
    unsafe { BorrowedFd::borrow_raw(2) }
}

/// Writes all of `bytes` to `fd`, as plain `write(2)` calls only (it runs in the forked relay
/// too). `false` once `fd` refuses them.
fn write_all(fd: BorrowedFd<'_>, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match nix::unistd::write(fd, bytes) {
            Ok(0) => return false,
            Ok(n) => bytes = &bytes[n..],
            Err(Errno::EINTR) => {}
            Err(_) => return false,
        }
    }
    true
}

/// The descriptors this process has open now. Read before a fork: the forked child may not
/// allocate. `None` when they cannot be listed.
fn open_fds() -> Option<Vec<RawFd>> {
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let fds: Vec<RawFd> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_str()?.parse::<RawFd>().ok())
        .collect();
    // fd 2 is always open here: a listing without it listed nothing real.
    fds.contains(&2).then_some(fds)
}

/// Forks a relay that copies `held` to fd 2 until its last writer closes it, then exits. The
/// relay keeps only `held` and fd 2 open: not the launcher's stdout, so whoever reads the
/// command's output sees it end with the command, nor any lock or file the launcher holds. It
/// stays in the launcher's process group, so the turn's teardown ends it with the child that
/// holds the pipe. Should the descriptors not be listed (the relay could then keep the
/// launcher's stdout open) or the fork fail, the pipe is closed: the child's later stderr is
/// lost, never waited for.
fn hand_off(held: OwnedFd) {
    let keep = held.as_raw_fd();
    let Some(open) = open_fds() else {
        drop(held);
        return;
    };
    // SAFETY: the forked child calls only `close`, blocking `read`, `write` and `_exit`, on
    // memory allocated before the fork, and frees none of it (`open` is only borrowed, never
    // dropped before `_exit`): all async-signal-safe.
    match unsafe { nix::unistd::fork() } {
        Ok(nix::unistd::ForkResult::Child) => {
            for &fd in &open {
                if fd != keep && fd != 2 {
                    let _ = nix::unistd::close(fd);
                }
            }
            let mut buf = [0u8; 4096];
            let mut out_ok = true;
            loop {
                match nix::unistd::read(keep, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => out_ok = out_ok && write_all(stderr_fd(), &buf[..n]),
                    Err(Errno::EINTR) => {}
                    Err(_) => break,
                }
            }
            // SAFETY: ends the forked child without running the parent's exit handlers.
            unsafe { nix::libc::_exit(0) }
        }
        Ok(nix::unistd::ForkResult::Parent { .. }) | Err(_) => drop(held),
    }
}

/// Whether the launcher's stdin names a file the confined command may not look at: a named
/// FIFO (or other file) outside `allowed`, which the sandbox would deny it `fstat` on. A
/// terminal, `/dev/null` and other devices, an unnamed pipe or a socket pass through.
pub(super) fn stdin_needs_relay(allowed: &[&Path]) -> bool {
    match stdin_path() {
        Some(path) => {
            !path.starts_with("/dev") && !allowed.iter().any(|root| path.starts_with(root))
        }
        None => false,
    }
}

/// The path fd 0 was opened by, if it has one.
#[cfg(target_os = "macos")]
fn stdin_path() -> Option<std::path::PathBuf> {
    let mut path = std::path::PathBuf::new();
    nix::fcntl::fcntl(0, nix::fcntl::FcntlArg::F_GETPATH(&mut path)).ok()?;
    // A path may be spelled through a link (`/tmp` for `/private/tmp`); the roots are canonical.
    Some(std::fs::canonicalize(&path).unwrap_or(path)).filter(|p| p.is_absolute())
}

/// The path fd 0 was opened by, if it has one (`pipe:[…]` and `socket:[…]` have none).
#[cfg(not(target_os = "macos"))]
fn stdin_path() -> Option<std::path::PathBuf> {
    let path = std::fs::read_link("/proc/self/fd/0").ok()?;
    Some(std::fs::canonicalize(&path).unwrap_or(path)).filter(|p| p.is_absolute())
}

/// Relays the launcher's stdin into a new pipe and returns its read end, for the confined
/// command's stdin. The copying thread is detached: it ends when stdin ends or the command
/// stops reading, or with the launcher.
pub(super) fn relay_stdin() -> std::io::Result<OwnedFd> {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    let (read, write) = nix::unistd::pipe()?;
    // Close-on-exec on both ends: the command gets the read end as its stdin (a copy, `dup2`),
    // and must never hold the write end, or it would wait for its own stdin's end forever.
    for fd in [&read, &write] {
        fcntl(fd.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    }
    std::thread::spawn(move || {
        let mut to = std::fs::File::from(write);
        let mut from = std::io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pipe whose ends close at exec. Other tests in this binary start processes: a child
    /// forked meanwhile holds both ends only until it execs, not for its whole life.
    fn pipe_closed_at_exec() -> (OwnedFd, OwnedFd) {
        use nix::fcntl::{fcntl, FcntlArg, FdFlag};
        let (read, write) = nix::unistd::pipe().unwrap();
        for fd in [&read, &write] {
            fcntl(fd.as_raw_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        (read, write)
    }

    #[test]
    fn stderr_left_in_the_pipe_is_relayed_and_an_unheld_pipe_needs_no_relay() {
        let (read, write) = pipe_closed_at_exec();
        let mut w = std::fs::File::from(write);
        w.write_all(b"x").unwrap();
        drop(w);
        // Not stopping: the relay waits for the pipe's end instead of polling once. A child
        // forked while the write end was open holds it until it execs; with `stop` set, a
        // single empty poll in that window handed the pipe back (seen on Linux CI).
        let stop = AtomicBool::new(false);
        // Every writer closed: the relay reads to the end, nothing is handed off.
        assert!(relay_until_stopped(read, &stop).is_none());
    }

    #[test]
    fn a_pipe_still_held_comes_back_once_stopped() {
        let (read, write) = pipe_closed_at_exec();
        let stop = AtomicBool::new(true);
        let held = relay_until_stopped(read, &stop);
        assert!(held.is_some(), "a writer still holds the pipe");
        drop(write);
    }
}
