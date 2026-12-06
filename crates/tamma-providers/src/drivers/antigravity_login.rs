//! Signing a separate Antigravity account in on `agy` 1.5.22 and later, with a pasted code.
//!
//! Tamma runs `agy acp --login --gemini-dir <account folder> --app-data-dir antigravity-acp`
//! with the account's own-sign-in-file environment ([`super::antigravity_layout`]), as if over
//! SSH (`SSH_CONNECTION`), so `agy` prints a Google link instead of waiting on a local browser.
//! `BROWSER` is the plain path of Tamma's own program ([`BrowserHelper`]): no shell, no
//! arguments, no `%s`. Run with the link as its one argument and [`HELPER_ENV`] set, it only
//! reports the link. It is checked before every sign-in.
//!
//! Tamma accepts only a Google sign-in link that sends the person back to Antigravity's own
//! code page ([`parse_authorization_url`]). Settings opens it and shows a code field. The code
//! the person pastes ([`login_response`]) goes to `agy`'s input, followed by a new line, and
//! nowhere else: never to events, progress, errors or logs. Nothing else `agy` prints is kept.
//! When `agy` finishes, the account's sign-in file must be in place
//! ([`super::antigravity_layout::sign_in_file_ok`]).

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tamma_core::spawn_retry::SpawnRetry as _;

use super::antigravity_layout;
use crate::driver::{DriverContext, ErrorKind, ProviderError, TurnControl};
use crate::setup::{LoginOutcome, LoginProgress};

/// What `agy` prints before the sign-in link.
// TODO(test sign-in): confirm how agy 1.5.22 prints the link (this line, or a bare link on the
// line after "Copy and paste the URL or click on the link below:"). Both are accepted.
pub const LINK_PREFIX: &str = "Open the following link to authenticate the ACP server: ";

/// How `agy` asks for the code. Only shown as a hint; Tamma never waits for this exact text.
// TODO(test sign-in): confirm the prompt text on agy 1.5.22.
pub const CODE_PROMPTS: &[&str] = &[
    "Or, paste the authorization code here and press Enter:",
    "Then paste the authorization code from the page:",
];

/// Where the Google page sends the person: Antigravity's page that shows the code.
pub const CODE_REDIRECT_URI: &str = "https://antigravity.google/oauth-callback";

/// The variable that makes Tamma's own program report a link instead of opening it, when it is
/// run with the link as its one argument (`<program> <url>`), the way a `BROWSER` is run.
pub const HELPER_ENV: &str = "TAMMA_AGY_SIGN_IN_LINK";

/// What the helper writes before the link, on standard error.
pub const LINK_MARKER: &str = "__TAMMA_AGY_SIGN_IN_LINK__";

/// The link the helper is checked with before each sign-in. It has the shape of a real sign-in
/// link (the helper reports nothing else), and is never opened: the helper only reports it.
const PREFLIGHT_URL: &str = "https://accounts.google.com/o/oauth2/auth?client_id=tamma-check\
    &response_type=code&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback\
    &state=tamma-check";

/// The longest link, code or output line Tamma looks at.
const MAX_LINK: usize = 16 * 1024;

/// How long the whole sign-in may take.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The sign-in a link belongs to: the link as Tamma parsed it, where it returns, and its
/// one-time `state`.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingAuth {
    link: String,
    redirect_uri: String,
    state: String,
}

impl PendingAuth {
    /// The link, normalized: what Settings opens. Never the raw text `agy` printed.
    pub fn link(&self) -> &str {
        &self.link
    }
}

/// Whether `text` has whitespace or a control character anywhere.
fn has_space_or_control(text: &str) -> bool {
    text.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The characters a pasted code may have: ASCII letters and digits, and `-_./~`.
fn code_chars(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./~".contains(c))
}

impl std::fmt::Debug for PendingAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingAuth(..)")
    }
}

fn single<'a>(url: &'a reqwest::Url, key: &str) -> Option<std::borrow::Cow<'a, str>> {
    let mut found = url.query_pairs().filter(|(k, _)| k == key).map(|(_, v)| v);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Accepts only Google's sign-in page, asking for a code that Antigravity's page shows:
