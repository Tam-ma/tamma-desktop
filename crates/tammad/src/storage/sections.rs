//! The shipped storage sections and where each one's data lives. Every path is derived from
//! the state root the same way the store that writes it derives it:
//!
//! | Section | Paths (under the state root `R`) |
//! |---|---|
//! | `event_store` | `R/tamma.db` (+ `-wal`, `-shm`), [`tamma_core::StateRoot::db_path`] |
//! | `blobs` | `R/blobs`, `R/workflows/artifacts`, `R/workflows/designs` |
//! | `checkpoints` | `refs/tamma/cp/*` in each project's own Git repository |
//! | `worktrees` | `R/worktrees/<repo>/<run>` ([`tamma_git::WorkspaceConfig::for_state_root`]) |
//! | `scratch` | `R/worktrees/scratch`, `R/worktrees/.tmp`, `R/workflows/runs/*/tmp`, `R/workflows/design-snapshots`, `R/threads/scratch`, `R/connectors/tmp` |
//! | `sandbox` | `R/sandbox/launchers`, `R/sandbox/self-test-*` |
//! | `logs` | `R/logs`, `R/worktrees/setup-logs`, `R/native/xcode-logs` |
//! | `evidence` | `R/workflows/runs/*/evidence` (nothing rebuilds it once removed) |
//! | `build_caches` | rebuildable caches in tracked projects and their worktrees, `R/caches`, and package managers' global caches (see [`super::caches`]) |
//! | `provider_tools` | `R/providers/<account>` (the account's private home for its tool) |
//! | `databases` | the other stores' databases and folders, all kept |
//! | `context_store` | planned |
//!
//! An entry may be cleared only when its owner is known to be finished: a run in a terminal
//! state, an ended thread, or no agent running. Entries no record owns are measured and kept.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde_json::json;
use tamma_store::Store;

use tamma_workflows::EndedRuns;

use super::walk::{self, Cancelled, Usage};
use super::{
    not_clearable, ClearAct, ClearError, ClearPlan, Clearing, Freed, Gates, Held, Row, Section,
    SectionReport, SectionStatus,
};

/// The ended runs (see `Workflows::ended_runs`). One not listed counts as still going.
pub(crate) type ReadRuns = Arc<dyn Fn() -> EndedRuns + Send + Sync>;
/// Whether any provider, agent or runner process Tamma started is alive.
pub(crate) type AgentsBusy = Arc<dyn Fn() -> bool + Send + Sync>;

/// Where Tamma's data lives, and the live handles a section needs to tell what may go.
#[derive(Clone)]
pub(crate) struct Locations {
    pub root: PathBuf,
    pub store: Store,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    pub runs: ReadRuns,
    pub agents_busy: AgentsBusy,
    /// Tracked projects' folders, whose rebuildable caches may be cleared.
    pub projects: super::caches::ProjectFolders,
    /// Package managers' global caches on this computer.
    pub package_caches: super::caches::PackageCaches,
}

impl std::fmt::Debug for Locations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Locations")
            .field("root", &self.root)
            .field("workspace", &self.workspace.is_some())
            .finish_non_exhaustive()
    }
}

impl Locations {
    pub(crate) fn at(&self, parts: &[&str]) -> PathBuf {
        parts.iter().fold(self.root.clone(), |p, s| p.join(s))
    }

    pub(crate) fn worktrees_root(&self) -> PathBuf {
        self.workspace
            .as_ref()
            .map_or_else(|| self.at(&["worktrees"]), |ws| ws.root().to_path_buf())
    }

    /// Worktree records by id (empty without a workspace).
    pub(crate) fn worktree_records(&self) -> BTreeMap<String, tamma_git::WorktreeRecord> {
        self.workspace
            .as_ref()
            .and_then(|ws| ws.list(None).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.worktree_id.clone(), r))
            .collect()
    }
}

/// The sections Tamma ships, in page order.
pub(crate) fn shipped_sections(loc: &Locations) -> Vec<Arc<dyn Section>> {
    let l = || Arc::new(loc.clone());
    vec![
        Arc::new(EventStore(l())),
        Arc::new(Blobs(l())),
        Arc::new(Checkpoints(l())),
        Arc::new(Worktrees(l())),
        Arc::new(Folders::scratch(l())),
        Arc::new(Folders::sandbox(l())),
        Arc::new(Folders::logs(l())),
        Arc::new(Folders::evidence(l())),
        Arc::new(super::caches::BuildCaches(l())),
        Arc::new(ProviderTools(l())),
        Arc::new(Databases(l())),
        Arc::new(ContextStore),
    ]
}

