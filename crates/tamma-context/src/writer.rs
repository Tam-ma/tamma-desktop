//! `ContextWriter`: the one thread per daemon that writes store B.
//!
//! Callers submit over a bounded channel. The writer drains up to `max_batch` messages or
//! `batch_window` per batch, writes each project's part of it (append, `fdatasync`, commit),
//! answers, then seals full and idle segments. Reads go through the same thread, after the
//! writes queued before them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::error::{ContextError, Result};
use crate::names::{self, project_dir_name, ContextRef, ThreadKey};
use crate::perms::Owner;
use crate::project::{now_ms, Project, SegCache};
use crate::projections::{ProjectionKind, RecallQuery, RecallResult};
use crate::record::{Receipt, Record};
use crate::search::{ReindexReport, SearchHit, SearchQuery, ThreadSummary};
use crate::ContextConfig;

pub(crate) type Reply<T> = oneshot::Sender<Result<T>>;

#[derive(Debug)]
pub(crate) struct Draft {
    pub(crate) record: Record,
    pub(crate) worktree: Option<String>,
    pub(crate) reply: Reply<Receipt>,
    /// Its share of the queue's byte budget, given back once the writer has taken it.
    pub(crate) _charge: crate::Charge,
}

#[derive(Debug)]
pub(crate) enum Msg {
    Write(Box<Draft>),
    Control(Control),
}

/// Everything that is not a write: it runs after the writes queued before it.
#[derive(Debug)]
pub(crate) enum Control {
    Read(ContextRef, Reply<Record>),
    Blob(String, String, Reply<Vec<u8>>),
    Reindex(Option<String>, Reply<ReindexReport>),
    ListThreads(String, usize, Reply<Vec<ThreadSummary>>),
    Project {
        project_id: String,
        thread_key: ThreadKey,
        kind: ProjectionKind,
        rebuild: bool,
        reply: Reply<serde_json::Value>,
    },
    Recall(RecallQuery, Reply<RecallResult>),
    Shutdown,
    /// Test only: the writer says it is held, then blocks until `release` is dropped.
    #[cfg(test)]
    Hold {
        held: std::sync::mpsc::Sender<()>,
        release: Receiver<()>,
    },
}

/// When nothing is idle-pending, how long the writer sleeps between looks.
const NO_DEADLINE: Duration = Duration::from_secs(3600);

/// Maximum records reindexed per writer loop slice so incoming turn writes and handoff
/// recalls interleave without waiting for a full-store reindex to finish.
const REINDEX_CHUNK_RECORDS: usize = 256;

#[derive(Debug)]
enum ReindexTarget {
    ById(String),
    ByDir(PathBuf),
}

#[derive(Debug)]
struct ActiveProjectReindex {
    project_id: String,
    keys: Vec<(String, u64)>,
    cursor: usize,
}

#[derive(Debug)]
struct PendingReindex {
    single: bool,
    targets: VecDeque<ReindexTarget>,
    active: Option<ActiveProjectReindex>,
    report: ReindexReport,
    reply: Reply<ReindexReport>,
}

/// Request sent to the dedicated read-only search worker thread so searches never block the
/// context writer thread.
#[derive(Debug)]
pub(crate) enum SearchMsg {
    Query(SearchQuery, Reply<Vec<SearchHit>>),
    Shutdown,
}

/// Dedicated read-only search loop running concurrently with [`Writer`] via SQLite WAL.
pub(crate) fn run_search_worker(context_dir: PathBuf, rx: Receiver<SearchMsg>) {
    while let Ok(msg) = rx.recv() {
        match msg {
            SearchMsg::Query(query, reply) => {
                let res = execute_readonly_search(&context_dir, &query);
                let _ = reply.send(res);
            }
            SearchMsg::Shutdown => return,
        }
    }
}

