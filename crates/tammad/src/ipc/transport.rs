//! OS-local IPC endpoints.
//!
//! * **Unix (macOS/Linux):** a stream socket at `<state root>/daemon.sock`, mode `0600`, inside
//!   the `0700` state root. Every accepted peer's UID (via `SO_PEERCRED` / `getpeereid`) must
//!   match the daemon's own UID; anything else is dropped before a byte is read.
//! * **Windows:** a Named Pipe `\\.\pipe\tamma-<root digest>` created with
//!   `first_pipe_instance` (no squatting) and `reject_remote_clients` (no SMB peers).
//!
//! No TCP listener is ever created here.

use std::io;
use std::path::{Path, PathBuf};

use tamma_core::{PrincipalId, StateRoot};
use tokio::io::{AsyncRead, AsyncWrite};

/// Any bidirectional local stream.
pub trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> IpcStream for T {}

pub type BoxStream = Box<dyn IpcStream>;

/// The authenticated local peer, derived from transport credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub principal: PrincipalId,
    /// Peer process id from the transport credentials, when the platform reports it.
    pub pid: Option<u32>,
    /// Set once when the connection starts: the peer was verified as the configured native
    /// consent surface (see `ipc::native`). Never derived from anything the peer sends.
    pub consent_surface: bool,
    /// Verified user-session level established during `daemon.hello` (see `ipc::governance`).
    pub user_session: super::UserSessionKind,
}

pub use imp::{connect, Listener};

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use tokio::net::{UnixListener, UnixStream};

    /// Bound Unix socket. Unlinks its path on [`Listener::cleanup`].
    #[derive(Debug)]
    pub struct Listener {
        inner: UnixListener,
        path: PathBuf,
        owner_uid: u32,
    }

    impl Listener {
        /// Binds the endpoint. Must be called while holding the instance lock: any existing
        /// socket at the path is then provably stale and is removed. Non-socket files are
        /// never deleted.
        pub fn bind(root: &StateRoot) -> io::Result<Listener> {
            root.check_socket_path()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
            let path = root.socket_path();
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(&path)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} exists and is not a socket", path.display()),
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let inner = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            // The socket inode is created by this process, so its owner is our effective UID.
            let owner_uid = std::fs::metadata(&path)?.uid();
            Ok(Listener {
                inner,
                path,
                owner_uid,
            })
        }

        pub fn endpoint(&self) -> &Path {
            &self.path
        }

        /// Accepts the next same-user peer; foreign UIDs are rejected and skipped.
        pub async fn accept(&mut self) -> io::Result<(BoxStream, Peer)> {
            loop {
                let (stream, _) = self.inner.accept().await?;
                let (uid, pid) = match stream.peer_cred() {
                    Ok(cred) => (cred.uid(), cred.pid().and_then(|p| u32::try_from(p).ok())),
                    Err(e) => {
                        tracing::warn!(error = %e, "rejecting peer without credentials");
                        continue;
                    }
                };
                if uid != self.owner_uid {
                    tracing::warn!(peer_uid = uid, "rejecting peer with foreign uid");
                    continue;
                }
                return Ok((
                    Box::new(stream),
                    Peer {
                        principal: PrincipalId::local_user(uid),
                        pid,
                        consent_surface: false,
                        user_session: crate::ipc::UserSessionKind::None,
                    },
                ));
            }
        }

        /// Unlinks the socket path (call before releasing the instance lock).
        pub fn cleanup(self) {
            drop(self.inner);
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Connects to a daemon endpoint.
    pub async fn connect(endpoint: &Path) -> io::Result<BoxStream> {
        Ok(Box::new(UnixStream::connect(endpoint).await?))
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

    const ERROR_PIPE_BUSY: i32 = 231;

    /// Named Pipe server; keeps one pending instance ready to accept.
    #[derive(Debug)]
    pub struct Listener {
        name: String,
        path: PathBuf,
        next: NamedPipeServer,
    }

    impl Listener {
        // TODO(D2-1 follow-up): attach an explicit owner-SID-only DACL via
        // `SECURITY_ATTRIBUTES` (requires a reviewed `unsafe` FFI shim). Until then the
        // default pipe DACL (creator owner, SYSTEM, Administrators full control) applies.
        pub fn bind(root: &StateRoot) -> io::Result<Listener> {
            let name = root.pipe_name();
            let next = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)?;
            Ok(Listener {
                path: PathBuf::from(&name),
                name,
                next,
            })
        }

        pub fn endpoint(&self) -> &Path {
            &self.path
        }

        pub async fn accept(&mut self) -> io::Result<(BoxStream, Peer)> {
            self.next.connect().await?;
            let fresh = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            let connected = std::mem::replace(&mut self.next, fresh);
            let user = std::env::var("USERNAME").unwrap_or_else(|_| "windows".into());
            Ok((
                Box::new(connected),
                Peer {
                    principal: PrincipalId::local_user(user),
                    // Named-pipe client PIDs need an unsafe Win32 call; consent stays unavailable.
                    pid: None,
                    consent_surface: false,
                    user_session: crate::ipc::UserSessionKind::None,
                },
            ))
        }

        pub fn cleanup(self) {}
    }

    pub async fn connect(endpoint: &Path) -> io::Result<BoxStream> {
        let name = endpoint.as_os_str();
        loop {
            match ClientOptions::new().open(name) {
                Ok(client) => return Ok(Box::new(client)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}
