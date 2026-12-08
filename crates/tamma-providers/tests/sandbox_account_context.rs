//! Exercise the account sandbox with the same two executable entry points as the daemon.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::sync::Arc;
use tamma_providers::sandbox::{CommandSandbox, PreparedTurnSandbox, TurnSandboxController};
use tamma_sandbox::{probe, SandboxConfig};

fn main() {
    use tamma_providers::sandbox::{exec_main, EXEC_MARKER};
    let mode = std::env::args_os().nth(1);
    if mode.as_deref() == Some(std::ffi::OsStr::new(EXEC_MARKER)) {
        std::process::exit(exec_main());
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new(probe::MARKER)) {
        std::process::exit(probe::main());
    }
    // The sandbox's own entry points come first: their arguments are never a list request.
    if answered_a_list_request("sandbox_context_reaches_the_next_account_attempt") {
        return;
    }
    sandbox_context_reaches_the_next_account_attempt();
}

/// cargo-nextest asks a test binary for its tests with `--list` before running them, then runs
/// each by name. This binary holds one test, so it answers the way libtest would and runs the
/// test only when not listing (a list request that ran the test would print free text, which
/// nextest refuses).
fn answered_a_list_request(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        println!("{name}: test");
    }
    true
}

fn sandbox_context_reaches_the_next_account_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let state = home.join("state");
    let run = state.join("worktree");
    let scratch = state.join("scratch");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let probe = std::env::current_exe().unwrap().canonicalize().unwrap();
    let controller = Arc::new(TurnSandboxController::new());
    assert!(controller.receipt().is_none());
    let config = SandboxConfig {
        probe: probe.clone(),
        state_root: state.clone(),
        home: home.clone(),
    };
    let expected = tamma_sandbox::Sandbox::start(&config);
    let sandbox = match CommandSandbox::start(config) {
        Ok(sandbox) => Arc::new(sandbox),
        Err(reason) => {
            // Hosts without an available backend cannot prepare an account.
            assert_eq!(expected.unwrap_err().code(), reason.code());
            assert!(controller.take_prepared().is_none());
            eprintln!("sandbox startup unavailable on this host ({reason})");
            return;
        }
    };
    assert_eq!(sandbox.kind(), expected.unwrap().kind());
    assert_eq!(sandbox.probe(), probe);
    assert_eq!(sandbox.state_root(), state);
    assert_eq!(sandbox.home(), home);
    let (policy, read_only) = sandbox.build_policy(&run, &scratch).unwrap();
    let verified = sandbox.verify_turn(&policy);
    if cfg!(not(unix)) {
        assert_eq!(
            verified.unwrap_err(),
            tamma_sandbox::Unavailable::UnsupportedOs
        );
        return;
    }
    let receipt = verified.unwrap();
    assert_eq!(receipt.backend(), sandbox.kind());
    let id = receipt.spawn_id().to_owned();
    controller.set_prepared(PreparedTurnSandbox {
        sandbox,
        policy,
        read_only,
        receipt,
        local_server: false,
    });
    let attempt = controller.take_prepared().unwrap();
    assert_eq!(attempt.receipt.spawn_id(), id);
    assert_eq!(attempt.policy.run_root(), run);
    let launcher = attempt
        .sandbox
        .prepare_launcher(&attempt.policy, &attempt.read_only, None, false)
        .unwrap();
    let paths = [
        launcher.script_path(),
        launcher.failure_marker(),
        launcher.seen_marker(),
        launcher.pgids_dir(),
    ]
    .map(std::path::Path::to_path_buf);
    assert!(paths[0].is_file());
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"");
    assert_eq!(std::fs::read(&paths[2]).unwrap(), b"");
    assert!(paths[3].is_dir());
    let active = controller.activate(
        attempt.receipt,
        paths[1].clone(),
        Some(launcher.failure_marker_id()),
        paths[2].clone(),
        Some(launcher.seen_marker_id()),
        launcher.seen_nonce().to_owned(),
    );
    let execution = tamma_providers::driver::TurnExecutionContext::new(Arc::new(
        tamma_providers::driver::CollectingSink::new(),
    ))
    .with_sandbox_controller(controller.clone());
    assert!(!execution.sandbox_verified());
    for args in [
        &["/bin/echo", "sample"][..],
        &["echo", "sample"],
        &["echo sample"],
    ] {
        let output = std::process::Command::new(launcher.script_path())
            .args(args)
            .current_dir(&run)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?} returned {}",
            output.status
        );
        assert_eq!(output.stdout, b"sample\n");
        assert!(execution.sandbox_verified());
        assert_eq!(controller.receipt().unwrap().spawn_id(), id);
    }
    drop(active);
    assert!(!execution.sandbox_verified());
    assert!(controller.receipt().is_none());
    drop(launcher);
    assert!(paths.iter().all(|p| !p.exists()));
    assert!(controller.take_prepared().is_none());
}
