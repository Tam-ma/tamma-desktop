//! One app per Tamma home.
//!
//! `tauri-plugin-single-instance` names its lock after the compiled bundle identifier, so a
//! second copy of the app with its own `TAMMA_HOME` (the benchmark build) took over the person's
//! own app: their launches and `tamma://` links were handed to the other copy. This guard is
//! keyed on the data home instead, resolved the way the daemon link resolves it and then
//! canonicalized like the daemon does, so the app and its daemon agree on one identity.
//!
//! * Separate homes are separate instances; two launches with the same home collapse into one.
//! * Ownership is a lock file in the home, released synchronously on exit and restart:
//!   an exclusive `flock` on Unix, an exclusive-write share mode on Windows (which also records
//!   the owner's pid for clients to check).
//! * Hand-off: Unix listens on `<home>/desktop.sock` (or `/tmp/tamma-<uid>/desktop-<id>.sock`,
//!   owner-only, when the home is too long for `sun_path`); both ends check the peer's UID.
//!   Windows uses the pipe `\\.\pipe\tamma-desktop-<id>`; clients connect at identification
//!   level and only talk to the pipe server whose pid the owner recorded.
//! * A later launch sends its working directory and arguments and exits only after the first
//!   instance acknowledges them; if no instance answers in time it exits without starting a
//!   second UI. The first instance runs them on the UI thread: deep-link plugin, then focus.
//!
//! `<id>` is a short digest of the canonical home; raw paths never reach a name or a log.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tauri::{plugin::TauriPlugin, AppHandle, Manager, Runtime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest hand-off we accept (cwd + argv).
const MAX_PAYLOAD: usize = 64 * 1024;
/// How long a later launch keeps trying to reach the first instance.
const FORWARD_DEADLINE: Duration = Duration::from_secs(5);
const FORWARD_RETRY: Duration = Duration::from_millis(25);
/// How long the first instance waits on a connected peer.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// How long releasing the home waits for the listener to close (and, on Windows, how long a
/// new owner waits for its predecessor's pipe to go away).
const STOP_TIMEOUT: Duration = Duration::from_secs(1);
/// Sent back once a hand-off has been queued for the UI.
const ACK: u8 = 0x06;

/// The instance identity derived from the canonical Tamma home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceKey {
    root: PathBuf,
    id: String,
}

impl InstanceKey {
    /// Key for an already canonical home. The id is the first 16 hex digits of a
    /// domain-separated SHA-256 of the path, so it is stable across releases.
    pub fn for_root(canonical_root: &Path) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"tamma-desktop-single-instance\0");
        #[cfg(unix)]
        hasher.update(std::os::unix::ffi::OsStrExt::as_bytes(
            canonical_root.as_os_str(),
        ));
        #[cfg(not(unix))]
        hasher.update(canonical_root.to_string_lossy().as_bytes());
        let id = hasher.finalize()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        InstanceKey {
            root: canonical_root.to_path_buf(),
            id,
        }
    }

    /// Resolves the home like the daemon link (`TAMMA_HOME` if absolute, else `~/.tamma`),
    /// then creates and canonicalizes it like the daemon's `StateRoot`. `None` when the home
    /// is unusable; the daemon link reports that case itself.
    pub fn resolve(env_home: Option<&str>, user_home: Option<&Path>) -> Option<Self> {
        let raw = crate::ipc::tamma_home(env_home, user_home)?;
        let root = tamma_core::StateRoot::open(&raw).ok()?;
        Some(Self::for_root(root.path()))
    }

    /// The key for this process's environment.
    pub fn current() -> Option<Self> {
        let env = std::env::var("TAMMA_HOME").ok();
        Self::resolve(env.as_deref(), crate::daemon_link::user_home().as_deref())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The hand-off endpoint (socket path or pipe name).
    pub fn endpoint(&self) -> PathBuf {
        #[cfg(unix)]
        {
            let inside = self.root.join("desktop.sock");
            if inside.as_os_str().len() <= tamma_core::paths::MAX_UNIX_SOCKET_PATH {
                inside
            } else {
                runtime_dir().join(format!("desktop-{}.sock", self.id))
            }
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"\\.\pipe\tamma-desktop-{}", self.id))
        }
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join("desktop.lock")
    }
}