fn execute_readonly_search(context_dir: &Path, query: &SearchQuery) -> Result<Vec<SearchHit>> {
    let limit = query.limit.clamp(1, 100);
    if let Some(pid) = query.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let valid = names::project_id(Some(pid))?;
        let dir = context_dir.join(project_dir_name(&valid));
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let ranked = Project::search_readonly_ranked(&dir, &query.query, limit)?;
        return Ok(ranked.into_iter().map(|(_, hit)| hit).collect());
    }
    let Ok(rd) = std::fs::read_dir(context_dir) else {
        return Ok(Vec::new());
    };
    let mut ranked_hits: Vec<(f64, SearchHit)> = Vec::new();
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if let Ok(hits) = Project::search_readonly_ranked(&dir, &query.query, limit) {
            ranked_hits.extend(hits);
        }
    }
    // Preserve FTS5 bm25 relevance across projects (lower/more negative bm25 is more relevant),
    // tie-breaking by most recent timestamp.
    ranked_hits.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| b.1.at_ms.cmp(&a.1.at_ms))
    });
    ranked_hits.truncate(limit);
    Ok(ranked_hits.into_iter().map(|(_, hit)| hit).collect())
}

#[derive(Debug)]
pub(crate) struct Writer {
    context: PathBuf,
    config: ContextConfig,
    owner: Owner,
    /// Open projects, most recently used first; at most `max_open_projects`.
    projects: Vec<Project>,
    cache: SegCache,
    pending_reindexes: VecDeque<PendingReindex>,
}

impl Writer {
    pub(crate) fn new(context: PathBuf, config: ContextConfig, owner: Owner) -> Self {
        Writer {
            context,
            config,
            owner,
            projects: Vec::new(),
            cache: None,
            pending_reindexes: VecDeque::new(),
        }
    }

    fn max_open(&self) -> usize {
        self.config.max_open_projects.max(1)
    }

    fn idle_ms(&self) -> i64 {
        self.config.idle_seal.as_millis() as i64
    }

    /// Takes a project opened (and recovered) at startup.
    pub(crate) fn adopt(&mut self, project: Project) {
        self.projects.insert(0, project);
        self.trim();
    }

    /// Closes the least recently used projects past the limit, sealing their live segments.
    fn trim(&mut self) {
        let keep = self.max_open();
        for mut closing in self.projects.split_off(keep.min(self.projects.len())) {
            if let Err(e) = closing.seal_all() {
                tracing::warn!(project = %closing.id, error = %e, "context: sealing a closed project failed; its next open recovers it");
            }
        }
    }

    /// The open project `id`, moved to the front. `create` makes it on first use; otherwise a
    /// project with no folder is [`ContextError::NotFound`]. A folder whose index was lost is
    /// opened, so recovery indexes its segments again.
    fn project(&mut self, id: &str, create: bool) -> Result<&mut Project> {
        match self.projects.iter().position(|p| p.id == id) {
            Some(i) => {
                let p = self.projects.remove(i);
                self.projects.insert(0, p);
            }
            None => {
                let dir = self.context.join(project_dir_name(id));
                if !create && !dir.is_dir() {
                    return Err(ContextError::NotFound);
                }
                let p = Project::open(dir, id, self.owner)?;
                self.projects.insert(0, p);
                self.trim();
            }
        }
        Ok(&mut self.projects[0])
    }

    /// Runs `seal` on project `i`; on failure the project is closed so its next open recovers.
    fn seal_or_close(&mut self, i: usize, seal: impl FnOnce(&mut Project) -> Result<usize>) {
        if let Err(e) = seal(&mut self.projects[i]) {
            let p = self.projects.remove(i);
            tracing::warn!(project = %p.id, error = %e, "context: seal failed; closing the project");
        }
    }

    fn seal_idle(&mut self) {
        let (now, idle) = (now_ms(), self.idle_ms());
        for i in (0..self.projects.len()).rev() {
            self.seal_or_close(i, |p| p.seal_idle(now, idle));
        }
    }

    fn next_wake(&self) -> Duration {
        let idle = self.idle_ms();
        self.projects
            .iter()
            .filter_map(|p| p.next_idle(idle))
            .min()
            .map_or(NO_DEADLINE, |at| {
                Duration::from_millis(at.saturating_sub(now_ms()).max(0) as u64)
            })
    }

