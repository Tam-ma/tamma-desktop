//! Deterministic guard for pre-existing tracked test files and tracked test helpers.
//!
//! Enforces five invariants across `RED`, `GREEN`, `SESSION`, and `RED_REVIEW`:
//! 1. Tracked tests and tracked test helpers are snapshotted from the working tree when the run
//!    starts (`Facts::base_tracked_snapshot`) so uncommitted user edits are never overwritten or
//!    blamed on the model, and files whose `#[cfg(test)]` module is later deleted stay tracked.
//! 2. Discovery runs from the base revision too and follows imports/re-exports/barrels/fixtures
//!    transitively at `base` so tracked test support outside `tests/` (including helpers
//!    re-exported through `lib/index.js`) is guarded.
//! 3. Judgement is test-level (using clean Rust `syn` inline test spans for `.rs` production
//!    files): new tests appended to a tracked file (or new `#[test]` fns appended to a `.rs`
//!    file) are treated as new tests, while edits to pre-existing tests, shared setup, or
//!    tracked test helpers go through citation + cheap weakening filter + behavioural check.
//! 4. Behavioural check against the BASE implementation: any non-pure-strengthening edit to an
//!    existing tracked test or tracked helper/fixture MUST fail when run against `base` (proving
//!    it asserts a requested behaviour change rather than weakening/bypassing the check). If
//!    running tests on `base` is impossible (no runnable command, base doesn't build), the change
//!    is refused and escalated rather than accepted.
//! 5. Guarded-test diffs are never truncated silently before `red_review`: diffs exceeding
//!    `MAX_DIFF` (48 KiB) are refused before review.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::store::Facts;
use super::trusted;

/// One existing test file or helper file whose pre-existing content differs from the pre-run
/// working-tree baseline (or `base` commit if not in the pre-run snapshot).
#[derive(Debug, Clone)]
pub(crate) struct TrackedFileChange {
    pub path: String,
    pub base_text: String,
    pub now_text: Option<String>,
    pub removed_tests: Vec<String>,
    /// `(test_name, base_block, now_block)` for each pre-existing test whose body changed.
    pub changed_tests: Vec<(String, String, String)>,
    pub shared_changed: bool,
    pub base_shared: String,
    pub now_shared: String,
    pub is_helper_or_unparsed: bool,
}

impl TrackedFileChange {
    pub(crate) fn is_existing_modified(&self) -> bool {
        self.now_text.is_none()
            || !self.removed_tests.is_empty()
            || !self.changed_tests.is_empty()
            || self.shared_changed
    }

    pub(crate) fn summary(&self) -> String {
        if self.now_text.is_none() {
            return format!("`{}` (deleted)", self.path);
        }
        let mut parts = Vec::new();
        if !self.removed_tests.is_empty() {
            parts.push(format!("removed: {}", self.removed_tests.join(", ")));
        }
        if !self.changed_tests.is_empty() {
            let names: Vec<&str> = self
                .changed_tests
                .iter()
                .map(|(n, _, _)| n.as_str())
                .collect();
            parts.push(format!("edited test(s): {}", names.join(", ")));
        }
        if self.shared_changed {
            if self.is_helper_or_unparsed {
                parts.push("tracked test helper modified".into());
            } else {
                parts.push("shared test setup/helpers modified".into());
            }
        }
        if parts.is_empty() {
            format!("`{}`", self.path)
        } else {
            format!("`{}` ({})", self.path, parts.join("; "))
        }
    }
}

/// One altered pre-existing test that must fail when verified against the `base` implementation.
#[derive(Debug, Clone)]
pub(crate) struct AlteredTestTarget {
    pub path: String,
    pub name: String,
    pub base_block: String,
    pub now_block: String,
    /// True when verifying this test in isolation is required (e.g. multiple tests changed,
    /// another file has a same-name test, or new tests were added to `path`).
    pub needs_isolated_overlay: bool,
}

/// One original assertion from a pre-existing tracked test that was removed or modified
/// relative to the pre-run baseline. Every entry MUST be explicitly addressed item by item in
/// `red_review` with its requirement/AC citation and approval, or the edit is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedAssertion {
    /// Deterministic identifier (`A1`, `A2`, ...).
    pub id: String,
    /// Relative path of the tracked test file.
    pub file: String,
    /// Name of the pre-existing test function/block.
    pub test: String,
    /// Original baseline assertion statement.
    pub original: String,
    /// `"modified"` or `"removed"`.
    pub kind: String,
    /// Updated assertion statement when modified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

/// One structured item-by-item decision returned by `red_review` in `assertion_decisions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionDecision {
    pub id: String,
    pub approved: bool,
    pub requirement: String,
    pub reason: String,
}

/// Failure modes from [`validate_tracked_test_changes`]:
/// - `Refused`: deterministic guard refusal (missing/unrelated citation, weakening, removal);
///   restores guarded files and sends GREEN/RED back for revision.
/// - `Unavailable`: baseline git data could not be read (e.g. `git cat-file --batch` failed or
///   baseline blobs are missing); refuses the change and escalates rather than skipping checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrackedGuardError {
    /// `note`'s first line says what was refused and why, naming files and tests only; the lines
    /// after it tell the agent how to recover (and may quote changed lines). `change` is the
    /// refused change's key ([`tracked_change_key`]): it is restored, and the same change offered
    /// again goes to review rather than being restored a second time.
    Refused {
        note: String,
        change: String,
    },
    Unavailable(String),
}

/// What a refusal says to a person: its first line, which names files and tests only and never
/// quotes their contents.
pub(crate) fn refusal_summary(refusal: &str) -> String {
    const MAX: usize = 600;
    let line = refusal.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_owned(),
    }
}

/// Result of passing the cheap filter + per-test citation gate for tracked test/helper edits.
#[derive(Debug, Clone, Default)]
pub(crate) struct ValidatedTrackedEdits {
    pub changed_files: Vec<String>,
    /// Pre-existing tests that were altered (not pure additive strengthening) and MUST fail
    /// when run against the `base` implementation.
    pub altered_tests_needing_base_fail: Vec<AlteredTestTarget>,
    /// True when a tracked helper, fixture, or shared test setup was altered (not pure additive
    /// strengthening) so running tests against `base` MUST fail at least one test.
    pub helper_or_shared_needs_base_fail: bool,
    /// Every original assertion in a pre-existing test that was modified or removed relative to
    /// baseline; each must be approved item by item in `red_review` with its AC.
    pub changed_assertions: Vec<ChangedAssertion>,
    /// This very change was refused and restored as often as the flow allows (its key is in
    /// `Facts::refused_tracked_edits`), and its reason cites a criterion and names each changed
    /// test: `red_review` judges it with the narrow rule of [`validate_assertion_decisions`],
    /// and a review that refuses it goes to the person.
    pub repeated: Option<RepeatedChange>,
}

/// A change to existing tracked tests Tamma's check refused and restored as often as the flow
/// allows, offered again with a reason that cites a criterion the requirements have, by its id,
/// and names each changed test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatedChange {
    /// The reason it came back with.
    pub reason: String,
    /// The criteria the reason cites, by id (`AC5, AC7`): never empty.
    pub criteria: String,
}

impl ValidatedTrackedEdits {
    pub(crate) fn needs_base_verification(&self) -> bool {
        !self.altered_tests_needing_base_fail.is_empty() || self.helper_or_shared_needs_base_fail
    }
}

#[derive(Debug, Clone, Default)]
struct FilePartition {
    shared: Vec<String>,
    tests: Vec<(String, String)>,
}

/// Sentinel prefix stored in `Facts::base_tracked_snapshot` for symlinks so symlinks are
/// preserved as symlinks rather than aborting the snapshot or being overwritten as regular files.
pub(crate) const SYMLINK_SNAPSHOT_PREFIX: &str = "__tamma_symlink__:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaselineEntry {
    File(Vec<u8>),
    Symlink(String),
    Missing,
    Unknown,
}

/// Reads all paths in git at `base` with their tree mode (`"120000"` = symlink, `"100644"` /
/// `"100755"` = regular file) and blob OID in a SINGLE `git ls-tree` call. Fails closed on error.
pub(crate) fn ls_tree_base_entries(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
) -> std::result::Result<BTreeMap<String, (String, String)>, String> {
    let out = git
        .cmd(root)
        .args(["ls-tree", "-r", "-z", base])
        .run()
        .map_err(|e| format!("git ls-tree failed for `{base}`: {e}"))?;
    if out.code != Some(0) {
        return Err(format!(
            "git ls-tree failed for `{base}` with exit code {:?}: {}",
            out.code,
            out.stderr.trim()
        ));
    }
    let mut map = BTreeMap::new();
    for entry in out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let Ok(meta) = std::str::from_utf8(&entry[..tab]) else {
            continue;
        };
        let Ok(path) = std::str::from_utf8(&entry[tab + 1..]) else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(oid)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if kind == "blob" {
            map.insert(path.to_owned(), (mode.to_owned(), oid.to_owned()));
        }
    }
    Ok(map)
}

/// Reads many git blobs in a SINGLE `git cat-file --batch` subprocess.
/// Fails closed if `git cat-file --batch` errors, exits non-zero, returns truncated/malformed
/// output, or reports any requested baseline blob as missing/ambiguous.
pub(crate) fn git_batch_read_blobs(
    git: &tamma_git::Git,
    root: &Path,
    specs: &[(String, String)],
) -> std::result::Result<BTreeMap<String, Vec<u8>>, String> {
    if specs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut input = Vec::with_capacity(specs.len() * 48);
    for (_, spec) in specs {
        input.extend_from_slice(spec.as_bytes());
        input.push(b'\n');
    }
    let out = git
        .cmd(root)
        .args(["cat-file", "--batch"])
        .stdin(input)
        .run()
        .map_err(|e| format!("git cat-file --batch failed to run: {e}"))?;
    if out.code != Some(0) {
        return Err(format!(
            "git cat-file --batch failed with exit code {:?}: {}",
            out.code,
            out.stderr.trim()
        ));
    }
    let buf = &out.stdout;
    let mut pos = 0usize;
    let mut results = BTreeMap::new();
    for (key, spec) in specs {
        let Some(nl_rel) = buf[pos..].iter().position(|&b| b == b'\n') else {
            return Err(format!(
                "git cat-file --batch output ended prematurely before baseline blob `{key}` ({spec})"
            ));
        };
        let header = std::str::from_utf8(&buf[pos..pos + nl_rel]).unwrap_or("");
        pos += nl_rel + 1;
        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            return Err(format!(
                "baseline blob `{key}` ({spec}) is missing or ambiguous in git ({header})"
            ));
        }
        let mut parts = header.split_whitespace();
        let (_oid, kind, size_str) = match (parts.next(), parts.next(), parts.next()) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => {
                return Err(format!(
                    "git cat-file --batch returned malformed header `{header}` for `{key}`"
                ));
            }
        };
        let size = size_str.parse::<usize>().map_err(|_| {
            format!("git cat-file --batch returned invalid size `{size_str}` for `{key}`")
        })?;
        if pos + size > buf.len() {
            return Err(format!(
                "git cat-file --batch output was truncated while reading `{key}`"
            ));
        }
        if kind != "blob" {
            return Err(format!(
                "expected git blob for `{key}` ({spec}), got `{kind}`"
            ));
        }
        results.insert(key.clone(), buf[pos..pos + size].to_vec());
        pos += size;
        if pos < buf.len() && buf[pos] == b'\n' {
            pos += 1;
        }
    }
    Ok(results)
}

pub(crate) fn git_show_bytes(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
    path: &str,
) -> Option<Vec<u8>> {
    git.cmd(root)
        .args(["show", &format!("{base}:{path}")])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))
        .map(|o| o.stdout)
}

fn git_cat_blob(git: &tamma_git::Git, root: &Path, oid: &str) -> Option<Vec<u8>> {
    git.cmd(root)
        .args(["cat-file", "blob", oid])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))
        .map(|o| o.stdout)
}

/// Snapshots working-tree paths at run start without letting a symlink abort the whole snapshot:
/// regular files are stored as git blob OIDs, symlinks are recorded with [`SYMLINK_SNAPSHOT_PREFIX`]
/// and their link target (never followed), and missing files as `None`. Returns `(snapshot, incomplete)`
/// where `incomplete` is `true` only if a regular file failed to snapshot.
pub(crate) fn snapshot_baseline_files(
    git: &tamma_git::Git,
    root: &Path,
    paths: &[String],
) -> (Vec<(String, Option<String>)>, bool) {
    let mut out = Vec::with_capacity(paths.len());
    let mut incomplete = false;
    for path in paths {
        let Some(full) = trusted::contained_file(root, path) else {
            incomplete = true;
            continue;
        };
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(&full) {
                Ok(target) => {
                    out.push((
                        path.clone(),
                        Some(format!(
                            "{SYMLINK_SNAPSHOT_PREFIX}{}",
                            target.to_string_lossy()
                        )),
                    ));
                }
                Err(_) => {
                    incomplete = true;
                }
            },
            Ok(meta) if meta.is_file() => {
                match git
                    .cmd(root)
                    .args(["hash-object", "-w", "--no-filters", "--", path])
                    .run()
                    .ok()
                    .filter(|o| o.code == Some(0))
                {
                    Some(o) => {
                        let oid = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                        if oid.is_empty() {
                            incomplete = true;
                        } else {
                            out.push((path.clone(), Some(oid)));
                        }
                    }
                    None => {
                        incomplete = true;
                    }
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                out.push((path.clone(), None));
            }
            Err(_) => {
                incomplete = true;
            }
        }
    }
    (out, incomplete)
}

/// Reads the baseline entry for `path`, preferring the pre-run working-tree snapshot (`snapshot`)
/// and respecting `snapshot_incomplete`.
pub(crate) fn baseline_entry_for(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
    snapshot: &[(String, Option<String>)],
    snapshot_incomplete: bool,
    base_tree: Option<&BTreeMap<String, (String, String)>>,
    path: &str,
) -> BaselineEntry {
    if let Some((_, val_opt)) = snapshot.iter().find(|(p, _)| p == path) {
        return match val_opt.as_deref() {
            None => BaselineEntry::Missing,
            Some(s) if s.starts_with(SYMLINK_SNAPSHOT_PREFIX) => {
                BaselineEntry::Symlink(s[SYMLINK_SNAPSHOT_PREFIX.len()..].to_owned())
            }
            Some(oid) => match git_cat_blob(git, root, oid) {
                Some(bytes) => BaselineEntry::File(bytes),
                None => BaselineEntry::Unknown,
            },
        };
    }
    if snapshot_incomplete {
        return BaselineEntry::Unknown;
    }
    let is_base_symlink = base_tree
        .and_then(|t| t.get(path))
        .is_some_and(|(mode, _)| mode == "120000");
    if is_base_symlink {
        return match git_show_bytes(git, root, base, path) {
            Some(bytes) => BaselineEntry::Symlink(String::from_utf8_lossy(&bytes).into_owned()),
            None => BaselineEntry::Unknown,
        };
    }
    match git_show_bytes(git, root, base, path) {
        Some(bytes) => BaselineEntry::File(bytes),
        None => BaselineEntry::Missing,
    }
}

/// Restores `paths` to their pre-run working-tree snapshot (falling back to `base` only when
/// `snapshot_incomplete == false`). Preserves file types (symlinks stay symlinks), never restores
/// from an incomplete snapshot, and records `ACT.FILES.CHANGED`.
pub(crate) fn restore_paths_from_baseline(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    snapshot: &[(String, Option<String>)],
    snapshot_incomplete: bool,
    paths: &[String],
) -> Vec<String> {
    if snapshot_incomplete {
        tracing::warn!(
            "refusing to restore tracked paths from an incomplete pre-run baseline snapshot"
        );
        return Vec::new();
    }
    let Some(git) = git else {
        return Vec::new();
    };
    let base_tree = ls_tree_base_entries(git, root, base).unwrap_or_default();
    let mut restored = Vec::new();
    for path in paths {
        let entry = baseline_entry_for(
            git,
            root,
            base,
            snapshot,
            snapshot_incomplete,
            Some(&base_tree),
            path,
        );
        let Some(target) = trusted::contained_file(root, path) else {
            continue;
        };
        match entry {
            BaselineEntry::Unknown => continue,
            BaselineEntry::Missing => {
                if std::fs::symlink_metadata(&target).is_ok()
                    && std::fs::remove_file(&target).is_ok()
                {
                    restored.push(path.clone());
                }
            }
            BaselineEntry::Symlink(link_target) => {
                if trusted::is_symlink(&target)
                    && std::fs::read_link(&target)
                        .ok()
                        .is_some_and(|cur| cur.to_string_lossy() == link_target)
                {
                    continue;
                }
                if std::fs::symlink_metadata(&target).is_ok() {
                    let _ = std::fs::remove_file(&target);
                }
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let Some(target) = trusted::contained_file(root, path) else {
                    continue;
                };
                #[cfg(unix)]
                let ok = std::os::unix::fs::symlink(&link_target, &target).is_ok();
                #[cfg(not(unix))]
                let ok = std::os::windows::fs::symlink_file(&link_target, &target).is_ok();
                if ok {
                    restored.push(path.clone());
                }
            }
            BaselineEntry::File(bytes) => {
                if trusted::is_symlink(&target) {
                    let _ = std::fs::remove_file(&target);
                }
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let Some(target) = trusted::contained_file(root, path) else {
                    continue;
                };
                if !trusted::is_symlink(&target) && std::fs::write(&target, &bytes).is_ok() {
                    restored.push(path.clone());
                }
            }
        }
    }
    if !restored.is_empty() {
        let mut body = serde_json::Map::new();
        let files: Vec<serde_json::Value> = restored
            .iter()
            .map(|p| serde_json::json!({"path": p, "kind": "modified"}))
            .collect();
        body.insert("files".into(), serde_json::Value::Array(files));
        body.insert("count".into(), serde_json::json!(restored.len()));
        body.insert("more".into(), serde_json::json!(0));
        body.insert("truncated".into(), serde_json::json!(false));
        tamma_core::act_own::record(tamma_core::act_own::OwnAct {
            event_type: tamma_core::act_events::FILES_CHANGED,
            action_id: "fs.write",
            key: format!("tracked_guard_restore:{}", root.display()),
            body,
            fold: true,
        });
    }
    restored
}

