//! What a separate Antigravity account shares with the person's own `~/.gemini`: an explicit
//! allowlist of instructions and skills, and nothing else.
//!
//! * `GEMINI.md` and `AGENTS.md`: the person's own instructions.
//! * `config/skills`: where `agy` 1.5.22 reads skills (`~/.gemini/config/skills/<name>/SKILL.md`,
//!   from the strings in the `agy` 1.5.22 binary).
//! * `antigravity-cli/skills`: where `agy` 1.5.21 and earlier read them.
//!
//! The rules, checked on the resolved (canonical) paths:
//!
//! * `GEMINI.md`, `AGENTS.md` and `config/skills` may be links to somewhere else in the person's
//!   files (dotfiles, Stow, Nix); `antigravity-cli/skills` must stay inside `~/.gemini`.
//! * An entry that leads elsewhere never leads into, or contains, a folder that holds sign-ins
//!   or keys ([`PRIVATE_FOLDERS`]), the person's whole home, or `~/.gemini` itself.
//! * No name in it, before or after resolving, looks like a credential ([`credential_like`]).
//! * Everything inside a shared folder resolves inside that folder.
//!
//! MCP servers, hooks, settings and every sign-in file stay out. An entry that breaks a rule is
//! left out and the reason is returned ([`Sharing::refused`]), logged, and shown in Settings.
//! On Unix each entry is a link to its resolved path; on Windows it is a copy, made in a
//! temporary folder and moved into place, and a manifest in the account's folder lists what
//! Tamma copied, so only those copies are ever replaced.

use std::path::{Path, PathBuf};

/// The entries shared from `~/.gemini`, by path under it. Nothing else is ever linked or copied.
pub const SHARED_ENTRIES: &[&str] = &[
    "GEMINI.md",
    "AGENTS.md",
    "config/skills",
    "antigravity-cli/skills",
];

/// The entries that may be links to somewhere outside `~/.gemini`.
const MAY_LEAD_OUTSIDE: &[&str] = &["GEMINI.md", "AGENTS.md", "config/skills"];

/// Folders under the person's home that hold sign-ins or keys. A shared entry never leads into
/// one, or contains one. `.gemini/antigravity*` is matched by prefix.
pub const PRIVATE_FOLDERS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".config/gcloud",
    ".docker",
    ".t3",
];

/// The most files one shared folder may hold, and how deep it may go.
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 8;

/// The Windows manifest of what Tamma copied into the account's folder.
#[cfg(windows)]
const MANIFEST: &str = ".tamma-shared.json";

/// Whether a file name looks like it holds a credential: it is never shared.
pub fn credential_like(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("token")
        || n.contains("cred")
        || n.contains("secret")
        || n.starts_with("oauth_creds")
        || n.starts_with("acp_token")
        || n.starts_with("google_accounts")
        || n.ends_with(".key")
        || n.ends_with(".pem")
}

/// An entry left out, and why, in plain English.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The entry, by path under `~/.gemini` (one of [`SHARED_ENTRIES`]).
    pub entry: &'static str,
    pub why: &'static str,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "~/.gemini/{} isn't shared: {}", self.entry, self.why)
    }
}

/// What [`share_user_entries`] did.
#[derive(Debug, Default)]
pub struct Sharing {
    /// The entries now shared, by their path in the account's folder.
    pub shared: Vec<PathBuf>,
    /// The entries left out by a rule.
    pub refused: Vec<Refusal>,
}

const OUTSIDE_GEMINI: &str = "it leads outside ~/.gemini";
const PRIVATE: &str = "it leads into, or holds, a folder with sign-ins or keys";
const TOO_WIDE: &str = "it leads to your whole home folder or all of ~/.gemini";
const CREDENTIAL: &str = "a name in it looks like a sign-in or a key";
const LINK_OUT: &str = "a link inside it leads outside it";
const TOO_BIG: &str = "it holds too many files";
const UNREADABLE: &str = "Tamma couldn't read it";