/// True when this process uses the default home (`~/.tamma`). Only that copy registers
/// `tamma://` with the OS at runtime, so a copy on another home (the benchmark build) cannot
/// point the person's links at itself.
pub fn is_default_home(env_home: Option<&str>, user_home: Option<&Path>) -> bool {
    match env_home.map(str::trim) {
        None | Some("") => return true,
        Some(_) => {}
    }
    let (Some(chosen), Some(default)) = (
        crate::ipc::tamma_home(env_home, user_home),
        crate::ipc::tamma_home(None, user_home),
    ) else {
        return false;
    };
    match (
        std::fs::canonicalize(&chosen),
        std::fs::canonicalize(&default),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => chosen == default,
    }
}

#[cfg(unix)]
fn uid() -> u32 {
    // SAFETY: `getuid` has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Owner-only fallback directory for sockets whose home path is too long for `sun_path`.
#[cfg(unix)]
fn runtime_dir() -> PathBuf {
    PathBuf::from(format!("/tmp/tamma-{}", uid()))
}

/// Creates `dir` owner-only if missing, and refuses one another user owns or could write to.
#[cfg(unix)]
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "hand-off directory is not private",
        ));
    }
    Ok(())
}

/// What a later launch hands to the first one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub cwd: String,
    pub args: Vec<String>,
}

impl Payload {
    pub fn current() -> Self {
        Payload {
            cwd: std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            args: std::env::args_os()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
        }
    }

    /// `u32` little-endian length, then cwd and each argument separated by NUL (neither can
    /// contain one).
    fn encode(&self) -> Vec<u8> {
        let mut body = self.cwd.clone().into_bytes();
        for arg in &self.args {
            body.push(0);
            body.extend_from_slice(arg.as_bytes());
        }
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend(body);
        out
    }

    fn decode(body: &[u8]) -> Self {
        let text = String::from_utf8_lossy(body);
        let mut parts = text.split('\0');
        let cwd = parts.next().unwrap_or_default().to_owned();
        Payload {
            cwd,
            args: parts.map(str::to_owned).collect(),
        }
    }
}

/// Outcome of [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// This process is the instance for its home; call [`Primary::serve`].
    Primary(Primary),
    /// The instance that owns this home acknowledged the payload; exit.
    Forwarded,
    /// Another process owns this home but never acknowledged the payload; exit without
    /// starting a second UI.
    Unanswered,
}

/// The first instance's lock and listener, not yet serving.
#[derive(Debug)]
pub struct Primary {
    lock: std::fs::File,
    #[cfg(unix)]
    listener: std::os::unix::net::UnixListener,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(windows)]
    server: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    #[cfg(windows)]
    name: String,
}

/// Becomes the instance for `key`'s home, or hands `payload` to the one that already is.
/// `rt` serves the hand-off later and drives the client side now; call this outside async code.
pub fn claim(
    key: &InstanceKey,
    payload: &Payload,
    rt: &tokio::runtime::Handle,
) -> io::Result<Claim> {
    claim_within(key, payload, rt, FORWARD_DEADLINE)
}

/// [`claim`] with an explicit hand-off deadline. Every failed hand-off (owner starting up,
/// shutting down, busy, or not who it claims to be) retries ownership first.
fn claim_within(
    key: &InstanceKey,
    payload: &Payload,
    rt: &tokio::runtime::Handle,
    within: Duration,
) -> io::Result<Claim> {
    let deadline = Instant::now() + within;
    let bytes = payload.encode();
    loop {
        if let Some(primary) = imp::try_own(key, rt)? {
            return Ok(Claim::Primary(primary));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Claim::Unanswered);
        }
        let sent = rt.block_on(async { tokio::time::timeout(left, hand_off(key, &bytes)).await });
        if matches!(sent, Ok(Ok(()))) {
            return Ok(Claim::Forwarded);
        }
        std::thread::sleep(FORWARD_RETRY.min(left));
    }
}

/// One hand-off attempt: connect to the verified owner, send, wait for its acknowledgement.
async fn hand_off(key: &InstanceKey, bytes: &[u8]) -> io::Result<()> {
    let mut stream = imp::connect(key).await?;
    stream.write_all(bytes).await?;
    stream.flush().await?;
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack).await?;
    if ack[0] == ACK {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad acknowledgement",
        ))
    }
}

