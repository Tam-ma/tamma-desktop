//! Shared worktree safety floors enforced identically for BOTH local declarative flows (engine >=3)
//! and Brain flows (`desktop-coding`, Full/Lite orchestrator steps).
//!
//! Safety floors trigger whenever a step **actually changed the worktree** (determined by pre/post
//! worktree fingerprint), NEVER from a stage name, role name, or flow flag:
//! 1. **Read-only mutation = failure:** a read-only or review step that changes any file in the
//!    worktree fails immediately.
//! 2. **Existing-test guard:** modifying or deleting a pre-existing tracked test or helper fails
//!    closed; adding new tests (and safe additive imports) is allowed.
//! 3. **New-tests-fail-on-base proof:** whenever a step added new tests, Tamma verifies they fail
//!    on the base commit without needing an extra model turn. Changes with zero new tests (docs,
//!    pure refactor) pass this proof (review judges whether tests were needed).
//! 4. **Verify reuse:** a passing `verify_gate` result is cached by `(worktree_fingerprint, checks)`
//!    so an unchanged worktree never runs verify twice, and any worktree mutation invalidates it.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::tracked_guard;
use super::trusted;

/// Validates a stage identifier structurally: 1..=64 ASCII characters in `[A-Za-z0-9._:-]`,
/// starting with an ASCII alphanumeric character (no slashes, spaces, or path traversal).
pub fn is_valid_stage_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
        && !id.contains("..")
}

/// Deterministic content fingerprint of a checkout (`HEAD` OID + git status + content and
/// executable mode of every dirty/untracked file). Returns `None` if git status cannot be read
/// or any modified file cannot be read cleanly, so callers fail closed instead of reusing stale
/// check results.
pub fn worktree_fingerprint(git: Option<&tamma_git::Git>, root: &Path) -> Option<String> {
    let git = git?;
    let head = git
        .cmd(root)
        .args(["rev-parse", "HEAD"])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())?;
    let status = git
        .cmd(root)
        .args(["status", "--porcelain=v1", "-z", "-uall"])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))?;
    let mut h = Sha256::new();
    h.update(b"head\0");
    h.update(head.as_bytes());
    h.update(b"\0status\0");
    h.update(&status.stdout);
    h.update(b"\0files\0");

    let mut paths: Vec<Vec<u8>> = Vec::new();
    let mut entries = status.stdout.split(|&b| b == 0).peekable();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        paths.push(entry[3..].to_vec());
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            if let Some(orig) = entries.next() {
                paths.push(orig.to_vec());
            }
        }
    }
    paths.sort();
    paths.dedup();

    for raw in paths {
        let rel = bytes_to_path(&raw)?;
        h.update(&raw);
        h.update(b"\0");
        let full = root.join(&rel);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&full).ok()?;
                h.update(b"L\0");
                h.update(target.as_os_str().as_encoded_bytes());
            }
            Ok(meta) if meta.is_file() => {
                let bytes = std::fs::read(&full).ok()?;
                h.update(b"F\0");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let exec = if (meta.permissions().mode() & 0o111) != 0 {
                        b'1'
                    } else {
                        b'0'
                    };
                    h.update([exec, 0]);
                }
                h.update((bytes.len() as u64).to_le_bytes());
                h.update(&bytes);
            }
            Ok(_) => {
                h.update(b"D\0");
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                h.update(b"X\0");
            }
            Err(_) => return None,
        }
        h.update(b"\0");
    }
    Some(hex::encode(h.finalize()))
}

#[cfg(unix)]
fn bytes_to_path(raw: &[u8]) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(raw)))
}

#[cfg(not(unix))]
fn bytes_to_path(raw: &[u8]) -> Option<std::path::PathBuf> {
    std::str::from_utf8(raw).ok().map(std::path::PathBuf::from)
}

/// Cached passing `verify_gate` result bound to an exact worktree fingerprint and check list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyCache {
    pub fingerprint: String,
    pub checks: BTreeSet<String>,
    pub output: String,
}

