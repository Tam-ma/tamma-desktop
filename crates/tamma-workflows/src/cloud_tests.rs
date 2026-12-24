//! The existing-test guard of a Tamma AI run (#1176): the project's own tests and test helpers
//! in the run's worktree, compared with the commit the run started from.
//!
//! **The base** is what Tamma recorded, never the worktree's `HEAD`: an agent may commit, amend,
//! reset or switch branches, and a base read from `HEAD` would then hold its own edit
//! ([`tamma_git::Workspace::effective_base`]). It is the commit the worktree was made from, or
//! the newest base-branch commit Tamma's own sync merged. Both are in the worktree registry, so
//! a restart changes nothing here.
//!
//! **What is compared** is both the files on disk (what the checks run) and the tree a commit of
//! the worktree records (what ships). A test change the test-first coding run's `red_review`
//! approved is accepted, at exactly the content it approved, when that review saw the whole
//! change: the coding run started from the compared version of the file, or from one an earlier
//! approval that counts gave it ([`approved_version`]).
//!
//! **A refused test file is put back** from the base, or from its approved version, after the
//! whole worktree was kept as a pinned checkpoint. Left as they are, still refused:
//! * a file outside the test folders (a source file with tests inside it, a module tests
//!   import): putting it back could undo product code;
//! * a file the base branch itself changed since the recorded base, in a commit `HEAD` holds:
//!   putting it back would undo that change. A sync of Tamma's that finds the commit on the
//!   branch the run lands on records it, and the base branch's version is then accepted. That
//!   is the remote's branch as just fetched, or the local one when the work lands there
//!   ([`tamma_git::LandsOn`]). What a sync merges it always records, so it never leaves a run
//!   refused for the base branch's own change. One exception: two versions of the base branch
//!   that parted and cannot be merged into one commit, because they conflict or because git is
//!   older than 2.38 (then any two that parted). The sync records the newest alone, and what
//!   only the other one changed stays refused until the person brings the two together.
//!
//! **An older version of a test the base branch changed** is refused too, although it is the
//! recorded base's: with the newer one in a commit `HEAD` holds, it would undo that change. So is
//! an edit of a test only that newer commit has. Neither is put back.
//!
//! **When the worktree's protected git settings changed** since it was made (a first `npm install`
//! with husky sets `core.hooksPath`), Tamma's guarded git refuses it. The files on disk are still
//! compared, by reading objects only ([`tamma_git::Workspace::comparison_git`]). Nothing can be
//! kept or committed then, so a refused edit stays where it is for the agent to undo.
//!
//! The comparison and the restore are the coding runs' own (`devruns::tracked_guard`). Nothing here
//! goes to the server: the caller sends a closed code, and names stay on this computer.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use crate::devruns::store;
use crate::devruns::tracked_guard::{self, BaselineEntry, TrackedFileChange};
use crate::devruns::trusted;
use crate::engine::{existing_checkout, WorkflowRow};
use crate::Workflows;

/// Turn id prefix of the checkpoint kept before refused files are put back.
const KEPT_TURN: &str = "refused-tests-";

/// The most of the refused edits' summary a turn is given.
const MAX_DETAIL: usize = 4_000;

/// The commit a Tamma AI run's tests are compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestsBase {
    /// Tamma manages no worktrees here, so no change of this run can be committed or delivered.
    Unmanaged,
    /// The recorded base commit.
    Commit(String),
    /// Worktrees are managed, and there is no recorded base, or its commit is gone. The text
    /// stays here.
    Missing(String),
    /// The worktree has a record, and it could not be compared with it. The text stays here.
    Unreadable(String),
}

/// What [`Workflows::guard_cloud_tests`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestGuard {
    /// See [`TestsBase::Unmanaged`].
    Unmanaged,
    /// Every existing test is as in the base, or as approved. `tree` is what a commit of the
    /// worktree records, and what was checked; `None` when no complete snapshot can be taken
    /// (then nothing can be committed either).
    Unchanged { base: String, tree: Option<String> },
    /// Existing tests were changed or removed.
    Refused(RefusedTests),
    /// See [`TestsBase::Missing`]: nothing can be compared, so nothing passes.
    NoBase(String),
    /// The comparison could not run. The text stays here.
    Unavailable(String),
}