/// Serving the hand-off; dropping it stops listening and releases the home before it returns,
/// so a restarted app never hands itself to the instance that is exiting.
#[derive(Debug)]
pub struct Serving {
    task: tokio::task::JoinHandle<()>,
    /// Disconnects once the accept loop (and the listener it owns) is dropped.
    stopped: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    #[cfg(unix)]
    socket: PathBuf,
    // Released last, after the listener is gone.
    _lock: std::fs::File,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
        if let Ok(stopped) = self.stopped.lock() {
            let _ = stopped.recv_timeout(STOP_TIMEOUT);
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Called with each later launch's payload; returns whether it was accepted (queued).
type Dispatch = Arc<dyn Fn(Payload) -> bool + Send + Sync>;

impl Primary {
    /// Accepts later launches on `rt`. `on_launch` must not block; it returns whether the
    /// payload was accepted, and only then is the later launch acknowledged.
    pub fn serve<F>(self, rt: &tokio::runtime::Handle, on_launch: F) -> Serving
    where
        F: Fn(Payload) -> bool + Send + Sync + 'static,
    {
        imp::serve(self, rt, Arc::new(on_launch))
    }
}

/// Reads one length-prefixed payload.
async fn read_payload<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Payload> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "payload too large",
        ));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Payload::decode(&body))
}

/// Serves one connected later launch.
async fn answer<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, on_launch: Dispatch) {
    let Ok(Ok(payload)) = tokio::time::timeout(READ_TIMEOUT, read_payload(&mut stream)).await
    else {
        return;
    };
    if on_launch(payload) && stream.write_all(&[ACK]).await.is_ok() {
        let _ = stream.flush().await;
        // Hold the connection until the client has read the acknowledgement and hung up.
        let _ = tokio::time::timeout(READ_TIMEOUT, stream.read(&mut [0u8; 1])).await;
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    use rustix::fs::{flock, FlockOperation};

    /// The socket path, after checking the fallback directory (if used) is ours alone.
    fn prepare_endpoint(key: &InstanceKey) -> io::Result<PathBuf> {
        let socket = key.endpoint();
        if !socket.starts_with(&key.root) {
            ensure_private_dir(&runtime_dir())?;
        }
        Ok(socket)
    }

    pub(super) fn try_own(
        key: &InstanceKey,
        _rt: &tokio::runtime::Handle,
    ) -> io::Result<Option<Primary>> {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(key.lock_path())?;
        match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(e) if e == rustix::io::Errno::WOULDBLOCK => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        // We own the home: whatever socket is there belongs to a dead instance.
        let socket = prepare_endpoint(key)?;
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Some(Primary {
            lock,
            listener,
            socket,
        }))
    }

    /// Connects to the owner, refusing a listener run by another user.
    pub(super) async fn connect(key: &InstanceKey) -> io::Result<tokio::net::UnixStream> {
        let stream = tokio::net::UnixStream::connect(prepare_endpoint(key)?).await?;
        if !stream.peer_cred().is_ok_and(|c| c.uid() == uid()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "hand-off listener belongs to another user",
            ));
        }
        Ok(stream)
    }

    pub(super) fn serve(
        primary: Primary,
        rt: &tokio::runtime::Handle,
        on_launch: Dispatch,
    ) -> Serving {
        let Primary {
            lock,
            listener,
            socket,
        } = primary;
        let listener = {
            let _enter = rt.enter();
            tokio::net::UnixListener::from_std(listener)
        };
        let me = uid();
        let (stop_tx, stopped) = std::sync::mpsc::channel::<()>();
        let task = rt.spawn(async move {
            let _stop_tx = stop_tx;
            let Ok(listener) = listener else {
                eprintln!("single instance: cannot listen for later launches");
                return;
            };
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    tokio::time::sleep(FORWARD_RETRY).await;
                    continue;
                };
                // The later launch stays connected until our acknowledgement, so its
                // credentials are still readable here.
                if !stream.peer_cred().is_ok_and(|c| c.uid() == me) {
                    continue;
                }
                tokio::spawn(answer(stream, on_launch.clone()));
            }
        });
        Serving {
            task,
            stopped: std::sync::Mutex::new(stopped),
            socket,
            _lock: lock,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::io::{Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, ServerOptions};

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;

    pub(super) fn try_own(
        key: &InstanceKey,
        rt: &tokio::runtime::Handle,
    ) -> io::Result<Option<Primary>> {
        // Others may read the owner's pid but not open the lock for writing while we hold it.
        let lock = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(key.lock_path())
        {
            Ok(lock) => lock,
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => return Ok(None),
            Err(e) => return Err(e),
        };
        lock.set_len(0)?;
        (&lock).write_all(std::process::id().to_string().as_bytes())?;

        let name = key.endpoint().to_string_lossy().into_owned();
        // A predecessor that just released the home can hold its pipe a moment longer.
        let deadline = Instant::now() + STOP_TIMEOUT;
        let server = loop {
            let created = {
                let _enter = rt.enter();
                ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create(&name)
            };
            match created {
                Ok(server) => break Some(server),
                Err(e)
                    if e.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(FORWARD_RETRY);
                }
                Err(_) => {
                    eprintln!("single instance: cannot listen for later launches");
                    break None;
                }
            }
        };
        Ok(Some(Primary { lock, server, name }))
    }

    /// The pid the current owner recorded in the lock file.
    fn owner_pid(key: &InstanceKey) -> Option<u32> {
        let mut recorded = String::new();
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(key.lock_path())
            .ok()?
            .read_to_string(&mut recorded)
            .ok()?;
        recorded.trim().parse().ok()
    }

    /// Connects at identification level (tokio's default), refuses any pipe server that is not
    /// the recorded owner, then lets the owner take the foreground before it reads our launch.
    pub(super) async fn connect(key: &InstanceKey) -> io::Result<NamedPipeClient> {
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

        let client = ClientOptions::new().open(key.endpoint())?;
        let mut pid = 0u32;
        // SAFETY: `client` is an open pipe handle for the duration of the call and `pid` is a
        // valid out-pointer.
        if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle() as _, &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 || owner_pid(key) != Some(pid) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pipe server is not the home's owner",
            ));
        }
        // SAFETY: plain FFI call with a process id.
        unsafe { AllowSetForegroundWindow(pid) };
        Ok(client)
    }

    pub(super) fn serve(
        primary: Primary,
        rt: &tokio::runtime::Handle,
        on_launch: Dispatch,
    ) -> Serving {
        let Primary { lock, server, name } = primary;
        let (stop_tx, stopped) = std::sync::mpsc::channel::<()>();
        let task = rt.spawn(async move {
            let _stop_tx = stop_tx;
            let Some(mut server) = server else {
                return;
            };
            loop {
                let connected = server.connect().await;
                // Keep a listening instance at all times so the name stays ours.
                let fresh = match ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(&name)
                {
                    Ok(fresh) => fresh,
                    Err(_) => {
                        eprintln!("single instance: cannot listen for later launches");
                        return;
                    }
                };
                let current = std::mem::replace(&mut server, fresh);
                if connected.is_ok() {
                    tokio::spawn(answer(current, on_launch.clone()));
                }
            }
        });
        Serving {
            task,
            stopped: std::sync::Mutex::new(stopped),
            _lock: lock,
        }
    }
}

