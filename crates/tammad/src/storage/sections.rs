//! The shipped storage sections and where each one's data lives. Every path is derived from
//! the state root the same way the store that writes it derives it:
//!
//! | Section | Paths (under the state root `R`) |
//! |---|---|
//! | `event_store` | `R/tamma.db` (+ `-wal`, `-shm`), [`tamma_core::StateRoot::db_path`] |
//! | `blobs` | `R/blobs` (index in `tamma.db`), `R/workflows/artifacts`, `R/workflows/designs` |
//! | `checkpoints` | `refs/tamma/cp/*` in each project's own Git repository |
//! | `worktrees` | `R/worktrees/<repo>/<run>` ([`tamma_git::WorkspaceConfig::for_state_root`]) |
//! | `scratch` | `R/worktrees/scratch`, `R/worktrees/.tmp`, `R/workflows/runs/*/tmp`, `R/workflows/design-snapshots`, `R/threads/scratch`, `R/connectors/tmp` |
//! | `sandbox` | `R/sandbox/launchers`, `R/sandbox/self-test-*` |
//! | `logs` | `R/logs`, `R/worktrees/setup-logs`, `R/native/xcode-logs` |
//! | `render_cache` | `R/workflows/runs/*/evidence` (rebuilt from the store when a run needs it) |
//! | `provider_tools` | `R/providers/<account>` (the account's private home for its tool) |
//! | `databases` | the other stores' databases and folders, all kept |
//! | `context_store` | planned |

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::json;
use tamma_store::Store;

use super::walk::{self, Cancelled, Usage};
use super::{
    not_clearable, ClearError, ClearPlan, Freed, Row, Section, SectionReport, SectionStatus,
};

/// An entry nobody has written to for this long, and that no known run owns, is left over.
pub(crate) const QUIET: Duration = Duration::from_secs(15 * 60);

/// The finished runs (see `Workflows::finished_run_ids`). A run not listed counts as active.
pub(crate) type FinishedRuns = Arc<dyn Fn() -> HashSet<String> + Send + Sync>;
/// Whether any provider, agent or runner process Tamma started is alive.
pub(crate) type AgentsBusy = Arc<dyn Fn() -> bool + Send + Sync>;

/// Where Tamma's data lives, and the live handles a section needs to tell what may go.
#[derive(Clone)]
pub(crate) struct Locations {
    pub root: PathBuf,
    pub store: Store,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    pub finished: FinishedRuns,
    pub agents_busy: AgentsBusy,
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
    fn at(&self, parts: &[&str]) -> PathBuf {
        parts.iter().fold(self.root.clone(), |p, s| p.join(s))
    }

    fn worktrees_root(&self) -> PathBuf {
        self.workspace
            .as_ref()
            .map_or_else(|| self.at(&["worktrees"]), |ws| ws.root().to_path_buf())
    }

    /// Worktree records by id (empty without a workspace).
    fn worktree_records(&self) -> BTreeMap<String, tamma_git::WorktreeRecord> {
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
        Arc::new(Folders::render_cache(l())),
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

/// When anything under `path` last changed: the newest file time inside a folder (an empty
/// folder's own time), or the file's own time.
fn newest_change(path: &Path) -> Option<SystemTime> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return meta.modified().ok();
    }
    let kids = children(path);
    if kids.is_empty() {
        return meta.modified().ok();
    }
    kids.iter().filter_map(|k| newest_change(k)).max()
}

fn quiet(path: &Path) -> bool {
    newest_change(path)
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= QUIET)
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

// ── blobs ──────────────────────────────────────────────────────────────────────────────────

/// Attachments and artifacts: required blobs are kept, expendable ones may be cleared.
#[derive(Debug)]
struct Blobs(Arc<Locations>);

const CLEAR_BLOBS: &str = "storage.clear.blobs";

