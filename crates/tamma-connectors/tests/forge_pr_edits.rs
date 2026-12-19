//! `forge.pr.edit` and `forge.pr.labels`: small, read-first edits to a pull request (used by
//! status-answer's fix-stale step). Each edit is governed, changes only what it names, and
//! changes nothing when the pull request already says it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use serde_json::json;
use tamma_connectors::Decision;

const REPO: &str = "acme/app";
const LINE: &str = "- [ ] D15-26: pending";
const FIXED: &str = "- [x] D15-26: done";

fn fx_with_pr(decision: Decision) -> (common::Fx, u64) {
    let fx = common::Fx::with(decision);
    fx.bind_github("gh", common::GH_TOKEN_A);
    let number = 7;
    fx.fake.gh_set_pr_text(
        REPO,
        number,
        &format!("Summary\n\n{LINE}\n"),
        &["status: in progress", "area: ui"],
    );
    (fx, number)
}

#[test]
fn a_description_line_is_replaced_once_and_a_second_edit_changes_nothing() {
    let (fx, number) = fx_with_pr(Decision::Automated);
    let params = json!({"repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "fix-1"});
    let first = fx.call("forge.pr.edit", params.clone());
    assert_eq!(first["changed"], true);
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert_eq!(pr.body, format!("Summary\n\n{FIXED}\n"));
    let patches = pr.patches;

    // The same command replays its receipt; a new command finds the line already replaced.
    let replay = fx.call("forge.pr.edit", params);
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["pr"], first["pr"]);
    let again = fx.call(
        "forge.pr.edit",
        json!({"repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "command_id": "fix-2"}),
    );
    assert_eq!(again["changed"], false);
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, patches);
}

#[test]
fn a_line_found_twice_is_not_edited() {
    let (fx, number) = fx_with_pr(Decision::Automated);
    fx.fake
        .gh_set_pr_text(REPO, number, &format!("{LINE}\n{LINE}\n"), &[]);
    let e = fx.err(
        "forge.pr.edit",
        json!({"repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
    );
    assert_eq!(e.code, tamma_core::ErrorCode::InvalidParams);
    assert_eq!(
        fx.fake.gh_pr(REPO, number).unwrap().body,
        format!("{LINE}\n{LINE}\n")
    );
}

#[test]
fn edits_must_be_one_line() {
    let (fx, number) = fx_with_pr(Decision::Automated);
    for replace in [
        json!({"from": "a\nb", "to": "c"}),
        json!({"from": "a", "to": "b\nc"}),
        json!({"from": "", "to": "c"}),
        json!({"from": "same", "to": "same"}),
    ] {
        let e = fx.err(
            "forge.pr.edit",
            json!({"repo": REPO, "number": number, "replace": replace}),
        );
        assert_eq!(e.code, tamma_core::ErrorCode::InvalidParams);
    }
}

#[test]
fn labels_change_only_as_named_and_a_second_change_writes_nothing() {
    let (fx, number) = fx_with_pr(Decision::Automated);
    let out = fx.call(
        "forge.pr.labels",
        json!({"repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["status: done"], "command_id": "lbl-1"}),
    );
    assert_eq!(out["changed"], true);
    let pr = fx.fake.gh_pr(REPO, number).unwrap();
    assert_eq!(pr.labels, ["area: ui", "status: done"]);
    let patches = pr.patches;
    let again = fx.call(
        "forge.pr.labels",
        json!({"repo": REPO, "number": number, "remove": ["status: in progress"], "add": ["status: done"], "command_id": "lbl-2"}),
    );
    assert_eq!(again["changed"], false);
    assert_eq!(fx.fake.gh_pr(REPO, number).unwrap().patches, patches);
}

#[test]
fn an_edit_needs_confirmation_when_the_policy_asks_and_none_when_it_denies() {
    let (fx, number) = fx_with_pr(Decision::Human);
    let e = fx.err(
        "forge.pr.edit",
        json!({"repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    let e = fx.err(
        "forge.pr.labels",
        json!({"repo": REPO, "number": number, "remove": ["area: ui"]}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    assert!(fx.fake.gh_pr(REPO, number).unwrap().body.contains(LINE));

    let (fx, number) = fx_with_pr(Decision::Denied);
    let e = fx.err(
        "forge.pr.edit",
        json!({"repo": REPO, "number": number, "replace": {"from": LINE, "to": FIXED}, "confirmed": true}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.DENIED"));
    assert!(fx.fake.gh_pr(REPO, number).unwrap().body.contains(LINE));
}
