//! gridcalc-sort (v0.1.50): AC-1 gives the button texts "Sort A→Z" and "Sort Z→A". The two
//! show the same characters in another order, and the exact-string check took either one for
//! the other written wrong, so a design brief and a test specification that wrote both
//! exactly were refused, and the test specification went to the person.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]
use serde_json::json;
use tamma_workflows::asked;
use tamma_workflows::documents::DocumentTypeKey as K;

const ASC: &str = "Sort A→Z";
const DESC: &str = "Sort Z→A";
const REQUIREMENTS: &str = "## Acceptance criteria\n- AC-1: The toolbar has a sort-asc button labelled exactly \"Sort A→Z\" and a sort-desc button labelled exactly \"Sort Z→A\"; each sorts the selected column.\n";

/// The lines of the gridcalc-sort design brief and test specification that name the buttons.
const UX_LINES: &[&str] = &[
    "Button labels are exactly 'Sort A→Z' (data-testid sort-asc) and 'Sort Z→A' (data-testid sort-desc).",
    "The button texts are exactly 'Sort A→Z' and 'Sort Z→A' (with the → character).",
    "The toolbar shows \"Sort A→Z\" then \"Sort Z→A\", both type=button.",
    "Labels: ‘Sort A→Z’ and ‘Sort Z→A’; also “Sort A→Z” and “Sort Z→A”; and `Sort A→Z` / `Sort Z→A`.",
];
const TEST_LINE: &str = "The sort-asc button's text content is asserted with assert.strictEqual against \"Sort A→Z\". The sort-desc button's text content is asserted with assert.strictEqual against \"Sort Z→A\". Both buttons have type=button";

fn ledger() -> asked::Ledger {
    asked::build(&[])
}

fn violations(kind: K, text: &str) -> Vec<tamma_workflows::documents::Violation> {
    let body = json!({ "sections": [{ "id": "s", "text": text }] });
    asked::document_violations(&ledger(), kind, &body, Some(REQUIREMENTS))
}

fn given() -> Vec<(String, String)> {
    vec![
        (ASC.to_owned(), "AC-1".to_owned()),
        (DESC.to_owned(), "AC-1".to_owned()),
    ]
}

#[test]
fn the_criterion_gives_both_button_texts() {
    let g = asked::exact_given(&ledger(), Some(REQUIREMENTS));
    let s: Vec<&str> = g.iter().map(|(s, _)| s.as_str()).collect();
    assert!(s.contains(&ASC) && s.contains(&DESC), "{g:?}");
}

#[test]
fn a_test_spec_that_writes_both_button_texts_exactly_passes() {
    let v = violations(K::TestSpec, TEST_LINE);
    assert!(
        v.is_empty(),
        "{:?}",
        v.iter().map(|v| &v.message).collect::<Vec<_>>()
    );
}

#[test]
fn a_design_brief_that_writes_both_button_texts_exactly_passes() {
    for line in UX_LINES.iter().chain([&TEST_LINE]) {
        let v = violations(K::UxSpec, line);
        assert!(
            v.is_empty(),
            "{line}: {:?}",
            v.iter().map(|v| &v.message).collect::<Vec<_>>()
        );
        let v = violations(K::TestSpec, line);
        assert!(
            v.is_empty(),
            "{line}: {:?}",
            v.iter().map(|v| &v.message).collect::<Vec<_>>()
        );
    }
    let all = UX_LINES.join("\n");
    assert!(violations(K::UxSpec, &all).is_empty());
}

#[test]
fn one_button_text_is_not_the_other_written_wrong() {
    assert!(asked::exact_changes(&given(), TEST_LINE, true).is_empty());
    // Even when only one of them is given.
    for (only, other) in [(ASC, DESC), (DESC, ASC)] {
        let g = vec![(only.to_owned(), "AC-1".to_owned())];
        for t in [
            format!("The button reads \"{other}\"."),
            format!("Labels: '{only}' and '{other}'."),
            TEST_LINE.to_owned(),
        ] {
            assert!(
                asked::exact_changes(&g, &t, true).is_empty(),
                "{only} / {t}"
            );
        }
    }
}

#[test]
fn numbers_or_amounts_in_another_order_are_another_string() {
    let g = |s: &str| vec![(s.to_owned(), "ASK-1".to_owned())];
    let none = |exact: &str, t: &str| {
        assert!(
            asked::exact_changes(&g(exact), t, true).is_empty(),
            "{exact} / {t}"
        )
    };
    none("room 12 → 14", "Move from room 14 → 12 instead.");
    none("€50.00 → $54.25", "The reverse row reads $54.25 → €50.00.");
}

#[test]
fn a_button_text_written_in_another_form_is_still_caught() {
    for (exact, t) in [
        (ASC, "The button reads Sort A -> Z."),
        (ASC, "The button reads Sort A=>Z."),
        (ASC, "The button reads Sort A\u{a0}→\u{a0}Z."),
        (ASC, "The button reads Sort A→\u{200b}Z."),
        (DESC, "The button reads 'Sort Z -> A'."),
    ] {
        assert!(!asked::exact_changes(&given(), t, true).is_empty(), "{t}");
        assert!(!violations(K::UxSpec, t).is_empty(), "{exact} / {t}");
    }
    // Written right in one place and wrong in another on the same line.
    let t = "Right: Sort A→Z; wrong: Sort A -> Z";
    let c = asked::exact_changes(&given(), t, true);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].0, ASC);
}

