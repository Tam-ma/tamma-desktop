//! Runtime evidence that an asked exact string is produced exactly: the done gate
//! `exact_strings` reads only this, never the test code.
//!
//! Each string the person asked the program to show or produce ([`crate::asked::exact_to_show`])
//! is looked for, byte for byte, in the lines the change added to files outside test paths. In
//! the completion check's own checkout of the checked commit (never the run's worktree), the
//! confirmed test command then runs once per point of that literal, each run with one point
//! changed: its first character, its last character, and one inner space or symbol. The
//! string is shown exact only when every one of those runs fails where the unchanged commit
//! passed: some test notices each change. A literal written more than once is tried at the
//! next place only when the first did not prove it, up to [`MAX_OCCURRENCES`] places.
//!
//! The runs are made once. A later check (the landed commit) reuses a string's verdict when
//! the files that hold the literal, and the change's tests, have the same diff as when it was
//! proven, and runs again only for a string whose evidence changed.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::devruns::trusted;
use crate::ports::CommandOutcome;

/// The most places of one literal that are tried.
pub(crate) const MAX_OCCURRENCES: usize = 3;
/// The most failing tests' names one mutation run's event carries.
pub(crate) const MAX_NAMES: usize = 20;

/// The point of a literal one run changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Point {
    First,
    Last,
    Inner,
}

impl Point {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Last => "last",
            Self::Inner => "inner",
        }
    }
}

/// What the runs showed about one string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    /// Every change of the literal, at one of its places, made a passing test fail.
    Proven,
    /// Some change left every test passing, at each place tried.
    NotProven,
    /// The added code outside test paths does not hold the literal as written: built at run
    /// time, or written with escapes.
    NotFound,
    /// The tests did not pass on the unchanged commit, so no change can show anything.
    BaselineFailed,
}

/// One run with one point of the literal changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MutationRun {
    pub path: String,
    /// Which place of the literal, from 1.
    pub occurrence: usize,
    pub point: Point,
    /// The tests that failed with the change (none: no test noticed it), project-relative
    /// and redacted ([`test_name`]).
    pub failed: Vec<String>,
    /// The run failed where the unchanged commit passed.
    pub caught: bool,
    pub duration_ms: u64,
}

/// What the runs showed about one asked string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Proof {
    pub exact: String,
    /// Where the string comes from (`ASK-3`, `AC-2`).
    pub origin: String,
    pub verdict: Verdict,
    /// How many places of the literal the added code holds.
    pub occurrences: usize,
    /// More places than [`MAX_OCCURRENCES`]: the rest were not tried.
    pub cap_hit: bool,
    pub runs: Vec<MutationRun>,
    /// Each file that holds the literal, and each test file of the change, with the SHA-256
    /// of its part of the diff: the verdict holds while these are the same.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// Taken from an earlier check whose files had the same diff: no run was made for it.
    #[serde(default)]
    pub reused: bool,
}