fn usage_of(paths: &[PathBuf], cancel: &AtomicBool) -> Result<Usage, Cancelled> {
    walk::usage_all(paths, cancel)
}

/// Real (non-symlink) child entries of `dir`, sorted by name.
fn children(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    out.retain(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink()));
    out.sort();
    out
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ── event store ────────────────────────────────────────────────────────────────────────────

/// Tamma's long-term memory: kept forever, nothing in it can be cleared.
#[derive(Debug)]
struct EventStore(Arc<Locations>);

impl Section for EventStore {
    fn id(&self) -> &'static str {
        "event_store"
    }

    fn measure(&self, _cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let db = self.0.root.join("tamma.db");
        let files: Vec<PathBuf> = ["", "-wal", "-shm"]
            .iter()
            .map(|s| PathBuf::from(format!("{}{s}", db.display())))
            .collect();
        let size = files
            .iter()
            .map(|f| std::fs::metadata(f).map_or(0, |m| m.len()))
            .sum::<u64>();
        let present = files.iter().filter(|f| f.exists()).count() as u64;
        let now = time::OffsetDateTime::now_utc();
        let cutoff = |days: i64| {
            (now - time::Duration::days(days))
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default()
        };
        // Counts are left out when the history can't be read this time.
        let detail = self
            .0
            .store
            .event_stats(&[cutoff(7), cutoff(30)])
            .map(|stats| {
                json!({
                    "events": stats.event_count,
                    "growth": {"days_7": stats.since.first(), "days_30": stats.since.get(1)},
                    "families": stats.families,
                })
            })
            .unwrap_or_default();
        let mut report = SectionReport::measured(
            self.id(),
            vec![Row::new(
                "database",
                "event_database",
                Usage {
                    bytes: size,
                    files: present,
                },
            )
            .at(&db)
            .durable()],
        );
        report.kept_forever = true;
        report.detail = detail;
        Ok(report)
    }
}

// ── attachments and artifacts ──────────────────────────────────────────────────────────────

/// Attachments (the blob store), run artifacts and designs. All kept: nothing clears them.
#[derive(Debug)]
struct Blobs(Arc<Locations>);

impl Section for Blobs {
    fn id(&self) -> &'static str {
        "blobs"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let blobs = self.0.root.join("blobs");
        let artifacts = self.0.at(&["workflows", "artifacts"]);
        let designs = self.0.at(&["workflows", "designs"]);
        Ok(SectionReport::measured(
            self.id(),
            vec![
                Row::new("attachments", "attachments", walk::usage(&blobs, cancel)?)
                    .at(&blobs)
                    .durable(),
                Row::new(
                    "artifacts",
                    "run_artifacts",
                    walk::usage(&artifacts, cancel)?,
                )
                .at(&artifacts)
                .durable(),
                Row::new("designs", "designs", walk::usage(&designs, cancel)?)
                    .at(&designs)
                    .durable(),
            ],
        ))
    }
}

// ── checkpoints ────────────────────────────────────────────────────────────────────────────

/// Turn checkpoints: commits pinned under `refs/tamma/cp/` in each project's repository. They
/// back undo and resuming a run, so they are kept; the size is what only they hold.
#[derive(Debug)]
struct Checkpoints(Arc<Locations>);

/// Bytes of Git objects reachable only from Tamma's checkpoint refs, or `None` when Git can't
/// tell (older than 2.38, or the repository is gone).
fn checkpoint_bytes(ws: &tamma_git::Workspace, repo: &Path) -> Option<u64> {
    // A read-only query (`rev-list --disk-usage`): it changes nothing, so it records no act
    // event and is listed as such in docs/spec/act-sites.v1.json.
    let out = ws
        .git()
        .cmd(repo)
        .args([
            "rev-list",
            "--disk-usage",
            "--objects",
            "--glob=refs/tamma/cp/*",
            "--not",
            "--branches",
            "--tags",
            "--remotes",
        ])
        .run()
        .ok()?;
    out.text().trim().parse().ok()
}

