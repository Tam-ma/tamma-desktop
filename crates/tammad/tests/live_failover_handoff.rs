//! Live failover e2e (#525): a real `tammad` and real Claude Code accounts. When account A runs
//! out of usage, account B takes the same thread over, in the same worktree, knowing what came
//! before.
//!
//! It spends real usage, so it runs only when asked. Without these variables it prints why and
//! passes:
//! - `TAMMA_E2E_FAILOVER=1`
//! - `TAMMA_E2E_TAMMAD=<path to tammad>`, the build under test
//! - `TAMMA_E2E_ACCOUNT_A=<a signed-in Claude config folder>`, e.g. `~/.claude-a`
//! - account B, one or more of: `TAMMA_E2E_ACCOUNT_B=<a second signed-in Claude config folder>`;
//!   `TAMMA_E2E_OPENCODE_BIN=<opencode>` with `TAMMA_E2E_OPENCODE_MODEL`;
//!   `TAMMA_E2E_CODEX_BIN=<codex>` with `TAMMA_E2E_CODEX_MODEL` (and `TAMMA_E2E_CODEX_HOME`,
//!   default `~/.codex`). S1 and S3 use the first of these; S4 runs once per B.
//!
//! Optional:
//! - `TAMMA_E2E_CLAUDE_BIN` (default `claude`)
//! - `TAMMA_E2E_MODEL` (default `haiku`)
//! - `TAMMA_E2E_SCENARIOS` (default `S1,S3,S4`)
//! - `TAMMA_E2E_EXPECT=v0.1.44`: S3 asserts the known gap (the turn stops and waits for a
//!   person) instead of the fix
//! - `TAMMA_E2E_WORKDIR` (default the system temp folder)
//!
//! How "out of usage" is forced: account A's program is a small wrapper around the real
//! `claude`. It passes every call through until the test drops a trip file. Then its next turn
//! answers with Claude's own limit notice, either before starting (`start`) or after the
//! first tool has run (`mid`, in which case the real CLI is stopped). Account B's wrapper only
//! copies what Tamma sends it to a log, so the test sees exactly what B was told without
//! reading any transcript.
//!
//! Each scenario gets its own daemon and Tamma folder. Nothing is read from any account's
//! `projects/` folder. The real CLIs still write their own session files in the account
//! folders, as any use of those accounts does.
//!
//! - S1: a thread turn on A, then A is out at the start of the next turn. B finishes it with
//!   the thread's earlier turn handed over in full.
//! - S3: A is cut off after a tool ran. With the fix, B continues the same task in the same
//!   worktree and is told what A did. On v0.1.44 the turn stops and waits for a person.
//! - S4: S1 with B on the same provider (no `--resume` of A's session), and with B on OpenCode
//!   when it is set up.
#![allow(clippy::disallowed_types)]

// The rig wraps each provider in a /bin/sh script, so the e2e itself is Unix-only.
#[cfg(unix)]
#[path = "live_failover_handoff/e2e.rs"]
mod e2e;

fn main() {
    if answered_a_list_request("live_failover_handoff") {
        return;
    }
    #[cfg(unix)]
    e2e::main();
    #[cfg(not(unix))]
    println!("live_failover_handoff: skipped (the e2e rig is Unix-only)");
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
