//! Reruns a test binary with every single-letter name (`a`…`z`, `A`…`Z`) set in the process
//! environment, as a CI job's `env:` set `T`, `t` and `D` (on Windows `T` and `t` name one
//! variable).
//!
//! The classifier reads only the environment its caller says the agent's shell inherits
//! (`MatchContext::with_inherited_env`), never this process's: a script's own `T=1` is local in
//! a test that gives no `T`, whatever the process running the test holds. This rerun shows it:
//! every other test of the binary must pass the same with the names set.

// A test's own child, never an act Tamma records.
#![allow(clippy::disallowed_types)]

use std::process::Command;

/// Runs this test binary again, all of its tests but `this_test`, with every single-letter name
/// set in the environment, and fails with the child's output unless every one passes.
pub fn rerun_with_short_names_set(this_test: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--skip", this_test])
        .envs(
            ('a'..='z')
                .chain('A'..='Z')
                .map(|c| (c.to_string(), format!("/tmp/{c}"))),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the tests failed with single-letter names set in the environment:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