impl Section for Blobs {
    fn id(&self) -> &'static str {
        "blobs"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let blobs = self.0.root.join("blobs");
        let usage = self.0.store.blob_usage().unwrap_or_default();
        let artifacts = self.0.at(&["workflows", "artifacts"]);
        let designs = self.0.at(&["workflows", "designs"]);
        Ok(SectionReport::measured(
            self.id(),
            vec![
                Row::new(
                    "required",
                    "blobs_required",
                    Usage {
                        bytes: usage.required_bytes,
                        files: usage.required_count,
                    },
                )
                .at(&blobs)
                .durable(),
                Row::new(
                    "expendable",
                    "blobs_expendable",
                    Usage {
                        bytes: usage.expendable_bytes,
                        files: usage.expendable_count,
                    },
                )
                .at(&blobs)
                .clearable(CLEAR_BLOBS),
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

    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        if row != "expendable" {
            return Err(not_clearable(self.id(), row));
        }
        let usage = self
            .0
            .store
            .blob_usage()
            .map_err(|e| ClearError::Failed(e.to_string()))?;
        Ok(ClearPlan {
            section: self.id(),
            row: row.to_owned(),
            kind: "blobs_expendable",
            action: CLEAR_BLOBS,
            paths: vec![self.0.root.join("blobs").display().to_string()],
            bytes: usage.expendable_bytes,
            files: usage.expendable_count,
        })
    }

    fn clear(&self, _plan: &ClearPlan) -> Result<Freed, ClearError> {
        let (items, bytes) = self
            .0
            .store
            .evict_expendable_blobs()
            .map_err(|e| ClearError::Failed(e.to_string()))?;
        Ok(Freed { bytes, items })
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
        // One row per project: the checkpoints of its worktrees and what only they hold.
        let mut repos: BTreeMap<String, (PathBuf, u64)> = BTreeMap::new();
        for rec in self.0.worktree_records().values() {
            let count = ws.checkpoints(&rec.worktree_id).len() as u64;
            let entry = repos
                .entry(rec.repo_id.clone())
                .or_insert_with(|| (rec.repo_common_dir.clone(), 0));
            entry.1 += count;
        }
        let mut rows = Vec::new();
        for (repo_id, (dir, count)) in repos {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Cancelled);
            }
            let bytes = checkpoint_bytes(ws, &dir);
            let mut row = Row::new(
                format!("repo:{repo_id}"),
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

/// Run worktrees, per project. A finished run's worktree may be cleared; an active run's is
/// kept.
#[derive(Debug)]
struct Worktrees(Arc<Locations>);

const CLEAR_WORKTREE: &str = "storage.clear.worktree";

impl Worktrees {
    fn row(
        &self,
        rec: &tamma_git::WorktreeRecord,
        finished: &HashSet<String>,
        usage: Usage,
    ) -> Row {
        let mut row = Row::new(format!("worktree:{}", rec.worktree_id), "worktree", usage)
            .at(&rec.worktree_path)
            .grouped(project_name(&rec.repo_common_dir))
            .labelled(rec.branch.as_deref().map_or(rec.workflow_id.as_str(), |b| {
                b.trim_start_matches("refs/heads/")
            }));
        if finished.contains(&rec.workflow_id) {
            row = row.noted("run_finished").clearable(CLEAR_WORKTREE);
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
        let finished = (self.0.finished)();
        let mut rows = Vec::new();
        for rec in self.0.worktree_records().values() {
            let usage = walk::usage(&rec.worktree_path, cancel)?;
            rows.push(self.row(rec, &finished, usage));
        }
        // Projects together, then by branch.
        rows.sort_by(|a, b| (&a.group, &a.label).cmp(&(&b.group, &b.label)));
        Ok(SectionReport::measured(self.id(), rows))
    }

    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let (_, rec) = self.finished(row)?;
        let usage = walk::usage(&rec.worktree_path, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            section: self.id(),
            row: row.to_owned(),
            kind: "worktree",
            action: CLEAR_WORKTREE,
            paths: vec![rec.worktree_path.display().to_string()],
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan) -> Result<Freed, ClearError> {
        // Checked again: the run must still be finished.
        let (ws, rec) = self.finished(&plan.row)?;
        // The workspace refuses a checkout with uncommitted changes and keeps a branch that
        // carries commits, so clearing never loses work.
        ws.remove(&rec.worktree_id, &tamma_git::RemoveOptions::default())
            .map_err(|e| ClearError::Failed(e.to_string()))?;
        Ok(Freed {
            bytes: plan.bytes,
            items: 1,
        })
    }
}

impl Worktrees {
    /// The worktree a row names, only when its run is finished.
    fn finished(
        &self,
        row: &str,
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
        if !(self.0.finished)().contains(&rec.workflow_id) {
            return Err(ClearError::Active(format!(
                "worktree `{id}` belongs to a run that is still active; it is kept"
            )));
        }
        Ok((ws, rec))
    }
}

// ── folders: scratch, sandbox, logs, render cache ──────────────────────────────────────────

/// When an entry may go.
#[derive(Debug, Clone)]
enum Rule {
    /// It belongs to this run: it may go once the run is finished.
    Run(String),
    /// No known run owns it: it may go once nothing has written to it for [`QUIET`].
    Quiet,
    /// It may go while no provider or agent process is running.
    AgentsIdle,
    /// Always (an old log generation).
    Always,
    /// The live log: emptied in place, never removed.
    Truncate,
}

#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    rule: Rule,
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

/// A section of plain folders whose entries are cleared by rule.
#[derive(Debug)]
struct Folders {
    id: &'static str,
    action: &'static str,
    loc: Arc<Locations>,
    rows: Vec<FolderRow>,
}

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
/// worktree's run when it is registered.
fn per_worktree(loc: &Locations, dir: PathBuf, suffix: &str) -> Vec<Entry> {
    let records = loc.worktree_records();
    children(&dir)
        .into_iter()
        .map(|path| {
            let name = name_of(&path);
            let id = name.strip_suffix(suffix).unwrap_or(&name);
            let rule = records
                .get(id)
                .map_or(Rule::Quiet, |r| Rule::Run(r.workflow_id.clone()));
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
                                .map_or(Rule::Quiet, |(wf, _)| Rule::Run(wf.to_owned()));
                            Entry { path, rule }
                        })
                        .collect()
                },
            ),
            Folders::row(
                "thread_scratch",
                "thread_scratch",
                loc.at(&["threads", "scratch"]),
                |l| all_in(l.at(&["threads", "scratch"]), Rule::Quiet),
            ),
            Folders::row(
                "connector_temp",
                "connector_temp",
                loc.at(&["connectors", "tmp"]),
                |l| all_in(l.at(&["connectors", "tmp"]), Rule::Quiet),
            ),
            Folders::row("worktree_temp", "worktree_temp", wt.join(".tmp"), |l| {
                all_in(l.worktrees_root().join(".tmp"), Rule::Quiet)
            }),
        ];
        Folders {
            id: "scratch",
            action: "storage.clear.scratch",
            loc,
            rows,
        }
    }

    fn sandbox(loc: Arc<Locations>) -> Self {
        let rows = vec![
            Folders::row(
                "launchers",
                "sandbox_launchers",
                loc.at(&["sandbox", "launchers"]),
                |l| all_in(l.at(&["sandbox", "launchers"]), Rule::AgentsIdle),
            ),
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
                            rule: Rule::Quiet,
                        })
                        .collect()
                },
            ),
        ];
        Folders {
            id: "sandbox",
            action: "storage.clear.sandbox",
            loc,
            rows,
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
            Folders::row(
                "xcode_logs",
                "xcode_logs",
                loc.at(&["native", "xcode-logs"]),
                |l| all_in(l.at(&["native", "xcode-logs"]), Rule::Quiet),
            ),
        ];
        Folders {
            id: "logs",
            action: "storage.clear.logs",
            loc,
            rows,
        }
    }

    fn render_cache(loc: Arc<Locations>) -> Self {
        let rows = vec![Folders::row(
            "run_evidence",
            "run_evidence",
            loc.at(&["workflows", "runs"]),
            |l| per_run(l, "evidence"),
        )];
        Folders {
            id: "render_cache",
            action: "storage.clear.render_cache",
            loc,
            rows,
        }
    }

    fn may_go(&self, entry: &Entry, finished: &HashSet<String>) -> bool {
        match &entry.rule {
            Rule::Run(id) => finished.contains(id),
            Rule::Quiet => quiet(&entry.path),
            Rule::AgentsIdle => !(self.loc.agents_busy)(),
            Rule::Always | Rule::Truncate => true,
        }
    }

    fn find(&self, row: &str) -> Result<&FolderRow, ClearError> {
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
        let mut rows = Vec::with_capacity(self.rows.len());
        for r in &self.rows {
            let entries = (r.entries)(&self.loc);
            let paths: Vec<PathBuf> = entries.into_iter().map(|e| e.path).collect();
            rows.push(
                Row::new(r.id, r.kind, usage_of(&paths, cancel)?)
                    .at(&r.shown)
                    .clearable(self.action),
            );
        }
        Ok(SectionReport::measured(self.id, rows))
    }

    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let r = self.find(row)?;
        let finished = (self.loc.finished)();
        let going: Vec<Entry> = (r.entries)(&self.loc)
            .into_iter()
            .filter(|e| self.may_go(e, &finished))
            .collect();
        let paths: Vec<PathBuf> = going.iter().map(|e| e.path.clone()).collect();
        let usage = usage_of(&paths, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            section: self.id,
            row: row.to_owned(),
            kind: r.kind,
            action: self.action,
            paths: paths.iter().map(|p| p.display().to_string()).collect(),
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan) -> Result<Freed, ClearError> {
        let r = self.find(&plan.row)?;
        let finished = (self.loc.finished)();
        let mut freed = Freed::default();
        // Only what the plan named, and only while its rule still lets it go.
        let named: HashSet<&str> = plan.paths.iter().map(String::as_str).collect();
        for e in (r.entries)(&self.loc) {
            let shown = e.path.display().to_string();
            if !named.contains(shown.as_str()) || !self.may_go(&e, &finished) {
                continue;
            }
            let gone = match e.rule {
                Rule::Truncate => truncate(&e.path),
                _ => walk::remove(&e.path),
            }
            .map_err(|err| ClearError::Failed(format!("{shown}: {err}")))?;
            freed.bytes = freed.bytes.saturating_add(gone.bytes);
            freed.items += 1;
        }
        Ok(freed)
    }
}

/// Empties a file in place (the daemon keeps appending to it) and returns what it took.
fn truncate(path: &Path) -> std::io::Result<Usage> {
    let size = walk::usage(path, &AtomicBool::new(false)).unwrap_or_default();
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_len(0)?;
    Ok(size)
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
            return Err(ClearError::Active(
                "an agent is running; its tool may be using this cache. Try again when no work is running".into(),
            ));
        }
        let dirs = Self::cache_dirs(&account);
        let usage = usage_of(&dirs, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            section: self.id(),
            row: row.to_owned(),
            kind: "provider_cache",
            action: CLEAR_PROVIDER_CACHE,
            paths: dirs.iter().map(|p| p.display().to_string()).collect(),
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan) -> Result<Freed, ClearError> {
        let mut freed = Freed::default();
        for dir in &plan.paths {
            // The folders stay (the tool expects them); only what is inside goes.
            let gone = walk::empty(Path::new(dir))
                .map_err(|e| ClearError::Failed(format!("{dir}: {e}")))?;
            freed.bytes = freed.bytes.saturating_add(gone.bytes);
            freed.items = freed.items.saturating_add(gone.files);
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
