//! Sign-ins that already exist on this computer, so a new account can use one instead of
//! signing in again.
//!
//! Detection only looks; it never reads a secret and never writes:
//!
//! * **Claude.** The normal folder is signed in when the Keychain item `Claude Code-credentials`
//!   exists (macOS) or `~/.claude/.credentials.json` does. Another folder `D` is signed in when
//!   `Claude Code-credentials-<first 8 hex of sha256(D)>` exists, Claude's own name for the item
//!   it saves when `CLAUDE_CONFIG_DIR` is exactly `D`, or `D/.credentials.json` does. Only the
//!   item's existence is checked (`security find-generic-password` without `-w`). The email is
//!   `oauthAccount.emailAddress` in `.claude.json`; every other field is skipped unread.
//! * **Codex.** A folder holding `auth.json`. The file is never opened (it holds tokens), so no
//!   email is shown.
//! * **Kimi Code.** `credentials/` in its folder is not empty. Nothing in it is opened.
//! * **GLM.** `glm-acp-agent/credentials.json` exists in the config folder ("a saved key").
//!
//! Folders are `~/.claude-*` style folders directly in the home folder, and the tool's folder
//! variable Tamma Desktop was started with. A symbolic link, or a folder outside the home
//! folder, is never followed. At most [`MAX_FOLDERS`] folders per tool are looked at.
//!
//! The result goes only to the Settings window that asked. It is never saved, put in an event
//! or logged; `Debug` leaves out the email.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::registry::AccountHome;

/// Most folders looked at for one tool.
pub const MAX_FOLDERS: usize = 32;
/// Largest `.claude.json` read for the email.
const MAX_CLAUDE_JSON: u64 = 64 * 1024 * 1024;

/// Longest one detection may spend asking the keychain, all lookups together.
pub const KEYCHAIN_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
/// Longest one lookup may take.
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// What one keychain lookup found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    Found,
    Missing,
    /// No answer in time: the keychain isn't asked again in this detection.
    TimedOut,
}

/// Checks that a saved sign-in exists in the system keychain, never reading it.
pub trait KeychainItems: Send + Sync + std::fmt::Debug {
    /// Whether a password item with this service name exists, answered by `deadline`. Never
    /// reads its value.
    fn exists(&self, service: &str, deadline: std::time::Instant) -> Lookup;
}

/// One detection's keychain lookups, under one time budget: after a lookup times out, or the
/// budget runs out, nothing more is asked and every other item counts as missing.
struct Budgeted<'a> {
    keychain: &'a dyn KeychainItems,
    deadline: std::time::Instant,
    stopped: std::cell::Cell<bool>,
}

impl Budgeted<'_> {
    fn exists(&self, service: &str) -> bool {
        let now = std::time::Instant::now();
        if self.stopped.get() || now >= self.deadline {
            self.stopped.set(true);
            return false;
        }
        match self
            .keychain
            .exists(service, self.deadline.min(now + LOOKUP_TIMEOUT))
        {
            Lookup::Found => true,
            Lookup::Missing => false,
            Lookup::TimedOut => {
                self.stopped.set(true);
                false
            }
        }
    }
}

/// The system keychain. On macOS, asks `security` whether the item exists (attributes only).
/// Elsewhere Claude keeps its sign-in in `.credentials.json`, so this always says no.
#[derive(Debug, Default)]
pub struct SystemKeychainItems;

impl KeychainItems for SystemKeychainItems {
    fn exists(&self, service: &str, deadline: std::time::Instant) -> Lookup {
        #[cfg(target_os = "macos")]
        {
            tamma_core::os_keychain::forbid_in_tests("existing sign-in lookup");
            macos_item_exists(service, deadline)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (service, deadline);
            Lookup::Missing
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_item_exists(service: &str, deadline: std::time::Instant) -> Lookup {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use tamma_core::process::Cmd;
    // Without `-w` or `-g`, `security` reads only the item's attributes: no prompt, no secret.
    let Ok(mut child) = Cmd::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Lookup::Missing;
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Lookup::Found,
            Ok(Some(_)) => return Lookup::Missing,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Lookup::TimedOut;
            }
        }
    }
}

