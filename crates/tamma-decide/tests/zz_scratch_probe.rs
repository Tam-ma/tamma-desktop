//! Scratch probe for #934 (not for merge): prints levels and action names only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]
use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{
    classify_call_with_map, shell_git_writes, shipped_matrix, InheritedEnv, MatchContext,
    ShippedLevels, ToolCall,
};

#[test]
fn probe() {
    let tmp = tempfile::tempdir().unwrap();
    let run = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(run.join("notes.md"), "note\n").unwrap();
    for (label, env) in [
        ("empty", InheritedEnv::empty_known()),
        ("G=git", InheritedEnv::from_vars([("G", "git")])),
    ] {
        let w = shell_git_writes("$G commit -m x", &run, &env);
        println!("PROBE writes {label}: {:?}", w.map(|v| v.len()));
    }
    let map = everyday_fixture_map(shipped_matrix());
    for command in [
        "LAUNCH_ONLY_NOTE=notes.md; cat \"$LAUNCH_ONLY_NOTE\"",
        "cat notes.md",
    ] {
        let ctx = MatchContext::for_run(&run)
            .with_inherited_env(InheritedEnv::empty_known())
            .with_log_fallbacks(false);
        let c = classify_call_with_map(
            shipped_matrix(),
            &ctx,
            &ToolCall::Bash {
                command: command.to_owned(),
            },
            &map,
            &ShippedLevels,
        );
        println!(
            "PROBE classify {command:?}: level={} action={} by={:?} parts={:?}",
            c.level,
            c.action_id,
            c.matched_by,
            c.part_decisions
                .iter()
                .map(|p| (p.command.clone(), p.action_id.clone(), p.level))
                .collect::<Vec<_>>()
        );
    }
}
