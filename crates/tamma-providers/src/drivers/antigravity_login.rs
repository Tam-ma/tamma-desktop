//! Signing a separate Antigravity account in on `agy` 1.5.22 and later, with a pasted code.
//!
//! Tamma runs `agy acp --login --gemini-dir <account folder> --app-data-dir antigravity-acp`
//! with the account's own-sign-in-file environment ([`super::antigravity_layout`]), as if over
//! SSH (`SSH_CONNECTION`), so `agy` prints a Google link instead of waiting on a local browser.
//! `BROWSER` names Tamma's own program ([`BrowserHelper`]), which only reports a link `agy` tries
//! to open; it is checked before every sign-in.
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

/// The argument that makes Tamma's own program report a link instead of opening it.
pub const HELPER_FLAG: &str = "--agy-sign-in-link";

/// What the helper writes before the link, on standard error.
pub const LINK_MARKER: &str = "__TAMMA_AGY_SIGN_IN_LINK__";

/// The link the helper is checked with before each sign-in. It never resolves.
const PREFLIGHT_URL: &str = "https://example.invalid/tamma-agy-sign-in-check";

/// The longest link, code or output line Tamma looks at.
const MAX_LINK: usize = 16 * 1024;

/// How long the whole sign-in may take.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The sign-in a link belongs to: where it returns, and its one-time `state`.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingAuth {
    redirect_uri: String,
    state: String,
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
    if raw.len() > MAX_LINK || raw.chars().any(char::is_whitespace) {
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
    if state.is_empty() || state.len() > 512 || state.chars().any(char::is_whitespace) {
        return None;
    }
    Some(PendingAuth {
        redirect_uri: CODE_REDIRECT_URI.to_owned(),
        state: state.into_owned(),
    })
}

/// What may go to `agy` as the code: the code itself (`^[\w./~-]{1,2048}$`), or the address of
/// Antigravity's code page for this very sign-in (same `state`, one `code`). `None` otherwise,
/// including anything with a line break.
pub fn login_response(pending: &PendingAuth, response: &str) -> Option<String> {
    let value = response.trim();
    let plain = (1..=2048).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || ".~/-".contains(c));
    if plain {
        return Some(value.to_owned());
    }
    if value.len() > MAX_LINK || value.chars().any(char::is_whitespace) {
        return None;
    }
    let url = reqwest::Url::parse(value).ok()?;
    let base = format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.path()
    );
    let ok = base == pending.redirect_uri
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && single(&url, "state").is_some_and(|s| s == pending.state.as_str())
        && single(&url, "code").is_some_and(|c| !c.is_empty());
    ok.then(|| value.to_owned())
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

/// What Tamma's own program prints when `agy` asks it to open `url`: the line for standard
/// error, or `None` when these are not the helper's arguments (`<program> --agy-sign-in-link
/// <url>`).
pub fn helper_line(args: &[OsString]) -> Option<String> {
    match args {
        [_, flag, url] if flag == HELPER_FLAG => {
            let url = url.to_str()?;
            (url.len() <= MAX_LINK).then(|| format!("{LINK_MARKER}{}", serde_json::json!(url)))
        }
        _ => None,
    }
}

/// Tamma's own program, as the `BROWSER` `agy` uses during sign-in: it only reports the link.
#[derive(Debug, Clone)]
pub struct BrowserHelper {
    program: PathBuf,
}

impl BrowserHelper {
    /// `program` must answer [`HELPER_FLAG`] the way [`helper_line`] says.
    pub fn new(program: PathBuf) -> BrowserHelper {
        BrowserHelper { program }
    }

    /// The program running now (`tammad`).
    pub fn this_program() -> Option<BrowserHelper> {
        std::env::current_exe().ok().map(BrowserHelper::new)
    }