/// No keychain: nothing is found there (tests, and the default).
#[derive(Debug, Default)]
pub struct NoKeychainItems;

impl KeychainItems for NoKeychainItems {
    fn exists(&self, _: &str, _: std::time::Instant) -> Lookup {
        Lookup::Missing
    }
}

/// A fake keychain for tests: lists the items that exist and records what was asked.
#[derive(Debug, Default)]
pub struct FakeKeychainItems {
    pub items: std::collections::BTreeSet<String>,
    /// Items that never answer in time.
    pub slow: std::collections::BTreeSet<String>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl FakeKeychainItems {
    pub fn with(items: &[&str]) -> Self {
        FakeKeychainItems {
            items: items.iter().map(|s| (*s).to_owned()).collect(),
            slow: Default::default(),
            asked: Default::default(),
        }
    }

    /// Service names asked about, in order.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl KeychainItems for FakeKeychainItems {
    fn exists(&self, service: &str, _: std::time::Instant) -> Lookup {
        self.asked
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(service.to_owned());
        if self.slow.contains(service) {
            Lookup::TimedOut
        } else if self.items.contains(service) {
            Lookup::Found
        } else {
            Lookup::Missing
        }
    }
}

/// The Keychain service name Claude Code saves its sign-in under. With `CLAUDE_CONFIG_DIR` set,
/// it ends in the first 8 hex digits of the SHA-256 of the variable's exact text, so the folder
/// must reach Claude spelled exactly as it was when the person signed in.
pub fn claude_keychain_service(config_dir: Option<&str>) -> String {
    match config_dir {
        None => "Claude Code-credentials".to_owned(),
        Some(dir) => {
            let digest = hex::encode(Sha256::digest(dir.as_bytes()));
            format!("Claude Code-credentials-{}", &digest[..8])
        }
    }
}

/// One sign-in found on this computer.
#[derive(Clone, PartialEq, Eq)]
pub struct FoundSignIn {
    /// The tool's folder variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, ...).
    pub variable: &'static str,
    /// Set when only one agent uses this sign-in (GLM's saved key).
    pub driver: Option<&'static str>,
    /// What the account should use: the tool's normal folder, or this folder as chosen.
    pub home: AccountHome,
    /// The folder.
    pub folder: PathBuf,
    /// The signed-in email, when the tool keeps it outside its secrets. Private.
    pub email: Option<String>,
    /// A saved API key rather than a sign-in.
    pub saved_key: bool,
}

impl std::fmt::Debug for FoundSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundSignIn")
            .field("variable", &self.variable)
            .field("driver", &self.driver)
            .field("home", &self.home)
            .field("email", &self.email.as_ref().map(|_| "<private>"))
            .field("saved_key", &self.saved_key)
            .finish()
    }
}

/// Where to look.
#[derive(Debug)]
pub struct Probe<'a> {
    /// The real home folder.
    pub home: &'a Path,
    /// `XDG_CONFIG_HOME`, when set.
    pub xdg_config_home: Option<&'a Path>,
    /// Tool folder variables Tamma Desktop was started with, as `(variable, value)`.
    pub inherited: &'a [(String, String)],
    pub keychain: &'a dyn KeychainItems,
}

