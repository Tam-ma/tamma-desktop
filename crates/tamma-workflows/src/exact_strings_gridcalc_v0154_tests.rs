//! v0.1.54 benchmark run gridcalc-sort (wf-01a25197-c34c-76e4-bb5c-7e9e93eb2f22): the
//! pre-merge check `exact_strings` failed six times (`WORKFLOW.RUN.NOT_DONE` at events 5196,
//! 5255, 10131, 10209, 12572 and 12616) over 84 mutation runs (`WORKFLOW.EXACT_STRING.MUTATED`,
//! events 3547-13536). The run's last evidence held five strings that were never proven:
//! - ASK-10 `npm run calc`: not found. The ticket names the command that shows a value; the
//!   program never shows it (fixed in #627).
//! - AC-28, AC-29, AC-30 "=SUM(A1:A4)", "=SUM(A1:A3)", "=SUM(A1:B1)": not found. The program
//!   builds formula text when a delete rewrites it, so the code holds no literal; the tests
//!   compare it exactly (fixed in #627: proven through the change's added test lines).
//! - AC-34 "=B2*C2": not proven. The only places tried were in SPEC.md (#627 stopped trying
//!   prose documents), and after #627 it was still asked and not found. "Tests that assert
//!   formula text compare it exactly, for example "=B2*C2"" gives an example of a kind of
//!   text, not a string the program must show. Every test that holds it feeds it in as a
//!   cell's input, so no change can prove it, and the check could never pass.
//!
//! The fixtures are the run's own asked items (its `requirements.asked` record) and its
//! approved requirements document. The checkout keeps, from the run's last change, the lines
//! that hold the asked strings.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use super::*;

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gridcalc-v0154")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

/// What the done gate `exact_strings` asks of the run: the strings to show, by origin.
fn asked() -> Vec<(String, String)> {
    let ledger: crate::asked::Ledger = serde_json::from_str(&fixture("asked-ledger.json")).unwrap();
    assert_eq!(ledger.items.len(), 23, "ASK-1 to ASK-23 (event 804)");
    crate::asked::exact_to_show(&ledger, Some(&fixture("requirements.md")))
}

/// The run's toolbar buttons (public/index.html, the lines the change added).
const PAGE: &str = r#"<nav>
      <button type="button" data-testid="delete-col" id="delete-col">Delete column</button>
      <span class="sep"></span>
      <button type="button" data-testid="sort-asc" id="sort-asc"
              title="Sort the selected rows by the active cell's column, A to Z">Sort A→Z</button>
      <button type="button" data-testid="sort-desc" id="sort-desc"
              title="Sort the selected rows by the active cell's column, Z to A">Sort Z→A</button>
</nav>
"#;

/// The delete that rewrites formula text: it builds the text at run time, no literal of it.
const OPS: &str = "export const shrink = (f, edge) => f.replace(/([A-Z]+)(\\d+)\\)/, (_, c, r) => `${c}${r - edge})`);\n";

/// The run's tests (test/exact-strings.test.js): the formula text compared exactly, and the
/// sort's round trip, which feeds "=B2*C2" in and expects it back.
const TESTS: &str = r#"test('ac28_ac29_ac30_ac31_ac32_exact_formula_text_literal', () => {
  const last = deleteRows(list, 4, 1);
  assert.equal(last.A6, "=SUM(A1:A4)");
  assert.equal(values(last).A6, "10");

  const lastTwo = deleteRows(list, 3, 2);
  assert.equal(lastTwo.A5, "=SUM(A1:A3)");
  assert.equal(values(lastTwo).A5, "6");

  const col = deleteCols({ A1: '1', B1: '2', C1: '3', E1: "=SUM(A1:C1)" }, 2, 1);
  assert.equal(col.D1, "=SUM(A1:B1)");
  assert.equal(values(col).D1, "3");
});

test('ac15_sort_undo_restores_formula_text', () => {
  const sheet = {
    A2: 'z', B2: '2', C2: '5', D2: "=B2*C2",
  };
  const back = undoSort(sortRange(sheet));
  assert.equal(back.D2, "=B2*C2");
});
"#;

/// SPEC.md, which the run's change documents the sort and the fixes in. A prose document is
/// never a place: AC-1 was "proven" through a test that only read SPEC.md.
const SPEC: &str = "Sort A→Z (`sort-asc`) and Sort Z→A (`sort-desc`). Delete row 5 and A6 reads `=SUM(A1:A4)`; rows 4–5, `=SUM(A1:A3)`; column C, `=SUM(A1:B1)`. `=B2*C2` moves with its row.\n";

