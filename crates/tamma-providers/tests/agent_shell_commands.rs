//! An agent's shell commands must run inside Tamma's command sandbox and return their output.
//!
//! Drives the real per-turn `CLAUDE_CODE_SHELL_PREFIX` launcher script, which re-executes this
//! binary as `tamma-sandbox-exec` (the daemon's entry point) under the host's OS sandbox.
//!
//! Regression for v0.1.40/v0.1.41 on macOS: every agent Bash call exited 1 with no output.
//! Claude Code hands the prefix one string that starts with `source <shell snapshot> || true`
//! and ends with `pwd -P >| <tmpdir>/claude-*-cwd`. The launcher ran it with POSIX `/bin/sh`,
//! where a failing `source` is fatal, and the default `/tmp` cwd file is not writable inside
//! the sandbox.
//!
//! Set `TAMMA_E2E_CLAUDE=1` to also run a real Claude Code turn through the launcher, and
//! `TAMMA_E2E_TAMMAD=<path>` to confine commands with a built `tammad` instead of this binary.
//!
//! On Windows agent commands run without an OS sandbox: that is asserted, never skipped.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

#[cfg(unix)]
#[path = "agent_shell_commands/unix.rs"]
mod unix;

fn main() {
    // The sandbox re-runs this binary as its exec and probe entry points first; those
    // arguments are never a list request (a command such as `git branch --list` can follow the
    // exec marker), so each platform's `main` checks for them before
    // [`answered_a_list_request`].
    #[cfg(unix)]
    unix::main();
    #[cfg(windows)]
    windows::main();
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;

    use tamma_providers::sandbox::CommandSandbox;
    use tamma_sandbox::{probe, LocalServerReach, SandboxConfig, Unavailable};

    /// Windows: agent commands have no OS sandbox. The backend reports that local servers have
    /// nothing to change (`Unsupported`), and a turn gets no confined check and no launcher, so
    /// nothing a turn runs is described as sandboxed. Isolation from Tamma's own services here
    /// rests on their secrets (`governance_access`, `lifecycle`, `juice::oauth`, `github_app`,
    /// and the browser's pipe in `headless_pipe`).
    pub fn main() {
        if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(probe::MARKER)) {
            std::process::exit(probe::main());
        }
        if crate::answered_a_list_request("agent_shell_commands") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let state = home.join(".tamma");
        let run = home.join("project");
        let scratch = state.join("scratch");
        for d in [&run, &scratch] {
            std::fs::create_dir_all(d).unwrap();
        }
        let config = SandboxConfig {
            probe: std::env::current_exe().unwrap(),
            state_root: state,
            home,
        };
        let sandbox = match CommandSandbox::start(config) {
            Ok(sandbox) => sandbox,
            Err(reason) => {
                // CI requires the backend, so the checks below can't be skipped there.
                assert!(
                    std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_none_or(|v| v != "1"),
                    "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox backend: {reason}"
                );
                // No backend at all: commands run unconfined, which is the claim.
                println!(
                    "agent_shell_commands: no sandbox backend ({reason}); commands unconfined"
                );
                return;
            }
        };
        assert_eq!(sandbox.local_server(), LocalServerReach::Unsupported);
        let (policy, read_only) = sandbox.build_policy(&run, &scratch).unwrap();
        assert!(matches!(
            sandbox.verify_turn(&policy),
            Err(Unavailable::UnsupportedOs)
        ));
        assert!(matches!(
            sandbox.prepare_launcher(&policy, &read_only, None, true),
            Err(Unavailable::UnsupportedOs)
        ));
        println!("agent_shell_commands: windows commands have no OS sandbox: ok");
    }
}

/// cargo-nextest asks a test binary for its tests with `--list` before running them, then runs
/// each by name. This binary holds one test, so it answers the way libtest would and runs the
/// test only when not listing (a list request that ran the test would print free text, which
/// nextest refuses).
pub(crate) fn answered_a_list_request(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        println!("{name}: test");
    }
    true
}