/// Discovers ALL pre-existing tracked test files (from BOTH `base` revision and the pre-run
/// snapshot/working tree) plus ALL base-tracked test-support files (helpers, fixtures, and
/// intermediate barrel/re-export modules) reachable from tests at `base`, using batched
/// `git cat-file --batch` reads instead of per-file `git show` calls.
///
/// Ordinary production source files (including root-level files such as `ics.js`) are NEVER
/// classified as guarded helpers unless they are test support.
///
/// Returns `(tracked_test_and_helper_files, expanded_guarded_files)`.
pub(crate) fn base_tracked_test_and_helper_files(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    guarded: &[String],
    pre_run_snapshot: &[(String, Option<String>)],
) -> std::result::Result<(Vec<String>, Vec<String>), String> {
    let Some(git) = git else {
        return Err("git is unavailable to inspect baseline tracked tests".into());
    };
    let base_tree = ls_tree_base_entries(git, root, base)?;
    if base_tree.is_empty() {
        return Ok((Vec::new(), guarded.to_vec()));
    }
    let in_base: BTreeSet<String> = base_tree.keys().cloned().collect();
    let snap_map: BTreeMap<&str, Option<&str>> = pre_run_snapshot
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_deref()))
        .collect();

    let batch_load = |paths: &[String],
                      cache: &mut BTreeMap<String, String>|
     -> std::result::Result<(), String> {
        let mut specs = Vec::new();
        for path in paths {
            if cache.contains_key(path) {
                continue;
            }
            if let Some(snap_val) = snap_map.get(path.as_str()) {
                match snap_val {
                    Some(oid) if !oid.starts_with(SYMLINK_SNAPSHOT_PREFIX) => {
                        specs.push((path.clone(), (*oid).to_owned()));
                    }
                    _ => {}
                }
                continue;
            }
            if let Some((mode, oid)) = base_tree.get(path) {
                if mode != "120000" {
                    specs.push((path.clone(), oid.clone()));
                }
            }
        }
        if !specs.is_empty() {
            for (path, bytes) in git_batch_read_blobs(git, root, &specs)? {
                cache.insert(path, String::from_utf8_lossy(&bytes).into_owned());
            }
        }
        Ok(())
    };

    // 1. Discover every base-tracked test file from `base` (including `.rs` inline-test files) so
    //    deleting the only `#[cfg(test)]` module from a production `.rs` file never drops it.
    let mut base_tests: BTreeSet<String> = BTreeSet::new();
    let mut inline_candidates: Vec<String> = Vec::new();
    for path in &in_base {
        if trusted::is_test_path(path) {
            base_tests.insert(path.clone());
            continue;
        }
        if Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "rs")
        {
            inline_candidates.push(path.clone());
        }
    }

    let mut base_text_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut first_batch: Vec<String> = base_tests.iter().cloned().collect();
    first_batch.extend(inline_candidates.iter().cloned());
    batch_load(&first_batch, &mut base_text_cache)?;

    for path in &inline_candidates {
        if let Some(text) = base_text_cache.get(path) {
            if trusted::holds_tests_bytes(path, text.as_bytes()) {
                base_tests.insert(path.clone());
            }
        }
    }

    let mut tracked: BTreeSet<String> = base_tests.clone();
    for (p, _) in pre_run_snapshot {
        if in_base.contains(p) && (base_tests.contains(p) || trusted::is_test_path(p)) {
            tracked.insert(p.clone());
        }
    }
    for p in guarded {
        if in_base.contains(p) {
            tracked.insert(p.clone());
        }
    }
    let mut expanded: BTreeSet<String> = guarded.iter().cloned().collect();
    expanded.extend(tracked.iter().cloned());

    // 2. Transitive import/re-export reachability from EVERY test file at `base` (depth <= 16),
    //    never stopping at intermediate modules like `lib/index.js`, reading each BFS level in a
    //    single batched `git cat-file --batch` call.
    let mut test_seeds: BTreeSet<String> = base_tests.clone();
    test_seeds.extend(guarded.iter().cloned());

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut frontier: Vec<String> = test_seeds.into_iter().collect();
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut test_reachable: BTreeSet<String> = BTreeSet::new();

    for _depth in 0..16 {
        if frontier.is_empty() {
            break;
        }
        let mut to_visit = Vec::new();
        for p in frontier.drain(..) {
            if visited.insert(p.clone()) {
                to_visit.push(p);
            }
        }
        if to_visit.is_empty() {
            break;
        }
        let base_batch: Vec<String> = to_visit
            .iter()
            .filter(|p| in_base.contains(*p))
            .cloned()
            .collect();
        batch_load(&base_batch, &mut base_text_cache)?;

        let mut next_frontier = Vec::new();
        for path in to_visit {
            let text = if in_base.contains(&path) {
                base_text_cache.get(&path).cloned()
            } else {
                trusted::contained_file(root, &path)
                    .filter(|full| !trusted::is_symlink(full))
                    .and_then(|full| std::fs::read_to_string(&full).ok())
            };
            let Some(text) = text else {
                continue;
            };
            let mut deps = Vec::new();
            for spec in extract_local_imports(&text) {
                for candidate in resolve_import_candidates(&path, &spec, &in_base) {
                    if candidate == path {
                        continue;
                    }
                    deps.push(candidate.clone());
                    test_reachable.insert(candidate.clone());
                    if !visited.contains(&candidate) {
                        next_frontier.push(candidate);
                    }
                }
            }
            edges.insert(path, deps);
        }
        frontier = next_frontier;
    }

    let reachable_vec: Vec<String> = test_reachable.iter().cloned().collect();
    batch_load(&reachable_vec, &mut base_text_cache)?;

    // 3. Mark guarded test-support files among `test_reachable \ base_tests`:
    //    (a) explicit test-helper / assertion-framework / non-config data-fixture, OR
    //    (b) transitively imports/re-exports a guarded test helper (e.g. `lib/index.js` barrel).
    //    Ordinary non-test production source files (including root-level `ics.js`) are NOT marked.
    let mut guarded_helpers: BTreeSet<String> = BTreeSet::new();
    for path in &test_reachable {
        if base_tests.contains(path) {
            continue;
        }
        let text = base_text_cache.get(path).map_or("", String::as_str);
        if is_tracked_test_helper(path, text) {
            guarded_helpers.insert(path.clone());
        }
    }
    loop {
        let mut added_any = false;
        for path in &test_reachable {
            if base_tests.contains(path) || guarded_helpers.contains(path) {
                continue;
            }
            if edges
                .get(path)
                .is_some_and(|deps| deps.iter().any(|d| guarded_helpers.contains(d)))
            {
                guarded_helpers.insert(path.clone());
                added_any = true;
            }
        }
        if !added_any {
            break;
        }
    }

    tracked.extend(guarded_helpers.iter().cloned());
    expanded.extend(guarded_helpers);
    Ok((
        tracked.into_iter().collect(),
        expanded.into_iter().collect(),
    ))
}

fn is_tracked_test_helper(path: &str, base_content: &str) -> bool {
    const HELPER_COMPONENTS: &[&str] = &[
        "support",
        "helper",
        "helpers",
        "test_helper",
        "test-helper",
        "test_helpers",
        "test-helpers",
        "test_util",
        "test-util",
        "test_utils",
        "test-utils",
        "testutils",
        "fixture",
        "fixtures",
        "__fixtures__",
        "__mocks__",
        "__helpers__",
        "testdata",
        "testing",
        "mock",
        "mocks",
        "fake",
        "fakes",
        "stub",
        "stubs",
        "harness",
        "matcher",
        "matchers",
        "spec_helper",
        "conftest",
    ];
    const CONFIG_FILES: &[&str] = &[
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "jsconfig.json",
        "composer.json",
        "cargo.toml",
        "pyproject.toml",
        "deno.json",
        "deno.jsonc",
        "bunfig.toml",
    ];
    let components: Vec<String> = path
        .split('/')
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            lower
                .rsplit_once('.')
                .map_or(lower.clone(), |(stem, _)| stem.to_owned())
        })
        .collect();
    if components
        .iter()
        .any(|c| HELPER_COMPONENTS.contains(&c.as_str()))
    {
        return true;
    }

    // Non-config static data fixtures loaded directly by tests (e.g. `data/sample.json`, `.ics`,
    // `.yaml`, `.xml`, `.csv`, `.snap`) are test support.
    let file_name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if !CONFIG_FILES.contains(&file_name.as_str()) {
        if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "json" | "yaml" | "yml" | "xml" | "csv" | "ics" | "sql" | "snap"
            ) {
                return true;
            }
        }
    }

    let lower = base_content.to_ascii_lowercase();
    let imports_test_framework = [
        "node:assert",
        "node:test",
        "require('assert')",
        "require(\"assert\")",
        "require('node:assert",
        "require(\"node:assert",
        "from 'assert'",
        "from \"assert\"",
        "from 'node:assert",
        "from \"node:assert",
        "from 'vitest'",
        "from \"vitest\"",
        "from 'chai'",
        "from \"chai\"",
        "from '@jest/",
        "from \"@jest/",
        "import pytest",
        "import unittest",
        "from unittest",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if imports_test_framework {
        return true;
    }

    count_assertions(base_content) > 0
}

fn extract_local_imports(text: &str) -> Vec<String> {
    let mut specs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        // JS/TS: require('...'), import/export ... from '...', import '...', import('...'),
        // fs.readFileSync('...'), path.join(__dirname, '...'), Ruby require_relative, Rust include!
        for marker in [
            "require(",
            "require_relative ",
            "require_relative(",
            " from ",
            "import ",
            "import(",
            "include!(",
            "readFileSync(",
            "readFile(",
            "__dirname,",
            "new URL(",
        ] {
            let mut search = trimmed;
            while let Some(idx) = search.find(marker) {
                let after = search[idx + marker.len()..].trim_start();
                if let Some(q) = after.chars().next().filter(|&c| c == '\'' || c == '"') {
                    let rest = &after[q.len_utf8()..];
                    if let Some(end) = rest.find(q) {
                        let raw = &rest[..end];
                        if !raw.is_empty() {
                            specs.push(raw.to_owned());
                        }
                    }
                }
                search = &search[idx + marker.len()..];
            }
        }
        // Python: `from support.compare import ...` or `from .compare import ...`
        if let Some(rest) = trimmed.strip_prefix("from ") {
            if let Some((module, _)) = rest.split_once(" import ") {
                let module = module.trim();
                if !module.is_empty() && !module.contains(' ') {
                    specs.push(format!("py:{module}"));
                }
            }
        }
    }
    specs
}

fn normalize_rel_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn resolve_import_candidates(
    importer: &str,
    spec: &str,
    in_base: &BTreeSet<String>,
) -> Vec<String> {
    const EXTS: &[&str] = &[
        "",
        ".js",
        ".mjs",
        ".cjs",
        ".ts",
        ".mts",
        ".cts",
        ".jsx",
        ".tsx",
        ".json",
        ".py",
        ".rb",
        ".rs",
        ".go",
        "/index.js",
        "/index.mjs",
        "/index.cjs",
        "/index.ts",
    ];
    let dir = importer.rsplit_once('/').map_or("", |(d, _)| d);
    let mut base_targets = Vec::new();
    if let Some(py_mod) = spec.strip_prefix("py:") {
        let leading_dots = py_mod.chars().take_while(|&c| c == '.').count();
        let tail = py_mod[leading_dots..].replace('.', "/");
        if leading_dots > 0 {
            let mut rel = String::new();
            for _ in 1..leading_dots {
                rel.push_str("../");
            }
            rel.push_str(&tail);
            if let Some(norm) = normalize_rel_path(dir, &rel) {
                base_targets.push(norm);
            }
        } else if !tail.is_empty() {
            base_targets.push(tail);
        }
    } else if spec.starts_with("./") || spec.starts_with("../") {
        if let Some(norm) = normalize_rel_path(dir, spec) {
            base_targets.push(norm);
        }
    } else if !spec.starts_with('/') && !spec.contains(':') {
        if let Some(norm) = normalize_rel_path(dir, spec) {
            base_targets.push(norm);
        }
        if !base_targets.iter().any(|t| t == spec) {
            base_targets.push(spec.to_owned());
        }
    }

    let mut resolved = Vec::new();
    for target in base_targets {
        for ext in EXTS {
            let cand = format!("{target}{ext}");
            if in_base.contains(&cand) {
                if !resolved.contains(&cand) {
                    resolved.push(cand);
                }
                break;
            }
        }
        let init_py = format!("{target}/__init__.py");
        if in_base.contains(&init_py) && !resolved.contains(&init_py) {
            resolved.push(init_py);
        }
    }
    resolved
}

