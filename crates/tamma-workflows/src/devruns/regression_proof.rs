//! Tamma's own proof that a direct fix's new tests fail on the reviewed revision (#1227).
//!
//! After a review or the person sends work back, the fix round skips red, so nothing had shown
//! that its new tests catch what was reported. Once the fix passes the project's tests, Tamma
//! makes one scratch checkout and runs the new tests there twice, each run with a short limit
//! ([`crate::service::Limits::regression_proof_timeout`]):
//!
//! 1. with the fix: the control. A checkout that lacks something the tests need fails here, and
//!    so never reads as proof;
//! 2. with every changed file but the tests put back as reviewed: each new test must fail.
//!    The checkout is made afresh first, so nothing the first run left there is read.
//!
//! A test counts by its own result, in its own file. A run stopped at its limit is no result: a
//! test is said to hang only when it is the one test with no result and does the same when it
//! runs alone, right beside a quick pass of the same test with the fix ([`Workflows::runs_alone`]).
//!
//! What was seen is recorded as a closed code ([`RegressionProof::code`]). Only `proven` and
//! `proven_by_timeout` say the tests were proven; every other code says why they were not, and
//! none of them blocks the run. A new test that passes on the reviewed revision goes back to
//! the agent once, by name; a test for something that already worked may be right, so if it
//! still passes the run goes on with that recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::driver::{self, DEPENDENCY_FOLDERS, SHUTTING_DOWN};
use super::store::Facts;
use super::{runner_report, tracked_guard, trusted};
use crate::error::Result;
use crate::ports::CommandOutcome;
use crate::service::Workflows;

/// Every new test failed on the reviewed revision and passes with the fix.
pub const PROVEN: &str = "proven";
/// As [`PROVEN`], but the run of one new test does not end on the reviewed revision: alone, it
/// reaches the time limit there and ends well within it with the fix. That run may hang in the
/// test or after it, so it is never said that the test failed.
pub const PROVEN_BY_TIMEOUT: &str = "proven_by_timeout";
/// At least one new test passes on the reviewed revision too.
pub const PASSES_ON_REVIEWED: &str = "passes_on_reviewed";
/// The fix added no test.
pub const NO_NEW_TESTS: &str = "no_new_tests";
/// The fix only changed tests, and none of them failed on the reviewed revision.
pub const CHANGED_TESTS_NOT_PROVEN: &str = "changed_tests_not_proven";
/// Some new tests failed on the reviewed revision; others gave no result there.
pub const PARTLY_PROVEN: &str = "partly_proven";
/// The reviewed revision does not build, or a test file does not load, with the new tests.
pub const REVIEWED_BUILD_FAILED: &str = "reviewed_build_failed";
/// The runs do not name the new tests, so no result can be told to be theirs.
pub const TESTS_NOT_NAMED: &str = "tests_not_named";
/// The run on the reviewed revision reached the limit, and that could not be shown to be one new
/// test that does not end there.
pub const TIMEOUT_UNCLEAR: &str = "timeout_unclear";
/// A result with a new test's name may be another file's test.
pub const TESTS_AMBIGUOUS: &str = "tests_ambiguous";
/// The new tests share a file with product code Tamma cannot separate them from.
pub const TESTS_BESIDE_CODE: &str = "tests_beside_code";
/// The tests do not pass in the scratch checkout even with the fix.
pub const FIX_RUN_FAILED: &str = "fix_run_failed";
/// The tests do not end within the limit in the scratch checkout even with the fix.
pub const FIX_RUN_TIMED_OUT: &str = "fix_run_timed_out";
pub const NO_TEST_COMMAND: &str = "no_test_command";
pub const NO_GIT: &str = "no_git";
/// What the work looked like when it was reviewed was not recorded, or cannot be read.
pub const NO_REVIEWED_REVISION: &str = "no_reviewed_revision";
pub const CANCELLED: &str = "cancelled";
pub const DID_NOT_START: &str = "did_not_start";

/// The scratch checkout could not be made afresh between two runs.
const NOT_RESTORED: &str = "checkout_not_restored";

/// The work as the review saw it: the commit checked out then and the files that differed from it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedRevision {
    pub base: String,
    /// Each file's git blob, its link target ([`tracked_guard::SYMLINK_SNAPSHOT_PREFIX`]), or
    /// `None` when it was deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<(String, Option<String>)>,
}

impl ReviewedRevision {
    /// The worktree as it is now: `HEAD` (which the person or a sync may have moved past the
    /// run's base) and `files`, what `git status` shows against it. `None` with no commit.
    pub(super) fn now(
        git: &tamma_git::Git,
        root: &Path,
        files: Vec<(String, Option<String>)>,
    ) -> Option<Self> {
        let head = git
            .cmd(root)
            .args(["rev-parse", "--verify", "HEAD^{commit}"])
            .run()
            .ok()?;
        let base = head.text().trim().to_owned();
        (!base.is_empty()).then_some(ReviewedRevision { base, files })
    }
}

impl ReviewedRevision {
    /// The worktree as it is now, its uncommitted files read here. `None` when one cannot be.
    pub(super) fn taken(git: &tamma_git::Git, root: &Path) -> Option<Self> {
        let paths: Vec<String> = trusted::try_dirty_files(git, root)?
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        let (files, unreadable) = tracked_guard::snapshot_baseline_files_listing(git, root, &paths);
        if !unreadable.is_empty() {
            return None;
        }
        Self::now(git, root, files)
    }
}

impl Facts {
    /// What the run's rounds show together of the fix's new tests ([`RegressionProof::after`]).
    pub fn regression_shown(&self) -> Option<RegressionProof> {
        let last = self.regression_proof.clone()?;
        Some(last.after(self.regression_earlier.as_ref()))
    }

    /// Starts a new round: the fix so far was reviewed, and what follows is judged against it.
    pub(super) fn next_regression_round(&mut self, git: Option<&tamma_git::Git>, root: &Path) {
        self.regression_earlier = self
            .regression_shown()
            .or_else(|| self.regression_earlier.take());
        self.regression_proof = None;
        self.reviewed_revision = git.and_then(|g| ReviewedRevision::taken(g, root));
        self.fix_self_reviewed = false;
    }
}

/// What Tamma saw of a direct fix's new tests. Test names stay on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionProof {
    /// A closed code of this module (or the scratch checkout's).
    pub code: String,
    /// The tests the fix added.
    #[serde(default)]
    pub new_tests: u32,
    /// Those that failed on the reviewed revision.
    #[serde(default)]
    pub failed: u32,
    /// Those with no result there when the time limit was reached.
    #[serde(default)]
    pub timed_out: u32,
    /// Only "at least one test fails there" was shown: the fix changed tests, or some new
    /// tests' titles could not be read, so not every one of them was looked at by name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_least_one: bool,
    /// The fix also changed a test, or test code, that was there already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed_existing: bool,
    /// Those that pass there too, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub still_passing: Vec<String>,
    /// What the proof was made of (both revisions' files and the command): the same is never
    /// run twice.
    #[serde(default)]
    pub key: String,
    /// The worktree and test command the proof was made for, as the test run beside it was
    /// recorded: a later step with the same ones reads no file to find that nothing changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

impl RegressionProof {
    fn not_proven(code: &str) -> Self {
        RegressionProof {
            code: code.into(),
            ..Default::default()
        }
    }

    /// What two rounds of one run show together. The later round's proof is made on the work as
    /// the earlier round left it, so it says nothing of the earlier round's tests: those keep
    /// their own proof, and one round that is not proven leaves the whole not proven.
    pub(super) fn after(self, earlier: Option<&RegressionProof>) -> Self {
        let Some(e) = earlier else {
            return self;
        };
        if self.code == NO_NEW_TESTS {
            // No test changed since: what was shown of them still holds.
            return e.clone();
        }
        if e.code == NO_NEW_TESTS {
            return self;
        }
        let code = if !self.is_proven() {
            self.code.clone()
        } else if !e.is_proven() || e.code == PROVEN_BY_TIMEOUT {
            e.code.clone()
        } else {
            self.code.clone()
        };
        let mut still_passing = e.still_passing.clone();
        still_passing.extend(self.still_passing.iter().cloned());
        RegressionProof {
            code,
            new_tests: e.new_tests + self.new_tests,
            failed: e.failed + self.failed,
            timed_out: e.timed_out + self.timed_out,
            at_least_one: e.at_least_one || self.at_least_one || self.changed_existing,
            changed_existing: e.changed_existing || self.changed_existing,
            still_passing,
            ..self
        }
    }

    pub fn is_proven(&self) -> bool {
        matches!(self.code.as_str(), PROVEN | PROVEN_BY_TIMEOUT)
    }

    /// The code and counts: what events and the run's summary carry, never a name.
    pub fn codes(&self) -> Value {
        json!({
            "code": self.code,
            "proven": self.is_proven(),
            "newTests": self.new_tests,
            "failed": self.failed,
            "timedOut": self.timed_out,
            "stillPassing": self.still_passing.len(),
            "atLeastOne": self.at_least_one,
        })
    }

    /// One sentence for the reviewer and the person. It claims a proof only for a proven one.
    pub fn sentence(&self) -> String {
        match self.code.as_str() {
            PROVEN if self.at_least_one => "Tamma ran the test files the fix changed on the reviewed revision, where at least one test fails, and with the fix, where they pass.".into(),
            PROVEN => "Tamma ran the new tests on the reviewed revision, where they fail, and with the fix, where they pass.".into(),
            PROVEN_BY_TIMEOUT => {
                let hangs = match self.timed_out {
                    0 | 1 => "the run of one new test does not end".to_owned(),
                    n => format!("the runs of {n} new tests do not end"),
                };
                let others = match (self.failed, self.at_least_one) {
                    (0, _) => "",
                    (_, false) => " The other new tests fail there.",
                    (_, true) => " At least one other test fails there.",
                };
                format!("Tamma ran the new tests with the fix, where they pass, and on the reviewed revision, where {hangs} within the time limit, also when it runs alone.{others}")
            }
            PASSES_ON_REVIEWED => format!("Not proven: {} of the {} new tests also pass on the reviewed revision, so they do not show the reported problem.", self.still_passing.len(), self.new_tests),
            NO_NEW_TESTS => "The fix added no test.".into(),
            code => format!("Not proven: Tamma could not show that the new or changed tests fail on the reviewed revision ({code})."),
        }
    }
}

