//! Re-check of #574 at 9e22def6: each test is one case the asked items or the exact-string
//! checks get wrong, with the exact input. Every test here fails on that head.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]
mod exact_heads;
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
fn diff(lines: &[&str]) -> String {
    let mut d = String::from(
        "diff --git a/tests/page.test.ts b/tests/page.test.ts\n+++ b/tests/page.test.ts\n",
    );
    for l in lines {
        d.push('+');
        d.push_str(l);
        d.push('\n');
    }
    d
}
fn loose(lines: &[&str]) -> usize {
    exact_heads::unshown_exact(&given(), &diff(lines)).len()
}

// ---- 1. roles decided per clause: an ask that follows "not wanted" without a comma / in a
// clause too short to stand alone is still lost.
#[test]
fn r1_but_without_a_comma_keeps_the_ask() {
    let r = items(
        SourceKind::Reply,
        "We don't need the PDF export but please add CSV export.",
    );
    assert!(
        r.iter()
            .any(|(q, role)| q.contains("CSV") && *role == Role::Ask),
        "{r:?}"
    );
}

// ---- 5. a sentence never ends inside a quote: a stray inch mark is not a quote.
#[test]
fn q1_inch_marks_do_not_merge_two_asks() {
    let r = items(
        SourceKind::Message,
        "Support 13\" screens. Also support 15\" screens.",
    );
    assert_eq!(r.len(), 2, "{r:?}");
}
#[test]
fn q3_wrapped_quote_note_has_no_line_break() {
    let l = asked::build(&[Source {
        id: "m1".into(),
        kind: SourceKind::Message,
        text: "Show the total like '€50.00 →\n$54.25' on the page.".into(),
    }]);
    assert!(
        !l.items[0].exact_note().contains('\n'),
        "{:?}",
        l.items[0].exact_note()
    );
}

// ---- 2. the diff check
#[test]
fn d1_variable_holding_the_trimmed_actual_value() {
    assert_eq!(
        loose(&[
            "const shown = el.textContent.trim();",
            "expect(shown).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn d2_expect_wrapped_over_lines() {
    assert_eq!(
        loose(&[
            "expect(",
            "  el.textContent.trim()",
            ").toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn d3_helper_with_an_early_return_block() {
    assert_eq!(
        loose(&[
            "function clean(s) {",
            "  if (s == null) {",
            "    return '';",
            "  }",
            "  return s.replace(/\\u00a0/g, ' ').trim();",
            "}",
            "expect(clean(el.textContent)).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn d5_parameterised_expected_value() {
    assert_eq!(
        loose(&[
            "it.each([['50', '€50.00 → $54.25']])('shows %s', (_in, expected) => {",
            "  expect(el.textContent.trim()).toBe(expected);",
            "});",
        ]),
        1
    );
}
#[test]
fn d6_constant_on_its_own_line() {
    assert_eq!(
        loose(&[
            "const EXPECTED =",
            "  '€50.00 → $54.25';",
            "expect(el.textContent.trim()).toBe(EXPECTED);",
        ]),
        1
    );
}

// ---- 3. a negation that names several things

// ---- 5. a quoted sentence is an exact string: lines are matched on its words
#[test]
fn s2_quoted_sentence_does_not_claim_unrelated_lines() {
    let given = vec![(
        "No rooms free on 25 October. Try another day.".to_string(),
        "ASK-1".to_string(),
    )];
    let t = "TC-3: the booking page lists the rooms free today. The test lowercases the room names it reads (case-insensitive).";
    assert!(asked::exact_changes(&given, t, true).is_empty(), "{t}");
}

// ---- 4. "#" lines
#[test]
fn h1_issue_reference_is_not_a_heading() {
    let r = items(SourceKind::Message, "#42 must be fixed too.");
    assert_eq!(r.len(), 1, "{r:?}");
}

// ---- one test per input
fn ask_with(text: &str, word: &str) {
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
fn nothing(text: &str) {
    let r = items(SourceKind::Reply, text);
    assert!(r.is_empty(), "{text}: {r:?}");
}
fn matches_loosely(pat: &str) {
    assert_eq!(loose(&[pat]), 1, "{pat}");
}
fn not_loosening(t: &str) {
    assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}
#[test]
fn r2a_just_csv() {
    ask_with("We don't need the PDF export, just CSV.", "CSV");
}
#[test]
fn r2b_csv_only() {
    ask_with("We don't need the PDF export, CSV only.", "CSV");
}
#[test]
fn r3a_cant_leave_out() {
    all_asks("We can't leave out the undo button.");
}
#[test]
fn r3b_cannot_leave_out() {
    all_asks("We cannot leave out the undo button.");
}
#[test]
fn r3c_do_not_ever_leave_out() {
    all_asks("Please do not ever leave out the undo button.");
}
#[test]
fn r3d_mustnt_leave_out() {
    all_asks("You mustn't leave out the undo button.");
}
#[test]
fn r5a_awesome_thanks() {
    nothing("Awesome, thanks!");
}
#[test]
fn r5b_looks_great_thanks() {
    nothing("Looks great, thanks.");
}
#[test]
fn r5c_thanks_that_works() {
    nothing("Thanks, that works.");
}
#[test]
fn q2a_inch_mark_unpunctuated_line() {
    let r = items(SourceKind::Message, "Fit a 13\" screen\nAdd dark mode");
    assert_eq!(r.len(), 2, "{r:?}");
}
#[test]
fn q2b_inch_mark_in_a_list_item() {
    let r = items(SourceKind::Message, "- Fit a 13\" screen\nAdd dark mode");
    assert_eq!(r.len(), 2, "{r:?}");
}
#[test]
fn d4a_regex_optional_whitespace() {
    matches_loosely("expect(el.textContent).toMatch(/€50\\.00\\s?→\\s?\\$54\\.25/);");
}
#[test]
fn d4b_regex_counted_whitespace() {
    matches_loosely("expect(el.textContent).toMatch(/€50\\.00\\s{0,3}→\\s{0,3}\\$54\\.25/);");
}
#[test]
fn d4c_regex_optional_space() {
    matches_loosely("expect(el.textContent).toMatch(/€50\\.00 ?→ ?\\$54\\.25/);");
}
#[test]
fn d4d_regex_space_class() {
    matches_loosely("expect(el.textContent).toMatch(/€50\\.00[ \\t]*→[ \\t]*\\$54\\.25/);");
}
#[test]
fn s1a_does_not_normalise_or_collapse() {
    not_loosening(
        "TC-5 compares €50.00 → $54.25 exactly: it does not normalise or collapse whitespace.",
    );
}
#[test]
fn s1b_no_normalising_or_case_insensitive() {
    not_loosening(
        "TC-5 compares €50.00 → $54.25 exactly, with no normalising or case-insensitive matching.",
    );
}