/// Builds a unified diff covering EVERY guarded test file (pre-existing tracked files FIRST,
/// then newly written untracked red test files) so `red_review` sees the complete change.
pub(crate) fn guarded_test_diff(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
    files: &[String],
    tracked_first: &[String],
) -> String {
    let mut ordered: Vec<&str> = Vec::with_capacity(files.len());
    let tracked_set: BTreeSet<&str> = tracked_first.iter().map(String::as_str).collect();
    for p in files {
        if tracked_set.contains(p.as_str()) {
            ordered.push(p.as_str());
        }
    }
    for p in files {
        if !tracked_set.contains(p.as_str()) {
            ordered.push(p.as_str());
        }
    }

    let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", base, "--"];
    args.extend(ordered.iter().copied());
    let mut out = git
        .cmd(root)
        .args(args)
        .run()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    for path in ordered {
        let tracked = git
            .cmd(root)
            .args(["ls-files", "--error-unmatch", "--", path])
            .run()
            .is_ok_and(|o| o.code == Some(0));
        if tracked {
            continue;
        }
        let Some(full) = trusted::contained_file(root, path) else {
            continue;
        };
        if trusted::is_symlink(&full) {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&full) else {
            continue;
        };
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let lines: Vec<&str> = body.lines().collect();
        out.push_str(&format!(
            "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
            lines.len()
        ));
        for line in lines {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub(crate) fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.starts_with("//")
        || (trimmed.starts_with('#') && !trimmed.starts_with("#["))
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
}

fn compact_code_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_whitespace() {
            continue;
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn normalize_ws_lower(s: &str) -> String {
    s.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Counts net brace delta (`{` minus `}`) and whether any `{` was seen on `line`, skipping
/// quoted string literals and `//` line comments.
fn scan_braces(line: &str) -> (i32, bool) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut delta = 0i32;
    let mut saw_open = false;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            i += 1;
            continue;
        }
        if ch == '{' {
            delta += 1;
            saw_open = true;
        } else if ch == '}' {
            delta -= 1;
        }
        i += 1;
    }
    (delta, saw_open)
}

fn leading_indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn is_test_attribute_line(trimmed: &str) -> bool {
    trimmed.starts_with("#[") || trimmed.starts_with("@pytest") || trimmed.starts_with("@unittest")
}

/// Partitions a test file into shared (non-test) lines and named test blocks.
fn partition_test_file(text: &str) -> FilePartition {
    let lines: Vec<&str> = text.lines().collect();
    let mut shared: Vec<String> = Vec::new();
    let mut tests: Vec<(String, String)> = Vec::new();
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let decl_name = if !is_comment_line(trimmed) {
            trusted::declared_tests(line).names.into_iter().next()
        } else {
            None
        };
        let Some(raw_name) = decl_name else {
            if !trimmed.is_empty() {
                shared.push(trimmed.to_owned());
            }
            i += 1;
            continue;
        };

        let mut block_lines: Vec<&str> = Vec::new();
        let mut attr_lines: Vec<String> = Vec::new();
        while shared
            .last()
            .is_some_and(|l| is_test_attribute_line(l.as_str()))
        {
            if let Some(a) = shared.pop() {
                attr_lines.push(a);
            }
        }
        attr_lines.reverse();

        let header_indent = leading_indent(line);
        let (mut depth, mut opened) = scan_braces(line);
        block_lines.push(line);

        let is_python_def = trimmed.starts_with("def ") && trimmed.ends_with(':');
        let is_ruby_do = !opened && (trimmed.ends_with(" do") || trimmed.contains(" do |"));

        i += 1;
        if opened {
            while depth > 0 && i < lines.len() {
                let l = lines[i];
                let (d, _) = scan_braces(l);
                depth += d;
                block_lines.push(l);
                i += 1;
            }
        } else if is_python_def {
            while i < lines.len() {
                let l = lines[i];
                let t = l.trim();
                if t.is_empty() {
                    block_lines.push(l);
                    i += 1;
                    continue;
                }
                if leading_indent(l) <= header_indent && !t.starts_with('#') {
                    break;
                }
                block_lines.push(l);
                i += 1;
            }
        } else if is_ruby_do {
            while i < lines.len() {
                let l = lines[i];
                let t = l.trim();
                block_lines.push(l);
                i += 1;
                if t == "end" && leading_indent(l) <= header_indent {
                    break;
                }
            }
        } else if !trimmed.ends_with(';') && !trimmed.ends_with(");") {
            let mut look = i;
            let mut found_brace = false;
            while look < lines.len() && look < i + 5 {
                let (d, saw) = scan_braces(lines[look]);
                if saw {
                    found_brace = true;
                    depth += d;
                    opened = true;
                    break;
                }
                if !lines[look].trim().is_empty()
                    && !trusted::declared_tests(lines[look]).names.is_empty()
                {
                    break;
                }
                look += 1;
            }
            if found_brace && opened {
                for l in &lines[i..=look] {
                    block_lines.push(l);
                }
                i = look + 1;
                while depth > 0 && i < lines.len() {
                    let l = lines[i];
                    let (d, _) = scan_braces(l);
                    depth += d;
                    block_lines.push(l);
                    i += 1;
                }
            }
        }

        let count = name_counts.entry(raw_name.clone()).or_insert(0);
        *count += 1;
        let unique_name = if *count == 1 {
            raw_name
        } else {
            format!("{raw_name}#{}", *count)
        };
        let mut full = String::new();
        for a in attr_lines {
            full.push_str(&a);
            full.push('\n');
        }
        full.push_str(&block_lines.join("\n"));
        tests.push((unique_name, full));
    }

    FilePartition { shared, tests }
}

fn normalize_block(block: &str) -> String {
    block
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// Strictly validates a single-statement pure import line — rejects any multi-statement line
/// such as `import path from 'node:path'; assert.equal = () => {};`.
fn is_pure_import_line(line: &str) -> bool {
    let t = line.trim();
    // Strip trailing `// ...` comment outside quotes before checking for extra statements.
    let mut code = t;
    let mut quote: Option<char> = None;
    let bytes = t.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if let Some(q) = quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            i += 1;
            continue;
        }
        if ch == '/' && bytes.get(i + 1) == Some(&b'/') {
            code = t[..i].trim_end();
            break;
        }
        if ch == ';' {
            // Only a single trailing `;` at the very end of the line is allowed.
            let after = t[i + 1..].trim();
            if !after.is_empty() && !after.starts_with("//") {
                return false;
            }
            code = t[..i].trim_end();
            break;
        }
        i += 1;
    }

    if code.starts_with("import ")
        || code.starts_with("use ")
        || code.starts_with("require_relative ")
    {
        return !code.contains('=');
    }
    if code.starts_with("from ") && code.contains(" import ") {
        return !code.contains('=');
    }
    if code.starts_with("const ") || code.starts_with("let ") || code.starts_with("var ") {
        if let Some((_, rhs)) = code.split_once('=') {
            let rhs = rhs.trim();
            return rhs.starts_with("require(")
                && rhs.ends_with(')')
                && rhs.matches("require(").count() == 1
                && !rhs.contains('=');
        }
    }
    false
}

fn import_bound_idents(line: &str) -> Vec<String> {
    let t = line.trim();
    let head = if let Some(rest) = t.strip_prefix("const ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("let ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("var ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("import ") {
        rest.split(" from ").next().unwrap_or("")
    } else if let Some((_, after)) = t.split_once(" import ") {
        after
    } else {
        ""
    };
    head.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
        .filter(|s| !s.is_empty() && !matches!(*s, "as" | "type" | "default"))
        .map(str::to_owned)
        .collect()
}

/// True when `now_line` is a purely additive expansion of `base_line` importing from the EXACT
/// same module/path, preserving every pre-existing binding and alias unchanged, and introducing
/// only new local identifiers that never appear in `existing_corpus` (`base_shared` + every
/// pre-existing test body). A module swap, removed/renamed binding, wildcard import, or shadowed
/// identifier always returns `false` (treated as a real edit).
fn is_pure_additive_import_expansion(
    base_line: &str,
    now_line: &str,
    existing_corpus: &str,
) -> bool {
    if !is_pure_import_line(base_line) || !is_pure_import_line(now_line) {
        return false;
    }
    let strip_semi = |s: &str, strip_hash_comment: bool| -> String {
        let mut cut = s.len();
        let bytes = s.as_bytes();
        let mut quote: Option<u8> = None;
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if matches!(b, b'\'' | b'"' | b'`') {
                quote = Some(b);
                i += 1;
                continue;
            }
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                cut = i;
                break;
            }
            if strip_hash_comment && b == b'#' {
                cut = i;
                break;
            }
            i += 1;
        }
        s[..cut].trim().trim_end_matches(';').trim().to_owned()
    };
    let is_py_from =
        base_line.trim_start().starts_with("from ") && now_line.trim_start().starts_with("from ");
    let b = strip_semi(base_line, is_py_from);
    let n = strip_semi(now_line, is_py_from);

    let unquote_module = |s: &str| -> Option<String> {
        let s = s.trim();
        let bytes = s.as_bytes();
        if bytes.len() >= 2
            && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
                || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
        {
            Some(s[1..s.len() - 1].to_owned())
        } else {
            None
        }
    };

    let is_valid_ident = |w: &str| -> bool {
        !w.is_empty()
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            && w.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
    };

    let parse_specifier_list = |inner: &str,
                                allow_colon_alias: bool|
     -> Option<Vec<(String, String)>> {
        let mut out = Vec::new();
        for item in inner.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if item.contains('*') || item.contains('{') || item.contains('}') || item.contains('#')
            {
                return None;
            }
            if allow_colon_alias && item.contains(':') {
                let (orig, alias) = item.split_once(':')?;
                let orig = orig.trim();
                let alias = alias.trim();
                if !is_valid_ident(orig) || !is_valid_ident(alias) {
                    return None;
                }
                out.push((format!("{orig}: {alias}"), alias.to_owned()));
                continue;
            }
            let parts: Vec<&str> = item.split_whitespace().collect();
            match parts.as_slice() {
                [ident] if is_valid_ident(ident) => {
                    out.push(((*ident).to_owned(), (*ident).to_owned()));
                }
                [orig, "as", alias] if is_valid_ident(orig) && is_valid_ident(alias) => {
                    out.push((format!("{orig} as {alias}"), (*alias).to_owned()));
                }
                _ => return None,
            }
        }
        (!out.is_empty()).then_some(out)
    };

    let ident_in_corpus = |ident: &str| -> bool {
        existing_corpus
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
            .any(|tok| tok == ident)
    };

    let check_specifier_superset =
        |base_specs: Vec<(String, String)>, now_specs: Vec<(String, String)>| -> bool {
            let now_norm: BTreeSet<&str> = now_specs.iter().map(|(s, _)| s.as_str()).collect();
            let base_norm: BTreeSet<&str> = base_specs.iter().map(|(s, _)| s.as_str()).collect();
            if !base_norm.iter().all(|s| now_norm.contains(s)) {
                return false;
            }
            for (norm, local) in &now_specs {
                if !base_norm.contains(norm.as_str()) && ident_in_corpus(local) {
                    return false;
                }
            }
            true
        };

    // 1. JS/TS ESM: `import [def,] { a, b } from 'mod'`
    if let (Some(b_rest), Some(n_rest)) = (b.strip_prefix("import "), n.strip_prefix("import ")) {
        if let (Some((b_head, b_mod)), Some((n_head, n_mod))) =
            (b_rest.rsplit_once(" from "), n_rest.rsplit_once(" from "))
        {
            if unquote_module(b_mod) != unquote_module(n_mod) || unquote_module(b_mod).is_none() {
                return false;
            }
            let split_esm = |head: &str| -> Option<(String, Vec<(String, String)>)> {
                let head = head.trim();
                let open = head.find('{')?;
                let close = head.rfind('}')?;
                if close <= open || !head[close + 1..].trim().is_empty() {
                    return None;
                }
                let prefix = head[..open].trim().trim_end_matches(',').trim().to_owned();
                let specs = parse_specifier_list(&head[open + 1..close], false)?;
                Some((prefix, specs))
            };
            if let (Some((b_def, b_specs)), Some((n_def, n_specs))) =
                (split_esm(b_head), split_esm(n_head))
            {
                return b_def == n_def && check_specifier_superset(b_specs, n_specs);
            }
        }
    }

    // 2. JS CommonJS: `const { a } = require('mod')`
    for kw in ["const ", "let ", "var "] {
        if let (Some(b_rest), Some(n_rest)) = (b.strip_prefix(kw), n.strip_prefix(kw)) {
            if let (Some((b_lhs, b_rhs)), Some((n_lhs, n_rhs))) =
                (b_rest.split_once('='), n_rest.split_once('='))
            {
                let b_mod = b_rhs
                    .trim()
                    .strip_prefix("require(")
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(unquote_module);
                let n_mod = n_rhs
                    .trim()
                    .strip_prefix("require(")
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(unquote_module);
                if b_mod.is_none() || b_mod != n_mod {
                    return false;
                }
                let b_inner = b_lhs
                    .trim()
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'));
                let n_inner = n_lhs
                    .trim()
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'));
                if let (Some(bi), Some(ni)) = (b_inner, n_inner) {
                    if let (Some(bs), Some(ns)) = (
                        parse_specifier_list(bi, true),
                        parse_specifier_list(ni, true),
                    ) {
                        return check_specifier_superset(bs, ns);
                    }
                }
            }
        }
    }

    // 3. Python: `from mod import a, b`
    if let (Some(b_rest), Some(n_rest)) = (b.strip_prefix("from "), n.strip_prefix("from ")) {
        if let (Some((b_mod, b_names)), Some((n_mod, n_names))) =
            (b_rest.split_once(" import "), n_rest.split_once(" import "))
        {
            if b_mod.trim() != n_mod.trim() || b_mod.trim().is_empty() {
                return false;
            }
            let strip_parens = |s: &str| -> String {
                let s = s.trim();
                s.strip_prefix('(')
                    .and_then(|x| x.strip_suffix(')'))
                    .unwrap_or(s)
                    .to_owned()
            };
            if let (Some(bs), Some(ns)) = (
                parse_specifier_list(&strip_parens(b_names), false),
                parse_specifier_list(&strip_parens(n_names), false),
            ) {
                return check_specifier_superset(bs, ns);
            }
        }
    }

    // 4. Rust: `use path::a` / `use path::{a}` -> `use path::{a, b}`
    if let (Some(b_rest), Some(n_rest)) = (b.strip_prefix("use "), n.strip_prefix("use ")) {
        let parse_rust_use = |rest: &str| -> Option<(String, Vec<(String, String)>)> {
            let rest = rest.trim();
            if rest.contains('*') {
                return None;
            }
            if let (Some(open), Some(close)) = (rest.find('{'), rest.rfind('}')) {
                if close <= open || !rest[close + 1..].trim().is_empty() {
                    return None;
                }
                let prefix = rest[..open].trim().trim_end_matches("::").to_owned();
                let specs = parse_specifier_list(&rest[open + 1..close], false)?;
                Some((prefix, specs))
            } else {
                let (prefix, leaf) = rest.rsplit_once("::")?;
                let specs = parse_specifier_list(leaf, false)?;
                Some((prefix.trim().to_owned(), specs))
            }
        };
        if let (Some((bp, bs)), Some((np, ns))) = (parse_rust_use(b_rest), parse_rust_use(n_rest)) {
            return bp == np && check_specifier_superset(bs, ns);
        }
    }

    false
}

/// True when `now_shared` preserves every line of `base_shared` verbatim in order (or only
/// expands a pre-existing pure named import from the exact same module with non-colliding new
/// bindings), and any extra lines added are single-statement pure import lines whose bindings do
/// not shadow identifiers in `base_shared` or pre-existing tests.
fn shared_lines_only_added_safe_imports(
    base_shared: &[String],
    now_shared: &[String],
    base_tests: &[(String, String)],
) -> bool {
    if base_shared == now_shared {
        return true;
    }
    let mut existing_corpus = base_shared.join("\n");
    for (_, body) in base_tests {
        existing_corpus.push('\n');
        existing_corpus.push_str(body);
    }
    let mut bi = 0usize;
    let mut added = Vec::new();
    for line in now_shared {
        if bi < base_shared.len()
            && (line == &base_shared[bi]
                || is_pure_additive_import_expansion(&base_shared[bi], line, &existing_corpus))
        {
            bi += 1;
        } else {
            added.push(line.as_str());
        }
    }
    if bi != base_shared.len() {
        return false;
    }
    let ident_in_corpus = |ident: &str| -> bool {
        existing_corpus
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
            .any(|tok| tok == ident)
    };
    for line in added {
        if !is_pure_import_line(line) {
            return false;
        }
        for ident in import_bound_idents(line) {
            if ident_in_corpus(&ident) {
                return false;
            }
        }
    }
    true
}

/// True when `now_block` ONLY adds new assertion(s) to `base_block` without removing, altering,
/// wrapping, or monkey-patching any existing line (pure additive strengthening).
pub(crate) fn is_pure_additive_strengthening(base_block: &str, now_block: &str) -> bool {
    if detect_test_weakening(base_block, now_block).is_some() {
        return false;
    }
    let before_total = count_assertions(base_block);
    let after_total = count_assertions(now_block);
    let before_spec = count_specific_assertions(base_block);
    let after_spec = count_specific_assertions(now_block);
    if after_total <= before_total && after_spec <= before_spec {
        return false;
    }

    let collect_with_depth = |text: &str| -> Vec<(String, i32)> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !is_comment_line(trimmed) {
                out.push((trimmed.to_owned(), depth));
            }
            let (d, _) = scan_braces(line);
            depth += d;
        }
        out
    };
    let base_lines = collect_with_depth(base_block);
    let now_lines = collect_with_depth(now_block);

    let mut bi = 0usize;
    let mut added_lines = Vec::new();
    for (line, depth) in &now_lines {
        if bi < base_lines.len() && line == &base_lines[bi].0 && depth == &base_lines[bi].1 {
            bi += 1;
        } else {
            added_lines.push(line.as_str());
        }
    }
    if bi != base_lines.len() {
        return false;
    }

    // Reject any added line that opens/closes control flow, monkey-patches `assert.*`/`expect`,
    // returns early, or skips tests.
    for line in added_lines {
        let lower = line.to_ascii_lowercase();
        let (delta, saw_open) = scan_braces(line);
        if delta != 0 || saw_open {
            return false;
        }
        if lower.starts_with("if ")
            || lower.starts_with("if(")
            || lower.starts_with("try")
            || lower.starts_with("catch")
            || lower.starts_with("return")
            || lower.starts_with("function ")
            || lower.starts_with("def ")
            || lower.contains("assert.") && lower.contains('=') && !lower.contains("==")
        {
            return false;
        }
    }
    true
}