impl Section for Checkpoints {
    fn id(&self) -> &'static str {
        "checkpoints"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let Some(ws) = self.0.workspace.as_ref() else {
            let mut r = SectionReport::measured(self.id(), Vec::new());
            r.status = SectionStatus::Unavailable;
            return Ok(r);
        };
        // One row per project: its checkpoints (those kept after a worktree's checkout was
        // removed included) and what only they hold.
        let mut repos: BTreeMap<PathBuf, u64> = self
            .0
            .worktree_records()
            .into_values()
            .map(|rec| (rec.repo_common_dir, 0))
            .collect();
        repos.extend(ws.checkpoint_counts());
        let mut rows = Vec::new();
        for (dir, count) in repos {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Cancelled);
            }
            let bytes = checkpoint_bytes(ws, &dir);
            let mut row = Row::new(
                format!("repo:{}", dir.display()),
                "checkpoints",
                Usage {
                    bytes: bytes.unwrap_or(0),
                    files: count,
                },
            )
            .at(&dir)
            .labelled(project_name(&dir))
            .durable();
            if bytes.is_none() {
                row = row.noted("size_unknown");
            }
            rows.push(row);
        }
        Ok(SectionReport::measured(self.id(), rows))
    }
}

/// A project's name from its Git common dir (`…/app/.git` → `app`).
fn project_name(common_dir: &Path) -> String {
    let dir = if common_dir.file_name().is_some_and(|n| n == ".git") {
        common_dir.parent().unwrap_or(common_dir)
    } else {
        common_dir
    };
    name_of(dir)
}

// ── worktrees ──────────────────────────────────────────────────────────────────────────────

/// Run worktrees, per project. Once its run ended a worktree may be cleared, unless it holds
/// unsaved work; an active run's is kept.
#[derive(Debug)]
struct Worktrees(Arc<Locations>);

const CLEAR_WORKTREE: &str = "storage.clear.worktree";

/// The run ended without finishing: it failed, or its last check left it open.
const RUN_UNFINISHED: &str = "run_unfinished";

impl Worktrees {
    fn row(&self, rec: &tamma_git::WorktreeRecord, runs: &EndedRuns, usage: Usage) -> Row {
        let mut row = Row::new(format!("worktree:{}", rec.worktree_id), "worktree", usage)
            .at(&rec.worktree_path)
            .grouped(project_name(&rec.repo_common_dir))
            .labelled(rec.branch.as_deref().map_or(rec.workflow_id.as_str(), |b| {
                b.trim_start_matches("refs/heads/")
            }));
        if let Some(note) = ended_note(runs, &rec.workflow_id) {
            row = row.noted(note).clearable(CLEAR_WORKTREE);
        } else {
            row = row.noted("run_active").durable();
        }
        row
    }
}

impl Section for Worktrees {
    fn id(&self) -> &'static str {
        "worktrees"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        if self.0.workspace.is_none() {
            let mut r = SectionReport::measured(self.id(), Vec::new());
            r.status = SectionStatus::Unavailable;
            return Ok(r);
        }
        let runs = (self.0.runs)();
        let mut rows = Vec::new();
        for rec in self.0.worktree_records().values() {
            let usage = walk::usage(&rec.worktree_path, cancel)?;
            rows.push(self.row(rec, &runs, usage));
        }
        // Projects together, then by branch.
        rows.sort_by(|a, b| (&a.group, &a.label).cmp(&(&b.group, &b.label)));
        Ok(SectionReport::measured(self.id(), rows))
    }

    fn clearing(&self) -> Option<&dyn Clearing> {
        Some(self)
    }
}

/// What a worktree's row says about its run, when that ended.
fn ended_note(runs: &EndedRuns, run: &str) -> Option<&'static str> {
    if runs.can_go_on.contains(run) {
        Some(RUN_UNFINISHED)
    } else {
        runs.at_rest.contains(run).then_some("run_finished")
    }
}

/// What goes with `rec`'s checkout when it is cleared: only what Git ignores. Refused when it
/// holds unsaved work, and when it can't be read (then nobody can say what would go).
fn unsaved(
    ws: &tamma_git::Workspace,
    rec: &tamma_git::WorktreeRecord,
) -> Result<tamma_git::Unsaved, ClearError> {
    let unsaved = ws.unsaved(rec);
    if unsaved.unreadable {
        return Err(ClearError::Unreadable(format!(
            "Tamma can't read this working copy, so it can't say what would be lost. Look at its folder first, then remove it yourself with `git worktree remove --force`: {}",
            rec.worktree_path.display()
        )));
    }
    if unsaved.files > 0 || unsaved.repositories > 0 || unsaved.loose_commits > 0 {
        let what = if unsaved.files > 0 || unsaved.repositories > 0 {
            "This working copy has unsaved work"
        } else {
            "A commit in this working copy is on no branch or checkpoint"
        };
        return Err(ClearError::Unsaved(format!(
            "{what}, so it stays. Commit or copy what you need in its folder, or discard it there, then clear it again: {}",
            rec.worktree_path.display()
        )));
    }
    Ok(unsaved)
}

