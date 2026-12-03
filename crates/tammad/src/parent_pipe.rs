//! Unix: the parent-death pipe Tamma Desktop hands the service it launches.
//!
//! The app creates a pipe, keeps the write end (close-on-exec, so nothing else it starts holds
//! it) and passes the read end to the service, naming its descriptor in [`DESKTOP_PIPE_ENV`]. The
//! app never writes to it. The kernel closes the write end when the app exits, however it exits
//! (quit, crash, force quit, `SIGKILL`), and the service's read then returns end-of-file at
//! once. [`crate::parent_watch`] treats that, and only that, as "the app is gone".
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

/// Reads and removes [`DESKTOP_PIPE_ENV`], so no process this one starts ever sees it. Call it
/// first thing in `main`, while the process is single-threaded. It touches no descriptor:
/// only a Desktop service then [`adopt`]s the one named.
pub fn take_env() -> Option<String> {
    let value = std::env::var_os(DESKTOP_PIPE_ENV)?;
    std::env::remove_var(DESKTOP_PIPE_ENV);
    Some(value.to_string_lossy().into_owned())
}

/// Why a named descriptor was not taken as the parent-death pipe. The service then watches the
/// app's process only; a bad descriptor never reads as "the app is gone".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadPipe {
    NotANumber,
    StandardStream,
    NotOpen,
    NotAPipe,
    NotReadOnly,
    NonBlocking,
    CloseOnExecFailed,
}

impl BadPipe {
    /// A fixed description for logs.
    pub fn reason(self) -> &'static str {
        match self {
            BadPipe::NotANumber => "not a descriptor number",
            BadPipe::StandardStream => "a standard stream",
            BadPipe::NotOpen => "not open",
            BadPipe::NotAPipe => "not a pipe",
            BadPipe::NotReadOnly => "not a read-only end",
            BadPipe::NonBlocking => "non-blocking",
            BadPipe::CloseOnExecFailed => "cannot be made close-on-exec",
        }
    }
}

/// Takes ownership of the descriptor `value` names, once it is verified to be the read end of a
/// pipe in blocking mode, and makes it close-on-exec so agent and tool processes never inherit
/// it. Call before any other thread or child process starts. A rejected descriptor is left
/// exactly as it was.
pub fn adopt(value: &str) -> Result<OwnedFd, BadPipe> {
    let fd: RawFd = value.trim().parse().map_err(|_| BadPipe::NotANumber)?;
    if fd < 0 {
        return Err(BadPipe::NotANumber);
    }
    if fd <= 2 {
        return Err(BadPipe::StandardStream);
    }
    // SAFETY: `fcntl(F_GETFL)` on any descriptor number is sound; it fails for one not open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(BadPipe::NotOpen);
    }
    // SAFETY: `fstat` only writes into this zero-initialised buffer, which we own.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above, on a descriptor just seen to be open.
    if unsafe { libc::fstat(fd, &mut st) } != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFIFO {
        return Err(BadPipe::NotAPipe);
    }
    if flags & libc::O_ACCMODE != libc::O_RDONLY {
        return Err(BadPipe::NotReadOnly);
    }
    if flags & libc::O_NONBLOCK != 0 {
        return Err(BadPipe::NonBlocking);
    }
    // SAFETY: `fcntl(F_SETFD)` on an open descriptor only changes its flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(BadPipe::CloseOnExecFailed);
    }
    // SAFETY: the descriptor is open, is the pipe passed to this process for this purpose, and
    // nothing else here owns it: the variable naming it was read once and removed.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Blocks until no process holds the write end any more (end-of-file): the app that launched
/// this service has exited. Data is ignored (the app never writes). A read error ends the wait
/// with `Err`, which says nothing about the app.
pub fn wait_closed(fd: OwnedFd) -> std::io::Result<()> {
    let mut pipe = std::fs::File::from(fd);
    let mut buf = [0u8; 64];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd as _, IntoRawFd as _};
    use std::time::Duration;

    fn named(fd: RawFd) -> String {
        fd.to_string()
    }

    #[test]
    fn only_a_blocking_read_end_of_a_pipe_is_adopted() {
        assert_eq!(adopt("three").unwrap_err(), BadPipe::NotANumber);
        assert_eq!(adopt("-4").unwrap_err(), BadPipe::NotANumber);
        assert_eq!(adopt("0").unwrap_err(), BadPipe::StandardStream);
        assert_eq!(adopt("2").unwrap_err(), BadPipe::StandardStream);
        assert_eq!(adopt("1000000").unwrap_err(), BadPipe::NotOpen);
        let file = tempfile::tempfile().unwrap();
        assert_eq!(
            adopt(&named(file.as_raw_fd())).unwrap_err(),
            BadPipe::NotAPipe
        );

        let (reader, writer) = std::io::pipe().unwrap();
        assert_eq!(
            adopt(&named(writer.as_raw_fd())).unwrap_err(),
            BadPipe::NotReadOnly,
            "the write end"
        );

        let (nb_reader, _nb_writer) = std::io::pipe().unwrap();
        let nb = nb_reader.as_raw_fd();
        // SAFETY: sets the flags of a descriptor this test owns.
        unsafe {
            let flags = libc::fcntl(nb, libc::F_GETFL);
            libc::fcntl(nb, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        assert_eq!(adopt(&named(nb)).unwrap_err(), BadPipe::NonBlocking);

        let fd = OwnedFd::from(reader).into_raw_fd();
        // SAFETY: clears the flags of a descriptor this test owns, as an inherited one has them.
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        let adopted = adopt(&format!(" {fd}\n")).expect("the read end");
        assert_eq!(adopted.as_raw_fd(), fd);
        // SAFETY: reads the flags of a descriptor this test owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        drop(writer);
    }

    #[test]
    fn the_wait_ends_only_once_the_last_writer_is_gone() {
        use std::io::Write as _;
        let (reader, mut writer) = std::io::pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(wait_closed(OwnedFd::from(reader)).is_ok());
        });
        // Data does not end the wait; only the writer closing does.
        writer.write_all(b"x").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(writer);
        assert!(rx
            .recv_timeout(Duration::from_secs(10))
            .expect("end-of-file once the writer closed"));
    }
}