impl VerifyCache {
    pub fn new(fingerprint: String, checks: &[String], output: String) -> Self {
        Self {
            fingerprint,
            checks: normalize_check_names(checks),
            output,
        }
    }

    /// True iff the worktree fingerprint is identical AND every requested check was covered by
    /// the cached passing run.
    pub fn covers(&self, fingerprint: &str, requested_checks: &[String]) -> bool {
        if self.fingerprint != fingerprint {
            return false;
        }
        let wanted = normalize_check_names(requested_checks);
        !wanted.is_empty() && wanted.is_subset(&self.checks)
    }
}

pub fn normalize_check_names(checks: &[String]) -> BTreeSet<String> {
    checks
        .iter()
        .map(|c| match c.trim().to_ascii_lowercase().as_str() {
            "test" | "tests" => "tests".to_owned(),
            other => other.to_owned(),
        })
        .filter(|c| !c.is_empty())
        .collect()
}

/// Why proving newly added tests on the base commit could not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseProofError {
    /// Tamma is shutting down; the step stays active and runs again after restart.
    Stopping,
    /// The workflow or run was cancelled before the proof could complete.
    Cancelled,
    /// The proof could not run safely (fail closed).
    Unavailable(String),
}

/// Outcome of running the shared post-turn worktree safety floors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloorOutcome {
    /// No worktree mutation occurred, or all mutations satisfied every safety floor.
    Clean {
        worktree_changed: bool,
        changed_files: Vec<String>,
        new_test_files: Vec<String>,
    },
    /// A read-only / review step mutated files in the worktree (always a failure).
    ReadOnlyMutated { changed_files: Vec<String> },
    /// A step modified or removed pre-existing tracked tests or tracked test helpers.
    ExistingTestsEdited { detail: String, files: Vec<String> },
    /// A step added new tests, and those new tests already pass on the base commit.
    NewTestsPassOnBase { files: Vec<String>, detail: String },
    /// Baseline inspection was interrupted by daemon shutdown or run cancellation (never a
    /// failed receipt).
    Interrupted { stopping: bool },
    /// Baseline inspection could not run safely (fail closed).
    Unavailable { reason: String },
}

/// Pre-existing tracked tests or helpers a step modified or removed: what changed, and the
/// files.
pub(crate) struct ExistingTestEdits {
    pub detail: String,
    pub files: Vec<String>,
}

/// The existing-test guard: the tracked tests and helpers compared with the pre-run baseline
/// ([`tracked_guard::find_base_tracked_edits`]). `Ok(None)` when none was modified or removed;
/// `Err` when the comparison could not run (fail closed).
pub(crate) fn existing_tests_floor(
    check: &FloorCheck<'_>,
) -> std::result::Result<Option<ExistingTestEdits>, String> {
    // A file could not be recorded when the run started, and it may be any of the tests: they
    // cannot be told from what they were, so the check cannot run (#1158 review 3). It never
    // falls back to skipping them, even when no test is listed: the list may be what failed.
    if check.base_tracked_snapshot_incomplete {
        return Err(SNAPSHOT_INCOMPLETE.into());
    }
    if check.tracked_test_files.is_empty() {
        return Ok(None);
    }
    let edits = tracked_guard::find_base_tracked_edits(
        check.git,
        check.root,
        check.base_ref,
        check.base_tracked_snapshot,
        check.base_tracked_snapshot_incomplete,
        check.tracked_test_files,
    )
    .map_err(|why| format!("could not inspect pre-existing tracked tests: {why}"))?;
    if edits.is_empty() {
        return Ok(None);
    }
    Ok(Some(ExistingTestEdits {
        files: edits.iter().map(|e| e.path.clone()).collect(),
        detail: edits
            .iter()
            .map(tracked_guard::TrackedFileChange::summary)
            .collect::<Vec<_>>()
            .join("; "),
    }))
}

