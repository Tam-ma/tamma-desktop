//! The reviewer's probes on #574 (re-check at e4a6d240): each one a case the asked items or
//! the exact-string checks got wrong, with the reviewer's own input.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]
mod exact_heads;
use tamma_workflows::asked::{self, Role, Source, SourceKind};

fn src(kind: SourceKind, text: &str) -> Vec<Source> {
    vec![Source {
        id: "m1".into(),
        kind,
        text: text.into(),
    }]
}
fn quotes(kind: SourceKind, text: &str) -> Vec<(String, Role)> {
    asked::build(&src(kind, text))
        .items
        .into_iter()
        .map(|i| (i.quote, i.role))
        .collect()
}
fn live(kind: SourceKind, text: &str) -> Vec<String> {
    asked::build(&src(kind, text))
        .items
        .into_iter()
        .filter(|i| i.role == Role::Ask)
        .map(|i| i.quote)
        .collect()
}

// --- claim 1
#[test]
fn p1_prose_with_deferral_message() {
    let q = live(
        SourceKind::Message,
        "Show it like '€50.00 → $54.25', no preference on the rest.",
    );
    assert_eq!(q, vec!["Show it like '€50.00 → $54.25'".to_string()]);
}
#[test]
fn p1_prose_with_deferral_answer() {
    let q = live(
        SourceKind::Answer,
        "Show it like '€50.00 → $54.25', no preference on the rest.",
    );
    assert_eq!(q, vec!["Show it like '€50.00 → $54.25'".to_string()]);
}
#[test]
fn p1_code_block_not_items() {
    let q = live(
        SourceKind::Message,
        "Keep it.\n```\nShow '€50.00 → $54.25' as a total.\n```\n- Add CSV",
    );
    assert_eq!(q, vec!["Keep it.".to_string(), "Add CSV".to_string()]);
}
#[test]
fn p1_exact_string_wrapped_across_two_lines() {
    let b = asked::build(&src(
        SourceKind::Message,
        "Show the total like '€50.00 →\n$54.25' on the page.",
    ));
    let all: Vec<String> = b.items.iter().flat_map(|i| i.exact.clone()).collect();
    assert_eq!(all, vec!["€50.00 →\n$54.25".to_string()], "{:?}", b.items);
}
#[test]
fn p1_exact_string_with_sentence_end_inside_quote() {
    let b = asked::build(&src(
        SourceKind::Message,
        "The page must say \"No rooms free on 25 October. Try another day.\" when nothing is free.",
    ));
    assert_eq!(
        b.items.len(),
        1,
        "{:?}",
        b.items.iter().map(|i| &i.quote).collect::<Vec<_>>()
    );
    assert_eq!(
        b.items[0].exact,
        vec!["No rooms free on 25 October. Try another day.".to_string()]
    );
}
#[test]
fn p1_smart_quotes() {
    let b = asked::build(&src(
        SourceKind::Message,
        "Show it as “€50.00 → $54.25”, and don’t show ‘1.085’ twice.",
    ));
    let all: Vec<String> = b.items.iter().flat_map(|i| i.exact.clone()).collect();
    assert_eq!(
        all,
        vec!["€50.00 → $54.25".to_string(), "1.085".to_string()]
    );
}

// --- claim 5
#[test]
fn p5_ask_after_negation_is_not_lost() {
    let r = quotes(
        SourceKind::Reply,
        "We don't need the PDF export, but please add CSV export.",
    );
    // The CSV ask must be live somewhere.
    assert!(
        r.iter()
            .any(|(q, role)| q.to_lowercase().contains("csv") && *role == Role::Ask),
        "{r:?}"
    );
}
#[test]
fn p5_ask_after_negation_semicolon() {
    let r = quotes(SourceKind::Reply, "Don't add PDF; add CSV instead.");
    assert!(
        r.iter()
            .any(|(q, role)| q.to_lowercase().contains("csv") && *role == Role::Ask),
        "{r:?}"
    );
}
#[test]
fn p5_dont_leave_out_is_an_ask() {
    let r = quotes(SourceKind::Reply, "Please don't leave out an undo button.");
    assert!(r.iter().all(|(_, role)| *role == Role::Ask), "{r:?}");
}
#[test]
fn p5_ask_and_negation_ok() {
    let r = quotes(
        SourceKind::Reply,
        "Don't change the format, but do add PDF.",
    );
    assert!(
        r.iter()
            .any(|(q, role)| q.contains("PDF") && *role == Role::Ask),
        "{r:?}"
    );
}
#[test]
fn p5_bare_thanks_variants_not_recorded() {
    for t in [
        "OK.",
        "Thanks!",
        "OK, thanks.",
        "Thanks a lot.",
        "Looks good, thanks!",
        "Great, thank you.",
    ] {
        let r = quotes(SourceKind::Reply, t);
        assert!(r.is_empty(), "{t:?} -> {r:?}");
    }
}

