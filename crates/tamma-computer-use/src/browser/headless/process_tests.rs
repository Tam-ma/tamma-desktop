use super::*;

// A short-lived external program exercises the child guard without starting a browser.
fn exiting_binary() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("System32/where.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/usr/bin/false")
    }
}

#[test]
fn startup_errors_return_actionable_diagnostics_and_no_tab() {
    let dir = tempfile::tempdir().unwrap();
    let profile = super::super::profile::ProfileHandle {
        dir: dir.path().to_owned(),
        kind: ProfileKind::Ephemeral,
        profile_id: "test".into(),
        open_id: "test".into(),
    };
    let target = TabTarget::Profile(&profile);
    let absent = HeadlessChromiumBackend::with_binary(Some(dir.path().join("absent")));
    assert_eq!(absent.kind(), BackendKind::HeadlessChromium);
    assert!(absent
        .open_tab(target)
        .unwrap_err()
        .message
        .contains("no Chromium"));
    let backend = HeadlessChromiumBackend::with_binary(Some(exiting_binary()));
    let error = backend.open_tab(target).unwrap_err();
    assert_eq!(error.data.unwrap()["browser_launch_failed"], true);
    assert!(error.message.contains("exited"));
    assert!(backend
        .open_tab(TabTarget::External { tab_id: "tab" })
        .unwrap_err()
        .message
        .contains("external tab"));
    let timeout = StartupFailure::TimedOut {
        stderr: "fixture diagnostic".into(),
    }
    .into_error();
    assert!(timeout.message.contains("timed out"));
    assert_eq!(timeout.data.unwrap()["stderr_tail"], "fixture diagnostic");
}