/// The private folders under `home`, as written and resolved.
fn private_folders(home: &Path, gemini: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rel in PRIVATE_FOLDERS {
        let path = home.join(rel);
        if let Ok(real) = path.canonicalize() {
            out.push(real);
        }
        out.push(path);
    }
    if let Ok(entries) = std::fs::read_dir(gemini) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.to_ascii_lowercase().starts_with("antigravity"))
            {
                out.push(gemini.join(entry.file_name()));
            }
        }
    }
    out
}

/// Whether `real` (an entry that leads away from its own place) may be shared: never into or
/// around a private folder, the whole home, or all of `~/.gemini`.
fn safe_place(
    real: &Path,
    home: &Path,
    gemini: &Path,
    private: &[PathBuf],
) -> Option<&'static str> {
    if home.starts_with(real) || gemini.starts_with(real) {
        return Some(TOO_WIDE);
    }
    if private
        .iter()
        .any(|p| real.starts_with(p) || p.starts_with(real))
    {
        return Some(PRIVATE);
    }
    None
}

fn name_like_credential(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_none_or(credential_like)
}

/// The resolved path of `rel` under `gemini` (the person's canonical `~/.gemini`) when it may
/// be shared; `Ok(None)` when there is nothing there; `Err` with the reason otherwise.
fn shareable(
    rel: &'static str,
    gemini: &Path,
    home: &Path,
    private: &[PathBuf],
) -> Result<Option<PathBuf>, &'static str> {
    let target = gemini.join(rel);
    if std::fs::symlink_metadata(&target).is_err() {
        return Ok(None);
    }
    let real = match target.canonicalize() {
        Ok(real) => real,
        // A dangling link: nothing to share.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE),
    };
    if name_like_credential(&target) || name_like_credential(&real) {
        return Err(CREDENTIAL);
    }
    if real != target {
        if !MAY_LEAD_OUTSIDE.contains(&rel) && !real.starts_with(gemini) {
            return Err(OUTSIDE_GEMINI);
        }
        if let Some(why) = safe_place(&real, home, gemini, private) {
            return Err(why);
        }
    }
    if real.is_file() {
        return Ok(Some(real));
    }
    if !real.is_dir() {
        return Err(UNREADABLE);
    }
    let mut seen = 0usize;
    let mut stack = vec![(real.clone(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(TOO_BIG);
        }
        let entries = std::fs::read_dir(&dir).map_err(|_| UNREADABLE)?;
        for entry in entries {
            let entry = entry.map_err(|_| UNREADABLE)?;
            seen += 1;
            if seen > MAX_ENTRIES {
                return Err(TOO_BIG);
            }
            let path = entry.path();
            if name_like_credential(&path) {
                return Err(CREDENTIAL);
            }
            let inner = path.canonicalize().map_err(|_| UNREADABLE)?;
            if !inner.starts_with(&real) {
                return Err(LINK_OUT);
            }
            if name_like_credential(&inner) {
                return Err(CREDENTIAL);
            }
            if inner.is_dir() && inner != dir {
                stack.push((inner, depth + 1));
            }
        }
    }
    Ok(Some(real))
}

/// Shares the allowlisted entries of `<user_home>/.gemini` with the account's `gemini_home`.
/// Failures are not fatal: an entry is simply left out, and a refusal says why.
pub fn share_user_entries(gemini_home: &Path, user_home: &Path) -> Sharing {
    let mut sharing = Sharing::default();
    let (Ok(home), Ok(gemini)) = (
        user_home.canonicalize(),
        user_home.join(".gemini").canonicalize(),
    ) else {
        return sharing;
    };
    let private = private_folders(&home, &gemini);
    #[cfg(windows)]
    remove_previous_copies(gemini_home);
    for rel in SHARED_ENTRIES {
        let link = gemini_home.join(rel);
        let real = match shareable(rel, &gemini, &home, &private) {
            Ok(real) => real,
            Err(why) => {
                let refusal = Refusal { entry: rel, why };
                tracing::warn!("separate Antigravity account: {refusal}");
                sharing.refused.push(refusal);
                None
            }
        };
        if share_one(real.as_deref(), &link) {
            sharing.shared.push(link);
            #[cfg(windows)]
            write_manifest(gemini_home, &sharing.shared);
        }
    }
    sharing
}