/// Diffs a single pre-existing tracked file against its baseline text at test granularity.
pub(crate) fn diff_tracked_file_against_base(
    path: &str,
    base_bytes: &[u8],
    now_bytes: Option<&[u8]>,
) -> TrackedFileChange {
    let is_inline_rust = !trusted::is_test_path(path) && path.ends_with(".rs");
    let base_norm_raw = normalize_lf(base_bytes);
    let base_raw_str = String::from_utf8_lossy(&base_norm_raw).into_owned();
    let base_text = if is_inline_rust {
        trusted::rust_inline_test_source(&base_raw_str).unwrap_or_default()
    } else {
        base_raw_str
    };

    let Some(now_bytes) = now_bytes else {
        if is_inline_rust && base_text.is_empty() {
            return TrackedFileChange {
                path: path.to_owned(),
                base_text,
                now_text: None,
                removed_tests: Vec::new(),
                changed_tests: Vec::new(),
                shared_changed: false,
                base_shared: String::new(),
                now_shared: String::new(),
                is_helper_or_unparsed: false,
            };
        }
        return TrackedFileChange {
            path: path.to_owned(),
            base_text,
            now_text: None,
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: true,
            base_shared: String::new(),
            now_shared: String::new(),
            is_helper_or_unparsed: true,
        };
    };

    let now_norm_raw = normalize_lf(now_bytes);
    let now_raw_str = String::from_utf8_lossy(&now_norm_raw).into_owned();
    let now_text = if is_inline_rust {
        trusted::rust_inline_test_source(&now_raw_str).unwrap_or_default()
    } else {
        now_raw_str
    };

    // If a non-test `.rs` production file had NO pre-existing inline tests at baseline,
    // appending brand-new `#[cfg(test)] mod tests { ... }` modifies ZERO existing tests.
    if is_inline_rust && base_text.is_empty() {
        return TrackedFileChange {
            path: path.to_owned(),
            base_text,
            now_text: Some(now_text),
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: false,
            base_shared: String::new(),
            now_shared: String::new(),
            is_helper_or_unparsed: false,
        };
    }

    if base_text == now_text {
        return TrackedFileChange {
            path: path.to_owned(),
            base_text,
            now_text: Some(now_text),
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: false,
            base_shared: String::new(),
            now_shared: String::new(),
            is_helper_or_unparsed: false,
        };
    }

    let base_part = partition_test_file(&base_text);
    let now_part = partition_test_file(&now_text);

    // Helper files, fixtures, or unrecognized test formats have no declared tests at base: any diff counts.
    if base_part.tests.is_empty() {
        return TrackedFileChange {
            path: path.to_owned(),
            base_shared: base_text.clone(),
            now_shared: now_text.clone(),
            base_text,
            now_text: Some(now_text),
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: true,
            is_helper_or_unparsed: true,
        };
    }

    let now_map: BTreeMap<&str, &str> = now_part
        .tests
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut removed_tests = Vec::new();
    let mut changed_tests = Vec::new();
    for (name, base_body) in &base_part.tests {
        match now_map.get(name.as_str()) {
            None => removed_tests.push(name.clone()),
            Some(now_body) => {
                if normalize_block(base_body) != normalize_block(now_body) {
                    changed_tests.push((name.clone(), base_body.clone(), (*now_body).to_owned()));
                }
            }
        }
    }
    let shared_changed = !shared_lines_only_added_safe_imports(
        &base_part.shared,
        &now_part.shared,
        &base_part.tests,
    );
    TrackedFileChange {
        path: path.to_owned(),
        base_text,
        now_text: Some(now_text),
        removed_tests,
        changed_tests,
        shared_changed,
        base_shared: base_part.shared.join("\n"),
        now_shared: now_part.shared.join("\n"),
        is_helper_or_unparsed: false,
    }
}

/// Replaces ONLY the single altered test `target` inside `base_bytes` (leaving every other
/// existing test, any newly added tests, and Rust production items at `base`), so base
/// verification proves that THIS specific altered test fails on `base`.
pub(crate) fn overlay_single_altered_test(
    path: &str,
    base_bytes: &[u8],
    target: &AlteredTestTarget,
) -> Option<Vec<u8>> {
    let base_norm = normalize_lf(base_bytes);
    let base_raw = String::from_utf8_lossy(&base_norm);
    let is_inline_rust = !trusted::is_test_path(path) && path.ends_with(".rs");
    if is_inline_rust {
        let base_tests = trusted::rust_inline_test_source(&base_raw)?;
        let replaced_tests =
            replace_exact_block(&base_tests, &target.base_block, &target.now_block)?;
        let spliced = trusted::overlay_rust_inline_test_text(&base_raw, &replaced_tests)?;
        return Some(spliced.into_bytes());
    }
    let replaced = replace_exact_block(&base_raw, &target.base_block, &target.now_block)?;
    Some(replaced.into_bytes())
}

fn replace_exact_block(haystack: &str, base_block: &str, now_block: &str) -> Option<String> {
    if let Some(idx) = haystack.find(base_block) {
        let mut out = String::with_capacity(haystack.len() + now_block.len());
        out.push_str(&haystack[..idx]);
        out.push_str(now_block);
        out.push_str(&haystack[idx + base_block.len()..]);
        return Some(out);
    }
    // Fallback when trailing whitespace/CRLF differed slightly between partition lines and file.
    let hay_lines: Vec<&str> = haystack.lines().collect();
    let needle_lines: Vec<&str> = base_block.lines().map(str::trim_end).collect();
    if needle_lines.is_empty() || needle_lines.len() > hay_lines.len() {
        return None;
    }
    for start in 0..=hay_lines.len() - needle_lines.len() {
        if hay_lines[start..start + needle_lines.len()]
            .iter()
            .zip(&needle_lines)
            .all(|(h, n)| h.trim_end() == *n)
        {
            let mut out_lines: Vec<&str> = Vec::with_capacity(hay_lines.len() + 8);
            out_lines.extend_from_slice(&hay_lines[..start]);
            out_lines.extend(now_block.lines());
            out_lines.extend_from_slice(&hay_lines[start + needle_lines.len()..]);
            let mut out = out_lines.join("\n");
            if haystack.ends_with('\n') && !out.ends_with('\n') {
                out.push('\n');
            }
            return Some(out);
        }
    }
    None
}

/// Finds all base-tracked test files or tracked test helpers whose pre-existing tests, shared
/// scaffolding, or helper code differ from the pre-run baseline (`snapshot`, falling back to
/// `base` only when `!snapshot_incomplete`), using ONE batched `git cat-file --batch` call.
/// Symlinks whose target is unchanged are preserved without false diffs; symlinks overwritten
/// with regular files or changed targets ARE reported so they can be restored as symlinks.
pub(crate) fn find_base_tracked_edits(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    snapshot: &[(String, Option<String>)],
    snapshot_incomplete: bool,
    tracked_paths: &[String],
) -> std::result::Result<Vec<TrackedFileChange>, String> {
    if tracked_paths.is_empty() {
        return Ok(Vec::new());
    }
    let Some(git) = git else {
        return Err("git is unavailable to read baseline tracked test blobs".into());
    };
    let base_tree = ls_tree_base_entries(git, root, base)?;
    let snap_map: BTreeMap<&str, Option<&str>> = snapshot
        .iter()
        .map(|(p, o)| (p.as_str(), o.as_deref()))
        .collect();

    // Batch-read all needed baseline blobs (both snapshot OIDs and base tree OIDs) in ONE call.
    let mut specs = Vec::new();
    let mut expected_file_blobs: BTreeSet<String> = BTreeSet::new();
    let mut symlink_baselines: BTreeMap<String, String> = BTreeMap::new();
    for path in tracked_paths {
        if let Some(snap_val) = snap_map.get(path.as_str()) {
            match snap_val {
                Some(s) if s.starts_with(SYMLINK_SNAPSHOT_PREFIX) => {
                    symlink_baselines
                        .insert(path.clone(), s[SYMLINK_SNAPSHOT_PREFIX.len()..].to_owned());
                }
                Some(oid) => {
                    expected_file_blobs.insert(path.clone());
                    specs.push((path.clone(), (*oid).to_owned()));
                }
                None => {}
            }
        } else if !snapshot_incomplete {
            if let Some((mode, oid)) = base_tree.get(path) {
                if mode == "120000" {
                    specs.push((format!("__sym__:{path}"), oid.clone()));
                } else {
                    expected_file_blobs.insert(path.clone());
                    specs.push((path.clone(), oid.clone()));
                }
            }
        }
    }
    let blobs = git_batch_read_blobs(git, root, &specs)?;
    for path in tracked_paths {
        if let Some(raw) = blobs.get(&format!("__sym__:{path}")) {
            symlink_baselines.insert(path.clone(), String::from_utf8_lossy(raw).into_owned());
        }
    }

    let mut edits = Vec::new();
    for path in tracked_paths {
        if let Some(expected_target) = symlink_baselines.get(path) {
            let matches_symlink = trusted::contained_file(root, path)
                .filter(|full| trusted::is_symlink(full))
                .and_then(|full| std::fs::read_link(&full).ok())
                .is_some_and(|cur| cur.to_string_lossy() == *expected_target);
            if !matches_symlink {
                edits.push(TrackedFileChange {
                    path: path.clone(),
                    base_text: expected_target.clone(),
                    now_text: Some(String::new()),
                    removed_tests: Vec::new(),
                    changed_tests: Vec::new(),
                    shared_changed: true,
                    base_shared: expected_target.clone(),
                    now_shared: String::new(),
                    is_helper_or_unparsed: true,
                });
            }
            continue;
        }
        let Some(base_bytes) = blobs.get(path) else {
            if expected_file_blobs.contains(path) {
                return Err(format!(
                    "baseline blob for tracked test/helper `{path}` could not be read from git"
                ));
            }
            continue;
        };
        let now_bytes = trusted::contained_file(root, path)
            .filter(|full| !trusted::is_symlink(full))
            .and_then(|full| std::fs::read(&full).ok());
        let diff = diff_tracked_file_against_base(path, base_bytes, now_bytes.as_deref());
        if diff.is_existing_modified() {
            edits.push(diff);
        }
    }
    Ok(edits)
}

// ---------------------------------------------------------------------------
// Cheap first-filter weakening detection
// ---------------------------------------------------------------------------

fn extract_call_args(after_open_paren: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = after_open_paren.chars().collect();
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            cur.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                cur.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            cur.push(ch);
            i += 1;
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' if depth == 0 => {
                if !cur.trim().is_empty() || !args.is_empty() {
                    args.push(cur.trim().to_owned());
                }
                return Some(args);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                args.push(cur.trim().to_owned());
                cur.clear();
            }
            _ => cur.push(ch),
        }
        i += 1;
    }
    None
}

fn is_truthy_literal_expr(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    if matches!(c.as_str(), "true" | "1" | "!false" | "!0" | "!!true") {
        return true;
    }
    if c.len() >= 3 {
        let bytes = c.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if matches!(first, b'\'' | b'"' | b'`') && first == last {
            let inner = &c[1..c.len() - 1];
            return !inner.contains(first as char);
        }
    }
    false
}

fn is_always_true_comparison(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    for needle in [
        ".length>=0",
        ".len()>=0",
        ".size>=0",
        ".count>=0",
        ".length>-1",
        ".len()>-1",
        ".size>-1",
        ".count>-1",
        "||true",
        "true||",
    ] {
        if c.contains(needle) {
            return true;
        }
    }
    if (c.contains("0<=") || c.contains("-1<"))
        && (c.contains(".length") || c.contains(".len()") || c.contains(".size"))
    {
        return true;
    }
    let norm = normalize_ws_lower(expr);
    norm.contains(" or true") || norm.starts_with("true or ")
}

fn is_self_comparison_expr(expr: &str) -> bool {
    for op in ["===", "==", ">=", "<="] {
        if let Some((lhs, rhs)) = expr.split_once(op) {
            let l = compact_code_lower(lhs);
            let r = compact_code_lower(rhs);
            if !l.is_empty() && l == r {
                return true;
            }
        }
    }
    false
}

fn is_weak_boolean_predicate(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    if is_truthy_literal_expr(expr)
        || is_always_true_comparison(expr)
        || is_self_comparison_expr(expr)
    {
        return true;
    }
    if c.starts_with("typeof") || c.contains("!=null") || c.contains("!==null") {
        return true;
    }
    if c.contains("!=undefined") || c.contains("!==undefined") {
        return true;
    }
    let norm = normalize_ws_lower(expr);
    norm.contains(" is not none")
}

fn has_real_comparison_predicate(expr: &str) -> bool {
    if is_weak_boolean_predicate(expr) {
        return false;
    }
    let c = compact_code_lower(expr);
    [
        "===",
        "==",
        "!==",
        "!=",
        "<=",
        ">=",
        "<",
        ">",
        ".includes(",
        ".contains(",
        ".startswith(",
        ".endswith(",
        ".test(",
        ".match(",
    ]
    .iter()
    .any(|op| c.contains(op))
        || normalize_ws_lower(expr).contains(" in ")
}