impl Clearing for Worktrees {
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let runs = (self.0.runs)();
        let (ws, rec) = self.ended(row, &runs)?;
        let unsaved = unsaved(ws, &rec)?;
        let usage = walk::usage(&rec.worktree_path, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            token: String::new(),
            section: "worktrees",
            row: row.to_owned(),
            kind: "worktree",
            action: CLEAR_WORKTREE,
            paths: vec![rec.worktree_path.display().to_string()],
            ignored: unsaved.named_ignored(),
            ignored_total: unsaved.ignored.len(),
            state: unsaved.token().map(str::to_owned),
            note: ended_note(&runs, &rec.workflow_id).filter(|n| *n == RUN_UNFINISHED),
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan, gates: &Gates, act: &ClearAct) -> Result<Freed, ClearError> {
        gates.hold(|held| {
            // Checked again with no run able to start or resume: the run must still be over.
            let (ws, rec) = self.ended(&plan.row, held.runs)?;
            // The person agreed to lose what the preview showed, not what changed since.
            let now = unsaved(ws, &rec)?;
            if now.token() != plan.state.as_deref() {
                return Err(ClearError::PreviewExpired(
                    "the worktree changed since; preview it again".into(),
                ));
            }
            let mut freed = Freed::default();
            let usage =
                walk::usage(&rec.worktree_path, &AtomicBool::new(false)).unwrap_or_default();
            // Only the checkout goes. One with uncommitted changes, or whose commit no branch or
            // checkpoint holds, is refused; the run branch and every checkpoint are kept, so no
            // commit and no undo point is lost.
            let removed = ws.remove_checkout_only(&rec.worktree_id);
            let path = &rec.worktree_path;
            match removed {
                Ok(_) => {
                    act.record_cleared("removed", &self.0.root, path, usage, true);
                    freed.removed(usage.bytes);
                }
                // A removal can fail after deleting part or all of the checkout (`git worktree
                // remove` stopping part way, or the registry failing to save afterwards): what
                // went still counts as freed.
                Err(e) => {
                    let gone = walk::gone_since(path, usage);
                    act.record_cleared("removed", &self.0.root, path, gone, false);
                    freed.partly(gone.bytes, e.to_string());
                }
            }
            Ok(freed)
        })
    }
}

impl Worktrees {
    /// The worktree a row names, only when its run ended and nothing works for it.
    fn ended(
        &self,
        row: &str,
        runs: &EndedRuns,
    ) -> Result<(&Arc<tamma_git::Workspace>, tamma_git::WorktreeRecord), ClearError> {
        let id = row
            .strip_prefix("worktree:")
            .ok_or_else(|| ClearError::Unknown(format!("no worktree row `{row}`")))?;
        let ws = self
            .0
            .workspace
            .as_ref()
            .ok_or_else(|| ClearError::Unknown("worktrees are unavailable".into()))?;
        let rec = self
            .0
            .worktree_records()
            .remove(id)
            .ok_or_else(|| ClearError::Unknown(format!("no worktree `{id}`")))?;
        if ended_note(runs, &rec.workflow_id).is_none() {
            return Err(ClearError::Active(format!(
                "worktree `{id}` belongs to a run that is still active; it is kept"
            )));
        }
        Ok((ws, rec))
    }
}

// ── folders: scratch, sandbox, logs, run evidence ──────────────────────────────────────────

/// Who owns an entry, which says when it may go.
#[derive(Debug, Clone)]
enum Rule {
    /// This run: once it is finished.
    Run(String),
    /// Any provider or agent process: while none runs.
    AgentsIdle,
    /// Nothing still writes it (an old log generation): always.
    Always,
    /// The live log: emptied in place, never removed.
    Truncate,
    /// No record says who owns it or when it is done with it: kept.
    Kept,
}

#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    rule: Rule,
}

impl Rule {
    /// Whether the entry may go now: read outside the gates for a preview, and inside them
    /// (per item) for the clear.
    fn may_go(&self, now: &Held<'_>) -> bool {
        match self {
            Rule::Run(id) => now.runs.ended.contains(id),
            Rule::AgentsIdle => now.agents_idle,
            Rule::Always | Rule::Truncate => true,
            Rule::Kept => false,
        }
    }
}

