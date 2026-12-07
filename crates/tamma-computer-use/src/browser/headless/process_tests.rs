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

/// A stand-in browser that writes a mark to stderr, keeps its debugging pipe open and never
/// answers on it.
fn silent_browser() -> (PathBuf, Vec<String>) {
    #[cfg(windows)]
    {
        let powershell = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        // The pipe switch Tamma appends lands in the trailing comment.
        // Straight to the stderr handle: PowerShell's `[Console]::Error` writer may hold the
        // text until the process exits, and this one keeps running.
        let script = "$e = [Console]::OpenStandardError(); \
                      $b = [Text.Encoding]::ASCII.GetBytes('silent-mark'); \
                      $e.Write($b, 0, $b.Length); $e.Flush(); Start-Sleep 30; #";
        let args = ["-NoProfile", "-NonInteractive", "-Command", script];
        (powershell, args.map(String::from).to_vec())
    }
    #[cfg(not(windows))]
    {
        let args = ["-c", "echo silent-mark >&2; exec sleep 30"];
        (PathBuf::from("/bin/sh"), args.map(String::from).to_vec())
    }
}

#[test]
fn a_browser_that_runs_but_never_answers_times_out_with_its_stderr() {
    let (bin, args) = silent_browser();
    let (mut guard, mut cdp) = ChromeProcessGuard::spawn(&bin, &args).unwrap();
    // PowerShell can take seconds to start on a busy Windows runner: wait long enough for its
    // mark (it still sleeps 30 s, so it never answers).
    let wait = Duration::from_millis(if cfg!(windows) { 10_000 } else { 1500 });
    let failure = wait_until_cdp_answers(&mut guard, &mut cdp, wait);
    match failure {
        Err(StartupFailure::TimedOut { stderr }) => {
            assert!(stderr.contains("silent-mark"), "{stderr}");
        }
        Err(StartupFailure::Exited { status, stderr }) => panic!("exited {status}: {stderr}"),
        Ok(()) => panic!("a silent browser answered"),
    }
}

#[test]
fn a_browser_that_is_not_there_fails_to_launch() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("not-executable");
    std::fs::write(&plain, "#!/bin/sh\n").unwrap();
    // A plain file runs on Windows only as `.exe`; this one has no extension and is not one.
    let absent = [dir.path().join("absent"), plain, dir.path().to_owned()];
    for bin in absent {
        let error = ChromeProcessGuard::spawn(&bin, &[])
            .map(|_| ())
            .unwrap_err();
        assert!(
            error.message.contains("failed to launch"),
            "{bin:?}: {}",
            error.message
        );
        assert_eq!(error.data.unwrap()["browser_launch_failed"], true);
    }
}
