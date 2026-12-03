//! Unix: the parent-death pipe Tamma Desktop hands the service it launches.
//!
//! The app creates a pipe, keeps the write end (close-on-exec, so nothing else it starts holds
//! it) and passes the read end to the service, naming its descriptor in [`DESKTOP_PIPE_ENV`]. The
//! app never writes to it. The kernel closes the write end when the app exits, however it exits
//! (quit, crash, force quit, `SIGKILL`), and the service's read then returns end-of-file at
//! once. [`crate::parent_watch`] treats that as "the app is gone".
//!
//! The only module besides the Windows shims that uses `unsafe`: `fstat`/`fcntl` on the
//! inherited descriptor and taking ownership of it. Everything else inherits
//! `#![deny(unsafe_code)]` from the crate root.
#![allow(unsafe_code)]

use std::io::Read as _;
use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};

/// Environment variable naming the inherited read end. An environment variable rather than a
/// flag, so an older `tammad` found on `PATH` ignores it instead of refusing to start.
pub const DESKTOP_PIPE_ENV: &str = "TAMMA_DESKTOP_PIPE_FD";

/// Claims the pipe named in [`DESKTOP_PIPE_ENV`] and removes the variable, so no process this
/// service starts sees it. Call once, before any other thread starts. `None` when the variable is
/// unset or does not name an open pipe (it is then ignored).
pub fn adopt_from_env() -> Option<OwnedFd> {
    let raw = std::env::var_os(DESKTOP_PIPE_ENV)?;
    std::env::remove_var(DESKTOP_PIPE_ENV);
    let fd: RawFd = raw.to_str()?.trim().parse().ok()?;
    adopt(fd)
}

fn adopt(fd: RawFd) -> Option<OwnedFd> {
    // Standard streams are never the pipe.
    if fd <= 2 {
        return None;
    }
    // SAFETY: `fstat` only writes into this zero-initialised buffer, which we own.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fstat` on any descriptor number is sound; it fails for one that is not open.
    if unsafe { libc::fstat(fd, &mut st) } != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFIFO {
        return None;
    }
    // Close-on-exec: agent and tool processes this service starts never inherit it.
    // SAFETY: `fcntl(F_SETFD)` on an open descriptor only changes its flags.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: the descriptor is open (`fstat` succeeded) and was passed to this process for this
    // purpose only. Nothing else here owns it: the variable naming it is read once and removed.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Blocks until no process holds the write end any more: the app that launched this service
/// has exited. Data is ignored (the app never writes).
pub fn wait_closed(fd: OwnedFd) {
    let mut pipe = std::fs::File::from(fd);
    let mut buf = [0u8; 64];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd as _, IntoRawFd as _};
    use std::time::Duration;

    #[test]
    fn only_an_open_pipe_is_adopted() {
        assert!(adopt(0).is_none() && adopt(2).is_none(), "standard streams");
        let file = tempfile::tempfile().unwrap();
        assert!(adopt(file.as_raw_fd()).is_none(), "a regular file");
        assert!(adopt(1_000_000).is_none(), "not open");

        let (reader, writer) = std::io::pipe().unwrap();
        let fd = OwnedFd::from(reader).into_raw_fd();
        let adopted = adopt(fd).expect("a pipe");
        assert_eq!(adopted.as_raw_fd(), fd);
        // SAFETY: reads the flags of a descriptor this test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        drop(writer);
    }

    #[test]
    fn the_read_returns_once_the_last_writer_is_gone() {
        use std::io::Write as _;
        let (reader, mut writer) = std::io::pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            wait_closed(OwnedFd::from(reader));
            let _ = tx.send(());
        });
        // Data does not end the wait; only the writer closing does.
        writer.write_all(b"x").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(writer);
        rx.recv_timeout(Duration::from_secs(10))
            .expect("end-of-file once the writer closed");
    }
}
