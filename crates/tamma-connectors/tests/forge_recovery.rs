//! The workflow engine can lose its connection after the forge has already applied a change.
#![allow(clippy::unwrap_used)]
mod common;
use common::{Fx, GH_TOKEN_A};
use serde_json::{json, Value};

const REPO: &str = "team/app";
const HEAD: &str = "1111111111111111111111111111111111111111";

fn project() -> Fx {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.fake.gh_set_branch(REPO, "main", &"0".repeat(40));
    fx.fake.gh_set_branch(REPO, "fix", HEAD);
    fx
}

fn create() -> Value {
    json!({"repo":REPO,"head":"fix","base":"main","title":"Fix","command_id":"open-1"})
}

fn merge(number: u64) -> Value {
    json!({"repo":REPO,"number":number,"expected_head_sha":HEAD,"command_id":"merge-1"})
}

#[test]
fn a_lost_create_reply_reconciles_the_provider_pr_and_restores_the_local_branch_link() {
    let mut fx = project();
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx.err("forge.pr.create", create()).is_uncertain());
    fx.restart();
    let recovered = fx.svc.reconcile_workflow_effect("open-1").unwrap();
    let link = fx.svc.cached_pr_for_branch("fix").unwrap().unwrap();
    assert!(recovered["reconciled"] == true && recovered["repo"] == REPO);
    assert!(recovered["pr"]["number"] == link.number && recovered["pr"]["url"] == link.url);
}

#[test]
fn settled_and_uncertain_merges_recover_the_same_target_without_repeating_the_merge() {
    for lost in [false, true] {
        let mut fx = project();
        let pr = fx.call("forge.pr.create", create());
        let number = pr["pr"]["number"].as_u64().unwrap();
        let check = fx
            .fake
            .gh_add_check(REPO, HEAD, "build", Some("success"), true, "");
        let polled = fx.call("forge.ci.checks", json!({"repo":REPO,"number":number}));
        assert!(polled["latest"][0]["name"] == "build");
        fx.fake.set_offline(true);
        let cached = fx.call("forge.pr.read", json!({"repo":REPO,"number":number}));
        assert!(cached["stale"] == true && cached["pr"]["head_sha"] == HEAD);
        assert!(cached["readiness"]["blockers"]
            .as_array()
            .unwrap()
            .is_empty());
        fx.fake.set_offline(false);
        fx.fake.gh_complete_check(check, "success");
        if lost {
            fx.fake.lose_after_apply("/merge");
            assert!(fx.err("forge.pr.merge", merge(number)).is_uncertain());
        } else {
            assert!(fx.call("forge.pr.merge", merge(number))["merged"] == true);
        }
        fx.restart();
        fx.fake.set_offline(!lost);
        let result = fx.svc.reconcile_workflow_effect("merge-1").unwrap();
        assert!(result["reconciled"] == true && result["merged"] == true);
        assert!(result["head"] == HEAD && result["base"] == "main");
        assert!(
            result["repo"] == REPO && result["pr_number"] == number && result["account_id"] == "gh"
        );
        assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().merge_attempts, 1);
    }
}

#[test]
#[ignore = "BUG: rediscovering an uncertain PR settles the outbox without a replayable receipt"]
fn rediscovered_pr_creation_is_still_available_after_another_restart() {
    let mut fx = project();
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx.err("forge.pr.create", create()).is_uncertain());
    fx.restart();
    let first = fx.svc.reconcile_workflow_effect("open-1").unwrap();
    fx.restart();
    fx.fake.set_offline(true);
    let replay = fx.svc.reconcile_workflow_effect("open-1");
    assert!(
        replay.is_some_and(|value| value["pr"]["number"] == first["pr"]["number"]),
        "a settled workflow effect lost its PR receipt"
    );
}