/// [`existing_tests_floor`] as a floor's outcome; `None` when it refused nothing.
fn existing_tests_outcome(check: &FloorCheck<'_>) -> Option<FloorOutcome> {
    match existing_tests_floor(check) {
        Ok(None) => None,
        Ok(Some(e)) => Some(FloorOutcome::ExistingTestsEdited {
            detail: e.detail,
            files: e.files,
        }),
        Err(reason) => Some(FloorOutcome::Unavailable { reason }),
    }
}

/// Why the existing tests cannot be checked: a file could not be recorded when the run
/// started.
const SNAPSHOT_INCOMPLETE: &str =
    "the record of the files before the run is incomplete, so the tests cannot be compared";

/// Parameters for [`enforce_post_turn_floors`].
#[derive(Debug)]
pub struct FloorCheck<'a> {
    pub git: Option<&'a tamma_git::Git>,
    pub root: &'a Path,
    pub base_ref: &'a str,
    pub dirty_before: &'a [(String, String)],
    pub before_fp: Option<&'a str>,
    pub after_fp: Option<&'a str>,
    pub read_only: bool,
    pub tracked_test_files: &'a [String],
    pub base_tracked_snapshot: &'a [(String, Option<String>)],
    pub base_tracked_snapshot_incomplete: bool,
    /// The files the run changed from its base commit to the worktree, committed edits
    /// included, less what the person had changed before the run and the run left alone. The
    /// new-test proof covers all of them, not only what this turn left uncommitted.
    pub run_changes: &'a [String],
}

/// Enforces the shared worktree safety floors after any model turn (local engine-3 OR Brain).
/// A turn that changed nothing gets only the existing-test guard (when it may edit): what an
/// earlier step left edited still counts.
///
/// `verify_new_tests_fail_on_base` is called ONLY when the turn mutated the worktree AND added
/// new test markers relative to `base_ref`: it receives the list of changed test files with new
/// tests and returns `Ok(true)` if the new tests failed on base (expected) or `Ok(false)` if
/// they already passed on base (refused!). Returning `Err(msg)` fails closed as `Unavailable`.
pub fn enforce_post_turn_floors<F>(
    check: &FloorCheck<'_>,
    verify_new_tests_fail_on_base: Option<F>,
) -> FloorOutcome
where
    F: FnOnce(&[String]) -> std::result::Result<bool, BaseProofError>,
{
    let dirty_after = check
        .git
        .map(|g| trusted::dirty_files(g, check.root))
        .unwrap_or_default();
    let changed_since_start = trusted::changed_between(check.dirty_before, &dirty_after);
    let worktree_changed = match (check.before_fp, check.after_fp) {
        (Some(before), Some(after)) => before != after,
        // If either fingerprint couldn't be computed, fall back to dirty file presence so we
        // never miss a mutation on a read-only step.
        _ => !changed_since_start.is_empty(),
    };

    if !worktree_changed {
        // An editing step that changed nothing still leaves the worktree as the last step did:
        // an edit of an existing test that was refused, or that no floor saw, stands until it
        // is put back (#1153). The comparison with the base runs again; it runs no tests.
        if !check.read_only {
            if let Some(refused) = existing_tests_outcome(check) {
                return refused;
            }
        }
        return FloorOutcome::Clean {
            worktree_changed: false,
            changed_files: Vec::new(),
            new_test_files: Vec::new(),
        };
    }

    // Floor 1: A read-only or review step that mutated the worktree ALWAYS fails.
    if check.read_only {
        let files = if !changed_since_start.is_empty() {
            changed_since_start
        } else {
            dirty_after.into_iter().map(|(p, _)| p).collect()
        };
        return FloorOutcome::ReadOnlyMutated {
            changed_files: files,
        };
    }

    // Floor 2: Existing-test guard (additive new tests + safe imports are allowed; modifying or
    // deleting pre-existing tracked tests or tracked helpers fails closed).
    if let Some(refused) = existing_tests_outcome(check) {
        return refused;
    }

    // Floor 3: Unconditional new-tests-fail-on-base proof whenever new tests were added.
    // A change with zero new tests (docs, pure refactor) passes this proof; review judges
    // whether tests were needed.
    let mut proved = changed_since_start.clone();
    for p in check.run_changes {
        if !proved.contains(p) {
            proved.push(p.clone());
        }
    }
    let new_test_files = files_with_added_tests(check.git, check.root, check.base_ref, &proved);
    if !new_test_files.is_empty() {
        if let Some(prove) = verify_new_tests_fail_on_base {
            match prove(&new_test_files) {
                Ok(true) => {}
                Ok(false) => {
                    return FloorOutcome::NewTestsPassOnBase {
                        detail: format!(
                            "New tests in {} already pass on base commit `{}` (new tests must fail on the old code and pass on the new).",
                            new_test_files.join(", "),
                            check.base_ref,
                        ),
                        files: new_test_files,
                    };
                }
                Err(BaseProofError::Stopping) => {
                    return FloorOutcome::Interrupted { stopping: true };
                }
                Err(BaseProofError::Cancelled) => {
                    return FloorOutcome::Interrupted { stopping: false };
                }
                Err(BaseProofError::Unavailable(reason)) => {
                    return FloorOutcome::Unavailable { reason };
                }
            }
        }
    }

    FloorOutcome::Clean {
        worktree_changed: true,
        changed_files: changed_since_start,
        new_test_files,
    }
}