const FILES: &[(&str, &str)] = &[
    ("public/index.html", PAGE),
    ("src/ops.js", OPS),
    ("test/exact-strings.test.js", TESTS),
    ("SPEC.md", SPEC),
];

/// The checkout of the change, and its `git diff -U0`: each file added whole.
fn checkout() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let mut diff = String::new();
    for (path, body) in FILES {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
        let n = body.lines().count();
        let added: String = body.lines().map(|l| format!("+{l}\n")).collect();
        diff.push_str(&format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{n} @@\n{added}"
        ));
    }
    (dir, diff)
}

/// The run's ASK items and accepted criteria ask exactly the strings the program shows: the
/// three toolbar strings and the three formula texts a delete rewrites. Not the command that
/// shows a value (ASK-10, ASK-7, ASK-16, AC-27), not the formula a sorted row keeps working on
/// (ASK-14), and not the example of how tests compare formula text (AC-34).
#[test]
fn the_run_asks_only_the_strings_the_program_shows() {
    let asked = asked();
    let pairs: Vec<(&str, &str)> = asked
        .iter()
        .map(|(s, o)| (s.as_str(), o.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("Sort A→Z", "AC-1"),
            ("sort-asc", "AC-1"),
            ("Sort Z→A", "AC-1"),
            ("=SUM(A1:A4)", "AC-28"),
            ("=SUM(A1:A3)", "AC-29"),
            ("=SUM(A1:B1)", "AC-30"),
        ]
    );
}

/// Every string the run asks is proven on its change, at a place where the program shows it
/// (the page) or, for formula text built at run time, where a test compares it: the check
/// passes, with no false "Not done: exact_strings". SPEC.md is never a place.
#[test]
fn every_asked_string_of_the_run_is_proven_on_its_change() {
    let (dir, diff) = checkout();
    let originals: Vec<(PathBuf, &str)> = FILES
        .iter()
        .map(|(p, body)| (dir.path().join(p), *body))
        .collect();
    // `node --test` on the run's checkout: the page test reads each button as written, and
    // each compared formula text fails when it differs from what the delete produces (the
    // run's real mutations, events 3547-13536, and a replay of its last change agree).
    let mut run = || {
        let same = |p: &str| {
            let (path, body) = originals.iter().find(|(f, _)| f.ends_with(p)).unwrap();
            std::fs::read_to_string(path).unwrap() == *body
        };
        let pass = same("public/index.html") && same("test/exact-strings.test.js");
        CommandOutcome {
            exit_code: Some(i32::from(!pass)),
            timed_out: false,
            output_tail: if pass {
                "ℹ tests 2\nℹ pass 2\nℹ fail 0\n".into()
            } else {
                "✖ ac28_ac29_ac30_ac31_ac32_exact_formula_text_literal\nℹ tests 2\nℹ pass 1\nℹ fail 1\n"
                    .into()
            },
            full_output: None,
            report: None,
        }
    };
    let test = vec!["npm".to_owned(), "run".to_owned(), "test".to_owned()];
    let checked = Checked {
        diff: &diff,
        test: &test,
        dir: dir.path(),
        baseline: Baseline {
            passed: true,
            counted: true,
        },
    };
    let proofs = prove_in_place(&asked(), &checked, &[], &mut run, &|| Ok(())).unwrap();
    for p in &proofs {
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        assert_eq!(p.runs.len(), 3, "first, last and inner: {p:?}");
        assert!(
            p.runs.iter().all(|r| r.caught && r.path != "SPEC.md"),
            "{p:?}"
        );
        let formula = p.exact.starts_with('=');
        assert_eq!(p.in_tests, formula, "{p:?}");
        let place = if formula {
            "test/exact-strings.test.js"
        } else {
            "public/index.html"
        };
        assert!(p.runs.iter().all(|r| r.path == place), "{p:?}");
    }
    assert_eq!(proofs.len(), 6);
    // The checkout is left as it was.
    for (path, body) in &originals {
        assert_eq!(std::fs::read_to_string(path).unwrap(), *body);
    }
    // "=B2*C2" could never have been proven: each test that holds it also feeds it in.
    let b2 = [("=B2*C2".to_owned(), "AC-34".to_owned())];
    let p = prove_in_place(&b2, &checked, &[], &mut run, &|| Ok(())).unwrap();
    assert_eq!(p[0].verdict, Verdict::InputAlsoHolds, "{:?}", p[0]);
    assert!(p[0].runs.is_empty(), "{:?}", p[0]);
}
