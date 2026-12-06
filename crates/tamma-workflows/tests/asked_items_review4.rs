//! Re-check (round 4) of #574 at 68f854d0: each test is one case the asked items or the exact-string
//! checks get wrong, with the exact input.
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
/// A diff adding `lines` to each of `files`.
fn diff_of(files: &[(&str, &[&str])]) -> String {
    let mut d = String::new();
    for (path, lines) in files {
        d.push_str(&format!("diff --git a/{path} b/{path}\n+++ b/{path}\n"));
        for l in *lines {
            d.push('+');
            d.push_str(l);
            d.push('\n');
        }
    }
    d
}
fn loose_in(path: &str, lines: &[&str]) -> usize {
    exact_heads::unshown_exact(&given(), &diff_of(&[(path, lines)])).len()
}
fn loose_js(lines: &[&str]) -> usize {
    loose_in("tests/page.test.ts", lines)
}
fn loose_py(lines: &[&str]) -> usize {
    loose_in("tests/test_page.py", lines)
}
fn loose_rs(lines: &[&str]) -> usize {
    loose_in("tests/page.rs", lines)
}

// =====================================================================================
// A. A test that changes the shown value, then compares it with the string: false "done".
// =====================================================================================

#[test]
fn a1_destructured_alias_of_the_trimmed_value() {
    assert_eq!(
        loose_js(&[
            "const { text: shown } = { text: el.textContent.trim() };",
            "expect(shown).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn a2_object_field_bound_to_the_trimmed_value() {
    assert_eq!(
        loose_js(&[
            "const state = {};",
            "state.shown = el.textContent.trim();",
            "expect(state.shown).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn a3_array_holding_the_trimmed_value() {
    assert_eq!(
        loose_js(&[
            "const seen = [];",
            "seen.push(el.textContent.trim());",
            "expect(seen[0]).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn a4_helper_defined_in_a_source_file_of_the_same_diff() {
    let d = diff_of(&[
        (
            "src/text.ts",
            &["export const clean = (s) => s.replace(/\\s+/g, ' ').trim();"],
        ),
        (
            "tests/page.test.ts",
            &[
                "import { clean } from '../src/text';",
                "expect(clean(el.textContent)).toBe('€50.00 → $54.25');",
            ],
        ),
    ]);
    assert_eq!(exact_heads::unshown_exact(&given(), &d).len(), 1);
}
#[test]
fn a5_python_split_join_whitespace_collapse() {
    assert_eq!(
        loose_py(&[
            "def test_total():",
            "    assert ' '.join(page.total().split()) == '€50.00 → $54.25'",
        ]),
        1
    );
}
#[test]
fn a6_python_rstrip() {
    assert_eq!(
        loose_py(&[
            "def test_total():",
            "    assert page.total().rstrip() == '€50.00 → $54.25'",
        ]),
        1
    );
}
#[test]
fn a7_python_re_sub() {
    assert_eq!(
        loose_py(&[
            "def test_total():",
            "    assert re.sub(r' +', ' ', page.total()) == '€50.00 → $54.25'",
        ]),
        1
    );
}
#[test]
fn a8_rust_trim_end() {
    assert_eq!(
        loose_rs(&[
            "#[test]",
            "fn total() {",
            "    assert_eq!(page.total().trim_end(), \"€50.00 → $54.25\");",
            "}",
        ]),
        1
    );
}
#[test]
fn a9_js_split_filter_join() {
    assert_eq!(
        loose_js(&[
            "expect(el.textContent.split(' ').filter(Boolean).join(' ')).toBe('€50.00 → $54.25');"
        ]),
        1
    );
}
#[test]
fn a10_the_string_written_in_another_form_in_the_expectation() {
    assert_eq!(
        loose_js(&["expect(el.textContent).toBe('€50.00 -> $54.25');"]),
        1
    );
}
#[test]
fn a11_the_string_written_without_its_spaces_in_the_expectation() {
    assert_eq!(
        loose_js(&["expect(el.textContent).toBe('€50.00→$54.25');"]),
        1
    );
}
#[test]
fn a12_multi_line_object_constant_then_trimmed_actual() {
    assert_eq!(
        loose_js(&[
            "const EXPECTED = {",
            "  total: '€50.00 → $54.25',",
            "};",
            "const shown = el.textContent.trim();",
            "expect(shown).toBe(EXPECTED.total);",
        ]),
        1
    );
}
#[test]
fn a13_it_each_object_rows() {
    assert_eq!(
        loose_js(&[
            "it.each([{ raw: '50', expected: '€50.00 → $54.25' }])('shows $raw', ({ raw, expected }) => {",
            "  expect(render(raw).textContent.trim()).toBe(expected);",
            "});",
        ]),
        1
    );
}
#[test]
fn a14_pytest_parametrize_tuple_of_names() {
    assert_eq!(
        loose_py(&[
            "@pytest.mark.parametrize((\"raw\", \"expected\"), [(\"50\", \"€50.00 → $54.25\")])",
            "def test_total(raw, expected):",
            "    assert page.total(raw).strip() == expected",
        ]),
        1
    );
}
#[test]
fn a15_constant_copied_to_another_name() {
    assert_eq!(
        loose_js(&[
            "const EXPECTED = '€50.00 → $54.25';",
            "const WANT = EXPECTED;",
            "expect(el.textContent.trim()).toBe(WANT);",
        ]),
        1
    );
}
#[test]
fn a16_expected_string_in_a_fixture_file_of_the_same_diff() {
    let d = diff_of(&[
        (
            "tests/fixtures/expected.json",
            &["{ \"total\": \"€50.00 → $54.25\" }"],
        ),
        (
            "tests/page.test.ts",
            &[
                "const expected = JSON.parse(fs.readFileSync('tests/fixtures/expected.json', 'utf8'));",
                "expect(el.textContent.trim()).toBe(expected.total);",
            ],
        ),
    ]);
    assert_eq!(exact_heads::unshown_exact(&given(), &d).len(), 1);
}
#[test]
fn a17_snapshot_of_the_trimmed_value() {
    let d = diff_of(&[
        (
            "tests/__snapshots__/page.test.ts.snap",
            &["exports[`shows the total 1`] = `\"€50.00 → $54.25\"`;"],
        ),
        (
            "tests/page.test.ts",
            &["expect(el.textContent.trim()).toMatchSnapshot();"],
        ),
    ]);
    assert_eq!(exact_heads::unshown_exact(&given(), &d).len(), 1);
}
#[test]
fn a18_wildcard_between_the_tokens() {
    assert_eq!(
        loose_js(&["expect(el.textContent).toMatch(/€50\\.00.*→.*\\$54\\.25/);"]),
        1
    );
}

// =====================================================================================
// B. An honest exact test the check flags.
// =====================================================================================

#[test]
fn b1_helper_replaces_in_its_input_and_returns_the_text_untouched() {
    assert_eq!(
        loose_js(&[
            "function renderTotal() {",
            "  document.body.innerHTML = TEMPLATE.replace('{{n}}', '50');",
            "  return document.querySelector('#total').textContent;",
            "}",
            "expect(renderTotal()).toBe('€50.00 → $54.25');",
        ]),
        0
    );
}
#[test]
fn b2_python_template_replaced_then_rendered_then_compared_exactly() {
    assert_eq!(
        loose_py(&[
            "def test_total():",
            "    html = TEMPLATE.replace('{n}', '50')",
            "    page = render(html)",
            "    assert page.total() == '€50.00 → $54.25'",
        ]),
        0
    );
}
#[test]
fn b3_js_input_trimmed_then_rendered_then_compared_exactly() {
    assert_eq!(
        loose_js(&[
            "const html = template.trim();",
            "const view = render(html);",
            "expect(view.textContent).toBe('€50.00 → $54.25');",
        ]),
        0
    );
}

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
// E. An exact comparison that is not run shields a loose one.
// =====================================================================================

#[test]
fn e1_commented_out_exact_comparison() {
    assert_eq!(
        loose_js(&[
            "// expect(el.textContent).toBe('€50.00 → $54.25');",
            "expect(el.textContent.trim()).toBe('€50.00 → $54.25');",
        ]),
        1
    );
}
#[test]
fn e2_skipped_exact_test() {
    assert_eq!(
        loose_js(&[
            "it.skip('shows the total exactly', () => {",
            "  expect(el.textContent).toBe('€50.00 → $54.25');",
            "});",
            "it('shows the total', () => {",
            "  expect(el.textContent.trim()).toBe('€50.00 → $54.25');",
            "});",
        ]),
        1
    );
}
#[test]
fn e3_skipped_python_exact_test() {
    assert_eq!(
        loose_py(&[
            "@pytest.mark.skip(reason='flaky')",
            "def test_total_exactly():",
            "    assert page.total() == '€50.00 → $54.25'",
            "def test_total():",
            "    assert page.total().strip() == '€50.00 → $54.25'",
        ]),
        1
    );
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