    pub(crate) fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let first = if self.pending_reindexes.is_empty() {
                match rx.recv_timeout(self.next_wake()) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => {
                        self.seal_idle();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match rx.try_recv() {
                    Ok(msg) => Some(msg),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            };
            if let Some(first) = first {
                let mut batch = vec![first];
                let started = Instant::now();
                while batch.len() < self.config.max_batch
                    && started.elapsed() < self.config.batch_window
                {
                    match rx.try_recv() {
                        Ok(msg) => batch.push(msg),
                        Err(_) => break,
                    }
                }
                let stop = self.process(batch);
                self.seal_idle();
                if stop {
                    return;
                }
            } else {
                self.step_reindex();
                self.seal_idle();
            }
        }
    }

    /// Handles one batch in order; returns whether the writer should stop. Writes queue up
    /// until a read, a blob or a stop, which first flushes them.
    fn process(&mut self, batch: Vec<Msg>) -> bool {
        let mut writes = Vec::new();
        for msg in batch {
            let control = match msg {
                Msg::Write(draft) => {
                    writes.push(*draft);
                    continue;
                }
                Msg::Control(control) => control,
            };
            self.flush(std::mem::take(&mut writes));
            match control {
                Control::Read(r, reply) => {
                    let mut cache = self.cache.take();
                    let res = self
                        .project(&r.project_id, false)
                        .and_then(|p| p.read(&r.thread_key, r.seq, &mut cache));
                    self.cache = cache;
                    let _ = reply.send(res);
                }
                Control::Blob(project, hash, reply) => {
                    let res = self.project(&project, false).and_then(|p| p.blob(&hash));
                    let _ = reply.send(res);
                }
                Control::Reindex(project_id, reply) => {
                    self.enqueue_reindex(project_id, reply);
                }
                Control::ListThreads(project_id, limit, reply) => {
                    let res = match self.project(&project_id, false) {
                        Ok(p) => p.list_threads(limit),
                        Err(ContextError::NotFound) => Ok(Vec::new()),
                        Err(e) => Err(e),
                    };
                    let _ = reply.send(res);
                }
                Control::Project {
                    project_id,
                    thread_key,
                    kind,
                    rebuild,
                    reply,
                } => {
                    let mut cache = self.cache.take();
                    let res = self
                        .project(&project_id, false)
                        .and_then(|p| p.build_projection(&thread_key, kind, rebuild, &mut cache));
                    self.cache = cache;
                    let _ = reply.send(res);
                }
                Control::Recall(query, reply) => {
                    let mut cache = self.cache.take();
                    let res = match self.project(&query.project_id, false) {
                        Ok(p) => p.recall(
                            query.thread_key.as_deref(),
                            query.include_parent,
                            &mut cache,
                        ),
                        Err(ContextError::NotFound) => Ok(RecallResult {
                            project_id: query.project_id.clone(),
                            thread_key: None,
                            chain: Vec::new(),
                            markdown: crate::projections::format_recall_markdown(
                                &query.project_id,
                                &[],
                            ),
                        }),
                        Err(e) => Err(e),
                    };
                    self.cache = cache;
                    let _ = reply.send(res);
                }
                #[cfg(test)]
                Control::Hold { held, release } => {
                    let _ = held.send(());
                    let _ = release.recv();
                }
                Control::Shutdown => return true,
            }
        }
        self.flush(writes);
        false
    }

    /// Writes each project's drafts as one batch, then seals what is full.
    fn flush(&mut self, drafts: Vec<Draft>) {
        let mut groups: Vec<(String, Vec<Draft>)> = Vec::new();
        for d in drafts {
            match groups.iter_mut().find(|(id, _)| *id == d.record.project_id) {
                Some((_, group)) => group.push(d),
                None => groups.push((d.record.project_id.clone(), vec![d])),
            }
        }
        for (id, group) in groups {
            let (records, replies): (Vec<_>, Vec<_>) = group
                .into_iter()
                .map(|d| ((d.record, d.worktree), d.reply))
                .unzip();
            match self.project(&id, true).and_then(|p| p.write(records)) {
                Ok(results) => {
                    for (reply, res) in replies.into_iter().zip(results) {
                        let _ = reply.send(res);
                    }
                    let seal_bytes = self.config.seal_bytes;
                    self.seal_or_close(0, |p| p.seal_full(seal_bytes));
                }
                Err(e) => {
                    tracing::warn!(project = %id, error = %e, "context: batch failed; closing the project");
                    self.projects.retain(|p| p.id != id);
                    for reply in replies {
                        let _ = reply.send(Err(e.clone()));
                    }
                }
            }
        }
    }

