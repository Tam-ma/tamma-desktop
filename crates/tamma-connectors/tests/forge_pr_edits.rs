//! `workflow_pr_edit` and `workflow_pr_labels`: small, read-first edits to a pull request,
//! used only by status-answer's fix-stale step after its own action gate. They are not RPC
//! methods. A description is edited only on a pull request this connector opened, one whole
//! line at a time; labels are added and removed without touching the others, never created,
//! and compared without case.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::{json, Value};
use tamma_connectors::Decision;

const REPO: &str = "acme/app";
const LINE: &str = "- [ ] D15-26: pending";
const FIXED: &str = "- [x] D15-26: done";

/// A connector with a pull request it opened itself, whose description and labels are then
/// set as the test needs.
fn fx_with_own_pr(decision: Decision) -> (common::Fx, u64) {
    fx_with_own_pr_as(decision, None)
}

/// [`fx_with_own_pr`], signed in as `login` (spelled as the provider gives it) when named.
fn fx_with_own_pr_as(decision: Decision, login: Option<&str>) -> (common::Fx, u64) {
    let fx = common::Fx::with(decision);
    match login {
        Some(login) => {
            let token = format!("fake-gh-token-{}", "signin-0099");
            fx.fake.add_token(&token, "199", login);
            fx.bind_github("gh", &token);
        }
        None => {
            fx.bind_github("gh", common::GH_TOKEN_A);
        }
    }
    fx.confirm_repo("proj", "github.com", REPO);
    fx.fake.gh_set_branch(REPO, "main", &"0".repeat(40));
    fx.fake.gh_set_branch(REPO, "fix", &"1".repeat(40));
    let pr = fx
        .svc
        .call(
            "forge.pr.create",
            "local:test",
            json!({"project_id": "proj", "repo": REPO, "head": "fix", "base": "main", "title": "Fix",
                   "command_id": "create-fix", "confirmed": true}),
        )
        .unwrap();
    let number = pr["pr"]["number"].as_u64().unwrap();
    fx.fake.gh_set_pr_text(
        REPO,
        number,
        &format!("Summary\n\n{LINE}\n"),
        &["status: in progress", "area: ui"],
    );
    for l in ["status: in progress", "status: done", "area: ui"] {
        fx.fake.gh_add_repo_label(REPO, l);
    }
    (fx, number)
}

fn edit(fx: &common::Fx, params: Value) -> tamma_connectors::ConnectorError {
    fx.svc.workflow_pr_edit(params).unwrap_err()
}

#[test]
fn the_edit_methods_are_not_served_over_rpc() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    for (method, params) in [
        (
            "forge.pr.edit",
            json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
        ),
        (
            "forge.pr.labels",
            json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["area: ui"]}),
        ),
    ] {
        assert!(!tamma_connectors::METHODS.contains(&method));
        assert!(fx.svc.call(method, "local:test", params).is_err());
    }
    assert!(fx.fake.gh_pr(REPO, number).unwrap().body.contains(LINE));
}

#[test]
fn a_description_line_is_replaced_once_and_a_second_edit_changes_nothing() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    let params = json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "fix-1"});
    let first = fx.svc.workflow_pr_edit(params.clone()).unwrap();
    assert_eq!(first["changed"], true);
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert_eq!(pr.body, format!("Summary\n\n{FIXED}\n"));
    let patches = pr.patches;

    // The same command replays its receipt; a new command finds the line already replaced.
    let replay = fx.svc.workflow_pr_edit(params).unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["pr"], first["pr"]);
    let again = fx
        .svc
        .workflow_pr_edit(json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "fix-2"}))
        .unwrap();
    assert_eq!(again["changed"], false);
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, patches);
}

#[test]
fn another_authors_pull_request_is_never_edited() {
    let (fx, _) = fx_with_own_pr(Decision::Automated);
    // Number 40: opened by someone else, not by this connector.
    fx.fake.gh_set_pr_text(REPO, 40, &format!("{LINE}\n"), &[]);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": 40, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.NOT_OWN_PR"));
    assert_eq!(fx.fake.gh_pr(REPO, 40).unwrap().body, format!("{LINE}\n"));
    assert_eq!(fx.fake.gh_pr(REPO, 40).unwrap().patches, 0);
}

#[test]
fn only_a_whole_line_matches() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    // The line is only a prefix of a longer line: nothing is replaced.
    let longer = format!("Summary\n{LINE} review\n");
    fx.fake.gh_set_pr_text(REPO, number, &longer, &[]);
    let out = fx
        .svc
        .workflow_pr_edit(
            json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
        )
        .unwrap();
    assert_eq!(out["changed"], false);
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().body, longer);

    // A CRLF line matches, and keeps its line ending.
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("a\r\n{LINE}\r\nb"), &[]);
    let out = fx
        .svc
        .workflow_pr_edit(json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "crlf"}))
        .unwrap();
    assert_eq!(out["changed"], true);
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().body,
        format!("a\r\n{FIXED}\r\nb")
    );
    // A last line ending in a lone `\r` keeps it.
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("a\n{LINE}\r"), &[]);
    let out = fx
        .svc
        .workflow_pr_edit(json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "cr"}))
        .unwrap();
    assert_eq!(out["changed"], true);
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().body,
        format!("a\n{FIXED}\r")
    );
}