/// The note that sends the fix back, once, for the new tests in `names`.
pub(super) fn sent_back_note(names: &[String]) -> String {
    const SHOWN: usize = 20;
    let mut listed = names
        .iter()
        .take(SHOWN)
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN {
        listed.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    format!("Tamma ran your new tests on the reviewed revision, and these pass there too: {listed}. A regression test must fail without the fix. Change each so that it fails on the reviewed code for the reported problem. If one deliberately covers something that already worked, keep it and say so in `notes`: Tamma asks only once and records that it still passes there.")
}

/// A test file the fix changed (or a Rust file with the fix's inline tests).
#[derive(Debug, Clone, Default)]
struct TestFile {
    path: String,
    /// The lines the reviewed file does not hold.
    added: String,
    before: String,
    after: String,
}

impl TestFile {
    fn new(path: &str, before: String, after: String) -> Self {
        let lines: BTreeSet<&str> = before.lines().collect();
        let mut added = String::new();
        for l in after.lines().filter(|l| !lines.contains(l)) {
            added.push_str(l);
            added.push('\n');
        }
        TestFile {
            path: path.to_owned(),
            added,
            before,
            after,
        }
    }

    /// Whether anything but whole new tests (and comments) was added: a test the reviewed file
    /// held, or the code its tests share, is no longer there as it was.
    fn changes_what_was_there(&self) -> bool {
        // The file cut at each test's first line. Closing brackets move to another test when
        // one is added after the last, so they are not compared.
        let parts = |text: &str| {
            let mut parts = vec![String::new()];
            for l in text.lines() {
                let t = l.trim();
                if trusted::test_markers(t) > 0 {
                    parts.push(String::new());
                }
                let comment = t.starts_with("//") || (t.starts_with('#') && !t.starts_with("#["));
                if let Some(part) = parts.last_mut().filter(|_| !comment && !t.is_empty()) {
                    part.push_str(l.trim_end());
                    part.push('\n');
                }
            }
            for p in &mut parts {
                let kept = p
                    .trim_end_matches(|c: char| c.is_whitespace() || "})];,".contains(c))
                    .len();
                p.truncate(kept);
            }
            parts
        };
        if self.before.trim().is_empty() {
            return false;
        }
        let (was, now) = (parts(&self.before), parts(&self.after));
        was[0] != now[0] || was.iter().any(|p| !now.contains(p))
    }
}

/// A test by its file and its title as declared (a template with `${…}` included).
type Title = (String, String);

/// The tests the fix's lines declare.
#[derive(Debug, Default)]
struct Titles {
    new: Vec<Title>,
    /// Every test the changed files declare, when none of them is new.
    changed: Vec<Title>,
    /// The fix's lines hold more tests than the titles read from them.
    unread: bool,
}

fn titles(tests: &[TestFile], guards: &BTreeSet<String>) -> Titles {
    let nothing = BTreeSet::new();
    let zero = super::store::RunCounts::default();
    // A test moved from one changed file to another is not new.
    let before = tests
        .iter()
        .map(|t| t.before.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = Titles::default();
    for t in tests {
        let new = trusted::passing_new_tests(&trusted::RedInput {
            baseline: &zero,
            after: &zero,
            baseline_failing: None,
            baseline_ran: None,
            after_failing: &nothing,
            added_markers: 0,
            added_text: &t.added,
            before_text: &before,
            after_text: &t.after,
            only_tests_changed: false,
            output_names_red_file: false,
            baseline_rerun: None,
            guards,
            after_ran: None,
        });
        let more = trusted::test_markers(&t.after).saturating_sub(trusted::test_markers(&t.before));
        out.unread |= trusted::test_markers(&t.added).max(more) > count(new.len());
        out.new.extend(new.into_iter().map(|n| (t.path.clone(), n)));
    }
    if out.new.is_empty() {
        for t in tests {
            let d = trusted::declared_tests(&t.after);
            out.changed.extend(
                d.names
                    .into_iter()
                    .chain(d.templates)
                    .map(|n| (t.path.clone(), n)),
            );
        }
    }
    out
}

/// The longest piece of a title that stands in a file's source exactly as it reads.
fn source_piece(title: &str) -> &str {
    let mut rest = title;
    let mut best = "";
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| matches!(c, '\'' | '"' | '`' | '\\' | '$') || c.is_control())
            .unwrap_or(rest.len());
        if rest[..end].trim().len() > best.len() {
            best = rest[..end].trim();
        }
        rest = &rest[end..];
        rest = if rest.starts_with("${") {
            rest.find('}').map_or("", |i| &rest[i + 1..])
        } else {
            let mut chars = rest.chars();
            chars.next();
            chars.as_str()
        };
    }
    best
}

/// Whether `text` holds `piece`; a function's name only as a whole word.
fn holds(text: &str, piece: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let whole = piece.chars().all(word);
    text.match_indices(piece).any(|(at, m)| {
        !whole
            || !(text[..at].chars().next_back().is_some_and(word)
                || text[at + m.len()..].chars().next().is_some_and(word))
    })
}

fn extension(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.').map_or("", |(_, e)| e)
}

/// The titles another file may declare as well. Only `among` (path and text) can hold one when
/// given (the runs were of those files alone); else also any file of the checkout.
fn elsewhere(
    git: &tamma_git::Git,
    at: &Path,
    titles: &[Title],
    among: &[(&str, &str)],
    whole: bool,
) -> BTreeSet<Title> {
    const MOST: usize = 200;
    // Any source file: `a.test.ts` and `b.test.js` run together.
    let other = |file: &str, path: &str| file != path && as_file(file).is_some();
    let mut found: BTreeSet<Title> = titles
        .iter()
        .filter(|(path, title)| {
            let piece = source_piece(title);
            piece.is_empty()
                || among
                    .iter()
                    .any(|(file, text)| other(file, path) && holds(text, piece))
        })
        .cloned()
        .collect();
    if !whole || titles.is_empty() {
        return found;
    }
    let all = || titles.iter().cloned().collect();
    if titles.len() > MOST {
        return all();
    }
    let mut args: Vec<&str> = vec!["grep", "-z", "-I", "-F", "--no-color"];
    for (_, title) in titles {
        let piece = source_piece(title);
        if !piece.is_empty() {
            args.extend(["-e", piece]);
        }
    }
    if args.len() == 5 {
        return found;
    }
    let Ok(out) = git.cmd(at).args(args).run_allow_fail() else {
        return all();
    };
    // 1 is "no line matches".
    if !matches!(out.code, Some(0 | 1)) {
        return all();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for (file, line) in text.lines().filter_map(|l| l.split_once('\0')) {
        for (path, title) in titles {
            if other(file, path) && holds(line, source_piece(title)) {
                found.insert((path.clone(), title.clone()));
            }
        }
    }
    found
}

/// `declared` (a title, or a template with `${…}`) as something a run's names are matched with.
fn one(declared: &str) -> trusted::Declared {
    let mut d = trusted::Declared::default();
    if declared.contains("${") {
        d.templates.insert(declared.to_owned());
    } else {
        d.names.insert(declared.to_owned());
    }
    d
}

/// Whether the result `s` has the title `declared`. A report numbers results of one file that
/// share a name (`adds #2`).
fn is_named(s: &Seen, declared: &str) -> bool {
    let d = one(declared);
    let numbered = || {
        let (name, n) = s.name.rsplit_once(" #")?;
        n.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| trusted::named_in(name, &d))
    };
    trusted::named_in(&s.name, &d) || numbered().unwrap_or(false)
}

/// One test a run gave a result for, with its file where the run says it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Seen {
    name: String,
    file: Option<String>,
    result: Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ended {
    Passed,
    Failed,
    Skipped,
}

impl From<runner_report::Status> for Ended {
    fn from(s: runner_report::Status) -> Self {
        match s {
            runner_report::Status::Passed => Ended::Passed,
            runner_report::Status::Failed => Ended::Failed,
            runner_report::Status::Skipped => Ended::Skipped,
        }
    }
}

/// `part` when it reads as a source file's path.
fn as_file(part: &str) -> Option<String> {
    const SOURCES: &[&str] = &[
        "rs", "py", "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "go", "cs", "java", "kt",
        "swift", "rb", "php", "ex", "exs",
    ];
    let part = part.trim().trim_start_matches("./");
    SOURCES
        .contains(&extension(part))
        .then(|| part.replace('\\', "/"))
}

fn seen(name: &str, scope: Option<&str>, result: Ended) -> Seen {
    let first = |text: &str| {
        [" › ", " > ", "::"]
            .iter()
            .fold(text, |t, sep| t.split(sep).next().unwrap_or(t))
            .to_owned()
    };
    // cargo's unit tests name the crate's root file, not the test's.
    let scope = scope.filter(|s| !s.starts_with("unittests "));
    Seen {
        name: name.to_owned(),
        file: scope
            .and_then(|s| as_file(&first(s)))
            .or_else(|| as_file(&first(name)).filter(|f| f != name)),
        result,
    }
}

