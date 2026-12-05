use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn interrupted_registry_transaction_leaves_previous_state_readable_and_writable() {
    let tmp = tempfile::tempdir().expect("state directory");
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("state"))).expect("workspace");
    let set_archive = |id: &str| {
        ws.mutate(|m| {
            m.archived_repos.insert(id.into(), tmp.path().into());
            Ok(())
        })
    };
    set_archive("previous").expect("seed");
    let interrupted = catch_unwind(AssertUnwindSafe(|| {
        let _: Result<()> = ws.mutate(|m| {
            m.archived_repos.clear();
            panic!("interrupted before save");
        });
    }));
    assert!(interrupted.is_err());
    assert!(ws.read(|m| m.archived_repos.contains_key("previous")));
    set_archive("next").expect("retry after interruption");
    let reopened = Workspace::open(ws.config().clone()).expect("reopen");
    assert_eq!(
        reopened.read(|m| m.archived_repos.keys().cloned().collect::<Vec<_>>()),
        ["next", "previous"]
    );
}

#[test]
fn interrupted_dependency_hooks_can_be_replaced_and_waiters_can_read_state() {
    use std::sync::Mutex;
    use std::time::Duration;
    fn interrupt<T>(lock: &Mutex<T>) {
        assert!(catch_unwind(AssertUnwindSafe(|| {
            let _guard = lock.lock().expect("uninterrupted lock");
            panic!("interrupted worker");
        }))
        .is_err());
    }

    let tmp = tempfile::tempdir().expect("state directory");
    let ws = Workspace::open(WorkspaceConfig::new(tmp.path().join("state"))).expect("workspace");
    interrupt(&ws.deps_hooks);
    ws.set_deps_hooks(DepsHooks {
        sandbox_write_confined: true,
        ..Default::default()
    });
    assert!(ws.deps_sandbox_write_confined());
    ws.set_deps_hooks(DepsHooks::default());
    assert!(!ws.deps_sandbox_write_confined());
    interrupt(&ws.running_deps_installs);
    interrupt(&ws.running_setups);
    interrupt(&ws.deps_done.0);
    ws.stop_setup("absent");
    assert!(matches!(
        ws.wait_for_pending_deps_install("absent", Duration::ZERO),
        Err(GitError::NotFound(_))
    ));
}

#[test]
fn registry_files_require_a_named_destination_and_clean_failed_replacements() {
    use std::path::Path;
    let dir = tempfile::tempdir().expect("temporary state");
    let destination = dir.path().join("occupied");
    std::fs::create_dir(&destination).expect("directory at the expected file");
    let manifest = Manifest::default();
    let hooks = crate::secret_hook::Store::default();
    for err in [
        manifest
            .save(Path::new(""))
            .expect_err("empty manifest path"),
        hooks
            .save(Path::new(""))
            .expect_err("empty hook store path"),
    ] {
        assert!(matches!(err, GitError::Registry(_)));
    }
    for err in [
        manifest
            .save(&destination)
            .expect_err("occupied manifest path"),
        hooks
            .save(&destination)
            .expect_err("occupied hook store path"),
    ] {
        assert!(matches!(err, GitError::Io(_)));
    }
    let contents: Vec<_> = std::fs::read_dir(dir.path())
        .expect("state directory")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(contents, [destination]);
}