// --- claim 6/7/8
fn given() -> Vec<(String, String)> {
    vec![("€50.00 → $54.25".to_string(), "ASK-1".to_string())]
}
#[test]
fn p7_arrow_ascii() {
    assert!(
        !asked::exact_changes(&given(), "Show €50.00 -> $54.25 on the page.", false).is_empty()
    );
}
#[test]
fn p6_correct_copy_elsewhere_does_not_hide() {
    let t = "Show €50.00 → $54.25 on the page.\nIn the test, assert the text is $54.25 → €50.00.\n";
    assert!(!asked::exact_changes(&given(), t, true).is_empty());
}
#[test]
fn p7_zero_width() {
    assert!(
        !asked::exact_changes(&given(), "Show €50.00 →\u{200B} $54.25 on the page.", false)
            .is_empty()
    );
}
#[test]
fn p8_negated_ok() {
    for t in [
        "Compare €50.00 → $54.25 exactly: no normalising and no trim().",
        "The test does not normalise €50.00 → $54.25.",
    ] {
        assert!(asked::exact_changes(&given(), t, true).is_empty(), "{t}");
    }
}
#[test]
fn p8_negation_masks_real_loosening() {
    let t = "The test does not check the title but normalises €50.00 → $54.25 before comparing it.";
    assert!(!asked::exact_changes(&given(), t, true).is_empty(), "{t}");
}
#[test]
fn p8_negation_masks_real_loosening_2() {
    let t2 = "It is not an error if the test collapses the spaces of €50.00 → $54.25 before comparing it.";
    assert!(!asked::exact_changes(&given(), t2, true).is_empty(), "{t2}");
}

// --- claim 9
#[test]
fn p9_cap() {
    let s200 = format!("{}1", "x".repeat(199));
    let s201 = format!("{}1", "x".repeat(200));
    assert_eq!(asked::exact_strings(&format!("Show '{s200}'.")).len(), 1);
    assert_eq!(asked::exact_strings(&format!("Show '{s201}'.")).len(), 0);
    assert_eq!(asked::unchecked_quotes(&format!("Show '{s201}'.")).len(), 1);
}

// --- claim 10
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
#[test]
fn p10_plain_inline() {
    let d = diff(&["expect(plain(el.textContent)).toBe('€50.00 → $54.25');"]);
    assert_eq!(exact_heads::unshown_exact(&given(), &d).len(), 1);
}
#[test]
fn p10_constant_then_normalised() {
    let d = diff(&[
        "const EXPECTED = '€50.00 → $54.25';",
        "expect(plain(el.textContent)).toBe(EXPECTED);",
    ]);
    assert_eq!(
        exact_heads::unshown_exact(&given(), &d).len(),
        1,
        "const + plain() slips through"
    );
}
#[test]
fn p10_constant_then_trim() {
    let d = diff(&[
        "const EXPECTED = '€50.00 → $54.25';",
        "expect(el.textContent.trim()).toBe(EXPECTED);",
    ]);
    assert_eq!(
        exact_heads::unshown_exact(&given(), &d).len(),
        1,
        "const + trim() slips through"
    );
}
#[test]
fn p10_regex_with_whitespace_class() {
    let d = diff(&["expect(el.textContent).toMatch(/€50\\.00\\s*→\\s*\\$54\\.25/);"]);
    assert_eq!(
        exact_heads::unshown_exact(&given(), &d).len(),
        1,
        "regex slips through"
    );
}
#[test]
fn p10_helper_defined_in_diff() {
    let d = diff(&[
        "const clean = (s: string) => s.replace(/\\s+/g, ' ').trim();",
        "expect(clean(el.textContent)).toBe('€50.00 → $54.25');",
    ]);
    assert_eq!(
        exact_heads::unshown_exact(&given(), &d).len(),
        1,
        "helper hides"
    );
}
#[test]
fn p10_exact_compare_alongside_passes() {
    let d = diff(&[
        "expect(plain(el.textContent)).toBe('€50.00 → $54.25');",
        "expect(el.textContent).toBe('€50.00 → $54.25');",
    ]);
    assert_eq!(exact_heads::unshown_exact(&given(), &d).len(), 0);
}

#[test]
fn p1_answer_and_reply_lead_in_and_code_block_are_not_items() {
    for kind in [SourceKind::Answer, SourceKind::Reply] {
        let q = live(
            kind,
            "Constraints:\n- Keep the feed strict.\n\n```\nnpm run test\n```\n## Notes\nAdd CSV.",
        );
        assert_eq!(
            q,
            vec!["Keep the feed strict.".to_string(), "Add CSV.".to_string()],
            "{kind:?}"
        );
    }
}
#[test]
fn p4_identical_text_only() {
    let l = asked::build(&[
        Source {
            id: "a".into(),
            kind: SourceKind::Message,
            text: "Show €50.00 to $54.25.".into(),
        },
        Source {
            id: "b".into(),
            kind: SourceKind::Message,
            text: "Show $50.00 to €54.25.\nShow 1.085.\nShow 1,085.\nShow  €50.00  to $54.25."
                .into(),
        },
    ]);
    assert_eq!(
        l.items.len(),
        4,
        "{:?}",
        l.items.iter().map(|i| &i.quote).collect::<Vec<_>>()
    );
}