    fn all_project_dirs(&self) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(&self.context) else {
            return Vec::new();
        };
        rd.flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    }

    fn enqueue_reindex(&mut self, project_id: Option<String>, reply: Reply<ReindexReport>) {
        let mut targets = VecDeque::new();
        let single = if let Some(pid) = project_id.filter(|s| !s.trim().is_empty()) {
            targets.push_back(ReindexTarget::ById(pid));
            true
        } else {
            let mut visited_dirs = std::collections::HashSet::new();
            for p in &self.projects {
                visited_dirs.insert(project_dir_name(&p.id));
                targets.push_back(ReindexTarget::ById(p.id.clone()));
            }
            for dir in self.all_project_dirs() {
                let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if visited_dirs.insert(name.to_owned()) {
                    targets.push_back(ReindexTarget::ByDir(dir));
                }
            }
            false
        };
        self.pending_reindexes.push_back(PendingReindex {
            single,
            targets,
            active: None,
            report: ReindexReport::default(),
            reply,
        });
    }

    /// Processes at most one chunk (`REINDEX_CHUNK_RECORDS`) of the queued reindex job so the
    /// writer thread returns to incoming turn writes and recalls promptly between chunks.
    fn step_reindex(&mut self) {
        let Some(mut job) = self.pending_reindexes.pop_front() else {
            return;
        };
        if job.active.is_none() {
            while let Some(target) = job.targets.pop_front() {
                let opened = match target {
                    ReindexTarget::ById(pid) => match self.project(&pid, false) {
                        Ok(p) => Ok(Some(p.id.clone())),
                        Err(ContextError::NotFound) => Ok(None),
                        Err(e) => Err(e),
                    },
                    ReindexTarget::ByDir(dir) => match Project::open_existing(dir, self.owner) {
                        Ok(Some(p)) => {
                            let id = p.id.clone();
                            self.adopt(p);
                            Ok(Some(id))
                        }
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    },
                };
                match opened {
                    Ok(Some(pid)) => {
                        let prep = self.project(&pid, false).and_then(|p| {
                            let keys = p.list_record_keys()?;
                            p.clear_search_index()?;
                            Ok(keys)
                        });
                        match prep {
                            Ok(keys) => {
                                job.report.projects += 1;
                                if !keys.is_empty() {
                                    job.active = Some(ActiveProjectReindex {
                                        project_id: pid,
                                        keys,
                                        cursor: 0,
                                    });
                                    break;
                                }
                            }
                            Err(e) if job.single => {
                                let _ = job.reply.send(Err(e));
                                return;
                            }
                            Err(_) => continue,
                        }
                    }
                    Ok(None) => continue,
                    Err(e) if job.single => {
                        let _ = job.reply.send(Err(e));
                        return;
                    }
                    Err(_) => continue,
                }
            }
        }

        if let Some(mut active) = job.active.take() {
            let end = (active.cursor + REINDEX_CHUNK_RECORDS).min(active.keys.len());
            let mut cache = self.cache.take();
            let res = self
                .project(&active.project_id, false)
                .and_then(|p| p.index_record_batch(&active.keys[active.cursor..end], &mut cache));
            self.cache = cache;
            match res {
                Ok(n) => {
                    job.report.records_indexed += n;
                    active.cursor = end;
                    if active.cursor < active.keys.len() {
                        job.active = Some(active);
                    }
                }
                Err(e) if job.single => {
                    let _ = job.reply.send(Err(e));
                    return;
                }
                Err(_) => {}
            }
        }

        if job.active.is_some() || !job.targets.is_empty() {
            self.pending_reindexes.push_front(job);
        } else {
            let _ = job.reply.send(Ok(job.report));
        }
    }
}
