//! Reruns a test binary with a script's kind of short names set in the process environment:
//! `T`, `t` and `D`, as a CI job's `env:` set them (on Windows `T` and `t` name one variable).
//!
//! The classifier reads the environment the agent's shell inherits: a script's own `T=1` is not
//! local when `T` is set there, so the rule fails closed. Its tests must not read that from the
//! process they run in; they list their own environment (`host_disk::hermetic_env`). This rerun
//! shows they do: every other test of the binary must pass the same with the names set.

// A test's own child, never an act Tamma records.
#![allow(clippy::disallowed_types)]

use std::process::Command;

/// The names set, and what they hold.
pub const SHORT_NAMES: [(&str, &str); 3] = [("T", "/tmp/T"), ("t", "/tmp/t"), ("D", "/tmp/D")];

/// Runs this test binary again, all of its tests but `this_test`, with [`SHORT_NAMES`] set in
/// the environment, and fails with the child's output unless every one passes.
pub fn rerun_with_short_names_set(this_test: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--skip", this_test])
        .envs(SHORT_NAMES)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the tests failed with {SHORT_NAMES:?} set in the environment:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