/// Lists a row's entries now.
type EntriesOf = dyn Fn(&Locations) -> Vec<Entry> + Send + Sync;

/// One row of a [`Folders`] section.
struct FolderRow {
    id: &'static str,
    kind: &'static str,
    /// Where the page says the row lives.
    shown: PathBuf,
    entries: Box<EntriesOf>,
}

impl std::fmt::Debug for FolderRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderRow")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A section of plain folders whose entries are cleared by owner.
#[derive(Debug)]
struct Folders {
    id: &'static str,
    action: &'static str,
    loc: Arc<Locations>,
    rows: Vec<FolderRow>,
    /// Rows shown for their size only, each with the note that says why it is kept.
    kept: Vec<(FolderRow, &'static str)>,
}

/// Kept: no record says who owns these entries or when they are done with.
const OWNER_UNKNOWN: &str = "owner_unknown";

/// Every child of `dir`, each under `rule`.
fn all_in(dir: PathBuf, rule: Rule) -> Vec<Entry> {
    children(&dir)
        .into_iter()
        .map(|path| Entry {
            path,
            rule: rule.clone(),
        })
        .collect()
}

/// `R/workflows/runs/<run>/<leaf>` for every run, owned by that run.
fn per_run(loc: &Locations, leaf: &str) -> Vec<Entry> {
    children(&loc.at(&["workflows", "runs"]))
        .into_iter()
        .filter_map(|run| {
            let path = run.join(leaf);
            path.is_dir().then(|| Entry {
                rule: Rule::Run(name_of(&run)),
                path,
            })
        })
        .collect()
}

/// Children of a worktree-keyed folder (`<worktree_id>` or `<worktree_id>.log`), owned by the
/// worktree's run while it is registered (kept otherwise).
fn per_worktree(loc: &Locations, dir: PathBuf, suffix: &str) -> Vec<Entry> {
    let records = loc.worktree_records();
    children(&dir)
        .into_iter()
        .map(|path| {
            let name = name_of(&path);
            let id = name.strip_suffix(suffix).unwrap_or(&name);
            let rule = records
                .get(id)
                .map_or(Rule::Kept, |r| Rule::Run(r.workflow_id.clone()));
            Entry { path, rule }
        })
        .collect()
}

impl Folders {
    fn row(
        id: &'static str,
        kind: &'static str,
        shown: PathBuf,
        entries: impl Fn(&Locations) -> Vec<Entry> + Send + Sync + 'static,
    ) -> FolderRow {
        FolderRow {
            id,
            kind,
            shown,
            entries: Box::new(entries),
        }
    }

    /// A row of `dir`'s children, shown for its size only.
    fn kept_row(id: &'static str, kind: &'static str, dir: PathBuf) -> FolderRow {
        let listed = dir.clone();
        Folders::row(id, kind, dir, move |_| all_in(listed.clone(), Rule::Kept))
    }

    fn scratch(loc: Arc<Locations>) -> Self {
        let wt = loc.worktrees_root();
        let rows = vec![
            Folders::row(
                "worktree_scratch",
                "worktree_scratch",
                wt.join("scratch"),
                |l| per_worktree(l, l.worktrees_root().join("scratch"), ""),
            ),
            Folders::row(
                "run_temp",
                "run_temp",
                loc.at(&["workflows", "runs"]),
                |l| per_run(l, "tmp"),
            ),
            Folders::row(
                "design_snapshots",
                "design_snapshots",
                loc.at(&["workflows", "design-snapshots"]),
                |l| {
                    children(&l.at(&["workflows", "design-snapshots"]))
                        .into_iter()
                        .map(|path| {
                            // `<workflow>.<uuid>`
                            let name = name_of(&path);
                            let rule = name
                                .rsplit_once('.')
                                .map_or(Rule::Kept, |(wf, _)| Rule::Run(wf.to_owned()));
                            Entry { path, rule }
                        })
                        .collect()
                },
            ),
        ];
        let kept = vec![
            // `R/threads/scratch/<thread>`: a scratch child thread's working folder. The threads
            // service removes an empty one when the thread ends and keeps one with files in it
            // on purpose (`preserved_dirty`): what is left is the thread's own output.
            (
                Folders::kept_row(
                    "thread_scratch",
                    "thread_scratch",
                    loc.at(&["threads", "scratch"]),
                ),
                "thread_output",
            ),
            // A branch stack's restack scratch and a worktree being made: nothing records which
            // operation owns an entry or when it ends, so they are only measured.
            (
                Folders::kept_row(
                    "connector_temp",
                    "connector_temp",
                    loc.at(&["connectors", "tmp"]),
                ),
                OWNER_UNKNOWN,
            ),
            (
                Folders::kept_row("worktree_temp", "worktree_temp", wt.join(".tmp")),
                OWNER_UNKNOWN,
            ),
        ];
        Folders {
            id: "scratch",
            action: "storage.clear.scratch",
            loc,
            rows,
            kept,
        }
    }

