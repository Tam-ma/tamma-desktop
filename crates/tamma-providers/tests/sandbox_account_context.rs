//! Exercise the account sandbox with the same two executable entry points as the daemon.
#![allow(clippy::unwrap_used)]
use std::sync::Arc;
use tamma_providers::sandbox::{CommandSandbox, PreparedTurnSandbox, TurnSandboxController};
use tamma_sandbox::{probe, SandboxConfig};

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(probe::MARKER)) {
        std::process::exit(probe::main());
    }
    sandbox_context_reaches_the_next_account_attempt();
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
    let controller = TurnSandboxController::new();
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
    });
    let attempt = controller.take_prepared().unwrap();
    assert_eq!(attempt.receipt.spawn_id(), id);
    assert_eq!(attempt.policy.run_root(), run);
    assert!(controller.take_prepared().is_none());
}