/// The refused edits of existing tests. All of it stays on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedTests {
    /// Each file and what changed in it.
    pub detail: String,
    /// The files put back.
    pub restored: Vec<String>,
    /// The files still edited: Tamma could not put them back, or left them to the agent.
    pub left: Vec<String>,
    /// The files that hold the base branch's own newer version, from a commit Tamma did not
    /// record. Nobody should undo those.
    pub upstream: Vec<String>,
    /// Like `upstream`, from commits of the base branch that parted from the recorded base: a
    /// sync alone does not accept them.
    pub parted: Vec<String>,
    /// The checkpoint that holds the worktree as it was, when files were put back.
    pub kept: Option<String>,
}

impl RefusedTests {
    /// What the next writing turn (and a repairer) is told.
    pub fn agent_note(&self) -> String {
        let mut out = String::from(
            "Tamma refused an edit of tests or test helpers the project already had. Leave \
existing tests as they are and make the code pass them; put new checks in new tests.",
        );
        if !self.restored.is_empty() {
            out.push_str("\nTamma put these files back as they were: ");
            out.push_str(&self.restored.join(", "));
        }
        if !self.left.is_empty() {
            out.push_str("\nStill edited, and refused until you undo the test change yourself (where the base branch has a \
newer version, bring that one back): ");
            out.push_str(&self.left.join(", "));
        }
        if !self.upstream.is_empty() {
            out.push_str(
                "\nThese hold the base branch's newer version. Leave them as they are: they are \
accepted once Tamma itself has synced this branch with the base branch and found them there: ",
            );
            out.push_str(&self.upstream.join(", "));
        }
        if !self.parted.is_empty() {
            out.push_str(
                "\nThese hold a version from commits of the base branch that went another way \
than the ones Tamma compares with. Leave them as they are. The person has to push the local \
commits of the base branch, or merge the remote's branch into the local one. Tamma's next sync \
then accepts them: ",
            );
            out.push_str(&self.parted.join(", "));
        }
        out.push_str("\nWhat was refused: ");
        out.extend(self.detail.chars().take(MAX_DETAIL));
        out
    }

    /// What the person can read on this computer: the note, and where the edit was kept.
    pub fn local_detail(&self) -> String {
        match &self.kept {
            Some(id) => format!(
                "{}\nThe worktree as it was before is kept as refs/tamma/cp/{id}/before.",
                self.agent_note()
            ),
            None => self.agent_note(),
        }
    }
}

/// One run's worktree, ready to compare.
struct Compared<'a> {
    ws: &'a tamma_git::Workspace,
    rec: tamma_git::WorktreeRecord,
    git: tamma_git::Git,
    root: std::path::PathBuf,
    base: String,
    /// Whether `git` is the guarded one. If not, it may only read objects by id.
    guarded: bool,
}

/// Why there is nothing to compare with.
enum NoCompare {
    /// See [`TestsBase::Missing`].
    Missing(String),
    /// See [`TestsBase::Unreadable`].
    Unreadable(String),
}

/// The approved versions of each test file, oldest first.
type Approved = BTreeMap<String, Vec<Approval>>;

/// A version of a test file a coding run's review approved, and where that coding run started.
struct Approval {
    /// The file's content (`None`: deleted).
    blob: Option<String>,
    /// The commit the coding run started from.
    run_base: Option<String>,
    /// The file as it was on disk then, when it differed from that commit.
    before: Option<(String, Option<String>)>,
    /// Whether that record of the files on disk is incomplete.
    before_unknown: bool,
}

impl Workflows {
    /// The commit this run's tests are compared with, read before a turn that may edit them.
    pub fn cloud_tests_base(&self, wf: &WorkflowRow) -> TestsBase {
        match self.compared(wf) {
            Ok(Some(c)) => TestsBase::Commit(c.base),
            Ok(None) => TestsBase::Unmanaged,
            Err(NoCompare::Missing(why)) => TestsBase::Missing(why),
            Err(NoCompare::Unreadable(why)) => TestsBase::Unreadable(why),
        }
    }