/// `https://accounts.google.com/o/oauth2/auth`, `response_type=code`, one `state` and
/// `redirect_uri=https://antigravity.google/oauth-callback`. No user, password or fragment.
pub fn parse_authorization_url(raw: &str) -> Option<PendingAuth> {
    if raw.len() > MAX_LINK || has_space_or_control(raw) {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("accounts.google.com")
        || url.port().is_some()
        || url.path() != "/o/oauth2/auth"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if single(&url, "response_type")? != "code"
        || single(&url, "redirect_uri")? != CODE_REDIRECT_URI
    {
        return None;
    }
    let state = single(&url, "state")?;
    if state.is_empty() || state.len() > 512 || has_space_or_control(&state) {
        return None;
    }
    Some(PendingAuth {
        link: url.as_str().to_owned(),
        redirect_uri: CODE_REDIRECT_URI.to_owned(),
        state: state.into_owned(),
    })
}

/// What may go to `agy` as the code: the code itself (ASCII letters and digits and `-_./~`, at
/// most 2048), or the address of Antigravity's code page for this very sign-in (same `state`,
/// one such `code`, no fragment), normalized. `None` otherwise, including anything with a line
/// break or another control character.
pub fn login_response(pending: &PendingAuth, response: &str) -> Option<String> {
    let value = response.trim();
    if value.is_empty() || value.len() > MAX_LINK || has_space_or_control(value) {
        return None;
    }
    if value.len() <= 2048 && code_chars(value) {
        return Some(value.to_owned());
    }
    let url = reqwest::Url::parse(value).ok()?;
    let ok = url.scheme() == "https"
        && url.host_str() == Some("antigravity.google")
        && url.port().is_none()
        && format!("https://antigravity.google{}", url.path()) == pending.redirect_uri
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && single(&url, "state").is_some_and(|s| s == pending.state.as_str())
        && single(&url, "code").is_some_and(|c| (1..=2048).contains(&c.len()) && code_chars(&c));
    ok.then(|| url.as_str().to_owned())
}

#[derive(Default)]
struct InboxState {
    pending: Option<PendingAuth>,
    code: Option<String>,
}

/// Where a pasted code waits for the sign-in that asked for it. It is never printed.
#[derive(Clone, Default)]
pub struct CodeInbox(Arc<Mutex<InboxState>>);

impl std::fmt::Debug for CodeInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodeInbox(..)")
    }
}

/// Why a pasted code was not taken. The code itself is never part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeRefused {
    /// The sign-in is not waiting for a code.
    NotWaiting,
    /// It is not a code, or not the code page of this sign-in.
    NotACode,
}

impl CodeInbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, InboxState> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn expect(&self, pending: PendingAuth) {
        let mut g = self.lock();
        g.pending = Some(pending);
        g.code = None;
    }

    /// Whether the sign-in is waiting for a code.
    pub fn awaiting(&self) -> bool {
        let g = self.lock();
        g.pending.is_some() && g.code.is_none()
    }

    /// Takes a pasted code for the waiting sign-in, once.
    pub fn submit(&self, raw: &str) -> Result<(), CodeRefused> {
        let mut g = self.lock();
        let pending = g.pending.as_ref().ok_or(CodeRefused::NotWaiting)?;
        if g.code.is_some() {
            return Err(CodeRefused::NotWaiting);
        }
        let code = login_response(pending, raw).ok_or(CodeRefused::NotACode)?;
        g.code = Some(code);
        Ok(())
    }

    fn take(&self) -> Option<String> {
        let mut g = self.lock();
        let code = g.code.take()?;
        g.pending = None;
        Some(code)
    }

    fn close(&self) {
        let mut g = self.lock();
        g.pending = None;
        if let Some(code) = g.code.take() {
            wipe(code);
        }
    }
}

/// Overwrites a code's bytes before it is freed.
fn wipe(code: String) {
    let mut bytes = code.into_bytes();
    bytes.iter_mut().for_each(|b| *b = 0);
    std::hint::black_box(&bytes);
}

/// What Tamma's own program does when [`HELPER_ENV`] is set, whatever its value: it is the
/// `BROWSER` `agy` runs during sign-in, and never anything else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperRun {
    /// [`HELPER_ENV`] isn't set: start normally.
    NotHelper,
    /// Print this line on standard error and exit successfully.
    Report(String),
    /// Not a run Tamma asked for: print nothing and exit with a usage error. Never start.
    Refuse,
}

/// How Tamma's own program runs, given its arguments and [`HELPER_ENV`] (`flag`). With the
/// variable set (any value), the only run that reports is `<program> <url>`, `<url>` being a
/// sign-in link [`parse_authorization_url`] accepts; it reports that link, normalized. Every
/// other run is refused, so `BROWSER` can never start, stop or reach the rest of the program.
pub fn helper_run(args: &[OsString], flag: Option<&std::ffi::OsStr>) -> HelperRun {
    if flag.is_none() {
        return HelperRun::NotHelper;
    }
    let pending = match args {
        [_, url] => url.to_str().and_then(parse_authorization_url),
        _ => None,
    };
    match pending {
        Some(pending) => HelperRun::Report(format!(
            "{LINK_MARKER}{}",
            serde_json::json!(pending.link())
        )),
        None => HelperRun::Refuse,
    }
}

