//! The context a classification test starts from (#1008). These tests check what a line is
//! classified as, not how fast: every walk and git read gets the most time a test may give, so a
//! loaded test machine never changes the answer. Shipped builds keep their 150 ms deadline (the
//! setter exists only with the `test-fixtures` feature). A test about the deadline itself builds
//! its own context.
#![allow(dead_code)]

use std::path::PathBuf;
use std::time::Duration;

use tamma_decide::matrix::MatchContext;

/// The walk budget of every context here.
pub const TEST_WALK_BUDGET: Duration = Duration::from_secs(600);

/// [`MatchContext::for_run`], with [`TEST_WALK_BUDGET`] and a known-empty inherited environment.
pub fn for_run(run_root: impl Into<PathBuf>) -> MatchContext {
    MatchContext::for_run(run_root)
        .with_walk_budget(TEST_WALK_BUDGET)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
}

/// [`MatchContext::default`], with [`TEST_WALK_BUDGET`] and a known-empty inherited environment.
pub fn default_ctx() -> MatchContext {
    MatchContext::default()
        .with_walk_budget(TEST_WALK_BUDGET)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
}
