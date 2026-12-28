//! The workflow engine can lose its connection after the forge has already applied a change.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{Fx, GH_TOKEN_A};
use serde_json::{json, Value};

const REPO: &str = "team/app";
const HEAD: &str = "1111111111111111111111111111111111111111";

fn project() -> Fx {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", REPO);
    fx.fake.gh_set_branch(REPO, "main", &"0".repeat(40));
    fx.fake.gh_set_branch(REPO, "fix", HEAD);
    fx
}

fn create() -> Value {
    json!({"project_id":"proj","repo":REPO,"head":"fix","base":"main","title":"Fix","command_id":"open-1"})
}

fn merge(number: u64) -> Value {
    json!({"project_id":"proj","repo":REPO,"number":number,"expected_head_sha":HEAD,"command_id":"merge-1"})
}

#[test]
fn a_lost_create_reply_reconciles_the_provider_pr_and_restores_the_local_branch_link() {
    let mut fx = project();
    fx.fake.lose_after_apply("POST /repos/team/app/pulls");
    assert!(fx.err("forge.pr.create", create()).is_uncertain());
    let uncertain_again = fx.err("forge.pr.create", create());
    assert!(uncertain_again.stable_code() == Some(tamma_connectors::error::codes::UNCERTAIN));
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
        let polled = fx.call(
            "forge.ci.checks",
            json!({"project_id":"proj","repo":REPO,"number":number}),
        );
        assert!(polled["latest"][0]["name"] == "build");
        fx.fake.set_offline(true);
        let cached = fx.call(
            "forge.pr.read",
            json!({"project_id":"proj","repo":REPO,"number":number}),
        );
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

#[test]
fn incomplete_stack_and_forge_requests_do_not_modify_the_remote() {
    let fx = project();
    let repo = common::stacked_repo(fx.dir.path());
    let created = fx.call(
        "stack.create",
        json!({"repo_path":repo,"trunk":"main","legs":[{"branch":"feat-a"},{"branch":"feat-b"}]}),
    );
    let id = &created["stack"]["stack_id"];
    for (method, params, reason) in [
        ("stack.merge", json!({"stack_id":id}), "no forge account"),
        (
            "stack.merge",
            json!({"stack_id":id,"account_id":"gh"}),
            "no linked forge repository",
        ),
        ("stack.status", json!({"stack_id":"missing"}), "not found"),
        ("forge.pr.create", json!({"stack_id":id}), "repo"),
        (
            "forge.pr.create",
            json!({"head":"fix","base":"main"}),
            "repo",
        ),
        ("forge.pr.read", json!({"repo":REPO}), "number"),
        (
            "forge.ci.rerun",
            json!({"project_id":"proj","repo":REPO,"job_id":"17"}),
            "refresh forge.ci.checks",
        ),
    ] {
        let refusal = fx.err(method, params);
        assert!(
            refusal.message.contains(reason),
            "{method} should identify the missing input"
        );
    }
    for branch in ["main", "feat-a", "feat-b"] {
        fx.fake
            .gh_set_branch(REPO, branch, &common::rev(&repo, branch));
    }
    let only = fx.call(
        "forge.pr.create",
        json!({"project_id":"proj","repo":REPO,"stack_id":id,"head":"feat-b","title":"Selected leg"}),
    );
    assert!(only["created"].as_array().unwrap().len() == 1);
    let pr = &only["created"][0]["pr"];
    assert!(pr["title"] == "Selected leg" && pr["head_ref"] == "feat-b");
}

#[test]
fn incomplete_advertisements_refuse_the_workflow_push_before_any_pack_is_sent() {
    use std::sync::Arc;
    use tamma_connectors::{
        http::HttpResponse, null_sink, testing::Scripted, Connectors, ConnectorsConfig,
    };
    let fx = project();
    let repo = common::stacked_repo(fx.dir.path());
    let transport = Arc::new(Scripted::new());
    let mut cfg = ConnectorsConfig::new(fx.dir.path().join("connectors"));
    cfg.transport = transport.clone();
    cfg.vault = Some(fx.vault.clone());
    let svc = Connectors::open(cfg, null_sink()).unwrap();
    svc.call(
        "connector.project_repo.confirm",
        "local:test",
        json!({"project_id": "proj", "host": "github.com", "repo": REPO}),
    )
    .unwrap();
    let git = tamma_git::Git::system().unwrap();
    for (wire, reason) in [
        ("xxx", "malformed git packet length"),
        ("0009a", "truncated git packet"),
        ("0000", "remote base branch is missing"),
    ] {
        transport.on("GET", "info/refs", HttpResponse::new(200, wire));
        let err = svc
            .push_workflow_branch(
                "gh",
                "proj",
                None,
                REPO,
                &git,
                &repo,
                "refs/heads/tamma/fixture",
                HEAD,
                "main",
            )
            .err()
            .unwrap();
        assert!(err.message == reason);
    }
    assert!(transport.requests().iter().all(|req| req.method == "GET"));
}

/// The real push path refuses a range whose added lines carry a value Tamma holds, even in a
/// file whose name is ordinary: the name check in `publish` would let it through, so only the
/// push-range secret guard stops it, before any request reaches the remote.
#[test]
fn a_held_value_in_an_ordinary_file_is_never_pushed() {
    use std::sync::Arc;
    use tamma_connectors::{null_sink, testing::Scripted, Connectors, ConnectorsConfig};
    const HELD: &str = "held-push-value-6f2c9e81d4a7b350";
    let fx = project();
    let repo = common::stacked_repo(fx.dir.path());
    let base = common::rev(&repo, "main");
    // Committed with plain git, as a person might outside Tamma; Tamma's own commit guard is
    // not on this path.
    std::fs::write(repo.join("notes.txt"), format!("endpoint key: {HELD}\n")).unwrap();
    common::git(&repo, &["add", "notes.txt"]);
    common::git(&repo, &["commit", "-q", "-m", "notes"]);
    let head = common::rev(&repo, "HEAD");
    tamma_secrets::guard::remember(HELD);

    let transport = Arc::new(Scripted::new());
    let mut cfg = ConnectorsConfig::new(fx.dir.path().join("connectors"));
    cfg.transport = transport.clone();
    cfg.vault = Some(fx.vault.clone());
    let svc = Connectors::open(cfg, null_sink()).unwrap();
    svc.call(
        "connector.project_repo.confirm",
        "local:test",
        json!({"project_id": "proj", "host": "github.com", "repo": REPO}),
    )
    .unwrap();
    let git = tamma_git::Git::system().unwrap();
    let err = svc
        .push_workflow_branch(
            "gh",
            "proj",
            None,
            REPO,
            &git,
            &repo,
            "refs/heads/tamma/fixture",
            &head,
            &base,
        )
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
    assert!(
        !format!("{err} {:?}", err.data).contains(HELD),
        "the refusal never names the value"
    );
    assert!(
        transport.requests().is_empty(),
        "nothing reached the remote: {:?}",
        transport.requests()
    );
}

#[test]
fn legacy_merge_receipts_restore_the_missing_head_from_the_cached_pr() {
    let fx = project();
    let opened = fx.call("forge.pr.create", create());
    let number = opened["pr"]["number"].as_u64().unwrap();
    fx.call("forge.pr.merge", merge(number));
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute("UPDATE receipts SET response=json_remove(response,'$.head','$.base','$.expected_head_sha') WHERE command_id='merge-1'",[]).unwrap();
    let result = fx.svc.reconcile_workflow_effect("merge-1").unwrap();
    assert!(result["head"] == HEAD && result["base"] == "main" && result["pr_number"] == number);
}

#[test]
fn merged_pull_requests_are_identified_by_the_issues_that_link_to_them() {
    let fx = project();
    let pr = fx.call("forge.pr.create", create());
    let n = pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_add_issue(REPO, 100, "Issue", "body", &[]);
    fx.fake.gh_link_issue_pr(REPO, 100, n);
    let list = fx.call(
        "tracker.issue.search",
        json!({"project_id":"proj","repo":REPO}),
    );
    assert!(list["items"].as_array().unwrap().len() == 1 && list["items"][0]["key"] == "#100");
    fx.fake.gh_merge_externally(REPO, n);
    let issue = fx.call(
        "tracker.issue.read",
        json!({"project_id":"proj","repo":REPO,"number":100}),
    );
    let linked = &issue["issue"]["linked_prs"][0];
    assert!(linked["reference"] == format!("{REPO}#{n}") && linked["state"] == "merged");
}

#[test]
fn restack_previews_a_leg_with_a_missing_parent_using_its_recorded_base() {
    let fx = Fx::new();
    let repo = common::stacked_repo(fx.dir.path());
    let created = fx.call(
        "stack.create",
        json!({"repo_path":repo,"trunk":"main","legs":[{"branch":"feat-a"}]}),
    );
    let id = &created["stack"]["stack_id"];
    let tip = common::rev(&repo, "feat-a");
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "UPDATE stack_legs SET parent_branch='absent' WHERE stack_id=?1",
        [id.as_str().unwrap()],
    )
    .unwrap();
    let preview = fx.call("stack.restack", json!({"stack_id":id,"dry_run":true}));
    assert!(preview["dry_run"] == true && preview["plan"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(common::rev(&repo, "feat-a"), tip);
}

/// A merge reply that says nothing merged is a refusal: the cache never marks the pull request
/// merged and the call does not report success.
#[test]
fn a_merge_reply_that_did_not_merge_is_refused_and_leaves_the_pull_request_open() {
    let fx = project();
    let pr = fx.call("forge.pr.create", create());
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake
        .gh_add_check(REPO, HEAD, "build", Some("success"), true, "");
    fx.fake.gh_merge_answers_unmerged(true);
    let err = fx.err("forge.pr.merge", merge(number));
    assert_eq!(
        err.stable_code(),
        Some(tamma_connectors::error::codes::NOT_MERGEABLE)
    );
    fx.fake.set_offline(true);
    let cached = fx.call(
        "forge.pr.read",
        json!({"project_id":"proj","repo":REPO,"number":number}),
    );
    assert!(cached["pr"]["merged"] != true);
}

const OTHER_HEAD: &str = "2222222222222222222222222222222222222222";

/// The reviewed head was replaced and the new head merged: that is not the reviewed change
/// landing, so the merge is refused rather than reported as already merged.
#[test]
fn a_pull_request_merged_at_another_head_is_not_the_reviewed_merge() {
    let fx = project();
    let pr = fx.call("forge.pr.create", create());
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_set_branch(REPO, "fix", OTHER_HEAD);
    fx.fake.gh_merge_externally(REPO, number);
    let err = fx.err("forge.pr.merge", merge(number));
    assert_eq!(
        err.stable_code(),
        Some(tamma_connectors::error::codes::HEAD_MISMATCH)
    );
}

/// A lost merge reply is reconciled only when the pull request merged at the head the
/// command asked for.
#[test]
fn a_lost_merge_reconciles_only_at_the_head_it_asked_for() {
    let mut fx = project();
    let pr = fx.call("forge.pr.create", create());
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake
        .gh_add_check(REPO, HEAD, "build", Some("success"), true, "");
    fx.fake.lose_after_apply("/merge");
    assert!(fx.err("forge.pr.merge", merge(number)).is_uncertain());
    fx.fake.gh_set_pr_head(REPO, number, OTHER_HEAD);
    fx.restart();
    let reconciled = fx.svc.reconcile_workflow_effect("merge-1");
    assert!(reconciled.as_ref().is_none_or(|r| r["merged"] != true));
}

/// A receipt kept by an earlier version for an answer that merged nothing replays as a
/// refusal, never as a successful merge.
#[test]
fn a_kept_receipt_that_did_not_merge_replays_as_a_refusal() {
    let fx = project();
    let pr = fx.call("forge.pr.create", create());
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake
        .gh_add_check(REPO, HEAD, "build", Some("success"), true, "");
    assert!(fx.call("forge.pr.merge", merge(number))["merged"] == true);
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    let changed = db
        .execute(
            "UPDATE receipts SET response = json_set(response, '$.merged', json('false'))
             WHERE scope = 'forge.pr.merge' AND command_id = 'merge-1'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let err = fx.err("forge.pr.merge", merge(number));
    assert_eq!(
        err.stable_code(),
        Some(tamma_connectors::error::codes::NOT_MERGEABLE)
    );
}