/// Tamma's own program, as the `BROWSER` `agy` uses during sign-in: it only reports the link.
#[derive(Debug, Clone)]
pub struct BrowserHelper {
    program: PathBuf,
}

impl BrowserHelper {
    /// `program` must answer the way [`helper_run`] says.
    pub fn new(program: PathBuf) -> BrowserHelper {
        BrowserHelper { program }
    }

    /// The program running now (`tammad`).
    pub fn this_program() -> Option<BrowserHelper> {
        std::env::current_exe().ok().map(BrowserHelper::new)
    }

    /// The `BROWSER` value: a plain path to this program, which `agy` runs with the link as its
    /// argument ([`pick_browser_path`]). On Windows, a path with a space (`C:\Program Files`)
    /// becomes its 8.3 short form, or a copy in a folder without one.
    fn browser_value(&self) -> Option<String> {
        let long = self.program.to_str()?;
        #[cfg(windows)]
        {
            // `current_exe` may give the `\\?\` form; the drive form names the same file.
            let long = long
                .strip_prefix(r"\\?\")
                .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
                .unwrap_or(long);
            pick_browser_path(
                long,
                short_path(std::path::Path::new(long)).as_deref(),
                || windows_copy(std::path::Path::new(long)),
                true,
            )
        }
        #[cfg(not(windows))]
        pick_browser_path(long, None, || None, false)
    }

    /// Runs the helper the way `agy` would, with a link that never resolves, and checks it
    /// only reports it.
    fn preflight(
        &self,
        browser: &str,
        env: &std::collections::BTreeMap<String, String>,
        agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
    ) -> bool {
        let Ok(out) = crate::detect::run_probe_command(
            browser,
            &[PREFLIGHT_URL.to_owned()],
            &env.clone().into_iter().collect::<Vec<_>>(),
            None,
            Duration::from_secs(10),
            agent_pids,
        ) else {
            return false;
        };
        out.success
            && !out.timed_out
            && out.stdout.is_empty()
            && out.stderr == format!("{LINK_MARKER}{}\n", serde_json::json!(PREFLIGHT_URL))
    }
}

/// Whether `path` may be the `BROWSER` value: an absolute path that every way of reading
/// `BROWSER` (one program, a list, a command split on spaces) reads as this one program. Letters,
/// digits, `-_.+@~` and the path separator only (`\\` and a drive on Windows); never a space, a
/// quote, `%`, `$`, a list separator or a control character. Letters outside ASCII are kept.
pub fn browser_path_ok(path: &str, windows: bool) -> bool {
    let rest = if windows {
        match path.as_bytes() {
            [d, b':', b'\\', ..] if d.is_ascii_alphabetic() => &path[2..],
            _ => return false,
        }
    } else {
        match path.strip_prefix('/') {
            Some(_) => path,
            None => return false,
        }
    };
    let safe = |c: char| {
        c.is_ascii_alphanumeric()
            || "-_.+@~".contains(c)
            || c == if windows { '\\' } else { '/' }
            || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
    };
    rest.len() > 1 && rest.chars().all(safe)
}

/// The `BROWSER` value for a program at `long`: that path when [`browser_path_ok`]; else its
/// 8.3 short form (`short`, Windows; the same as `long` when short names are off); else the path
/// of a copy in a folder Tamma owns (`copied`, asked only then). `None` when none of them is.
pub fn pick_browser_path(
    long: &str,
    short: Option<&str>,
    copied: impl FnOnce() -> Option<String>,
    windows: bool,
) -> Option<String> {
    if browser_path_ok(long, windows) {
        return Some(long.to_owned());
    }
    if let Some(short) = short.filter(|s| browser_path_ok(s, windows)) {
        return Some(short.to_owned());
    }
    copied().filter(|c| browser_path_ok(c, windows))
}

/// Finds a path's 8.3 short form. Registered by the program at start on Windows
/// ([`set_short_path_lookup`]); this crate never calls Win32 itself.
pub type ShortPathLookup = fn(&std::path::Path) -> Option<PathBuf>;

static SHORT_PATH: std::sync::OnceLock<ShortPathLookup> = std::sync::OnceLock::new();

/// Registers how to find a path's 8.3 short form (Windows).
pub fn set_short_path_lookup(lookup: ShortPathLookup) {
    let _ = SHORT_PATH.set(lookup);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn short_path(path: &std::path::Path) -> Option<String> {
    let short = SHORT_PATH.get()?(path)?;
    short.into_os_string().into_string().ok()
}

/// Whether `a` and `b` hold the same bytes.
#[cfg_attr(not(windows), allow(dead_code))]
fn same_bytes(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(fa), Ok(fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    if !matches!((fa.metadata(), fb.metadata()), (Ok(ma), Ok(mb)) if ma.len() == mb.len()) {
        return false;
    }
    let (mut ra, mut rb) = (BufReader::new(fa), BufReader::new(fb));
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let Ok(n) = ra.read(&mut ba) else {
            return false;
        };
        if n == 0 {
            // Same length, and every byte so far matched.
            return true;
        }
        if rb.read_exact(&mut bb[..n]).is_err() || ba[..n] != bb[..n] {
            return false;
        }
    }
}

/// A real folder (not a link, junction or other reparse point) at `path` directly inside
/// `parent` (canonical), made when missing. Its canonical path.
#[cfg(windows)]
fn owned_dir(parent: &std::path::Path, name: &str) -> Option<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let path = parent.join(name);
    let real_dir = |p: &std::path::Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| {
            m.is_dir()
                && !m.file_type().is_symlink()
                && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        })
    };
    if !real_dir(&path) {
        if std::fs::symlink_metadata(&path).is_ok() {
            return None;
        }
        let _ = std::fs::create_dir(&path);
        if !real_dir(&path) {
            return None;
        }
    }
    let real = path.canonicalize().ok()?;
    (real.parent() == Some(parent)).then_some(real)
}