#[test]
fn a_line_found_twice_is_not_edited() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("{LINE}\n{LINE}\n"), &[]);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
    );
    assert_eq!(e.code, tamma_core::ErrorCode::InvalidParams);
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().body,
        format!("{LINE}\n{LINE}\n")
    );
}

#[test]
fn edits_must_be_one_line() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    for replace in [
        json!({"from": "a\nb", "to": "c"}),
        json!({"from": "a", "to": "b\nc"}),
        json!({"from": "", "to": "c"}),
        json!({"from": "same", "to": "same"}),
    ] {
        let e = edit(
            &fx,
            json!({"project_id": "proj", "repo": REPO, "number": number, "replace": replace}),
        );
        assert_eq!(e.code, tamma_core::ErrorCode::InvalidParams);
    }
}

#[test]
fn labels_change_only_as_named_without_case_and_a_second_change_writes_nothing() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    let out = fx
        .svc
        .workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["Status: In Progress"], "add": ["status: done"], "command_id": "lbl-1"}))
        .unwrap();
    assert_eq!(out["changed"], true);
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    // `area: ui`, put on by someone else, stays.
    assert_eq!(pr.labels, ["area: ui", "status: done"]);
    let patches = pr.patches;
    let again = fx
        .svc
        .workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["STATUS: DONE"], "command_id": "lbl-2"}))
        .unwrap();
    assert_eq!(again["changed"], false);
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, patches);
}

#[test]
fn a_label_the_repository_lacks_is_never_created() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    let e = fx
        .svc
        .workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["status: shipped"]}))
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("FORGE.LABEL_MISSING"));
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert_eq!(pr.labels, ["status: in progress", "area: ui"]);
    assert!(!fx
        .fake
        .gh_repo_labels(REPO)
        .iter()
        .any(|l| l == "status: shipped"));
}

#[test]
fn an_edit_needs_confirmation_when_the_policy_asks_and_none_when_it_denies() {
    let (fx, number) = fx_with_own_pr(Decision::Human);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    let e = fx
        .svc
        .workflow_pr_labels(
            json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["area: ui"]}),
        )
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    assert!(fx.fake.gh_pr(REPO, number).unwrap().body.contains(LINE));
}

#[test]
fn a_denied_edit_writes_nothing() {
    let (mut fx, number) = fx_with_own_pr(Decision::Automated);
    // The policy now denies the edits (same state, reopened with the new decision).
    fx.decision = Decision::Denied;
    fx.restart();
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.DENIED"));
    let e = fx
        .svc
        .workflow_pr_labels(
            json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["area: ui"], "confirmed": true}),
        )
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("GOVERNANCE.DENIED"));
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert!(pr.body.contains(LINE));
    assert_eq!(pr.labels, ["status: in progress", "area: ui"]);
}

#[test]
fn a_description_that_moves_between_the_read_and_the_write_is_not_overwritten() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    // The first read is served as is; someone edits before the second.
    fx.fake.gh_edit_pr_after_reads(REPO, number, 1);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "race"}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.PR_CHANGED"));
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert!(pr.body.contains(LINE) && pr.body.contains("edited by someone else"));
    assert_eq!(pr.patches, 0);
}

#[test]
fn a_pull_request_tamma_only_adopted_is_never_edited() {
    let fx = common::Fx::with(Decision::Automated);
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", REPO);
    fx.fake.gh_set_branch(REPO, "main", &"0".repeat(40));
    fx.fake.gh_set_branch(REPO, "fix", &"1".repeat(40));
    // Someone else already opened a pull request from Tamma's branch.
    fx.fake
        .gh_replace_pr(REPO, 7, "fix", "main", "someone-else");
    fx.fake.gh_set_pr_text(REPO, 7, &format!("{LINE}\n"), &[]);
    let pr = fx
        .svc
        .call(
            "forge.pr.create",
            "local:test",
            json!({"project_id": "proj", "repo": REPO, "head": "fix", "base": "main", "title": "Fix",
                   "command_id": "create-fix", "confirmed": true}),
        )
        .unwrap();
    // Tamma adopts it (lookup-before-create) and records a create receipt for it ...
    assert_eq!(pr["reconciled"], true);
    assert_eq!(pr["pr"]["number"], 7);
    // ... but adopting it did not make it Tamma's.
    assert!(!fx.svc.pr_created_here("gh", REPO, 7).unwrap());
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": 7, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.NOT_OWN_PR"));
    let live = fx.fake.gh_pr(REPO, 7).unwrap();
    assert_eq!(live.body, format!("{LINE}\n"));
    assert_eq!(live.patches, 0);
}