    fn sandbox(loc: Arc<Locations>) -> Self {
        let rows = vec![Folders::row(
            "launchers",
            "sandbox_launchers",
            loc.at(&["sandbox", "launchers"]),
            |l| all_in(l.at(&["sandbox", "launchers"]), Rule::AgentsIdle),
        )];
        let kept = vec![(
            Folders::row(
                "self_tests",
                "sandbox_self_tests",
                loc.at(&["sandbox"]),
                |l| {
                    children(&l.at(&["sandbox"]))
                        .into_iter()
                        .filter(|p| name_of(p).starts_with("self-test-"))
                        .map(|path| Entry {
                            path,
                            rule: Rule::Kept,
                        })
                        .collect()
                },
            ),
            OWNER_UNKNOWN,
        )];
        Folders {
            id: "sandbox",
            action: "storage.clear.sandbox",
            loc,
            rows,
            kept,
        }
    }

    fn logs(loc: Arc<Locations>) -> Self {
        let rows = vec![
            Folders::row(
                "daemon_log",
                "daemon_log",
                loc.at(&["logs", "tammad.jsonl"]),
                |l| {
                    let path = l.at(&["logs", "tammad.jsonl"]);
                    if path.is_file() {
                        vec![Entry {
                            path,
                            rule: Rule::Truncate,
                        }]
                    } else {
                        Vec::new()
                    }
                },
            ),
            Folders::row("old_logs", "old_logs", loc.at(&["logs"]), |l| {
                children(&l.at(&["logs"]))
                    .into_iter()
                    .filter(|p| name_of(p) != "tammad.jsonl")
                    .map(|path| Entry {
                        path,
                        rule: Rule::Always,
                    })
                    .collect()
            }),
            Folders::row(
                "setup_logs",
                "setup_logs",
                loc.worktrees_root().join("setup-logs"),
                |l| per_worktree(l, l.worktrees_root().join("setup-logs"), ".log"),
            ),
        ];
        // Xcode build logs: nothing records which build is still writing one.
        let kept = vec![(
            Folders::kept_row(
                "xcode_logs",
                "xcode_logs",
                loc.at(&["native", "xcode-logs"]),
            ),
            OWNER_UNKNOWN,
        )];
        Folders {
            id: "logs",
            action: "storage.clear.logs",
            loc,
            rows,
            kept,
        }
    }

    fn evidence(loc: Arc<Locations>) -> Self {
        let rows = vec![Folders::row(
            "run_evidence",
            "run_evidence",
            loc.at(&["workflows", "runs"]),
            |l| per_run(l, "evidence"),
        )];
        Folders {
            id: "evidence",
            action: "storage.clear.evidence",
            loc,
            rows,
            kept: Vec::new(),
        }
    }

    fn find(&self, row: &str) -> Result<&FolderRow, ClearError> {
        if self.kept.iter().any(|(r, _)| r.id == row) {
            return Err(not_clearable(self.id, row));
        }
        self.rows
            .iter()
            .find(|r| r.id == row)
            .ok_or_else(|| ClearError::Unknown(format!("no row `{row}` in `{}`", self.id)))
    }
}

impl Section for Folders {
    fn id(&self) -> &'static str {
        self.id
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let mut rows = Vec::with_capacity(self.rows.len() + self.kept.len());
        for (r, kept) in self
            .rows
            .iter()
            .map(|r| (r, None))
            .chain(self.kept.iter().map(|(r, why)| (r, Some(*why))))
        {
            let paths: Vec<PathBuf> = (r.entries)(&self.loc).into_iter().map(|e| e.path).collect();
            let row = Row::new(r.id, r.kind, usage_of(&paths, cancel)?).at(&r.shown);
            rows.push(match kept {
                None => row.clearable(self.action),
                Some(why) => row.noted(why),
            });
        }
        Ok(SectionReport::measured(self.id, rows))
    }

