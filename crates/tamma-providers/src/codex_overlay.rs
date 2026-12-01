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

    // Check all conflicts before adding any links to an existing signed-in directory.
    for name in SHARED {
        let target = shared.join(name);
        let link = account.join(name);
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
        match fs::symlink_metadata(&link) {
            Ok(_) if tamma_core::paths::canonicalize(&link).is_ok_and(|p| p == target) => {}
            Ok(_) => {
                return Err(HubError::conflict(format!(
                    "The selected Codex folder already contains a different {name} entry"
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    for name in SHARED {
        let target = shared.join(name);
        fs::create_dir_all(&target)?;
        let link = account.join(name);
        if let Err(e) = link_directory(&target, &link) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(HubError::invalid(format!(
                    "Cannot share the Codex {name} folder: {e}"
                )));
            }
        }
        if tamma_core::paths::canonicalize(&link)? != target {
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
