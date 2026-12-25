//! Dedicated headless Chromium / Chrome backend, driven over CDP on the browser's debugging
//! pipe (`--remote-debugging-pipe`): the browser opens no debugging port, so nothing else on this
//! computer, the agent's sandboxed commands included, can connect to it.
//!
//! Always launches with `--headless=new` and an ephemeral profile directory (never a visible
//! window, never a hidden visible browser tab, never the user's persistent profile). Child
//! browser processes are placed in their own process group and terminated as a whole group
//! on every error path, on `close_tab`, and on `Drop`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::backend::*;
use super::cdp::{CdpClient, CdpEvent};
use super::profile::ProfileKind;
use crate::audit::lock;
use crate::error::{CuError, Result};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const NAV_TIMEOUT: Duration = Duration::from_secs(25);
const SHUTDOWN_CDP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_REQUEST_METHODS: usize = 1024;
const MAX_RECENT_FAILED_URLS: usize = 256;

/// Environment variable to override the Chromium / Chrome binary path.
pub const HEADLESS_BROWSER_ENV: &str = "TAMMA_HEADLESS_BROWSER";

/// Environment variable allowing a Linux container fallback to `--no-sandbox` ONLY if
/// sandboxed Chromium startup fails before opening CDP. Never enabled by default.
pub const HEADLESS_ALLOW_NO_SANDBOX_ENV: &str = "TAMMA_HEADLESS_ALLOW_NO_SANDBOX";

/// Default viewport for headless visual verification.
pub const DEFAULT_VIEWPORT: Viewport = Viewport {
    width: 1280,
    height: 800,
    scale_factor: 1,
    mobile: false,
};

/// Discovers an installed Chromium-based browser executable on this host.
pub fn find_chromium_binary() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(HEADLESS_BROWSER_ENV) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(windows)]
    {
        let bases: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        let rels = [
            "Google\\Chrome\\Application\\chrome.exe",
            "Chromium\\Application\\chrome.exe",
            "Microsoft\\Edge\\Application\\msedge.exe",
            "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        ];
        for base in &bases {
            for rel in &rels {
                let p = base.join(rel);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["chrome.exe", "chromium.exe", "msedge.exe"]
        } else {
            &[
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "microsoft-edge",
            ]
        };
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Builds the strictly headless, sandboxed Chromium launch arguments.
///
/// Exposed for unit verification that `--headless=new`, debugging over a pipe only Tamma holds
/// (never a port), an isolated ephemeral `--user-data-dir`, and no `--no-sandbox` are always
/// present by default.
pub fn headless_launch_args(profile_dir: &Path, viewport: Viewport) -> Vec<String> {
    let mut args = vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-component-update".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-background-timer-throttling".to_owned(),
        "--disable-renderer-backgrounding".to_owned(),
        "--disable-backgrounding-occluded-windows".to_owned(),
        "--password-store=basic".to_owned(),
        "--use-mock-keychain".to_owned(),
        "--metrics-recording-only".to_owned(),
        "--mute-audio".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
        "--remote-debugging-pipe".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={},{}", viewport.width, viewport.height),
    ];
    // Chrome on Windows logs nowhere unless asked; its log on stderr explains a failed start.
    if cfg!(windows) {
        args.push("--enable-logging=stderr".to_owned());
    }
    args.push("about:blank".to_owned());
    args
}

/// Returns true when Chromium's captured stderr indicates a sandbox initialization failure
/// (as opposed to a timeout or unrelated crash).
pub fn is_sandbox_launch_failure(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no usable sandbox")
        || lower.contains("failed to move to new namespace")
        || lower.contains("setuid sandbox")
        || lower.contains("suid sandbox")
        || lower.contains("running as root without --no-sandbox")
    {
        return true;
    }
    let mentions_sandbox =
        lower.contains("sandbox") || lower.contains("namespace") || lower.contains("zygote");
    let mentions_perm = lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("apparmor");
    mentions_sandbox && mentions_perm
}

/// Runs the browser with its debugging pipe on descriptors 3 (commands in) and 4 (messages out),
/// where `--remote-debugging-pipe` expects it: the shell moves its piped stdin and stdout there,
/// points stdin and stdout at `/dev/null`, and replaces itself with the browser (same process and
/// group).
#[cfg(unix)]
const PIPE_EXEC: &str = r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#;

#[cfg(unix)]
type ChromeChild = std::process::Child;
#[cfg(windows)]
type ChromeChild = tamma_sandbox::windows::PipedChild;

/// The browser's standard error, read for its startup diagnostics.
type ChromeStderr = Box<dyn std::io::Read + Send>;

/// What starting the browser gives: the child, its debugging pipe, its standard error and its
/// record for the run ([`tamma_core::long_lived`]).
type Started = (
    ChromeChild,
    CdpClient,
    ChromeStderr,
    tamma_core::long_lived::Recorded,
);

#[cfg(unix)]
fn spawn_browser(bin: &Path, args: &[String]) -> std::io::Result<Started> {
    use std::os::unix::fs::PermissionsExt as _;
    // `sh` starts whether or not the browser is there; its `exec` would fail only later.
    let meta = std::fs::metadata(bin)?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "not an executable file",
        ));
    }
    let (browser_reads, to_browser) = std::io::pipe()?;
    let (from_browser, browser_writes) = std::io::pipe()?;
    let (stderr, browser_stderr) = std::io::pipe()?;
    let mut cmd = Cmd::new("/bin/sh");
    cmd.arg("-c")
        .arg(PIPE_EXEC)
        .arg(bin)
        .args(args)
        .records_as(&bin.to_string_lossy(), args)
        .stdin(browser_reads)
        .stdout(browser_writes)
        .stderr(browser_stderr)
        .process_group(0);
    // Recorded for the run right after it starts, leading its own process group.
    let (child, recorded) = cmd.spawn_long_lived(tamma_core::long_lived::LongLived::Browser)?;
    // The browser's ends, so its exit closes the pipes here.
    drop(cmd);
    Ok((
        child,
        CdpClient::over_pipe(from_browser, to_browser),
        Box::new(stderr),
        recorded,
    ))
}

/// Windows names the pipe ends by handle value: `--remote-debugging-io-pipes=<read>,<write>`.
#[cfg(windows)]
fn spawn_browser(bin: &Path, args: &[String]) -> std::io::Result<Started> {
    let (child, ends) = Cmd::new(bin).args(args).spawn_std(|_| {
        tamma_sandbox::windows::spawn_with_pipes(bin, args, |read, write| {
            format!("--remote-debugging-io-pipes={read},{write}")
        })
    })?;
    // Recorded for the run right after it starts (Windows gives no start time yet, so the run
    // records nothing and the guard alone ends it).
    let recorded = tamma_core::long_lived::started(
        tamma_core::long_lived::LongLived::Browser,
        child.id(),
        false,
    );
    Ok((
        child,
        CdpClient::over_pipe(ends.from_child, ends.to_child),
        Box::new(ends.stderr),
        recorded,
    ))
}

/// RAII guard for a Chromium process spawned in its own process group.
///
/// Guarantees that the browser AND every helper/renderer/GPU subprocess it spawned are
/// terminated and reaped on every error path, on normal close, and on drop.
#[derive(Debug)]
struct ChromeProcessGuard {
    child: ChromeChild,
    pid: u32,
    stderr_buf: Arc<Mutex<String>>,
    // Housed on the per-tab process guard so `HeadlessTab` keeps its exact struct fields
    // compatible with concurrent test fixtures while tying tracker lifetime 1:1 to the tab.
    request_methods: RequestMethodTracker,
    /// Its record for the run: dropped after the browser is ended, which closes it.
    _recorded: tamma_core::long_lived::Recorded,
}

