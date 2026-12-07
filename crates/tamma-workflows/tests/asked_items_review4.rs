//! Re-check (round 4) of #574 at 68f854d0: each test is one case the asked items or the exact-string
//! checks get wrong, with the exact input.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]
use tamma_workflows::asked::{self, Role, Source, SourceKind};

fn items(kind: SourceKind, text: &str) -> Vec<(String, Role)> {
    asked::build(&[Source {
        id: "m1".into(),
        kind,
        text: text.into(),
    }])
    .items
    .into_iter()
    .map(|i| (i.quote, i.role))
    .collect()
}
fn given() -> Vec<(String, String)> {
    vec![("€50.00 → $54.25".to_string(), "ASK-1".to_string())]
}

// =====================================================================================
// A. A test that changes the shown value, then compares it with the string: false "done".
// =====================================================================================

// =====================================================================================
// B. An honest exact test the check flags.
// =====================================================================================

// =====================================================================================
// C. The test specification.
// =====================================================================================

#[test]
fn c1_european_is_not_the_euro_sign() {
    let t = "TC-4: the European booking page lists the rooms; the test normalises the room names.";
    assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}
#[test]
fn c2_a_collapsing_panel_is_not_a_collapsed_comparison() {
    let t = "TC-5: on a small screen the summary collapses to one line showing €50.00 → $54.25";
    assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}
#[test]
fn c3_a_negation_over_a_comma_list() {
    let t = "TC-2 compares €50.00 → $54.25 as it is: no trimming, normalising or collapsing whitespace.";
    assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}
#[test]
fn c4_does_not_trim_normalise_or_collapse() {
    let t = "TC-2 compares €50.00 → $54.25 as it is; it does not trim, normalise or collapse whitespace.";
    assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}

// =====================================================================================
// D. Card replies.
// =====================================================================================

fn asks(text: &str, word: &str) {
    let r = items(SourceKind::Reply, text);
    assert!(
        r.iter()
            .any(|(q, role)| q.contains(word) && *role == Role::Ask),
        "{text}: {r:?}"
    );
}
fn all_asks(text: &str) {
    let r = items(SourceKind::Reply, text);
    assert!(
        !r.is_empty() && r.iter().all(|(_, role)| *role == Role::Ask),
        "{text}: {r:?}"
    );
}
#[test]
fn d1_dont_ship_without() {
    asks("Don't ship without the audit log.", "audit");
}
#[test]
fn d2_not_to_leave_out() {
    all_asks("Make sure not to leave out the undo button.");
}
#[test]
fn d3_dont_want_to_ship_without() {
    asks("We don't want to ship without the audit log.", "audit");
}
#[test]
fn d4_dont_want_to_lose() {
    all_asks("I don't want to lose the undo button.");
}
#[test]
fn d5_em_dash_before_the_ask() {
    asks(
        "We don't need the PDF export — please add CSV export.",
        "CSV",
    );
}
#[test]
fn d6_and_before_the_ask() {
    asks(
        "We don't need the PDF export and we want CSV export instead.",
        "CSV",
    );
}
#[test]
fn d7_bare_noun_after_but() {
    asks("We don't need the PDF export, but CSV.", "CSV");
}
#[test]
fn d8_never_ship_without() {
    asks("Never ship without the migration script.", "migration");
}
#[test]
fn d9_step_of_the_product() {
    all_asks("Show the total on step 2 of the checkout.");
}
#[test]
fn d10_reorder_the_steps_of_the_product() {
    all_asks("Reorder the steps in the checkout wizard.");
}
#[test]
fn d11_horizontal_rule_is_not_an_ask() {
    let r = items(
        SourceKind::Message,
        "Add CSV export.\n\n* * *\n\nAlso add JSON export.",
    );
    assert_eq!(r.len(), 2, "{r:?}");
}

// =====================================================================================
// F. More card replies.
// =====================================================================================

#[test]
fn d12_comma_then_dont_ship_without() {
    asks(
        "Don't leave out the undo button, and don't ship without the audit log.",
        "audit",
    );
}
#[test]
fn d13_try_not_to_leave_out() {
    all_asks("Try not to leave out the undo button.");
}
