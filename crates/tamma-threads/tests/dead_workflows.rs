//! Regression test for Claim 4: dead YAML workflows and unused workflow pins are removed.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{ok, Fx};
use serde_json::json;

#[test]
fn dead_yaml_workflows_and_pins_are_removed() {
    let fx = Fx::new();
    let t = fx.threads();
    let repo = fx.repo_str();

    let resolved = ok(&t, "config.resolve", json!({"repo_path": repo}));
    let workflows = resolved["value"].get("workflows");
    assert!(
        workflows.is_none() || workflows == Some(&json!({})),
        "dead builtin YAML workflows should be removed from config.resolve, found: {workflows:?}"
    );

    // Attempting to pin a dead YAML workflow via thread.create must be rejected.
    let res = t.call(
        "thread.create",
        "test",
        json!({"title": "Dead workflow", "repo_path": repo, "workflow": "adl-full"}),
    );
    assert!(
        res.is_err(),
        "thread.create should reject removed dead `workflow` pin field, got: {res:?}"
    );
}