    /// Compares the run's existing tests and test helpers with its base. Refused files are kept
    /// in a checkpoint, then put back. See the module docs.
    pub fn guard_cloud_tests(&self, wf: &WorkflowRow) -> TestGuard {
        let c = match self.compared(wf) {
            Ok(Some(c)) => c,
            Ok(None) => return TestGuard::Unmanaged,
            Err(NoCompare::Missing(why)) => return TestGuard::NoBase(why),
            Err(NoCompare::Unreadable(why)) => return TestGuard::Unavailable(why),
        };
        let approved = match self.approved_tests(wf) {
            Ok(a) => a,
            Err(e) => return TestGuard::Unavailable(e.to_string()),
        };
        // An earlier guard that stopped halfway left its checkpoint open, and an open one
        // refuses every later commit. Without the guarded git there is no commit, and the
        // next guard that has it ends the checkpoint.
        for cp in c.ws.checkpoints(&c.rec.worktree_id) {
            if c.guarded && cp.after.is_none() && cp.turn_id.starts_with(KEPT_TURN) {
                if let Err(e) = c.ws.checkpoint_end(&cp.checkpoint_id) {
                    return TestGuard::Unavailable(e.to_string());
                }
            }
        }
        let tree = c.guarded.then(|| self.cloud_checkout_tree(wf)).flatten();
        let found = match find(&c, &approved, tree.as_deref()) {
            Ok(f) => f,
            Err(why) => return TestGuard::Unavailable(why),
        };
        if found.edits.is_empty() {
            return TestGuard::Unchanged { base: c.base, tree };
        }
        TestGuard::Refused(put_back(&c, wf, &found))
    }

    fn compared(&self, wf: &WorkflowRow) -> std::result::Result<Option<Compared<'_>>, NoCompare> {
        let Some(ws) = self.cfg.ports.workspace.as_ref() else {
            return Ok(None);
        };
        let rec = existing_checkout(ws, wf)
            .map_err(|e| NoCompare::Missing(e.to_string()))?
            .ok_or_else(|| NoCompare::Missing("this run has no recorded worktree".into()))?;
        // From here the run has a recorded base: a read that fails does not mean there is none.
        let unreadable = |e: tamma_git::GitError| NoCompare::Unreadable(e.to_string());
        let root = ws.active_path(&rec.worktree_id).map_err(unreadable)?;
        let (git, guarded) = ws.comparison_git(&rec).map_err(unreadable)?;
        let base = ws.effective_base_with(&git, &rec).map_err(unreadable)?;
        let there = tamma_git::runner::is_full_oid(&base)
            && git
                .cmd(&root)
                .args(["cat-file", "-e", &format!("{base}^{{commit}}")])
                .run_allow_fail()
                .map_err(unreadable)?
                .success();
        if !there {
            return Err(NoCompare::Missing(
                "the recorded base commit of this run's worktree is not in the repository".into(),
            ));
        }
        Ok(Some(Compared {
            ws,
            rec,
            git,
            root,
            base,
            guarded,
        }))
    }

    /// Every version of a test file the coding runs of this work run approved, oldest first.
    fn approved_tests(&self, wf: &WorkflowRow) -> crate::error::Result<Approved> {
        let runs = self.read(|c| store::facts_of_work(c, &wf.workflow_id))?;
        let mut out = Approved::new();
        for facts in runs {
            for change in &facts.approved_red_changes {
                let Some(snap) = facts
                    .red_snapshots
                    .iter()
                    .find(|s| s.sha256 == change.sha256)
                else {
                    continue;
                };
                for (path, blob) in &snap.files {
                    let before = facts.base_tracked_snapshot.iter().find(|(p, _)| p == path);
                    out.entry(path.clone()).or_default().push(Approval {
                        blob: blob.clone(),
                        run_base: facts.base_oid.clone(),
                        before: before.cloned(),
                        before_unknown: facts.base_tracked_snapshot_incomplete,
                    });
                }
            }
        }
        Ok(out)
    }
}

/// The existing tests and test helpers of the last few base-branch commits. A commit's never change.
static TESTS_OF_BASE: LazyLock<Mutex<Vec<BaseTests>>> = LazyLock::new(Mutex::default);

/// A base-branch commit, and its test files and helpers.
type BaseTests = (String, Arc<Vec<String>>);

const MAX_BASES: usize = 16;