/// What [`share_user_entries`] would leave out, and why, without changing anything.
pub fn refused_entries(user_home: &Path) -> Vec<Refusal> {
    let (Ok(home), Ok(gemini)) = (
        user_home.canonicalize(),
        user_home.join(".gemini").canonicalize(),
    ) else {
        return Vec::new();
    };
    let private = private_folders(&home, &gemini);
    SHARED_ENTRIES
        .iter()
        .filter_map(|rel| {
            shareable(rel, &gemini, &home, &private)
                .err()
                .map(|why| Refusal { entry: rel, why })
        })
        .collect()
}

#[cfg(unix)]
fn share_one(real: Option<&Path>, link: &Path) -> bool {
    let existing = std::fs::read_link(link).ok();
    let Some(real) = real else {
        // A dangling or no longer allowed link goes; a real file or folder is never touched.
        if existing.is_some() {
            let _ = std::fs::remove_file(link);
        }
        return false;
    };
    if existing.as_deref() == Some(real) {
        return true;
    }
    if existing.is_some() {
        let _ = std::fs::remove_file(link);
    } else if link.is_dir() {
        // An empty placeholder from a launch without the link; never delete content.
        if std::fs::remove_dir(link).is_err() {
            return false;
        }
    } else if link.exists() {
        return false;
    }
    if let Some(parent) = link.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::os::unix::fs::symlink(real, link).is_ok()
}

