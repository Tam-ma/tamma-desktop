//! What a separate Antigravity account shares with the person's own `~/.gemini`: an explicit
//! allowlist of instructions and skills, and nothing else.
//!
//! * `GEMINI.md` and `AGENTS.md`: the person's own instructions.
//! * `config/skills`: where `agy` 1.5.22 reads skills (`~/.gemini/config/skills/<name>/SKILL.md`,
//!   from the strings in the `agy` 1.5.22 binary).
//! * `antigravity-cli/skills`: where `agy` 1.5.21 and earlier read them.
//!
//! An entry is shared only when it, and everything in it, stays inside `~/.gemini` and no name
//! in it looks like a credential ([`credential_like`]). MCP servers, hooks, settings and every
//! sign-in file stay out. On Unix each entry is a link; on Windows it is a copy, and a manifest
//! in the account's folder lists what Tamma copied, so only those copies are ever replaced.

use std::path::{Path, PathBuf};

/// The entries shared from `~/.gemini`, by path under it. Nothing else is ever linked or copied.
pub const SHARED_ENTRIES: &[&str] = &[
    "GEMINI.md",
    "AGENTS.md",
    "config/skills",
    "antigravity-cli/skills",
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
        || n.starts_with("oauth_creds")
        || n.starts_with("acp_token")
        || n.starts_with("google_accounts")
        || n.ends_with(".key")
}

/// Whether `target` may be shared: it exists, it and everything in it resolve inside `root`
/// (the person's canonical `~/.gemini`), and no name in it looks like a credential.
fn shareable(target: &Path, root: &Path) -> bool {
    let Ok(real) = target.canonicalize() else {
        return false;
    };
    if !real.starts_with(root) {
        return false;
    }
    if real.is_file() {
        return real
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !credential_like(n));
    }
    let mut seen = 0usize;
    let mut stack = vec![(real, 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            seen += 1;
            if seen > MAX_ENTRIES {
                return false;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            if credential_like(name) {
                return false;
            }
            let Ok(inner) = entry.path().canonicalize() else {
                return false;
            };
            if !inner.starts_with(root) {
                return false;
            }
            if inner.is_dir() {
                stack.push((inner, depth + 1));
            }
        }
    }
    true
}

/// Shares the allowlisted entries of `<user_home>/.gemini` with the account's `gemini_home`.
/// Returns the entries now shared. Failures are not fatal: an entry is simply left out.
pub fn share_user_entries(gemini_home: &Path, user_home: &Path) -> Vec<PathBuf> {
    let source = user_home.join(".gemini");
    let root = source.canonicalize().ok();
    #[cfg(windows)]
    remove_previous_copies(gemini_home);
    let mut shared = Vec::new();
    for rel in SHARED_ENTRIES {
        let target = source.join(rel);
        let link = gemini_home.join(rel);
        let ok = root.as_deref().is_some_and(|r| shareable(&target, r));
        if share_one(&target, &link, ok) {
            shared.push(link);
        }
    }
    #[cfg(windows)]
    write_manifest(gemini_home, &shared);
    shared
}

#[cfg(unix)]
fn share_one(target: &Path, link: &Path, ok: bool) -> bool {
    let existing = std::fs::read_link(link).ok();
    if !ok {
        // A dangling or no longer allowed link goes; a real file or folder is never touched.
        if existing.is_some() {
            let _ = std::fs::remove_file(link);
        }
        return false;
    }
    if existing.as_deref() == Some(target) {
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
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(windows)]
fn share_one(target: &Path, link: &Path, ok: bool) -> bool {
    if !ok || link.exists() {
        return false;
    }
    if let Some(parent) = link.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    copy_tree(target, link).is_ok()
}

#[cfg(not(any(unix, windows)))]
fn share_one(_target: &Path, _link: &Path, _ok: bool) -> bool {
    false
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
        let path = gemini_home.join(rel);
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = std::fs::remove_file(gemini_home.join(MANIFEST));
}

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
    #[test]
    fn only_the_allowlist_is_shared_and_only_from_inside_gemini() {
        let user = tempfile::tempdir().unwrap();
        let account = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let gemini = user.path().join(".gemini");
        std::fs::create_dir_all(gemini.join("config/skills/review")).unwrap();
        std::fs::write(gemini.join("config/skills/review/SKILL.md"), "x").unwrap();
        std::fs::write(gemini.join("GEMINI.md"), "rules").unwrap();
        // Never shared: not on the list, or a sign-in.
        std::fs::write(gemini.join("settings.json"), "{}").unwrap();
        std::fs::write(gemini.join("oauth_creds.json"), "{}").unwrap();
        std::fs::create_dir_all(gemini.join("config")).unwrap();
        std::fs::write(gemini.join("config/mcp_config.json"), "{}").unwrap();
        // AGENTS.md links out of ~/.gemini: refused.
        std::fs::write(outside.path().join("AGENTS.md"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("AGENTS.md"), gemini.join("AGENTS.md"))
            .unwrap();

        let shared = share_user_entries(account.path(), user.path());
        assert_eq!(
            shared,
            vec![
                account.path().join("GEMINI.md"),
                account.path().join("config/skills")
            ]
        );
        assert!(!account.path().join("AGENTS.md").exists());
        assert!(!account.path().join("settings.json").exists());
        assert!(!account.path().join("oauth_creds.json").exists());
        assert!(!account.path().join("config/mcp_config.json").exists());

        // A token-like file inside the skills folder stops the whole folder being shared.
        std::fs::write(gemini.join("config/skills/review/token.json"), "{}").unwrap();
        let shared = share_user_entries(account.path(), user.path());
        assert_eq!(shared, vec![account.path().join("GEMINI.md")]);
        assert!(std::fs::symlink_metadata(account.path().join("config/skills")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_real_file_in_the_account_is_never_replaced() {
        let user = tempfile::tempdir().unwrap();
        let account = tempfile::tempdir().unwrap();
        let gemini = user.path().join(".gemini");
        std::fs::create_dir_all(&gemini).unwrap();
        std::fs::write(gemini.join("GEMINI.md"), "theirs").unwrap();
        std::fs::write(account.path().join("GEMINI.md"), "the account's own").unwrap();
        assert!(share_user_entries(account.path(), user.path()).is_empty());
        assert_eq!(
            std::fs::read_to_string(account.path().join("GEMINI.md")).unwrap(),
            "the account's own"
        );
    }
}
