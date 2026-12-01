//! Keep Codex credentials in the account folder and share resumable sessions and extensions.
use crate::error::HubError;
use std::{fs, io, path::Path};

const SHARED: [&str; 3] = ["sessions", "skills", "plugins"];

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
    for name in ["auth.json", "auth.lock"] {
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
    // Leave these private, and only set up sharing for missing entries and our own links.
    let mut links = Vec::new();
    for name in SHARED {
        let target = shared.join(name);
        let link = account.join(name);
        match fs::symlink_metadata(&link) {
            Ok(meta) if meta.is_dir() && !is_directory_link(&meta) => continue,
            Ok(_) if points_to(&link, &target) => {}
            Ok(_) => {
                return Err(HubError::conflict(format!(
                    "The selected Codex folder already contains a different {name} entry"
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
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
        links.push((name, link, target));
    }
    for (name, link, target) in links {
        fs::create_dir_all(&target)?;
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
}
