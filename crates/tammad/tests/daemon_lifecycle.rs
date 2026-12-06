#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{client, Home, WAIT};
use serde_json::json;
use tammad::{StartError, UserSessionSecret};

#[tokio::test]
async fn a_desktop_daemon_can_drain_without_releasing_the_instance_lock() {
    let home = Home::new();
    let cfg = home
        .config()
        .with_desktop_child(true)
        .with_lock_held_after_drain();
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let s = c.call("daemon.status", json!({})).await.unwrap();
    assert_eq!(s["desktop_child"], true);
    assert!(s["parent_alive"].is_null());
    daemon.shutdown_token().cancel();
    let lock = tokio::time::timeout(WAIT, daemon.wait_holding_lock())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        tammad::start(home.config()).await,
        Err(StartError::AlreadyRunning { .. })
    ));
    lock.release();
    assert!(tammad::lock::read_pid_info(&home.root).is_none());
    home.start().await.shutdown().await;
}

#[test]
fn capability_input_bounds_are_checked_before_authentication() {
    for size in [32, 256] {
        let input = "z".repeat(size);
        let cap = UserSessionSecret::from_raw(&format!(" {input}\n")).unwrap();
        assert!(cap.verifies(&input));
        assert!(!cap.verifies(&"x".repeat(size)));
        assert!(!format!("{cap:?}").contains(&input));
    }
    for raw in [
        String::new(),
        "x".repeat(31),
        "x".repeat(257),
        format!("{}!", "a".repeat(31)),
        "é".repeat(32),
    ] {
        assert!(UserSessionSecret::from_raw(&raw).is_err());
    }
}

#[test]
fn cli_resolution_and_mcp_arguments_follow_the_selected_installation() {
    let home = Home::new();
    let dir = home.dir.path().join("installation with spaces");
    std::fs::create_dir(&dir).unwrap();
    let cli = dir.join(format!("tamma{}", std::env::consts::EXE_SUFFIX));
    let daemon = dir.join(format!("tammad{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(tammad::resolve_tamma_cli(None, None), None);
    assert_eq!(tammad::resolve_tamma_cli(None, Some(daemon.clone())), None);
    std::fs::write(&cli, "").unwrap();
    for exe in [daemon, cli.clone()] {
        assert_eq!(
            tammad::resolve_tamma_cli(Some("".into()), Some(exe)),
            Some(cli.clone())
        );
    }
    let chosen = dir.join("other-cli");
    assert_eq!(
        tammad::resolve_tamma_cli(Some(chosen.clone().into_os_string()), Some(cli)),
        Some(chosen.clone())
    );
    let spec = tammad::tamma_mcp_spec(&chosen, &home.root);
    assert_eq!(spec.command, chosen.to_str().unwrap());
    assert_eq!(
        spec.args,
        [
            "--home",
            home.root.path().to_str().unwrap(),
            "--no-bootstrap",
            "mcp"
        ]
    );
    assert_eq!(
        spec.env
            .get(tamma_core::AGENT_SESSION_ENV)
            .map(String::as_str),
        Some("1")
    );
}

#[cfg(unix)]
#[test]
fn rejected_parent_pipes_have_specific_diagnostic_reasons() {
    use tammad::parent_pipe::{adopt, BadPipe};
    let explain = |error| match error {
        BadPipe::NotANumber => "not a descriptor number",
        BadPipe::StandardStream => "a standard stream",
        BadPipe::NotOpen => "not open",
        BadPipe::NotAPipe => "not a pipe",
        BadPipe::NotReadOnly => "not a read-only end",
        BadPipe::NonBlocking => "non-blocking",
        BadPipe::CloseOnExecFailed => "cannot be made close-on-exec",
    };
    for error in [
        BadPipe::NotANumber,
        BadPipe::StandardStream,
        BadPipe::NotOpen,
        BadPipe::NotAPipe,
        BadPipe::NotReadOnly,
        BadPipe::NonBlocking,
        BadPipe::CloseOnExecFailed,
    ] {
        assert_eq!(error.reason(), explain(error));
    }
    for (input, error) in [("abc", BadPipe::NotANumber), ("2", BadPipe::StandardStream)] {
        assert_eq!(adopt(input).unwrap_err(), error);
    }
}

#[cfg(windows)]
#[test]
fn child_processes_only_inherit_standard_handles_when_requested() {
    use std::os::windows::io::AsRawHandle;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE_FLAG_INHERIT,
    };

    const CHILD: &str = "TAMMA_TEST_INHERIT_HANDLES";
    if std::env::var_os(CHILD).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_processes_only_inherit_standard_handles_when_requested",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        // SAFETY: these are the live standard handles of this isolated child.
        assert_ne!(
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) },
            0
        );
    }
    tammad::win_std_handles::stop_implicit_inheritance();
    for handle in handles {
        let mut flags = 0;
        // SAFETY: the standard handle is live and flags points to a writable DWORD.
        assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
    }
}

#[tokio::test]
async fn tool_refresh_reports_the_bootstrap_path_without_an_installed_cache() {
    // The library entry point doesn't install the process-wide cache used by the desktop binary.
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for force in [false, true] {
        let result = c
            .call("provider.tools.refresh", json!({"force": force}))
            .await
            .unwrap();
        assert_eq!(result["refreshed"], false);
        assert_eq!(result["changed"], false);
    }
    daemon.shutdown().await;
}

#[test]
fn version_and_invalid_invocations_leave_the_state_directory_absent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("uncreated");
    let invoke = |arg: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_tammad"))
            .env(tamma_core::paths::TAMMA_HOME_ENV, &root)
            .arg(arg)
            .output()
            .unwrap()
    };
    for flag in ["-V", "--version"] {
        let out = invoke(flag);
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            concat!("tammad ", env!("CARGO_PKG_VERSION"))
        );
    }
    for arg in [
        "-h",
        "--help",
        "--home",
        "--consent-executable",
        "--experimental",
        "--unknown",
    ] {
        let out = invoke(arg);
        assert_eq!(out.status.code(), Some(64));
        assert!(String::from_utf8(out.stderr)
            .unwrap()
            .contains("usage: tammad"));
    }
    assert!(!root.exists());
}
