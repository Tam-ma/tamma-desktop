//! Keep Codex credentials and per-account model cache private in the account folder while
//! sharing resumable sessions, extensions, and thread-writer locks with the normal Codex home.
use crate::error::HubError;
use std::{fs, io, path::Path};

const SHARED: [&str; 6] = [
    "sessions",
    "archived_sessions",
    "shell_snapshots",
    "skills",
    "plugins",
    "thread-writer-locks",
];

/// Account-private files that must never be symlinked or hard-linked across Codex accounts.
const PRIVATE_FILES: [&str; 4] = [
    "auth.json",
    "auth.lock",
    "auth.json.lock",
    "models_cache.json",
];

/// Shared runtime lock directories: if an isolated Codex home created an empty local directory
/// here before overlay setup ran, replace it with the shared link so accounts coordinate locks
/// over the shared `sessions`/`archived_sessions` state.
const REPLACEABLE_LOCK_DIRS: [&str; 1] = ["thread-writer-locks"];

#[cfg(windows)]
fn link_directory(target: &Path, link: &Path) -> io::Result<()> {
    // A directory junction works without Developer Mode or symlink privileges.
    junction::create(target, link)
}

#[cfg(unix)]
fn link_directory(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

// Windows junctions are directory reparse points, including when their target is missing.
fn is_directory_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// Whether `link` points at `<some normal Codex home>/<name>`, the shape of links we create.
fn is_shared_link_shape(link: &Path, name: &str) -> bool {
    fs::read_link(link)
        .is_ok_and(|target| target.is_absolute() && target.file_name().is_some_and(|f| f == name))
}

fn remove_link(link: &Path) -> io::Result<()> {
    // A Windows junction is removed like a directory; neither call touches the target.
    #[cfg(windows)]
    {
        fs::remove_dir(link)
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(link)
    }
}

/// A link to a directory that can be removed without touching its target: a symlink, or on
/// Windows a directory reparse point (a junction), never a real directory.
fn is_removable_dir_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const DIRECTORY: u32 = 0x10;
        const REPARSE_POINT: u32 = 0x400;
        let attributes = metadata.file_attributes();
        attributes & REPARSE_POINT != 0 && attributes & DIRECTORY != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn points_to(link: &Path, expected: &Path) -> bool {
    fs::read_link(link).is_ok_and(|target| tamma_core::paths::simplified(&target) == expected)
}

pub(crate) fn prepare(shared: &Path, account: &Path) -> Result<(), HubError> {
    let account = tamma_core::paths::canonicalize(account)?;
    let shared = crate::account_folder::resolved(shared)?;
    if account == shared {
        return Ok(());
    }
    if account.starts_with(&shared) || shared.starts_with(&account) {
        return Err(HubError::invalid(
            "Choose separate, non-nested Codex folders",
        ));
    }
    for name in PRIVATE_FILES {
        match fs::symlink_metadata(account.join(name)) {
            Ok(meta) if meta.is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(HubError::conflict(format!(
                            "Codex {name} must be private to this account"
                        )));
                    }
                }
            }
            Ok(_) => {
                return Err(HubError::conflict(format!(
                    "Codex {name} must be a regular file in the account folder"
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }

    // Older managed accounts can already contain real session or extension directories.
    // Leave non-lock directories private, and only set up sharing for missing entries, empty
    // local lock directories, and our own links.
    enum Action {
        Link,
        RepointLink,
        ReplaceEmptyDir,
    }
    let mut links = Vec::new();
    for name in SHARED {
        let target = shared.join(name);
        let link = account.join(name);
        let action = match fs::symlink_metadata(&link) {
            Ok(meta) if meta.is_dir() && !is_directory_link(&meta) => {
                if REPLACEABLE_LOCK_DIRS.contains(&name)
                    && fs::read_dir(&link).is_ok_and(|mut it| it.next().is_none())
                {
                    Action::ReplaceEmptyDir
                } else {
                    continue;
                }
            }
            Ok(_) if points_to(&link, &target) => Action::Link,
            // A link of ours to an older normal Codex home (for example one Tamma inherited from
            // CODEX_HOME before it stopped doing so). Repoint only the link; the old folder and
            // everything in it stay where they are.
            // Nothing changes until every entry has been checked.
            Ok(meta) if is_removable_dir_link(&meta) && is_shared_link_shape(&link, name) => {
                Action::RepointLink
            }
            Ok(_) => {
                return Err(HubError::conflict(format!(
                    "The selected Codex folder already contains a different {name} entry"
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Action::Link,
            Err(e) => return Err(e.into()),
        };
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() && tamma_core::paths::canonicalize(&target)? == target => {}
            Ok(_) => {
                return Err(HubError::conflict(format!(
                    "Codex shared {name} must be a directory in the normal Codex home"
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        links.push((name, link, target, action));
    }
    for (name, link, target, action) in links {
        fs::create_dir_all(&target)?;
        match action {
            Action::Link => {}
            Action::RepointLink => remove_link(&link)?,
            Action::ReplaceEmptyDir => fs::remove_dir(&link)?,
        }
        if let Err(e) = link_directory(&target, &link) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(HubError::invalid(format!(
                    "Cannot share the Codex {name} folder: {e}"
                )));
            }
        }
        if !points_to(&link, &target) || tamma_core::paths::canonicalize(&link)? != target {
            return Err(HubError::conflict(format!(
                "Unexpected target for Codex {name}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_regression_migrates_private_sessions_without_moving_them() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("account");
        let normal = tmp.path().join("normal");
        fs::create_dir_all(account.join("sessions")).unwrap();
        fs::write(account.join("sessions/history"), b"fixture").unwrap();
        for _ in 0..2 {
            prepare(&normal, &account).unwrap();
        }
        assert_eq!(
            fs::read(account.join("sessions/history")).unwrap(),
            b"fixture"
        );
        assert!(!normal.join("sessions/history").exists());
        assert_eq!(
            fs::canonicalize(account.join("skills")).unwrap(),
            fs::canonicalize(normal.join("skills")).unwrap()
        );
    }
    #[test]
    fn review_regression_repairs_missing_target_of_valid_link() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("account");
        let normal = tmp.path().join("normal");
        fs::create_dir(&account).unwrap();
        prepare(&normal, &account).unwrap();
        fs::remove_dir(normal.join("sessions")).unwrap();
        prepare(&normal, &account).unwrap();
        fs::write(account.join("sessions/new"), b"fixture").unwrap();
        assert!(normal.join("sessions/new").is_file());
    }

    #[test]
    fn sessions_and_extensions_are_shared_but_credentials_stay_private() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("normal");
        let work = tmp.path().join("work");
        let personal = tmp.path().join("personal");
        for account in [&work, &personal] {
            fs::create_dir(account).unwrap();
            prepare(&shared, account).unwrap();
            prepare(&shared, account).unwrap();
        }
        for name in SHARED {
            fs::write(work.join(name).join("fixture"), name).unwrap();
            assert_eq!(
                fs::read_to_string(personal.join(name).join("fixture")).unwrap(),
                name
            );
            #[cfg(windows)]
            assert!(junction::exists(work.join(name)).unwrap());
        }
        fs::write(work.join("auth.json"), b"fixture").unwrap();
        prepare(&shared, &work).unwrap();
        assert!(!personal.join("auth.json").exists());
        assert!(!shared.join("auth.json").exists());
    }

    #[test]
    fn linked_credentials_and_wrong_account_links_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("work");
        let shared = tmp.path().join("normal");
        fs::create_dir(&account).unwrap();
        fs::create_dir(&shared).unwrap();
        link_directory(&shared, &account.join("sessions")).unwrap();
        assert!(prepare(&shared, &account).is_err());
        let other = tmp.path().join("other");
        fs::create_dir(&other).unwrap();
        link_directory(&shared, &other.join("auth.json")).unwrap();
        assert!(prepare(&shared, &other).is_err());
        assert!(!other.join("sessions").exists());
    }

    #[test]
    fn existing_entries_and_unexpected_targets_are_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("normal");
        let account = tmp.path().join("work");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&account).unwrap();
        fs::write(account.join("plugins"), b"keep").unwrap();
        assert!(prepare(&shared, &account).is_err());
        assert_eq!(fs::read(account.join("plugins")).unwrap(), b"keep");
        assert!(!account.join("sessions").exists());
        fs::remove_file(account.join("plugins")).unwrap();
        link_directory(&account, &shared.join("skills")).unwrap();
        assert!(prepare(&shared, &account).is_err());
    }

    #[test]
    fn links_to_an_older_normal_home_are_repointed_without_touching_its_data() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("account");
        let old_home = tmp.path().join("inherited-codex");
        let normal = tmp.path().join("normal");
        fs::create_dir_all(old_home.join("sessions")).unwrap();
        fs::write(old_home.join("sessions/history"), b"keep me").unwrap();
        fs::create_dir_all(&account).unwrap();
        prepare(&old_home, &account).unwrap();
        // Tamma now uses the real normal home: the old links must not block the account.
        prepare(&normal, &account).unwrap();
        for name in SHARED {
            assert_eq!(
                fs::canonicalize(account.join(name)).unwrap(),
                fs::canonicalize(normal.join(name)).unwrap()
            );
        }
        assert_eq!(
            fs::read(old_home.join("sessions/history")).unwrap(),
            b"keep me"
        );
        // A user's own link to something else is still refused.
        let other = tmp.path().join("account2");
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        link_directory(&tmp.path().join("elsewhere"), &other.join("skills")).unwrap();
        assert!(prepare(&normal, &other).is_err());
    }

    #[test]
    fn a_conflict_anywhere_leaves_every_link_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("account");
        let old_home = tmp.path().join("inherited-codex");
        let normal = tmp.path().join("normal");
        fs::create_dir_all(&account).unwrap();
        prepare(&old_home, &account).unwrap();
        // `sessions` could be repointed, but `skills` is now a link the user made elsewhere.
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        remove_link(&account.join("skills")).unwrap();
        link_directory(&elsewhere, &account.join("skills")).unwrap();
        assert!(prepare(&normal, &account).is_err());
        assert_eq!(
            fs::canonicalize(account.join("sessions")).unwrap(),
            fs::canonicalize(old_home.join("sessions")).unwrap(),
            "the repointable link was left as it was"
        );
        assert_eq!(
            fs::canonicalize(account.join("skills")).unwrap(),
            fs::canonicalize(&elsewhere).unwrap()
        );
        assert!(!normal.join("sessions").exists());
    }

    #[test]
    fn replaces_empty_local_lock_dirs_and_keeps_models_cache_private() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("normal");
        let account = tmp.path().join("work");
        fs::create_dir_all(account.join("thread-writer-locks")).unwrap();

        prepare(&shared, &account).unwrap();

        assert_eq!(
            fs::canonicalize(account.join("thread-writer-locks")).unwrap(),
            fs::canonicalize(shared.join("thread-writer-locks")).unwrap()
        );
        assert_eq!(
            fs::canonicalize(account.join("archived_sessions")).unwrap(),
            fs::canonicalize(shared.join("archived_sessions")).unwrap()
        );
        // `sqlite` and `mcp-oauth-locks` stay private to each account (not linked).
        assert!(!account.join("sqlite").exists());
        assert!(!account.join("mcp-oauth-locks").exists());

        // A non-empty local lock dir is preserved rather than deleted.
        let busy = tmp.path().join("busy");
        fs::create_dir_all(busy.join("thread-writer-locks")).unwrap();
        fs::write(busy.join("thread-writer-locks").join("busy.lock"), b"held").unwrap();
        prepare(&shared, &busy).unwrap();
        assert!(busy.join("thread-writer-locks").join("busy.lock").is_file());

        // Symlinked `models_cache.json` and `auth.json.lock` are rejected so accounts never share them.
        for private in ["models_cache.json", "auth.json.lock"] {
            let other = tmp.path().join(format!("other-{private}"));
            fs::create_dir(&other).unwrap();
            link_directory(&shared, &other.join(private)).unwrap();
            assert!(
                prepare(&shared, &other).is_err(),
                "{private} must be rejected"
            );
        }
    }
}
