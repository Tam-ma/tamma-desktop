#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::io::{ErrorKind, Read};
use tamma_core::private_dir::{
    ensure_private_dir, list_real_child_names, open_regular_nofollow, remove_private_dir,
    PrivateDirGuard,
};

#[test]
fn guarded_work_folder_publishes_its_children_and_cleans_up_on_drop() {
    let base = tempfile::tempdir().unwrap();
    let parent = ensure_private_dir(base.path(), &["work", "jobs"]).unwrap();
    let guard = PrivateDirGuard::create_new(&parent, "job").unwrap();
    assert!(PrivateDirGuard::create_new(&parent, "job").is_err());
    assert_eq!(list_real_child_names(&parent, &[]).unwrap(), ["job"]);
    let nested = guard.path().join("notes");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("output");
    std::fs::write(&file, "complete").unwrap();
    let mut text = String::new();
    open_regular_nofollow(&file)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "complete");
    assert!(open_regular_nofollow(&nested).is_err());
    drop(guard);
    assert!(list_real_child_names(&parent, &[]).unwrap().is_empty());
    remove_private_dir(base.path(), &["work", "missing"]).unwrap();
    remove_private_dir(base.path(), &["work"]).unwrap();
    assert!(!parent.exists());
}

#[test]
fn invalid_components_return_input_errors_without_creating_a_folder() {
    let root = tempfile::tempdir().unwrap();
    for name in ["", ".", "two/segments"] {
        let parts = [name];
        assert_eq!(
            ensure_private_dir(root.path(), &parts).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            remove_private_dir(root.path(), &parts).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            list_real_child_names(root.path(), &parts)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            PrivateDirGuard::create_new(root.path(), name)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
    }
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[test]
fn a_failed_seal_hook_can_be_retried_then_guards_unregister_normally() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tamma_core::agent_pids::AgentPidRegistry;
    let registry = AgentPidRegistry::new();
    let fail = Arc::new(AtomicBool::new(true));
    let switch = fail.clone();
    registry.set_seal_hook(move || {
        assert!(
            !switch.swap(false, Ordering::SeqCst),
            "simulated interrupted seal hook"
        );
        Ok(())
    });
    let first = registry.clone();
    assert!(std::thread::spawn(move || first.ensure_sealed())
        .join()
        .is_err());
    registry.ensure_sealed().unwrap();
    let guard = registry.register(1234);
    assert!(registry.snapshot().contains(&guard.pid()));
    drop(guard);
    assert!(registry.snapshot().is_empty());
}

#[test]
fn unattended_init_preserves_a_file_blocking_the_requested_folder() {
    use tamma_core::unattended::{init, Refusal};
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("notes");
    std::fs::write(&file, b"unchanged").unwrap();
    let requested = file.join("workspace");
    let error = init(Some(&requested)).unwrap_err();
    assert!(matches!(&error, Refusal::Io(message) if !message.is_empty()));
    assert!(error
        .to_string()
        .starts_with("cannot use the unattended marker:"));
    assert_eq!(std::fs::read(file).unwrap(), b"unchanged");
}

#[test]
fn tool_install_folders_prefer_the_platform_home_and_fall_back_when_blank() {
    use tamma_core::tool_path::install_dirs;
    let root = tempfile::tempdir().unwrap();
    let unix = root.path().join("unix-profile");
    let windows = root.path().join("windows-profile");
    for (platform, home, profile, expected) in [
        (false, Some(&unix), Some(&windows), &unix),
        (true, Some(&unix), Some(&windows), &windows),
        (false, None, Some(&windows), &windows),
        (true, Some(&unix), None, &unix),
    ] {
        let dirs = install_dirs(
            &|key| match key {
                "HOME" => Some(home.map_or(" ", |p| p.to_str().unwrap()).into()),
                "USERPROFILE" => Some(profile.map_or(" ", |p| p.to_str().unwrap()).into()),
                _ => None,
            },
            platform,
        );
        assert!(
            dirs.contains(&expected.join(".cargo").join("bin")),
            "{dirs:?}"
        );
        let other = if expected == &unix { &windows } else { &unix };
        assert!(!dirs.iter().any(|p| p.starts_with(other)));
    }
}

#[test]
fn a_seal_write_failure_preserves_the_marker_for_retry() {
    use tamma_core::unattended::{init, seal, MARKER_FILE, SEALED_FILE};
    let dir = tempfile::tempdir().unwrap();
    let home = init(Some(&dir.path().join("state"))).unwrap();
    let marker = std::fs::read(home.join(MARKER_FILE)).unwrap();
    let destination = home.join(SEALED_FILE);
    std::fs::create_dir(&destination).unwrap();
    assert!(seal(&home).is_err());
    assert_eq!(std::fs::read(home.join(MARKER_FILE)).unwrap(), marker);
    std::fs::remove_dir(&destination).unwrap();
    seal(&home).unwrap();
    assert!(destination.is_file());
    assert!(!home.join(MARKER_FILE).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn an_unattended_folder_with_a_non_utf8_name_never_publishes_a_partial_marker() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    use tamma_core::unattended::{check, init, Refusal};
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join(OsStr::from_bytes(b"kit-\xff"));
    std::fs::create_dir(&folder).unwrap();
    assert!(matches!(init(Some(&folder)), Err(Refusal::Io(_))));
    assert_eq!(folder.read_dir().unwrap().count(), 0);
    assert_eq!(check(&folder), Err(Refusal::NotMarked));
}