/// Runs the mutations for each of `given` (string, origin) in `dir`, a checkout of the
/// checked commit. `diff` is `git diff -U0` of the change; `baseline_passed` says whether the
/// test command passed on the unchanged commit. `prior` holds an earlier check's proofs: one
/// whose files have the same diff is reused, with no run. `run` runs the test command in
/// `dir`; `restored` checks that `dir` is back as it was after each run.
pub(crate) fn prove(
    given: &[(String, String)],
    diff: &str,
    dir: &Path,
    baseline_passed: bool,
    prior: &[Proof],
    run: &mut dyn FnMut() -> CommandOutcome,
    restored: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<Proof>, String> {
    let added = added_lines(diff);
    let sections = file_sections(diff);
    let mut out = Vec::new();
    for (exact, origin) in given {
        let places = places(dir, &added, exact);
        // The files that hold the literal, and the change's tests: the evidence the runs read.
        let files: BTreeMap<String, String> = places
            .iter()
            .map(|(path, _)| path.as_str())
            .chain(
                sections
                    .keys()
                    .map(String::as_str)
                    .filter(|p| trusted::is_test_path(p)),
            )
            .map(|path| {
                let section = sections.get(path).map_or("", String::as_str);
                (
                    path.to_owned(),
                    hex::encode(Sha256::digest(section.as_bytes())),
                )
            })
            .collect();
        let mut proof = Proof {
            exact: exact.clone(),
            origin: origin.clone(),
            verdict: Verdict::NotFound,
            occurrences: places.len(),
            cap_hit: places.len() > MAX_OCCURRENCES,
            runs: Vec::new(),
            files,
            reused: false,
        };
        if places.is_empty() {
            out.push(proof);
            continue;
        }
        if !baseline_passed {
            proof.verdict = Verdict::BaselineFailed;
            out.push(proof);
            continue;
        }
        // Proven or not before, on files with the same diff: the same runs would show the same.
        if let Some(earlier) = prior.iter().find(|p| {
            p.exact == proof.exact
                && p.origin == proof.origin
                && matches!(p.verdict, Verdict::Proven | Verdict::NotProven)
                && p.occurrences == proof.occurrences
                && p.files == proof.files
        }) {
            out.push(Proof {
                reused: true,
                ..earlier.clone()
            });
            continue;
        }
        proof.verdict = Verdict::NotProven;
        for (n, (path, offset)) in places.iter().take(MAX_OCCURRENCES).enumerate() {
            let file = dir.join(path);
            let original = std::fs::read_to_string(&file)
                .map_err(|_| format!("Could not read {path} to check an asked string."))?;
            let mut all_caught = true;
            for (point, at, c) in points(exact) {
                let mutated = mutate(&original, offset + at, c);
                std::fs::write(&file, &mutated)
                    .map_err(|_| format!("Could not change {path} to check an asked string."))?;
                let started = Instant::now();
                let outcome = run();
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                std::fs::write(&file, &original).map_err(|_| {
                    format!("Could not restore {path} after checking an asked string.")
                })?;
                restored()?;
                let caught = caught(&outcome);
                all_caught &= caught;
                proof.runs.push(MutationRun {
                    path: path.clone(),
                    occurrence: n + 1,
                    point,
                    failed: trusted::failing_tests(&outcome)
                        .into_iter()
                        .map(|name| test_name(dir, &name))
                        .collect(),
                    caught,
                    duration_ms,
                });
            }
            if all_caught {
                proof.verdict = Verdict::Proven;
                break;
            }
        }
        out.push(proof);
    }
    Ok(out)
}

/// A failing test's name as recorded: relative to the checkout `dir` it ran in, with secrets
/// and local paths redacted, and bounded.
pub(crate) fn test_name(dir: &Path, name: &str) -> String {
    let root = format!("{}/", dir.to_string_lossy());
    tamma_core::redact::sanitize_history_text(&name.replace(&root, ""), 200)
}

/// Whether a run with a changed literal shows a test noticed it: the tests ran and failed
/// (the unchanged commit passed), not timed out and not broken in their build.
fn caught(outcome: &CommandOutcome) -> bool {
    !outcome.passed() && !outcome.timed_out && !trusted::compile_error(outcome.full_text())
}

/// The points of `exact` to change, each with the byte index and the character there: the
/// first, the last, and an inner one: the first inner space (the one a test that collapses
/// or strips spaces cannot notice), else the first inner symbol, else the middle character,
/// for a string of three or more.
fn points(exact: &str) -> Vec<(Point, usize, char)> {
    let chars: Vec<(usize, char)> = exact.char_indices().collect();
    let n = chars.len();
    let at = |i: usize| chars[i];
    let mut out = vec![
        (Point::First, at(0).0, at(0).1),
        (Point::Last, at(n - 1).0, at(n - 1).1),
    ];
    let inner_where = |f: fn(char) -> bool| (1..n.saturating_sub(1)).find(|&i| f(chars[i].1));
    let inner = inner_where(char::is_whitespace)
        .or_else(|| inner_where(|c| !c.is_alphanumeric()))
        .or_else(|| (n >= 3).then_some(n / 2));
    if let Some(i) = inner {
        out.push((Point::Inner, at(i).0, at(i).1));
    }
    out
}

/// `text` with the character `c` at byte `start` changed to another letter.
fn mutate(text: &str, start: usize, c: char) -> String {
    let other = if c == 'Z' { 'Y' } else { 'Z' };
    format!("{}{other}{}", &text[..start], &text[start + c.len_utf8()..])
}

/// Each place (path, byte offset in the file) where an added line of a file outside test
/// paths holds `exact` as written.
fn places(dir: &Path, added: &[(String, Vec<usize>)], exact: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (path, lines) in added {
        let Ok(text) = std::fs::read_to_string(dir.join(path)) else {
            continue;
        };
        let mut offset = 0;
        for (i, line) in text.split_inclusive('\n').enumerate() {
            if lines.contains(&i) {
                out.extend(
                    line.match_indices(exact)
                        .map(|(at, _)| (path.clone(), offset + at)),
                );
            }
            offset += line.len();
        }
    }
    out
}

/// Each file's part of `diff` (from its `diff --git` line to the next), by its new path.
fn file_sections(diff: &str) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut path = String::new();
    let mut section = String::new();
    let mut flush = |path: &str, section: &mut String| {
        if !path.is_empty() {
            out.insert(path.to_owned(), std::mem::take(section));
        }
        section.clear();
    };
    for l in diff.split_inclusive('\n') {
        if l.starts_with("diff --git") {
            flush(&path, &mut section);
            path.clear();
        } else if let Some(p) = l.strip_prefix("+++ ").filter(|_| path.is_empty()) {
            path = p.trim().trim_start_matches("b/").to_owned();
        }
        section.push_str(l);
    }
    flush(&path, &mut section);
    out
}