/// The helper's copy in `%LOCALAPPDATA%\Tamma\bin`, for a program in a folder with a space.
/// Both folders must be real folders inside `%LOCALAPPDATA%`. The copy is used only while its
/// bytes match the program; otherwise a new copy is made under a name of its own and moved
/// over it, so two sign-ins at once each end with a whole, matching copy. Its 8.3 short form
/// when that folder has a space too.
#[cfg(windows)]
fn windows_copy(program: &std::path::Path) -> Option<String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?
        .canonicalize()
        .ok()?;
    let dir = owned_dir(&owned_dir(&base, "Tamma")?, "bin")?;
    let dest = dir.join("tamma-agy-sign-in-link.exe");
    let usable = |dest: &std::path::Path| {
        std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_file()) && same_bytes(program, dest)
    };
    if !usable(&dest) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = dir.join(format!(
            ".tamma-agy-sign-in-link-{}-{nanos}.tmp",
            std::process::id()
        ));
        let staged = std::fs::copy(program, &tmp).is_ok() && same_bytes(program, &tmp);
        // Replaces `dest` in one step; it is never deleted first.
        let moved = staged && std::fs::rename(&tmp, &dest).is_ok();
        if !moved {
            let _ = std::fs::remove_file(&tmp);
            // Another sign-in may have put a matching copy in place meanwhile.
            if !usable(&dest) {
                return None;
            }
        }
    }
    // Strip the `\\?\` form `canonicalize` gives; the drive form names the same file.
    let path = dest.to_str()?;
    let path = path.strip_prefix(r"\\?\").unwrap_or(path).to_owned();
    if browser_path_ok(&path, true) {
        Some(path)
    } else {
        short_path(std::path::Path::new(&path))
    }
}

/// The sign-in link in one line of `agy`'s output, if it has one.
fn link_in(line: &str) -> Option<String> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.len() > MAX_LINK + LINK_PREFIX.len() {
        return None;
    }
    if let Some(rest) = line.strip_prefix(LINK_PREFIX) {
        return Some(rest.trim().to_owned());
    }
    if let Some(rest) = line.strip_prefix(LINK_MARKER) {
        return serde_json::from_str::<String>(rest).ok();
    }
    let bare = line.trim();
    bare.starts_with("https://accounts.google.com/")
        .then(|| bare.to_owned())
}

fn read_lines(r: impl Read + Send + 'static, tx: mpsc::Sender<String>) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader
                .by_ref()
                .take(MAX_LINK as u64 * 2)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                        let _ = std::io::copy(&mut reader, &mut std::io::sink());
                        break;
                    }
                }
            }
        }
    });
}

fn failed(kind: ErrorKind, message: &str) -> ProviderError {
    ProviderError::new(kind, message)
}

