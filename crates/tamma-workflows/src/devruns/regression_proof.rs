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
//!
//! What was seen is recorded as a closed code ([`RegressionProof::code`]). Only `proven` and
//! `proven_by_timeout` say the tests were proven; every other code says why they were not, and
//! none of them blocks the run. A new test that passes on the reviewed revision goes back to
//! the agent once, by name; a test for something that already worked may be right, so if it
//! still passes the run goes on with that recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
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
/// As [`PROVEN`], but at least one new test had not ended when the time limit was reached on the
/// reviewed revision (it ends well within the limit with the fix).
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
/// The run on the reviewed revision reached the limit, but the fix needed most of it as well.
pub const TIMEOUT_UNCLEAR: &str = "timeout_unclear";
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

/// The work as the review saw it: a commit and the files that differed from it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedRevision {
    pub base: String,
    /// Each file's git blob, its link target ([`tracked_guard::SYMLINK_SNAPSHOT_PREFIX`]), or
    /// `None` when it was deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<(String, Option<String>)>,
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
    /// Those that pass there too, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub still_passing: Vec<String>,
    /// What the proof was made of (both revisions' files and the command): the same is never
    /// run twice.
    #[serde(default)]
    pub key: String,
}

impl RegressionProof {
    fn not_proven(code: &str) -> Self {
        RegressionProof {
            code: code.into(),
            ..Default::default()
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
        })
    }

    /// One sentence for the reviewer and the person. It claims a proof only for a proven one.
    pub fn sentence(&self) -> String {
        match self.code.as_str() {
            PROVEN => "Tamma ran the new or changed tests on the reviewed revision, where they fail, and with the fix, where they pass.".into(),
            PROVEN_BY_TIMEOUT => format!("Tamma ran the new tests on the reviewed revision, where they fail ({} did not end within the time limit there), and with the fix, where they pass.", self.timed_out),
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

/// The fix's own test lines, and the two runs, for [`judge`].
struct Runs<'a> {
    fix: &'a CommandOutcome,
    fix_took: Duration,
    reviewed: &'a CommandOutcome,
    limit: Duration,
    added_text: &'a str,
    before_text: &'a str,
    after_text: &'a str,
    guards: &'a BTreeSet<String>,
    /// Some new tests could not be separated from product code and were not run.
    left_out: bool,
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

/// The names a run gives as passing.
fn passing(o: &CommandOutcome) -> BTreeSet<String> {
    if let Some(r) = runner_report::usable_report(o) {
        return r.names(Some(runner_report::Status::Passed));
    }
    let not = |names: BTreeSet<String>, n: &String| !names.contains(n);
    let mut names: BTreeSet<String> = trusted::ran_tests(o)
        .into_iter()
        .filter(|n| not(trusted::failing_tests(o), n) && not(trusted::skipped_tests(o), n))
        .collect();
    // A run stopped at its limit still wrote down what had passed by then.
    if let Some(r) = o.report.as_deref().filter(|_| o.timed_out) {
        names.extend(r.names(Some(runner_report::Status::Passed)));
    }
    names
}

/// Whether a run stopped at its limit had printed `declared` as passing.
fn printed_passing(o: &CommandOutcome, declared: &str) -> bool {
    o.timed_out
        && !declared.contains("${")
        && o.full_text()
            .lines()
            .any(|l| trusted::reports_a_pass(l) && l.contains(declared))
}

fn judge(runs: &Runs) -> RegressionProof {
    let Runs { fix, reviewed, .. } = *runs;
    let nothing = BTreeSet::new();
    let zero = super::store::RunCounts::default();
    // Every test the fix's lines declare, whatever a run says of it.
    let new = trusted::passing_new_tests(&trusted::RedInput {
        baseline: &zero,
        after: &zero,
        baseline_failing: None,
        baseline_ran: None,
        after_failing: &nothing,
        added_markers: 0,
        added_text: runs.added_text,
        before_text: runs.before_text,
        after_text: runs.after_text,
        only_tests_changed: false,
        output_names_red_file: false,
        baseline_rerun: None,
        guards: runs.guards,
        after_ran: None,
    });
    let with_fix = passing(fix);
    let there = passing(reviewed);
    let failing = trusted::failing_tests(reviewed);
    let build_failed = !reviewed.passed() && {
        let text = reviewed.full_text();
        trusted::compile_error(text) || trusted::missing_code(text)
    };
    // Near the limit with the fix as well, a run stopped there may only be slow.
    let timeout_tells = runs.fix_took.saturating_mul(2) <= runs.limit;

    if new.is_empty() {
        // Only a test in a file the fix changed: another that fails there is not the fix's work.
        let theirs = |n: &str| {
            let title = n.rsplit(" > ").next().unwrap_or(n);
            let title = title.rsplit("::").next().unwrap_or(title).trim();
            !title.is_empty() && runs.after_text.contains(title)
        };
        let changed = failing
            .iter()
            .filter(|n| with_fix.contains(*n) && theirs(n))
            .count();
        return RegressionProof {
            code: if changed > 0 && !runs.left_out {
                PROVEN
            } else if build_failed {
                REVIEWED_BUILD_FAILED
            } else {
                CHANGED_TESTS_NOT_PROVEN
            }
            .into(),
            failed: count(changed),
            ..Default::default()
        };
    }
    let mut proof = RegressionProof {
        new_tests: count(new.len()),
        ..Default::default()
    };
    let mut unknown = 0u32;
    for name in &new {
        let d = one(name);
        let among = |names: &BTreeSet<String>| names.iter().any(|n| trusted::named_in(n, &d));
        let passes_there = among(&there)
            || printed_passing(reviewed, name)
            // A runner that names no test it ran: the whole run passed there.
            || (reviewed.passed() && trusted::ran_tests(reviewed).is_empty());
        if passes_there {
            proof.still_passing.push(name.clone());
        } else if !with_fix.is_empty() && !among(&with_fix) {
            // It gave no pass with the fix (skipped, or never run): it shows nothing.
            unknown += 1;
        } else if among(&failing) {
            proof.failed += 1;
        } else if reviewed.timed_out && !with_fix.is_empty() {
            proof.timed_out += 1;
        } else {
            unknown += 1;
        }
    }
    proof.code = if !proof.still_passing.is_empty() {
        PASSES_ON_REVIEWED
    } else if proof.timed_out > 0 && !timeout_tells {
        TIMEOUT_UNCLEAR
    } else if unknown == 0 && !runs.left_out {
        if proof.timed_out > 0 {
            PROVEN_BY_TIMEOUT
        } else {
            PROVEN
        }
    } else if proof.failed + proof.timed_out > 0 {
        PARTLY_PROVEN
    } else if build_failed {
        REVIEWED_BUILD_FAILED
    } else {
        TESTS_NOT_NAMED
    }
    .into();
    proof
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
    changed_tests: bool,
    added_text: String,
    before_text: String,
    after_text: String,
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
        s.changed_tests |= now.is_some();
        let lines: BTreeSet<&str> = old.lines().collect();
        for l in new.lines().filter(|l| !lines.contains(l)) {
            s.added_text.push_str(l);
            s.added_text.push('\n');
        }
        s.before_text.push_str(&old);
        s.before_text.push('\n');
        s.after_text.push_str(&new);
        s.after_text.push('\n');
    }
    s
}

fn key(cmd: &[String], reviewed: &ReviewedRevision, fixed: &Files) -> String {
    let all = json!([cmd, reviewed, fixed.0]).to_string();
    hex::encode(Sha256::digest(all.as_bytes()))
}

/// Python tells a stale `.pyc` by its source's size and modification second: a file put back
/// within the second it was written in could run the fix's bytecode.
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
        match self.regression_proof(root, run_id, step_seq, git, facts, guards) {
            Ok(proof) => Ok(proof),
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
        let fixed =
            driver::snapshot_working_tree_for_journal(git, root, &paths).map_err(unreadable)?;
        let cmd = facts.test_command.clone().unwrap_or_default();
        let key = key(&cmd, reviewed, &fixed);
        if let Some(done) = facts.regression_proof.as_ref().filter(|p| p.key == key) {
            return Ok(done.clone());
        }

        let scratch = self.scratch_checkout(root, run_id, step_seq, git, &reviewed.base)?;
        let proof = (|| {
            let at = scratch.path();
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
            if !split.changed_tests {
                return Err(Stopped::Code(if split.left_out {
                    TESTS_BESIDE_CODE
                } else {
                    NO_NEW_TESTS
                }));
            }
            if cmd.is_empty() {
                return Err(Stopped::Code(NO_TEST_COMMAND));
            }
            driver::link_dependency_folders(root, at)
                .map_err(|e| Stopped::from(("dependencies_not_linked", e)))?;
            let overlay = |e: String| Stopped::from(("overlay_failed", e));
            driver::write_working_tree_entries(at, &fixed.0, &fixed.1, "proof_fix")
                .map_err(overlay)?;
            let written = Instant::now();
            // The new tests' files alone where the runner takes files, else the whole command.
            let narrowed = (!split.inline && !split.test_files.is_empty())
                .then(|| runner_report::only_files(at, &cmd, &split.test_files))
                .flatten();
            let cmd = narrowed.unwrap_or(cmd);
            let limit = self
                .cfg
                .limits
                .regression_proof_timeout
                .min(self.cfg.limits.test_timeout);

            let (fix, fix_took) = self.proof_run(run_id, at, &cmd, limit)?;
            if !fix.passed() {
                return Err(Stopped::Code(if fix.timed_out {
                    FIX_RUN_TIMED_OUT
                } else {
                    FIX_RUN_FAILED
                }));
            }
            std::thread::sleep(MTIME_STEP.saturating_sub(written.elapsed()));
            driver::write_working_tree_entries(at, &split.entries, &split.blobs, "proof_reverted")
                .map_err(overlay)?;
            let (there, _) = self.proof_run(run_id, at, &cmd, limit)?;
            Ok(judge(&Runs {
                fix: &fix,
                fix_took,
                reviewed: &there,
                limit,
                added_text: &split.added_text,
                before_text: &split.before_text,
                after_text: &split.after_text,
                guards,
                left_out: split.left_out,
            }))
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
                    let out = runner_report::run_with_report_cancellable(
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

    fn judged(reviewed: &CommandOutcome, fix_took: Duration) -> RegressionProof {
        judge(&Runs {
            fix: &out(Some(0), BOTH_PASS),
            fix_took,
            reviewed,
            limit: LIMIT,
            added_text: ADDED,
            before_text: "",
            after_text: ADDED,
            guards: &BTreeSet::new(),
            left_out: false,
        })
    }

    const QUICK: Duration = Duration::from_secs(1);

    #[test]
    fn each_new_test_is_judged_by_its_own_result() {
        let failed = "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n";
        let p = judged(&out(Some(101), failed), QUICK);
        assert_eq!((p.code.as_str(), p.new_tests, p.failed), (PROVEN, 2, 2));

        // The run failed, but one of the two passes there: the failure proves only the other.
        let one = "test rounds_down ... FAILED\ntest keeps_zero ... ok\n\nfailures:\n    rounds_down\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n";
        let p = judged(&out(Some(101), one), QUICK);
        assert_eq!(p.code, PASSES_ON_REVIEWED);
        assert_eq!(p.still_passing, ["keeps_zero"]);

        // One has no result at all.
        let half = "test rounds_down ... FAILED\n\nfailures:\n    rounds_down\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
        assert_eq!(judged(&out(Some(101), half), QUICK).code, PARTLY_PROVEN);

        // A failed run that names nothing is nobody's failure.
        let p = judged(&out(Some(1), "something went wrong\n"), QUICK);
        assert_eq!((p.code.as_str(), p.failed), (TESTS_NOT_NAMED, 0));

        let p = judged(
            &out(Some(101), "error[E0425]: cannot find function `half`\n"),
            QUICK,
        );
        assert_eq!((p.code.as_str(), p.failed), (REVIEWED_BUILD_FAILED, 0));
    }

    #[test]
    fn a_timeout_proves_only_what_had_not_passed_and_only_when_the_fix_is_quick() {
        let hung = out(None, "running 2 tests\n");
        let p = judged(&hung, QUICK);
        assert_eq!((p.code.as_str(), p.timed_out), (PROVEN_BY_TIMEOUT, 2));
        // The fix needed most of the limit: the reviewed run may only have been slower.
        assert_eq!(judged(&hung, LIMIT * 2 / 3).code, TIMEOUT_UNCLEAR);
        // One had passed before the other hung.
        let p = judged(
            &out(None, "running 2 tests\ntest keeps_zero ... ok\n"),
            QUICK,
        );
        assert_eq!(p.code, PASSES_ON_REVIEWED);
        assert_eq!(p.still_passing, ["keeps_zero"]);
        assert!(printed_passing(
            &out(None, "✔ keeps zero (1.2ms)\n"),
            "keeps zero"
        ));
    }

    #[test]
    fn a_changed_test_is_proven_only_by_its_own_failure() {
        let kept = "#[test]\nfn rounds_down() { assert_eq!(half(5), 2); }\n";
        let judged = |failed: &str| {
            let text = format!(
                "test {failed} ... FAILED\n\nfailures:\n    {failed}\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n"
            );
            judge(&Runs {
                fix: &out(Some(0), BOTH_PASS),
                fix_took: QUICK,
                reviewed: &out(Some(101), &text),
                limit: LIMIT,
                added_text: "fn rounds_down() { assert_eq!(half(5), 2); }\n",
                before_text: "#[test]\nfn rounds_down() { assert_eq!(half(4), 2); }\n",
                after_text: kept,
                guards: &BTreeSet::new(),
                left_out: false,
            })
            .code
        };
        assert_eq!(judged("rounds_down"), PROVEN);
        // A test of another file fails on the reviewed code: that says nothing of the change.
        assert_eq!(judged("keeps_zero"), CHANGED_TESTS_NOT_PROVEN);
    }

    #[test]
    fn a_new_test_left_out_of_the_runs_is_never_proven() {
        let failed = "failures:\n    rounds_down\n    keeps_zero\n\ntest result: FAILED. 0 passed; 2 failed; 0 ignored\n";
        let guards = BTreeSet::new();
        let p = judge(&Runs {
            fix: &out(Some(0), BOTH_PASS),
            fix_took: QUICK,
            reviewed: &out(Some(101), failed),
            limit: LIMIT,
            added_text: ADDED,
            before_text: "",
            after_text: ADDED,
            guards: &guards,
            left_out: true,
        });
        assert_eq!(p.code, PARTLY_PROVEN);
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
        assert!(s.inline && s.changed_tests && !s.left_out);
        assert!(s.added_text.contains("fn halves()"));
    }

    #[test]
    fn tests_beside_other_code_are_left_out_and_said() {
        let old = "def half(n):\n    return n\n";
        let new = "def half(n):\n    return n // 2\n\ndef test_half():\n    assert half(5) == 2\n";
        let s = split(
            &files(&[("app.py", new), ("same.py", old)]),
            &files(&[("app.py", old), ("same.py", old)]),
        );
        assert!(s.left_out && !s.changed_tests);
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