fn tests_of(c: &Compared<'_>, commit: &str) -> std::result::Result<Arc<Vec<String>>, String> {
    let known = |all: &[BaseTests]| {
        all.iter()
            .find(|(base, _)| base == commit)
            .map(|(_, paths)| paths.clone())
    };
    let lock = || {
        TESTS_OF_BASE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(paths) = known(&lock()) {
        return Ok(paths);
    }
    let (paths, _) =
        tracked_guard::base_tracked_test_and_helper_files(Some(&c.git), &c.root, commit, &[], &[])?;
    let paths = Arc::new(paths);
    let mut all = lock();
    if known(&all).is_none() {
        if all.len() >= MAX_BASES {
            all.remove(0);
        }
        all.push((commit.to_owned(), paths.clone()));
    }
    Ok(paths)
}

/// Files and the version each goes back to (`None`: deleted).
type Versions = Vec<(String, Option<String>)>;

/// What [`find`] refuses.
struct Found {
    /// Each refused file, and what changed in it.
    edits: BTreeMap<String, String>,
    /// The approved versions files go back to.
    approved: Versions,
    /// See [`base_branch_changed`]. `None` when the base branch could not be read: then nothing
    /// may be put back.
    newer: Option<BTreeMap<String, Newer>>,
}

/// A test file the base branch changed or added after the recorded base, in a commit `HEAD`
/// holds.
struct Newer {
    /// Whether the worktree has that newer version.
    same: bool,
    /// Whether that commit parted from the recorded base.
    parted: bool,
    /// What the worktree undoes of it, when the recorded base still has the older version, or
    /// none.
    undone: Option<String>,
}

/// The edits of `paths` since `commit`, or since their version in `snapshot`: on disk, and in
/// the tree a commit of the worktree records.
fn edits_since(
    c: &Compared<'_>,
    commit: &str,
    snapshot: &[(String, Option<String>)],
    tree: Option<&str>,
    paths: &[String],
) -> std::result::Result<Vec<TrackedFileChange>, String> {
    let mut edits = tracked_guard::find_base_tracked_edits(
        Some(&c.git),
        &c.root,
        commit,
        snapshot,
        false,
        paths,
    )?;
    if let Some(tree) = tree {
        for edit in tracked_guard::find_base_tracked_edits_in_tree(
            &c.git, &c.root, commit, snapshot, tree, paths,
        )? {
            if !edits.iter().any(|e| e.path == edit.path) {
                edits.push(edit);
            }
        }
    }
    Ok(edits)
}

/// The edits of `paths` since `commit` that nothing approved, and the approved versions that
/// count there.
fn unapproved(
    c: &Compared<'_>,
    commit: &str,
    approved: &Approved,
    tree: Option<&str>,
    paths: &[String],
) -> std::result::Result<(Vec<TrackedFileChange>, Versions), String> {
    let edits = edits_since(c, commit, &[], tree, paths)?;
    // A file that is as in `commit` needs no approval. Only the others are measured against
    // what was approved.
    let approvals: Versions = edits
        .iter()
        .filter_map(|edit| {
            let blob = approved_version(c, commit, approved.get(&edit.path)?, &edit.path)?;
            // An approved deletion covers a file that is gone, not one written again.
            let applies = blob.is_some() || edit.now_text.is_none();
            applies.then(|| (edit.path.clone(), blob))
        })
        .collect();
    if approvals.is_empty() {
        return Ok((edits, approvals));
    }
    let paths: Vec<String> = edits.into_iter().map(|e| e.path).collect();
    Ok((edits_since(c, commit, &approvals, tree, &paths)?, approvals))
}

fn find(
    c: &Compared<'_>,
    approved: &Approved,
    tree: Option<&str>,
) -> std::result::Result<Found, String> {
    let tracked = tests_of(c, &c.base)?;
    let (edits, approvals) = unapproved(c, &c.base, approved, tree, &tracked)?;
    let mut edits: BTreeMap<String, String> = edits
        .into_iter()
        .map(|e| (e.path.clone(), e.summary()))
        .collect();
    let newer = match base_branch_changed(c, &tracked, approved, tree) {
        Ok(newer) => Some(newer),
        // What is refused already stays refused. Without a refusal, nothing passes unread.
        Err(why) if edits.is_empty() => return Err(why),
        Err(_) => {
            tracing::warn!(code = "base_branch_unreadable", "nothing was put back");
            None
        }
    };
    // The older version of a test the base branch changed passes the comparison with the
    // recorded base, and would undo the base branch's change; a test it added is not in the
    // recorded base at all. An agent can move the refs this is
    // read from, so it only ever adds refusals.
    for (path, file) in newer.iter().flatten() {
        if let Some(undone) = &file.undone {
            edits.insert(path.clone(), undone.clone());
        }
    }
    Ok(Found {
        edits,
        approved: approvals,
        newer,
    })
}

/// The version of `path` the last approval that counts against `commit` gave it (`None`
/// inside: deleted). A review sees the change from where its coding run started, so it says
/// nothing of an edit made before that. An approval counts when its run started from the version
/// `commit` has, or from one an approval that counts gave. When the base branch has another
/// version since, no approval of the older one counts: it would undo that change.
fn approved_version(
    c: &Compared<'_>,
    commit: &str,
    approvals: &[Approval],
    path: &str,
) -> Option<Option<String>> {
    let mut accepted = vec![version_at(c, commit, &[], false, path)];
    let mut last = None;
    for approval in approvals {
        let start = approval.start(c, path);
        if accepted.iter().any(|v| is_no_edit(path, v, &start)) {
            let given = [(path.to_owned(), approval.blob.clone())];
            accepted.push(version_at(c, commit, &given, false, path));
            last = Some(approval.blob.clone());
        }
    }
    last
}

impl Approval {
    /// `path` where the coding run started: the files it found, else its base commit. That is
    /// what its review compared with.
    fn start(&self, c: &Compared<'_>, path: &str) -> BaselineEntry {
        match self.run_base.as_deref() {
            Some(base) => version_at(c, base, self.before.as_slice(), self.before_unknown, path),
            None => BaselineEntry::Unknown,
        }
    }
}

/// `path` as `snapshot` has it, else as `commit` does. `Unknown` when neither can be told.
fn version_at(
    c: &Compared<'_>,
    commit: &str,
    snapshot: &[(String, Option<String>)],
    incomplete: bool,
    path: &str,
) -> BaselineEntry {
    if !tamma_git::runner::is_full_oid(commit) {
        return BaselineEntry::Unknown;
    }
    let Ok(tree) = tracked_guard::ls_tree_base_entries(&c.git, &c.root, commit) else {
        return BaselineEntry::Unknown;
    };
    tracked_guard::baseline_entry_for(
        &c.git,
        &c.root,
        commit,
        snapshot,
        incomplete,
        Some(&tree),
        path,
    )
}

/// Whether this guard would take `now` as no edit of `accepted`: tests added to the file are
/// none.
fn is_no_edit(path: &str, accepted: &BaselineEntry, now: &BaselineEntry) -> bool {
    match (accepted, now) {
        (BaselineEntry::File(accepted), BaselineEntry::File(now)) => {
            !tracked_guard::diff_tracked_file_against_base(path, accepted, Some(now))
                .is_existing_modified()
        }
        (BaselineEntry::Symlink(accepted), BaselineEntry::Symlink(now)) => accepted == now,
        (BaselineEntry::Missing, BaselineEntry::Missing) => true,
        _ => false,
    }
}

fn put_back(c: &Compared<'_>, wf: &WorkflowRow, found: &Found) -> RefusedTests {
    let detail = found
        .edits
        .values()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    let has_newer = |p: &String| found.newer.as_ref().and_then(|newer| newer.get(p));
    let (upstream, refused): (Vec<String>, Vec<String>) = found
        .edits
        .keys()
        .cloned()
        .partition(|p| has_newer(p).is_some_and(|file| file.same));
    let (parted, upstream): (Vec<String>, Vec<String>) = upstream
        .into_iter()
        .partition(|p| has_newer(p).is_some_and(|file| file.parted));
    let nothing_put_back = |left: Vec<String>| RefusedTests {
        detail: detail.clone(),
        restored: Vec::new(),
        left,
        upstream: upstream.clone(),
        parted: parted.clone(),
        kept: None,
    };
    // Without the guarded git no copy can be made and nothing may be written.
    if !c.guarded || found.newer.is_none() {
        return nothing_put_back(refused);
    }
    // A file outside the test folders is refused for the tests inside it, or because tests
    // import it. It can hold product code either way.
    let (mine, left): (Vec<String>, Vec<String>) = refused
        .iter()
        .cloned()
        .partition(|p| trusted::is_test_path(p) && has_newer(p).is_none());
    // A file that is right on disk and was only dropped from the index is not written: it may
    // hold new tests. Only its index entry goes back.
    let (index_only, edited): (Vec<String>, Vec<String>) = mine
        .iter()
        .cloned()
        .partition(|p| already_right(c, found, p));
    let kept = (!edited.is_empty()).then(|| keep(c, wf, &edited)).flatten();
    if !edited.is_empty() && kept.is_none() {
        // Nothing is overwritten without its copy.
        return nothing_put_back(refused);
    }
    tracked_guard::restore_paths_from_baseline(
        Some(&c.git),
        &c.root,
        &c.base,
        &found.approved,
        false,
        &edited,
    );
    if !mine.is_empty() {
        restore_index(c, &mine);
    }
    // What the disk holds now decides, not what the restore reported.
    let (mut restored, still): (Vec<String>, Vec<String>) =
        edited.into_iter().partition(|p| already_right(c, found, p));
    restored.extend(index_only);
    let mut left = left;
    left.extend(still);
    RefusedTests {
        detail,
        restored,
        left,
        upstream,
        parted,
        kept,
    }
}

/// The recorded base's tests (`paths`) the base branch itself changed after it, in a commit
/// `HEAD` holds (the agent merged it, or an older version of Tamma synced it), and the tests and
/// helpers only that commit has. Putting one back would undo the base branch's own change.
/// `tree` is what a commit of the worktree records.
fn base_branch_changed(
    c: &Compared<'_>,
    paths: &[String],
    approved: &Approved,
    tree: Option<&str>,
) -> std::result::Result<BTreeMap<String, Newer>, String> {
    let text = |e: tamma_git::GitError| e.to_string();
    let entries = |commit: &str| tracked_guard::ls_tree_base_entries(&c.git, &c.root, commit);
    let holds = |newer: &str, older: &str| c.git.is_ancestor(&c.root, older, newer).map_err(text);
    let mut ahead = Vec::new();
    for commit in c.ws.held_base_commits(&c.git, &c.rec).map_err(text)? {
        if !holds(&c.base, &commit)? {
            ahead.push(commit);
        }
    }
    let mut out: BTreeMap<String, Newer> = BTreeMap::new();
    if ahead.is_empty() {
        return Ok(out);
    }
    let base_tree = entries(&c.base)?;
    let known: std::collections::BTreeSet<&String> = paths.iter().collect();
    for held in &ahead {
        // Only the newest say what the base branch has now.
        let mut superseded = false;
        for other in &ahead {
            superseded |= other != held && holds(other, held)?;
        }
        if superseded {
            continue;
        }
        // Where the two parted: what only the recorded base changed since is no change of `held`.
        let parted = c
            .git
            .cmd(&c.root)
            .args(["merge-base", &c.base, held])
            .run_allow_fail()
            .map_err(text)?;
        let common = parted.success().then(|| parted.text());
        let parted = common.as_ref() != Some(&c.base);
        let parted_tree = match common {
            Some(oid) if parted => entries(&oid)?,
            _ => base_tree.clone(),
        };
        let held_tree = entries(held)?;
        let mut changed: Vec<String> = paths
            .iter()
            .filter(|p| {
                let now = held_tree.get(*p);
                now != parted_tree.get(*p) && now != base_tree.get(*p)
            })
            .cloned()
            .collect();
        // What only `held` guards: a test it added, or a file that is a test or a helper since.
        // The latter may be no change of the base branch, and an edit of it counts all the same.
        changed.extend(
            tests_of(c, held)?
                .iter()
                .filter(|p| !known.contains(p))
                .cloned(),
        );
        if changed.is_empty() {
            continue;
        }
        let (edits, _) = unapproved(c, held, approved, tree, &changed)?;
        let tree_now = tree.map(entries).transpose()?;
        for path in changed {
            let undone = if held_tree.contains_key(&path) {
                edits.iter().find(|e| e.path == path).map(|e| {
                    format!(
                        "{}, compared with the base branch's newer version: bring that one back",
                        e.summary()
                    )
                })
            } else {
                let gone = trusted::contained_file(&c.root, &path).is_some_and(|f| is_missing(&f))
                    && !tree_now.as_ref().is_some_and(|t| t.contains_key(&path));
                (!gone).then(|| format!("`{path}`, which the base branch deleted: delete it"))
            };
            let base_is_older = base_tree.get(&path) == parted_tree.get(&path);
            // A source file only `held` has inline tests in: the recorded base has none, whatever
            // else it changed there, and only the tests are compared. A helper that both changed
            // is compared whole, and a merge of the two would differ from either.
            let only_held_tests_it = !known.contains(&path) && path.ends_with(".rs");
            let file = out.entry(path).or_insert(Newer {
                same: false,
                parted: true,
                undone: None,
            });
            file.same |= undone.is_none();
            file.parted &= parted;
            if base_is_older || only_held_tests_it {
                file.undone = file.undone.take().or(undone);
            }
        }
    }
    // Two versions that parted: the worktree can have only one of them.
    for file in out.values_mut().filter(|file| file.same) {
        file.undone = None;
    }
    Ok(out)
}

fn is_missing(full: &Path) -> bool {
    std::fs::symlink_metadata(full).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Keeps the worktree as a pinned checkpoint, so a refused edit can be read or taken back.
/// `None` when that failed, or when the checkpoint does not hold one of `paths` as it is on disk
/// (an ignored file is not in it). A worktree that was kept before, exactly as it is now, is not
/// kept again.
fn keep(c: &Compared<'_>, wf: &WorkflowRow, paths: &[String]) -> Option<String> {
    let tree = c.ws.snapshot_with_git(&c.git, &c.root).ok()?.tree;
    let earlier = c.ws.checkpoints(&c.rec.worktree_id).into_iter().find(|cp| {
        cp.after.is_some() && cp.turn_id.starts_with(KEPT_TURN) && cp.before.tree == tree
    });
    let cp = match earlier {
        Some(cp) => cp,
        None => {
            let turn = format!("{KEPT_TURN}{}", uuid::Uuid::now_v7());
            c.ws.checkpoint_begin(&c.rec.worktree_id, &wf.workflow_id, &turn)
                .and_then(|cp| c.ws.checkpoint_end(&cp.checkpoint_id))
                .map_err(|e| {
                    let code = e.code();
                    tracing::warn!(?code, "could not keep a refused test edit");
                })
                .ok()?
        }
    };
    let held = tracked_guard::ls_tree_base_entries(&c.git, &c.root, &cp.before.tree).ok()?;
    if !paths.iter().all(|p| holds(c, &held, p)) {
        tracing::warn!("a refused test edit is not in its checkpoint: nothing was put back");
        return None;
    }
    Some(cp.checkpoint_id)
}

/// Whether the kept tree `held` has `path` with the content it has on disk.
fn holds(c: &Compared<'_>, held: &BTreeMap<String, (String, String)>, path: &str) -> bool {
    let Some(full) = trusted::contained_file(&c.root, path) else {
        return false;
    };
    if is_missing(&full) {
        return true;
    }
    let Some((mode, oid)) = held.get(path) else {
        return false;
    };
    let read = |args: &[&str]| {
        c.git
            .cmd(&c.root)
            .args(args.iter().copied())
            .run_allow_fail()
            .ok()
            .filter(|out| out.success())
            .map(|out| out.stdout)
    };
    if trusted::is_symlink(&full) {
        return mode == "120000"
            && std::fs::read_link(&full).is_ok_and(|target| {
                read(&["cat-file", "blob", oid])
                    .is_some_and(|blob| blob == target.to_string_lossy().as_bytes())
            });
    }
    // Line endings as the snapshot records them.
    mode != "120000"
        && full.is_file()
        && read(&["hash-object", "--", path])
            .is_some_and(|now| String::from_utf8_lossy(&now).trim() == oid)
}

/// Whether the file on disk needs no restore (it was only dropped from the index).
fn already_right(c: &Compared<'_>, found: &Found, path: &str) -> bool {
    tracked_guard::find_base_tracked_edits(
        Some(&c.git),
        &c.root,
        &c.base,
        &found.approved,
        false,
        &[path.to_owned()],
    )
    .is_ok_and(|edits| edits.is_empty())
}

/// Puts the index entries of `paths` back to the base's, so a commit records the files again when
/// they had been dropped from the index. An approved version on disk is still what a commit
/// records: it stages the files on disk.
fn restore_index(c: &Compared<'_>, paths: &[String]) {
    let reset = c
        .git
        .cmd(&c.root)
        .args(["--literal-pathspecs", "reset", "-q", &c.base, "--"])
        .args(paths.iter().map(String::as_str))
        .run_allow_fail();
    if !reset.is_ok_and(|out| out.success()) {
        tracing::warn!("could not put refused test files back in the index");
    }
}
