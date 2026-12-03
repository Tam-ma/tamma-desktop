//! One app per Tamma home.
//!
//! `tauri-plugin-single-instance` names its lock after the compiled bundle identifier, so a
//! second copy of the app with its own `TAMMA_HOME` (the benchmark build) took over the person's
//! own app: their launches and `tamma://` links were handed to the other copy. This guard is
//! keyed on the data home instead, resolved the way the daemon link resolves it and then
//! canonicalized like the daemon does, so the app and its daemon agree on one identity.
//!
//! * Separate homes are separate instances; two launches with the same home collapse into one.
//! * Unix: an exclusive `flock` on `<home>/desktop.lock` decides the first instance, which
//!   listens on `<home>/desktop.sock` (owner-only home; peers must share our UID). A home too long
//!   for `sun_path` falls back to `/tmp/tamma-desktop-<id>.sock`.
//! * Windows: a Named Pipe `\\.\pipe\tamma-desktop-<id>` created with `first_pipe_instance`
//!   decides the first instance and carries the hand-off.
//!
//! `<id>` is a short digest of the canonical home; raw paths never reach a name or a log.
//! Later launches send their working directory and arguments, then exit; the first instance
//! forwards them to the deep-link plugin and focuses its window.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauri::{plugin::TauriPlugin, AppHandle, Manager, Runtime};

/// Largest hand-off we accept (cwd + argv).
const MAX_PAYLOAD: usize = 64 * 1024;
/// How long a later launch keeps trying to reach the first instance.
const FORWARD_DEADLINE: Duration = Duration::from_secs(2);
const FORWARD_RETRY: Duration = Duration::from_millis(25);
/// How long the first instance waits for a connected peer's message.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// How long releasing the home waits for the listener to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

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
                PathBuf::from(format!("/tmp/tamma-desktop-{}.sock", self.id))
            }
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"\\.\pipe\tamma-desktop-{}", self.id))
        }
    }

    #[cfg(unix)]
    fn lock_path(&self) -> PathBuf {
        self.root.join("desktop.lock")
    }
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
    /// Another instance owns this home and received the payload; exit.
    Forwarded,
}

/// The first instance's lock and listener, not yet serving.
#[derive(Debug)]
pub struct Primary {
    #[cfg(unix)]
    lock: std::fs::File,
    #[cfg(unix)]
    listener: std::os::unix::net::UnixListener,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(windows)]
    server: tokio::net::windows::named_pipe::NamedPipeServer,
    #[cfg(windows)]
    name: String,
}