/// Lists the sign-ins found: Claude, Codex, Kimi Code, then GLM; the normal folder first.
pub fn detect(p: &Probe<'_>) -> Vec<FoundSignIn> {
    let mut found = Vec::new();
    let home_canonical = crate::account_folder::resolved(p.home).ok();
    let Some(home_canonical) = home_canonical else {
        return found;
    };

    // Claude.
    let normal = p.home.join(".claude");
    let keychain = Budgeted {
        keychain: p.keychain,
        deadline: std::time::Instant::now() + KEYCHAIN_BUDGET,
        stopped: std::cell::Cell::new(false),
    };
    if keychain.exists(&claude_keychain_service(None))
        || is_plain_file(&normal.join(".credentials.json"))
    {
        found.push(FoundSignIn {
            variable: "CLAUDE_CONFIG_DIR",
            driver: None,
            home: AccountHome::System,
            folder: normal.clone(),
            email: claude_email(&p.home.join(".claude.json")),
            saved_key: false,
        });
    }
    for dir in folders(
        p,
        &home_canonical,
        "CLAUDE_CONFIG_DIR",
        &[".claude-", ".claude_"],
    ) {
        let Some(text) = dir.to_str() else { continue };
        if keychain.exists(&claude_keychain_service(Some(text)))
            || is_plain_file(&dir.join(".credentials.json"))
        {
            found.push(FoundSignIn {
                variable: "CLAUDE_CONFIG_DIR",
                driver: None,
                home: AccountHome::Custom(dir.clone()),
                email: claude_email(&dir.join(".claude.json")),
                folder: dir,
                saved_key: false,
            });
        }
    }

    // Codex: `auth.json` is never opened.
    let normal = p.home.join(".codex");
    if is_plain_file(&normal.join("auth.json")) {
        found.push(signed_in("CODEX_HOME", AccountHome::System, normal));
    }
    for dir in folders(p, &home_canonical, "CODEX_HOME", &[".codex-", ".codex_"]) {
        if is_plain_file(&dir.join("auth.json")) {
            found.push(signed_in(
                "CODEX_HOME",
                AccountHome::Custom(dir.clone()),
                dir,
            ));
        }
    }

    // Kimi Code: only whether its credentials folder has anything in it.
    let normal = p.home.join(".kimi-code");
    if has_entries(&normal.join("credentials")) {
        found.push(signed_in("KIMI_CODE_HOME", AccountHome::System, normal));
    }
    for dir in folders(p, &home_canonical, "KIMI_CODE_HOME", &[]) {
        if has_entries(&dir.join("credentials")) {
            found.push(signed_in(
                "KIMI_CODE_HOME",
                AccountHome::Custom(dir.clone()),
                dir,
            ));
        }
    }

    // GLM: a key saved by `glm-acp-agent --setup`.
    let config = p
        .xdg_config_home
        .map(Path::to_path_buf)
        .unwrap_or_else(|| p.home.join(".config"));
    if is_plain_file(&config.join("glm-acp-agent").join("credentials.json")) {
        found.push(FoundSignIn {
            variable: "XDG_CONFIG_HOME",
            driver: Some("acpRegistry:glm-acp-agent"),
            home: AccountHome::System,
            folder: config,
            email: None,
            saved_key: true,
        });
    }
    found
}

/// The tool whose normal sign-in a folder variable belongs to, as `DriverKind::system_tool`
/// names it.
pub(crate) fn system_tool_of(variable: &str) -> Option<&'static str> {
    match variable {
        "CLAUDE_CONFIG_DIR" => Some("claudeAgent"),
        "CODEX_HOME" => Some("codex"),
        "KIMI_CODE_HOME" => Some("kimi-code"),
        _ => None,
    }
}

/// A folder as shown in Settings, with the home folder as `~`.
pub fn shown_folder(folder: &Path, home: &Path) -> String {
    match folder.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".to_owned(),
        Ok(rel) => format!("~/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => folder.to_string_lossy().into_owned(),
    }
}

fn signed_in(variable: &'static str, home: AccountHome, folder: PathBuf) -> FoundSignIn {
    FoundSignIn {
        variable,
        driver: None,
        home,
        folder,
        email: None,
        saved_key: false,
    }
}