#[cfg(windows)]
fn share_one(real: Option<&Path>, link: &Path) -> bool {
    let Some(real) = real else {
        return false;
    };
    if link.is_dir() {
        // An empty placeholder from a launch without the copy; never delete content.
        if std::fs::remove_dir(link).is_err() {
            return false;
        }
    } else if link.exists() {
        return false;
    }
    let (Some(parent), Some(name)) = (link.parent(), link.file_name()) else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    // Copied whole into a temporary folder, then moved into place: never half a copy.
    let mut tmp_name = std::ffi::OsString::from(".tamma-copy-");
    tmp_name.push(name);
    let tmp = parent.join(tmp_name);
    remove_any(&tmp);
    if copy_tree(real, &tmp).is_err() {
        remove_any(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, link).is_err() {
        remove_any(&tmp);
        return false;
    }
    true
}

#[cfg(not(any(unix, windows)))]
fn share_one(_real: Option<&Path>, _link: &Path) -> bool {
    false
}

#[cfg(windows)]
fn remove_any(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

#[cfg(windows)]
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_file() {
        std::fs::copy(from, to).map(|_| ())
    } else {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    }
}

/// Removes only what the manifest says Tamma copied last time.
#[cfg(windows)]
fn remove_previous_copies(gemini_home: &Path) {
    let Ok(text) = std::fs::read_to_string(gemini_home.join(MANIFEST)) else {
        return;
    };
    let Ok(listed) = serde_json::from_str::<Vec<String>>(&text) else {
        return;
    };
    for rel in listed
        .iter()
        .filter(|r| SHARED_ENTRIES.contains(&r.as_str()))
    {
        remove_any(&gemini_home.join(rel));
    }
    let _ = std::fs::remove_file(gemini_home.join(MANIFEST));
}

/// Lists what Tamma copied so far: written after each copy is in place, never before.
#[cfg(windows)]
fn write_manifest(gemini_home: &Path, shared: &[PathBuf]) {
    let listed: Vec<String> = SHARED_ENTRIES
        .iter()
        .filter(|rel| shared.contains(&gemini_home.join(rel)))
        .map(|rel| (*rel).to_owned())
        .collect();
    if let Ok(text) = serde_json::to_string(&listed) {
        let _ = std::fs::write(gemini_home.join(MANIFEST), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_names_are_never_shared() {
        for name in [
            "oauth_creds.json",
            "acp_token.json",
            "google_accounts.json",
            "id.key",
            "refresh_TOKEN",
            "my-credentials.md",
            "client_secret.json",
            "server.pem",
        ] {
            assert!(credential_like(name), "{name}");
        }
        for name in [
            "SKILL.md",
            "GEMINI.md",
            "review",
            "notes.txt",
            "keyboard.md",
        ] {
            assert!(!credential_like(name), "{name}");
        }
    }

    #[cfg(unix)]
    struct Home {
        _temp: tempfile::TempDir,
        user: PathBuf,
        gemini: PathBuf,
        account: tempfile::TempDir,
    }

    #[cfg(unix)]
    fn home() -> Home {
        let temp = tempfile::tempdir().unwrap();
        let user = temp.path().canonicalize().unwrap();
        let gemini = user.join(".gemini");
        std::fs::create_dir_all(&gemini).unwrap();
        Home {
            _temp: temp,
            user,
            gemini,
            account: tempfile::tempdir().unwrap(),
        }
    }

    #[cfg(unix)]
    fn link(to: &Path, at: &Path) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(to, at).unwrap();
    }

    #[cfg(unix)]
    fn refused(sharing: &Sharing) -> Vec<(&'static str, &'static str)> {
        sharing.refused.iter().map(|r| (r.entry, r.why)).collect()
    }

    #[cfg(unix)]
    #[test]
    fn only_the_allowlist_is_shared() {
        let h = home();
        let g = &h.gemini;
        std::fs::create_dir_all(g.join("config/skills/review")).unwrap();
        std::fs::write(g.join("config/skills/review/SKILL.md"), "x").unwrap();
        std::fs::write(g.join("GEMINI.md"), "rules").unwrap();
        // Never shared: not on the list, or a sign-in.
        std::fs::write(g.join("settings.json"), "{}").unwrap();
        std::fs::write(g.join("oauth_creds.json"), "{}").unwrap();
        std::fs::write(g.join("config/mcp_config.json"), "{}").unwrap();

        let a = h.account.path();
        let sharing = share_user_entries(a, &h.user);
        assert_eq!(
            sharing.shared,
            vec![a.join("GEMINI.md"), a.join("config/skills")]
        );
        assert!(sharing.refused.is_empty());
        assert!(!a.join("settings.json").exists());
        assert!(!a.join("oauth_creds.json").exists());
        assert!(!a.join("config/mcp_config.json").exists());

        // A token-like file inside the skills folder stops the whole folder being shared.
        std::fs::write(g.join("config/skills/review/token.json"), "{}").unwrap();
        let sharing = share_user_entries(a, &h.user);
        assert_eq!(sharing.shared, vec![a.join("GEMINI.md")]);
        assert_eq!(refused(&sharing), vec![("config/skills", CREDENTIAL)]);
        assert!(std::fs::symlink_metadata(a.join("config/skills")).is_err());
        assert_eq!(refused_entries(&h.user), sharing.refused);
    }

    /// Dotfiles, Stow or Nix: instructions and skills may live elsewhere in the person's files.
    #[cfg(unix)]
    #[test]
    fn instructions_and_skills_may_live_in_dotfiles() {
        let h = home();
        let dotfiles = h.user.join("dotfiles/gemini");
        std::fs::create_dir_all(dotfiles.join("skills/review")).unwrap();
        std::fs::write(dotfiles.join("skills/review/SKILL.md"), "x").unwrap();
        std::fs::write(dotfiles.join("AGENTS.md"), "rules").unwrap();
        link(&dotfiles.join("AGENTS.md"), &h.gemini.join("AGENTS.md"));
        link(&dotfiles.join("skills"), &h.gemini.join("config/skills"));
        // The old skills place must stay inside ~/.gemini.
        link(
            &dotfiles.join("skills"),
            &h.gemini.join("antigravity-cli/skills"),
        );

        let a = h.account.path();
        let sharing = share_user_entries(a, &h.user);
        assert_eq!(
            sharing.shared,
            vec![a.join("AGENTS.md"), a.join("config/skills")]
        );
        assert_eq!(
            refused(&sharing),
            vec![("antigravity-cli/skills", OUTSIDE_GEMINI)]
        );
        // Linked to the resolved place, not through the person's own link.
        assert_eq!(
            std::fs::read_link(a.join("config/skills")).unwrap(),
            dotfiles.join("skills")
        );
    }

    #[cfg(unix)]
    #[test]
    fn nothing_leads_to_sign_ins_or_keys() {
        for (to, why) in [
            (".ssh", PRIVATE),
            (".ssh/config.d", PRIVATE),
            (".config/gcloud", PRIVATE),
            (".t3", PRIVATE),
            (".gemini/antigravity-cli", PRIVATE),
            (".gemini", TOO_WIDE),
            ("", TOO_WIDE),
            // Holds ~/.aws.
            ("nest", PRIVATE),
        ] {
            let h = home();
            let target = h.user.join(to);
            std::fs::create_dir_all(&target).unwrap();
            std::fs::create_dir_all(h.user.join("nest/.aws")).unwrap();
            if to == "nest" {
                link(&h.user.join("nest/.aws"), &h.user.join(".aws"));
            }
            link(&target, &h.gemini.join("config/skills"));
            let sharing = share_user_entries(h.account.path(), &h.user);
            assert!(sharing.shared.is_empty(), "{to}");
            assert_eq!(refused(&sharing), vec![("config/skills", why)], "{to}");
        }

        // A credential-like file the instructions resolve to.
        let h = home();
        std::fs::write(h.user.join("my_token.md"), "x").unwrap();
        link(&h.user.join("my_token.md"), &h.gemini.join("GEMINI.md"));
        let sharing = share_user_entries(h.account.path(), &h.user);
        assert_eq!(refused(&sharing), vec![("GEMINI.md", CREDENTIAL)]);
    }

    #[cfg(unix)]
    #[test]
    fn everything_in_a_shared_folder_stays_inside_it() {
        let h = home();
        let skills = h.user.join("dotfiles/skills");
        std::fs::create_dir_all(skills.join("review")).unwrap();
        std::fs::create_dir_all(h.user.join("dotfiles/other")).unwrap();
        // Inside the person's files, but outside the shared folder.
        link(
            &h.user.join("dotfiles/other"),
            &skills.join("review/escape"),
        );
        link(&skills, &h.gemini.join("config/skills"));
        let sharing = share_user_entries(h.account.path(), &h.user);
        assert_eq!(refused(&sharing), vec![("config/skills", LINK_OUT)]);

        // A sign-in file deep inside.
        let h = home();
        std::fs::create_dir_all(h.gemini.join("config/skills/review")).unwrap();
        std::fs::write(h.gemini.join("config/skills/review/oauth_creds.json"), "{}").unwrap();
        let sharing = share_user_entries(h.account.path(), &h.user);
        assert_eq!(refused(&sharing), vec![("config/skills", CREDENTIAL)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_real_file_in_the_account_is_never_replaced() {
        let h = home();
        std::fs::write(h.gemini.join("GEMINI.md"), "theirs").unwrap();
        let a = h.account.path();
        std::fs::write(a.join("GEMINI.md"), "the account's own").unwrap();
        assert!(share_user_entries(a, &h.user).shared.is_empty());
        assert_eq!(
            std::fs::read_to_string(a.join("GEMINI.md")).unwrap(),
            "the account's own"
        );
    }
}