#[test]
fn a_pull_request_now_opened_by_someone_else_is_never_edited() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    // Same number and branches as Tamma's receipt, another author on the forge.
    fx.fake
        .gh_replace_pr(REPO, number, "fix", "main", "someone-else");
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("{LINE}\n"), &[]);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.NOT_OWN_PR"));
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, 0);

    // A sign-in name with spaces around it is still the author's login ...
    let (fx, number) = fx_with_own_pr_as(Decision::Automated, Some(" alice\n"));
    fx.fake.gh_replace_pr(REPO, number, "fix", "main", "alice");
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("{LINE}\n"), &[]);
    let out = fx
        .svc
        .workflow_pr_edit(json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}))
        .unwrap();
    assert_eq!(out["changed"], true);

    // ... and a blank one matches no author, not even a blank one.
    let (fx, number) = fx_with_own_pr_as(Decision::Automated, Some(" "));
    fx.fake.gh_replace_pr(REPO, number, "fix", "main", "");
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("{LINE}\n"), &[]);
    let e = edit(
        &fx,
        json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("FORGE.NOT_OWN_PR"));
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, 0);
}

#[test]
fn a_pull_request_with_the_same_number_on_other_branches_is_never_edited() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    // The repository was recreated: the same number, by the same account, is another
    // pull request now.
    for (head, base) in [("other", "main"), ("fix", "release")] {
        fx.fake.gh_replace_pr(REPO, number, head, base, "alice");
        fx.fake
            .gh_set_pr_text(REPO, number, &format!("{LINE}\n"), &[]);
        let e = edit(
            &fx,
            json!({"project_id": "proj", "repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
        );
        assert_eq!(
            e.stable_code(),
            Some("FORGE.NOT_OWN_PR"),
            "{head} -> {base}"
        );
        assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, 0);
    }
}

#[test]
fn a_refused_label_removal_after_the_add_is_retried_and_converges() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    fx.fake
        .gh_refuse_label_removal(REPO, number, "status: in progress", 1);
    let swap = |id: &str| {
        fx.svc.workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["status: done"], "command_id": id}))
    };
    // The add went through and the removal was refused: both labels are on for now, and
    // the outcome is not final, so the next pass tries again.
    let e = swap("swap-1").unwrap_err();
    assert!(e.is_uncertain(), "{:?}", e.stable_code());
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().labels,
        ["status: in progress", "area: ui", "status: done"]
    );
    let out = swap("swap-2").unwrap();
    assert_eq!(out["changed"], true);
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().labels,
        ["area: ui", "status: done"]
    );
}

#[test]
fn a_label_removal_refused_again_on_the_retry_is_final() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    fx.fake
        .gh_refuse_label_removal(REPO, number, "status: in progress", 2);
    let swap = |id: &str| {
        fx.svc.workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["status: done"], "command_id": id}))
    };
    // First pass: added, then the removal refused: half done, retried.
    assert!(swap("swap-1").unwrap_err().is_uncertain());
    // Second pass: the add is already there, nothing is written, and the removal is
    // refused again: a plain refusal, so fix-stale flags it (`edit_failed`) for good.
    let e = swap("swap-2").unwrap_err();
    assert!(!e.is_uncertain());
    assert_eq!(e.stable_code(), Some("CONNECTOR.REMOTE_ERROR"));
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().labels,
        ["status: in progress", "area: ui", "status: done"]
    );
}

#[test]
fn a_refused_second_label_removal_is_retried_and_converges() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    fx.fake.gh_refuse_label_removal(REPO, number, "area: ui", 1);
    let remove = |id: &str| {
        fx.svc.workflow_pr_labels(json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["status: in progress", "area: ui"], "command_id": id}))
    };
    // The first label came off; the second was refused: not final.
    let e = remove("rm-1").unwrap_err();
    assert!(e.is_uncertain(), "{:?}", e.stable_code());
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().labels, ["area: ui"]);
    assert_eq!(remove("rm-2").unwrap()["changed"], true);
    assert!(fx.fake.gh_pr(REPO, number).unwrap().labels.is_empty());
}

#[test]
fn a_refused_label_removal_with_nothing_changed_is_final() {
    let (fx, number) = fx_with_own_pr(Decision::Automated);
    fx.fake.gh_refuse_label_removal(REPO, number, "area: ui", 1);
    let e = fx
        .svc
        .workflow_pr_labels(
            json!({"project_id": "proj", "repo": REPO, "number": number, "remove": ["area: ui"]}),
        )
        .unwrap_err();
    assert!(!e.is_uncertain());
    assert_eq!(e.stable_code(), Some("CONNECTOR.REMOTE_ERROR"));
}