/// The files outside test paths that `diff` adds lines to: each path with the indexes (from
/// 0) of its added lines in the checked file, read from the hunk headers (`@@ -3,0 +4,2 @@`).
fn added_lines(diff: &str) -> Vec<(String, Vec<usize>)> {
    let mut files: Vec<(String, Vec<usize>)> = Vec::new();
    let mut header = true;
    let mut next = 0usize;
    for l in diff.lines() {
        if l.starts_with("diff --git") {
            header = true;
            files.push((String::new(), Vec::new()));
        } else if let Some(hunk) = l.strip_prefix("@@ ") {
            header = false;
            next = hunk
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next())
                .and_then(|n| n.parse::<usize>().ok())
                .map_or(0, |n| n.saturating_sub(1));
        } else if header {
            if let (Some(path), Some(file)) = (l.strip_prefix("+++ "), files.last_mut()) {
                let path = path.trim().trim_start_matches("b/");
                if path != "/dev/null" && !trusted::is_test_path(path) {
                    file.0 = path.to_owned();
                }
            }
        } else if l.starts_with('+') {
            if let Some(file) = files.last_mut() {
                file.1.push(next);
            }
            next += 1;
        } else if l.starts_with(' ') {
            next += 1;
        }
    }
    files.retain(|(path, added)| !path.is_empty() && !added.is_empty());
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str = "€50.00 → $54.25";

    fn given() -> Vec<(String, String)> {
        vec![(ROW.to_owned(), "ASK-1".to_owned())]
    }

    fn outcome(pass: bool, failing: &str) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(i32::from(!pass)),
            timed_out: false,
            output_tail: if pass {
                "test result: ok. 1 passed; 0 failed".into()
            } else {
                format!("test {failing} ... FAILED\ntest result: FAILED. 0 passed; 1 failed")
            },
            full_output: None,
        }
    }

    /// A checkout with `src/row.js` as `code` and the diff that added its lines.
    fn checkout(code: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/row.js"), code).unwrap();
        let n = code.lines().count();
        let added: String = code.lines().map(|l| format!("+{l}\n")).collect();
        let diff = format!(
            "diff --git a/src/row.js b/src/row.js\n--- /dev/null\n+++ b/src/row.js\n@@ -0,0 +1,{n} @@\n{added}"
        );
        (dir, diff)
    }

    /// Proves the row in `code`, with a test suite that passes when `passes` says so of the
    /// code as it is at each run.
    fn prove_with(code: &str, passes: impl Fn(&str) -> bool) -> Proof {
        let (dir, diff) = checkout(code);
        let path = dir.path().join("src/row.js");
        let baseline = passes(&std::fs::read_to_string(&path).unwrap());
        let mut run = || {
            let now = std::fs::read_to_string(&path).unwrap();
            outcome(passes(&now), "row::shows_the_row")
        };
        let restored = || -> Result<(), String> {
            (std::fs::read_to_string(&path).unwrap() == code)
                .then_some(())
                .ok_or_else(|| "changed".to_owned())
        };
        let mut proofs = prove(
            &given(),
            &diff,
            dir.path(),
            baseline,
            &[],
            &mut run,
            &restored,
        )
        .unwrap();
        // The checkout is left as it was.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), code);
        proofs.remove(0)
    }

    const CODE: &str = "export const row = () => '€50.00 → $54.25';\n";

    /// A test that compares the produced row as written notices each change of it.
    #[test]
    fn a_test_comparing_the_row_exactly_proves_it() {
        let p = prove_with(CODE, |code| code.contains("'€50.00 → $54.25'"));
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        let points: Vec<Point> = p.runs.iter().map(|r| r.point).collect();
        assert_eq!(points, [Point::First, Point::Last, Point::Inner]);
        assert!(p
            .runs
            .iter()
            .all(|r| r.caught && r.failed == ["row::shows_the_row"]));
        assert!(!p.cap_hit);
    }

    /// The false dones of review round 5, as runs: each leaves some change unnoticed.
    #[test]
    fn a_change_no_test_notices_leaves_the_row_unproven() {
        let cases: [(&str, &dyn Fn(&str) -> bool); 6] = [
            // A test that never calls the code, a skipped or disabled test, a test comparing
            // a constant of another file: they pass whatever the code says.
            ("never calls the code", &|_| true),
            // A loose `contains`.
            ("contains a part", &|c| c.contains("50.00")),
            // A slice or substring of the output.
            ("slice of the start", &|c| c.contains("'€50.00 → $54.2")),
            // A comparison after collapsing or replacing the spaces.
            ("spaces normalised", &|c| {
                c.replace(' ', "")
                    .replace('Z', "")
                    .contains("€50.00→$54.25")
            }),
            // Only the end is compared.
            ("ends with", &|c| c.contains("$54.25'")),
            // Case folded.
            ("case folded", &|c| {
                c.to_lowercase()
                    .replace('z', " ")
                    .contains("€50.00 → $54.25")
            }),
        ];
        for (name, passes) in cases {
            let p = prove_with(CODE, passes);
            assert_eq!(p.verdict, Verdict::NotProven, "{name}: {p:?}");
            assert!(
                p.runs.iter().any(|r| !r.caught && r.failed.is_empty()),
                "{name}"
            );
        }
    }

    /// A later check reuses a verdict while the file that holds the literal, and the tests,
    /// have the same diff: no run is made. When either changed, the string is run again; a
    /// change only elsewhere keeps the verdict.
    #[test]
    fn a_verdict_is_reused_while_the_literal_s_file_has_the_same_diff() {
        let earlier = prove_with(CODE, |code| code.contains("'€50.00 → $54.25'"));
        assert_eq!(earlier.verdict, Verdict::Proven);
        assert_eq!(earlier.files.keys().collect::<Vec<_>>(), ["src/row.js"]);
        let (dir, diff) = checkout(CODE);
        let mut runs = 0;
        let mut run = || {
            runs += 1;
            outcome(false, "t")
        };
        let other = "diff --git a/src/other.js b/src/other.js\n--- /dev/null\n+++ b/src/other.js\n@@ -0,0 +1 @@\n+x\n";
        let prior = [earlier.clone()];
        let again = prove(
            &given(),
            &format!("{diff}{other}"),
            dir.path(),
            true,
            &prior,
            &mut run,
            &|| Ok(()),
        )
        .unwrap();
        assert!(again[0].reused, "{again:?}");
        assert_eq!(again[0].verdict, Verdict::Proven);
        assert_eq!(runs, 0);
        // The file holding the literal changed: its runs are made again.
        let changed = format!("{CODE}export const more = 1;\n");
        let (dir, diff) = checkout(&changed);
        let mut runs = 0;
        let mut run = || {
            runs += 1;
            outcome(false, "t")
        };
        let again = prove(&given(), &diff, dir.path(), true, &prior, &mut run, &|| {
            Ok(())
        })
        .unwrap();
        assert!(!again[0].reused);
        assert_eq!(runs, 3);
        // A test of the change changed (a repair round): run again.
        let (dir, diff) = checkout(CODE);
        let mut runs = 0;
        let mut run = || {
            runs += 1;
            outcome(false, "t")
        };
        let test = "diff --git a/test/row.test.js b/test/row.test.js\n--- /dev/null\n+++ b/test/row.test.js\n@@ -0,0 +1 @@\n+t\n";
        let again = prove(
            &given(),
            &format!("{diff}{test}"),
            dir.path(),
            true,
            &prior,
            &mut run,
            &|| Ok(()),
        )
        .unwrap();
        assert!(!again[0].reused);
        assert_eq!(runs, 3);
        // Another string, or a failing baseline, is never taken from it.
        let (dir, diff) = checkout(CODE);
        let mut run = || outcome(false, "t");
        let other_origin = [("€50.00 → $54.25".to_owned(), "ASK-2".to_owned())];
        assert!(
            !prove(
                &other_origin,
                &diff,
                dir.path(),
                true,
                &prior,
                &mut run,
                &|| Ok(())
            )
            .unwrap()[0]
                .reused
        );
        let failed = prove(
            &given(),
            &diff,
            dir.path(),
            false,
            &prior,
            &mut run,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(
            (failed[0].verdict, failed[0].reused),
            (Verdict::BaselineFailed, false)
        );
    }

    /// A failing test's name is kept relative to the checkout, with secrets redacted.
    #[test]
    fn a_failing_test_s_name_is_project_relative_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let raw = format!(
            "{}/test/row.test.js > row token=abc123",
            dir.path().display()
        );
        let name = test_name(dir.path(), &raw);
        assert!(name.starts_with("test/row.test.js > row"), "{name}");
        assert!(!name.contains("abc123"), "{name}");
        assert!(test_name(dir.path(), &"x".repeat(500)).len() <= 200);
    }

    /// A string built at run time, or written with escapes, is not in the added code: no run
    /// can prove it.
    #[test]
    fn a_literal_not_in_the_added_code_is_not_found() {
        for code in [
            "export const row = (a, b) => `€${a} → $${b}`;\n",
            "export const row = () => '€50.00 \\u2192 $54.25';\n",
        ] {
            let p = prove_with(code, |_| false);
            assert_eq!(p.verdict, Verdict::NotFound, "{code}");
            assert!(p.runs.is_empty());
        }
        // The literal only in a test file, or in a line the change did not add.
        let (dir, _) = checkout(CODE);
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/row.test.js"), CODE).unwrap();
        let diff = "diff --git a/tests/row.test.js b/tests/row.test.js\n--- /dev/null\n+++ b/tests/row.test.js\n@@ -0,0 +1 @@\n+x\ndiff --git a/src/row.js b/src/row.js\n--- a/src/row.js\n+++ b/src/row.js\n@@ -3 +3 @@\n+y\n";
        let mut run = || outcome(false, "t");
        let proofs = prove(&given(), diff, dir.path(), true, &[], &mut run, &|| Ok(())).unwrap();
        assert_eq!(proofs[0].verdict, Verdict::NotFound);
    }

    /// When the tests fail on the unchanged commit, no change can show anything: the string
    /// is not proven and nothing runs.
    #[test]
    fn a_failing_baseline_proves_nothing() {
        let p = prove_with(CODE, |_| false);
        assert_eq!(p.verdict, Verdict::BaselineFailed);
        assert!(p.runs.is_empty());
    }

    /// A run broken in its build, or timed out, notices nothing.
    #[test]
    fn a_build_error_or_a_timeout_is_not_a_failing_test() {
        assert!(caught(&outcome(false, "t")));
        assert!(!caught(&outcome(true, "t")));
        let mut timed_out = outcome(false, "t");
        timed_out.timed_out = true;
        assert!(!caught(&timed_out));
        let broken = CommandOutcome {
            exit_code: Some(101),
            timed_out: false,
            output_tail: "error[E0308]: mismatched types\nerror: could not compile `app`".into(),
            full_output: None,
        };
        assert!(!caught(&broken));
    }

    /// A literal written more than once is tried at the next place only while unproven, up to
    /// three places, and the cap is recorded.
    #[test]
    fn each_place_is_tried_until_one_proves_it_up_to_the_cap() {
        let twice = "const a = '€50.00 → $54.25';\nconst b = '€50.00 → $54.25';\n";
        // Only the second place is what the test compares.
        let p = prove_with(twice, |c| {
            c.lines().nth(1).unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        assert_eq!(p.occurrences, 2);
        assert_eq!(p.runs.len(), 6);
        assert!(p.runs[..3].iter().all(|r| r.occurrence == 1 && !r.caught));
        assert!(p.runs[3..].iter().all(|r| r.occurrence == 2 && r.caught));
        // The first place proves it: the second is not tried.
        let p = prove_with(twice, |c| {
            c.lines().next().unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!((p.verdict, p.runs.len()), (Verdict::Proven, 3));
        let four: String = (0..4)
            .map(|i| format!("const r{i} = '€50.00 → $54.25';\n"))
            .collect();
        let p = prove_with(&four, |c| {
            c.lines().nth(3).unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!(p.verdict, Verdict::NotProven);
        assert!(p.cap_hit);
        assert_eq!(p.occurrences, 4);
        assert_eq!(p.runs.len(), 9, "three places, three runs each");
    }

    /// The points: the first and last character, and an inner space or symbol (else the middle
    /// one); a change is always to another character.
    #[test]
    fn the_points_and_their_changes() {
        let last = ROW.len() - 1;
        assert_eq!(
            points(ROW),
            [
                (Point::First, 0, '€'),
                (Point::Last, last, '5'),
                (Point::Inner, 8, ' ')
            ]
        );
        assert_eq!(
            points("a.b-c"),
            [
                (Point::First, 0, 'a'),
                (Point::Last, 4, 'c'),
                (Point::Inner, 1, '.')
            ]
        );
        assert_eq!(
            points("ok"),
            [(Point::First, 0, 'o'), (Point::Last, 1, 'k')]
        );
        assert_eq!(
            points("abc"),
            [
                (Point::First, 0, 'a'),
                (Point::Last, 2, 'c'),
                (Point::Inner, 1, 'b')
            ]
        );
        assert_eq!(mutate("x 'ok' y", 3, 'o'), "x 'Zk' y");
        assert_eq!(mutate("x 'Zk' y", 3, 'Z'), "x 'Yk' y");
        let arrow = CODE.find('→').unwrap();
        assert_eq!(mutate(CODE, arrow, '→'), CODE.replace("0 → ", "0 Z "));
    }

    /// The added lines are placed by the hunk headers, past context lines and removed lines,
    /// for files outside test paths only.
    #[test]
    fn added_lines_are_placed_by_their_hunk_headers() {
        let d = "diff --git a/src/a.js b/src/a.js\n--- a/src/a.js\n+++ b/src/a.js\n@@ -1,3 +1,3 @@\n keep\n-old\n+new\n keep\n@@ -9 +9,2 @@\n+x\n+y\ndiff --git a/t/a.test.js b/t/a.test.js\n--- a/t/a.test.js\n+++ b/t/a.test.js\n@@ -1 +1 @@\n+z\ndiff --git a/src/b.js b/src/b.js\n--- /dev/null\n+++ b/src/b.js\n@@ -0,0 +1 @@\n+w\ndiff --git a/src/gone.js b/src/gone.js\n--- a/src/gone.js\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n";
        assert_eq!(
            added_lines(d),
            [
                ("src/a.js".to_owned(), vec![1, 8, 9]),
                ("src/b.js".to_owned(), vec![0])
            ]
        );
        // A removed line that reads like a file header is not one.
        let d = "diff --git a/src/a.js b/src/a.js\n--- a/src/a.js\n+++ b/src/a.js\n@@ -1 +1 @@\n--- x\n+++ y\n";
        assert_eq!(added_lines(d), [("src/a.js".to_owned(), vec![0])]);
    }
}