/// The result lines of a run stopped at its limit, before any summary was printed.
fn printed(text: &str) -> Vec<Seen> {
    let clean = super::test_report::strip_ansi(text);
    let mut suites = BTreeSet::new();
    let mut out = Vec::new();
    for l in clean.lines() {
        let t = l.trim();
        if let Some(suite) = t.strip_prefix("▶ ") {
            suites.insert(suite.trim().to_owned());
            continue;
        }
        let libtest = t
            .strip_prefix("test ")
            .and_then(|r| r.rsplit_once(" ... "))
            .and_then(|(n, v)| match v.trim() {
                "ok" => Some((n, Ended::Passed)),
                "FAILED" => Some((n, Ended::Failed)),
                v if v.starts_with("ignored") => Some((n, Ended::Skipped)),
                _ => None,
            });
        let pytest = || {
            [
                (" PASSED", Ended::Passed),
                (" FAILED", Ended::Failed),
                (" SKIPPED", Ended::Skipped),
            ]
            .into_iter()
            .find_map(|(word, r)| Some((t.split_once(word)?.0, r)))
            .filter(|(n, _)| n.contains("::"))
        };
        let tap = |lead: &str, r| {
            let (number, name) = t.strip_prefix(lead)?.split_once(" - ")?;
            number
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then_some((name, r))
        };
        let marked = || {
            [
                ('✔', Ended::Passed),
                ('✓', Ended::Passed),
                ('✖', Ended::Failed),
                ('✗', Ended::Failed),
                ('×', Ended::Failed),
                ('﹣', Ended::Skipped),
            ]
            .into_iter()
            .find_map(|(mark, r)| Some((t.strip_prefix(mark)?, r)))
        };
        let Some((name, result)) = libtest
            .or_else(pytest)
            .or_else(|| tap("ok ", Ended::Passed))
            .or_else(|| tap("not ok ", Ended::Failed))
            .or_else(marked)
        else {
            continue;
        };
        // `name (1.2ms)`, `name 12ms`.
        let name = name.trim();
        let took = |s: &str| {
            let s = s.trim_matches(['(', ')']);
            let n = s.strip_suffix("ms").or_else(|| s.strip_suffix('s'));
            n.is_some_and(|n| n.trim().parse::<f64>().is_ok())
        };
        let name = name
            .rsplit_once(' ')
            .filter(|(_, last)| took(last))
            .map_or(name, |(n, _)| n)
            .trim();
        let lower = name.to_ascii_lowercase();
        let result = if lower.contains("# skip") || lower.contains("# todo") {
            Ended::Skipped
        } else {
            result
        };
        let name = name.split(" # ").next().unwrap_or(name).trim();
        if !name.is_empty() && !suites.contains(name) {
            out.push(seen(name, None, result));
        }
    }
    out
}

/// Every test a run gave a result for. A run stopped at its limit gives those it had written
/// down by then.
fn results(o: &CommandOutcome) -> Vec<Seen> {
    let report = if o.timed_out {
        o.report.as_deref().filter(|r| !r.tests.is_empty())
    } else {
        runner_report::usable_report(o)
    };
    if let Some(r) = report {
        return r
            .tests
            .iter()
            .map(|t| seen(&t.name, t.scope.as_deref(), t.status.into()))
            .collect();
    }
    if o.timed_out {
        return printed(o.full_text());
    }
    let (failing, skipped) = (trusted::failing_tests(o), trusted::skipped_tests(o));
    let mut names = trusted::ran_tests(o);
    names.extend(failing.iter().cloned());
    names
        .iter()
        .map(|n| {
            let result = if failing.contains(n) {
                Ended::Failed
            } else if skipped.contains(n) {
                Ended::Skipped
            } else {
                Ended::Passed
            };
            seen(n, None, result)
        })
        .collect()
}

/// What a run says of one test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Was(Ended),
    /// No result has its name.
    Nothing,
    /// The results with its name do not agree, or may be another file's test.
    Ambiguous,
}

/// Whether a result named by its Rust module path can be a test of the file `path`.
fn fits_module(name: &str, path: &str) -> bool {
    let mut above: Vec<&str> = name.split("::").collect();
    above.pop();
    let module: Vec<&str> = path
        .rsplit_once("src/")
        .map(|(_, p)| p.trim_end_matches(".rs"))
        .filter(|p| !matches!(*p, "lib" | "main"))
        .into_iter()
        .flat_map(|p| p.split('/'))
        .filter(|s| *s != "mod")
        .collect();
    // The file's module, and the `mod tests` within it.
    path.ends_with(".rs") && above.starts_with(&module) && above.len() <= module.len() + 1
}

/// What `run` says of the test `title` of the file `path`: only a result of that file, or one
/// that can be no other file's. `elsewhere` holds the titles another file may declare too.
///
/// With it, how many results that was read from: a parametrised test has one for each case.
fn verdict(run: &[Seen], title: &Title, elsewhere: &BTreeSet<Title>) -> (Verdict, usize) {
    let (path, declared) = title;
    let named: Vec<&Seen> = run.iter().filter(|s| is_named(s, declared)).collect();
    let mut ours: Vec<&Seen> = named
        .iter()
        .copied()
        .filter(|s| s.file.as_deref() == Some(path))
        .collect();
    if ours.is_empty() {
        // No file, or one named from a package's own folder (`tests/a.rs` of `crates/x`).
        let unsaid: Vec<&Seen> = named
            .into_iter()
            .filter(|s| {
                s.file
                    .as_ref()
                    .is_none_or(|f| path.ends_with(&format!("/{f}")))
            })
            .collect();
        let shared = elsewhere.contains(title);
        let fits: Vec<&Seen> = unsaid
            .iter()
            .copied()
            .filter(|s| fits_module(&s.name, path))
            .collect();
        // With another file's test of that name in the run as well, the module tells them apart.
        ours = if !shared {
            unsaid
        } else if fits.len() == 1 && unsaid.len() > 1 {
            fits
        } else if unsaid.is_empty() {
            return (Verdict::Nothing, 0);
        } else {
            return (Verdict::Ambiguous, unsaid.len());
        };
    }
    let said = match ours.split_first() {
        None => Verdict::Nothing,
        Some((first, more)) if more.iter().all(|s| s.result == first.result) => {
            Verdict::Was(first.result)
        }
        _ => Verdict::Ambiguous,
    };
    (said, ours.len())
}

/// The two runs and what they were of, for [`judge`].
struct Runs<'a> {
    fix: &'a CommandOutcome,
    fix_took: Duration,
    reviewed: &'a CommandOutcome,
    limit: Duration,
    tests: &'a [TestFile],
    titles: &'a Titles,
    elsewhere: &'a BTreeSet<Title>,
    /// The runs were of the changed test files alone.
    narrowed: bool,
    /// Some new tests could not be separated from product code and were not run.
    left_out: bool,
}

/// What the two runs show, and the one new test that may hang on the reviewed revision: only a
/// run of that test alone can say so ([`alone_there`]).
fn judge(runs: &Runs) -> (RegressionProof, Option<Title>) {
    let Runs {
        reviewed, titles, ..
    } = *runs;
    let with_fix = results(runs.fix);
    let there = results(reviewed);
    let build_failed = !reviewed.passed() && {
        let text = reviewed.full_text();
        trusted::compile_error(text) || trusted::missing_code(text)
    };
    let failed = Verdict::Was(Ended::Failed);
    let passed = Verdict::Was(Ended::Passed);

    if titles.new.is_empty() {
        // Only a test in a file the fix changed: another that fails there is not the fix's work.
        let by_file = there.iter().any(|s| {
            s.result == Ended::Failed
                && runs
                    .tests
                    .iter()
                    .any(|t| s.file.as_deref() == Some(&t.path))
                && with_fix
                    .iter()
                    .any(|f| f.name == s.name && f.file == s.file && f.result == Ended::Passed)
        });
        let by_title = titles.changed.iter().any(|t| {
            verdict(&there, t, runs.elsewhere).0 == failed
                && verdict(&with_fix, t, runs.elsewhere).0 == passed
        });
        let shown = (by_file || by_title) && !runs.left_out;
        let proof = RegressionProof {
            code: if shown {
                PROVEN
            } else if build_failed {
                REVIEWED_BUILD_FAILED
            } else {
                CHANGED_TESTS_NOT_PROVEN
            }
            .into(),
            failed: u32::from(shown),
            at_least_one: shown,
            changed_existing: true,
            ..Default::default()
        };
        return (proof, None);
    }
    let mut proof = RegressionProof {
        new_tests: count(titles.new.len()),
        changed_existing: runs.tests.iter().any(TestFile::changes_what_was_there),
        ..Default::default()
    };
    let (mut unknown, mut ambiguous) = (0u32, false);
    let mut unended = Vec::new();
    for title in &titles.new {
        let (fixed, cases) = verdict(&with_fix, title, runs.elsewhere);
        let (was, cases_there) = verdict(&there, title, runs.elsewhere);
        // A run that passed there and names no test, though it named this one with the fix: the
        // changed files' whole run passed there.
        let whole_run_passed = runs.narrowed && reviewed.passed() && there.is_empty();
        // Each case of a parametrised test must have its result: the ones a stopped run never
        // reached may be the ones that pass.
        let every_case = cases_there >= cases;
        if fixed != passed {
            // It gave no pass with the fix (skipped, never run, or not named): it shows nothing.
            unknown += 1;
            ambiguous |= fixed == Verdict::Ambiguous || was == Verdict::Ambiguous;
        } else if (was == passed && every_case) || whole_run_passed {
            proof.still_passing.push(title.1.clone());
        } else if was == failed && every_case {
            proof.failed += 1;
        } else if reviewed.timed_out && was == Verdict::Nothing && cases == 1 {
            unended.push(title);
        } else {
            unknown += 1;
            ambiguous |= was == Verdict::Ambiguous;
        }
    }
    proof.timed_out = count(unended.len());
    let mut alone = None;
    proof.code = if !proof.still_passing.is_empty() {
        PASSES_ON_REVIEWED
    } else if !unended.is_empty() {
        if let [title] = unended[..] {
            let others = with_fix.iter().filter(|s| !is_named(s, &title.1));
            let clear = unknown == 0
                && !runs.left_out
                && !titles.unread
                && all_have_a_result(others, &there)
                && !proof.changed_existing
                // Near the limit with the fix as well, a run stopped there may only be slow.
                && runs.fix_took.saturating_mul(2) <= runs.limit;
            alone = clear.then(|| title.clone());
        }
        if proof.failed > 0 {
            PARTLY_PROVEN
        } else {
            TIMEOUT_UNCLEAR
        }
    } else if unknown == 0 && !runs.left_out {
        proof.at_least_one = titles.unread;
        PROVEN
    } else if proof.failed > 0 {
        PARTLY_PROVEN
    } else if build_failed {
        REVIEWED_BUILD_FAILED
    } else if ambiguous {
        TESTS_AMBIGUOUS
    } else {
        TESTS_NOT_NAMED
    }
    .into();
    (proof, alone)
}