/// Becomes the instance for `key`'s home, or hands `payload` to the one that already is.
/// `rt` is the runtime that will serve the hand-off (Windows pipes register with it now).
/// Retries for a moment while the other instance is starting up or shutting down.
pub fn claim(
    key: &InstanceKey,
    payload: &Payload,
    rt: &tokio::runtime::Handle,
) -> io::Result<Claim> {
    let deadline = std::time::Instant::now() + FORWARD_DEADLINE;
    loop {
        if let Some(primary) = imp::try_own(key, rt)? {
            return Ok(Claim::Primary(primary));
        }
        match imp::connect(key) {
            Ok(mut stream) => {
                imp::before_send(&stream);
                stream.write_all(&payload.encode())?;
                stream.flush()?;
                imp::handed_off(&stream);
                return Ok(Claim::Forwarded);
            }
            Err(e) if imp::retryable(&e) && std::time::Instant::now() < deadline => {
                std::thread::sleep(FORWARD_RETRY);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Serving the hand-off; dropping it stops listening and releases the home before it returns,
/// so a restarted app never hands itself to the instance that is exiting.
#[derive(Debug)]
pub struct Serving {
    task: tokio::task::JoinHandle<()>,
    /// Disconnects once the task's future (and the listener it owns) is dropped.
    stopped: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    #[cfg(unix)]
    socket: PathBuf,
    // Released last, after the socket is gone, so the next owner never loses its own socket.
    #[cfg(unix)]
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

impl Primary {
    /// Accepts later launches on `rt`, calling `on_launch` with each one's payload.
    pub fn serve<F>(self, rt: &tokio::runtime::Handle, on_launch: F) -> Serving
    where
        F: FnMut(Payload) + Send + 'static,
    {
        imp::serve(self, rt, on_launch)
    }
}

/// Reads one length-prefixed payload.
async fn read_payload<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> io::Result<Payload> {
    use tokio::io::AsyncReadExt;
    let read = async {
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
    };
    tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "hand-off timed out"))?
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    use rustix::fs::{flock, FlockOperation};
    use tokio::io::AsyncWriteExt;

    /// Sent back once a hand-off is read.
    const ACK: u8 = 1;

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
        let socket = key.endpoint();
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

    pub(super) fn connect(key: &InstanceKey) -> io::Result<UnixStream> {
        UnixStream::connect(key.endpoint())
    }

    pub(super) fn retryable(e: &io::Error) -> bool {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        )
    }

    pub(super) fn before_send(_stream: &UnixStream) {}

    /// Waits (briefly) for the first instance's acknowledgement before this launch exits.
    pub(super) fn handed_off(mut stream: &UnixStream) {
        use std::io::Read;
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.read(&mut [0u8; 1]);
    }

    pub(super) fn serve<F>(
        primary: Primary,
        rt: &tokio::runtime::Handle,
        mut on_launch: F,
    ) -> Serving
    where
        F: FnMut(Payload) + Send + 'static,
    {
        let Primary {
            lock,
            listener,
            socket,
        } = primary;
        let _enter = rt.enter();
        let listener = tokio::net::UnixListener::from_std(listener);
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let (stop_tx, stopped) = std::sync::mpsc::channel::<()>();
        let task = rt.spawn(async move {
            let _stop_tx = stop_tx;
            let Ok(listener) = listener else {
                eprintln!("single instance: cannot listen for later launches");
                return;
            };
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    continue;
                };
                // The later launch stays connected until our acknowledgement, so its
                // credentials are still readable here.
                if !stream.peer_cred().is_ok_and(|c| c.uid() == uid) {
                    continue;
                }
                if let Ok(payload) = read_payload(&mut stream).await {
                    let _ = stream.write_all(&[ACK]).await;
                    on_launch(payload);
                }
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
    use std::os::windows::io::AsRawHandle;

    use tokio::net::windows::named_pipe::ServerOptions;

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    pub(super) fn try_own(
        key: &InstanceKey,
        rt: &tokio::runtime::Handle,
    ) -> io::Result<Option<Primary>> {
        let name = key.endpoint().to_string_lossy().into_owned();
        let _enter = rt.enter();
        match ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)
        {
            Ok(server) => Ok(Some(Primary { server, name })),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) fn connect(key: &InstanceKey) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new().write(true).open(key.endpoint())
    }

    pub(super) fn retryable(e: &io::Error) -> bool {
        matches!(
            e.raw_os_error(),
            Some(ERROR_PIPE_BUSY) | Some(ERROR_FILE_NOT_FOUND)
        )
    }

    /// Windows only lets the foreground process raise a window: hand that right to the first
    /// instance before it reads our arguments, so it can focus itself.
    pub(super) fn before_send(pipe: &std::fs::File) {
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        let mut pid = 0u32;
        // SAFETY: `pipe` is an open client handle for the duration of the call and `pid` is a
        // valid out-pointer.
        unsafe {
            if GetNamedPipeServerProcessId(pipe.as_raw_handle() as _, &mut pid) != 0 && pid != 0 {
                AllowSetForegroundWindow(pid);
            }
        }
    }

    /// `FlushFileBuffers` returns once the first instance has read everything, so closing the
    /// pipe afterwards cannot drop the hand-off.
    pub(super) fn handed_off(pipe: &std::fs::File) {
        let _ = pipe.sync_all();
    }

    pub(super) fn serve<F>(
        primary: Primary,
        rt: &tokio::runtime::Handle,
        mut on_launch: F,
    ) -> Serving
    where
        F: FnMut(Payload) + Send + 'static,
    {
        let Primary { mut server, name } = primary;
        let (stop_tx, stopped) = std::sync::mpsc::channel::<()>();
        let task = rt.spawn(async move {
            let _stop_tx = stop_tx;
            loop {
                if server.connect().await.is_err() {
                    continue;
                }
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
                let mut connected = std::mem::replace(&mut server, fresh);
                if let Ok(payload) = read_payload(&mut connected).await {
                    on_launch(payload);
                }
            }
        });
        Serving {
            task,
            stopped: std::sync::Mutex::new(stopped),
        }
    }
}

/// Holds [`Serving`] in the app's resource table, which Tauri clears in
/// `cleanup_before_exit` (exit and restart), so the next process can take over the home.
struct ServingResource(#[allow(dead_code)] Serving);

impl tauri::Resource for ServingResource {}

/// Claims this home before anything else starts. Exits the process when another instance
/// already owns it. `None` means the guard is off (unusable home or IPC failure): launch normally.
pub fn claim_or_exit() -> Option<Primary> {
    let key = InstanceKey::current()?;
    let rt = tauri::async_runtime::handle();
    match claim(&key, &Payload::current(), rt.inner()) {
        Ok(Claim::Primary(primary)) => Some(primary),
        Ok(Claim::Forwarded) => std::process::exit(0),
        Err(e) => {
            eprintln!(
                "single instance: guard unavailable ({:?}), launching normally",
                e.kind()
            );
            None
        }
    }
}

/// Serves later launches for this home: their arguments go to the deep-link plugin first,
/// then to `on_launch` (which focuses the window).
pub fn plugin<R: Runtime, F>(primary: Option<Primary>, on_launch: F) -> TauriPlugin<R>
where
    F: Fn(&AppHandle<R>, Vec<String>, String) + Send + Sync + 'static,
{
    tauri::plugin::Builder::new("tamma-single-instance")
        .setup(move |app, _api| {
            if let Some(primary) = primary {
                let handle = app.clone();
                let rt = tauri::async_runtime::handle();
                let serving = primary.serve(rt.inner(), move |payload| {
                    if let Some(deep_link) =
                        handle.try_state::<tauri_plugin_deep_link::DeepLink<R>>()
                    {
                        deep_link.handle_cli_arguments(payload.args.iter());
                    }
                    on_launch(&handle, payload.args, payload.cwd);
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
        assert_eq!(fixed.id().len(), 16);
    }

    #[test]
    fn relative_home_disables_the_guard() {
        assert_eq!(InstanceKey::resolve(Some("relative/home"), None), None);
    }

    #[test]
    fn names_carry_a_digest_not_the_path() {
        let key = InstanceKey::for_root(Path::new("/home/dev/very-private-name/.tamma"));
        let long = "x".repeat(200);
        let long_key = InstanceKey::for_root(&Path::new("/home/dev").join(long));
        assert!(!long_key.endpoint().to_string_lossy().contains("xxxx"));
        #[cfg(unix)]
        assert!(long_key.endpoint().as_os_str().len() <= tamma_core::paths::MAX_UNIX_SOCKET_PATH);
        #[cfg(windows)]
        assert!(!key
            .endpoint()
            .to_string_lossy()
            .contains("very-private-name"));
        assert!(key.id().chars().all(|c| c.is_ascii_hexdigit()));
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn separate_homes_run_side_by_side_and_one_home_forwards() {
        let rt = tokio::runtime::Handle::current();
        let tmp = tempfile::tempdir().unwrap();
        let mine = canonical_home(&tmp.path().join("mine"));
        let bench = canonical_home(&tmp.path().join("bench"));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let Claim::Primary(first) = claim(&mine, &payload("first"), &rt).unwrap() else {
            panic!("first launch must own its home");
        };
        let mine_tx = tx.clone();
        let serving = first.serve(&rt, move |p| {
            let _ = mine_tx.send(("mine", p));
        });

        // The benchmark copy's home is its own instance.
        let Claim::Primary(other) = claim(&bench, &payload("bench"), &rt).unwrap() else {
            panic!("a different home must not be forwarded");
        };
        let bench_serving = other.serve(&rt, move |p| {
            let _ = tx.send(("bench", p));
        });

        // A second launch on my home reaches my instance, deep link included.
        let link = "tamma://open?project=1";
        let (rt2, mine2) = (rt.clone(), mine.clone());
        let second = tokio::task::spawn_blocking(move || claim(&mine2, &payload(link), &rt2))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(second, Claim::Forwarded));
        let (who, got) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(who, "mine");
        assert_eq!(got, payload(link));

        // Once the first instance lets go (exit or restart), the next launch takes over.
        drop(serving);
        let (rt3, mine3) = (rt.clone(), mine.clone());
        let next = tokio::task::spawn_blocking(move || claim(&mine3, &payload("next"), &rt3))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(next, Claim::Primary(_)));
        drop(next);
        drop(bench_serving);
    }
}