/// Holds [`Serving`] in the app's resource table, which Tauri clears in
/// `cleanup_before_exit` (exit and restart), so the next process can take over the home.
struct ServingResource(#[allow(dead_code)] Serving);

impl tauri::Resource for ServingResource {}

/// Claims this home before anything else starts. Exits the process when another instance owns
/// it, whether or not it answered. `None` means the guard is off (unusable home or lock):
/// launch normally.
pub fn claim_or_exit() -> Option<Primary> {
    let key = InstanceKey::current()?;
    let rt = tauri::async_runtime::handle();
    match claim(&key, &Payload::current(), rt.inner()) {
        Ok(Claim::Primary(primary)) => Some(primary),
        Ok(Claim::Forwarded) => std::process::exit(0),
        Ok(Claim::Unanswered) => {
            eprintln!(
                "single instance: Tamma is already running for this home but did not respond"
            );
            std::process::exit(1)
        }
        Err(e) => {
            eprintln!(
                "single instance: guard unavailable ({:?}), launching normally",
                e.kind()
            );
            None
        }
    }
}

/// Serves later launches for this home. Each one runs on the UI thread once the event loop
/// is up (so after every plugin and the shell's setup): its arguments go to the deep-link
/// plugin, then to `on_launch` (which focuses the window).
pub fn plugin<R: Runtime, F>(primary: Option<Primary>, on_launch: F) -> TauriPlugin<R>
where
    F: Fn(&AppHandle<R>, Vec<String>, String) + Send + Sync + 'static,
{
    let on_launch = Arc::new(on_launch);
    tauri::plugin::Builder::new("tamma-single-instance")
        .setup(move |app, _api| {
            if let Some(primary) = primary {
                let handle = app.clone();
                let rt = tauri::async_runtime::handle();
                let serving = primary.serve(rt.inner(), move |payload| {
                    let app = handle.clone();
                    let on_launch = on_launch.clone();
                    handle
                        .run_on_main_thread(move || {
                            if let Some(deep_link) =
                                app.try_state::<tauri_plugin_deep_link::DeepLink<R>>()
                            {
                                deep_link.handle_cli_arguments(payload.args.iter());
                            }
                            on_launch(&app, payload.args, payload.cwd);
                        })
                        .is_ok()
                });
                app.resources_table().add(ServingResource(serving));
            }
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical_home(dir: &Path) -> InstanceKey {
        InstanceKey::resolve(dir.to_str(), None).expect("home resolves")
    }

    #[test]
    fn different_homes_get_different_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let a = canonical_home(&tmp.path().join("a"));
        let b = canonical_home(&tmp.path().join("b"));
        assert_ne!(a.id(), b.id());
        assert_ne!(a.endpoint(), b.endpoint());
    }

    #[test]
    fn trailing_slash_and_dot_segments_name_the_same_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let a = canonical_home(&home);
        let slash = format!("{}/", home.display());
        let b = InstanceKey::resolve(Some(&slash), None).unwrap();
        let c = canonical_home(&home.join("..").join("home"));
        assert_eq!(a, b);
        assert_eq!(a, c);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_is_the_same_home() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        assert_eq!(canonical_home(&real), canonical_home(&alias));
    }

    #[test]
    fn default_home_matches_an_explicit_one_and_is_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let default = InstanceKey::resolve(None, Some(tmp.path())).unwrap();
        let again = InstanceKey::resolve(Some("  "), Some(tmp.path())).unwrap();
        let explicit = canonical_home(&tmp.path().join(".tamma"));
        assert_eq!(default, again);
        assert_eq!(default, explicit);
        // The id must not drift between releases, or an upgraded app would miss a running one.
        let fixed = InstanceKey::for_root(Path::new("/home/dev/.tamma"));
        assert_eq!(fixed.id(), "b9aeb0eb59802a3f");
    }

    #[test]
    fn relative_home_disables_the_guard() {
        assert_eq!(InstanceKey::resolve(Some("relative/home"), None), None);
    }

    #[test]
    fn only_the_default_home_registers_the_protocol() {
        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path();
        std::fs::create_dir(user.join(".tamma")).unwrap();
        let bench = user.join("bench");
        std::fs::create_dir(&bench).unwrap();
        assert!(is_default_home(None, Some(user)));
        assert!(is_default_home(Some(" "), Some(user)));
        let explicit = format!("{}/", user.join(".tamma").display());
        assert!(is_default_home(Some(&explicit), Some(user)));
        assert!(!is_default_home(bench.to_str(), Some(user)));
        assert!(!is_default_home(Some("relative"), Some(user)));
    }

    #[test]
    fn names_carry_a_digest_not_the_path() {
        let key = InstanceKey::for_root(Path::new("/home/dev/very-private-name/.tamma"));
        assert!(key.id().len() == 16 && key.id().chars().all(|c| c.is_ascii_hexdigit()));
        let long_key = InstanceKey::for_root(&Path::new("/home/dev").join("x".repeat(200)));
        assert!(!long_key.endpoint().to_string_lossy().contains("xxxx"));
        #[cfg(unix)]
        assert!(long_key.endpoint().as_os_str().len() <= tamma_core::paths::MAX_UNIX_SOCKET_PATH);
        #[cfg(windows)]
        assert!(!key
            .endpoint()
            .to_string_lossy()
            .contains("very-private-name"));
    }

    #[cfg(unix)]
    #[test]
    fn fallback_directory_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let fresh = tmp.path().join("fresh");
        ensure_private_dir(&fresh).unwrap();
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let open = tmp.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ensure_private_dir(&open).is_err());
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
    }

    #[test]
    fn payload_round_trips() {
        let p = Payload {
            cwd: "/home/dev/work".into(),
            args: vec!["tamma".into(), "tamma://open?x=1|2".into(), String::new()],
        };
        let wire = p.encode();
        assert_eq!(Payload::decode(&wire[4..]), p);
    }

    fn payload(arg: &str) -> Payload {
        Payload {
            cwd: "/home/dev".into(),
            args: vec!["tamma".into(), arg.into()],
        }
    }

    async fn claim_off_thread(key: &InstanceKey, p: Payload, within: Duration) -> Claim {
        let (rt, key) = (tokio::runtime::Handle::current(), key.clone());
        tokio::task::spawn_blocking(move || claim_within(&key, &p, &rt, within))
            .await
            .unwrap()
            .unwrap()
    }

    /// Bounds a whole live test, including blocking claims, so a hang fails instead of stalling CI.
    async fn bounded<F: std::future::Future<Output = ()>>(test: F) {
        tokio::time::timeout(Duration::from_secs(30), test)
            .await
            .expect("live single-instance test timed out");
    }

    #[test]
    fn synchronous_claim_delivers_payload_to_the_primary() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let rt = runtime.handle();
        let tmp = tempfile::tempdir().unwrap();
        let home = canonical_home(tmp.path());
        let Claim::Primary(first) = claim(&home, &payload("first"), rt).unwrap() else {
            panic!("first launch must own its home");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let _serving = first.serve(rt, move |p| tx.send(p).is_ok());
        let second = payload("tamma://inbox");

        assert!(matches!(
            claim(&home, &second, rt).unwrap(),
            Claim::Forwarded
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), second);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn separate_homes_run_side_by_side_and_one_home_forwards() {
        bounded(async {
            let tmp = tempfile::tempdir().unwrap();
            let mine = canonical_home(&tmp.path().join("mine"));
            let bench = canonical_home(&tmp.path().join("bench"));
            let rt = tokio::runtime::Handle::current();

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let Claim::Primary(first) =
                claim_off_thread(&mine, payload("first"), FORWARD_DEADLINE).await
            else {
                panic!("first launch must own its home");
            };
            let mine_tx = tx.clone();
            let serving = first.serve(&rt, move |p| mine_tx.send(("mine", p)).is_ok());

            // The benchmark copy's home is its own instance.
            let Claim::Primary(other) =
                claim_off_thread(&bench, payload("bench"), FORWARD_DEADLINE).await
            else {
                panic!("a different home must not be forwarded");
            };
            let bench_serving = other.serve(&rt, move |p| tx.send(("bench", p)).is_ok());

            // A second launch on my home reaches my instance, deep link included.
            let link = "tamma://open?project=1";
            let second = claim_off_thread(&mine, payload(link), FORWARD_DEADLINE).await;
            assert!(matches!(second, Claim::Forwarded));
            assert_eq!(rx.recv().await.unwrap(), ("mine", payload(link)));

            let second_bench = payload("second bench");
            assert!(matches!(
                claim_off_thread(&bench, second_bench.clone(), FORWARD_DEADLINE).await,
                Claim::Forwarded
            ));
            assert_eq!(rx.recv().await.unwrap(), ("bench", second_bench));

            // Several launches at once all arrive.
            let launches: Vec<_> = (0..6)
                .map(|i| {
                    let mine = mine.clone();
                    tokio::spawn(async move {
                        claim_off_thread(&mine, payload(&format!("burst-{i}")), FORWARD_DEADLINE)
                            .await
                    })
                })
                .collect();
            for launch in launches {
                assert!(matches!(launch.await.unwrap(), Claim::Forwarded));
            }
            let mut burst: Vec<_> = Vec::new();
            for _ in 0..6 {
                let (who, p) = rx.recv().await.unwrap();
                assert_eq!(who, "mine");
                burst.push(p.args[1].clone());
            }
            burst.sort();
            assert_eq!(
                burst,
                (0..6).map(|i| format!("burst-{i}")).collect::<Vec<_>>()
            );

            // Once the first instance lets go (exit or restart), the next launch takes over.
            drop(serving);
            let next = claim_off_thread(&mine, payload("next"), FORWARD_DEADLINE).await;
            assert!(matches!(next, Claim::Primary(_)));
            drop(next);
            drop(bench_serving);
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_owner_that_never_accepts_is_not_replaced() {
        bounded(async {
            let tmp = tempfile::tempdir().unwrap();
            let home = canonical_home(&tmp.path().join("home"));
            let rt = tokio::runtime::Handle::current();
            let Claim::Primary(first) =
                claim_off_thread(&home, payload("first"), FORWARD_DEADLINE).await
            else {
                panic!("first launch must own its home");
            };
            let _serving = first.serve(&rt, |_| false);
            let second =
                claim_off_thread(&home, payload("second"), Duration::from_millis(300)).await;
            assert!(matches!(second, Claim::Unanswered));
        })
        .await;
    }
}