#[test]
fn an_amount_written_in_another_form_is_still_caught() {
    let g = vec![("€50.00 → $54.25".to_owned(), "ASK-1".to_owned())];
    for t in [
        "The row reads 50.00 € → 54.25 $.",
        "The row reads 50.00€ → 54.25$.",
        "The row reads €50.00 -> $54.25.",
        "The row reads €50.00\u{a0}→\u{a0}$54.25.",
        "The row reads €50.00 →\u{200b} $54.25.",
        "The row reads €50.00 \u{2192}\u{fe0f} $54.25.",
    ] {
        assert!(!asked::exact_changes(&g, t, true).is_empty(), "{t}");
    }
    assert!(asked::exact_changes(&g, "The row reads €50.00 → $54.25.", true).is_empty());
}

/// Each given string written as given is masked before any is looked at, the longest first:
/// one given string is never another given one written wrong.
#[test]
fn a_given_string_written_as_given_is_never_another_given_one_written_wrong() {
    // Two strings that differ only in their spaces, both given.
    let g = vec![
        ("€50.00 → $54.25".to_owned(), "ASK-1".to_owned()),
        ("€50.00→$54.25".to_owned(), "ASK-2".to_owned()),
    ];
    let t = "The compact row reads €50.00→$54.25.";
    assert!(asked::exact_changes(&g, t, true).is_empty(), "{t}");
    // A string no one gave is still caught.
    let t = "The row reads €50.00 ->$54.25.";
    assert_eq!(asked::exact_changes(&g, t, true).len(), 2, "{t}");
    // A given string that holds another one in another form, written as given.
    let g = vec![
        (ASC.to_owned(), "AC-1".to_owned()),
        (
            "Type Sort A -> Z or press Sort A→Z".to_owned(),
            "AC-2".to_owned(),
        ),
    ];
    let t = "The hint reads \"Type Sort A -> Z or press Sort A→Z\".";
    assert!(asked::exact_changes(&g, t, true).is_empty(), "{t}");
}

/// A sign moves only from behind its own number, never across a list number, a comma or the
/// number after it (review of #605).
#[test]
fn a_sign_does_not_jump_to_a_number_that_is_not_its_own() {
    let g = |s: &str| vec![(s.to_owned(), "AC-1".to_owned())];
    for (exact, t) in [
        ("€1.50", "1. €50.00 is the price."),
        ("€1.50", "1. €50 is the price."),
        ("€1.50", "1. 50 € is the price."),
        ("$1,200", "Row 1, $200 is the price."),
        ("$250", "Buy 2 $50 cards."),
    ] {
        assert!(
            asked::exact_changes(&g(exact), t, true).is_empty(),
            "{exact} / {t}"
        );
    }
    for (exact, t) in [
        ("50.00 € → 54.25 $", "1. €50.00 → $54.25"),
        ("50.00 € → 54.25 $", "In 2026 €50.00 → $54.25"),
        ("€50.00 → $54.25", "1. 50.00 € → 54.25 $"),
        ("€1,234.50", "The total is 1,234.50 €."),
    ] {
        assert!(
            !asked::exact_changes(&g(exact), t, true).is_empty(),
            "{exact} / {t}"
        );
    }
}

/// A given string inside another given one does not hide the longer one written wrong; only a
/// given string that itself holds a changed form of the one checked is masked for it.
#[test]
fn a_shorter_given_string_does_not_hide_a_longer_one_written_wrong() {
    let pair = |a: &str, b: &str| {
        vec![
            (a.to_owned(), "AC-1".to_owned()),
            (b.to_owned(), "AC-2".to_owned()),
        ]
    };
    for (g, t, wrong) in [
        (
            pair("€50.00 → $54.25", "€50.00"),
            "The row reads €50.00 -> $54.25.",
            "€50.00 → $54.25",
        ),
        (
            pair("Total: €50.00", "€50.00"),
            "The row reads Total:€50.00.",
            "Total: €50.00",
        ),
        (pair("A→B", "B→C"), "A -> B→C", "A→B"),
    ] {
        let c = asked::exact_changes(&g, t, true);
        let flagged: Vec<&str> = c.iter().map(|(s, _, _)| s.as_str()).collect();
        assert_eq!(flagged, [wrong], "{t}");
    }
}

/// Of the given strings masked for one, the longest goes first: a shorter one masked inside a
/// longer one would leave the rest of the longer one to be read as a changed form.
#[test]
fn the_longest_given_string_is_masked_first() {
    let g: Vec<(String, String)> = [
        ("A→B", "AC-1"),
        ("A -> B", "AC-2"),
        ("A -> B or A=>B", "AC-3"),
    ]
    .iter()
    .map(|(s, o)| ((*s).to_owned(), (*o).to_owned()))
    .collect();
    let t = "The hint reads \"A -> B or A=>B\".";
    assert!(
        asked::exact_changes(&g, t, true).is_empty(),
        "{:?}",
        asked::exact_changes(&g, t, true)
    );
}