/// Returns the subset of `changed_files` that contain newly added test markers relative to
/// `base_ref`.
pub fn files_with_added_tests(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base_ref: &str,
    changed_files: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for rel in changed_files {
        let Some(full) = trusted::contained_file(root, rel) else {
            continue;
        };
        if trusted::is_symlink(&full) {
            continue;
        }
        let Ok(now) = std::fs::read_to_string(&full) else {
            continue;
        };
        let before = git
            .and_then(|g| {
                g.cmd(root)
                    .args(["show", &format!("{base_ref}:{rel}")])
                    .run()
                    .ok()
                    .filter(|o| o.code == Some(0))
            })
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if trusted::test_markers(&now) > trusted::test_markers(&before) {
            out.push(rel.clone());
        }
    }
    out
}

/// Returns true if any changed path looks like a UI/frontend file (used to drive `ui_changed`
/// conditions in declarative flows so `ui_check` runs only when the UI changed).
pub fn has_ui_changes(changed_files: &[String]) -> bool {
    changed_files.iter().any(|p| {
        let lower = p.to_ascii_lowercase();
        lower.ends_with(".svelte")
            || lower.ends_with(".tsx")
            || lower.ends_with(".jsx")
            || lower.ends_with(".vue")
            || lower.ends_with(".css")
            || lower.ends_with(".scss")
            || lower.ends_with(".html")
            || lower.contains("/components/")
            || lower.contains("/views/")
            || lower.contains("/pages/")
    })
}

