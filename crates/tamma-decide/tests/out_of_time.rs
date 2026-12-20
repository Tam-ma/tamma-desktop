//! #1008: a check that stops at the walk deadline fails closed, as before, and now also says
//! it ran out of time ([`MatchContext::out_of_time`]), so a refusal it causes can name time
//! instead of the call. A zero walk cap puts the deadline in the past: no sleep, no load.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use tamma_decide::matrix::{
    classify_call_with_map, git_index_may_hold_secrets, shipped_matrix, Classification, CommandMap,
    MatchContext, OutOfTime, ShippedLevels, ToolCall,
};

struct Repo {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

/// A repository whose index holds one file, not a secret.
fn repo() -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(root.join("README.md"), "hi\n").unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "README.md"]] {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(ok.success(), "git {args:?} failed");
    }
    Repo { _tmp: tmp, root }
}

fn ctx(repo: &Repo) -> MatchContext {
    MatchContext::for_run(&repo.root).with_cwd(&repo.root)
}

fn classify(ctx: &MatchContext, command: &str) -> Classification {
    classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

#[test]
fn the_git_index_check_past_its_deadline_fails_closed_and_says_time_ran_out() {
    let repo = repo();
    let with_time = ctx(&repo);
    assert!(!git_index_may_hold_secrets(&repo.root, &with_time));
    assert_eq!(with_time.out_of_time(), None);

    let late = ctx(&repo).with_walk_cap(Duration::ZERO);
    assert!(
        git_index_may_hold_secrets(&repo.root, &late),
        "an index check past its deadline did not fail closed"
    );
    assert_eq!(late.out_of_time(), Some(OutOfTime::GitIndexCheck));
}

#[test]
fn a_git_read_past_its_deadline_is_classified_higher_and_says_time_ran_out() {
    let repo = repo();
    let with_time = ctx(&repo);
    let quiet = classify(&with_time, "git diff --check");
    assert_eq!(with_time.out_of_time(), None, "{quiet:?}");

    let late = ctx(&repo).with_walk_cap(Duration::ZERO);
    let busy = classify(&late, "git diff --check");
    assert!(
        late.out_of_time().is_some(),
        "a classification past its deadline did not say a check ran out of time: {busy:?}"
    );
    assert!(
        busy.level > quiet.level,
        "a check that ran out of time did not fail closed: {} at {} with time, {} at {} without",
        quiet.action_id,
        quiet.level,
        busy.action_id,
        busy.level,
    );
}