/// Runs the sign-in for a separate account on `agy` 1.5.22+. Blocking: the hub runs it on a
/// worker thread. Progress carries the link and whether a code is awaited, never the code.
pub fn run(
    ctx: &DriverContext,
    cancel: &TurnControl,
    inbox: &CodeInbox,
    helper: Option<&BrowserHelper>,
    timeout: Duration,
    progress: &dyn Fn(LoginProgress),
) -> Result<LoginOutcome, ProviderError> {
    let result = sign_in(ctx, cancel, inbox, helper, timeout, progress);
    inbox.close();
    result
}

fn sign_in(
    ctx: &DriverContext,
    cancel: &TurnControl,
    inbox: &CodeInbox,
    helper: Option<&BrowserHelper>,
    timeout: Duration,
    progress: &dyn Fn(LoginProgress),
) -> Result<LoginOutcome, ProviderError> {
    let program = antigravity_layout::program(ctx);
    if !antigravity_layout::needs_file_sign_in(ctx, &program)
        || antigravity_layout::launch_args(ctx, &program).is_none()
    {
        return Err(ProviderError::unsupported(
            "this account doesn't sign in with a code",
        ));
    }
    let folder = antigravity_layout::own_folder(ctx).ok_or_else(|| {
        failed(
            ErrorKind::Unavailable,
            "this account's Antigravity folder is unknown",
        )
    })?;
    let mut env = super::acp::antigravity_launch_env(ctx)?;
    antigravity_layout::own_sign_in_env(&mut env, &folder);
    antigravity_layout::agy_env(&mut env);
    let ssh = std::env::var("SSH_CONNECTION")
        .ok()
        .filter(|v| !v.trim().is_empty() && !v.contains(['\n', '\r', '\0']))
        .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
    antigravity_layout::set_env(&mut env, "SSH_CONNECTION", &ssh);
    antigravity_layout::set_env(&mut env, "PYTHONUNBUFFERED", "1");
    antigravity_layout::set_env(&mut env, HELPER_ENV, "1");
    let browser = helper
        .and_then(|h| {
            h.browser_value()
                .filter(|browser| h.preflight(browser, &env, &ctx.agent_pids))
        })
        .ok_or_else(|| {
            failed(
                ErrorKind::Unavailable,
                "Tamma couldn't prepare the sign-in page safely",
            )
        })?;
    antigravity_layout::set_env(&mut env, "BROWSER", &browser);
    std::fs::create_dir_all(folder.join(antigravity_layout::TAMMA_APP_DATA_DIR)).map_err(|e| {
        failed(
            ErrorKind::Unavailable,
            &format!("cannot prepare the Antigravity folder: {}", e.kind()),
        )
    })?;

    let env_vec: Vec<(String, String)> = env.clone().into_iter().collect();
    let mut cmd = crate::detect::build_command_no_window(
        &program,
        &antigravity_layout::login_args(&folder),
        &env_vec,
    )
    .map_err(|e| {
        failed(
            ErrorKind::Unavailable,
            &format!("could not start agy: {}", e.kind()),
        )
    })?;
    cmd.env_clear()
        .envs(&env)
        .current_dir(&folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn_retrying().map_err(|e| {
        failed(
            ErrorKind::Unavailable,
            &format!("could not start agy: {}", e.kind()),
        )
    })?;
    let mut stdin = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        read_lines(out, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        read_lines(err, tx);
    }
    let stop = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let deadline = Instant::now() + timeout;
    let mut linked = false;
    let mut sent = false;
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            if linked {
                continue;
            }
            if let Some(url) = link_in(&line) {
                if let Some(pending) = parse_authorization_url(&url) {
                    linked = true;
                    let link = pending.link().to_owned();
                    inbox.expect(pending);
                    progress(LoginProgress {
                        verification_uri: Some(link),
                        awaiting_code: Some(true),
                        message: Some(
                            "Sign in on the Google page, then paste the code it shows".into(),
                        ),
                        ..LoginProgress::default()
                    });
                }
            }
        }
        if let Some(code) = inbox.take() {
            let written = stdin.as_mut().is_some_and(|w| {
                w.write_all(code.as_bytes())
                    .and_then(|()| w.write_all(b"\n"))
                    .and_then(|()| w.flush())
                    .is_ok()
            });
            wipe(code);
            stdin = None;
            sent = true;
            progress(LoginProgress {
                awaiting_code: Some(false),
                message: Some("Checking the code".into()),
                ..LoginProgress::default()
            });
            if !written {
                stop(&mut child);
                return Err(failed(
                    ErrorKind::AuthExpired,
                    "agy stopped before it took the code; sign in again",
                ));
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                stop(&mut child);
                return Err(failed(
                    ErrorKind::Unavailable,
                    &format!("could not follow the sign-in: {}", e.kind()),
                ));
            }
        }
        if cancel.is_cancelled() {
            stop(&mut child);
            return Err(failed(ErrorKind::Cancelled, "sign-in cancelled"));
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(failed(
                ErrorKind::Unavailable,
                "the sign-in did not finish in time",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if !linked {
        return Err(failed(
            ErrorKind::Unavailable,
            "agy didn't give a Google sign-in link Tamma accepts",
        ));
    }
    if !sent || !status.success() {
        return Err(failed(
            ErrorKind::AuthExpired,
            "the sign-in didn't finish; sign in again and paste the new code",
        ));
    }
    if !antigravity_layout::sign_in_file_ok(&folder) {
        return Err(failed(
            ErrorKind::AuthExpired,
            "agy finished, but this account's own sign-in file isn't there",
        ));
    }
    Ok(LoginOutcome {
        verified: true,
        detail: "signed in with this account's own sign-in".into(),
        models: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program used as `BROWSER` in tests: a script that behaves like [`helper_run`].
    #[cfg(unix)]
    fn test_helper(dir: &std::path::Path) -> BrowserHelper {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("link-helper");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"${HELPER_ENV}\" = 1 ] && [ $# = 1 ] || exit 2\nprintf '%s\"%s\"\\n' '{LINK_MARKER}' \"$1\" >&2\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        BrowserHelper::new(path)
    }

    const LINK: &str = "https://accounts.google.com/o/oauth2/auth?client_id=app&response_type=code\
        &redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=s-123&scope=openid";

    #[test]
    fn only_google_links_back_to_the_code_page_are_taken() {
        let pending = parse_authorization_url(LINK).expect("the link agy prints");
        assert_eq!(pending.state, "s-123");
        // What Settings opens is the parsed link, never the raw text.
        assert_eq!(pending.link(), reqwest::Url::parse(LINK).unwrap().as_str());
        let odd = LINK.replace("accounts.google.com", "ACCOUNTS.google.com");
        assert_eq!(
            parse_authorization_url(&odd).unwrap().link(),
            pending.link()
        );
        for bad in [
            // Another host, path, scheme or port.
            LINK.replace("accounts.google.com", "accounts.google.com.evil.example"),
            LINK.replace("/o/oauth2/auth", "/o/oauth2/v2/auth"),
            LINK.replace("https://", "http://"),
            LINK.replace("accounts.google.com/", "accounts.google.com:8443/"),
            // Back to somewhere else, or no code.
            LINK.replace("antigravity.google%2Foauth-callback", "evil.example%2Fcb"),
            LINK.replace("response_type=code", "response_type=token"),
            // No state, two states, or a user name.
            LINK.replace("&state=s-123", ""),
            format!("{LINK}&state=again"),
            LINK.replace("https://", "https://me@"),
            format!("{LINK}#x"),
            format!("{LINK} trailing"),
            format!("{LINK}\u{7}"),
            LINK.replace("s-123", "s-1%0A23"),
        ] {
            assert!(parse_authorization_url(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_code_or_this_sign_in_s_code_page_is_taken() {
        let pending = parse_authorization_url(LINK).unwrap();
        assert_eq!(
            login_response(&pending, "  4/0Ab-x_y.z~1  ").as_deref(),
            Some("4/0Ab-x_y.z~1")
        );
        let page = "https://antigravity.google/oauth-callback?state=s-123&code=4/0Ab";
        assert_eq!(login_response(&pending, page).as_deref(), Some(page));
        // Sent normalized.
        assert_eq!(
            login_response(
                &pending,
                "https://ANTIGRAVITY.google/oauth-callback?state=s-123&code=4/0Ab"
            )
            .as_deref(),
            Some(page)
        );
        for bad in [
            "",
            "two words",
            "code\nmore",
            "code\u{7}",
            "rm -rf /",
            "c\u{f3}digo",
            "4/0Ab$(x)",
            "https://antigravity.google/oauth-callback?state=other&code=4/0Ab",
            "https://evil.example/oauth-callback?state=s-123&code=4/0Ab",
            "https://antigravity.google/oauth-callback?state=s-123",
            "https://antigravity.google/oauth-callback?state=s-123&code=a&code=b",
            "https://antigravity.google/oauth-callback?state=s-123&code=4/0Ab#more",
            "https://antigravity.google/oauth-callback?state=s-123&code=4%0A0Ab",
            "http://antigravity.google/oauth-callback?state=s-123&code=4/0Ab",
        ] {
            assert!(login_response(&pending, bad).is_none(), "{bad:?}");
        }
        assert!(login_response(&pending, &"a".repeat(2049)).is_none());
    }

    #[test]
    fn the_inbox_takes_one_code_for_a_waiting_sign_in_and_never_shows_it() {
        let inbox = CodeInbox::default();
        assert_eq!(inbox.submit("4/abc"), Err(CodeRefused::NotWaiting));
        inbox.expect(parse_authorization_url(LINK).unwrap());
        assert!(inbox.awaiting());
        assert_eq!(inbox.submit("not a code!"), Err(CodeRefused::NotACode));
        assert_eq!(inbox.submit("4/secret-canary"), Ok(()));
        assert!(!inbox.awaiting());
        assert_eq!(inbox.submit("4/again"), Err(CodeRefused::NotWaiting));
        assert!(!format!("{inbox:?}").contains("canary"));
        assert_eq!(inbox.take().as_deref(), Some("4/secret-canary"));
        assert_eq!(inbox.take(), None);
    }

    #[test]
    fn the_link_is_found_however_agy_prints_it() {
        assert_eq!(
            link_in(&format!("{LINK_PREFIX}{LINK}\n")).as_deref(),
            Some(LINK)
        );
        assert_eq!(link_in(&format!("  {LINK}\r\n")).as_deref(), Some(LINK));
        assert_eq!(
            link_in(&format!("{LINK_MARKER}{}\n", serde_json::json!(LINK))).as_deref(),
            Some(LINK)
        );
        assert_eq!(link_in(CODE_PROMPTS[0]), None);
        assert_eq!(link_in("see https://accounts.google.com/x"), None);
    }

    #[test]
    fn the_helper_reports_a_link_and_nothing_else() {
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        let on = Some(std::ffi::OsStr::new("1"));
        let report = format!("{LINK_MARKER}{}", serde_json::json!(LINK));
        assert_eq!(
            helper_run(&args(&["tammad", LINK]), on),
            HelperRun::Report(report.clone())
        );
        // Any value of the variable means the helper: never the rest of the program.
        assert_eq!(
            helper_run(&args(&["tammad", LINK]), Some("0".as_ref())),
            HelperRun::Report(report)
        );
        for bad in [
            &["tammad"][..],
            &["tammad", "stop", "--home", "x"],
            &["tammad", "status"],
            &["tammad", "run"],
            &["tammad", "--new-tab", LINK],
            &["tammad", "http://accounts.google.com/o/oauth2/auth?x=1"],
            &["tammad", "https://example.com/"],
            &["tammad", "file:///etc/passwd"],
            &["tammad", LINK, "extra"],
        ] {
            assert_eq!(helper_run(&args(bad), on), HelperRun::Refuse, "{bad:?}");
            assert_eq!(helper_run(&args(bad), Some("".as_ref())), HelperRun::Refuse);
        }
        // Without the variable, the program starts normally.
        assert_eq!(
            helper_run(&args(&["tammad", LINK]), None),
            HelperRun::NotHelper
        );
        assert_eq!(helper_run(&args(&["tammad"]), None), HelperRun::NotHelper);
        // The check link is one the helper reports, as it is.
        assert_eq!(
            parse_authorization_url(PREFLIGHT_URL)
                .map(|p| p.link().to_owned())
                .as_deref(),
            Some(PREFLIGHT_URL)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_does_more_than_report_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let env: std::collections::BTreeMap<String, String> =
            [(HELPER_ENV.to_owned(), "1".to_owned())].into();
        let helper = test_helper(dir.path());
        let browser = helper.browser_value().unwrap();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        assert!(helper.preflight(&browser, &env, &pids));
        let noisy = dir.path().join("noisy");
        std::fs::write(&noisy, "#!/bin/sh\necho opened\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&noisy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let noisy = BrowserHelper::new(noisy);
        assert!(!noisy.preflight(&noisy.browser_value().unwrap(), &env, &pids));
    }

    #[test]
    fn a_copy_counts_only_with_the_same_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("c"),
        );
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &big).unwrap();
        std::fs::write(&b, &big).unwrap();
        let mut other = big.clone();
        other[150_000] ^= 1;
        std::fs::write(&c, &other).unwrap();
        assert!(same_bytes(&a, &b));
        // Same size and time, different bytes.
        assert!(!same_bytes(&a, &c));
        assert!(!same_bytes(&a, &dir.path().join("missing")));
        std::fs::write(&c, &big[..10]).unwrap();
        assert!(!same_bytes(&a, &c));
    }

    /// The same rules on every platform: checked here for both.
    #[test]
    fn browser_is_a_plain_path_or_nothing() {
        assert_eq!(
            BrowserHelper::this_program().unwrap().program,
            std::env::current_exe().unwrap()
        );
        assert!(browser_path_ok("/opt/tamma/tammad", false));
        assert!(browser_path_ok(
            "/Applications/Tamma.app/Contents/MacOS/tammad",
            false
        ));
        assert!(browser_path_ok(r"C:\Tamma\tammad.exe", true));
        assert!(browser_path_ok(r"C:\PROGRA~1\Tamma\tammad.exe", true));
        assert!(browser_path_ok("D:\\Apps\\T\u{e4}mma\\tammad.exe", true));
        for bad in [
            "/a:b/tammad",
            "/My Apps/tammad",
            "/a'b/tammad",
            "/a\"b/tammad",
            "/a%s/tammad",
            "/a$HOME/tammad",
            "/a`x`/tammad",
            "/a;b/tammad",
            "/a\nb/tammad",
            "/a\tb/tammad",
            "relative/tammad",
            r"C:\Tamma\tammad.exe",
            "/",
        ] {
            assert!(!browser_path_ok(bad, false), "{bad:?}");
        }
        for bad in [
            r"C:\Program Files\Tamma\tammad.exe",
            r"C:\a;b\tammad.exe",
            r"C:\%x%\tammad.exe",
            r"C:\a$b\tammad.exe",
            r"C:\a'b\tammad.exe",
            "C:\\a\u{a0}b\\tammad.exe",
            r"\\server\share\tammad.exe",
            r"\\?\C:\Tamma\tammad.exe",
            r"Tamma\tammad.exe",
            "C:/Tamma/tammad.exe",
            "/opt/tamma/tammad",
        ] {
            assert!(!browser_path_ok(bad, true), "{bad:?}");
        }
    }

    /// Which path `BROWSER` gets: the program's own, else its short form, else a copy, and the
    /// copy is made only when needed.
    #[test]
    fn injected_short_path_is_used_for_its_matching_program() {
        let name = std::path::Path::new("fixture program");
        set_short_path_lookup(|p| {
            (p == std::path::Path::new("fixture program")).then(|| PathBuf::from("fixture-short"))
        });
        assert_eq!(short_path(name).as_deref(), Some("fixture-short"));
        assert!(short_path(std::path::Path::new("fixture-other")).is_none());
    }

    #[test]
    fn the_browser_path_is_picked_in_order() {
        let never = || -> Option<String> { panic!("no copy is needed") };
        assert_eq!(
            pick_browser_path("/opt/tamma/tammad", None, never, false).as_deref(),
            Some("/opt/tamma/tammad")
        );
        assert_eq!(
            pick_browser_path("/My Apps/tammad", None, || None, false),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_uses_the_short_path_then_a_copy() {
        let long = r"C:\Program Files\Tamma\tammad.exe";
        let never = || -> Option<String> { panic!("no copy is needed") };
        // A path without a space is used as it is.
        assert_eq!(
            pick_browser_path(r"C:\Tamma\tammad.exe", None, never, true).as_deref(),
            Some(r"C:\Tamma\tammad.exe")
        );
        // The short form, when the volume has short names.
        assert_eq!(
            pick_browser_path(long, Some(r"C:\PROGRA~1\Tamma\tammad.exe"), never, true).as_deref(),
            Some(r"C:\PROGRA~1\Tamma\tammad.exe")
        );
        // Short names off: the lookup gives the long path back, and the copy is used.
        let copy = r"C:\Users\me\AppData\Local\Tamma\bin\tamma-agy-sign-in-link.exe";
        assert_eq!(
            pick_browser_path(long, Some(long), || Some(copy.to_owned()), true).as_deref(),
            Some(copy)
        );
        assert_eq!(
            pick_browser_path(long, None, || Some(copy.to_owned()), true).as_deref(),
            Some(copy)
        );
        // Refused only when every way fails, or the copy has a space too.
        assert_eq!(pick_browser_path(long, Some(long), || None, true), None);
        assert_eq!(
            pick_browser_path(long, None, || Some(r"C:\Users\A B\x.exe".to_owned()), true),
            None
        );
    }
}
