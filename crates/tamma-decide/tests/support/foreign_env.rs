//! Reruns a test binary with every single-letter name (`a`–`z`, `A`–`Z`) set in the process
//! environment, as a CI job's `env:` may set `T` (on Windows `T` and `t` name one variable).
//!
//! The classifier reads the environment the agent's shell inherits: a script's own `T=1` is not
//! local when `T` is set there, so the rule fails closed. Its tests must not read that from the
//! process they run in; they list their own environment (`host_disk::hermetic_env`). This rerun
//! shows they do: every other test of the binary must pass the same with the names set.

// A test's own child, never an act Tamma records.
#![allow(clippy::disallowed_types, clippy::unwrap_used)]

use std::process::Command;

/// Every single-letter name, each holding a path, as a script's own variable might.
pub fn short_names() -> Vec<(String, String)> {
    ('a'..='z')
        .chain('A'..='Z')
        .map(|c| (c.to_string(), format!("/tmp/{c}")))
        .collect()
}

/// Runs this test binary again, all of its tests but `this_test`, with [`short_names`] set in
/// the environment, and fails with the child's output unless every one passes.
pub fn rerun_with_short_names_set(this_test: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--skip", this_test])
        .envs(short_names())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the tests failed with every single-letter name set in the environment:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