/// Whether each of `tests` has a result in `there`: as many as share its name.
fn all_have_a_result<'a>(tests: impl Iterator<Item = &'a Seen>, there: &[Seen]) -> bool {
    let mut left: BTreeMap<&str, usize> = BTreeMap::new();
    for s in there {
        *left.entry(trusted::leaf_of(&s.name)).or_default() += 1;
    }
    tests
        .into_iter()
        .all(|s| match left.get_mut(trusted::leaf_of(&s.name)) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
}

/// What the run of `title` alone on the reviewed revision says, before its run with the fix is
/// made: [`PROVEN_BY_TIMEOUT`] when it did not end there, [`PROVEN`] when it failed there, and
/// `None` when it says nothing (it passed, or was not run).
fn alone_there(there: &CommandOutcome, title: &Title) -> Option<&'static str> {
    match verdict(&results(there), title, &BTreeSet::new()).0 {
        Verdict::Nothing if there.timed_out => Some(PROVEN_BY_TIMEOUT),
        Verdict::Was(Ended::Failed) if !there.timed_out => Some(PROVEN),
        _ => None,
    }
}

/// Whether `title` alone passes with the fix, as the only test that ran, in a small part of the
/// limit: the run that reached the limit right before it was then not only slow.
fn quick_alone(fix: &CommandOutcome, took: Duration, limit: Duration, title: &Title) -> bool {
    let ran: Vec<Seen> = results(fix)
        .into_iter()
        .filter(|s| s.result != Ended::Skipped)
        .collect();
    fix.passed()
        && ran.len() == 1
        && ran
            .iter()
            .all(|s| s.result == Ended::Passed && is_named(s, &title.1))
        && took.saturating_mul(4) <= limit
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

type Files = (Vec<(String, Option<String>)>, BTreeMap<String, Vec<u8>>);

/// What the fix's changed files become for the run on the reviewed revision.
#[derive(Default)]
struct Split {
    /// Each changed file but the tests, as reviewed; a Rust file with the fix's inline tests.
    entries: Vec<(String, Option<String>)>,
    blobs: BTreeMap<String, Vec<u8>>,
    /// The test files the fix left, to run on their own where the runner can.
    test_files: Vec<String>,
    inline: bool,
    left_out: bool,
    tests: Vec<TestFile>,
}

impl Split {
    /// The changed files for the run on the reviewed revision: the fix's tests as they are, and
    /// everything else as reviewed.
    fn reviewed_state(&self, fixed: &Files) -> Files {
        let mut entries: BTreeMap<String, Option<String>> = fixed.0.iter().cloned().collect();
        let mut blobs = fixed.1.clone();
        entries.extend(self.entries.iter().cloned());
        blobs.extend(self.blobs.iter().map(|(p, b)| (p.clone(), b.clone())));
        (entries.into_iter().collect(), blobs)
    }
}

fn split(fixed: &Files, reviewed: &Files) -> Split {
    let before: BTreeMap<&str, &Option<String>> =
        reviewed.0.iter().map(|(p, s)| (p.as_str(), s)).collect();
    let text = |f: &Files, p: &str| {
        f.1.get(p)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    };
    let mut s = Split::default();
    for (path, now) in &fixed.0 {
        let was = before.get(path.as_str()).copied().cloned().flatten();
        if *now == was {
            continue;
        }
        let (old, new) = (text(reviewed, path), text(fixed, path));
        let markers = trusted::test_markers(&new);
        let adds = markers > trusted::test_markers(&old);
        let is_test = trusted::is_test_path(path);
        if !is_test {
            let spliced = (markers > 0 && path.ends_with(".rs") && was.is_some())
                .then(|| trusted::overlay_rust_inline_tests(&old, &new))
                .flatten();
            s.entries.push((path.clone(), was.clone()));
            match spliced {
                Some(rs) if rs != old => {
                    s.blobs.insert(path.clone(), rs.into_bytes());
                    s.inline = true;
                }
                spliced => {
                    if let Some(b) = reviewed.1.get(path) {
                        s.blobs.insert(path.clone(), b.clone());
                    }
                    s.left_out |= spliced.is_none() && adds;
                    continue;
                }
            }
        } else if now.is_some() && markers > 0 {
            s.test_files.push(path.clone());
        }
        if now.is_some() {
            s.tests.push(TestFile::new(path, old, new));
        }
    }
    s
}

fn key(cmd: &[String], reviewed: &ReviewedRevision, fixed: &Files) -> String {
    let all = json!([cmd, reviewed, fixed.0]).to_string();
    hex::encode(Sha256::digest(all.as_bytes()))
}

/// Python tells a stale `.pyc` by its source's size and modification second: a file put back
/// within the second it was written in could run the fix's bytecode (kept outside the checkout).
const MTIME_STEP: Duration = Duration::from_millis(1_100);

/// Why no proof was made: a closed code, or the shutdown that leaves the step for the restart.
enum Stopped {
    Code(&'static str),
    ShuttingDown,
}

impl From<(&'static str, String)> for Stopped {
    fn from((code, detail): (&'static str, String)) -> Self {
        if code == SHUTTING_DOWN {
            return Stopped::ShuttingDown;
        }
        tracing::info!(code, detail, "the regression proof could not be made");
        Stopped::Code(code)
    }
}

/// The scratch checkout of one proof, and the two states its runs are made on.
struct Bench<'a> {
    git: &'a tamma_git::Git,
    made: Made,
    at: &'a Path,
    base: &'a str,
    /// The copied dependency folders, the only thing kept from one run to the next.
    kept: Vec<String>,
    fix: Files,
    reviewed: Files,
    written: Instant,
}

impl Bench<'_> {
    /// Puts the checkout back to its commit, removes what the last run left (ignored files
    /// included), and writes the fix or the reviewed work with the fix's tests.
    fn lay_out(&mut self, reviewed: bool) -> std::result::Result<(), Stopped> {
        std::thread::sleep(MTIME_STEP.saturating_sub(self.written.elapsed()));
        self.made
            .afresh(self.git, self.base, &self.kept)
            .map_err(|e| Stopped::from((NOT_RESTORED, e)))?;
        self.write(reviewed)
    }

    fn write(&mut self, reviewed: bool) -> std::result::Result<(), Stopped> {
        let (files, key) = if reviewed {
            (&self.reviewed, "proof_reverted")
        } else {
            (&self.fix, "proof_fix")
        };
        driver::write_working_tree_entries(self.at, &files.0, &files.1, key)
            .map_err(|e| Stopped::from(("overlay_failed", e)))?;
        self.written = Instant::now();
        Ok(())
    }
}

/// The scratch checkout as it was made, before any test ran in it. A test can write to its
/// `.git`, and what git finds there it follows: another repository, or a program to start (a
/// filter, a hook), outside whatever confined the test. So no git command runs there after a test
/// unless its git folder and settings are still these.
struct Made {
    /// The checkout's folder, links resolved.
    at: PathBuf,
    /// Its `.git/config`.
    config: Vec<u8>,
}

impl Made {
    /// Read right after the checkout was made.
    fn of(at: &Path) -> std::io::Result<Self> {
        let at = std::fs::canonicalize(at)?;
        let config = std::fs::read(at.join(".git/config"))?;
        Ok(Made { at, config })
    }

    /// Refuses a git folder that is not a folder of its own with the settings it was made with.
    fn unchanged(&self) -> std::result::Result<(), String> {
        let refused = |what: &str| Err(format!("the scratch checkout's {what}"));
        let meta = |p: &Path| std::fs::symlink_metadata(p);
        let git = self.at.join(".git");
        for folder in [&self.at, &git] {
            if !meta(folder).is_ok_and(|m| m.is_dir()) {
                return refused("git folder is not its own");
            }
        }
        let config = git.join("config");
        if !meta(&config).is_ok_and(|m| m.is_file())
            || std::fs::read(&config).ok().as_ref() != Some(&self.config)
        {
            return refused("git settings changed");
        }
        // Each names more settings, or another repository.
        for more in ["config.worktree", "commondir"] {
            let gone =
                meta(&git.join(more)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !gone {
                return refused("git folder names other settings");
            }
        }
        Ok(())
    }

    /// Resets the checkout to `base` and removes all else but `kept`. Before each command its
    /// git folder must be [`Self::unchanged`], and before the two that write, git must find that
    /// very repository, told not to look in the folders above. Else nothing more is done.
    fn afresh(
        &self,
        git: &tamma_git::Git,
        base: &str,
        kept: &[String],
    ) -> std::result::Result<(), String> {
        let above = self
            .at
            .parent()
            .ok_or("the checkout has no parent folder")?;
        let above = tamma_core::paths::simplified(above)
            .to_string_lossy()
            .into_owned();
        // A folder made now, after the tests, and in it one that is never made: no hook is there.
        let empty = tempfile::tempdir().map_err(|e| e.to_string())?;
        let hooks = empty.path().join("hooks");
        let hooks = format!(
            "core.hooksPath={}",
            tamma_core::paths::simplified(&hooks).display()
        );
        let run = |args: &[&str]| {
            self.unchanged()?;
            git.cmd(&self.at)
                .env("GIT_CEILING_DIRECTORIES", above.as_str())
                // No submodule was checked out: one that is there now is a test's.
                .args(["-c", hooks.as_str(), "-c", "submodule.recurse=false"])
                .args(args.iter().copied())
                .run()
                .map_err(|e| e.to_string())
        };
        let own = || {
            let same = |said: &str, want: &Path| {
                let said = said.trim();
                !said.is_empty()
                    && std::fs::canonicalize(self.at.join(said)).is_ok_and(|p| p == want)
            };
            let git_dir = self.at.join(".git");
            for (asked, want) in [
                ("--show-toplevel", &self.at),
                ("--absolute-git-dir", &git_dir),
                ("--git-common-dir", &git_dir),
            ] {
                if !same(&run(&["rev-parse", asked])?.text(), want) {
                    return Err(
                        "the scratch checkout is no longer a repository of its own".to_owned()
                    );
                }
            }
            Ok(())
        };
        own()?;
        run(&["reset", "--quiet", "--hard", base])?;
        let mut clean = vec!["clean", "-ffdxq"];
        for folder in kept {
            clean.extend(["-e", folder]);
        }
        own()?;
        run(&clean)?;
        Ok(())
    }
}

/// `rel` as a pattern of git's that matches that folder alone.
fn anchored(rel: &Path) -> String {
    let mut out = "/".to_owned();
    for c in rel.to_string_lossy().replace('\\', "/").chars() {
        if matches!(c, '*' | '?' | '[' | ']' | ' ') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether the fix may have added or changed a test: one of `paths` is a test file, or holds
/// tests, and is not as `reviewed` recorded it. Reads those files alone.
fn may_have_tests(
    git: &tamma_git::Git,
    root: &Path,
    paths: &[String],
    reviewed: &ReviewedRevision,
) -> std::result::Result<bool, String> {
    let with_tests: Vec<String> = paths
        .iter()
        .filter(|p| {
            trusted::contained_file(root, p)
                .and_then(|full| std::fs::read(full).ok())
                .is_some_and(|b| {
                    trusted::is_test_path(p)
                        || trusted::test_markers(&String::from_utf8_lossy(&b)) > 0
                })
        })
        .cloned()
        .collect();
    let was: BTreeMap<&str, &Option<String>> = reviewed
        .files
        .iter()
        .map(|(p, s)| (p.as_str(), s))
        .collect();
    if with_tests.iter().any(|p| !was.contains_key(p.as_str())) {
        return Ok(true);
    }
    let now = driver::snapshot_working_tree_for_journal(git, root, &with_tests)?;
    Ok(now.0.iter().any(|(p, s)| was.get(p.as_str()) != Some(&s)))
}

impl Workflows {
    /// Proves the direct fix's new tests against the revision the review saw, or records why it
    /// could not. The same files and command are never run twice. `Err` only for a shutdown.
    pub(super) fn prove_regression_tests(
        &self,
        root: &Path,
        run_id: &str,
        step_seq: u32,
        git: Option<&tamma_git::Git>,
        facts: &Facts,
        guards: &BTreeSet<String>,
    ) -> Result<RegressionProof> {
        // The tree the step's own test run was recorded for, and its command: an earlier proof of
        // both stands.
        let tree = facts
            .cached_test_run
            .as_ref()
            .filter(|c| Some(&c.command) == facts.test_command.as_ref())
            .map(|c| {
                let both = json!([c.worktree_sha256, c.command]).to_string();
                hex::encode(Sha256::digest(both.as_bytes()))
            });
        if let Some(done) = facts
            .regression_proof
            .as_ref()
            .filter(|p| tree.is_some() && p.tree == tree)
        {
            return Ok(done.clone());
        }
        match self.regression_proof(root, run_id, step_seq, git, facts, guards) {
            Ok(proof) => Ok(RegressionProof { tree, ..proof }),
            Err(Stopped::Code(code)) => Ok(RegressionProof::not_proven(code)),
            Err(Stopped::ShuttingDown) => Err(crate::machine::shutting_down()),
        }
    }

    fn regression_proof(
        &self,
        root: &Path,
        run_id: &str,
        step_seq: u32,
        git: Option<&tamma_git::Git>,
        facts: &Facts,
        guards: &BTreeSet<String>,
    ) -> std::result::Result<RegressionProof, Stopped> {
        let git = git.ok_or(Stopped::Code(NO_GIT))?;
        let reviewed = facts
            .reviewed_revision
            .as_ref()
            .ok_or(Stopped::Code(NO_REVIEWED_REVISION))?;
        let unreadable = |e: String| Stopped::from((NO_REVIEWED_REVISION, e));
        let mut paths: BTreeSet<String> = trusted::changed_paths_since(git, root, &reviewed.base)
            .ok_or(Stopped::Code(NO_REVIEWED_REVISION))?
            .into_iter()
            .collect();
        paths.extend(reviewed.files.iter().map(|(p, _)| p.clone()));
        paths.retain(|p| {
            !p.split('/')
                .any(|s| s == ".git" || DEPENDENCY_FOLDERS.contains(&s))
        });
        let paths: Vec<String> = paths.into_iter().collect();
        // What needs no checkout and no file but the tests' first.
        if !may_have_tests(git, root, &paths, reviewed).map_err(unreadable)? {
            return Err(Stopped::Code(NO_NEW_TESTS));
        }
        let cmd = facts.test_command.clone().unwrap_or_default();
        if cmd.is_empty() {
            return Err(Stopped::Code(NO_TEST_COMMAND));
        }
        if facts.regression_fix_timed_out.as_ref() == Some(&cmd) {
            return Err(Stopped::Code(FIX_RUN_TIMED_OUT));
        }
        let fixed =
            driver::snapshot_working_tree_for_journal(git, root, &paths).map_err(unreadable)?;
        let key = key(&cmd, reviewed, &fixed);
        if let Some(done) = facts.regression_proof.as_ref().filter(|p| p.key == key) {
            return Ok(done.clone());
        }

        let scratch = self.scratch_checkout(root, run_id, step_seq, git, &reviewed.base)?;
        let proof = (|| {
            let at = scratch.path();
            let made = Made::of(at).map_err(|e| Stopped::from((NOT_RESTORED, e.to_string())))?;
            // The reviewed work, the uncommitted part of it included.
            let specs: Vec<(String, String)> = reviewed
                .files
                .iter()
                .filter_map(|(p, s)| Some((p.clone(), s.clone()?)))
                .filter(|(_, s)| !s.starts_with(tracked_guard::SYMLINK_SNAPSHOT_PREFIX))
                .collect();
            let blobs =
                tracked_guard::git_batch_read_blobs(git, root, &specs).map_err(unreadable)?;
            driver::write_working_tree_entries(at, &reviewed.files, &blobs, "proof_reviewed")
                .map_err(unreadable)?;
            let as_reviewed =
                driver::snapshot_working_tree_for_journal(git, at, &paths).map_err(unreadable)?;
            let split = split(&fixed, &as_reviewed);
            if split.tests.is_empty() {
                return Err(Stopped::Code(if split.left_out {
                    TESTS_BESIDE_CODE
                } else {
                    NO_NEW_TESTS
                }));
            }
            // The new tests' files alone where the runner takes files, else the whole command.
            let narrowed = (!split.inline && !split.test_files.is_empty())
                .then(|| runner_report::only_files(at, &cmd, &split.test_files))
                .flatten();
            let titles = titles(&split.tests, guards);
            // The files the fix changed as it left them: the checkout still holds the others.
            let texts: Vec<(&str, String)> = fixed
                .1
                .iter()
                .filter(|(p, _)| narrowed.is_none() || split.test_files.contains(p))
                .map(|(p, b)| (p.as_str(), String::from_utf8_lossy(b).into_owned()))
                .collect();
            let among: Vec<(&str, &str)> = texts.iter().map(|(p, t)| (*p, t.as_str())).collect();
            let looked_for = if titles.new.is_empty() {
                &titles.changed
            } else {
                &titles.new
            };
            let elsewhere = elsewhere(git, at, looked_for, &among, narrowed.is_none());

            driver::link_dependency_folders(root, at)
                .map_err(|e| Stopped::from(("dependencies_not_linked", e)))?;
            let mut bench = Bench {
                git,
                made,
                at,
                base: &reviewed.base,
                kept: driver::discover_dependency_folders(at)
                    .iter()
                    .map(|p| anchored(p))
                    .collect(),
                reviewed: split.reviewed_state(&fixed),
                fix: fixed.clone(),
                written: Instant::now(),
            };
            bench.write(false)?;
            let is_narrowed = narrowed.is_some();
            let run = narrowed.unwrap_or_else(|| cmd.clone());
            let limit = self
                .cfg
                .limits
                .regression_proof_timeout
                .min(self.cfg.limits.test_timeout);

            let (fix, fix_took) = self.proof_run(run_id, at, &run, limit)?;
            if !fix.passed() {
                return Err(Stopped::Code(if fix.timed_out {
                    FIX_RUN_TIMED_OUT
                } else {
                    FIX_RUN_FAILED
                }));
            }
            bench.lay_out(true)?;
            let (there, _) = self.proof_run(run_id, at, &run, limit)?;
            let (mut proof, hangs) = judge(&Runs {
                fix: &fix,
                fix_took,
                reviewed: &there,
                limit,
                tests: &split.tests,
                titles: &titles,
                elsewhere: &elsewhere,
                narrowed: is_narrowed,
                left_out: split.left_out,
            });
            let alone = hangs.and_then(|title| {
                let full = results(&fix).into_iter().find(|s| is_named(s, &title.1))?;
                let run = runner_report::only_test(at, &cmd, &title.0, &full.name, &title.1)?;
                Some((title, run))
            });
            if let Some((title, run)) = alone {
                if let Some(code) = self.runs_alone(run_id, &mut bench, &run, limit, &title)? {
                    proof.code = code.into();
                    if code == PROVEN {
                        proof.failed += 1;
                        proof.timed_out = 0;
                    }
                }
            }
            Ok(proof)
        })();
        self.drop_scratch_checkout(run_id, scratch);
        let mut proof = match proof {
            // A cancelled run is not judged again on this record, nor is one the gate held.
            Err(Stopped::Code(code)) if ![CANCELLED, "load_gate"].contains(&code) => {
                RegressionProof::not_proven(code)
            }
            other => other?,
        };
        proof.key = key;
        Ok(proof)
    }

    /// Runs the one test `title` alone on the reviewed revision and right after it with the fix.
    /// [`PROVEN_BY_TIMEOUT`] or [`PROVEN`] when that shows it, else `None`.
    fn runs_alone(
        &self,
        run_id: &str,
        bench: &mut Bench,
        run: &[String],
        limit: Duration,
        title: &Title,
    ) -> std::result::Result<Option<&'static str>, Stopped> {
        bench.lay_out(true)?;
        let (there, _) = self.proof_run(run_id, bench.at, run, limit)?;
        let Some(code) = alone_there(&there, title) else {
            return Ok(None);
        };
        bench.lay_out(false)?;
        let (fix, took) = self.proof_run(run_id, bench.at, run, limit)?;
        Ok(quick_alone(&fix, took, limit, title).then_some(code))
    }

    /// One run of the proof, stopped with its whole process tree at `limit`.
    fn proof_run(
        &self,
        run_id: &str,
        at: &Path,
        cmd: &[String],
        limit: Duration,
    ) -> std::result::Result<(CommandOutcome, Duration), Stopped> {
        let cancel = self.devrun_test_cancel_flag(run_id);
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Acquire);
        let (out, took) = self
            .heavy_step(
                Some(run_id),
                crate::machine::HeavyStep::Check("tests"),
                || {
                    let started = Instant::now();
                    let out = runner_report::run_with_report_within(
                        self.cfg.ports.runner.as_ref(),
                        at,
                        cmd,
                        limit,
                        &cancelled,
                    );
                    (out, started.elapsed())
                },
            )
            .map_err(|e| Stopped::from((driver::gate_refusal(&e), e.to_string())))?;
        // A run stopped because it was cancelled reads as timed out: it is no proof.
        if cancelled() {
            return Err(Stopped::Code(CANCELLED));
        }
        if !driver::ran(&out) {
            return Err(Stopped::Code(DID_NOT_START));
        }
        Ok((out, took))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(30);
    const QUICK: Duration = Duration::from_secs(1);
    const ADDED: &str = "#[test]\nfn rounds_down() {}\n#[test]\nfn keeps_zero() {}\n";

    fn out(exit_code: Option<i32>, text: &str) -> CommandOutcome {
        CommandOutcome {
            exit_code,
            timed_out: exit_code.is_none(),
            output_tail: text.into(),
            full_output: None,
            report: None,
        }
    }

    const BOTH_PASS: &str = "running 2 tests\ntest rounds_down ... ok\ntest keeps_zero ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";

    /// A proof's inputs: the files, the two runs, and what may differ.
    struct Case {
        tests: Vec<TestFile>,
        fix: CommandOutcome,
        fix_took: Duration,
        narrowed: bool,
        left_out: bool,
        elsewhere: Vec<(&'static str, &'static str)>,
    }

    fn case(files: &[(&str, &str, &str)], fix: &str) -> Case {
        Case {
            tests: files
                .iter()
                .map(|(p, old, new)| TestFile::new(p, (*old).into(), (*new).into()))
                .collect(),
            fix: out(Some(0), fix),
            fix_took: QUICK,
            narrowed: false,
            left_out: false,
            elsewhere: Vec::new(),
        }
    }

    impl Case {
        fn judge(&self, reviewed: &CommandOutcome) -> (RegressionProof, Option<Title>) {
            judge(&Runs {
                fix: &self.fix,
                fix_took: self.fix_took,
                reviewed,
                limit: LIMIT,
                tests: &self.tests,
                titles: &titles(&self.tests, &BTreeSet::new()),
                elsewhere: &self
                    .elsewhere
                    .iter()
                    .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
                    .collect(),
                narrowed: self.narrowed,
                left_out: self.left_out,
            })
        }
    }

    fn two_new() -> Case {
        case(&[("tests/half.rs", "", ADDED)], BOTH_PASS)
    }

    fn judged(reviewed: &CommandOutcome) -> RegressionProof {
        two_new().judge(reviewed).0
    }

    #[test]
    fn each_new_test_is_judged_by_its_own_result() {
        let failed = "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n";
        let p = judged(&out(Some(101), failed));
        assert_eq!((p.code.as_str(), p.new_tests, p.failed), (PROVEN, 2, 2));
        assert!(!p.at_least_one);

        // The run failed, but one of the two passes there: the failure proves only the other.
        let one = "test rounds_down ... FAILED\ntest keeps_zero ... ok\n\nfailures:\n    rounds_down\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n";
        let p = judged(&out(Some(101), one));
        assert_eq!(p.code, PASSES_ON_REVIEWED);
        assert_eq!(p.still_passing, ["keeps_zero"]);

        // One has no result at all.
        let half = "test rounds_down ... FAILED\n\nfailures:\n    rounds_down\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
        assert_eq!(judged(&out(Some(101), half)).code, PARTLY_PROVEN);

        // A failed run that names nothing is nobody's failure.
        let p = judged(&out(Some(1), "something went wrong\n"));
        assert_eq!((p.code.as_str(), p.failed), (TESTS_NOT_NAMED, 0));

        let p = judged(&out(
            Some(101),
            "error[E0425]: cannot find function `half`\n",
        ));
        assert_eq!((p.code.as_str(), p.failed), (REVIEWED_BUILD_FAILED, 0));
    }

    /// The two runs alone never prove a hang: they only name the one test worth running alone.
    #[test]
    fn a_run_stopped_at_its_limit_names_a_test_that_hangs_only_when_all_else_is_known() {
        let hung = |text: &str| out(None, text);
        let one_done = "running 2 tests\ntest keeps_zero ... FAILED\n";
        let hangs = |c: &Case, text: &str| {
            let (p, alone) = c.judge(&hung(text));
            assert!(!p.is_proven(), "{p:?}");
            (p.code, alone.map(|t| t.1))
        };
        let c = two_new();
        assert_eq!(
            hangs(&c, one_done),
            (PARTLY_PROVEN.into(), Some("rounds_down".into()))
        );
        // Two with no result: one may hang and keep the other from running.
        assert_eq!(
            hangs(&c, "running 2 tests\n"),
            (TIMEOUT_UNCLEAR.into(), None)
        );
        // A runner that prints nothing before a file ends.
        assert_eq!(hangs(&c, ""), (TIMEOUT_UNCLEAR.into(), None));
        // The fix needed most of the limit: the reviewed run may only have been slower.
        let slow = Case {
            fix_took: LIMIT * 2 / 3,
            ..two_new()
        };
        assert_eq!(hangs(&slow, one_done).1, None);
        // One had passed there: it goes back to the agent, and nothing is said of the other.
        assert_eq!(
            hangs(&c, "running 2 tests\ntest keeps_zero ... ok\n"),
            (PASSES_ON_REVIEWED.into(), None)
        );

        // An existing test with no result there either, or one the fix changed.
        let old = "#[test]\nfn keeps_zero() { assert_eq!(half(0), 0); }\n";
        let new = format!("{old}#[test]\nfn rounds_down() {{}}\n");
        let c = case(&[("tests/half.rs", old, &new)], BOTH_PASS);
        assert_eq!(
            hangs(&c, "running 2 tests\n"),
            (TIMEOUT_UNCLEAR.into(), None)
        );
        assert_eq!(hangs(&c, one_done).1, Some("rounds_down".into()));
        let c = case(
            &[("tests/half.rs", old, &new.replace("half(0)", "half(00)"))],
            BOTH_PASS,
        );
        assert_eq!(hangs(&c, one_done), (TIMEOUT_UNCLEAR.into(), None));
    }

    #[test]
    fn a_test_alone_shows_a_hang_only_beside_its_own_quick_pass() {
        let t: Title = ("tests/a.test.js".into(), "rounds down".into());
        assert_eq!(alone_there(&out(None, ""), &t), Some(PROVEN_BY_TIMEOUT));
        // It passed there: the whole run was only slow, or another test hung.
        assert_eq!(alone_there(&out(None, "✔ rounds down (1.2ms)\n"), &t), None);
        assert_eq!(alone_there(&out(Some(0), ""), &t), None);
        let failed = "✖ rounds down (1.2ms)\nℹ tests 1\nℹ suites 0\nℹ pass 0\nℹ fail 1\n";
        assert_eq!(alone_there(&out(Some(1), failed), &t), Some(PROVEN));

        let pass = "✔ rounds down (1.2ms)\nℹ tests 1\nℹ suites 0\nℹ pass 1\nℹ fail 0\n";
        assert!(quick_alone(&out(Some(0), pass), QUICK, LIMIT, &t));
        // As slow with the fix, not run at all, or not alone.
        assert!(!quick_alone(&out(Some(0), pass), LIMIT / 2, LIMIT, &t));
        assert!(!quick_alone(&out(Some(0), ""), QUICK, LIMIT, &t));
        let two = format!("✔ rounds down twice (1ms)\n{pass}");
        assert!(!quick_alone(&out(Some(0), &two), QUICK, LIMIT, &t));
    }

    #[test]
    fn a_stopped_runs_lines_are_read_by_the_whole_name() {
        let lines = "▶ halves\n  ✔ keeps zero (1.2ms)\n  ✖ rounds down (3ms)\n✖ halves (5ms)\nok 3 - from tap\n ✓ tests/a.test.ts > sum > adds 12ms\ntests/test_a.py::test_x PASSED  [ 50%]\n﹣ later (0.1ms) # SKIP\n";
        let got: Vec<(String, Option<String>, Ended)> = printed(lines)
            .into_iter()
            .map(|s| (s.name, s.file, s.result))
            .collect();
        let s = |n: &str, f: Option<&str>, r| (n.to_owned(), f.map(str::to_owned), r);
        assert_eq!(
            got,
            [
                s("keeps zero", None, Ended::Passed),
                s("rounds down", None, Ended::Failed),
                s("from tap", None, Ended::Passed),
                s(
                    "tests/a.test.ts > sum > adds",
                    Some("tests/a.test.ts"),
                    Ended::Passed
                ),
                s(
                    "tests/test_a.py::test_x",
                    Some("tests/test_a.py"),
                    Ended::Passed
                ),
                s("later (0.1ms)", None, Ended::Skipped),
            ]
        );
        let zero: Title = ("tests/a.test.js".into(), "keeps".into());
        let run = printed("✔ keeps zero (1.2ms)\n");
        assert_eq!(verdict(&run, &zero, &BTreeSet::new()).0, Verdict::Nothing);
    }

    #[test]
    fn a_changed_test_is_proven_only_by_its_own_failure_and_only_as_at_least_one() {
        let old = "#[test]\nfn rounds_down() { assert_eq!(half(4), 2); }\n";
        let new = "#[test]\nfn rounds_down() { assert_eq!(half(5), 2); }\n";
        let c = case(&[("tests/half.rs", old, new)], BOTH_PASS);
        let judged = |failed: &str| {
            let text = format!(
                "test {failed} ... FAILED\n\nfailures:\n    {failed}\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n"
            );
            c.judge(&out(Some(101), &text)).0
        };
        let p = judged("rounds_down");
        assert_eq!((p.code.as_str(), p.at_least_one), (PROVEN, true));
        assert!(p.sentence().contains("at least one test fails"), "{p:?}");
        // A test of another file fails on the reviewed code: that says nothing of the change.
        assert_eq!(judged("keeps_zero").code, CHANGED_TESTS_NOT_PROVEN);
    }

    /// A title that cannot be read (`test(name, …)`) is not known to fail: the sentence says so.
    #[test]
    fn a_new_test_whose_title_cannot_be_read_makes_it_at_least_one() {
        let new = "test('rounds down', () => {});\nfor (const [name, n] of cases) {\n  test(name, () => {});\n}\n";
        let c = case(
            &[("tests/a.test.js", "", new)],
            "✔ rounds down (1ms)\n✔ five (1ms)\nℹ tests 2\nℹ suites 0\nℹ pass 2\nℹ fail 0\n",
        );
        let there =
            "✖ rounds down (1ms)\n✔ five (1ms)\nℹ tests 2\nℹ suites 0\nℹ pass 1\nℹ fail 1\n";
        let p = c.judge(&out(Some(1), there)).0;
        assert_eq!(
            (p.code.as_str(), p.new_tests, p.at_least_one),
            (PROVEN, 1, true)
        );
        assert!(p.sentence().contains("at least one"));
        assert!(!judged(&out(
            Some(101),
            "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n"
        ))
        .sentence()
        .contains("at least one"));
    }

    /// The cases of a parametrised test that a stopped run never reached may be the ones that
    /// pass: whichever way it stopped, the test is not proven by the first one.
    #[test]
    fn a_parametrised_test_is_proven_only_when_every_case_has_a_result() {
        let new =
            "@pytest.mark.parametrize('n', [1, 2, 3])\ndef test_half(n):\n    assert half(n)\n";
        let run = |code: Option<i32>, cases: &[(u32, bool)]| -> CommandOutcome {
            let rows: String = cases
                .iter()
                .map(|(n, ok)| {
                    let body = if *ok { "" } else { "<failure message=\"x\"/>" };
                    format!("<testcase classname=\"tests.test_a\" name=\"test_half[{n}]\" file=\"tests/test_a.py\">{body}</testcase>")
                })
                .collect();
            let report = runner_report::parse_junit(
                runner_report::Runner::Pytest,
                &[format!(
                    "<testsuites><testsuite name=\"pytest\">{rows}</testsuite></testsuites>"
                )],
                None,
            );
            CommandOutcome {
                report: report.map(std::sync::Arc::new),
                ..out(code, "")
            }
        };
        let c = Case {
            fix: run(Some(0), &[(1, true), (2, true), (3, true)]),
            ..case(&[("tests/test_a.py", "", new)], "")
        };
        // Stopped at the limit, and by `pytest -x`.
        for code in [None, Some(1)] {
            let (p, alone) = c.judge(&run(code, &[(1, false)]));
            assert!(!p.is_proven() && alone.is_none(), "{code:?} {p:?}");
            assert_eq!(p.failed, 0);
        }
        // Stopped with only a passing case: not sent back either.
        let p = c.judge(&run(None, &[(1, true)])).0;
        assert!(p.still_passing.is_empty() && !p.is_proven(), "{p:?}");
        // None had a result: which one hangs is not known.
        assert_eq!(c.judge(&out(None, "")).1, None);

        let p = c
            .judge(&run(Some(1), &[(1, false), (2, false), (3, false)]))
            .0;
        assert_eq!((p.code.as_str(), p.failed), (PROVEN, 1));
        // Cases that pass there as well make the test neither proven nor one to send back.
        let p = c
            .judge(&run(Some(1), &[(1, false), (2, true), (3, true)]))
            .0;
        assert_eq!(p.code, TESTS_AMBIGUOUS);
    }

    /// `passWithNoTests`: a run that ran nothing says nothing of the new tests.
    #[test]
    fn a_run_that_ran_nothing_sends_nothing_back() {
        let nothing = out(Some(0), "No tests found, exiting with code 0\n");
        let c = Case {
            narrowed: true,
            fix: nothing.clone(),
            ..two_new()
        };
        let p = c.judge(&nothing).0;
        assert_eq!(p.code, TESTS_NOT_NAMED, "{p:?}");
        assert!(p.still_passing.is_empty());
    }

    /// Another language's file of the same runner counts as another file.
    #[test]
    fn a_same_named_test_is_looked_for_in_every_source_file() {
        let git = tamma_git::Git::system().unwrap();
        let t: Title = ("src/a.test.ts".into(), "sorts".into());
        let among = [("src/b.test.js", "it('sorts', () => {});")];
        let at = Path::new(".");
        let found = |among: &[(&str, &str)]| {
            elsewhere(&git, at, std::slice::from_ref(&t), among, false).len()
        };
        assert_eq!(found(&among), 1);
        assert_eq!(found(&[("README.md", "it sorts")]), 0);
        assert_eq!(found(&[("src/a.test.ts", "it('sorts')")]), 0);
    }

    fn git_out(git: &tamma_git::Git, at: &Path, args: &[&str]) -> String {
        let out = git.cmd(at).args(args.iter().copied()).run().unwrap();
        out.text().trim().to_owned()
    }

    /// A person's repository with uncommitted work, and in it a scratch checkout.
    struct Outer {
        git: tamma_git::Git,
        dir: tempfile::TempDir,
        base: String,
        made: Made,
    }

    impl Outer {
        fn new() -> Self {
            let git = tamma_git::Git::system().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            git_out(&git, root, &["init", "-q"]);
            std::fs::write(root.join("mine.txt"), "committed").unwrap();
            git_out(&git, root, &["add", "-A"]);
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
            let commit = [&who[..], &["commit", "-qm", "one", "--no-verify"]].concat();
            git_out(&git, root, &commit);
            let at = root.join("scratch");
            let target = at.to_string_lossy().into_owned();
            git_out(&git, root, &["clone", "-q", "--shared", ".", &target]);
            let base = git_out(&git, root, &["rev-parse", "HEAD"]);
            std::fs::write(root.join("mine.txt"), "changed").unwrap();
            std::fs::write(root.join("new.txt"), "new").unwrap();
            let made = Made::of(&at).unwrap();
            Outer {
                git,
                dir,
                base,
                made,
            }
        }

        fn at(&self) -> PathBuf {
            self.dir.path().join("scratch")
        }

        fn afresh(&self) -> std::result::Result<(), String> {
            self.made
                .afresh(&self.git, &self.base, &["/dep/node_modules".into()])
        }

        /// The person's work and commit are as they were.
        fn untouched(&self, why: &str) {
            let root = self.dir.path();
            let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
            assert_eq!(read("mine.txt"), "changed", "{why}");
            assert_eq!(read("new.txt"), "new", "{why}");
            let head = git_out(&self.git, root, &["rev-parse", "HEAD"]);
            assert_eq!(head, self.base, "{why}");
        }

        /// Refused, with nothing done in the checkout or around it.
        fn refused(&self, why: &str) {
            let left = self.at().join("left.txt");
            std::fs::write(&left, "x").unwrap();
            assert!(self.afresh().is_err(), "{why}");
            assert!(left.exists(), "nothing was done: {why}");
            self.untouched(why);
        }
    }

    #[test]
    fn a_checkout_is_put_back_and_cleaned_of_all_but_its_dependencies() {
        let o = Outer::new();
        let at = o.at();
        std::fs::create_dir_all(at.join("dep/node_modules")).unwrap();
        for p in ["mine.txt", "left.txt", "dep/node_modules/i.js"] {
            std::fs::write(at.join(p), "x").unwrap();
        }
        o.afresh().unwrap();
        assert_eq!(
            std::fs::read_to_string(at.join("mine.txt")).unwrap(),
            "committed"
        );
        assert!(!at.join("left.txt").exists() && at.join("dep/node_modules/i.js").exists());
        o.untouched("a normal reset");
    }

    /// Tests may remove or replace the checkout's `.git`: the repository around it, or one it
    /// points to, is never reset or cleaned.
    #[test]
    fn a_checkout_that_lost_its_repository_is_never_reset() {
        let o = Outer::new();
        let (root, at) = (o.dir.path(), o.at());
        let git_dir = at.join(".git");
        std::fs::rename(&git_dir, root.join("gone")).unwrap();
        o.refused("no .git");

        let link = format!("gitdir: {}", root.join(".git").to_string_lossy());
        std::fs::write(&git_dir, link).unwrap();
        o.refused("a .git file that names the outer repository");

        std::fs::remove_file(&git_dir).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("gone"), &git_dir).unwrap();
            o.refused("a .git that is a link");
            std::fs::remove_file(&git_dir).unwrap();
        }
        std::fs::rename(root.join("gone"), &git_dir).unwrap();
        for name in ["config.worktree", "commondir"] {
            std::fs::write(git_dir.join(name), "../../.git\n").unwrap();
            o.refused(name);
            std::fs::remove_file(git_dir.join(name)).unwrap();
        }
        o.afresh().unwrap();
        let elsewhere = root.to_string_lossy();
        git_out(&o.git, &at, &["config", "core.worktree", &elsewhere]);
        o.refused("a work tree elsewhere");
    }

    /// What a test leaves in the checkout's `.git` never starts a program: the reset runs
    /// outside whatever confined the test.
    #[cfg(unix)]
    #[test]
    fn a_reset_starts_nothing_a_test_planted() {
        use std::os::unix::fs::PermissionsExt;
        let o = Outer::new();
        let at = o.at();
        let markers = tempfile::tempdir().unwrap();
        let program = |path: &Path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let marker = markers.path().join(name);
            let text = format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let started = || -> Vec<_> {
            std::fs::read_dir(markers.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect()
        };
        let reset = || {
            std::fs::write(at.join("mine.txt"), "x").unwrap();
            git_out(&o.git, &at, &["reset", "-q", "--hard", &o.base]);
        };

        // Hooks: the reset is made, and none runs.
        for hook in [
            "reference-transaction",
            "post-index-change",
            "post-checkout",
        ] {
            program(&at.join(".git/hooks").join(hook));
        }
        std::fs::write(at.join("mine.txt"), "x").unwrap();
        o.afresh().unwrap();
        assert!(started().is_empty(), "{:?}", started());
        o.untouched("planted hooks");
        // They would run in a plain reset.
        reset();
        assert!(!started().is_empty(), "the hooks are ones git runs");
        for name in started() {
            std::fs::remove_file(markers.path().join(name)).unwrap();
        }
        std::fs::remove_dir_all(at.join(".git/hooks")).unwrap();

        // A filter: refused, as it needs the settings.
        let filter = at.join(".git/planted-filter");
        program(&filter);
        std::fs::create_dir_all(at.join(".git/info")).unwrap();
        std::fs::write(at.join(".git/info/attributes"), "* filter=planted\n").unwrap();
        let command = filter.to_string_lossy();
        for kind in ["filter.planted.smudge", "filter.planted.clean"] {
            git_out(&o.git, &at, &["config", kind, &command]);
        }
        std::fs::write(at.join("mine.txt"), "x").unwrap();
        o.refused("a planted filter");
        assert!(started().is_empty(), "{:?}", started());
        reset();
        assert!(!started().is_empty(), "the filter is one git runs");
        o.untouched("after both");
    }

    #[test]
    fn two_rounds_are_proven_only_when_both_are() {
        let p = |code: &str, new_tests: u32| RegressionProof {
            new_tests,
            failed: u32::from(code == PROVEN) * new_tests,
            ..RegressionProof::not_proven(code)
        };
        let both = |last: RegressionProof, first: &str| last.after(Some(&p(first, 1)));
        let all = both(p(PROVEN, 2), PROVEN);
        assert_eq!(
            (all.code.as_str(), all.new_tests, all.failed),
            (PROVEN, 3, 3)
        );
        assert!(!all.at_least_one);
        // The later round changed a test the earlier one had proven.
        let changed = RegressionProof {
            changed_existing: true,
            ..p(PROVEN, 1)
        };
        assert!(both(changed, PROVEN).at_least_one);
        // No test changed since, so the earlier round's still hold.
        assert_eq!(both(p(NO_NEW_TESTS, 0), PROVEN).code, PROVEN);
        assert_eq!(both(p(PROVEN, 1), NO_NEW_TESTS).code, PROVEN);
        assert_eq!(
            both(p(PROVEN, 1), PROVEN_BY_TIMEOUT).code,
            PROVEN_BY_TIMEOUT
        );
        assert_eq!(both(p(PROVEN, 1), FIX_RUN_FAILED).code, FIX_RUN_FAILED);
        assert_eq!(both(p(PARTLY_PROVEN, 1), PROVEN).code, PARTLY_PROVEN);
    }

    #[test]
    fn a_run_that_does_not_end_is_never_said_to_be_a_failing_test() {
        let p = RegressionProof {
            timed_out: 1,
            new_tests: 1,
            ..RegressionProof::not_proven(PROVEN_BY_TIMEOUT)
        };
        let said = p.sentence();
        assert!(
            said.contains("the run of one new test does not end within the time limit")
                && !said.contains("fail"),
            "{said}"
        );
    }

    /// A test of the same name in another file is never the new one's result.
    #[test]
    fn a_same_named_test_of_another_file_is_never_read_as_the_new_one() {
        let new = "it('sorts', () => {});\n";
        let c = case(
            &[("src/a.test.ts", "", new)],
            "✓ src/a.test.ts > sorts 1ms\n",
        );
        let run = |lines: &[(&str, &str)]| -> CommandOutcome {
            let tests = lines
                .iter()
                .map(|(file, status)| {
                    json!({"name": file, "status": status,
                        "assertionResults": [{"ancestorTitles": [], "title": "sorts", "status": status}]})
                })
                .collect::<Vec<_>>();
            let failed = lines.iter().any(|(_, s)| *s == "failed");
            let report = runner_report::parse_jest_json(
                runner_report::Runner::Vitest,
                &json!({"testResults": tests}).to_string(),
                None,
            );
            CommandOutcome {
                report: report.map(std::sync::Arc::new),
                ..out(Some(i32::from(failed)), "")
            }
        };
        let both = [("src/a.test.ts", "passed"), ("src/b.test.ts", "passed")];
        let c = Case {
            fix: run(&both),
            ..c
        };
        // The other one passes on the reviewed code, the new one fails there: no send-back.
        let there = run(&[("src/a.test.ts", "failed"), ("src/b.test.ts", "passed")]);
        let p = c.judge(&there).0;
        assert_eq!((p.code.as_str(), p.still_passing.len()), (PROVEN, 0));
        // Only the other one has a result there: nothing is known of the new one.
        let there = run(&[("src/b.test.ts", "passed")]);
        assert_eq!(c.judge(&there).0.code, TESTS_NOT_NAMED);
    }

    #[test]
    fn a_result_that_may_be_another_files_test_is_ambiguous() {
        let c = Case {
            elsewhere: vec![
                ("tests/half.rs", "rounds_down"),
                ("tests/half.rs", "keeps_zero"),
            ],
            ..two_new()
        };
        for there in [
            out(Some(0), BOTH_PASS),
            out(Some(101), "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n"),
        ] {
            let p = c.judge(&there).0;
            assert_eq!(p.code, TESTS_AMBIGUOUS, "{p:?}");
            assert!(p.still_passing.is_empty(), "never sent back");
        }
        // With both in the run, the Rust module says which is which.
        let run = [
            seen("a::b::tests::halves", None, Ended::Failed),
            seen("c::tests::halves", None, Ended::Passed),
        ];
        let halves = |path: &str| {
            let t: Title = (path.into(), "halves".into());
            verdict(&run, &t, &BTreeSet::from([t.clone()])).0
        };
        assert_eq!(halves("crates/x/src/a/b.rs"), Verdict::Was(Ended::Failed));
        assert_eq!(halves("crates/x/src/c/mod.rs"), Verdict::Was(Ended::Passed));
        assert_eq!(halves("crates/x/src/d.rs"), Verdict::Ambiguous);
    }

    #[test]
    fn a_new_test_left_out_of_the_runs_is_never_proven() {
        let failed = "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n";
        let c = Case {
            left_out: true,
            ..two_new()
        };
        assert_eq!(c.judge(&out(Some(101), failed)).0.code, PARTLY_PROVEN);
    }

    #[test]
    fn only_whole_new_tests_leave_what_was_there_unchanged() {
        let old = "const m = require('../m');\ndescribe('m', () => {\n  test('a', () => { m.a(); });\n});\n";
        let changed =
            |new: &str| TestFile::new("a.test.js", old.into(), new.into()).changes_what_was_there();
        let added = old.replace(
            "});\n});\n",
            "});\n  // #1: b hung.\n  test('b', () => { m.b(); });\n});\n",
        );
        assert_ne!(added, old);
        assert!(!changed(&added));
        assert!(changed(&old.replace("m.a()", "m.a(1)")));
        assert!(changed(&format!("beforeEach(() => m.reset());\n{old}")));
        assert!(changed("const m = require('../m');\n"));
    }

    #[test]
    fn a_title_is_looked_for_by_its_longest_plain_piece() {
        assert_eq!(source_piece("it's a 'quoted' one"), "quoted");
        assert_eq!(source_piece("adds ${a} to the total"), "to the total");
        assert_eq!(source_piece("${a}"), "");
        assert!(holds("fn halves() {}", "halves"));
        assert!(!holds("fn halves_twice() {}", "halves"));
        assert!(holds("it('sorts by name twice'", "sorts by name"));
    }

    fn files(all: &[(&str, &str)]) -> Files {
        (
            all.iter()
                .map(|(p, t)| {
                    let id = hex::encode(Sha256::digest(t.as_bytes()));
                    ((*p).to_owned(), Some(id))
                })
                .collect(),
            all.iter()
                .map(|(p, t)| ((*p).to_owned(), t.as_bytes().to_vec()))
                .collect(),
        )
    }

    #[test]
    fn inline_rust_tests_run_beside_the_reviewed_code() {
        let old = "pub fn half(n: i32) -> i32 {\n    n\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn zero() {}\n}\n";
        let new = "pub fn half(n: i32) -> i32 {\n    n / 2\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn zero() {}\n    #[test]\n    fn halves() {}\n}\n";
        let s = split(
            &files(&[("src/lib.rs", new)]),
            &files(&[("src/lib.rs", old)]),
        );
        let there = String::from_utf8(s.blobs["src/lib.rs"].clone()).unwrap();
        assert!(
            there.contains("fn halves()") && !there.contains("n / 2"),
            "{there}"
        );
        assert!(s.inline && s.tests.len() == 1 && !s.left_out);
        assert!(s.tests[0].added.contains("fn halves()"));
    }

    #[test]
    fn tests_beside_other_code_are_left_out_and_said() {
        let old = "def half(n):\n    return n\n";
        let new = "def half(n):\n    return n // 2\n\ndef test_half():\n    assert half(5) == 2\n";
        let s = split(
            &files(&[("app.py", new), ("same.py", old)]),
            &files(&[("app.py", old), ("same.py", old)]),
        );
        assert!(s.left_out && s.tests.is_empty());
        assert_eq!(s.entries.len(), 1, "an unchanged file is not rewritten");
        assert_eq!(s.blobs["app.py"], old.as_bytes());
    }

    #[test]
    fn only_a_proven_proof_is_said_to_be_one() {
        for code in [
            PASSES_ON_REVIEWED,
            CHANGED_TESTS_NOT_PROVEN,
            PARTLY_PROVEN,
            REVIEWED_BUILD_FAILED,
            TESTS_NOT_NAMED,
            TIMEOUT_UNCLEAR,
            TESTS_AMBIGUOUS,
            NOT_RESTORED,
            TESTS_BESIDE_CODE,
            FIX_RUN_FAILED,
            FIX_RUN_TIMED_OUT,
            NO_TEST_COMMAND,
            NO_GIT,
            NO_REVIEWED_REVISION,
            CANCELLED,
            DID_NOT_START,
        ] {
            let p = RegressionProof::not_proven(code);
            assert!(
                !p.is_proven() && p.sentence().starts_with("Not proven: "),
                "{code}"
            );
            assert_eq!(p.codes()["proven"], false);
        }
        assert!(RegressionProof::not_proven(PROVEN).is_proven());
    }
}