    /// The `BROWSER` value: the program, the flag and `%s`, quoted. `None` when the path cannot
    /// be quoted safely (a list separator, a quote, `%` or a line break in it).
    fn browser_value(&self) -> Option<String> {
        let path = self.program.to_str()?;
        let bad = if cfg!(windows) { ";\"%" } else { ":'%" };
        if path.chars().any(|c| bad.contains(c) || c.is_control()) {
            return None;
        }
        Some(if cfg!(windows) {
            format!("\"{path}\" {HELPER_FLAG} %s")
        } else {
            format!("'{path}' {HELPER_FLAG} %s")
        })
    }

    /// Runs the helper with a link that never resolves and checks it only reports it.
    fn preflight(&self, env: &std::collections::BTreeMap<String, String>) -> bool {
        let Ok(out) = crate::detect::run_probe_command(
            &self.program.to_string_lossy(),
            &[HELPER_FLAG.to_owned(), PREFLIGHT_URL.to_owned()],
            &env.clone().into_iter().collect::<Vec<_>>(),
            None,
            Duration::from_secs(10),
        ) else {
            return false;
        };
        out.success
            && !out.timed_out
            && out.stdout.is_empty()
            && out.stderr == format!("{LINK_MARKER}\"{PREFLIGHT_URL}\"\n")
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
    env.insert(
        antigravity_layout::DISABLE_AUTO_UPDATE_ENV.into(),
        "true".into(),
    );
    let ssh = std::env::var("SSH_CONNECTION")
        .ok()
        .filter(|v| !v.trim().is_empty() && !v.contains(['\n', '\r', '\0']))
        .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
    env.insert("SSH_CONNECTION".into(), ssh);
    env.insert("PYTHONUNBUFFERED".into(), "1".into());
    let browser = helper
        .and_then(BrowserHelper::browser_value)
        .filter(|_| helper.is_some_and(|h| h.preflight(&env)))
        .ok_or_else(|| {
            failed(
                ErrorKind::Unavailable,
                "Tamma couldn't prepare the sign-in page safely",
            )
        })?;
    env.insert("BROWSER".into(), browser);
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
    );
    cmd.env_clear()
        .envs(&env)
        .current_dir(&folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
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
                    inbox.expect(pending);
                    progress(LoginProgress {
                        verification_uri: Some(url),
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

    /// The program used as `BROWSER` in tests: a script that behaves like [`helper_line`].
    #[cfg(unix)]
    fn test_helper(dir: &std::path::Path) -> BrowserHelper {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("link-helper");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = \"{HELPER_FLAG}\" ] || exit 2\nprintf '%s\"%s\"\\n' '{LINK_MARKER}' \"$2\" >&2\n"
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
        for bad in [
            "",
            "two words",
            "code\nmore",
            "rm -rf /",
            "https://antigravity.google/oauth-callback?state=other&code=4/0Ab",
            "https://evil.example/oauth-callback?state=s-123&code=4/0Ab",
            "https://antigravity.google/oauth-callback?state=s-123",
            "https://antigravity.google/oauth-callback?state=s-123&code=a&code=b",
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
        assert_eq!(
            helper_line(&args(&["tammad", HELPER_FLAG, "https://x.example/a"])).as_deref(),
            Some(format!("{LINK_MARKER}\"https://x.example/a\"").as_str())
        );
        assert_eq!(helper_line(&args(&["tammad"])), None);
        assert_eq!(helper_line(&args(&["tammad", "run"])), None);
        assert_eq!(helper_line(&args(&["tammad", HELPER_FLAG, "a", "b"])), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_does_more_than_report_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        assert!(test_helper(dir.path()).preflight(&Default::default()));
        let noisy = dir.path().join("noisy");
        std::fs::write(&noisy, "#!/bin/sh\necho opened\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&noisy, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!BrowserHelper::new(noisy).preflight(&Default::default()));
        assert!(BrowserHelper::new(PathBuf::from("/a:b/tammad"))
            .browser_value()
            .is_none());
        assert_eq!(
            BrowserHelper::new(PathBuf::from("/opt/tamma/tammad"))
                .browser_value()
                .as_deref(),
            Some("'/opt/tamma/tammad' --agy-sign-in-link %s")
        );
    }
}