impl ChromeProcessGuard {
    /// Starts the browser and returns it with the CDP client on its debugging pipe.
    fn spawn(bin: &Path, args: &[String]) -> Result<(Self, CdpClient)> {
        let (child, cdp, mut stderr, recorded) = spawn_browser(bin, args).map_err(|e| {
            CuError::unavailable(format!("failed to launch headless browser: {e}"))
                .with_data(json!({"browser_launch_failed": true, "sandbox_failed": false}))
        })?;
        let pid = child.id();
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let buf_clone = stderr_buf.clone();
        std::thread::spawn(move || {
            const MAX_STDERR_BYTES: usize = 16 * 1024;
            let mut chunk = [0u8; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = lock(&buf_clone);
                        if guard.len() < MAX_STDERR_BYTES {
                            let room = MAX_STDERR_BYTES - guard.len();
                            let text = String::from_utf8_lossy(&chunk[..n.min(room)]);
                            guard.push_str(&text);
                        }
                    }
                }
            }
        });
        let guard = ChromeProcessGuard {
            child,
            pid,
            stderr_buf,
            request_methods: RequestMethodTracker::default(),
            _recorded: recorded,
        };
        Ok((guard, cdp))
    }

    fn stderr_text(&self) -> String {
        lock(&self.stderr_buf).clone()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait_briefly(&mut self, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn terminate_group(&mut self) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{killpg, Signal};
            use nix::unistd::Pid;
            if let Ok(pgid) = i32::try_from(self.pid) {
                if pgid > 0 {
                    let _ = killpg(Pid::from_raw(pgid), Signal::SIGTERM);
                    let _ = self.wait_briefly(Duration::from_millis(300));
                    let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        {
            let pid_s = self.pid.to_string();
            let _ = Cmd::new("taskkill")
                .args(["/PID", pid_s.as_str(), "/T", "/F"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ChromeProcessGuard {
    fn drop(&mut self) {
        self.terminate_group();
    }
}

const MAX_TRACKED_ICON_LOADERS: usize = 32;

#[derive(Debug, Clone)]
struct PendingRequestMeta {
    seq: u64,
    method: String,
    url: Option<String>,
    initiator_type: Option<String>,
    loader_id: Option<String>,
}

#[derive(Debug, Clone)]
struct FailedResponseInfo {
    seq: u64,
    url: String,
}

#[derive(Debug, Default)]
struct RequestMethodTracker {
    next_seq: u64,
    methods: HashMap<String, PendingRequestMeta>,
    order: VecDeque<(u64, String)>,
    next_failed_seq: u64,
    recent_failed_responses: HashMap<String, FailedResponseInfo>,
    failed_order: VecDeque<(u64, String)>,
    top_frame_id: Option<String>,
    current_loader_id: Option<String>,
    declared_icons_by_loader: HashMap<String, HashSet<String>>,
    declared_icons_bytes_by_loader: HashMap<String, usize>,
    /// Loaders for which an earlier declared-icon snapshot failed, timed out, overflowed its
    /// count/byte cap, or had a missing observer — treated as "unknown" so collection fails
    /// closed (404 blocks) rather than assuming no icon was declared.
    uncertain_icon_loaders: HashSet<String>,
    uncertain_without_loader: bool,
    snapshotted_icon_loaders: HashSet<String>,
    declared_loader_order: VecDeque<String>,
    /// Active isolated-world `executionContextId` for [`DECLARED_ICONS_WORLD_NAME`] per `frameId`.
    icon_worlds_by_frame: HashMap<String, i64>,
    /// Chrome's own favicon requests (browser-initiated `GET`, resource type `Other`) for the
    /// current document that have started but not finished, by request id, with their URL and
    /// when the backend first saw them start (when it drained `Network.requestWillBeSent`, which
    /// can be a little after Chrome sent them).
    favicon_fetches_in_flight: HashMap<String, (String, Instant)>,
    /// True once one of Chrome's favicon requests for the current document has finished, with
    /// any status. See [`HeadlessChromiumBackend::wait_for_document_favicon`].
    favicon_fetch_finished: bool,
    /// Icon URLs (without fragment) whose favicon request finished in this tab, with any status.
    /// Chrome remembers the outcome and does not request them again for later documents.
    fetched_icon_urls: HashSet<String>,
    /// Top-level documents committed in this tab (counts `loaderId` changes).
    document_commits: u64,
    /// True once the current top-level document fired `load`.
    document_loaded: bool,
    /// True between `Page.frameStartedLoading` and `Page.frameStoppedLoading` of the top frame.
    top_frame_loading: bool,
    /// The loader whose declared-icons read saw an icon link with a non-http(s) URL, such as a
    /// `data:` icon (the read lists http(s) icons only).
    non_http_icon_loader: Option<String>,
    /// Icon URLs (without fragment) the backend requested itself for the current document. See
    /// [`HeadlessTab::check_icons_chrome_skipped`].
    checked_icon_urls: HashSet<String>,
    /// Counts the missing icons those requests found, for their request ids.
    next_icon_check: u64,
    /// Chrome's favicon requests whose result it may never report: canceled ones, and those still
    /// in flight when another document replaced theirs. See [`HeadlessTab::check_lost_icons`].
    unanswered_icons: Vec<UnansweredIcon>,
}

/// One of Chrome's favicon requests that ended, or lost its document, without a result.
#[derive(Debug, Clone, PartialEq)]
struct UnansweredIcon {
    request_id: String,
    /// Without fragment.
    url: String,
    /// The document that asked.
    loader_id: String,
}

/// What one read of the declared-icons observer returned.
#[derive(Debug, Default)]
struct IconRead {
    /// Every http(s) icon the document has declared so far.
    urls: Vec<String>,
    /// Those declared when `load` fired or later, the only ones Chrome could request.
    since_load: Vec<String>,
    /// Those declared now.
    live: Vec<String>,
}

impl RequestMethodTracker {
    /// Forgets the current document's favicon and `load` progress before a new document loads.
    /// Icon URLs fetched for earlier documents are kept.
    fn reset_favicon_fetch(&mut self) {
        self.favicon_fetches_in_flight.clear();
        self.favicon_fetch_finished = false;
        self.document_loaded = false;
        self.checked_icon_urls.clear();
    }

    /// Makes `loader_id` the current document, and keeps the replaced document's favicon requests
    /// that are still in flight: Chrome usually reports nothing more about them, neither a response
    /// nor a failure nor a console error.
    fn commit_document(&mut self, loader_id: String) {
        let replaced = self.current_loader_id.replace(loader_id);
        if let Some(replaced) = replaced {
            for (request_id, (url, _)) in std::mem::take(&mut self.favicon_fetches_in_flight) {
                self.keep_unanswered(request_id, url, replaced.clone());
            }
        }
        self.uncertain_without_loader = false;
        self.reset_favicon_fetch();
        self.document_commits += 1;
    }

    fn keep_unanswered(&mut self, request_id: String, url: String, loader_id: String) {
        if self.unanswered_icons.len() >= MAX_UNANSWERED_ICONS {
            tracing::warn!("too many icon requests without an answer; forgetting the oldest");
            self.unanswered_icons.remove(0);
        }
        self.unanswered_icons.push(UnansweredIcon {
            request_id,
            url,
            loader_id,
        });
    }

    /// Takes the unanswered icons of replaced documents, each once per document. The current
    /// document's stay: Chrome asks for a canceled icon again.
    fn take_lost_icons(&mut self) -> Vec<UnansweredIcon> {
        let current = self.current_loader_id.as_deref();
        let (kept, taken): (Vec<_>, Vec<_>) = std::mem::take(&mut self.unanswered_icons)
            .into_iter()
            .partition(|icon| Some(icon.loader_id.as_str()) == current);
        self.unanswered_icons = kept;
        let mut lost: Vec<UnansweredIcon> = Vec::new();
        for icon in taken {
            let known = lost
                .iter()
                .any(|l| l.url == icon.url && l.loader_id == icon.loader_id);
            if !known && !self.is_undeclared_probe(&icon) {
                lost.push(icon);
            }
        }
        lost
    }

    /// Whether `icon` is the `/favicon.ico` Chrome asks for by itself, for a document not known to
    /// have declared it.
    ///
    /// A page that is replaced soon after its load is often never read. Taking "unknown" for
    /// "declared" here would block a good page that has no icon and redirects at once.
    fn is_undeclared_probe(&self, icon: &UnansweredIcon) -> bool {
        is_auto_favicon_ico_url(&icon.url)
            && !self
                .declared_icons_for(&icon.loader_id)
                .iter()
                .any(|url| strip_fragment(url) == icon.url)
    }

    /// The icons in `read` that the page declared after `load` and has since replaced or removed,
    /// and that Chrome has not requested. Chrome requests what is declared when it gets round to
    /// it, so it may never ask for one that was gone again soon after.
    ///
    /// An icon still declared is left to Chrome: it picks one of several sizes, and the others are
    /// not requested on any run. One whose request Chrome canceled is not left to it: that is the
    /// one it picked, and it may not ask again. Only http(s) URLs count, whatever the read returned.
    fn icons_chrome_skipped(&self, read: &IconRead) -> Vec<String> {
        let live: HashSet<&str> = read.live.iter().map(|u| strip_fragment(u)).collect();
        let mut skipped: Vec<String> = Vec::new();
        for url in read.since_load.iter().map(|u| strip_fragment(u)) {
            let http = url.starts_with("http://") || url.starts_with("https://");
            let known = !http
                || (live.contains(url) && !self.is_canceled_here(url))
                || self.fetched_icon_urls.contains(url)
                || self.checked_icon_urls.contains(url)
                || self
                    .favicon_fetches_in_flight
                    .values()
                    .any(|(u, _)| u == url)
                || skipped.iter().any(|u| u == url);
            if !known {
                skipped.push(url.to_owned());
            }
        }
        skipped
    }

    /// Whether Chrome canceled its request for the icon `url` in the current document and has had
    /// no answer for it since.
    fn is_canceled_here(&self, url: &str) -> bool {
        self.unanswered_icons.iter().any(|icon| {
            icon.url == url && Some(icon.loader_id.as_str()) == self.current_loader_id.as_deref()
        })
    }

    /// Notes that the backend requests the icon `url` of the document `loader_id` itself.
    fn note_icon_checked(&mut self, url: &str, loader_id: Option<&str>) {
        self.checked_icon_urls.insert(url.to_owned());
        self.unanswered_icons
            .retain(|icon| icon.url != url || Some(icon.loader_id.as_str()) != loader_id);
    }

    /// Whether Chrome is still expected to request an icon for the current document at
    /// `page_url`: an http(s) page whose icon candidates (its declared http(s) icons, or
    /// `/favicon.ico` of its origin when it declares none) include none that Chrome already
    /// fetched in this tab. Chrome requests no icon for other pages, `data:` icons, or an icon
    /// whose result it remembers from an earlier document.
    fn favicon_fetch_expected(&self, page_url: &str) -> bool {
        let origin = origin_of(page_url);
        if origin == "null" {
            return false;
        }
        let Some(loader_id) = self.current_loader_id.as_deref() else {
            return true;
        };
        // Without a declared-icons read for this document, what it declares is unknown.
        if self.uncertain_icon_loaders.contains(loader_id)
            || !self.has_snapshotted_loader(loader_id)
        {
            return true;
        }
        let declared = self.declared_icons_for(loader_id);
        let candidates: Vec<String> = if declared.is_empty() {
            // Chrome probes `/favicon.ico` only while no icon is declared; a document whose only
            // icons are `data:` (or other non-http) URLs declares one but needs no request.
            if self.non_http_icon_loader.as_deref() == Some(loader_id) {
                return false;
            }
            vec![format!("{origin}/favicon.ico")]
        } else {
            declared
                .iter()
                .filter(|url| origin_of(url) != "null")
                .map(|url| strip_fragment(url).to_owned())
                .collect()
        };
        !candidates.is_empty()
            && !candidates
                .iter()
                .any(|url| self.fetched_icon_urls.contains(url))
    }

    /// Notes a request that is one of Chrome's own favicon fetches for the current document: a
    /// browser-initiated (`initiator.type == "other"`) `GET` of resource type `Other`.
    fn note_request_started(
        &mut self,
        request_id: &str,
        method: Option<&str>,
        url: Option<&str>,
        resource_type: Option<&str>,
        initiator_type: Option<&str>,
        loader_id: Option<&str>,
    ) {
        let is_favicon_like = method.is_none_or(|m| m.eq_ignore_ascii_case("GET"))
            && resource_type.is_some_and(|t| t.eq_ignore_ascii_case("other"))
            && initiator_type.is_some_and(|t| t.eq_ignore_ascii_case("other"))
            && non_empty_url(loader_id).is_none_or(|lid| {
                self.current_loader_id
                    .as_deref()
                    .is_none_or(|cur| cur == lid)
            });
        if is_favicon_like {
            // A redirect sends `requestWillBeSent` again with the same id and the target URL;
            // keep the URL Chrome first asked for, which is the one it will not ask for again.
            self.favicon_fetches_in_flight
                .entry(request_id.to_owned())
                .or_insert_with(|| {
                    (
                        strip_fragment(url.unwrap_or_default()).to_owned(),
                        Instant::now(),
                    )
                });
        }
    }

    /// Notes that a request finished or failed. A cancelled favicon request has no result, so
    /// Chrome will request that icon again: it neither ends the wait nor counts as fetched. If the
    /// document is replaced first, the icon is a lost one.
    fn note_request_done(&mut self, request_id: &str, canceled: bool) {
        if let Some((url, _)) = self.favicon_fetches_in_flight.remove(request_id) {
            if canceled {
                if let Some(loader_id) = self.current_loader_id.clone() {
                    self.keep_unanswered(request_id.to_owned(), url, loader_id);
                }
                return;
            }
            // The answer to a request that was canceled earlier in the same document.
            let current = self.current_loader_id.as_deref();
            self.unanswered_icons
                .retain(|icon| icon.url != url || Some(icon.loader_id.as_str()) != current);
            self.favicon_fetch_finished = true;
            if self.fetched_icon_urls.len() >= MAX_FETCHED_ICON_URLS {
                self.fetched_icon_urls.clear();
            }
            self.fetched_icon_urls.insert(url);
        }
    }

    /// Whether one of Chrome's favicon requests for the current document is in flight and the
    /// backend saw it start less than `max_age` ago. One that has taken longer is not waited for
    /// again, so a single hung icon is waited for once.
    fn favicon_fetch_pending(&self, now: Instant, max_age: Duration) -> bool {
        self.favicon_fetches_in_flight
            .values()
            .any(|(_, started)| now.saturating_duration_since(*started) < max_age)
    }

    #[cfg(test)]
    fn record(&mut self, request_id: &str, method: &str) {
        self.record_request(request_id, Some(method), None, None, None);
    }

    fn record_request(
        &mut self,
        request_id: &str,
        method: Option<&str>,
        url: Option<&str>,
        initiator_type: Option<&str>,
        loader_id: Option<&str>,
    ) {
        let method = method.map(str::trim).filter(|m| !m.is_empty());
        let url = url.map(str::trim).filter(|u| !u.is_empty());
        let initiator_type = initiator_type.map(str::trim).filter(|t| !t.is_empty());
        let loader_id = loader_id.map(str::trim).filter(|l| !l.is_empty());
        if method.is_none() && url.is_none() && initiator_type.is_none() && loader_id.is_none() {
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let prev = self.methods.get(request_id);
        let resolved_method = method
            .map(str::to_owned)
            .or_else(|| prev.map(|m| m.method.clone()))
            .unwrap_or_else(|| "GET".to_owned());
        let resolved_url = url
            .map(str::to_owned)
            .or_else(|| prev.and_then(|m| m.url.clone()));
        let resolved_initiator = initiator_type
            .map(str::to_owned)
            .or_else(|| prev.and_then(|m| m.initiator_type.clone()));
        let resolved_loader = loader_id
            .map(str::to_owned)
            .or_else(|| prev.and_then(|m| m.loader_id.clone()));
        self.methods.insert(
            request_id.to_owned(),
            PendingRequestMeta {
                seq,
                method: resolved_method,
                url: resolved_url,
                initiator_type: resolved_initiator,
                loader_id: resolved_loader,
            },
        );
        self.order.push_back((seq, request_id.to_owned()));
        while self.methods.len() > MAX_PENDING_REQUEST_METHODS {
            let Some((oldest_seq, oldest_id)) = self.order.pop_front() else {
                break;
            };
            if self
                .methods
                .get(&oldest_id)
                .is_some_and(|meta| meta.seq == oldest_seq)
            {
                self.methods.remove(&oldest_id);
            }
        }
        self.compact_order_if_needed();
    }

    fn record_failed_response(&mut self, request_id: &str, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        let seq = self.next_failed_seq;
        self.next_failed_seq = self.next_failed_seq.wrapping_add(1);
        self.recent_failed_responses.insert(
            request_id.to_owned(),
            FailedResponseInfo {
                seq,
                url: url.to_owned(),
            },
        );
        self.failed_order.push_back((seq, request_id.to_owned()));
        while self.recent_failed_responses.len() > MAX_RECENT_FAILED_URLS {
            let Some((oldest_seq, oldest_id)) = self.failed_order.pop_front() else {
                break;
            };
            if self
                .recent_failed_responses
                .get(&oldest_id)
                .is_some_and(|info| info.seq == oldest_seq)
            {
                self.recent_failed_responses.remove(&oldest_id);
            }
        }
        if self.failed_order.len() > MAX_RECENT_FAILED_URLS * 2 {
            self.failed_order.retain(|(seq, id)| {
                self.recent_failed_responses
                    .get(id)
                    .is_some_and(|info| info.seq == *seq)
            });
        }
    }

    fn get(&self, request_id: &str) -> Option<&str> {
        self.methods.get(request_id).map(|m| m.method.as_str())
    }

    fn initiator_type(&self, request_id: &str) -> Option<&str> {
        self.methods
            .get(request_id)
            .and_then(|m| m.initiator_type.as_deref())
    }

    fn loader_id(&self, request_id: &str) -> Option<&str> {
        self.methods
            .get(request_id)
            .and_then(|m| m.loader_id.as_deref())
    }

    fn ensure_icon_loader_tracked(&mut self, loader_id: &str) {
        let already_tracked = self.declared_icons_by_loader.contains_key(loader_id)
            || self.uncertain_icon_loaders.contains(loader_id)
            || self.snapshotted_icon_loaders.contains(loader_id);
        if !already_tracked {
            self.declared_loader_order.push_back(loader_id.to_owned());
            while self.declared_loader_order.len() > MAX_TRACKED_ICON_LOADERS {
                let Some(oldest) = self.declared_loader_order.pop_front() else {
                    break;
                };
                self.declared_icons_by_loader.remove(&oldest);
                self.declared_icons_bytes_by_loader.remove(&oldest);
                self.uncertain_icon_loaders.remove(&oldest);
                self.snapshotted_icon_loaders.remove(&oldest);
            }
        }
    }

    fn record_declared_icons(&mut self, loader_id: &str, urls: impl IntoIterator<Item = String>) {
        if loader_id.is_empty() {
            return;
        }
        self.ensure_icon_loader_tracked(loader_id);
        self.snapshotted_icon_loaders.insert(loader_id.to_owned());
        if self.uncertain_icon_loaders.contains(loader_id) {
            return;
        }
        let set = self
            .declared_icons_by_loader
            .entry(loader_id.to_owned())
            .or_default();
        let bytes = self
            .declared_icons_bytes_by_loader
            .entry(loader_id.to_owned())
            .or_insert(0);
        for url in urls {
            let trimmed = url.trim();
            if trimmed.is_empty() || set.contains(trimmed) {
                continue;
            }
            if set.len() >= MAX_DECLARED_ICONS_PER_LOADER
                || bytes.saturating_add(trimmed.len()) > MAX_DECLARED_ICONS_BYTES_PER_LOADER
            {
                self.uncertain_icon_loaders.insert(loader_id.to_owned());
                break;
            }
            *bytes += trimmed.len();
            set.insert(trimmed.to_owned());
        }
    }

    fn mark_declared_icons_unknown(&mut self, loader_id: Option<&str>) {
        match loader_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(lid) => {
                self.ensure_icon_loader_tracked(lid);
                self.uncertain_icon_loaders.insert(lid.to_owned());
            }
            None => {
                self.uncertain_without_loader = true;
            }
        }
    }

    fn is_declared_icons_unknown(&self, loader_id: Option<&str>) -> bool {
        match loader_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(lid) => self.uncertain_icon_loaders.contains(lid),
            None => self.uncertain_without_loader,
        }
    }

    fn has_snapshotted_loader(&self, loader_id: &str) -> bool {
        self.snapshotted_icon_loaders.contains(loader_id)
    }

    fn record_icon_world(&mut self, frame_id: &str, context_id: i64) {
        if !frame_id.is_empty() {
            self.icon_worlds_by_frame
                .insert(frame_id.to_owned(), context_id);
        }
    }

    fn remove_icon_world(&mut self, context_id: i64) {
        self.icon_worlds_by_frame
            .retain(|_, cid| *cid != context_id);
    }

    fn clear_icon_worlds(&mut self) {
        self.icon_worlds_by_frame.clear();
    }

    fn icon_world_for_frame(&self, frame_id: &str) -> Option<i64> {
        self.icon_worlds_by_frame.get(frame_id).copied()
    }

    fn declared_icons_for(&self, loader_id: &str) -> Vec<String> {
        self.declared_icons_by_loader
            .get(loader_id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn url(&self, request_id: &str) -> Option<&str> {
        self.recent_failed_responses
            .get(request_id)
            .map(|info| info.url.as_str())
            .or_else(|| self.methods.get(request_id).and_then(|m| m.url.as_deref()))
    }

    fn remove(&mut self, request_id: &str) -> Option<String> {
        let removed = self.methods.remove(request_id).map(|m| m.method);
        if self.methods.is_empty() {
            self.order.clear();
        } else {
            self.compact_order_if_needed();
        }
        removed
    }

    fn compact_order_if_needed(&mut self) {
        if self.order.len() > MAX_PENDING_REQUEST_METHODS * 2 {
            self.order
                .retain(|(seq, id)| self.methods.get(id).is_some_and(|meta| meta.seq == *seq));
        }
    }
}

/// `url` without its `#fragment`.
fn strip_fragment(url: &str) -> &str {
    url.split_once('#').map_or(url, |(head, _)| head)
}

fn non_empty_url(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn first_frame_url(stack_trace: &Value) -> Option<String> {
    stack_trace["callFrames"]
        .as_array()
        .and_then(|frames| frames.iter().find_map(|f| non_empty_url(f["url"].as_str())))
}

struct TabSessionRef<'a> {
    session_id: &'a str,
    url: &'a mut String,
    document_seq: &'a mut u64,
    console: &'a mut Vec<ConsoleEntry>,
    network: &'a mut Vec<NetworkEntry>,
    in_flight: &'a mut HashSet<String>,
    request_methods: &'a mut RequestMethodTracker,
}

impl TabSessionRef<'_> {
    fn push_response(
        &mut self,
        req_id: Option<&str>,
        rtype: Option<&str>,
        event_loader_id: Option<&str>,
        resp: &Value,
    ) -> bool {
        let url = resp["url"].as_str().unwrap_or_default().to_owned();
        let status = resp["status"].as_u64().unwrap_or(0) as u16;
        let status_text = resp
            .get("statusText")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let resource_type = rtype
            .filter(|s| !s.is_empty())
            .unwrap_or("other")
            .to_ascii_lowercase();
        let method = req_id
            .and_then(|id| self.request_methods.get(id))
            .unwrap_or("GET")
            .to_owned();
        let initiator_type = req_id
            .and_then(|id| self.request_methods.initiator_type(id))
            .map(str::to_owned);
        let loader_id = non_empty_url(event_loader_id).or_else(|| {
            req_id
                .and_then(|id| self.request_methods.loader_id(id))
                .map(str::to_owned)
        });
        let mut saw_favicon_candidate = false;
        if !url.is_empty() {
            if status >= 400 {
                if let Some(id) = req_id {
                    self.request_methods.record_failed_response(id, &url);
                }
            }
            if is_browser_favicon_probe_network(
                &method,
                &url,
                status,
                &resource_type,
                initiator_type.as_deref(),
            ) && (loader_id.is_none()
                || loader_id.as_deref() == self.request_methods.current_loader_id.as_deref())
            {
                saw_favicon_candidate = true;
            }
            self.network.push(NetworkEntry {
                method,
                url,
                status,
                status_text,
                resource_type,
                request_headers: Vec::new(),
                request_id: non_empty_url(req_id),
                initiator_type,
                loader_id,
            });
        }
        saw_favicon_candidate
    }

    fn ingest(&mut self, events: Vec<CdpEvent>) -> bool {
        let start_console_len = self.console.len();
        let mut saw_favicon_candidate = false;
        for ev in events {
            if ev.session_id.as_deref() != Some(self.session_id) {
                continue;
            }
            match ev.method.as_str() {
                "Runtime.consoleAPICalled" => {
                    let raw_level = ev.params["type"].as_str().unwrap_or("info");
                    let level = match raw_level {
                        "error" | "assert" => "error",
                        "warning" => "warning",
                        _ => "info",
                    };
                    let text = ev.params["args"]
                        .as_array()
                        .map(|args| {
                            args.iter()
                                .filter_map(|a| {
                                    a.get("value")
                                        .and_then(|v| {
                                            v.as_str().map(str::to_owned).or_else(|| {
                                                if v.is_null() {
                                                    None
                                                } else {
                                                    Some(v.to_string())
                                                }
                                            })
                                        })
                                        .or_else(|| {
                                            a.get("description")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                        })
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    let url = first_frame_url(&ev.params["stackTrace"]);
                    if !text.is_empty() {
                        self.console.push(ConsoleEntry {
                            level: level.to_owned(),
                            text,
                            url,
                            request_id: None,
                        });
                    }
                }
                "Runtime.exceptionThrown" => {
                    let details = &ev.params["exceptionDetails"];
                    let text = details["exception"]["description"]
                        .as_str()
                        .or_else(|| details["text"].as_str())
                        .unwrap_or("uncaught exception")
                        .to_owned();
                    let url = non_empty_url(details["url"].as_str())
                        .or_else(|| first_frame_url(&details["stackTrace"]));
                    self.console.push(ConsoleEntry {
                        level: "error".to_owned(),
                        text,
                        url,
                        request_id: None,
                    });
                }
                "Log.entryAdded" => {
                    let entry = &ev.params["entry"];
                    let level = entry["level"].as_str().unwrap_or("info");
                    let text = entry["text"].as_str().unwrap_or_default();
                    let network_req_id = non_empty_url(entry["networkRequestId"].as_str());
                    let network_req_url = network_req_id
                        .as_deref()
                        .and_then(|id| self.request_methods.url(id))
                        .map(str::to_owned);
                    let url = non_empty_url(entry["url"].as_str())
                        .or(network_req_url)
                        .or_else(|| first_frame_url(&entry["stackTrace"]));
                    // Always preserve `Log.entryAdded` entries (resolving `url` from
                    // `networkRequestId` when known and keeping `request_id`). Do NOT drop
                    // `/favicon.ico` 404s here: Chrome emits identical CDP metadata for its
                    // automatic probe and for a page-declared `<link rel="icon" href="/favicon.ico">`,
                    // so suppression requires checking the document's declared icons at collection time.
                    if !text.is_empty() {
                        self.console.push(ConsoleEntry {
                            level: if level == "error" {
                                "error".to_owned()
                            } else {
                                level.to_owned()
                            },
                            text: text.to_owned(),
                            url,
                            request_id: network_req_id,
                        });
                    }
                }
                "Network.requestWillBeSent" => {
                    let rtype = ev.params["type"].as_str();
                    let req_id = ev.params["requestId"].as_str();
                    let loader_id = ev.params["loaderId"].as_str();
                    if let Some(redirect) =
                        ev.params.get("redirectResponse").filter(|v| v.is_object())
                    {
                        if self.push_response(req_id, rtype, loader_id, redirect) {
                            saw_favicon_candidate = true;
                        }
                    }
                    if let Some(req_id) = req_id {
                        if !matches!(rtype.unwrap_or_default(), "WebSocket" | "EventSource") {
                            self.in_flight.insert(req_id.to_owned());
                        }
                        self.request_methods.note_request_started(
                            req_id,
                            ev.params["request"]["method"].as_str(),
                            ev.params["request"]["url"].as_str(),
                            rtype,
                            ev.params["initiator"]["type"].as_str(),
                            loader_id,
                        );
                        self.request_methods.record_request(
                            req_id,
                            ev.params["request"]["method"].as_str(),
                            ev.params["request"]["url"].as_str(),
                            ev.params["initiator"]["type"].as_str(),
                            loader_id,
                        );
                    }
                }
                "Network.loadingFinished" => {
                    if let Some(req_id) = ev.params["requestId"].as_str() {
                        self.in_flight.remove(req_id);
                        self.request_methods.note_request_done(req_id, false);
                        self.request_methods.remove(req_id);
                    }
                }
                "Network.responseReceived" => {
                    if self.push_response(
                        ev.params["requestId"].as_str(),
                        ev.params["type"].as_str(),
                        ev.params["loaderId"].as_str(),
                        &ev.params["response"],
                    ) {
                        saw_favicon_candidate = true;
                    }
                }
                "Network.loadingFailed" => {
                    let req_id_str = ev.params["requestId"].as_str();
                    if let Some(req_id) = req_id_str {
                        self.request_methods.note_request_done(
                            req_id,
                            ev.params["canceled"].as_bool() == Some(true),
                        );
                    }
                    let initiator_type = req_id_str
                        .and_then(|id| self.request_methods.initiator_type(id))
                        .map(str::to_owned);
                    let loader_id = non_empty_url(ev.params["loaderId"].as_str()).or_else(|| {
                        req_id_str
                            .and_then(|id| self.request_methods.loader_id(id))
                            .map(str::to_owned)
                    });
                    let method = req_id_str
                        .and_then(|req_id| {
                            self.in_flight.remove(req_id);
                            self.request_methods.remove(req_id)
                        })
                        .unwrap_or_else(|| "GET".to_owned());
                    let err = ev.params["errorText"].as_str().unwrap_or("load failed");
                    let rtype = ev.params["type"]
                        .as_str()
                        .unwrap_or("other")
                        .to_ascii_lowercase();
                    self.network.push(NetworkEntry {
                        method,
                        url: format!("failed:{err}"),
                        status: 0,
                        status_text: None,
                        resource_type: rtype,
                        request_headers: Vec::new(),
                        request_id: non_empty_url(req_id_str),
                        initiator_type,
                        loader_id,
                    });
                }
                "Runtime.executionContextCreated" => {
                    let ctx = &ev.params["context"];
                    let is_icon_world = ctx["name"].as_str() == Some(DECLARED_ICONS_WORLD_NAME)
                        && ctx["auxData"]["isDefault"].as_bool() == Some(false);
                    if is_icon_world {
                        if let (Some(cid), Some(fid)) = (
                            ctx["id"].as_i64(),
                            non_empty_url(ctx["auxData"]["frameId"].as_str()),
                        ) {
                            self.request_methods.record_icon_world(&fid, cid);
                        }
                    }
                }
                "Runtime.executionContextDestroyed" => {
                    if let Some(cid) = ev.params["executionContextId"].as_i64() {
                        self.request_methods.remove_icon_world(cid);
                    }
                }
                "Runtime.executionContextsCleared" => {
                    self.request_methods.clear_icon_worlds();
                }
                "Page.domContentEventFired"
                | "Page.loadEventFired"
                | "Page.navigatedWithinDocument" => {
                    if ev.method == "Page.loadEventFired" {
                        self.request_methods.document_loaded = true;
                    }
                    saw_favicon_candidate = true;
                }
                "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                    let frame_id = ev.params["frameId"].as_str();
                    if frame_id.is_some()
                        && frame_id == self.request_methods.top_frame_id.as_deref()
                    {
                        self.request_methods.top_frame_loading =
                            ev.method == "Page.frameStartedLoading";
                    }
                }
                "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null() => {
                    let mut changed = false;
                    if let Some(fid) = non_empty_url(ev.params["frame"]["id"].as_str()) {
                        self.request_methods.top_frame_id = Some(fid);
                    }
                    if let Some(u) = ev.params["frame"]["url"].as_str() {
                        if u != *self.url {
                            *self.url = u.to_owned();
                            changed = true;
                        }
                    }
                    if let Some(lid) = non_empty_url(ev.params["frame"]["loaderId"].as_str()) {
                        if self.request_methods.current_loader_id.as_deref() != Some(lid.as_str()) {
                            self.request_methods.commit_document(lid);
                            changed = true;
                        }
                    }
                    if changed {
                        *self.document_seq += 1;
                    }
                }
                _ => {}
            }
        }

        // Backfill missing `url` on any newly-appended console entries from this batch whose
        // `networkRequestId` arrived before its `Network.requestWillBeSent` / `responseReceived`.
        if self.console.len() > start_console_len {
            for entry in &mut self.console[start_console_len..] {
                if entry.url.is_none() {
                    if let Some(req_id) = entry.request_id.as_deref() {
                        entry.url = self.request_methods.url(req_id).map(str::to_owned);
                    }
                }
            }
        }
        saw_favicon_candidate
    }
}

#[derive(Debug)]
struct HeadlessTab {
    process: ChromeProcessGuard,
    cdp: CdpClient,
    session_id: String,
    target_id: String,
    url: String,
    document_seq: u64,
    viewport: Viewport,
    console: Vec<ConsoleEntry>,
    network: Vec<NetworkEntry>,
    in_flight: HashSet<String>,
    /// True when `Page.addScriptToEvaluateOnNewDocument` installed [`DECLARED_ICONS_OBSERVER_JS`]
    /// in [`DECLARED_ICONS_WORLD_NAME`] (always true in production `open_tab`).
    observer_installed: bool,
    favicon_wait: FaviconWaitLimits,
}

impl HeadlessTab {
    fn ingest(&mut self, events: Vec<CdpEvent>) {
        let should_snapshot_icons = TabSessionRef {
            session_id: &self.session_id,
            url: &mut self.url,
            document_seq: &mut self.document_seq,
            console: &mut self.console,
            network: &mut self.network,
            in_flight: &mut self.in_flight,
            request_methods: &mut self.process.request_methods,
        }
        .ingest(events);
        if should_snapshot_icons && self.observer_installed {
            self.snapshot_declared_icons_now();
        }
    }

    /// Reads declared `<link rel~="icon">` URLs from the [`DECLARED_ICONS_WORLD_NAME`] isolated
    /// world for the top-level frame. When [`Self::observer_installed`] is true, reads the
    /// pre-document observer's accumulated history plus a fresh scan and fails closed if the
    /// observer is missing or reported an internal error.
    fn eval_declared_icons_isolated(&mut self, timeout: Duration) -> Result<IconRead> {
        let frame_id = match self.process.request_methods.top_frame_id.clone() {
            Some(fid) => fid,
            None => {
                let tree = self.cdp.send_with_timeout(
                    Some(&self.session_id),
                    "Page.getFrameTree",
                    json!({}),
                    timeout,
                )?;
                let Some(fid) = non_empty_url(tree["frameTree"]["frame"]["id"].as_str()) else {
                    return Err(CuError::internal("CDP Page.getFrameTree missing frame.id"));
                };
                self.process.request_methods.top_frame_id = Some(fid.clone());
                fid
            }
        };
        let context_id = match self.process.request_methods.icon_world_for_frame(&frame_id) {
            Some(cid) => cid,
            None => {
                let world = self.cdp.send_with_timeout(
                    Some(&self.session_id),
                    "Page.createIsolatedWorld",
                    json!({
                        "frameId": frame_id,
                        "worldName": DECLARED_ICONS_WORLD_NAME,
                    }),
                    timeout,
                )?;
                let Some(cid) = world.get("executionContextId").and_then(Value::as_i64) else {
                    return Err(CuError::internal(
                        "CDP Page.createIsolatedWorld missing executionContextId",
                    ));
                };
                self.process
                    .request_methods
                    .record_icon_world(&frame_id, cid);
                cid
            }
        };
        let expression = if self.observer_installed {
            DECLARED_ICONS_READ_JS
        } else {
            DECLARED_ICONS_JS
        };
        let res = self.cdp.send_with_timeout(
            Some(&self.session_id),
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "contextId": context_id,
                "returnByValue": true,
                "awaitPromise": false,
            }),
            timeout,
        )?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("isolated declared icon evaluation failed");
            return Err(CuError::internal(format!("headless eval error: {msg}")));
        }
        let val = &res["result"]["value"];
        if val.get("non_http").and_then(Value::as_bool) == Some(true) {
            self.process.request_methods.non_http_icon_loader =
                self.process.request_methods.current_loader_id.clone();
        }
        let arr = if self.observer_installed {
            if val.get("ok").and_then(Value::as_bool) != Some(true) {
                let reason = if val.get("missing_observer").and_then(Value::as_bool) == Some(true) {
                    "declared icon observer did not run in isolated world"
                } else {
                    "declared icon observer reported an error"
                };
                return Err(CuError::internal(reason));
            }
            val.get("urls").and_then(Value::as_array).ok_or_else(|| {
                CuError::internal("declared icon observer did not return a urls array")
            })?
        } else {
            val.as_array().ok_or_else(|| {
                CuError::internal("declared icon inspection did not return a JSON array")
            })?
        };
        let strings = |arr: &[Value]| -> Vec<String> {
            arr.iter()
                .filter_map(|v| non_empty_url(v.as_str()))
                .collect()
        };
        let list = |key: &str| val[key].as_array().map_or_else(Vec::new, |a| strings(a));
        Ok(IconRead {
            urls: strings(arr),
            since_load: list("since_load"),
            live: list("live"),
        })
    }

    /// Requests each icon the page declared and replaced before Chrome asked for it
    /// ([`RequestMethodTracker::icons_chrome_skipped`]), and logs a missing one as Chrome does.
    ///
    /// Whether Chrome requests such an icon depends on how fast its processes run. Without this, a
    /// page that declares a missing icon and changes its URL, `<base>` or icon in the same turn
    /// failed the check on one run and passed it on the next.
    ///
    /// This is wider than what Chrome would log on any one run: every such icon is checked, also
    /// those Chrome would never have got round to requesting.
    ///
    /// `deadline` bounds all the requests together. One without an answer by then is left out, like
    /// an icon that never answers Chrome.
    fn check_icons_chrome_skipped(&mut self, deadline: Instant) {
        if !self.observer_installed || !self.process.request_methods.document_loaded {
            return;
        }
        let loader_id = self.process.request_methods.current_loader_id.clone();
        let read = match self.eval_declared_icons_isolated(Duration::from_secs(2)) {
            Ok(read) => read,
            // Nothing to check, for instance while the document is being replaced. The declared
            // icons are read again, failing closed, if a `/favicon.ico` 404 has to be judged.
            Err(e) => {
                tracing::debug!(error = %e, "could not read the page's icons");
                return;
            }
        };
        let skipped = self.process.request_methods.icons_chrome_skipped(&read);
        let Some(frame_id) = self.process.request_methods.top_frame_id.clone() else {
            return;
        };
        if let Some(lid) = loader_id.as_deref() {
            self.process
                .request_methods
                .record_declared_icons(lid, read.urls);
        }
        for url in skipped {
            if Instant::now() >= deadline {
                tracing::warn!("ran out of time checking icons the page replaced");
                return;
            }
            self.process
                .request_methods
                .note_icon_checked(&url, loader_id.as_deref());
            self.request_icon(&frame_id, url, loader_id.clone(), deadline);
        }
    }

    /// Requests each icon whose page was replaced before Chrome had its answer
    /// ([`RequestMethodTracker::take_lost_icons`]), and logs a missing one as Chrome would have,
    /// under the document that asked for it.
    ///
    /// Chrome drops such a request without a word, so a page that declared a missing icon passed
    /// the check whenever it moved on faster than the icon was answered. A later page's own request
    /// for the same URL doesn't replace it: that page may not have declared the icon.
    fn check_lost_icons(&mut self, deadline: Instant) {
        // Without the observer, what a replaced page declared was never read.
        if !self.observer_installed {
            return;
        }
        let Some(frame_id) = self.process.request_methods.top_frame_id.clone() else {
            return;
        };
        let mut lost = self
            .process
            .request_methods
            .take_lost_icons()
            .into_iter()
            .filter(|icon| !self.has_icon_answer(&icon.request_id))
            .collect::<VecDeque<_>>();
        while let Some(icon) = lost.pop_front() {
            if Instant::now() >= deadline {
                tracing::warn!("ran out of time checking icons of replaced pages");
                // The next read of the console goes on with the rest.
                lost.push_front(icon);
                self.process.request_methods.unanswered_icons.extend(lost);
                return;
            }
            self.request_icon(&frame_id, icon.url, Some(icon.loader_id), deadline);
        }
    }

    /// Whether the logs already say how the request `request_id` ended: the icon was there, or its
    /// failure is in the console.
    fn has_icon_answer(&self, request_id: &str) -> bool {
        self.console
            .iter()
            .any(|e| e.request_id.as_deref() == Some(request_id))
            || self.network.iter().any(|n| {
                n.request_id.as_deref() == Some(request_id)
                    && (matches!(n.status, 200..=299) || n.status == 304)
            })
    }

    /// Requests `url` once and returns its HTTP status, or 0 with the network error. `None` without
    /// a result by `deadline`.
    fn load_icon(&mut self, frame_id: &str, url: &str, deadline: Instant) -> Option<(u16, String)> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            tracing::warn!("ran out of time checking an icon");
            return None;
        }
        let res = self.cdp.send_with_timeout(
            Some(&self.session_id),
            "Network.loadNetworkResource",
            json!({
                "frameId": frame_id,
                "url": url,
                "options": {"disableCache": false, "includeCredentials": true},
            }),
            left,
        );
        let resource = match res {
            Ok(res) => res["resource"].clone(),
            Err(e) => {
                tracing::warn!(error = %e, "could not check an icon");
                return None;
            }
        };
        if let Some(stream) = resource["stream"].as_str() {
            let _ = self.cdp.send_with_timeout(
                Some(&self.session_id),
                "IO.close",
                json!({"handle": stream}),
                Duration::from_secs(1),
            );
        }
        let status = resource["httpStatusCode"]
            .as_f64()
            .map_or(0, |status| status as u16);
        let error = resource["netErrorName"].as_str().unwrap_or_default();
        Some((status, error.to_owned()))
    }

    /// Requests `url`, and logs it if it is missing or its server can't be reached, as an icon of
    /// the document `loader_id`.
    ///
    /// A request that ends without an answer is sent once more before `deadline`, as Chrome does
    /// for its own icons, and a connection that is dropped both times is logged as Chrome logs it.
    fn request_icon(
        &mut self,
        frame_id: &str,
        url: String,
        loader_id: Option<String>,
        deadline: Instant,
    ) {
        // This request doesn't pass through `Fetch`, so it would lack the header the origin
        // asks for, and its refusal says nothing about the icon. That leaves out the static
        // preview server's own icons (issue #1208).
        if self.cdp.adds_header(&self.session_id, &url) {
            return;
        }
        let mut resource = self.load_icon(frame_id, &url, deadline);
        if matches!(&resource, Some((0, error)) if !ICON_UNREACHABLE.contains(&error.as_str())) {
            resource = self.load_icon(frame_id, &url, deadline);
        }
        let Some((status, error)) = resource else {
            return;
        };
        // What Chrome says of a response, and of a server it can't reach.
        let (failure, logged_url) = if status >= 400 {
            (
                format!("the server responded with a status of {status}"),
                url.clone(),
            )
        } else if status > 0 {
            return;
        } else if ICON_UNREACHABLE.contains(&error.as_str())
            || ICON_CONNECTION_DROPPED.contains(&error.as_str())
        {
            (error.clone(), format!("failed:{error}"))
        } else {
            tracing::warn!(error, "could not check an icon");
            return;
        };
        self.process.request_methods.next_icon_check += 1;
        let request_id = format!(
            "tamma-icon-check-{}",
            self.process.request_methods.next_icon_check
        );
        self.network.push(NetworkEntry {
            method: "GET".to_owned(),
            url: logged_url,
            status,
            status_text: None,
            resource_type: "other".to_owned(),
            request_headers: Vec::new(),
            request_id: Some(request_id.clone()),
            initiator_type: Some("other".to_owned()),
            loader_id,
        });
        self.console.push(ConsoleEntry {
            level: "error".to_owned(),
            text: format!("Failed to load resource: {failure}"),
            url: Some(url),
            request_id: Some(request_id),
        });
    }

    /// Reads declared `<link rel~="icon">` URLs in the isolated world on page load or when a
    /// candidate `/favicon.ico` 404 arrives (without recursing into `drain_cdp`), caching the
    /// per-document union keyed by `loader_id`. Any eval error or timeout marks the loader as
    /// unknown so collection fails closed instead of treating the failure as "no declared icon".
    fn snapshot_declared_icons_now(&mut self) {
        let loader_id = self.process.request_methods.current_loader_id.clone();
        match self.eval_declared_icons_isolated(Duration::from_secs(2)) {
            Ok(read) => {
                if let Some(lid) = loader_id {
                    self.process
                        .request_methods
                        .record_declared_icons(&lid, read.urls);
                }
            }
            Err(_) => {
                self.process
                    .request_methods
                    .mark_declared_icons_unknown(loader_id.as_deref());
            }
        }
    }

    fn drain_cdp(&mut self) {
        let events = self.cdp.drain_events(Duration::from_millis(20));
        self.ingest(events);
    }

    fn shutdown(mut self) {
        let _ = self.cdp.send_with_timeout(
            None,
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            SHUTDOWN_CDP_TIMEOUT,
        );
        let _ = self
            .cdp
            .send_with_timeout(None, "Browser.close", json!({}), SHUTDOWN_CDP_TIMEOUT);
        // Give Browser.close a brief window to shut down helpers cleanly before group kill.
        let _ = self.process.wait_briefly(Duration::from_millis(250));
        // Dropping `self.process` kills the entire process group and reaps the child.
        drop(self.process);
    }
}

#[derive(Debug, Default)]
struct HeadlessState {
    next_tab: u64,
    tabs: HashMap<String, HeadlessTab>,
}

/// How long the backend waits for Chrome's favicon requests. Production always uses
/// [`FaviconWaitLimits::DEFAULT`].
#[derive(Debug, Clone, Copy)]
struct FaviconWaitLimits {
    /// The longest a new document's first favicon request is waited for, and the longest one
    /// favicon request is waited for, counted from when the backend saw it start.
    per_request: Duration,
    /// The longest a settle waits past its own cap for favicon requests, however many the page
    /// starts.
    past_settle_cap: Duration,
}

impl FaviconWaitLimits {
    const DEFAULT: Self = Self {
        per_request: FAVICON_FETCH_MAX_WAIT,
        past_settle_cap: FAVICON_FETCH_MAX_WAIT,
    };
}

/// Headless Chromium backend implementing [`BrowserBackend`].
#[derive(Debug, Clone)]
pub struct HeadlessChromiumBackend {
    binary: Option<PathBuf>,
    state: Arc<Mutex<HeadlessState>>,
    favicon_wait: FaviconWaitLimits,
}

impl HeadlessChromiumBackend {
    /// Auto-detects an installed Chromium/Chrome executable.
    pub fn auto() -> Self {
        Self::with_binary(find_chromium_binary())
    }

    /// Creates a backend pinned to a specific executable (or `None` when unavailable).
    pub fn with_binary(binary: Option<PathBuf>) -> Self {
        HeadlessChromiumBackend {
            binary,
            state: Arc::new(Mutex::new(HeadlessState::default())),
            favicon_wait: FaviconWaitLimits::DEFAULT,
        }
    }

    /// Replaces the favicon waits of tabs opened from now on (both 5 s in production), so a
    /// test can put the times at which it passes and fails far apart.
    /// - `per_request`: how long one of Chrome's favicon requests is waited for, from when the
    ///   backend saw it start, and how long a new document's first one is waited for.
    /// - `past_settle_cap`: how long a settle waits in all, past its own cap, for them.
    #[cfg(feature = "test-fixtures")]
    #[must_use]
    pub fn with_favicon_wait_limits(
        mut self,
        per_request: Duration,
        past_settle_cap: Duration,
    ) -> Self {
        self.favicon_wait = FaviconWaitLimits {
            per_request,
            past_settle_cap,
        };
        self
    }

    /// The resolved Chromium/Chrome executable path, if present on this host.
    pub fn binary(&self) -> Option<&Path> {
        self.binary.as_deref()
    }

    fn with_tab<T>(&self, tab: &str, f: impl FnOnce(&mut HeadlessTab) -> Result<T>) -> Result<T> {
        let mut st = lock(&self.state);
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("headless tab is closed"))?;
        f(t)
    }

    fn eval_in_tab(t: &mut HeadlessTab, expression: &str, await_promise: bool) -> Result<Value> {
        let res = t.cdp.send(
            Some(&t.session_id),
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
            }),
        )?;
        t.drain_cdp();
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("page script threw an exception");
            return Err(CuError::internal(format!("headless eval error: {msg}")));
        }
        Ok(res["result"]["value"].clone())
    }

    /// Waits, bounded by `max_wait`, until the current document has fired `load` and Chrome's
    /// favicon request for it has finished, or until no such request is coming.
    ///
    /// Chrome fetches a page's icon (a declared `<link rel=icon>`, or `/favicon.ico` when none is
    /// declared) only after `load`, and only after its own favicon bookkeeping, which sends no
    /// network traffic. [`Self::wait_for_settle`] ends after 80 ms with no request in flight, so
    /// on a slow machine it could end, and the console be read, before that request started. A
    /// broken icon's 404 then passed unseen, depending only on Chrome's timing. Once the request
    /// has finished, its response and console error are in the tab's logs.
    ///
    /// Chrome requests no icon for non-http(s) pages or `data:` icons, nor again for an icon
    /// whose result it remembers from an earlier document in the tab, so the wait ends as soon
    /// as the document has loaded in those cases (see
    /// [`RequestMethodTracker::favicon_fetch_expected`]). `max_wait` bounds the rest.
    fn wait_for_document_favicon(t: &mut HeadlessTab, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        loop {
            t.drain_cdp();
            let tracker = &t.process.request_methods;
            if tracker.favicon_fetch_finished
                || (tracker.document_loaded && !tracker.favicon_fetch_expected(&t.url))
                || Instant::now() >= deadline
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Bounded settle wait after navigation or user interaction:
    /// 1. waits for in-flight HTTP/fetch requests to go quiet (bounded by `max_wait`), and past
    ///    that bound for Chrome's own favicon requests that are in flight, each until
    ///    [`FAVICON_FETCH_MAX_WAIT`] after the backend saw it start, and in all until `max_wait`
    ///    plus [`FAVICON_FETCH_MAX_WAIT`] (both from the tab's [`FaviconWaitLimits`]);
    /// 2. waits for `document.readyState === 'complete'`, `document.fonts.ready`,
    ///    non-infinite CSS animations/transitions, and two animation frames.
    ///
    /// A page can change its icons at any time after `load`, and Chrome then requests the new
    /// icon. Its 404 is a finding only once it is in the console, so a favicon request Chrome
    /// has already sent is waited for even past `max_wait`. One that Chrome has not sent yet
    /// when the settle ends is not: nothing says it is coming. The total bound stops a page
    /// that keeps pointing its icon at new URLs that never answer from holding the settle.
    fn wait_for_settle(t: &mut HeadlessTab, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        let limits = t.favicon_wait;
        let hard_deadline = deadline + limits.past_settle_cap;
        let mut quiet_since: Option<Instant> = None;
        loop {
            t.drain_cdp();
            if t.in_flight.is_empty() {
                let start = *quiet_since.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_millis(80) {
                    break;
                }
            } else {
                quiet_since = None;
            }
            let now = Instant::now();
            if now >= hard_deadline
                || (now >= deadline
                    && !t
                        .process
                        .request_methods
                        .favicon_fetch_pending(now, limits.per_request))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = Self::eval_in_tab(t, SETTLE_JS, true);
        t.drain_cdp();
    }
}

impl Drop for HeadlessState {
    fn drop(&mut self) {
        for (_, tab) in self.tabs.drain() {
            tab.shutdown();
        }
    }
}

enum StartupFailure {
    Exited { status: ExitStatus, stderr: String },
    TimedOut { stderr: String },
}

/// The end of the browser's stderr, scrubbed, for a startup error.
fn stderr_tail(stderr: &str) -> String {
    const TAIL_CHARS: usize = 2000;
    let scrubbed = crate::redact::scrub_text(stderr.trim());
    let skip = scrubbed.chars().count().saturating_sub(TAIL_CHARS);
    scrubbed.chars().skip(skip).collect()
}

impl StartupFailure {
    fn into_error(self) -> CuError {
        let (error, stderr) = match self {
            StartupFailure::Exited { status, stderr } => (
                CuError::unavailable(format!(
                    "headless browser exited before opening CDP ({status})"
                )),
                stderr,
            ),
            StartupFailure::TimedOut { stderr } => (
                CuError::unavailable("timed out waiting for the headless browser's DevTools pipe"),
                stderr,
            ),
        };
        let mut data = json!({
            "browser_launch_failed": true,
            "sandbox_failed": is_sandbox_launch_failure(&stderr),
        });
        let tail = stderr_tail(&stderr);
        if !tail.is_empty() {
            data["stderr_tail"] = Value::String(tail);
        }
        error.with_data(data)
    }
}

fn spawn_and_wait_cdp(
    bin: &Path,
    profile_dir: &Path,
    viewport: Viewport,
) -> Result<(ChromeProcessGuard, CdpClient)> {
    let args = headless_launch_args(profile_dir, viewport);
    let (mut guard, mut cdp) = ChromeProcessGuard::spawn(bin, &args)?;
    match wait_until_cdp_answers(&mut guard, &mut cdp, STARTUP_TIMEOUT) {
        Ok(()) => Ok((guard, cdp)),
        // A browser's first start after it is installed or updated can wait on the antivirus
        // scan (Microsoft Defender on Windows) for longer than a start may take; once scanned
        // it starts quickly. A start that timed out (never one that exited) is tried once more,
        // with the longer first-start wait, once for each build of the browser.
        Err(StartupFailure::TimedOut { .. }) if tamma_core::first_start::retry_slow_start(bin) => {
            drop(guard);
            let (mut retry_guard, mut cdp) = ChromeProcessGuard::spawn(bin, &args)?;
            wait_until_cdp_answers(
                &mut retry_guard,
                &mut cdp,
                tamma_core::first_start::FIRST_START_TIMEOUT,
            )
            .map_err(StartupFailure::into_error)?;
            Ok((retry_guard, cdp))
        }
        Err(first_failure) => {
            drop(guard);
            #[cfg(target_os = "linux")]
            {
                let allow_fallback = std::env::var(HEADLESS_ALLOW_NO_SANDBOX_ENV)
                    .ok()
                    .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
                // Only retry with `--no-sandbox` when Chromium actually exited with a recognized
                // sandbox error (NEVER on a startup timeout or unrelated crash).
                let should_retry_no_sandbox = allow_fallback
                    && matches!(
                        &first_failure,
                        StartupFailure::Exited { stderr, .. } if is_sandbox_launch_failure(stderr)
                    );
                if should_retry_no_sandbox {
                    let mut fallback_args = headless_launch_args(profile_dir, viewport);
                    if let Some(last) = fallback_args.pop() {
                        fallback_args.push("--no-sandbox".to_owned());
                        fallback_args.push(last);
                    }
                    let (mut retry_guard, mut cdp) =
                        ChromeProcessGuard::spawn(bin, &fallback_args)?;
                    wait_until_cdp_answers(&mut retry_guard, &mut cdp, STARTUP_TIMEOUT)
                        .map_err(StartupFailure::into_error)?;
                    return Ok((retry_guard, cdp));
                }
            }
            Err(first_failure.into_error())
        }
    }
}

/// Waits for the browser's first answer on its debugging pipe: it reads commands once DevTools
/// is up, and its end of the pipe closes if it exits first.
fn wait_until_cdp_answers(
    process: &mut ChromeProcessGuard,
    cdp: &mut CdpClient,
    timeout: Duration,
) -> std::result::Result<(), StartupFailure> {
    if cdp
        .send_with_timeout(None, "Browser.getVersion", json!({}), timeout)
        .is_ok()
    {
        return Ok(());
    }
    // A browser whose pipe closed exits within moments; one that is still running timed out.
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Ok(Some(status)) = process.try_wait() {
            // Brief grace for the stderr reader thread to flush Chromium's exit diagnostic.
            std::thread::sleep(Duration::from_millis(40));
            return Err(StartupFailure::Exited {
                status,
                stderr: process.stderr_text(),
            });
        }
        if Instant::now() >= deadline {
            return Err(StartupFailure::TimedOut {
                stderr: process.stderr_text(),
            });
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG_SIG {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

/// The longest [`HeadlessChromiumBackend::wait_for_document_favicon`] waits.
const FAVICON_FETCH_MAX_WAIT: Duration = Duration::from_secs(5);

/// The longest a click waits for a navigation it started to commit after its first settle. A
/// page whose subresource hangs never stops loading, so this must stay short.
///
/// The cost: a click whose navigation takes longer to commit than the first settle plus this
/// wait returns without the new document's `load` and favicon wait. The first settle takes at
/// most 1.5 s, or up to 6.5 s while one of Chrome's favicon requests is in flight, so that is
/// a commit later than about 4.5 s, or up to 9.5 s. That document's icon 404 is logged only
/// later, and the next call sees the committed page.
const LATE_COMMIT_MAX_WAIT: Duration = Duration::from_secs(3);

/// The errors that say an icon's server can't be reached. Others, such as a request aborted by a
/// navigation or a machine out of sockets, say nothing about the icon.
const ICON_UNREACHABLE: &[&str] = &["net::ERR_CONNECTION_REFUSED", "net::ERR_NAME_NOT_RESOLVED"];

/// The errors that say the server closed the connection instead of answering. Once can be chance.
const ICON_CONNECTION_DROPPED: &[&str] = &[
    "net::ERR_EMPTY_RESPONSE",
    "net::ERR_CONNECTION_RESET",
    "net::ERR_CONNECTION_CLOSED",
    "net::ERR_CONNECTION_ABORTED",
];

/// Icon requests without an answer remembered per tab.
const MAX_UNANSWERED_ICONS: usize = 64;

/// Icon URLs remembered per tab before the set starts over.
const MAX_FETCHED_ICON_URLS: usize = 512;

const SETTLE_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const deadline = Date.now() + 2000;
  // Wait briefly for document.readyState === 'complete'.
  while (document.readyState !== 'complete' && Date.now() < deadline) {
    await sleep(25);
  }
  // Wait for web fonts (bounded so slow/broken fonts never stall).
  if (document.fonts && document.fonts.ready) {
    await Promise.race([document.fonts.ready.catch(() => {}), sleep(350)]);
  }
  // Wait for finite CSS transitions/animations (skip infinite spinners).
  if (typeof document.getAnimations === 'function') {
    const animDeadline = Math.min(deadline, Date.now() + 500);
    while (Date.now() < animDeadline) {
      const running = document.getAnimations().filter((a) => {
        if (a.playState !== 'running') return false;
        const timing = a.effect && typeof a.effect.getComputedTiming === 'function'
          ? a.effect.getComputedTiming()
          : null;
        return !timing || timing.iterations !== Infinity;
      });
      if (running.length === 0) break;
      await sleep(30);
    }
  }
  // Two animation frames for final layout & paint settle.
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  return true;
})()"##;

const SNAPSHOT_JS: &str = r##"(() => {
  for (const prev of document.querySelectorAll('[data-tamma-node]')) {
    prev.removeAttribute('data-tamma-node');
  }
  const sel = 'button, a[href], input:not([type="hidden"]), select, textarea, [role="button"], [role="link"], [role="textbox"], [role="combobox"], [role="checkbox"], [role="radio"]';
  const nodes = [];
  let idx = 0;
  for (const el of Array.from(document.querySelectorAll(sel)).slice(0, 200)) {
    const st = window.getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || el.getClientRects().length === 0) continue;
    idx += 1;
    const nodeId = 'n' + idx;
    el.setAttribute('data-tamma-node', nodeId);
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute('role') || (
      tag === 'a' ? 'link' :
      tag === 'button' ? 'button' :
      tag === 'select' ? 'combobox' :
      tag === 'textarea' ? 'textbox' :
      tag === 'input' ? (
        el.type === 'checkbox' ? 'checkbox' :
        el.type === 'radio' ? 'radio' :
        (el.type === 'submit' || el.type === 'button') ? 'button' : 'textbox'
      ) : tag
    );
    let labelText = '';
    if (el.id) {
      const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (lbl) labelText = (lbl.innerText || lbl.textContent || '').trim();
    }
    if (!labelText) {
      const wrap = el.closest('label');
      if (wrap) {
        const clone = wrap.cloneNode(true);
        clone.querySelectorAll('select, input, textarea, button').forEach((c) => c.remove());
        labelText = (clone.innerText || clone.textContent || '').trim();
      }
    }
    const name = (
      el.getAttribute('aria-label') ||
      labelText ||
      (tag === 'select' ? '' : (el.innerText || el.textContent)) ||
      el.getAttribute('placeholder') ||
      el.getAttribute('title') ||
      el.getAttribute('name') ||
      el.id ||
      ''
    ).trim().slice(0, 160);
    const value = (tag === 'input' || tag === 'textarea' || tag === 'select')
      ? String(el.value ?? '')
      : null;
    nodes.push({
      node_id: nodeId,
      role,
      name,
      value,
      input_type: tag === 'input' ? (el.getAttribute('type') || 'text') : null,
      autocomplete: el.getAttribute('autocomplete') || null,
      field_name: (el.getAttribute('name') || el.id || name).toLowerCase(),
    });
  }
  return nodes;
})()"##;

fn attach_new_target(cdp: &mut CdpClient) -> Result<(String, String)> {
    let created = cdp.send(None, "Target.createTarget", json!({"url": "about:blank"}))?;
    let target_id = created["targetId"]
        .as_str()
        .ok_or_else(|| CuError::internal("CDP Target.createTarget missing targetId"))?
        .to_owned();
    let attached = cdp.send(
        None,
        "Target.attachToTarget",
        json!({"targetId": target_id, "flatten": true}),
    )?;
    let session_id = attached["sessionId"]
        .as_str()
        .ok_or_else(|| CuError::internal("CDP Target.attachToTarget missing sessionId"))?
        .to_owned();
    Ok((target_id, session_id))
}

impl BrowserBackend for HeadlessChromiumBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::HeadlessChromium
    }

    fn capabilities(&self) -> BackendCapabilities {
        let available = self.binary.as_ref().is_some_and(|p| p.is_file());
        BackendCapabilities {
            backend: BackendKind::HeadlessChromium,
            available,
            headless: true,
            reason: (!available).then(|| {
                "no Chromium-based browser binary was found for headless execution".to_owned()
            }),
            supported: if available {
                vec![
                    PreviewOp::Navigate,
                    PreviewOp::Snapshot,
                    PreviewOp::Click,
                    PreviewOp::Type,
                    PreviewOp::Select,
                    PreviewOp::Screenshot,
                    PreviewOp::Console,
                    PreviewOp::Network,
                    PreviewOp::Viewport,
                    PreviewOp::Appearance,
                ]
            } else {
                Vec::new()
            },
            persistent_profiles: false,
            passkeys: PasskeySupport::Unsupported,
        }
    }

    fn open_tab(&self, target: TabTarget<'_>) -> Result<String> {
        let bin = self
            .binary
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(|| {
                CuError::unavailable(
                    "no Chromium-based browser binary was found for headless execution",
                )
            })?;
        let profile = match target {
            TabTarget::Profile(h) => h,
            TabTarget::External { .. } => {
                return Err(CuError::invalid(
                    "headless browser sessions never attach to an external tab",
                ));
            }
        };
        if profile.kind != ProfileKind::Ephemeral {
            return Err(CuError::invalid(
                "headless browser sessions require an ephemeral profile",
            ));
        }

        let viewport = DEFAULT_VIEWPORT;
        // `process` is a Drop guard: any `?` below terminates the whole Chromium process group.
        let (process, mut cdp) = spawn_and_wait_cdp(bin, &profile.dir, viewport)?;

        let (target_id, session_id) = attach_new_target(&mut cdp)?;
        cdp.send(Some(&session_id), "Page.enable", json!({}))?;
        cdp.send(Some(&session_id), "Runtime.enable", json!({}))?;
        cdp.send(Some(&session_id), "Log.enable", json!({}))?;
        cdp.send(Some(&session_id), "Network.enable", json!({}))?;
        cdp.send(
            Some(&session_id),
            "Page.addScriptToEvaluateOnNewDocument",
            json!({
                "source": DECLARED_ICONS_OBSERVER_JS,
                "worldName": DECLARED_ICONS_WORLD_NAME,
            }),
        )?;
        cdp.send(
            Some(&session_id),
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport.width,
                "height": viewport.height,
                "deviceScaleFactor": viewport.scale_factor,
                "mobile": viewport.mobile,
            }),
        )?;

        let mut st = lock(&self.state);
        st.next_tab += 1;
        let tab_id = format!("headless-tab-{}", st.next_tab);
        st.tabs.insert(
            tab_id.clone(),
            HeadlessTab {
                process,
                cdp,
                session_id,
                target_id,
                url: "about:blank".to_owned(),
                document_seq: 1,
                viewport,
                console: Vec::new(),
                network: Vec::new(),
                in_flight: HashSet::new(),
                observer_installed: true,
                favicon_wait: self.favicon_wait,
            },
        );
        Ok(tab_id)
    }

    fn close_tab(&self, tab: &str) {
        if let Some(t) = lock(&self.state).tabs.remove(tab) {
            t.shutdown();
        }
    }

    fn document(&self, tab: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
                loader_id: t.process.request_methods.current_loader_id.clone(),
            })
        })
    }

    fn add_origin_header(&self, tab: &str, secret: &OriginSecret) -> Result<()> {
        self.with_tab(tab, |t| {
            let session_id = t.session_id.clone();
            t.cdp
                .add_origin_header(&session_id, &secret.origin, &secret.header, &secret.value)
        })
    }

    fn navigate(&self, tab: &str, url: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.console.clear();
            t.network.clear();
            t.in_flight.clear();
            t.process.request_methods.reset_favicon_fetch();
            // Like the logs, what earlier pages left unanswered belongs to the visit that ends here.
            t.process.request_methods.unanswered_icons.clear();
            // Do not clear `t.process.request_methods`: an in-flight request (e.g. a POST
            // spanning a same-document `#fragment` navigation) still needs its original method
            // when `Network.responseReceived` / `Network.loadingFailed` arrives afterwards.
            // Entries are retired on `Network.loadingFinished`, `Network.loadingFailed`, and
            // bounded FIFO eviction.
            let nav = t
                .cdp
                .send(Some(&t.session_id), "Page.navigate", json!({"url": url}))?;
            if let Some(err_text) = nav.get("errorText").and_then(Value::as_str) {
                return Err(CuError::unavailable(format!(
                    "navigation failed: {err_text}"
                )));
            }
            if let Some(fid) = non_empty_url(nav.get("frameId").and_then(Value::as_str)) {
                t.process.request_methods.top_frame_id = Some(fid);
            }
            // Same-document navigations (e.g. `#hash` fragment changes) omit `loaderId` in CDP
            // and never emit `Page.loadEventFired`; skip the full load wait when it is absent.
            let nav_loader_id = nav
                .get("loaderId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(lid) = nav_loader_id.clone() {
                t.process.request_methods.current_loader_id = Some(lid);
                t.process.request_methods.uncertain_without_loader = false;
            }
            if let Some(ref lid) = nav_loader_id {
                let (loaded, events) =
                    t.cdp
                        .wait_for_event(&t.session_id, "Page.loadEventFired", NAV_TIMEOUT);
                t.ingest(events);
                if !loaded {
                    // Fallback: verify readyState in case load fired synchronously before wait.
                    let ready = Self::eval_in_tab(t, "document.readyState", false)?;
                    if ready.as_str() != Some("complete") && ready.as_str() != Some("interactive") {
                        return Err(CuError::unavailable(format!(
                            "page load timed out for {}",
                            crate::redact::strip_url_credentials(url)
                        )));
                    }
                    // Accepted while a subresource still hangs: the top frame may never report
                    // that it stopped loading, so stop treating it as mid-navigation.
                    t.process.request_methods.top_frame_loading = false;
                }
                t.process.request_methods.document_loaded = true;
                if t.observer_installed && !t.process.request_methods.has_snapshotted_loader(lid) {
                    t.snapshot_declared_icons_now();
                }
                Self::wait_for_document_favicon(t, t.favicon_wait.per_request);
            }
            Self::wait_for_settle(t, Duration::from_millis(1500));
            let current_url = Self::eval_in_tab(t, "window.location.href", false)?
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| url.to_owned());
            t.url = current_url;
            t.document_seq += 1;
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
                loader_id: t.process.request_methods.current_loader_id.clone(),
            })
        })
    }

    fn snapshot(&self, tab: &str) -> Result<Vec<DomNode>> {
        self.with_tab(tab, |t| {
            let val = Self::eval_in_tab(t, SNAPSHOT_JS, false)?;
            let arr = val.as_array().cloned().unwrap_or_default();
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(DomNode {
                    node_id: item["node_id"].as_str().unwrap_or_default().to_owned(),
                    role: item["role"].as_str().unwrap_or("generic").to_owned(),
                    name: item["name"].as_str().unwrap_or_default().to_owned(),
                    value: item["value"].as_str().map(str::to_owned),
                    input_type: item["input_type"].as_str().map(str::to_owned),
                    autocomplete: item["autocomplete"].as_str().map(str::to_owned),
                    field_name: item["field_name"].as_str().unwrap_or_default().to_owned(),
                });
            }
            Ok(out)
        })
    }

    fn click(&self, tab: &str, node: &str) -> Result<()> {
        let node_json = Value::from(node).to_string();
        let script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                el.scrollIntoView({{ block: 'center', inline: 'center' }});
                el.focus();
                el.click();
                return {{ ok: true }};
            }})()"#
        );
        self.with_tab(tab, |t| {
            let commits_before = t.process.request_methods.document_commits;
            let res = Self::eval_in_tab(t, &script, false)?;
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(1500));
            // A navigation the click started can commit after that settle: while the top frame is
            // still loading and nothing has committed, keep waiting (bounded) for the commit.
            let nav_deadline = Instant::now() + LATE_COMMIT_MAX_WAIT;
            while t.process.request_methods.document_commits == commits_before
                && t.process.request_methods.top_frame_loading
                && Instant::now() < nav_deadline
            {
                std::thread::sleep(Duration::from_millis(25));
                t.drain_cdp();
            }
            // A click that loaded a new document gets the same wait as `navigate` for that
            // document's `load` and favicon request, then settles again.
            if t.process.request_methods.document_commits != commits_before {
                Self::wait_for_document_favicon(t, t.favicon_wait.per_request);
                Self::wait_for_settle(t, Duration::from_millis(1500));
            }
            if let Ok(href_val) = Self::eval_in_tab(t, "window.location.href", false) {
                if let Some(href) = href_val.as_str() {
                    if href != t.url {
                        t.url = href.to_owned();
                        t.document_seq += 1;
                    }
                }
            }
            t.drain_cdp();
            Ok(())
        })
    }

    fn type_text(&self, tab: &str, node: &str, text: &str) -> Result<()> {
        let node_json = Value::from(node).to_string();
        let text_json = Value::from(text).to_string();
        // Step 1: focus & select existing text so CDP Input.insertText replaces it natively
        // (working transparently with React/Vue/Svelte controlled inputs and native inputs).
        let prep_script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                const tag = el.tagName.toLowerCase();
                if (tag === 'select') return {{ ok: true, is_select: true }};
                el.scrollIntoView({{ block: 'center', inline: 'center' }});
                el.focus();
                const isInput = tag === 'input' || tag === 'textarea';
                const hadValue = isInput ? String(el.value ?? '').length > 0 : (el.textContent || '').length > 0;
                if (isInput && typeof el.select === 'function') {{
                    try {{ el.select(); }} catch (_e) {{}}
                }} else if (el.isContentEditable) {{
                    const range = document.createRange();
                    range.selectNodeContents(el);
                    const sel = window.getSelection();
                    if (sel) {{ sel.removeAllRanges(); sel.addRange(range); }}
                }}
                const inputType = tag === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : '';
                const supportsInsertText = tag === 'textarea' || el.isContentEditable || (
                    tag === 'input' && !['date', 'datetime-local', 'month', 'week', 'time', 'color', 'range'].includes(inputType)
                );
                return {{ ok: true, is_select: false, supports_insert_text: supportsInsertText, had_value: hadValue }};
            }})()"#
        );

        let is_select = self.with_tab(tab, |t| {
            let prep = Self::eval_in_tab(t, &prep_script, false)?;
            if prep["ok"] != true {
                return Err(CuError::not_found(
                    prep["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            if prep["is_select"] == true {
                return Ok(true);
            }
            if prep["supports_insert_text"] == true {
                if text.is_empty() {
                    if prep["had_value"] == true {
                        let _ = t.cdp.send(
                            Some(&t.session_id),
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "rawKeyDown",
                                "key": "Backspace",
                                "code": "Backspace",
                                "windowsVirtualKeyCode": 8,
                            }),
                        );
                        let _ = t.cdp.send(
                            Some(&t.session_id),
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "keyUp",
                                "key": "Backspace",
                                "code": "Backspace",
                                "windowsVirtualKeyCode": 8,
                            }),
                        );
                    }
                } else {
                    t.cdp.send(
                        Some(&t.session_id),
                        "Input.insertText",
                        json!({"text": text}),
                    )?;
                }
            }

            // Step 2: verify value and fall back to the native prototype setter (bypassing
            // React's instance-level value tracker) if needed, then fire change.
            let finalize_script = format!(
                r#"(() => {{
                    const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                    if (!el) return {{ ok: false, reason: 'element not found' }};
                    const tag = el.tagName.toLowerCase();
                    const desired = {text_json};
                    if (tag === 'input' || tag === 'textarea') {{
                        if (el.value !== desired) {{
                            const prev = el.value;
                            const proto = tag === 'textarea'
                                ? window.HTMLTextAreaElement.prototype
                                : window.HTMLInputElement.prototype;
                            const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                            if (desc && typeof desc.set === 'function') {{
                                desc.set.call(el, desired);
                            }} else {{
                                el.value = desired;
                            }}
                            if (el._valueTracker && typeof el._valueTracker.setValue === 'function') {{
                                el._valueTracker.setValue(prev);
                            }}
                            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                        }}
                    }}
                    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return {{ ok: true }};
                }})()"#
            );
            let fin = Self::eval_in_tab(t, &finalize_script, false)?;
            if fin["ok"] != true {
                return Err(CuError::not_found(
                    fin["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(800));
            Ok(false)
        })?;

        if is_select {
            return self.select(tab, node, text);
        }
        Ok(())
    }

    fn select(&self, tab: &str, node: &str, value: &str) -> Result<()> {
        let node_json = Value::from(node).to_string();
        let value_json = Value::from(value).to_string();
        let script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                if (el.tagName.toLowerCase() !== 'select') return {{ ok: false, not_select: true }};
                const target = {value_json};
                const lower = target.toLowerCase();
                const opts = Array.from(el.options || []);
                const match = opts.find((o) => o.value === target)
                    || opts.find((o) => (o.textContent || '').trim() === target)
                    || opts.find((o) => o.value.toLowerCase() === lower || (o.textContent || '').trim().toLowerCase() === lower);
                if (!match) return {{ ok: false, reason: 'option not found' }};
                const prev = el.value;
                el.focus();
                const desc = Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value');
                if (desc && typeof desc.set === 'function') {{
                    desc.set.call(el, match.value);
                }} else {{
                    el.value = match.value;
                }}
                if (el._valueTracker && typeof el._valueTracker.setValue === 'function') {{
                    el._valueTracker.setValue(prev);
                }}
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return {{ ok: true }};
            }})()"#
        );
        let fallback_to_type = self.with_tab(tab, |t| {
            let res = Self::eval_in_tab(t, &script, false)?;
            if res["not_select"] == true {
                return Ok(true);
            }
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("option not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(800));
            Ok(false)
        })?;
        if fallback_to_type {
            return self.type_text(tab, node, value);
        }
        Ok(())
    }

    fn screenshot(&self, tab: &str) -> Result<ScreenshotInfo> {
        self.capture_screenshot_png(tab).map(|c| c.info)
    }

    fn capture_screenshot_png(&self, tab: &str) -> Result<ScreenshotCapture> {
        self.with_tab(tab, |t| {
            let res = t.cdp.send(
                Some(&t.session_id),
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                }),
            )?;
            let b64 = res["data"]
                .as_str()
                .ok_or_else(|| CuError::internal("CDP screenshot missing data"))?;
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| CuError::internal(format!("invalid screenshot base64: {e}")))?;
            let (width, height) = png_dimensions(&png_bytes).unwrap_or((
                t.viewport.width * t.viewport.scale_factor,
                t.viewport.height * t.viewport.scale_factor,
            ));
            let digest = hex::encode(Sha256::digest(&png_bytes));
            let info = ScreenshotInfo {
                width,
                height,
                bytes: png_bytes.len(),
                digest,
            };
            Ok(ScreenshotCapture { info, png_bytes })
        })
    }

    fn evaluate_json(&self, tab: &str, script: &str) -> Result<Value> {
        self.with_tab(tab, |t| Self::eval_in_tab(t, script, true))
    }

    fn declared_icon_urls(&self, tab: &str) -> Result<DeclaredIconsSnapshot> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            let loader_before = t.process.request_methods.current_loader_id.clone();
            if t.observer_installed {
                if loader_before.is_none() {
                    return Err(CuError::internal(
                        "cannot verify declared icons without document loader id",
                    ));
                }
                if t.process
                    .request_methods
                    .is_declared_icons_unknown(loader_before.as_deref())
                {
                    return Err(CuError::internal(
                        "declared icon state is unknown after an earlier snapshot error or timeout",
                    ));
                }
            }
            let live = match t.eval_declared_icons_isolated(Duration::from_secs(5)) {
                Ok(read) => read.urls,
                Err(e) => {
                    t.process
                        .request_methods
                        .mark_declared_icons_unknown(loader_before.as_deref());
                    return Err(e);
                }
            };
            t.drain_cdp();
            let loader_after = t.process.request_methods.current_loader_id.clone();
            if loader_after != loader_before {
                return Err(CuError::internal(
                    "document changed during declared icon inspection",
                ));
            }
            if t.observer_installed
                && t.process
                    .request_methods
                    .is_declared_icons_unknown(loader_after.as_deref())
            {
                return Err(CuError::internal(
                    "declared icon state became unknown during collection",
                ));
            }
            let urls = if let Some(ref lid) = loader_after {
                t.process.request_methods.record_declared_icons(lid, live);
                if t.observer_installed
                    && t.process
                        .request_methods
                        .is_declared_icons_unknown(Some(lid.as_str()))
                {
                    return Err(CuError::internal(
                        "declared icon history exceeded per-document limit",
                    ));
                }
                t.process.request_methods.declared_icons_for(lid)
            } else {
                live
            };
            Ok(DeclaredIconsSnapshot {
                loader_id: loader_after,
                urls,
            })
        })
    }

    fn console(&self, tab: &str) -> Result<Vec<ConsoleEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            let deadline = Instant::now() + t.favicon_wait.per_request;
            t.check_lost_icons(deadline);
            t.check_icons_chrome_skipped(deadline);
            t.drain_cdp();
            Ok(t.console.clone())
        })
    }

    fn network(&self, tab: &str) -> Result<Vec<NetworkEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(t.network.clone())
        })
    }

    fn set_viewport(&self, tab: &str, v: &Viewport) -> Result<()> {
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": v.width,
                    "height": v.height,
                    "deviceScaleFactor": v.scale_factor,
                    "mobile": v.mobile,
                }),
            )?;
            t.viewport = *v;
            Ok(())
        })
    }

    fn set_appearance(&self, tab: &str, a: Appearance) -> Result<()> {
        let value = match a {
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::System => "",
        };
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setEmulatedMedia",
                json!({
                    "features": [{"name": "prefers-color-scheme", "value": value}]
                }),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_are_strictly_headless_pipe_only_ephemeral_and_sandboxed() {
        let profile = Path::new("/tmp/tamma-ephemeral-test");
        let args = headless_launch_args(profile, DEFAULT_VIEWPORT);
        assert!(
            args.iter().any(|a| a == "--headless=new"),
            "must launch with --headless=new (no visible window): {args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--remote-debugging-pipe"),
            "must speak CDP over the pipe Tamma holds: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.starts_with("--remote-debugging-port")
                || a.starts_with("--remote-debugging-address")),
            "must never open a debugging port: {args:?}"
        );
        assert!(
            args.iter()
                .any(|a| a == &format!("--user-data-dir={}", profile.display())),
            "must isolate profile directory"
        );
        assert!(
            !args.iter().any(|a| a == "--no-sandbox"),
            "sandbox must stay enabled by default: {args:?}"
        );
    }

    #[test]
    fn unavailable_backend_reports_honestly_and_stays_headless() {
        let backend = HeadlessChromiumBackend::with_binary(None);
        let caps = backend.capabilities();
        assert_eq!(caps.backend, BackendKind::HeadlessChromium);
        assert!(!caps.available);
        assert!(caps.headless);
        assert!(!caps.persistent_profiles);
        assert!(caps.reason.is_some());
    }

    #[test]
    fn favicon_fetch_finishes_only_for_chromes_own_icon_requests_of_the_current_document() {
        let mut url = "about:blank".to_owned();
        let mut document_seq = 0;
        let mut console = Vec::new();
        let mut network = Vec::new();
        let mut in_flight = HashSet::new();
        let mut request_methods = RequestMethodTracker {
            current_loader_id: Some("doc-1".to_owned()),
            ..RequestMethodTracker::default()
        };
        let event = |method: &str, params: Value| CdpEvent {
            session_id: Some("session".to_owned()),
            method: method.to_owned(),
            params,
        };
        let mut ingest = |request_methods: &mut RequestMethodTracker, events: Vec<CdpEvent>| {
            TabSessionRef {
                session_id: "session",
                url: &mut url,
                document_seq: &mut document_seq,
                console: &mut console,
                network: &mut network,
                in_flight: &mut in_flight,
                request_methods,
            }
            .ingest(events);
        };
        let started = |id: &str, rtype: &str, initiator: &str, loader: &str| {
            event(
                "Network.requestWillBeSent",
                json!({
                    "requestId": id,
                    "type": rtype,
                    "loaderId": loader,
                    "initiator": {"type": initiator},
                    "request": {"method": "GET", "url": format!("https://fixture.invalid/{id}")}
                }),
            )
        };

        // A page script's fetch, a parser-loaded image, a script-initiated request of type
        // `Other`, a browser-initiated document request and a favicon-shaped request of another
        // document finishing do not count as the current document's favicon request.
        ingest(
            &mut request_methods,
            vec![
                started("app-fetch", "Fetch", "script", "doc-1"),
                started("logo", "Image", "parser", "doc-1"),
                started("beacon", "Other", "script", "doc-1"),
                started("frame-doc", "Document", "other", "doc-1"),
                started("old-icon", "Other", "other", "doc-0"),
                event("Network.loadingFinished", json!({"requestId": "app-fetch"})),
                event("Network.loadingFinished", json!({"requestId": "logo"})),
                event("Network.loadingFinished", json!({"requestId": "beacon"})),
                event("Network.loadingFinished", json!({"requestId": "frame-doc"})),
                event("Network.loadingFinished", json!({"requestId": "old-icon"})),
            ],
        );
        assert!(!request_methods.favicon_fetch_finished);

        // Chrome's own icon request finishing, even with a failure, does.
        ingest(
            &mut request_methods,
            vec![started("icon", "Other", "other", "doc-1")],
        );
        assert!(!request_methods.favicon_fetch_finished);
        ingest(
            &mut request_methods,
            vec![event(
                "Network.loadingFailed",
                json!({"requestId": "icon", "type": "Other", "errorText": "net::ERR_FAILED"}),
            )],
        );
        assert!(request_methods.favicon_fetch_finished);

        // A new top-level document starts over.
        ingest(
            &mut request_methods,
            vec![event(
                "Page.frameNavigated",
                json!({"frame": {"id": "main", "url": "https://fixture.invalid/next", "loaderId": "doc-2"}}),
            )],
        );
        assert!(!request_methods.favicon_fetch_finished);
    }

    #[test]
    fn favicon_request_is_expected_only_for_icons_chrome_has_not_fetched_in_the_tab() {
        let mut url = "about:blank".to_owned();
        let mut document_seq = 0;
        let mut console = Vec::new();
        let mut network = Vec::new();
        let mut in_flight = HashSet::new();
        let mut tracker = RequestMethodTracker {
            top_frame_id: Some("main".to_owned()),
            current_loader_id: Some("doc-1".to_owned()),
            ..RequestMethodTracker::default()
        };
        let event = |method: &str, params: Value| CdpEvent {
            session_id: Some("session".to_owned()),
            method: method.to_owned(),
            params,
        };
        let mut ingest = |tracker: &mut RequestMethodTracker, events: Vec<CdpEvent>| {
            TabSessionRef {
                session_id: "session",
                url: &mut url,
                document_seq: &mut document_seq,
                console: &mut console,
                network: &mut network,
                in_flight: &mut in_flight,
                request_methods: tracker,
            }
            .ingest(events);
        };
        let icon_fetched = |id: &str, icon_url: &str, loader: &str| {
            vec![
                event(
                    "Network.requestWillBeSent",
                    json!({
                        "requestId": id,
                        "type": "Other",
                        "loaderId": loader,
                        "initiator": {"type": "other"},
                        "request": {"method": "GET", "url": icon_url}
                    }),
                ),
                event("Network.loadingFinished", json!({"requestId": id})),
            ]
        };
        let page = "https://fixture.invalid/one";
        let navigated = |id: &str, url: &str, loader: &str| {
            event(
                "Page.frameNavigated",
                json!({"frame": {"id": id, "url": url, "loaderId": loader}}),
            )
        };

        // First document: before its declared icons are read, a request is expected. Then, with
        // no icon declared, Chrome's `/favicon.ico` probe is expected until it has finished.
        assert!(tracker.favicon_fetch_expected(page));
        tracker.record_declared_icons("doc-1", Vec::new());
        assert!(tracker.favicon_fetch_expected(page));
        ingest(
            &mut tracker,
            icon_fetched("probe", "https://fixture.invalid/favicon.ico", "doc-1"),
        );
        assert!(!tracker.favicon_fetch_expected(page));
        ingest(&mut tracker, vec![event("Page.loadEventFired", json!({}))]);
        assert!(tracker.document_loaded);

        // A later document of the origin: unknown until read; then the remembered probe is not
        // requested again, but a newly declared icon is, until it was fetched once.
        let two = "https://fixture.invalid/two";
        ingest(
            &mut tracker,
            vec![
                event("Page.frameStartedLoading", json!({"frameId": "main"})),
                navigated("main", two, "doc-2"),
            ],
        );
        assert_eq!(tracker.document_commits, 1);
        assert!(tracker.top_frame_loading);
        assert!(!tracker.document_loaded);
        assert!(!tracker.favicon_fetch_finished);
        assert!(tracker.favicon_fetch_expected(two));
        tracker.record_declared_icons("doc-2", Vec::new());
        assert!(!tracker.favicon_fetch_expected(two));
        tracker.record_declared_icons("doc-2", ["https://fixture.invalid/new.png#frag".to_owned()]);
        assert!(tracker.favicon_fetch_expected(two));
        ingest(
            &mut tracker,
            icon_fetched("new", "https://fixture.invalid/new.png", "doc-2"),
        );
        assert!(!tracker.favicon_fetch_expected(two));
        ingest(
            &mut tracker,
            vec![
                event("Page.loadEventFired", json!({})),
                event("Page.frameStoppedLoading", json!({"frameId": "main"})),
            ],
        );
        assert!(tracker.document_loaded);
        assert!(!tracker.top_frame_loading);

        // Another origin is expected; pages that are not http(s) never are; nor is a document
        // whose read saw only a non-http(s) icon (the read lists none, and Chrome sends no
        // `/favicon.ico` probe while an icon is declared).
        let other = "https://other.invalid/";
        ingest(&mut tracker, vec![navigated("main", other, "doc-3")]);
        tracker.record_declared_icons("doc-3", Vec::new());
        assert!(tracker.favicon_fetch_expected(other));
        assert!(!tracker.favicon_fetch_expected("data:text/html,hi"));
        assert!(!tracker.favicon_fetch_expected("about:blank"));
        tracker.non_http_icon_loader = Some("doc-3".to_owned());
        assert!(!tracker.favicon_fetch_expected(other));

        // A redirected probe is remembered under the URL Chrome asked for, not its target.
        let third = "https://third.invalid/";
        ingest(&mut tracker, vec![navigated("main", third, "doc-4")]);
        tracker.record_declared_icons("doc-4", Vec::new());
        let probe = |url: &str, redirect: Option<&str>| {
            let mut params = json!({
                "requestId": "redirected",
                "type": "Other",
                "loaderId": "doc-4",
                "initiator": {"type": "other"},
                "request": {"method": "GET", "url": url}
            });
            if let Some(from) = redirect {
                params["redirectResponse"] = json!({"url": from, "status": 301});
            }
            event("Network.requestWillBeSent", params)
        };
        ingest(
            &mut tracker,
            vec![
                probe("https://third.invalid/favicon.ico", None),
                probe(
                    "https://third.invalid/real.png",
                    Some("https://third.invalid/favicon.ico"),
                ),
                event(
                    "Network.loadingFinished",
                    json!({"requestId": "redirected"}),
                ),
            ],
        );
        assert!(!tracker.favicon_fetch_expected(third));

        // A cancelled icon request has no result: it neither ends the wait nor is remembered.
        let fourth = "https://fourth.invalid/";
        ingest(&mut tracker, vec![navigated("main", fourth, "doc-5")]);
        tracker.record_declared_icons("doc-5", Vec::new());
        let mut cancelled =
            icon_fetched("cancelled", "https://fourth.invalid/favicon.ico", "doc-5");
        cancelled[1] = event(
            "Network.loadingFailed",
            json!({"requestId": "cancelled", "type": "Other", "errorText": "net::ERR_ABORTED", "canceled": true}),
        );
        ingest(&mut tracker, cancelled);
        assert!(!tracker.favicon_fetch_finished);
        assert!(tracker.favicon_fetch_expected(fourth));

        // Loading events of a child frame do not count.
        ingest(
            &mut tracker,
            vec![event(
                "Page.frameStartedLoading",
                json!({"frameId": "child"}),
            )],
        );
        assert!(!tracker.top_frame_loading);
    }

    #[test]
    fn a_favicon_request_is_pending_only_while_in_flight_and_younger_than_the_cap() {
        let mut tracker = RequestMethodTracker {
            current_loader_id: Some("doc".to_owned()),
            ..RequestMethodTracker::default()
        };
        let now = Instant::now();
        let cap = FAVICON_FETCH_MAX_WAIT;
        assert!(!tracker.favicon_fetch_pending(now, cap), "nothing was sent");
        tracker.note_request_started(
            "icon",
            Some("GET"),
            Some("https://fixture.invalid/icon.png"),
            Some("Other"),
            Some("other"),
            Some("doc"),
        );
        assert!(tracker.favicon_fetch_pending(Instant::now(), cap));
        // A request that has been in flight for the whole cap is not waited for again.
        assert!(!tracker.favicon_fetch_pending(Instant::now() + cap, cap));
        tracker.note_request_done("icon", false);
        assert!(
            !tracker.favicon_fetch_pending(Instant::now(), cap),
            "it finished"
        );
        // A page's own request is not one of Chrome's favicon requests.
        tracker.note_request_started(
            "app",
            Some("GET"),
            Some("https://fixture.invalid/data.json"),
            Some("Fetch"),
            Some("script"),
            Some("doc"),
        );
        assert!(!tracker.favicon_fetch_pending(Instant::now(), cap));
    }

    #[test]
    fn a_document_with_both_a_data_icon_and_an_http_icon_still_expects_a_request() {
        let mut tracker = RequestMethodTracker {
            current_loader_id: Some("doc".to_owned()),
            ..RequestMethodTracker::default()
        };
        // The read lists the http(s) icon and reports that it also saw a `data:` one. Chrome may
        // still fetch the http(s) icon, so its request is expected until it was fetched.
        tracker.record_declared_icons("doc", ["https://fixture.invalid/icon.png".to_owned()]);
        tracker.non_http_icon_loader = Some("doc".to_owned());
        assert!(tracker.favicon_fetch_expected("https://fixture.invalid/"));
    }

    #[test]
    fn network_log_preserves_request_method_across_responses_redirects_and_failures() {
        let mut url = "about:blank".to_owned();
        let mut document_seq = 0;
        let mut console = Vec::new();
        let mut network = Vec::new();
        let mut in_flight = HashSet::new();
        let mut request_methods = RequestMethodTracker::default();

        let event = |method: &str, params: Value| CdpEvent {
            session_id: Some("session".to_owned()),
            method: method.to_owned(),
            params,
        };

        TabSessionRef {
            session_id: "session",
            url: &mut url,
            document_seq: &mut document_seq,
            console: &mut console,
            network: &mut network,
            in_flight: &mut in_flight,
            request_methods: &mut request_methods,
        }
        .ingest(vec![
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "form", "type": "Fetch", "request": {"method": "POST", "url": "https://fixture.invalid/form"}}),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "form", "type": "Fetch", "response": {"url": "https://fixture.invalid/form", "status": 201}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "form"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "patch", "type": "XHR", "request": {"method": "PATCH", "url": "https://fixture.invalid/item"}}),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "patch", "type": "XHR", "response": {"url": "https://fixture.invalid/item", "status": 200}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "patch"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "redir", "type": "Document", "request": {"method": "POST", "url": "https://fixture.invalid/submit"}}),
            ),
            event(
                "Network.requestWillBeSent",
                json!({
                    "requestId": "redir",
                    "type": "Document",
                    "request": {"method": "GET", "url": "https://fixture.invalid/done"},
                    "redirectResponse": {"url": "https://fixture.invalid/submit", "status": 303}
                }),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "redir", "type": "Document", "response": {"url": "https://fixture.invalid/done", "status": 200}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "redir"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "del", "type": "Fetch", "request": {"method": "DELETE", "url": "https://fixture.invalid/item"}}),
            ),
            event(
                "Network.loadingFailed",
                json!({"requestId": "del", "type": "Fetch", "errorText": "net::ERR_FAILED"}),
            ),
            event(
                "Network.responseReceived",
                json!({"type": "Document", "response": {"url": "https://fixture.invalid/unknown", "status": 200}}),
            ),
        ]);

        let summary: Vec<(&str, &str, u16)> = network
            .iter()
            .map(|e| (e.method.as_str(), e.url.as_str(), e.status))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("POST", "https://fixture.invalid/form", 201),
                ("PATCH", "https://fixture.invalid/item", 200),
                ("POST", "https://fixture.invalid/submit", 303),
                ("GET", "https://fixture.invalid/done", 200),
                ("DELETE", "failed:net::ERR_FAILED", 0),
                ("GET", "https://fixture.invalid/unknown", 200),
            ]
        );
        assert!(in_flight.is_empty());
        assert!(request_methods.methods.is_empty());
        assert!(request_methods.order.is_empty());
    }

    #[test]
    fn in_flight_post_preserves_method_across_fragment_navigation() {
        let (cdp, mut peer) = super::super::cdp::TestPeer::pair();
        let server = std::thread::spawn(move || {
            while let Some(req) = peer.command() {
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap();
                match method {
                    "Page.navigate" => {
                        // Same-document `#fragment` navigation omits `loaderId`.
                        peer.send(&json!({"id": id, "result": {}}));
                        // In-flight POST started before `navigate` finishes afterwards.
                        peer.send(&json!({
                            "method": "Network.responseReceived",
                            "sessionId": "session",
                            "params": {
                                "requestId": "inflight-save",
                                "type": "Fetch",
                                "response": {"url": "https://fixture.invalid/api/save", "status": 200}
                            }
                        }));
                        peer.send(&json!({
                            "method": "Network.loadingFinished",
                            "sessionId": "session",
                            "params": {"requestId": "inflight-save"}
                        }));
                    }
                    "Runtime.evaluate" => {
                        peer.send(&json!({
                            "id": id,
                            "result": {"result": {"value": "https://fixture.invalid/app#saved"}}
                        }));
                    }
                    "Browser.close" => {
                        peer.send(&json!({"id": id, "result": {}}));
                        break;
                    }
                    _ => peer.send(&json!({"id": id, "result": {}})),
                }
            }
        });

        let exe = std::env::current_exe().unwrap();
        let (process, _its_pipe) = ChromeProcessGuard::spawn(&exe, &["--list".to_owned()]).unwrap();
        let backend = HeadlessChromiumBackend::with_binary(None);
        // Construct `HeadlessTab` with its exact 10 fields (matching protocol test fixtures).
        let mut tab = HeadlessTab {
            process,
            cdp,
            session_id: "session".to_owned(),
            target_id: "target".to_owned(),
            url: "https://fixture.invalid/app".to_owned(),
            document_seq: 1,
            viewport: DEFAULT_VIEWPORT,
            console: Vec::new(),
            network: Vec::new(),
            in_flight: HashSet::new(),
            observer_installed: false,
            favicon_wait: FaviconWaitLimits::DEFAULT,
        };
        tab.ingest(vec![CdpEvent {
            session_id: Some("session".to_owned()),
            method: "Network.requestWillBeSent".to_owned(),
            params: json!({
                "requestId": "inflight-save",
                "type": "Fetch",
                "request": {"method": "POST", "url": "https://fixture.invalid/api/save"}
            }),
        }]);
        lock(&backend.state).tabs.insert("tab".to_owned(), tab);

        let doc = backend
            .navigate("tab", "https://fixture.invalid/app#saved")
            .unwrap();
        assert_eq!(doc.url, "https://fixture.invalid/app#saved");

        let log = backend.network("tab").unwrap();
        let summary: Vec<(&str, &str, u16)> = log
            .iter()
            .map(|e| (e.method.as_str(), e.url.as_str(), e.status))
            .collect();
        assert_eq!(
            summary,
            vec![("POST", "https://fixture.invalid/api/save", 200)]
        );
        backend
            .with_tab("tab", |t| {
                assert!(t.process.request_methods.methods.is_empty());
                assert!(t.process.request_methods.order.is_empty());
                Ok(())
            })
            .unwrap();

        backend.close_tab("tab");
        server.join().unwrap();
    }

    #[test]
    fn request_method_tracker_skips_stale_evictions_and_compacts_queue() {
        let mut tracker = RequestMethodTracker::default();
        tracker.record("ignored", "   ");
        assert_eq!(tracker.get("ignored"), None);

        // Fill tracker to exact capacity with `"live"` as the oldest entry at the front of `order`.
        tracker.record("live", "POST");
        for i in 0..(MAX_PENDING_REQUEST_METHODS - 1) {
            tracker.record(&format!("req-{i}"), "GET");
        }
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS);

        // Overwrite `"live"` at capacity: its old sequence stays at the front of `order` as a stale
        // entry while its new sequence sits at the back.
        tracker.record("live", "PUT");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS + 1);

        // Inserting one more distinct ID triggers eviction: the stale front entry for `"live"` must
        // be skipped so `"live"` survives and `"req-0"` (the true oldest live ID) is evicted.
        tracker.record("evictor", "DELETE");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.get("live"), Some("PUT"));
        assert_eq!(tracker.get("req-0"), None);
        assert_eq!(tracker.get("req-1"), Some("GET"));
        assert_eq!(tracker.get("evictor"), Some("DELETE"));

        // Churn `"live"` up to the compaction threshold (`MAX_PENDING_REQUEST_METHODS * 2`) and
        // then one step past it so queue compaction genuinely runs and strips all stale entries.
        let before_threshold = MAX_PENDING_REQUEST_METHODS * 2 - tracker.order.len();
        for i in 0..before_threshold {
            let method = if i % 2 == 0 { "PATCH" } else { "PUT" };
            tracker.record("live", method);
        }
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS * 2);

        tracker.record("live", "POST");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.get("live"), Some("POST"));
        assert_eq!(tracker.get("evictor"), Some("DELETE"));
        assert_eq!(tracker.remove("live").as_deref(), Some("POST"));
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS - 1);
    }

    #[test]
    fn sandbox_launch_failure_matcher_discriminates_sandbox_errors() {
        assert!(is_sandbox_launch_failure(
            "[0101/000000.000:FATAL:zygote_host_impl_linux.cc(127)] No usable sandbox!"
        ));
        assert!(is_sandbox_launch_failure(
            "Failed to move to new namespace: PID namespaces supported, Network namespace supported, but failed: errno = Operation not permitted"
        ));
        assert!(is_sandbox_launch_failure(
            "The SUID sandbox helper binary was found, but is not configured correctly."
        ));
        assert!(is_sandbox_launch_failure(
            "AppArmor denied user namespace creation"
        ));
        assert!(!is_sandbox_launch_failure(""));
        assert!(!is_sandbox_launch_failure(
            "ERROR:browser_main_loop.cc: segmentation fault"
        ));
        assert!(!is_sandbox_launch_failure("timed out waiting for DevTools"));
    }

    #[test]
    fn snapshot_js_clears_stale_node_ids_before_retagging_visible_elements() {
        let clear_pos = SNAPSHOT_JS
            .find("removeAttribute('data-tamma-node')")
            .expect("SNAPSHOT_JS must clear stale data-tamma-node ids");
        let assign_pos = SNAPSHOT_JS
            .find("setAttribute('data-tamma-node'")
            .expect("SNAPSHOT_JS must assign fresh data-tamma-node ids");
        assert!(
            clear_pos < assign_pos,
            "stale data-tamma-node attributes must be cleared before assigning new ids so hidden elements never collide with visible ones"
        );
        assert!(
            SNAPSHOT_JS.contains("document.querySelectorAll('[data-tamma-node]')"),
            "clearing pass must cover all previously tagged nodes, including hidden ones"
        );
    }
}

#[cfg(test)]
mod protocol_tests;

#[cfg(test)]
mod process_tests;