/// Other folders for one tool, spelled the way a person sets the variable: folders directly in
/// the home folder whose names start with one of `prefixes`, and the variable Tamma Desktop was
/// started with. Never a link, never outside the home folder, never the tool's normal folder.
fn folders(
    p: &Probe<'_>,
    home_canonical: &Path,
    variable: &str,
    prefixes: &[&str],
) -> Vec<PathBuf> {
    let mut names: Vec<String> = Vec::new();
    if !prefixes.is_empty() {
        if let Ok(entries) = std::fs::read_dir(p.home) {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                // The entry's own type: a link is not a folder here.
                if prefixes.iter().any(|pre| name.starts_with(pre))
                    && entry.file_type().is_ok_and(|t| t.is_dir())
                {
                    names.push(name);
                }
            }
        }
    }
    names.sort();
    let mut candidates: Vec<PathBuf> = names.iter().map(|n| p.home.join(n)).collect();
    for (key, value) in p.inherited {
        if key.eq_ignore_ascii_case(variable) && !value.trim().is_empty() {
            let value = value.trim();
            let path = match value.strip_prefix('~') {
                Some(rest) if rest.chars().next().is_none_or(std::path::is_separator) => p
                    .home
                    .join(rest.trim_start_matches(std::path::is_separator)),
                _ => PathBuf::from(value),
            };
            candidates.insert(0, strip_trailing_separators(path));
        }
    }
    let normal = tamma_core::tool_folders::default_folder(variable)
        .and_then(|rel| crate::account_folder::resolved(&p.home.join(rel)).ok())
        .map(|n| crate::account_folder::identity(&n));
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for dir in candidates {
        if out.len() >= MAX_FOLDERS {
            break;
        }
        if crate::account_folder::check_custom_path(&dir).is_err() || !dir.is_dir() {
            continue;
        }
        let Ok(canonical) = crate::account_folder::resolved(&dir) else {
            continue;
        };
        if !canonical.starts_with(home_canonical) || canonical == home_canonical {
            continue;
        }
        let id = crate::account_folder::identity(&canonical);
        if normal.as_ref() == Some(&id) || seen.contains(&id) {
            continue;
        }
        seen.push(id);
        out.push(dir);
    }
    out
}

fn strip_trailing_separators(path: PathBuf) -> PathBuf {
    let mut path = path;
    while path
        .to_str()
        .is_some_and(|s| s.ends_with(std::path::is_separator))
        && path.parent().is_some()
    {
        let mut s = path.into_os_string().into_string().unwrap_or_default();
        s.pop();
        path = PathBuf::from(s);
    }
    path
}