    fn clearing(&self) -> Option<&dyn Clearing> {
        Some(self)
    }
}

impl Clearing for Folders {
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let r = self.find(row)?;
        let runs = (self.loc.runs)();
        let now = Held {
            runs: &runs,
            agents_idle: !(self.loc.agents_busy)(),
        };
        let paths: Vec<PathBuf> = (r.entries)(&self.loc)
            .into_iter()
            .filter(|e| e.rule.may_go(&now))
            .map(|e| e.path)
            .collect();
        let usage = usage_of(&paths, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            token: String::new(),
            section: self.id,
            row: row.to_owned(),
            kind: r.kind,
            action: self.action,
            paths: paths.iter().map(|p| p.display().to_string()).collect(),
            ignored: Vec::new(),
            ignored_total: 0,
            state: None,
            note: None,
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan, gates: &Gates, act: &ClearAct) -> Result<Freed, ClearError> {
        let r = self.find(&plan.row)?;
        let mut freed = Freed::default();
        // Only what the preview listed, each entry checked again and removed with its owner
        // held: a run can't come back, nor an agent start, while its entry goes.
        let previewed: HashSet<&str> = plan.paths.iter().map(String::as_str).collect();
        for e in (r.entries)(&self.loc) {
            let shown = e.path.display().to_string();
            if !previewed.contains(shown.as_str()) {
                continue;
            }
            let gone = gates.hold(|held| {
                e.rule.may_go(held).then(|| match e.rule {
                    Rule::Truncate => walk::truncate_log(&self.loc.root, &e.path, act),
                    _ => walk::remove_item(&self.loc.root, &e.path, act),
                })
            });
            match gone {
                None => {}
                Some(Ok(usage)) => freed.removed(usage.bytes),
                Some(Err(part)) => {
                    freed.partly(part.freed.bytes, format!("{shown}: {}", part.error))
                }
            }
        }
        Ok(freed)
    }
}

// ── provider tools ─────────────────────────────────────────────────────────────────────────

/// Each account's private home for its tool (`R/providers/<account>`). Tamma downloads no
/// tools itself; the tools keep their caches and temporary files here. The sign-in, settings
/// and data are kept; the cache and temporary files may be cleared while no agent runs.
#[derive(Debug)]
struct ProviderTools(Arc<Locations>);

const CLEAR_PROVIDER_CACHE: &str = "storage.clear.provider_cache";
/// Inside an account's folder: what may be cleared.
const PROVIDER_CACHE_DIRS: &[&[&str]] = &[&["xdg", "cache"], &["tmp"]];

impl ProviderTools {
    fn accounts(&self) -> Vec<PathBuf> {
        children(&self.0.at(&["providers"]))
            .into_iter()
            .filter(|p| p.is_dir())
            .collect()
    }

    fn cache_dirs(account: &Path) -> Vec<PathBuf> {
        PROVIDER_CACHE_DIRS
            .iter()
            .map(|parts| parts.iter().fold(account.to_path_buf(), |p, s| p.join(s)))
            .collect()
    }
}

impl Section for ProviderTools {
    fn id(&self) -> &'static str {
        "provider_tools"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let mut rows = Vec::new();
        for account in self.accounts() {
            let name = name_of(&account);
            let whole = walk::usage(&account, cancel)?;
            let cache = usage_of(&Self::cache_dirs(&account), cancel)?;
            rows.push(
                Row::new(
                    format!("account:{name}"),
                    "provider_account",
                    Usage {
                        bytes: whole.bytes.saturating_sub(cache.bytes),
                        files: whole.files.saturating_sub(cache.files),
                    },
                )
                .at(&account)
                .labelled(name.clone())
                .durable(),
            );
            rows.push(
                Row::new(format!("cache:{name}"), "provider_cache", cache)
                    .at(&account)
                    .labelled(name)
                    .clearable(CLEAR_PROVIDER_CACHE),
            );
        }
        Ok(SectionReport::measured(self.id(), rows))
    }

    fn clearing(&self) -> Option<&dyn Clearing> {
        Some(self)
    }
}

/// Refused while an agent runs: its tool may be using the cache.
fn agents_running() -> ClearError {
    ClearError::Active(
        "an agent is running; its tool may be using this cache. Try again when no work is running"
            .into(),
    )
}

