//! Review (round 5) of #574 at 03c3bfb8: each test is one case the output-verb matcher gets
//! wrong, with the exact input. The positive-evidence cases of the same review are runtime
//! cases now (`exact_proof`'s unit tests): the source reader they probed is deleted.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]
use tamma_workflows::asked::{self, Source, SourceKind};

const ROW: &str = "€50.00 → $54.25";

/// The strings `exact_to_show` gates for one message of the person.
fn gated(text: &str) -> Vec<String> {
    let ledger = asked::build(&[Source {
        id: "m1".into(),
        kind: SourceKind::Message,
        text: text.into(),
    }]);
    asked::exact_to_show(&ledger, None)
        .into_iter()
        .map(|(s, _)| s)
        .collect()
}
/// The strings gated by one accepted criterion.
fn gated_criterion(text: &str) -> Vec<String> {
    let doc = format!("## Acceptance criteria\n- AC-1: {text}\n");
    asked::exact_to_show(&asked::Ledger::default(), Some(&doc))
        .into_iter()
        .map(|(s, _)| s)
        .collect()
}

// =====================================================================================
// A. The output-verb matcher.
// =====================================================================================

#[test]
fn m1_returns_is_an_output_verb() {
    let t = "The endpoint returns `€50.00 → $54.25` for the example expense.";
    assert_eq!(gated(t), [ROW], "{t}");
}
#[test]
fn m2_produces_is_an_output_verb() {
    let t = "The export produces `€50.00 → $54.25`.";
    assert_eq!(gated(t), [ROW], "{t}");
}
#[test]
fn m3_emits_is_an_output_verb() {
    let t = "The CLI emits `€50.00 → $54.25` for that expense.";
    assert_eq!(gated(t), [ROW], "{t}");
}
#[test]
fn m4_it_returns_ok() {
    let t = "It returns `ok`.";
    assert_eq!(gated(t), ["ok"], "{t}");
}
#[test]
fn m5_a_string_the_person_says_not_to_show_is_not_asked_to_be_shown() {
    let t = "Don't show `-$5.00` on the invoice.";
    assert!(gated(t).is_empty(), "{t}: {:?}", gated(t));
}
#[test]
fn m6_a_route_the_page_does_not_show_is_not_gated_by_a_verb_elsewhere_in_the_sentence() {
    let t = "Add `PATCH /api/groups/:id/expenses/:expenseId` and make the page show the corrected rate.";
    assert!(gated(t).is_empty(), "{t}: {:?}", gated(t));
}
#[test]
fn m7_a_field_value_of_a_criterion_is_not_gated_by_the_error_it_shows() {
    let t = "A rate of `-1` is refused with 400 and the page shows the error.";
    assert!(
        gated_criterion(t).is_empty(),
        "{t}: {:?}",
        gated_criterion(t)
    );
}
#[test]
fn m8_a_quoted_report_of_the_old_page_is_not_gated_next_to_the_new_one() {
    let t = "The old page said `Moved to room 12`, now it must show `Moved to room 12 → 14`.";
    assert_eq!(gated(t), ["Moved to room 12 → 14"], "{t}");
}
#[test]
fn m9_a_marker_that_is_not_adjacent_still_gates() {
    let t = "Write the row exactly like this: `€50.00 → $54.25`";
    assert_eq!(gated(t), [ROW], "{t}");
}
#[test]
fn m10_a_marker_in_the_lead_in_line_gates_the_list_under_it() {
    let t = "Write these rows exactly:\n- `€50.00 → $54.25`\n- `£40.00 → $50.80`";
    assert_eq!(gated(t), [ROW, "£40.00 → $50.80"], "{t}");
}
#[test]
fn m11_the_verb_in_the_lead_in_line_gates_the_string_on_its_own_line() {
    let t = "In the expense list, show the original amount next to the dollar amount like this:\n\n`€50.00 → $54.25`";
    assert_eq!(gated(t), [ROW], "{t}");
}

#[test]
fn m12_an_unlisted_output_verb_is_unclear_and_unclear_goes_to_a_test() {
    for t in [
        "Put `Moved 3 → 4` in the toast.",
        "The CLI writes `Moved 3 → 4` to stdout.",
        "Log `Moved 3 → 4` when a booking moves.",
    ] {
        assert_eq!(gated(t), ["Moved 3 → 4"], "{t}");
    }
}