/// A regular file, not a link.
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn has_entries(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// `oauthAccount.emailAddress` from a `.claude.json`. Every other field is skipped unread.
fn claude_email(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct ClaudeJson {
        #[serde(rename = "oauthAccount", default)]
        oauth_account: Option<OAuthAccount>,
    }
    #[derive(Deserialize)]
    struct OAuthAccount {
        #[serde(rename = "emailAddress", default)]
        email_address: Option<String>,
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CLAUDE_JSON {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let parsed: ClaudeJson = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    let email = parsed.oauth_account?.email_address?;
    let email = email.trim();
    (email.contains('@') && email.len() <= 254 && !email.chars().any(char::is_control))
        .then(|| email.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn keychain_names_follow_claudes_own_scheme() {
        assert_eq!(claude_keychain_service(None), "Claude Code-credentials");
        // The scheme was checked against items Claude Code created on a Mac: the first 8 hex
        // digits of sha256 over the exact text of the folder.
        for (dir, suffix) in [
            ("/home/dev/.claude-msd", "5323c01a"),
            ("/home/dev/.claude-work", "685abfe8"),
            ("/home/dev/.claude_msd", "18c05cf4"),
            ("/home/dev/.claude", "cad15b95"),
        ] {
            assert_eq!(
                claude_keychain_service(Some(dir)),
                format!("Claude Code-credentials-{suffix}")
            );
        }
        // A trailing slash or a case change is a different item.
        assert_ne!(
            claude_keychain_service(Some("/home/dev/.claude-msd/")),
            claude_keychain_service(Some("/home/dev/.claude-msd"))
        );
    }

    #[test]
    fn finds_existing_sign_ins_without_reading_secrets() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        // The normal Claude sign-in: email in ~/.claude.json, token in the Keychain.
        write(
            &home.join(".claude.json"),
            r#"{"primaryApiKey":"sk-canary-claude","oauthAccount":{"emailAddress":"me@example.com","accessToken":"canary"}}"#,
        );
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        // Two other folders: one signed in, one not.
        let work = home.join(".claude-work");
        write(
            &work.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"work@example.com"}}"#,
        );
        let idle = home.join(".claude_idle");
        write(
            &idle.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"idle@example.com"}}"#,
        );
        // A link that leaves the home folder, signed in there.
        let away = outside.path().join("claude");
        write(&away.join(".credentials.json"), "{}");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&away, home.join(".claude-away")).unwrap();
        // Codex, Kimi Code and GLM.
        write(&home.join(".codex/auth.json"), "not json: never opened");
        write(&home.join(".kimi-code/credentials/kimi-code.json"), "x");
        write(
            &home.join(".config/glm-acp-agent/credentials.json"),
            "never opened",
        );

        let work_service = claude_keychain_service(Some(work.to_str().unwrap()));
        let keychain = FakeKeychainItems::with(&["Claude Code-credentials", &work_service]);
        let inherited = vec![("CLAUDE_CONFIG_DIR".to_owned(), away.display().to_string())];
        let found = detect(&Probe {
            home: &home,
            xdg_config_home: None,
            inherited: &inherited,
            keychain: &keychain,
        });
        let rows: Vec<_> = found
            .iter()
            .map(|f| (f.variable, f.home.clone(), f.email.as_deref(), f.saved_key))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "CLAUDE_CONFIG_DIR",
                    AccountHome::System,
                    Some("me@example.com"),
                    false
                ),
                (
                    "CLAUDE_CONFIG_DIR",
                    AccountHome::Custom(work.clone()),
                    Some("work@example.com"),
                    false
                ),
                ("CODEX_HOME", AccountHome::System, None, false),
                ("KIMI_CODE_HOME", AccountHome::System, None, false),
                ("XDG_CONFIG_HOME", AccountHome::System, None, true),
            ]
        );
        assert_eq!(found[4].driver, Some("acpRegistry:glm-acp-agent"));
        // Only existence was asked; the link outside home was never followed or asked about.
        assert_eq!(
            keychain.asked(),
            vec![
                "Claude Code-credentials".to_owned(),
                work_service,
                claude_keychain_service(Some(idle.to_str().unwrap())),
            ]
        );
        // No secret is in the result, and Debug never shows an email.
        let debug = format!("{found:?}");
        assert!(!debug.contains("canary") && !debug.contains("@example.com"));
        // Nothing was written into the person's folders.
        assert!(!work.join(".credentials.json").exists());
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 1);
    }

    #[test]
    fn inherited_folder_is_spelled_as_set_and_capped() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        for i in 0..(MAX_FOLDERS + 8) {
            std::fs::create_dir_all(home.join(format!(".claude-{i:03}"))).unwrap();
        }
        let set = home.join("accounts/claude-x");
        write(&set.join(".credentials.json"), "{}");
        let inherited = vec![(
            "CLAUDE_CONFIG_DIR".to_owned(),
            "~/accounts/claude-x/".to_owned(),
        )];
        let keychain = FakeKeychainItems::default();
        let found = detect(&Probe {
            home: &home,
            xdg_config_home: None,
            inherited: &inherited,
            keychain: &keychain,
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].home, AccountHome::Custom(set));
        assert_eq!(keychain.asked().len(), MAX_FOLDERS + 1);
    }

    #[test]
    fn the_keychain_is_not_asked_again_after_a_lookup_times_out() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        for name in [".claude-a", ".claude-b", ".claude-c"] {
            std::fs::create_dir_all(home.join(name)).unwrap();
        }
        // A folder signed in by file is still found without the keychain.
        write(&home.join(".claude-c/.credentials.json"), "{}");
        let a = claude_keychain_service(Some(home.join(".claude-a").to_str().unwrap()));
        let mut keychain = FakeKeychainItems::default();
        keychain.slow.insert(a.clone());
        let found = detect(&Probe {
            home: &home,
            xdg_config_home: None,
            inherited: &[],
            keychain: &keychain,
        });
        assert_eq!(
            keychain.asked(),
            vec![claude_keychain_service(None), a],
            "asked again after a timeout"
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].home, AccountHome::Custom(home.join(".claude-c")));
    }
}