/// Returns `Some((changed_files, unified_diff))` against `base_ref` so review steps always
/// receive both the list of changed files (committed since `base_ref` plus uncommitted dirty
/// files) and the diff. Returns `None` when the repository or diff cannot be read — never
/// turning an unreadable change into an empty diff.
pub fn review_diff_context(
    git: &tamma_git::Git,
    root: &Path,
    base_ref: &str,
) -> Option<(Vec<String>, String)> {
    let dirty = trusted::try_dirty_files(git, root)?;
    let committed = trusted::changed_paths_since(git, root, base_ref)?;
    let diff = trusted::diff_against(git, root, base_ref)?;
    let mut changed: Vec<String> = committed;
    for (p, _) in dirty {
        if !changed.iter().any(|existing| existing == &p) {
            changed.push(p);
        }
    }
    Some((changed, diff))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_id_validation_accepts_declarative_ids_and_rejects_paths() {
        for valid in ["build", "code_review", "ui_check", "verify", "step-1:v2.0"] {
            assert!(is_valid_stage_id(valid), "should accept {valid}");
        }
        for invalid in [
            "",
            "/home/dev/shop/secret.rs",
            "../escape",
            "bad/stage",
            "has space",
            "-leading-dash",
            &"a".repeat(65),
        ] {
            assert!(!is_valid_stage_id(invalid), "should reject {invalid}");
        }
    }

    #[test]
    fn verify_cache_reuses_same_fingerprint_and_invalidates_on_change() {
        let cache = VerifyCache::new(
            "fp-1".into(),
            &["test".into(), "lint".into()],
            "all ok".into(),
        );
        assert!(cache.covers("fp-1", &["tests".into()]));
        assert!(cache.covers("fp-1", &["test".into(), "lint".into()]));
        assert!(!cache.covers("fp-1", &["test".into(), "build".into()]));
        assert!(!cache.covers("fp-2", &["test".into()]));
    }

    /// #1158 review 3: a record of the files before the run that could not be completed (a
    /// file of the person's could not be read) never turns the check of the existing tests
    /// off: a weakened test it does not hold cannot be told from the base, so the check cannot
    /// run, and the step fails as `floor_unavailable`.
    #[test]
    fn an_incomplete_record_never_turns_the_existing_test_check_off() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = tamma_git::Git::system().unwrap();
        let run = |args: &[&str]| {
            let out = git.cmd(root).args(args).run().unwrap();
            assert_eq!(out.code, Some(0), "git {args:?}");
            out.text()
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::create_dir_all(root.join("test")).unwrap();
        let test = vec!["test/app.test.js".to_owned()];
        std::fs::write(
            root.join(&test[0]),
            "test('add', () => {\n  expect(add(1, 2)).toBe(3);\n});\n",
        )
        .unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        let base = run(&["rev-parse", "HEAD"]);
        std::fs::write(root.join(&test[0]), "test('add', () => {});\n").unwrap();
        let check = |incomplete: bool| FloorCheck {
            git: Some(&git),
            root,
            base_ref: base.trim(),
            dirty_before: &[],
            before_fp: None,
            after_fp: None,
            read_only: false,
            tracked_test_files: &test,
            base_tracked_snapshot: &[],
            base_tracked_snapshot_incomplete: incomplete,
            run_changes: &[],
        };
        assert!(existing_tests_floor(&check(true)).is_err());
        let complete = existing_tests_floor(&check(false)).unwrap();
        assert_eq!(complete.map(|e| e.files), Some(test.clone()));
        // #1158 re-check F4: nor when no test is listed, since the list may be what failed;
        // a complete record with none listed has nothing to check.
        let none_listed = |incomplete: bool| FloorCheck {
            tracked_test_files: &[],
            ..check(incomplete)
        };
        assert!(existing_tests_floor(&none_listed(true)).is_err());
        assert!(existing_tests_floor(&none_listed(false)).unwrap().is_none());
    }

    #[test]
    fn read_only_step_that_mutates_worktree_fails_floor() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = enforce_post_turn_floors(
            &FloorCheck {
                git: None,
                root: dir.path(),
                base_ref: "HEAD",
                dirty_before: &[],
                before_fp: Some("fp-before"),
                after_fp: Some("fp-after"),
                read_only: true,
                tracked_test_files: &[],
                base_tracked_snapshot: &[],
                run_changes: &[],
                base_tracked_snapshot_incomplete: false,
            },
            None::<fn(&[String]) -> std::result::Result<bool, BaseProofError>>,
        );
        assert!(matches!(outcome, FloorOutcome::ReadOnlyMutated { .. }));
    }

    #[test]
    fn new_tests_that_already_pass_on_base_fail_proof_while_zero_new_tests_pass() {
        let dir = tempfile::tempdir().unwrap();
        let git = tamma_git::Git::system().unwrap();
        git.cmd(dir.path()).args(["init"]).run().unwrap();
        git.cmd(dir.path())
            .args(["config", "user.email", "t@example.com"])
            .run()
            .unwrap();
        git.cmd(dir.path())
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        git.cmd(dir.path()).args(["add", "."]).run().unwrap();
        git.cmd(dir.path())
            .args(["commit", "-m", "init"])
            .run()
            .unwrap();

        let fp0 = worktree_fingerprint(Some(&git), dir.path()).unwrap();

        // Docs-only edit (0 new tests): passes proof without failing.
        std::fs::write(dir.path().join("README.md"), "hello updated\n").unwrap();
        let fp1 = worktree_fingerprint(Some(&git), dir.path()).unwrap();
        let mut called = false;
        let docs_only = enforce_post_turn_floors(
            &FloorCheck {
                git: Some(&git),
                root: dir.path(),
                base_ref: "HEAD",
                dirty_before: &[],
                before_fp: Some(&fp0),
                after_fp: Some(&fp1),
                read_only: false,
                tracked_test_files: &[],
                base_tracked_snapshot: &[],
                run_changes: &[],
                base_tracked_snapshot_incomplete: false,
            },
            Some(|_: &[String]| {
                called = true;
                Ok(false)
            }),
        );
        assert!(matches!(
            docs_only,
            FloorOutcome::Clean {
                worktree_changed: true,
                ..
            }
        ));
        assert!(
            !called,
            "docs-only change with 0 new tests must not fail base proof"
        );

        // Adding a new test that already passes on base: refused!
        std::fs::write(
            dir.path().join("feature.test.js"),
            "test('always passes', () => { expect(1).toBe(1); });\n",
        )
        .unwrap();
        let fp2 = worktree_fingerprint(Some(&git), dir.path()).unwrap();
        let bad_new_test = enforce_post_turn_floors(
            &FloorCheck {
                git: Some(&git),
                root: dir.path(),
                base_ref: "HEAD",
                dirty_before: &[],
                before_fp: Some(&fp1),
                after_fp: Some(&fp2),
                read_only: false,
                tracked_test_files: &[],
                base_tracked_snapshot: &[],
                run_changes: &[],
                base_tracked_snapshot_incomplete: false,
            },
            Some(|files: &[String]| {
                assert_eq!(files, &["feature.test.js".to_owned()]);
                Ok(false) // passed on base -> violation!
            }),
        );
        assert!(matches!(
            bad_new_test,
            FloorOutcome::NewTestsPassOnBase { .. }
        ));
    }

    #[test]
    fn review_diff_context_returns_none_on_refused_or_unreadable_repo_and_some_on_empty() {
        let dir = tempfile::tempdir().unwrap();
        let git = tamma_git::Git::system().unwrap();
        git.cmd(dir.path()).args(["init", "-q"]).run().unwrap();
        git.cmd(dir.path())
            .args(["config", "user.email", "t@e.com"])
            .run()
            .unwrap();
        git.cmd(dir.path())
            .args(["config", "user.name", "T"])
            .run()
            .unwrap();
        std::fs::write(dir.path().join("README.md"), "hi\n").unwrap();
        git.cmd(dir.path()).args(["add", "."]).run().unwrap();
        git.cmd(dir.path())
            .args(["commit", "-q", "-m", "init"])
            .run()
            .unwrap();

        // Truly empty diff returns Some((vec![], ""))
        let (changed, diff) = review_diff_context(&git, dir.path(), "HEAD").unwrap();
        assert!(changed.is_empty());
        assert!(diff.is_empty());

        // Partial clone (`promisor = true`) is refused by GuardedRead::new -> must return None,
        // never an empty diff.
        git.cmd(dir.path())
            .args(["config", "remote.origin.promisor", "true"])
            .run()
            .unwrap();
        assert!(
            review_diff_context(&git, dir.path(), "HEAD").is_none(),
            "unreadable/refused checkout must return None instead of empty diff"
        );
    }
}
