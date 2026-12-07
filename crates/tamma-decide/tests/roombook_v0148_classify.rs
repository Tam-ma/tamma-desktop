//! Benchmark run v0.1.48 `roombook-move`: a local server the run's tests started, classified by
//! the command map alone, laid out as the run's folders were (the worktree and the scratch
//! folder, `TMPDIR`, both under Tamma's data home).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use tamma_decide::matrix::{
    classify_call, shipped_matrix, MatchContext, ToolCall, DIAL_DEFAULT_V2,
};

/// Item 3, seq 2507 (23:03:45, implement-feature green-5): `npm run test`, whose tests start a
/// local server, asked a person as `net.listen.local` at level 80 (reasonCode `dial`), and the
/// run then spent a one-use ticket (`ACT.SANDBOX.LOOSENED`, five times in the run). The default
/// dial is 75, so a local server must not sit above it: the owner's 2026-12-06 ruling is that a
/// run's own local servers are never asked (`shell.run.local`, 40).
#[test]
fn local_servers_are_within_the_default_dial() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = home.join(".tamma-bench/h/u1");
    let wt = state.join("worktrees/aa001d4d8ee138ec/wf-01a24d75");
    let scratch = state.join("worktrees/scratch/01a24d7a-5ce2");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let ctx = MatchContext::for_run(&wt)
        .with_cwd(&wt)
        .with_home_dir(&home)
        .with_state_root(&state)
        .with_scratch_root(&scratch)
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    let c = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::ActionId {
            id: "net.listen.local".into(),
        },
    );
    assert_eq!(c.action_id, "net.listen.local");
    assert!(
        c.level <= DIAL_DEFAULT_V2,
        "net.listen.local is level {} and the default dial is {DIAL_DEFAULT_V2}: a local server asks",
        c.level
    );
}