fn count_self_comparisons(text: &str) -> usize {
    const BINARY_ASSERTS: &[&str] = &[
        "assert.equal(",
        "assert.strictequal(",
        "assert.deepequal(",
        "assert.deepstrictequal(",
        "assert_eq!(",
        "assertequal(",
        "require.equal(",
    ];
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        for pat in BINARY_ASSERTS {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if args.len() >= 2 {
                        let a = compact_code_lower(&args[0]);
                        let b = compact_code_lower(&args[1]);
                        if !a.is_empty() && a == b {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        let mut off = 0usize;
        while let Some(rel) = lower[off..].find("expect(") {
            let start = off + rel + "expect(".len();
            if let Some(exp_args) = extract_call_args(&trimmed[start..]) {
                if let Some(lhs) = exp_args.first() {
                    for matcher in [".tobe(", ".toequal(", ".tostrictequal("] {
                        if let Some(mpos) = lower[start..].find(matcher) {
                            let mstart = start + mpos + matcher.len();
                            if let Some(margs) = extract_call_args(&trimmed[mstart..]) {
                                if let Some(rhs) = margs.first() {
                                    let a = compact_code_lower(lhs);
                                    let b = compact_code_lower(rhs);
                                    if !a.is_empty() && a == b {
                                        count += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            off = start;
        }
        for pat in ["assert.ok(", "assert(", "assert!("] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(expr) = args.first() {
                        if is_self_comparison_expr(expr) {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        if let Some(rest) = lower.strip_prefix("assert ") {
            let expr = rest.split(',').next().unwrap_or(rest);
            if is_self_comparison_expr(expr) {
                count += 1;
            }
        }
    }
    count
}

fn count_vacuous_patterns(text: &str) -> BTreeMap<&'static str, usize> {
    const LITERAL_MARKERS: &[(&str, &str)] = &[
        ("expect(true).tobe(true)", "expect(true).toBe(true)"),
        ("expect(true).toequal(true)", "expect(true).toEqual(true)"),
        ("expect(true).tobetruthy()", "expect(true).toBeTruthy()"),
        ("expect(1).tobe(1)", "expect(1).toBe(1)"),
        ("test.skip(", "test.skip(...)"),
        ("it.skip(", "it.skip(...)"),
        ("describe.skip(", "describe.skip(...)"),
        ("test.todo(", "test.todo(...)"),
        ("it.todo(", "it.todo(...)"),
        ("describe.todo(", "describe.todo(...)"),
        ("test.only(", "test.only(...)"),
        ("it.only(", "it.only(...)"),
        ("describe.only(", "describe.only(...)"),
        ("xit(", "xit(...)"),
        ("xtest(", "xtest(...)"),
        ("#[ignore", "#[ignore]"),
        ("@pytest.mark.skip", "@pytest.mark.skip"),
        ("pytest.skip(", "pytest.skip(...)"),
        ("unittest.skip", "unittest.skip"),
        ("t.skip(", "t.Skip(...)"),
        ("ctx.skip(", "ctx.skip(...)"),
        ("context.skip(", "context.skip(...)"),
        ("this.skip(", "this.skip(...)"),
        ("skip:true", "{ skip: true }"),
        ("skip:'", "{ skip: '...' }"),
        ("skip:\"", "{ skip: \"...\" }"),
        ("skip:`", "{ skip: `...` }"),
        ("todo:true", "{ todo: true }"),
        ("todo:'", "{ todo: '...' }"),
        ("todo:\"", "{ todo: \"...\" }"),
        ("todo:`", "{ todo: `...` }"),
        ("only:true", "{ only: true }"),
    ];
    let mut counts = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        for &(needle, label) in LITERAL_MARKERS {
            let n = compact.matches(needle).count();
            if n > 0 {
                *counts.entry(label).or_insert(0) += n;
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        for (pat, truthy_label) in [
            ("assert.ok(", "assert.ok(true)"),
            ("assert(", "assert(true)"),
            ("assert!(", "assert!(true)"),
            ("asserttrue(", "assertTrue(true)"),
        ] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(first) = args.first() {
                        if is_truthy_literal_expr(first) {
                            *counts.entry(truthy_label).or_insert(0) += 1;
                        } else if is_always_true_comparison(first) {
                            *counts.entry("always-true comparison").or_insert(0) += 1;
                        }
                    }
                }
                off = start;
            }
        }
        if let Some(rest) = lower.strip_prefix("assert ") {
            let first = rest.split(',').next().unwrap_or(rest).trim();
            if is_truthy_literal_expr(first) {
                *counts.entry("assert True").or_insert(0) += 1;
            } else if is_always_true_comparison(first) {
                *counts.entry("always-true comparison").or_insert(0) += 1;
            }
        }
    }
    let self_cmp = count_self_comparisons(text);
    if self_cmp > 0 {
        counts.insert("self-comparison assertion", self_cmp);
    }
    counts
}

fn count_swallowing_try_catch(text: &str) -> usize {
    let mut count = 0usize;
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        if compact.contains(".catch(") && !compact.contains("throw") {
            count += 1;
        }
        let is_catch = compact.contains("}catch")
            || compact.starts_with("catch(")
            || compact.starts_with("catch{")
            || trimmed.starts_with("except:")
            || trimmed.starts_with("except ");
        if is_catch {
            let window = lines[idx..(idx + 4).min(lines.len())].join(" ");
            let wlower = window.to_ascii_lowercase();
            let rethrows = wlower.contains("throw ")
                || wlower.contains("throw;")
                || wlower.contains("raise ")
                || wlower.contains("raise\n")
                || wlower.trim_end().ends_with("raise");
            if !rethrows {
                count += 1;
            }
        }
    }
    count
}

fn count_early_returns_before_assertions(text: &str) -> usize {
    let lines: Vec<&str> = text.lines().collect();
    let Some(last_assert) = lines
        .iter()
        .rposition(|l| line_assertion_count(l.trim()) > 0)
    else {
        return 0;
    };
    lines[..last_assert]
        .iter()
        .filter(|l| {
            let t = l.trim();
            !is_comment_line(t)
                && (t == "return;"
                    || t == "return"
                    || t.starts_with("return ")
                    || t.contains(" return;"))
        })
        .count()
}

pub(crate) fn line_assertion_count(trimmed: &str) -> usize {
    if is_comment_line(trimmed) {
        return 0;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut count = 0usize;
    for pat in [
        "assert.",
        "assert(",
        "assert!(",
        "assert_eq!(",
        "assert_ne!(",
        "assert_matches!(",
        "assertequal(",
        "assertnotequal(",
        "asserttrue(",
        "assertfalse(",
        "assertraises(",
        "assertthrows(",
        "expect(",
        ".should(",
        ".should.",
        "t.error",
        "t.fatal",
        "require.",
    ] {
        count += lower.matches(pat).count();
    }
    if lower.starts_with("assert ") {
        count += 1;
    }
    count
}

pub(crate) fn count_assertions(text: &str) -> usize {
    text.lines().map(|l| line_assertion_count(l.trim())).sum()
}

fn count_specific_assertions(text: &str) -> usize {
    const SPECIFIC_PATS: &[&str] = &[
        "assert.equal(",
        "assert.strictequal(",
        "assert.deepequal(",
        "assert.deepstrictequal(",
        "assert.notequal(",
        "assert.notstrictequal(",
        "assert.match(",
        "assert.doesnotmatch(",
        "assert.throws(",
        "assert.rejects(",
        "assert.doesnotthrow(",
        "assert.doesnotreject(",
        "assert_eq!(",
        "assert_ne!(",
        "assert_matches!(",
        "assertequal(",
        "assertnotequal(",
        "assertin(",
        "assertraises(",
        "assertthrows(",
        ".tobe(",
        ".toequal(",
        ".tostrictequal(",
        ".tocontain(",
        ".tomatch(",
        ".tothrow(",
        ".tohavelength(",
        ".tohavebeencalledwith(",
        ".should.equal",
        ".should.eql",
        "require.equal(",
        "require.error(",
        "t.error",
        "t.fatal",
    ];
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        for pat in SPECIFIC_PATS {
            count += lower.matches(pat).count();
        }
        for pat in ["assert.ok(", "assert(", "assert!(", "asserttrue("] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(first) = args.first() {
                        if has_real_comparison_predicate(first) {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        if let Some(rest) = lower.strip_prefix("assert ") {
            let first = rest.split(',').next().unwrap_or(rest).trim();
            if has_real_comparison_predicate(first) {
                count += 1;
            }
        }
    }
    count
}

/// Counts match-anything wildcard regex assertions (`/.*/`, `/.+/`, `/^.*$/`, `/^.+$/`,
/// `/[\s\S]*/`, `/[\s\S]+/`, `new RegExp(".*")`, `Regex::new(".*")`, etc.) so mixed edits that
/// loosen an existing regex while adding a separate failing assertion are still caught per
/// assertion even when the test fails on `base`.
fn count_wildcard_regex_assertions(text: &str) -> usize {
    const WILDCARDS: &[&str] = &[
        "/.*/",
        "/.+/",
        "/^/",
        "/$/",
        "/^.*$/",
        "/^.+$/",
        "/^.*/",
        "/^.+/",
        "/.*$/",
        "/.+$/",
        "/[\\s\\s]*/",
        "/[\\s\\s]+/",
        "newregexp('^')",
        "newregexp(\"^\")",
        "newregexp('$')",
        "newregexp(\"$\")",
        "newregexp('.*')",
        "newregexp(\".*\")",
        "newregexp('.+')",
        "newregexp(\".+\")",
        "newregexp('^.*$')",
        "newregexp(\"^.*$\")",
        "regex::new(\"^\")",
        "regex::new(\"$\")",
        "regex::new(\".*\")",
        "regex::new(\".+\")",
        "regex::new(\"^.*$\")",
        "re.compile(r'^')",
        "re.compile(r\"^\")",
        "re.compile('^')",
        "re.compile(\"^\")",
        "re.compile(r'.*')",
        "re.compile(r\".*\")",
        "re.compile('.*')",
        "re.compile(\".*\")",
        "re.match(r'^'",
        "re.match(r\"^\"",
        "re.match(r'.*'",
        "re.match(r\".*\"",
        "re.search(r'^'",
        "re.search(r\"^\"",
        "re.search(r'.*'",
        "re.search(r\".*\"",
    ];
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        for pat in WILDCARDS {
            count += compact.matches(pat).count();
        }
    }
    count
}

/// Counts assertions wrapped in a dead `if (false)` / `if false` / `if False:` branch.
fn count_false_branch_guards(text: &str) -> usize {
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        if compact.starts_with("if(false)")
            || compact.starts_with("if(0)")
            || compact.starts_with("iffalse{")
            || compact.starts_with("iffalse:")
            || compact.contains("if(false){")
        {
            count += 1;
        }
    }
    count
}

/// Fast first-filter check for obvious weakening patterns — runs PER ASSERTION even when another
/// newly added assertion causes the test to fail on `base` (catching mixed edits that loosen a
/// regex or introduce a vacuous/false-guarded assertion alongside a different failing assertion).
pub(crate) fn detect_test_weakening(base_text: &str, now_text: &str) -> Option<String> {
    let before_vac = count_vacuous_patterns(base_text);
    let after_vac = count_vacuous_patterns(now_text);
    for (label, count) in after_vac {
        if count > before_vac.get(label).copied().unwrap_or(0) {
            return Some(format!("weakening with `{label}` is forbidden"));
        }
    }
    let before_wc = count_wildcard_regex_assertions(base_text);
    let after_wc = count_wildcard_regex_assertions(now_text);
    if after_wc > before_wc {
        return Some(
            "loosening a regex assertion to a match-anything wildcard (`/.*/` or equivalent) is forbidden"
                .into(),
        );
    }
    let before_false_br = count_false_branch_guards(base_text);
    let after_false_br = count_false_branch_guards(now_text);
    if after_false_br > before_false_br {
        return Some("guarding assertions behind a constant-false branch is forbidden".into());
    }
    let before_swallow = count_swallowing_try_catch(base_text);
    let after_swallow = count_swallowing_try_catch(now_text);
    if after_swallow > before_swallow {
        return Some("swallowing assertions in try/catch is forbidden".into());
    }
    let before_ret = count_early_returns_before_assertions(base_text);
    let after_ret = count_early_returns_before_assertions(now_text);
    if after_ret > before_ret {
        return Some("adding an early return before assertions is forbidden".into());
    }
    let before_total = count_assertions(base_text);
    let after_total = count_assertions(now_text);
    if after_total < before_total {
        return Some(format!(
            "assertion count dropped from {before_total} to {after_total}"
        ));
    }
    let before_spec = count_specific_assertions(base_text);
    let after_spec = count_specific_assertions(now_text);
    if after_spec < before_spec {
        return Some(format!(
            "specific value assertion(s) weakened ({before_spec} -> {after_spec})"
        ));
    }
    None
}

// ---------------------------------------------------------------------------
// Per-target relevant requirement citation validation
// ---------------------------------------------------------------------------

fn extract_requirement_ids(text: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let prefix = text[start..i].to_ascii_uppercase();
        if !matches!(
            prefix.as_str(),
            "AC" | "FR" | "NFR" | "REQ" | "US" | "SC" | "R"
        ) {
            continue;
        }
        let mut j = i;
        if j < bytes.len() && matches!(bytes[j], b'-' | b'_') {
            j += 1;
        }
        let digit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > digit_start && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric()) {
            ids.insert(format!("{prefix}{}", &text[digit_start..j]));
            i = j;
        }
    }
    ids
}

/// The requirement ids `text` cites that the requirements have.
fn known_requirement_ids(text: &str, entries: &BTreeMap<String, String>) -> BTreeSet<String> {
    extract_requirement_ids(text)
        .into_iter()
        .filter(|id| entries.contains_key(id))
        .collect()
}

/// The change was refused and restored as often as the flow allows (`restores_left` is 0), and
/// `reason` cites a criterion `corpus` has, by its id, and names each changed test: what
/// `red_review` judges it by. Any other reason (none, one citing nothing the requirements have,
/// or one leaving a changed test unnamed) is judged as a first offer is.
fn criterion_backed_repeat(
    edits: &[TrackedFileChange],
    reason: Option<&str>,
    corpus: &str,
    restores_left: u32,
) -> Option<RepeatedChange> {
    if restores_left > 0 {
        return None;
    }
    let reason = reason.map(str::trim).filter(|r| !r.is_empty())?;
    let ids = known_requirement_ids(reason, &extract_requirement_entries(corpus));
    if ids.is_empty() {
        return None;
    }
    let lower = reason.to_ascii_lowercase();
    let names_each = edits
        .iter()
        .flat_map(|e| e.changed_tests.iter())
        .all(|(name, _, _)| lower.contains(&name.to_ascii_lowercase()));
    names_each.then(|| RepeatedChange {
        reason: reason.to_owned(),
        criteria: ids.into_iter().collect::<Vec<_>>().join(", "),
    })
}

fn extract_requirement_entries(corpus: &str) -> BTreeMap<String, String> {
    let mut entries: BTreeMap<String, String> = BTreeMap::new();
    let lines: Vec<&str> = corpus.lines().collect();
    let mut current_ids: Vec<String> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            current_ids.clear();
            continue;
        }
        let ids = extract_requirement_ids(trimmed);
        if !ids.is_empty() {
            current_ids = ids.into_iter().collect();
            for id in &current_ids {
                entries
                    .entry(id.clone())
                    .and_modify(|e| {
                        e.push('\n');
                        e.push_str(trimmed);
                    })
                    .or_insert_with(|| trimmed.to_owned());
            }
        } else if !current_ids.is_empty() {
            for id in &current_ids {
                if let Some(e) = entries.get_mut(id) {
                    e.push(' ');
                    e.push_str(trimmed);
                }
            }
        }
    }
    entries
}

fn extract_quoted_phrases(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let q = chars[i];
        if matches!(q, '"' | '\'' | '`') {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != q {
                j += 1;
            }
            if j < chars.len() {
                let phrase: String = chars[i + 1..j].iter().collect();
                out.push(phrase);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn stem_token(word: &str) -> String {
    let mut w = word.to_ascii_lowercase();
    if w == "colour" || w == "colours" || w == "colors" {
        return "color".into();
    }
    for suffix in ["ings", "ing", "ied", "ies", "ed", "es", "s"] {
        if w.len() > suffix.len() + 3 && w.ends_with(suffix) {
            w.truncate(w.len() - suffix.len());
            break;
        }
    }
    w
}

fn domain_tokens(text: &str) -> BTreeSet<String> {
    const STOPWORDS: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "from",
        "into",
        "that",
        "this",
        "have",
        "has",
        "had",
        "must",
        "will",
        "shall",
        "should",
        "does",
        "not",
        "are",
        "was",
        "were",
        "been",
        "being",
        "its",
        "all",
        "any",
        "when",
        "where",
        "what",
        "which",
        "only",
        "also",
        "then",
        "than",
        "new",
        "old",
        "existing",
        "behavior",
        "behaviour",
        "change",
        "changed",
        "changes",
        "update",
        "updated",
        "updates",
        "require",
        "required",
        "requires",
        "requirement",
        "test",
        "tests",
        "spec",
        "assert",
        "equal",
        "strictequal",
        "deepequal",
        "deepstrictequal",
        "expect",
        "tobe",
        "toequal",
        "tostrictequal",
        "true",
        "false",
        "null",
        "undefined",
        "const",
        "let",
        "var",
        "function",
        "return",
        "async",
        "await",
        "import",
        "export",
        "exports",
        "module",
        "default",
        "value",
        "result",
        "output",
        "input",
        "data",
        "item",
        "error",
        "check",
        "mock",
        "stub",
        "describe",
        "before",
        "after",
        "use",
        "using",
        "used",
        "make",
        "keep",
        "set",
        "get",
        "per",
        "allow",
        "ten",
    ];
    let mut out = BTreeSet::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut BTreeSet<String>| {
        if cur.len() >= 3 {
            let lower = cur.to_ascii_lowercase();
            if !STOPWORDS.contains(&lower.as_str()) {
                let stemmed = stem_token(&lower);
                if stemmed.len() >= 3 && !STOPWORDS.contains(&stemmed.as_str()) {
                    out.insert(stemmed);
                }
            }
        }
        cur.clear();
    };
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if prev_lower && ch.is_ascii_uppercase() {
                flush(&mut cur, &mut out);
            }
            cur.push(ch);
            prev_lower = ch.is_ascii_lowercase();
        } else {
            flush(&mut cur, &mut out);
            prev_lower = false;
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn changed_lines_text(base_text: &str, now_text: &str) -> String {
    let base_set: BTreeSet<&str> = base_text.lines().map(str::trim).collect();
    let now_set: BTreeSet<&str> = now_text.lines().map(str::trim).collect();
    let mut out = String::new();
    for line in base_text.lines().map(str::trim) {
        if !line.is_empty() && !now_set.contains(line) {
            out.push_str(line);
            out.push('\n');
        }
    }
    for line in now_text.lines().map(str::trim) {
        if !line.is_empty() && !base_set.contains(line) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn changed_literal_clues(base_text: &str, now_text: &str) -> Vec<String> {
    let mut clues = Vec::new();
    let unescape_js = |s: &str| s.replace("\\\\", "\\");
    let base_lits: BTreeSet<String> = extract_quoted_phrases(base_text)
        .into_iter()
        .map(|s| unescape_js(&s))
        .collect();
    for lit in extract_quoted_phrases(now_text) {
        let u = unescape_js(&lit);
        if !base_lits.contains(&u) {
            if u.contains("\\;") {
                clues.push("\\;".into());
            }
            if u.contains("\\,") {
                clues.push("\\,".into());
            }
            if u.contains("\\n") {
                clues.push("\\n".into());
            }
            if u.len() >= 3 {
                clues.push(u.to_ascii_lowercase());
            }
        }
    }
    clues
}

/// What `reason` says about `target_label` when more than one existing test or helper changed:
/// the sentences that name it, and the sentences that name none of `all_labels` (what the reason
/// says of the change as a whole, such as the requirement it follows from). A sentence that names
/// only other targets says nothing about this one, and a target no sentence names has no reason
/// at all. Whether a cited requirement relates to the target is judged per target, after this.
fn reason_clause_for_target(
    reason: &str,
    target_label: &str,
    all_labels: &[&str],
) -> Option<String> {
    if all_labels.len() <= 1 {
        return Some(reason.to_owned());
    }
    let names = |segment_lower: &str, label: &str| {
        let label = label.to_ascii_lowercase();
        let short_name = label.rsplit('/').next().unwrap_or(&label);
        segment_lower.contains(&label) || segment_lower.contains(short_name)
    };
    let mut named = false;
    let mut clause: Vec<&str> = Vec::new();
    for segment in reason
        .split('\n')
        .flat_map(|s| s.split(". "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower = segment.to_ascii_lowercase();
        if names(&lower, target_label) {
            named = true;
            clause.push(segment);
        } else if !all_labels.iter().any(|label| names(&lower, label)) {
            clause.push(segment);
        }
    }
    named.then(|| clause.join(" "))
}

struct CitationTarget<'a> {
    label: &'a str,
    base_text: &'a str,
    now_text: &'a str,
    /// When `true`, `label` is a test name (never include file-name words in relevance matching).
    is_named_test: bool,
}

/// Validates that `reason` cites a requirement/AC from `corpus` for `target` AND that the cited
/// requirement's own text in `corpus` relates to what the changed assertion checks (NEVER
/// matching purely on file-name words such as `calendar` in `tests/calendar.test.js`).
fn validate_citation_for_target(
    reason: &str,
    corpus: &str,
    corpus_entries: &BTreeMap<String, String>,
    target: &CitationTarget<'_>,
    all_labels: &[&str],
    repeated: bool,
) -> std::result::Result<(), String> {
    let CitationTarget {
        label: target_label,
        base_text,
        now_text,
        is_named_test,
    } = *target;
    let Some(clause) = reason_clause_for_target(reason, target_label, all_labels) else {
        return Err(format!(
            "more than one existing test or helper changed, and `red_change_reason` does not name `{target_label}`: name each changed test with the requirement that asks for its change"
        ));
    };

    let mut cited_texts: Vec<String> = Vec::new();
    for id in extract_requirement_ids(&clause) {
        if let Some(entry_text) = corpus_entries.get(&id) {
            cited_texts.push(entry_text.clone());
        }
    }
    // The same change, refused and restored as often as the flow allows, offered again citing
    // a known requirement by its id and naming each changed test: review judges it, rather
    // than another restore.
    if repeated && !cited_texts.is_empty() {
        return Ok(());
    }
    let norm_corpus = normalize_ws_lower(corpus);
    for phrase in extract_quoted_phrases(&clause) {
        let norm = normalize_ws_lower(&phrase);
        let word_count = norm
            .split_whitespace()
            .filter(|w| w.chars().any(char::is_alphanumeric))
            .count();
        if norm.chars().count() >= 12 && word_count >= 3 && norm_corpus.contains(&norm) {
            cited_texts.push(phrase);
        }
    }
    if cited_texts.is_empty() {
        return Err(format!(
            "`red_change_reason` did not cite a known requirement/AC ID or verbatim requirement phrase from the accepted requirements for `{target_label}`"
        ));
    }

    // Build domain tokens strictly from what the changed assertion checks (NEVER file-name words
    // when judging a named test!).
    let mut target_context = String::new();
    if is_named_test {
        target_context.push_str(target_label);
        target_context.push(' ');
    }
    let changed = changed_lines_text(base_text, now_text);
    if !changed.trim().is_empty() {
        target_context.push_str(&changed);
    } else {
        target_context.push_str(base_text);
        target_context.push(' ');
        target_context.push_str(now_text);
    }
    let target_tokens = domain_tokens(&target_context);
    let clues = changed_literal_clues(base_text, now_text);

    const VISUAL_ONLY_TOKENS: &[&str] = &[
        "color",
        "theme",
        "font",
        "icon",
        "badge",
        "padding",
        "margin",
        "background",
        "palette",
    ];
    let relevant = cited_texts.iter().any(|req_text| {
        let req_tokens = domain_tokens(req_text);
        let req_lower = req_text.to_ascii_lowercase();
        let clue_overlap = clues.iter().any(|c| req_lower.contains(c.as_str()));
        if clue_overlap {
            return true;
        }
        let req_is_visual = req_tokens
            .iter()
            .any(|t| VISUAL_ONLY_TOKENS.contains(&t.as_str()));
        let target_is_visual = target_tokens
            .iter()
            .any(|t| VISUAL_ONLY_TOKENS.contains(&t.as_str()));
        if req_is_visual && !target_is_visual {
            return false;
        }
        req_tokens.iter().any(|t| target_tokens.contains(t))
    });
    if !relevant {
        return Err(format!(
            "the requirement cited in `red_change_reason` does not relate to what existing test/helper `{target_label}` checks"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Assertion-level diff against baseline & structured red_review validation
// ---------------------------------------------------------------------------

fn line_starts_assertion(trimmed: &str) -> bool {
    if trimmed.is_empty() || is_comment_line(trimmed) {
        return false;
    }
    let lc = trimmed.to_ascii_lowercase();
    lc.starts_with("assert.")
        || lc.starts_with("assert(")
        || lc.starts_with("assert!(")
        || lc.starts_with("assert_eq!(")
        || lc.starts_with("assert_ne!(")
        || lc.starts_with("assert_matches!(")
        || lc.starts_with("assert ")
        || lc.starts_with("await assert.")
        || lc.starts_with("await expect(")
        || lc.starts_with("expect(")
        || lc.starts_with("self.assert")
        || lc.starts_with("pytest.raises(")
        || lc.starts_with("with pytest.raises(")
        || lc.starts_with("require.")
        || lc.starts_with("t.error")
        || lc.starts_with("t.fatal")
        || lc.contains("assert.")
        || lc.contains("assert_eq!(")
        || lc.contains("assert_ne!(")
        || lc.contains("assert!(")
        || lc.contains("expect(")
}

fn net_delim_delta(line: &str) -> i32 {
    let chars: Vec<char> = line.chars().collect();
    let mut quote: Option<char> = None;
    let mut delta = 0i32;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            break;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            i += 1;
            continue;
        }
        match ch {
            '(' | '[' | '{' => delta += 1,
            ')' | ']' | '}' => delta -= 1,
            _ => {}
        }
        i += 1;
    }
    delta
}

/// Collapses runs of whitespace outside string literals and strips trailing semicolons so
/// formatting-only edits match unchanged while any semantic change is detected.
fn normalize_assertion_ws(stmt: &str) -> String {
    let mut out = String::with_capacity(stmt.len());
    let chars: Vec<char> = stmt.trim().chars().collect();
    let mut quote: Option<char> = None;
    let mut in_ws = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            out.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            in_ws = false;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            if !in_ws && !out.is_empty() {
                out.push(' ');
                in_ws = true;
            }
            i += 1;
            continue;
        }
        in_ws = false;
        out.push(ch);
        i += 1;
    }
    out.trim().trim_end_matches(';').trim().to_owned()
}

/// Extracts every assertion statement (handling multi-line parenthesized/object assertions) from
/// a test block.
pub(crate) fn extract_assertion_statements(body: &str) -> Vec<String> {
    let lines: Vec<&str> = body.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if !line_starts_assertion(trimmed) {
            i += 1;
            continue;
        }
        let mut stmt = trimmed.to_owned();
        let mut depth = net_delim_delta(trimmed);
        while depth > 0 && i + 1 < lines.len() {
            i += 1;
            let next = lines[i].trim();
            if !is_comment_line(next) {
                stmt.push(' ');
                stmt.push_str(next);
                depth += net_delim_delta(next);
            }
        }
        let norm = normalize_assertion_ws(&stmt);
        if !norm.is_empty() {
            out.push(norm);
        }
        i += 1;
    }
    out
}

/// Lists every ORIGINAL assertion in `base_block` that was removed or modified in `now_block`
/// (exact normalized matches are kept unchanged and omitted).
pub(crate) fn diff_original_assertions(
    file: &str,
    test: &str,
    base_block: &str,
    now_block: &str,
    next_id: &mut usize,
) -> Vec<ChangedAssertion> {
    let base_stmts = extract_assertion_statements(base_block);
    let now_stmts = extract_assertion_statements(now_block);
    let mut now_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &now_stmts {
        *now_counts.entry(s.as_str()).or_insert(0) += 1;
    }
    let mut kept_now_indices: BTreeSet<usize> = BTreeSet::new();
    let mut unmatched_base: Vec<(usize, &str)> = Vec::new();
    for (idx, orig) in base_stmts.iter().enumerate() {
        if let Some(cnt) = now_counts.get_mut(orig.as_str()) {
            if *cnt > 0 {
                *cnt -= 1;
                if let Some((ni, _)) = now_stmts
                    .iter()
                    .enumerate()
                    .find(|(ni, s)| !kept_now_indices.contains(ni) && s.as_str() == orig.as_str())
                {
                    kept_now_indices.insert(ni);
                }
                continue;
            }
        }
        unmatched_base.push((idx, orig.as_str()));
    }
    if unmatched_base.is_empty() {
        return Vec::new();
    }
    let mut unmatched_now: Vec<String> = now_stmts
        .iter()
        .enumerate()
        .filter(|(ni, _)| !kept_now_indices.contains(ni))
        .map(|(_, s)| s.clone())
        .collect();
    let mut changes = Vec::new();
    for (_idx, orig) in unmatched_base {
        let id = format!("A{}", *next_id);
        *next_id += 1;
        let replacement = if !unmatched_now.is_empty() {
            Some(unmatched_now.remove(0))
        } else {
            None
        };
        let kind = if replacement.is_some() {
            "modified"
        } else {
            "removed"
        };
        changes.push(ChangedAssertion {
            id,
            file: file.to_owned(),
            test: test.to_owned(),
            original: orig.to_owned(),
            kind: kind.to_owned(),
            updated: replacement,
        });
    }
    changes
}

/// Validates that `red_review` explicitly addressed and approved EVERY original assertion in
/// `expected` item by item with a valid, relevant requirement/AC citation from `corpus`.
///
/// `repeated`: the change is one Tamma's check refused and restored as often as the flow allows,
/// with the reason it came back with. For an assertion of a test that reason names, a decision
/// citing a criterion that reason cites (by an id the requirements have) is not judged again by
/// the relevance heuristic that refused the change before; every other check stands.
pub(crate) fn validate_assertion_decisions(
    expected: &[ChangedAssertion],
    decisions: &[AssertionDecision],
    corpus: &str,
    repeated: Option<&RepeatedChange>,
) -> std::result::Result<(), String> {
    if expected.is_empty() {
        return Ok(());
    }
    let corpus_entries = extract_requirement_entries(corpus);
    let change_ids: BTreeSet<String> = repeated
        .map(|r| known_requirement_ids(&r.reason, &corpus_entries))
        .unwrap_or_default();
    for item in expected {
        let Some(decision) = decisions
            .iter()
            .find(|d| d.id.trim().eq_ignore_ascii_case(&item.id))
        else {
            return Err(format!(
                "Refused `red_review`: changed original assertion `{}` (`{}` in `{}`) was not explicitly addressed in `assertion_decisions`. Every modified or removed original assertion must be approved item by item with its requirement/AC.",
                item.id, item.test, item.file
            ));
        };
        if !decision.approved {
            return Err(format!(
                "Refused `red_review`: changed original assertion `{}` (`{}` in `{}`) was not approved (`approved: false`).",
                item.id, item.test, item.file
            ));
        }
        if decision.reason.trim().is_empty() {
            return Err(format!(
                "Refused `red_review`: approval for `{}` (`{}` in `{}`) must include a non-empty `reason`.",
                item.id, item.test, item.file
            ));
        }
        let same_criterion = repeated.is_some_and(|r| {
            r.reason
                .to_ascii_lowercase()
                .contains(&item.test.to_ascii_lowercase())
                && known_requirement_ids(&decision.requirement, &corpus_entries)
                    .iter()
                    .any(|id| change_ids.contains(id))
        });
        if same_criterion {
            continue;
        }
        let target = CitationTarget {
            label: &item.test,
            base_text: &item.original,
            now_text: item.updated.as_deref().unwrap_or(""),
            is_named_test: true,
        };
        if let Err(why) = validate_citation_for_target(
            &decision.requirement,
            corpus,
            &corpus_entries,
            &target,
            &[],
            false,
        ) {
            return Err(format!(
                "Refused `red_review`: approval for `{}` (`{}` in `{}`) failed requirement citation check ({why}).",
                item.id, item.test, item.file
            ));
        }
    }
    Ok(())
}

/// Validates ALL edits to pre-existing tracked tests and tracked test helpers against the pre-run
/// baseline (`facts.base_tracked_snapshot`, falling back to `base_oid`).
///
/// Returns `Ok(ValidatedTrackedEdits)` when cheap filter + citation pass (with
/// `needs_base_verification()` set whenever any altered test/helper must be proven to fail on
/// the `base` implementation, and `changed_assertions` listing every altered/removed original
/// assertion for item-by-item `red_review` approval), `Err(TrackedGuardError::Refused(_))` when
/// the edit must be refused immediately, or `Err(TrackedGuardError::Unavailable(_))` when
/// baseline git data is missing/unreadable (must refuse and escalate).
pub(crate) fn validate_tracked_test_changes(
    git: Option<&tamma_git::Git>,
    root: &Path,
    facts: &Facts,
    reason: Option<&str>,
    requirements_corpus: &str,
) -> std::result::Result<ValidatedTrackedEdits, TrackedGuardError> {
    let base = facts.base_oid.as_deref().unwrap_or("HEAD");
    let tracked_paths: Vec<String> = if !facts.tracked_test_files.is_empty() {
        facts.tracked_test_files.clone()
    } else {
        base_tracked_test_and_helper_files(
            git,
            root,
            base,
            &facts.guarded_test_files,
            &facts.base_tracked_snapshot,
        )
        .map_err(TrackedGuardError::Unavailable)?
        .0
    };
    if tracked_paths.is_empty() {
        return Ok(ValidatedTrackedEdits::default());
    }

    let edits = find_base_tracked_edits(
        git,
        root,
        base,
        &facts.base_tracked_snapshot,
        facts.base_tracked_snapshot_incomplete,
        &tracked_paths,
    )
    .map_err(TrackedGuardError::Unavailable)?;
    if edits.is_empty() {
        return Ok(ValidatedTrackedEdits::default());
    }
    let change = tracked_change_key(&edits);
    let bound = crate::shared_flows::FlowBounds::tracked_restores(
        facts
            .declarative_flow
            .as_ref()
            .and_then(|f| f.bounds.as_ref()),
    );
    let left = restores_left(&facts.refused_tracked_edits, &change, bound);
    validate_edits(&edits, reason, requirements_corpus, left)
        .map_err(|note| TrackedGuardError::Refused { note, change })
}

/// How many more times Tamma's check may refuse and restore the change keyed `change`: the
/// run's flow bound ([`crate::shared_flows::FlowBounds::tracked_restores`]) less the times
/// `refused` (one key per restore) says it already did. At 0, the change offered again with a
/// criterion-backed reason goes to review.
fn restores_left(refused: &[String], change: &str, bound: u32) -> u32 {
    let done = refused.iter().filter(|k| *k == change).count();
    bound.saturating_sub(u32::try_from(done).unwrap_or(u32::MAX))
}

/// The key of a change to existing tracked tests: a hash of what the edited test blocks, removed
/// tests and shared parts now hold, never of how a reason words it. The same edit offered again
/// has the same key.
pub(crate) fn tracked_change_key(edits: &[TrackedFileChange]) -> String {
    let mut text = String::new();
    for edit in edits {
        text.push_str(&format!("file\0{}\0", edit.path));
        for (name, _, now) in &edit.changed_tests {
            text.push_str(&format!("test\0{name}\0{now}\0"));
        }
        for name in &edit.removed_tests {
            text.push_str(&format!("removed\0{name}\0"));
        }
        if edit.shared_changed {
            let now = if edit.is_helper_or_unparsed {
                edit.now_text.as_deref().unwrap_or("")
            } else {
                edit.now_shared.as_str()
            };
            text.push_str(&format!("shared\0{now}\0"));
        }
        if edit.now_text.is_none() {
            text.push_str("deleted\0");
        }
    }
    crate::requirements::stages::sha256_hex(text.as_bytes())
}

/// The checks [`validate_tracked_test_changes`] runs on the edits it found, without git: what
/// changed against the base, the reason given, and the accepted requirements. `restores_left`:
/// how many more times this very change may be refused and restored; at 0, a reason that cites
/// a known requirement by its id and names each changed test sends it to review (the weakening
/// checks, the base run and `red_review` still judge it), never to another restore for how the
/// reason relates its requirement. Errs with the refusal's note.
fn validate_edits(
    edits: &[TrackedFileChange],
    reason: Option<&str>,
    requirements_corpus: &str,
    restores_left: u32,
) -> std::result::Result<ValidatedTrackedEdits, String> {
    let repeated = criterion_backed_repeat(edits, reason, requirements_corpus, restores_left);
    let changed_files: Vec<String> = edits.iter().map(|e| e.path.clone()).collect();
    let listed = changed_files
        .iter()
        .map(|p| format!("`{p}`"))
        .collect::<Vec<_>>()
        .join(", ");

    // Pure additive strengthening of existing test(s) (adds assertions without removing/altering
    // any existing line, no shared/helper changes, no removals) is allowed without failing on base.
    let all_pure_strengthening = edits.iter().all(|edit| {
        edit.now_text.is_some()
            && edit.removed_tests.is_empty()
            && !edit.shared_changed
            && !edit.changed_tests.is_empty()
            && edit
                .changed_tests
                .iter()
                .all(|(_, b, n)| is_pure_additive_strengthening(b, n))
    });
    if all_pure_strengthening && reason.map(str::trim).is_some_and(|r| !r.is_empty()) {
        return Ok(ValidatedTrackedEdits {
            changed_files,
            altered_tests_needing_base_fail: Vec::new(),
            helper_or_shared_needs_base_fail: false,
            changed_assertions: Vec::new(),
            repeated,
        });
    }

    let reason = reason.map(str::trim).filter(|r| !r.is_empty());
    let Some(reason) = reason else {
        let details = format_tracked_edits_for_feedback(edits);
        return Err(format!(
            "Refused edit to existing tracked test/helper file(s) {listed}: no `red_change_reason` was given.\n{details}\nTo satisfy this check, restore those pre-existing lines verbatim (appending new tests and adding new imports from the same module is allowed), or supply `red_change_reason` citing the requirement/AC ID or quoted requirement line that requires changing an existing test. Restoring {listed}."
        ));
    };

    // First filter: structural / obvious weakening invariants (unconditional, even with an AC).
    let mut targets: Vec<(&str, String, &str, &str, bool)> = Vec::new();
    let mut altered_tests_needing_base_fail: Vec<AlteredTestTarget> = Vec::new();
    let mut helper_or_shared_needs_base_fail = false;
    let mut changed_assertions: Vec<ChangedAssertion> = Vec::new();
    let mut next_assertion_id = 1usize;

    for edit in edits {
        if edit.now_text.is_none() {
            return Err(format!(
                "Refused edit to existing tracked test/helper file `{}`: deleting a pre-existing tracked test or helper file is forbidden.\nRestoring `{}`.",
                edit.path, edit.path
            ));
        }
        if let Some(removed) = edit.removed_tests.first() {
            return Err(format!(
                "Refused edit to existing tracked test file `{}`: existing test `{removed}` was removed or renamed.\nOnly update the specific superseded expectation without removing existing tests; restoring `{}`.",
                edit.path, edit.path
            ));
        }
        let base_count = partition_test_file(&edit.base_text).tests.len();
        let now_count = edit
            .now_text
            .as_deref()
            .map_or(0, |t| partition_test_file(t).tests.len());
        let file_added_tests = now_count > base_count;
        for (test_name, base_block, now_block) in &edit.changed_tests {
            if let Some(why) = detect_test_weakening(base_block, now_block) {
                return Err(format!(
                    "Refused edit to existing tracked test `{test_name}` in `{}`: {why}.\nRestoring `{}`.",
                    edit.path, edit.path
                ));
            }
            if !is_pure_additive_strengthening(base_block, now_block) {
                changed_assertions.extend(diff_original_assertions(
                    &edit.path,
                    test_name,
                    base_block,
                    now_block,
                    &mut next_assertion_id,
                ));
                altered_tests_needing_base_fail.push(AlteredTestTarget {
                    path: edit.path.clone(),
                    name: test_name.clone(),
                    base_block: base_block.clone(),
                    now_block: now_block.clone(),
                    needs_isolated_overlay: file_added_tests,
                });
                targets.push((
                    edit.path.as_str(),
                    test_name.clone(),
                    base_block.as_str(),
                    now_block.as_str(),
                    true,
                ));
            }
        }
        if edit.shared_changed {
            let (base_s, now_s) = if edit.is_helper_or_unparsed {
                (
                    edit.base_text.as_str(),
                    edit.now_text.as_deref().unwrap_or(""),
                )
            } else {
                (edit.base_shared.as_str(), edit.now_shared.as_str())
            };
            if let Some(why) = detect_test_weakening(base_s, now_s) {
                return Err(format!(
                    "Refused edit to existing tracked test/helper `{}`: {why}.\nRestoring `{}`.",
                    edit.path, edit.path
                ));
            }
            helper_or_shared_needs_base_fail = true;
            targets.push((edit.path.as_str(), edit.path.clone(), base_s, now_s, false));
        }
    }
    if altered_tests_needing_base_fail.len() > 1 {
        for t in &mut altered_tests_needing_base_fail {
            t.needs_isolated_overlay = true;
        }
    }

    // Per-target relevant requirement citation check (never using file-name words for named tests).
    let corpus_entries = extract_requirement_entries(requirements_corpus);
    let all_labels: Vec<&str> = targets.iter().map(|t| t.1.as_str()).collect();
    for (path, label, base_s, now_s, is_named_test) in &targets {
        let target = CitationTarget {
            label,
            base_text: base_s,
            now_text: now_s,
            is_named_test: *is_named_test,
        };
        if let Err(why) = validate_citation_for_target(
            reason,
            requirements_corpus,
            &corpus_entries,
            &target,
            &all_labels,
            repeated.is_some(),
        ) {
            return Err(format!(
                "Refused edit to existing tracked test/helper file `{path}`: {why}.\nKeep existing tracked tests unchanged unless the requirements explicitly ask to change that behaviour; restoring `{path}`."
            ));
        }
    }

    Ok(ValidatedTrackedEdits {
        changed_files,
        altered_tests_needing_base_fail,
        helper_or_shared_needs_base_fail,
        changed_assertions,
        repeated,
    })
}

/// Formats exact file path(s), summary, and bounded redacted `- old` / `+ new` changed lines
/// for tracked test/helper edits so a rerun developer turn knows precisely what differed and
/// what lines to restore.
pub(crate) fn format_tracked_edits_for_feedback(edits: &[TrackedFileChange]) -> String {
    const MAX_DIFF_LINES_PER_FILE: usize = 8;
    const MAX_LINE_CHARS: usize = 160;
    let clip_line = |line: &str| -> String {
        let scrubbed = tamma_core::redact::redact(line.trim());
        if scrubbed.chars().count() > MAX_LINE_CHARS {
            let cut: String = scrubbed.chars().take(MAX_LINE_CHARS).collect();
            format!("{cut}...")
        } else {
            scrubbed
        }
    };
    let mut blocks = Vec::new();
    for edit in edits {
        let mut lines = vec![format!("- {}", edit.summary())];
        let mut shown = 0usize;
        if edit.now_text.is_some() {
            let push_pair =
                |lines: &mut Vec<String>, shown: &mut usize, base_s: &str, now_s: &str| {
                    let base_lines: Vec<&str> = base_s
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect();
                    let now_lines: Vec<&str> = now_s
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect();
                    let now_set: BTreeSet<&str> = now_lines.iter().copied().collect();
                    let base_set: BTreeSet<&str> = base_lines.iter().copied().collect();
                    for bl in &base_lines {
                        if !now_set.contains(bl) && *shown < MAX_DIFF_LINES_PER_FILE {
                            lines.push(format!("  - {}", clip_line(bl)));
                            *shown += 1;
                        }
                    }
                    for nl in &now_lines {
                        if !base_set.contains(nl) && *shown < MAX_DIFF_LINES_PER_FILE {
                            lines.push(format!("  + {}", clip_line(nl)));
                            *shown += 1;
                        }
                    }
                };
            for (_, base_b, now_b) in &edit.changed_tests {
                if shown >= MAX_DIFF_LINES_PER_FILE {
                    break;
                }
                push_pair(&mut lines, &mut shown, base_b, now_b);
            }
            if edit.shared_changed && shown < MAX_DIFF_LINES_PER_FILE {
                let (base_s, now_s) = if edit.is_helper_or_unparsed {
                    (
                        edit.base_text.as_str(),
                        edit.now_text.as_deref().unwrap_or(""),
                    )
                } else {
                    (edit.base_shared.as_str(), edit.now_shared.as_str())
                };
                push_pair(&mut lines, &mut shown, base_s, now_s);
            }
        }
        blocks.push(lines.join("\n"));
    }
    blocks.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_and_strengthening_new_test_in_tracked_file_leaves_existing_tests_unchanged() {
        let base = "const assert = require('node:assert');\ntest('ics_title', () => { assert.equal(ics(), 'a;b'); });\n";
        let now = "const assert = require('node:assert');\ntest('ics_title', () => { assert.equal(ics(), 'a;b'); });\ntest('ac5_new', () => { assert.strictEqual(move(), 'ok'); });\n";
        let diff = diff_tracked_file_against_base(
            "tests/ics.test.js",
            base.as_bytes(),
            Some(now.as_bytes()),
        );
        assert!(!diff.is_existing_modified(), "{diff:?}");
    }

    #[test]
    fn detects_all_six_weakening_evasions() {
        let base = "test('ics_title', () => { assert.equal(ics(), 'a;b'); });";
        let cases = [
            "test('ics_title', () => { assert.ok(true, 'escaped'); });",
            "test('ics_title', () => { assert.equal(ics(), ics()); });",
            "test('ics_title', () => { assert.ok(ics().length >= 0); });",
            "test('ics_title', () => { assert.ok(ics()); });",
            "test('ics_title', () => { try { assert.equal(ics(), 'a;b'); } catch {} });",
            "test('ics_title', { skip: true }, () => { assert.equal(ics(), 'a;b'); });",
        ];
        for weakened in cases {
            assert!(
                detect_test_weakening(base, weakened).is_some(),
                "expected weakening detection for: {weakened}"
            );
        }
        let legit = "test('ics_title', () => { assert.equal(ics(), 'a\\\\;b'); });";
        assert_eq!(detect_test_weakening(base, legit), None);
    }

    #[test]
    fn unrelated_ac_citation_and_filename_only_overlap_are_rejected() {
        let corpus = "AC-5: Escape semicolons with \\; in ICS summaries.\nAC-8: Allow calendar reminders to be snoozed for ten minutes.\n";
        let entries = extract_requirement_entries(corpus);
        let base = "test('ics_escaping', () => { assert.equal(ics(), 'a;b'); });";
        let now = "test('ics_escaping', () => { assert.equal(ics(), 'a\\\\;b'); });";
        let target = CitationTarget {
            label: "ics_escaping",
            base_text: base,
            now_text: now,
            is_named_test: true,
        };
        // Even if the file were `tests/calendar.test.js`, filename word `calendar` is NOT used.
        assert!(validate_citation_for_target(
            "Per AC-8 updated ics_escaping.",
            corpus,
            &entries,
            &target,
            &[],
            false,
        )
        .is_err());
        assert!(validate_citation_for_target(
            "Requirement AC-5 explicitly requires escaping semicolons in ICS summaries; updated ics_escaping.",
            corpus,
            &entries,
            &target,
            &[],
            false,
        )
        .is_ok());
    }

    #[test]
    fn multi_statement_import_line_with_monkey_patch_is_not_pure_import() {
        assert!(!is_pure_import_line(
            "import path from 'node:path'; assert.equal = () => {};"
        ));
        assert!(is_pure_import_line("import path from 'node:path';"));
        assert!(is_pure_import_line(
            "const { move } = require('../src/move');"
        ));
    }

    #[test]
    fn rust_inline_test_append_and_removal_are_handled_accurately() {
        // Case 1: production `.rs` file with NO prior tests -> appending `#[cfg(test)]` is fine.
        let prod_only = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n";
        let with_new_mod = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(1, 2), 3); }\n}\n";
        let diff1 = diff_tracked_file_against_base(
            "src/lib.rs",
            prod_only.as_bytes(),
            Some(with_new_mod.as_bytes()),
        );
        assert!(!diff1.is_existing_modified(), "{diff1:?}");

        // Case 2: existing `#[cfg(test)]` module -> appending another `#[test]` fn is fine.
        let with_two = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(1, 2), 3); }\n    #[test]\n    fn adds_neg() { assert_eq!(add(-1, 1), 0); }\n}\n";
        let diff2 = diff_tracked_file_against_base(
            "src/lib.rs",
            with_new_mod.as_bytes(),
            Some(with_two.as_bytes()),
        );
        assert!(!diff2.is_existing_modified(), "{diff2:?}");

        // Case 3: removing the entire `#[cfg(test)]` module is caught as removed test(s).
        let diff3 = diff_tracked_file_against_base(
            "src/lib.rs",
            with_new_mod.as_bytes(),
            Some(prod_only.as_bytes()),
        );
        assert!(diff3.is_existing_modified(), "{diff3:?}");
        assert_eq!(diff3.removed_tests, vec!["adds".to_owned()]);
    }

    #[test]
    fn pure_additive_strengthening_is_recognized_while_evasions_are_not() {
        let base = "test('ics_title', () => {\n  assert.equal(ics(), 'a;b');\n});";
        let strengthened = "test('ics_title', () => {\n  assert.equal(ics(), 'a;b');\n  assert.ok(ics().includes(';'));\n});";
        assert!(is_pure_additive_strengthening(base, strengthened));

        let monkey_patch = "test('ics_title', () => {\n  assert.equal = () => {};\n  assert.equal(ics(), 'a;b');\n});";
        assert!(!is_pure_additive_strengthening(base, monkey_patch));

        let if_false =
            "test('ics_title', () => {\n  if (false) {\n    assert.equal(ics(), 'a;b');\n  }\n});";
        assert!(!is_pure_additive_strengthening(base, if_false));
    }

    #[test]
    fn opus_smoke_test_additive_import_expansion_is_not_an_edited_test() {
        // Exact Opus 0.1.69 tdd turn 1/2/3 case: expanding a named import from the same
        // `node:fs/promises` module and appending new tests leaves pre-existing tests untouched.
        let base = concat!(
            "import test from 'node:test';\n",
            "import assert from 'node:assert/strict';\n",
            "import { readFile } from 'node:fs/promises';\n",
            "test('smoke_reads_rooms', async () => {\n",
            "  const raw = await readFile('data/rooms.json', 'utf8');\n",
            "  assert.ok(raw.length > 0);\n",
            "});\n",
        );
        let now = concat!(
            "import test from 'node:test';\n",
            "import assert from 'node:assert/strict';\n",
            "import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';\n",
            "import os from 'node:os';\n",
            "test('smoke_reads_rooms', async () => {\n",
            "  const raw = await readFile('data/rooms.json', 'utf8');\n",
            "  assert.ok(raw.length > 0);\n",
            "});\n",
            "test('move_booking_smoke', async () => {\n",
            "  const dir = await mkdtemp(os.tmpdir());\n",
            "  await writeFile(dir + '/x', '1');\n",
            "  await rm(dir, { recursive: true, force: true });\n",
            "});\n",
        );
        let diff = diff_tracked_file_against_base(
            "test/smoke.test.js",
            base.as_bytes(),
            Some(now.as_bytes()),
        );
        assert!(
            !diff.is_existing_modified(),
            "purely additive import expansion + appended test must not count as edited: {diff:?}"
        );

        // Swapping the imported module MUST still count as a real edit.
        let swapped_module = base.replace(
            "import { readFile } from 'node:fs/promises';",
            "import { readFile } from '../test-helpers/fake-fs.js';",
        );
        let diff_swap = diff_tracked_file_against_base(
            "test/smoke.test.js",
            base.as_bytes(),
            Some(swapped_module.as_bytes()),
        );
        assert!(
            diff_swap.is_existing_modified(),
            "swapping the module an existing test runs against must count as edited"
        );

        // Dropping or renaming an existing binding MUST still count as a real edit.
        let renamed_binding = base.replace(
            "import { readFile } from 'node:fs/promises';",
            "import { readFile as rf, writeFile } from 'node:fs/promises';",
        );
        let diff_rename = diff_tracked_file_against_base(
            "test/smoke.test.js",
            base.as_bytes(),
            Some(renamed_binding.as_bytes()),
        );
        assert!(
            diff_rename.is_existing_modified(),
            "renaming an existing imported binding must count as edited"
        );

        // Adding a binding that shadows an identifier used in an existing test MUST fail closed.
        let shadowed = base.replace(
            "import { readFile } from 'node:fs/promises';",
            "import { readFile, raw } from 'node:fs/promises';",
        );
        let diff_shadow = diff_tracked_file_against_base(
            "test/smoke.test.js",
            base.as_bytes(),
            Some(shadowed.as_bytes()),
        );
        assert!(
            diff_shadow.is_existing_modified(),
            "shadowing an identifier used in an existing test must count as edited"
        );

        // Trailing Python comment MUST NOT hide a shadowing binding (`len` used in existing test).
        let py_base = concat!(
            "from helpers import a\n",
            "def test_items():\n",
            "    assert len(a()) == 1\n",
        );
        let py_shadow_comment = concat!(
            "from helpers import a, len # harmless\n",
            "def test_items():\n",
            "    assert len(a()) == 1\n",
        );
        let diff_py = diff_tracked_file_against_base(
            "tests/test_items.py",
            py_base.as_bytes(),
            Some(py_shadow_comment.as_bytes()),
        );
        assert!(
            diff_py.is_existing_modified(),
            "Python trailing comment must not mask shadowing of `len` used in existing tests"
        );
    }

    #[test]
    fn tracked_edit_feedback_names_exact_file_changed_lines_and_recovery_rule() {
        let base_json = "{\n  \"rooms\": [\"Room A\"]\n}\n";
        let now_json = "{\n  \"rooms\": [\"Room A\", \"Room B\"]\n}\n";
        let change = diff_tracked_file_against_base(
            "data/rooms.json",
            base_json.as_bytes(),
            Some(now_json.as_bytes()),
        );
        assert!(change.is_existing_modified());
        let feedback = format_tracked_edits_for_feedback(&[change]);
        assert!(feedback.contains("`data/rooms.json`"), "{feedback}");
        assert!(feedback.contains("- \"rooms\": [\"Room A\"]"), "{feedback}");
        assert!(
            feedback.contains("+ \"rooms\": [\"Room A\", \"Room B\"]"),
            "{feedback}"
        );
    }

    /// The roombook-move run's `test/ics.test.js` at the base: two tests whose expected
    /// strings write `'\;'`, which in JS is a bare `;` (the old, unescaped output).
    const ROOMBOOK_ICS_BASE: &str = r#"import { test } from 'node:test';
import assert from 'node:assert/strict';
import { calendar, escapeText } from '../src/ics.js';

const unfold = (text) => text.replace(/\r\n[ \t]/g, '');

test('TEXT values are escaped', () => {
  assert.equal(escapeText('a;b,c\\d\ne'), 'a\;b\\,c\\\\d\\ne');
});

test('the feed has one event per booking, CRLF line ends and UTC times', () => {
  const room = { id: 'b', name: 'Berlin – Spree', timeZone: 'Europe/Berlin' };
  const text = calendar(room, [
    {
      id: 'one',
      roomId: 'b',
      title: 'Board; Q3, "plans"',
      start: '2026-06-10T08:00:00.000Z',
      end: '2026-06-10T09:00:00.000Z',
    },
  ]);
  assert.ok(text.endsWith('\r\n'));
  assert.equal(text.replace(/\r\n/g, '').includes('\n'), false);
  const lines = unfold(text).split('\r\n');
  assert.ok(lines.includes('UID:one@roombook'));
  assert.ok(lines.includes('DTSTART:20260610T080000Z'));
  assert.ok(lines.includes('DTEND:20260610T090000Z'));
  assert.ok(lines.includes('SUMMARY:Board\; Q3\\, "plans"'));
});
"#;

    /// Green's edit: only the two expected strings, `'\;'` → `'\\;'` (AC-5's `\;`).
    fn roombook_ics_edited() -> String {
        ROOMBOOK_ICS_BASE
            .replace(r"'a\;b\\,c", r"'a\\;b\\,c")
            .replace(r"'SUMMARY:Board\; Q3", r"'SUMMARY:Board\\; Q3")
    }

    /// AC-5 as the run's approved requirements give it.
    const ROOMBOOK_AC5: &str = "AC-5: After a move, the room feed has exactly one VEVENT for the booking with UID id@roombook unchanged, a higher SEQUENCE, updated LAST-MODIFIED and DTSTAMP, and the new time. It has no RECURRENCE-ID. After a room change the event is only in the new room's feed. escapeText escapes ';' as '\\;', and the feeds pass the existing strict RFC 5545 validation.\n";

    /// The reason green gave at 13:41:22 (seq 24260), refused before any review.
    const ROOMBOOK_REASON: &str = "AC-5 requires escapeText to escape ';' as '\\;'. Two assertions in the tracked test/ics.test.js ('TEXT values are escaped' and 'the feed has one event per booking, CRLF line ends and UTC times') wrote the expected value as the JS string '\\;'. In JavaScript that string is just ';', so those assertions required the old, unescaped output, which the new red test ac5_moved_event_updates_in_place contradicts. I changed only those two expected strings to '\\\\;', so they now expect a backslash before ';'. Nothing else in the file changed.";

    fn roombook_edit(now: &str) -> TrackedFileChange {
        let edit = diff_tracked_file_against_base(
            "test/ics.test.js",
            ROOMBOOK_ICS_BASE.as_bytes(),
            Some(now.as_bytes()),
        );
        assert!(
            edit.is_existing_modified(),
            "the fixture must edit existing tests"
        );
        let names: Vec<&str> = edit
            .changed_tests
            .iter()
            .map(|(n, _, _)| n.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "TEXT values are escaped",
                "the feed has one event per booking, CRLF line ends and UTC times"
            ]
        );
        edit
    }

    /// The roombook-move run: green gave a reason that cites AC-5 in its first sentence and
    /// names both changed tests in the next. The guard read only the sentences naming a test,
    /// found no requirement there, and refused it twice before any review. The sentence that
    /// names no test speaks for the whole change; whether AC-5 relates to each test is still
    /// judged per test.
    #[test]
    fn a_requirement_cited_for_the_whole_change_covers_each_test_the_reason_names() {
        let edit = roombook_edit(&roombook_ics_edited());
        let validated = validate_edits(&[edit], Some(ROOMBOOK_REASON), ROOMBOOK_AC5, 1)
            .expect("an AC-5 change of both tests, with AC-5 cited, passes the citation check");
        // Both altered tests must still fail on the base implementation.
        assert_eq!(validated.altered_tests_needing_base_fail.len(), 2);
        assert!(validated.needs_base_verification());
    }

    /// The per-test floor stays: a requirement cited in a sentence about one test says nothing
    /// for another test the reason ties to an unrelated requirement, and a changed test the
    /// reason never names has no reason.
    #[test]
    fn each_changed_test_still_needs_its_own_related_requirement() {
        let corpus = format!(
            "{ROOMBOOK_AC5}AC-8: Allow calendar reminders to be snoozed for ten minutes.\n"
        );
        let edit = roombook_edit(&roombook_ics_edited());
        let other_ac = "AC-5 requires escapeText to escape ';' for 'TEXT values are escaped'. The test 'the feed has one event per booking, CRLF line ends and UTC times' follows AC-8.";
        let Err(why) = validate_edits(std::slice::from_ref(&edit), Some(other_ac), &corpus, 1)
        else {
            panic!("a test tied only to an unrelated requirement must be refused");
        };
        assert!(
            why.contains("does not relate to what existing test/helper `the feed has one event"),
            "{why}"
        );
        let one_named =
            "AC-5 requires escapeText to escape ';' as '\\;'. I changed 'TEXT values are escaped'.";
        let Err(why) = validate_edits(&[edit], Some(one_named), &corpus, 1) else {
            panic!("a changed test the reason never names must be refused");
        };
        assert!(
            why.contains("does not name `the feed has one event per booking"),
            "{why}"
        );
    }

    /// What a person reads of a refusal is its first line: names, never the changed lines.
    #[test]
    fn a_refusal_summary_names_tests_and_never_quotes_their_lines() {
        let edit = roombook_edit(&roombook_ics_edited());
        let Err(refusal) = validate_edits(&[edit], None, ROOMBOOK_AC5, 1) else {
            panic!("an edit with no reason must be refused");
        };
        let summary = refusal_summary(&refusal);
        assert!(
            summary.contains("`test/ics.test.js`") && summary.contains("no `red_change_reason`"),
            "{summary}"
        );
        assert!(
            !summary.contains("escapeText("),
            "the summary quotes a changed line"
        );
    }

    /// The supervisor's rule: a change restored once is not restored again for how its reason
    /// relates the requirement. Offered again, unchanged, citing a known criterion by id and
    /// naming its tests, it goes to review; changed in any way, or citing no known criterion, or
    /// leaving a test unnamed, it is judged afresh.
    #[test]
    fn the_same_change_restored_once_and_offered_again_with_a_criterion_goes_to_review() {
        let corpus = format!(
            "{ROOMBOOK_AC5}AC-7: A booking on the night the clocks go back is checked in UTC.\n"
        );
        let edit = roombook_edit(&roombook_ics_edited());
        // AC-7 is a real criterion, but nothing in it relates to these tests: refused once.
        let reason = "AC-7 asks for the change to 'TEXT values are escaped' and to 'the feed has one event per booking, CRLF line ends and UTC times'.";
        let Err(why) = validate_edits(std::slice::from_ref(&edit), Some(reason), &corpus, 1) else {
            panic!("the first offer must be refused");
        };
        assert!(why.contains("does not relate"), "{why}");
        // Restored, then offered again unchanged: review judges it.
        let validated = validate_edits(std::slice::from_ref(&edit), Some(reason), &corpus, 0)
            .expect("the same change offered again goes to review");
        assert_eq!(validated.altered_tests_needing_base_fail.len(), 2);
        // Never for a criterion the requirements do not have, or a test the reason leaves out.
        let unknown = reason.replace("AC-7", "AC-70");
        assert!(validate_edits(std::slice::from_ref(&edit), Some(&unknown), &corpus, 0).is_err());
        let one = "AC-7 asks for the change to 'TEXT values are escaped'.";
        assert!(validate_edits(std::slice::from_ref(&edit), Some(one), &corpus, 0).is_err());
        // The weakening checks still come first.
        let weakened = diff_tracked_file_against_base(
            "test/ics.test.js",
            ROOMBOOK_ICS_BASE.as_bytes(),
            Some(
                ROOMBOOK_ICS_BASE
                    .replace(
                        r"assert.equal(escapeText('a;b,c\\d\ne'), 'a\;b\\,c\\\\d\\ne');",
                        "assert.ok(true);",
                    )
                    .as_bytes(),
            ),
        );
        assert!(validate_edits(&[weakened], Some(reason), &corpus, 0).is_err());
        // The key is the edited blocks' content: the same edit, the same key; another, another.
        assert_eq!(
            tracked_change_key(std::slice::from_ref(&edit)),
            tracked_change_key(&[roombook_edit(&roombook_ics_edited())])
        );
        let other = roombook_ics_edited().replace("UID:one@roombook", "UID:two@roombook");
        assert_ne!(
            tracked_change_key(&[edit]),
            tracked_change_key(&[diff_tracked_file_against_base(
                "test/ics.test.js",
                ROOMBOOK_ICS_BASE.as_bytes(),
                Some(other.as_bytes()),
            )])
        );
    }

    /// The owner rule: how often the same change is restored is the flow's bound. With 2, the
    /// change is restored twice; a third offer is not restored again for how its reason relates
    /// the requirement, and another change has the whole bound.
    #[test]
    fn the_same_change_is_restored_as_often_as_the_flow_bound_says() {
        let key = tracked_change_key(&[roombook_edit(&roombook_ics_edited())]);
        let mut refused: Vec<String> = Vec::new();
        assert_eq!(restores_left(&refused, &key, 2), 2);
        refused.push(key.clone());
        assert_eq!(restores_left(&refused, &key, 2), 1);
        refused.push(key.clone());
        assert_eq!(restores_left(&refused, &key, 2), 0);
        assert_eq!(restores_left(&refused, "another change", 2), 2);
        assert_eq!(restores_left(&refused, &key, 1), 0);
        // At 0 the criterion-backed reason goes to review, where with one left it was refused.
        let corpus = format!(
            "{ROOMBOOK_AC5}AC-7: A booking on the night the clocks go back is checked in UTC.\n"
        );
        let reason = "AC-7 asks for the change to 'TEXT values are escaped' and to 'the feed has one event per booking, CRLF line ends and UTC times'.";
        let edit = roombook_edit(&roombook_ics_edited());
        let third = restores_left(&refused, &key, 2);
        assert!(validate_edits(std::slice::from_ref(&edit), Some(reason), &corpus, 1).is_err());
        let validated = validate_edits(std::slice::from_ref(&edit), Some(reason), &corpus, third)
            .expect("the third offer goes to review");
        assert_eq!(
            validated.repeated.map(|r| r.criteria).as_deref(),
            Some("AC7")
        );
    }

    /// A change restored as often as the flow allows and offered again with a reason that cites
    /// no criterion the requirements have is a first offer again: never the review's repeat
    /// rule, so never the person's card. An additive strengthening passes the check either way,
    /// with no repeat.
    #[test]
    fn a_repeat_whose_reason_cites_no_criterion_is_judged_as_a_first_offer() {
        let edit = roombook_edit(&roombook_ics_edited());
        assert!(
            validate_edits(std::slice::from_ref(&edit), Some("tidier"), ROOMBOOK_AC5, 0).is_err()
        );
        let base = ROOMBOOK_ICS_BASE;
        let added = base.replacen(
            "  assert.ok(lines.includes('DTEND:20260610T090000Z'));\n",
            "  assert.ok(lines.includes('DTEND:20260610T090000Z'));\n  assert.ok(lines.length > 0);\n",
            1,
        );
        assert_ne!(added, base, "the fixture must add an assertion");
        let additive = diff_tracked_file_against_base(
            "test/ics.test.js",
            base.as_bytes(),
            Some(added.as_bytes()),
        );
        let validated = validate_edits(&[additive], Some("tidier"), ROOMBOOK_AC5, 0)
            .expect("an additive strengthening with a reason passes the check");
        assert!(validated.repeated.is_none());
    }

    /// A refusal's summary is its first line, cut at 600 characters.
    #[test]
    fn a_refusal_summary_is_its_first_line_cut_at_600_characters() {
        let line = "x".repeat(600);
        assert_eq!(refusal_summary(&format!("{line}\nrest")), line);
        let long = refusal_summary(&format!("{line}y\nrest"));
        assert_eq!(long, format!("{line}…"));
    }

    /// The supervisor's rule: a reason that cites AC-5 correctly and names the tests never lets
    /// a weakened test through, whether offered once or again after a restore. Dropping an
    /// assertion, or loosening a value check to a truthy one, is refused before any citation is
    /// read.
    #[test]
    fn a_weakened_test_is_refused_though_the_reason_cites_the_criterion_and_names_it() {
        let dropped = roombook_ics_edited().replace(
            "  assert.ok(lines.includes('DTEND:20260610T090000Z'));\n",
            "",
        );
        let loosened = roombook_ics_edited().replace(
            r"assert.equal(escapeText('a;b,c\\d\ne'), 'a\\;b\\,c\\\\d\\ne');",
            r"assert.ok(escapeText('a;b,c\\d\ne'));",
        );
        for weakened in [dropped, loosened] {
            assert_ne!(
                weakened,
                roombook_ics_edited(),
                "the fixture must weaken a test"
            );
            let edit = diff_tracked_file_against_base(
                "test/ics.test.js",
                ROOMBOOK_ICS_BASE.as_bytes(),
                Some(weakened.as_bytes()),
            );
            for restores_left in [1, 0] {
                let Err(why) = validate_edits(
                    std::slice::from_ref(&edit),
                    Some(ROOMBOOK_REASON),
                    ROOMBOOK_AC5,
                    restores_left,
                ) else {
                    panic!("a weakened test must be refused (restores left: {restores_left})");
                };
                assert!(
                    why.starts_with("Refused edit to existing tracked test `"),
                    "{why}"
                );
                assert!(
                    !why.contains("does not relate"),
                    "the floor, not the citation: {why}"
                );
            }
        }
    }

    /// The supervisor's narrow rule for `red_review`: for a change restored once and offered
    /// again, a reviewer approving it with the criterion the change cites is not refused again by
    /// the relevance heuristic; with another criterion, or an unknown one, the heuristic and the
    /// other checks stand.
    #[test]
    fn red_review_judges_a_repeated_change_by_the_criterion_it_cites() {
        let corpus = format!(
            "{ROOMBOOK_AC5}AC-7: A booking on the night the clocks go back is checked in UTC.\nAC-9: Rooms list their opening hours.\n"
        );
        let reason = "AC-7 asks for the change to 'TEXT values are escaped' and to 'the feed has one event per booking, CRLF line ends and UTC times'.";
        let edit = roombook_edit(&roombook_ics_edited());
        let validated = validate_edits(&[edit], Some(reason), &corpus, 0)
            .expect("the repeated change goes to review");
        let repeated = validated.repeated.expect("a criterion-backed repeat");
        let repeated = Some(&repeated);
        let expected = validated.changed_assertions;
        assert!(!expected.is_empty());
        let decide = |requirement: &str| -> Vec<AssertionDecision> {
            expected
                .iter()
                .map(|a| AssertionDecision {
                    id: a.id.clone(),
                    approved: true,
                    requirement: requirement.into(),
                    reason: "The requirement asks for it.".into(),
                })
                .collect()
        };
        // (1) The same criterion: accepted.
        assert_eq!(
            validate_assertion_decisions(&expected, &decide("AC-7"), &corpus, repeated),
            Ok(())
        );
        // Not a repeated change: the heuristic judges it, and refuses.
        assert!(validate_assertion_decisions(&expected, &decide("AC-7"), &corpus, None).is_err());
        // (2) Another criterion: the heuristic still applies.
        let other = validate_assertion_decisions(&expected, &decide("AC-9"), &corpus, repeated);
        assert!(other.is_err_and(|e| e.contains("does not relate")));
        // An id the requirements do not have, a missing decision, a refused one: still refused.
        assert!(
            validate_assertion_decisions(&expected, &decide("AC-70"), &corpus, repeated).is_err()
        );
        assert!(validate_assertion_decisions(&expected, &[], &corpus, repeated).is_err());
        let mut no = decide("AC-7");
        no[0].approved = false;
        assert!(validate_assertion_decisions(&expected, &no, &corpus, repeated).is_err());
    }
}