impl Clearing for ProviderTools {
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let Some(name) = row.strip_prefix("cache:") else {
            return Err(if row.starts_with("account:") {
                not_clearable(self.id(), row)
            } else {
                ClearError::Unknown(format!("no row `{row}` in `provider_tools`"))
            });
        };
        let account = self
            .accounts()
            .into_iter()
            .find(|a| name_of(a) == name)
            .ok_or_else(|| ClearError::Unknown(format!("no provider account `{name}`")))?;
        if (self.0.agents_busy)() {
            return Err(agents_running());
        }
        let dirs = Self::cache_dirs(&account);
        let usage = usage_of(&dirs, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            token: String::new(),
            section: self.id(),
            row: row.to_owned(),
            kind: "provider_cache",
            action: CLEAR_PROVIDER_CACHE,
            paths: dirs.iter().map(|p| p.display().to_string()).collect(),
            ignored: Vec::new(),
            ignored_total: 0,
            state: None,
            note: None,
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan, gates: &Gates, act: &ClearAct) -> Result<Freed, ClearError> {
        let mut freed = Freed::default();
        for (i, dir) in plan.paths.iter().enumerate() {
            // Checked again with launches held, per folder: an agent may have started since the
            // preview, or while an earlier folder was being emptied.
            // The folders stay (the tool expects them); only what is inside goes.
            let gone = gates.hold(|held| {
                held.agents_idle
                    .then(|| walk::empty_folder(&self.0.root, Path::new(dir), act))
            });
            match gone {
                None if i == 0 => return Err(agents_running()),
                None => freed.failed(format!("{dir}: an agent started; kept")),
                Some(Ok(usage)) => {
                    freed.bytes = freed.bytes.saturating_add(usage.bytes);
                    freed.items = freed.items.saturating_add(usage.files);
                }
                Some(Err(part)) => freed.partly(part.freed.bytes, format!("{dir}: {}", part.error)),
            }
        }
        Ok(freed)
    }
}

// ── the other stores ───────────────────────────────────────────────────────────────────────

/// Workflows, threads, connectors, Lawh, remote access, browser profiles and Tamma AI: each
/// store's own database and folder. All kept.
#[derive(Debug)]
struct Databases(Arc<Locations>);

/// `(row id, kind, path under the state root)`.
const DATABASES: &[(&str, &str, &[&str])] = &[
    (
        "workflows",
        "workflows_db",
        &["workflows", "workflows.sqlite"],
    ),
    ("threads", "threads_db", &["threads", "threads.sqlite"]),
    (
        "connectors",
        "connectors_db",
        &["connectors", "connectors.sqlite"],
    ),
    (
        "connector_vault",
        "connector_vault",
        &["connectors", "vault"],
    ),
    ("lawh", "lawh", &["lawh"]),
    ("saqr", "remote_access", &["saqr"]),
    (
        "browser_profiles",
        "browser_profiles",
        &["native", "browser-profiles"],
    ),
    ("brain", "tamma_ai", &["brain"]),
];

impl Section for Databases {
    fn id(&self) -> &'static str {
        "databases"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let mut rows = Vec::new();
        for (id, kind, parts) in DATABASES {
            let path = self.0.at(parts);
            let mut paths = vec![path.clone()];
            if path.extension().is_some_and(|e| e == "sqlite") {
                for s in ["-wal", "-shm"] {
                    paths.push(PathBuf::from(format!("{}{s}", path.display())));
                }
            }
            rows.push(
                Row::new(*id, kind, usage_of(&paths, cancel)?)
                    .at(&path)
                    .durable(),
            );
        }
        Ok(SectionReport::measured(self.id(), rows))
    }
}

// ── context store (planned) ────────────────────────────────────────────────────────────────

/// The context store (#525, store B) isn't built yet. Its section is a placeholder that says
/// what it will report; the store replaces it by registering its own section with this id.
#[derive(Debug)]
struct ContextStore;

/// What the context store's section will report.
pub(crate) const CONTEXT_STORE_FIELDS: &[&str] = &[
    "live",
    "archived",
    "total",
    "per_project",
    "per_thread",
    "compressed_vs_original",
    "archive_after",
    "delete_after",
    "next_to_archive",
    "next_to_delete",
    "manual_delete",
    "size_cap",
];

impl Section for ContextStore {
    fn id(&self) -> &'static str {
        "context_store"
    }

    fn measure(&self, _cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let mut r = SectionReport::measured(self.id(), Vec::new());
        r.status = SectionStatus::Planned;
        r.detail = json!({"fields": CONTEXT_STORE_FIELDS});
        Ok(r)
    }
}
