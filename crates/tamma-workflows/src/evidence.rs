//! A run's evidence folder: what Tamma measured on this computer for the run, as files its
//! agents can read and never write. It holds the test and lint output Tamma ran itself, the
//! coding and debug runs' reports and test output, and the done checks' evidence (#276/#283).
//!
//! The folder is `TAMMA_HOME/workflows/runs/<workflow id>/evidence`. Every turn of the run gets
//! it as a read root ([`tamma_providers::approvals::ReadPolicy::read_roots`]): a read there is
//! the run's own, a write there is refused, and another run's folder or the rest of Tamma's
//! data stays out of reach. The workflow store stays the source of truth: the folder is built
//! fresh from it before each turn and swapped in whole, read only, so an edit, a link or a
//! file planted there is gone by the next turn and changes nothing Tamma decides. Nothing in
//! the old folder is followed or written into.
//!
//! Nothing here leaves the computer. Events and logs never name the folder or its files.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;
use serde_json::Value;

use crate::engine::WorkflowRow;
use crate::error::Result;
use crate::Workflows;

/// Most bytes of one file.
const MAX_FILE: usize = 256 * 1024;
/// Most files in the folder.
const MAX_FILES: usize = 256;
/// The subfolder holding what a Tamma AI step measured (kept in memory, written each refresh).
const LIVE: &str = "live";
/// Most runs whose Tamma AI checks are kept in memory.
const MAX_LIVE_RUNS: usize = 32;
/// One folder write at a time in this process (a run's turns may refresh together).
static WRITING: Mutex<()> = Mutex::new(());

/// What Tamma AI steps measured, by run id and then by file name: memory only, so nothing an
/// agent or a test script writes on disk can pose as it.
/// Kept per run, oldest run first.
pub(crate) type LiveEvidence = Mutex<Vec<(String, BTreeMap<String, String>)>>;

const README: &str = "Tamma's own records for this run, read only. Tamma rewrites this folder from its store before each step, so editing it changes nothing.\n\nchecks/       the test and lint output Tamma ran itself, by stage\nlive/         the checks Tamma ran in a Tamma AI step\ndevruns/      the coding and debug runs: their reports and last test output\ndone-evidence.json  what the done checks measured (the run is not done until they pass)\n";

/// The run's evidence folder, or `None` for an id that is not a plain id.
#[cfg(test)]
fn dir(workflows_dir: &Path, workflow_id: &str) -> Option<PathBuf> {
    plain(workflow_id).then(|| {
        workflows_dir
            .join("runs")
            .join(workflow_id)
            .join("evidence")
    })
}

fn plain(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !id.starts_with('-')
}

/// A file name part made of `[A-Za-z0-9_.-]` only.
fn part(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out = out.trim_matches('.').to_owned();
    if out.is_empty() {
        "_".into()
    } else {
        out.chars().take(64).collect()
    }
}

fn cut(text: &str) -> String {
    if text.len() <= MAX_FILE {
        return text.to_owned();
    }
    let mut end = MAX_FILE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[cut]", &text[..end])
}

/// A command Tamma ran, as stored: an object with its output tail and exit code.
fn command_text(v: &Value) -> Option<String> {
    let tail = v.get("output_tail")?.as_str()?;
    if v.get("exit_code").is_none() && v.get("timed_out").is_none() {
        return None;
    }
    let code = v["exit_code"]
        .as_i64()
        .map_or_else(|| "none".to_owned(), |c| c.to_string());
    let timed_out = v["timed_out"].as_bool().unwrap_or(false);
    Some(format!(
        "exit code: {code}\ntimed out: {timed_out}\n\n{tail}"
    ))
}

/// Every command output in a stage's output, named by where it sits (`implement-lint`).
fn commands_in(name: &str, v: &Value, depth: u8, out: &mut BTreeMap<String, String>) {
    if let Some(text) = command_text(v) {
        out.insert(format!("checks/{name}.txt"), text);
    }
    if depth == 0 {
        return;
    }
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                commands_in(&format!("{name}-{}", part(k)), child, depth - 1, out);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate().take(32) {
                commands_in(&format!("{name}-{i}"), child, depth - 1, out);
            }
        }
        _ => {}
    }
}

/// What the folder holds for a run, by path inside it.
fn files_of(
    conn: &Connection,
    wf: &WorkflowRow,
    live: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    files.insert("README.txt".to_owned(), README.to_owned());
    let completed_stages = &wf.graph[..wf.stage_index.min(wf.graph.len())];
    let head = completed_stages.iter().rev().find_map(|stage| match stage {
        crate::engine::StageDef::Implement { stage_id, .. } => {
            wf.outputs.get(stage_id)?.get("head")?.as_str()
        }
        _ => None,
    });
    let current = |value: &Value| head.is_none_or(|head| value["revision"] == head);
    // Completion verifies the landed commit, which can differ from the reviewed head.
    let after_merge = wf.stage_index >= wf.graph.len()
        || completed_stages.iter().any(|stage| matches!(
            stage,
            crate::engine::StageDef::Effect { action_key, .. } if action_key == "effect:forge.pr.merge"
        ));
    for (stage, v) in &wf.outputs {
        if stage == "done_evidence" || (stage == "premerge_check" && !current(v)) {
            continue;
        }
        commands_in(&part(stage), v, 3, &mut files);
    }
    if let Some(done) = wf
        .outputs
        .get("done_evidence")
        .filter(|d| !d.is_null() && (after_merge || current(d)))
    {
        files.insert(
            "done-evidence.json".to_owned(),
            serde_json::to_string_pretty(done)?,
        );
    }
    for (name, text) in live {
        files.insert(format!("{LIVE}/{}.txt", part(name)), text.clone());
    }
    let mut stmt = conn.prepare(
        "SELECT run_id, engine FROM dev_runs WHERE work_workflow_id = ?1 ORDER BY started_at_ms, run_id",
    )?;
    let runs = stmt
        .query_map([&wf.workflow_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (run, engine) in runs.iter().filter(|(r, _)| plain(r)) {
        let base = format!("devruns/{run}");
        if let Ok(data) = crate::devruns::store::data(conn, run) {
            if let Some(out) = data.facts.last_test_output.filter(|t| !t.trim().is_empty()) {
                files.insert(format!("{base}/last-test-output.txt"), out);
            }
            if engine == "local" {
                if let Some(reason) = data.facts.direct_fix_reason {
                    let meta = serde_json::json!({
                        "skipped_stages": crate::devruns::coding::DIRECT_FIX_SKIPPED_STAGES,
                        "sendback_reason": reason,
                    });
                    files.insert(
                        format!("{base}/skipped-stages.json"),
                        serde_json::to_string_pretty(&meta)?,
                    );
                }
            }
        }
        for (i, doc) in crate::devruns::store::docs(conn, run)?.iter().enumerate() {
            files.insert(
                format!(
                    "{base}/{:02}-{}-{}.md",
                    i + 1,
                    part(&doc.stage),
                    part(&doc.kind)
                ),
                doc.body.clone(),
            );
        }
    }
    Ok(capped(files))
}

/// At most [`MAX_FILES`] files, each cut to [`MAX_FILE`] bytes. The README, the done
/// evidence and the live checks come first, so many reports never push them out.
fn capped(files: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let first = |k: &str| k == "README.txt" || k == "done-evidence.json" || k.starts_with("live/");
    let (mut keep, rest): (BTreeMap<_, _>, BTreeMap<_, _>) =
        files.into_iter().partition(|(k, _)| first(k));
    let room = MAX_FILES.saturating_sub(keep.len());
    keep.extend(rest.into_iter().take(room));
    keep.into_iter()
        .take(MAX_FILES)
        .map(|(k, v)| (k, cut(&v)))
        .collect()
}

/// `path` as a real folder (created when missing): never a link or a file.
fn real_dir(path: PathBuf) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_dir() => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&path)?;
            real_dir(path)
        }
        _ => Err(std::io::Error::other("not a real folder")),
    }
}

/// Removes `path` without following any link in it: a link goes, its target stays.
fn remove_tree(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let kind = meta.file_type();
    if kind.is_dir() {
        // A sealed folder takes no removals until it is writable again.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                remove_tree(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(path);
        return;
    }
    #[cfg(windows)]
    if !kind.is_symlink() && meta.permissions().readonly() {
        let mut perm = meta.permissions();
        // Windows only: clears the read-only attribute so the file can be
        // deleted. The lint is about Unix modes, which this never touches.
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(path, perm);
    }
    if std::fs::remove_file(path).is_err() {
        // A link to a folder on Windows.
        let _ = std::fs::remove_dir(path);
    }
}

/// Writes `files` into the new, empty folder `dir` (each file created new, never through a
/// link), then marks everything read only.
fn fill(dir: &Path, files: &BTreeMap<String, String>) -> std::io::Result<()> {
    for (rel, text) in files {
        let parts: Vec<&str> = rel.split('/').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == ".." || part(p) != *p)
        {
            return Err(std::io::Error::other("bad evidence file name"));
        }
        let mut path = dir.to_path_buf();
        for folder in &parts[..parts.len() - 1] {
            path = real_dir(path.join(folder))?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use nix::fcntl::OFlag;
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(OFlag::O_NOFOLLOW.bits());
        }
        options
            .open(path.join(parts[parts.len() - 1]))?
            .write_all(text.as_bytes())?;
    }
    seal(dir)
}

/// Read only: files 0o444 and folders 0o555 (on Windows, read-only files).
fn seal(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Err(std::io::Error::other("link in evidence"));
    }
    if kind.is_dir() {
        for entry in std::fs::read_dir(path)? {
            seal(&entry?.path())?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if kind.is_dir() { 0o555 } else { 0o444 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(windows)]
    if !kind.is_dir() {
        let mut perm = meta.permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(path, perm)?;
    }
    Ok(())
}

/// Builds the run's folder fresh beside its place, seals it and swaps it in, then removes
/// the old one without following anything in it. Returns the folder once it is a real folder
/// at `<workflows>/runs/<id>/evidence` with no link on the way.
fn write_folder(
    workflows_dir: &Path,
    id: &str,
    files: &BTreeMap<String, String>,
) -> std::io::Result<PathBuf> {
    if !plain(id) {
        return Err(std::io::Error::other("not a plain run id"));
    }
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let home = tamma_core::paths::canonicalize(workflows_dir)?;
    let run = real_dir(real_dir(home.join("runs"))?.join(id))?;
    // Leftovers of a write that stopped half way.
    for entry in std::fs::read_dir(&run)?.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".evidence-")
        {
            remove_tree(&entry.path());
        }
    }
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let fresh = run.join(format!(".evidence-new-{tag}"));
    std::fs::create_dir(&fresh)?;
    if let Err(e) = fill(&fresh, files) {
        remove_tree(&fresh);
        return Err(e);
    }
    let dir = run.join("evidence");
    let old = run.join(format!(".evidence-old-{tag}"));
    let swapped = match std::fs::symlink_metadata(&dir) {
        // Renaming moves a link itself, never its target.
        Ok(_) => std::fs::rename(&dir, &old),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
    .and_then(|()| std::fs::rename(&fresh, &dir));
    remove_tree(&old);
    if let Err(e) = swapped {
        remove_tree(&fresh);
        return Err(e);
    }
    let real = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir())
        && tamma_core::paths::canonicalize(&dir).is_ok_and(|c| c == dir);
    if real {
        Ok(dir)
    } else {
        Err(std::io::Error::other("evidence folder moved"))
    }
}

/// The run's commits a reviewer may name to git: its base and the changes under review.
pub fn revisions(wf: &WorkflowRow, base: Option<&str>) -> Vec<String> {
    // Full ids only: the read rules take nothing shorter.
    let hex = |s: &str| (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut out: Vec<String> = base.into_iter().map(str::to_owned).collect();
    for v in wf.outputs.values() {
        for key in ["base_oid", "head"] {
            if let Some(s) = v[key].as_str() {
                out.push(s.to_owned());
            }
        }
    }
    out.retain(|s| hex(s));
    out.sort();
    out.dedup();
    out
}

/// What a turn is told about the run's records (`None` without a folder).
/// Uses the policy's explicit `evidence_dir` (and requires it to be present in `read_roots`),
/// never guessing from path suffixes so an original checkout ending in `runs/<id>/evidence` is
/// never misidentified as Tamma's own records.
pub fn note(policy: &tamma_providers::approvals::ReadPolicy) -> Option<String> {
    let dir = policy
        .evidence_dir
        .as_deref()
        .filter(|d| policy.read_roots.iter().any(|r| r == d))?;
    Some(format!(
        "Tamma's own records for this run are in {} (read only): the test and lint output Tamma ran itself, the coding and debug reports, and the done checks' evidence. Read them with your file-read or search tool, or with cat, ls, head, tail or grep (in a shell command, put the path in single quotes). They are what Tamma measured, not what a step reported. To read the run's commits, give git diff, git show and git log --no-ext-diff --no-textconv and full commit ids (git log takes one range, base..head), with any paths after --.",
        dir.display()
    ))
}

/// Factual environment note describing the run's private temporary folder (`None` without one).
/// States environment facts only — never flow steps, tool prescriptions, or raw host paths.
pub fn temp_dir_note(policy: &tamma_providers::approvals::ReadPolicy) -> Option<String> {
    let _ = policy.scratch_dir.as_deref()?;
    if policy.sandbox_verified && policy.private_tmp_mounted {
        Some(
            "Environment: this run has a private temporary folder in TMPDIR, TEMP, and TMP (also mounted as /tmp)."
                .to_owned(),
        )
    } else {
        Some(
            "Environment: this run has a private temporary folder in TMPDIR, TEMP, and TMP; use $TMPDIR for temporary files."
                .to_owned(),
        )
    }
}

/// Creates (or reuses) a private per-run temporary folder at `<workflows_dir>/runs/<run_id>/tmp`
/// with `0700` permissions on Unix, using directory-fd-anchored operations (`O_DIRECTORY |
/// O_NOFOLLOW`, `mkdirat`, `fchmod`, `fstat`) so symlinks are never followed and `0700` failure
/// fails closed.
pub(crate) fn ensure_run_temp_dir(workflows_dir: &Path, run_id: &str) -> std::io::Result<PathBuf> {
    if !plain(run_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid run id for temp folder",
        ));
    }
    tamma_core::private_dir::ensure_private_dir(workflows_dir, &["runs", run_id, "tmp"])
}

/// Removes a per-run temporary folder created by [`ensure_run_temp_dir`], if present.
/// On Unix, walks and removes strictly via open directory file descriptors (`O_DIRECTORY |
/// O_NOFOLLOW` + `unlinkat`), refusing symlinks at any ancestor.
pub(crate) fn remove_run_temp_dir(workflows_dir: &Path, run_id: &str) {
    if !plain(run_id) {
        return;
    }
    let _ = tamma_core::private_dir::remove_private_dir(workflows_dir, &["runs", run_id, "tmp"]);
}

/// Keeps one live output for a run. The run moves to the back; past the cap, the run that
/// kept nothing for longest goes.
fn keep_live(
    live: &mut Vec<(String, BTreeMap<String, String>)>,
    id: &str,
    name: &str,
    text: String,
) {
    let mut files = match live.iter().position(|(k, _)| k == id) {
        Some(at) => live.remove(at).1,
        None => BTreeMap::new(),
    };
    files.insert(name.to_owned(), text);
    live.push((id.to_owned(), files));
    if live.len() > MAX_LIVE_RUNS {
        live.remove(0);
    }
}

impl Workflows {
    /// The run's evidence folder, built from the store now. `None` when it cannot be built
    /// safely (the turn then runs without it).
    pub fn refresh_evidence(&self, wf: &WorkflowRow) -> Option<PathBuf> {
        if !plain(&wf.workflow_id) {
            return None;
        }
        let live = self
            .live_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(id, _)| *id == wf.workflow_id)
            .map(|(_, files)| files.clone())
            .unwrap_or_default();
        let files = self.read(|c| files_of(c, wf, &live)).ok()?;
        write_folder(&self.cfg.dir, &wf.workflow_id, &files).ok()
    }

    /// A run's evidence folder by its id, from the run as stored now.
    pub fn run_evidence(&self, workflow_id: &str) -> Option<PathBuf> {
        let wf = self
            .read(|c| crate::engine::load_workflow(c, workflow_id))
            .ok()?;
        self.refresh_evidence(&wf)
    }

    /// The run's private temporary folder (`0700` on Unix): its worktree's scratch folder when
    /// it has a managed checkout, else `<workflows_dir>/runs/<workflow_id>/tmp`.
    pub fn run_scratch_dir(&self, workflow_id: &str) -> Option<PathBuf> {
        self.try_run_scratch_dir(workflow_id).ok()
    }

    /// Like [`Self::run_scratch_dir`], but returns the underlying OS error when neither the
    /// worktree scratch folder nor the per-run temp folder could be created.
    pub fn try_run_scratch_dir(&self, workflow_id: &str) -> std::io::Result<PathBuf> {
        let wf = self
            .read(|c| crate::engine::load_workflow(c, workflow_id))
            .ok();
        let from_ws = wf.as_ref().and_then(|wf| {
            let ws = self.cfg.ports.workspace.as_ref()?;
            let rec = crate::engine::existing_checkout(ws, wf).ok().flatten()?;
            ws.scratch_dir(&rec.worktree_id).ok()
        });
        match from_ws {
            Some(dir) => Ok(dir),
            None => self.run_temp_dir(workflow_id),
        }
    }

    pub(crate) fn run_temp_dir(&self, run_id: &str) -> std::io::Result<PathBuf> {
        ensure_run_temp_dir(&self.cfg.dir, run_id)
    }

    pub(crate) fn remove_run_temp_dir(&self, run_id: &str) {
        remove_run_temp_dir(&self.cfg.dir, run_id);
    }

    /// A private folder of Tamma's for the run's baseline checkouts
    /// (`<workflows_dir>/runs/<run_id>/baseline`): never the agent's scratch folder.
    pub(crate) fn run_baseline_dir(&self, run_id: &str) -> std::io::Result<PathBuf> {
        if !plain(run_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid run id for the baseline folder",
            ));
        }
        tamma_core::private_dir::ensure_private_dir(&self.cfg.dir, &["runs", run_id, "baseline"])
    }

    /// Removes [`Self::run_baseline_dir`], if present.
    pub(crate) fn remove_run_baseline_dir(&self, run_id: &str) {
        if plain(run_id) {
            let _ = tamma_core::private_dir::remove_private_dir(
                &self.cfg.dir,
                &["runs", run_id, "baseline"],
            );
        }
    }

    /// Removes all private temporary folders belonging to `workflow_id`: both its
    /// `<workflows_dir>/runs/<workflow_id>/tmp` folder and the scratch folder of any managed
    /// worktree owned by `workflow_id` (even when the worktree checkout itself is retained).
    pub(crate) fn cleanup_run_temp(&self, workflow_id: &str) {
        if self.stop_review_ask(workflow_id) && self.defer_cleanup_if_driving(workflow_id, false) {
            return;
        }
        self.remove_run_temp_dir(workflow_id);
        self.remove_run_baseline_dir(workflow_id);
        if let Some(ws) = self.cfg.ports.workspace.as_ref() {
            if let Ok(rows) = ws.list(None) {
                for row in rows.into_iter().filter(|r| r.workflow_id == workflow_id) {
                    ws.remove_scratch(&row.worktree_id);
                }
            }
        }
    }

    /// Driver ids in `self.driving` that may still be using `workflow_id`'s temp/scratch folder:
    /// the workflow, its asked-item reads, completion/outside-judge turns, and any child devrun.
    fn driver_ids_for_run(&self, workflow_id: &str) -> Vec<String> {
        self.read(|c| Ok(Self::driver_ids(c, workflow_id)))
            .unwrap_or_else(|_| Self::own_driver_ids(workflow_id))
    }

    fn own_driver_ids(workflow_id: &str) -> Vec<String> {
        vec![
            workflow_id.to_owned(),
            crate::completion::review_ask_key(workflow_id),
            crate::completion::premerge_ask_key(workflow_id),
            crate::completion::completion_ask_key(workflow_id),
        ]
    }

    fn driver_ids(c: &Connection, workflow_id: &str) -> Vec<String> {
        let mut ids = Self::own_driver_ids(workflow_id);
        let children = || -> rusqlite::Result<Vec<String>> {
            let mut stmt = c.prepare("SELECT run_id FROM dev_runs WHERE work_workflow_id = ?1")?;
            let rows = stmt.query_map([workflow_id], |r| r.get::<_, String>(0))?;
            rows.collect()
        };
        ids.extend(children().unwrap_or_default());
        ids
    }

    /// Whether something here still works for `workflow_id`, asked while holding `c`.
    pub(crate) fn is_driving_run(&self, c: &Connection, workflow_id: &str) -> bool {
        let watched = Self::driver_ids(c, workflow_id);
        let driving = self.driving.lock().unwrap_or_else(|e| e.into_inner());
        Self::active_driver_for_watched(&driving, &watched).is_some()
    }

    fn active_driver_for_watched(
        driving: &std::collections::HashMap<String, bool>,
        watched: &[String],
    ) -> Option<String> {
        driving
            .keys()
            .find(|active| {
                watched.iter().any(|id| {
                    *active == id
                        || active
                            .strip_prefix(id.as_str())
                            .is_some_and(|rest| rest.starts_with(":outside-judge:"))
                })
            })
            .cloned()
    }

    /// Waits up to `timeout` for any active local driver of `workflow_id` (or its child devruns
    /// or outside-judge turns) to finish exiting after cancellation.
    pub(crate) fn wait_for_drivers_to_exit(&self, workflow_id: &str, timeout: std::time::Duration) {
        let watched = self.driver_ids_for_run(workflow_id);
        let deadline = std::time::Instant::now() + timeout;
        let mut driving = self.driving.lock().unwrap_or_else(|e| e.into_inner());
        while Self::active_driver_for_watched(&driving, &watched).is_some() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            driving = match self.drive_done.wait_timeout(driving, left) {
                Ok((g, _)) => g,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    /// If any local driver/turn for `workflow_id` (or its child devruns or outside-judge turns)
    /// is currently active in `self.driving`, queues `(workflow_id, full_cancel)` onto that
    /// driver's exit hook and returns `true`. Otherwise returns `false` so the caller can clean
    /// up immediately.
    pub(crate) fn defer_cleanup_if_driving(&self, workflow_id: &str, full_cancel: bool) -> bool {
        let watched = self.driver_ids_for_run(workflow_id);
        let driving = self.driving.lock().unwrap_or_else(|e| e.into_inner());
        let Some(busy) = Self::active_driver_for_watched(&driving, &watched) else {
            return false;
        };
        let mut deferred = self
            .deferred_cleanups
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let list = deferred.entry(busy).or_default();
        if let Some((_, existing_full)) = list.iter_mut().find(|(id, _)| id == workflow_id) {
            *existing_full |= full_cancel;
        } else {
            list.push((workflow_id.to_owned(), full_cancel));
        }
        true
    }

    /// Removes `workflow_id`'s private temp folders immediately if no local driver/turn for it is
    /// still active; otherwise defers temp cleanup onto the active driver's exit and returns `true`.
    pub(crate) fn cleanup_or_defer_run_temp(&self, workflow_id: &str) -> bool {
        if self.defer_cleanup_if_driving(workflow_id, false) {
            return true;
        }
        self.cleanup_run_temp(workflow_id);
        false
    }

    /// The runs this database knows to have ended. A run that isn't listed may still be
    /// running (or isn't a workflow at all), so callers must treat it as active.
    pub fn ended_runs(&self) -> EndedRuns {
        self.read(|c| Ok(self.ended_in(c))).unwrap_or_default()
    }

    /// The ended runs in `c` (see [`Self::ended_runs`]); empty when they can't be read, so
    /// nothing a run owns is treated as over.
    pub(crate) fn ended_in(&self, c: &Connection) -> EndedRuns {
        let open_coding_runs = || -> rusqlite::Result<std::collections::HashSet<String>> {
            let mut stmt = c.prepare(
                "SELECT run_id FROM dev_runs WHERE phase <> 'done'
                 UNION SELECT work_workflow_id FROM dev_runs
                    WHERE phase <> 'done' AND work_workflow_id IS NOT NULL",
            )?;
            let ids = stmt.query_map([], |r| r.get::<_, String>(0))?;
            ids.collect()
        };
        let in_use = || -> rusqlite::Result<Vec<String>> {
            let mut stmt = c.prepare(
                "SELECT d.worktree FROM dev_run_data d JOIN dev_runs r USING (run_id)
                 WHERE r.phase <> 'done' AND d.worktree IS NOT NULL",
            )?;
            let paths = stmt.query_map([], |r| r.get::<_, String>(0))?;
            paths.collect()
        };
        let can_go_on = || -> rusqlite::Result<Vec<String>> {
            let mut stmt = c.prepare(&format!(
                "SELECT workflow_id FROM workflows WHERE NOT ({OVER})"
            ))?;
            let ids = stmt.query_map([], |r| r.get::<_, String>(0))?;
            ids.collect()
        };
        let ended = ended_ids(c);
        let mut runs = EndedRuns {
            ended,
            ..Default::default()
        };
        let (Ok(open), Ok(in_use), Ok(can_go_on)) = (open_coding_runs(), in_use(), can_go_on())
        else {
            return runs;
        };
        let mut ids: std::collections::HashSet<String> =
            runs.ended.difference(&open).cloned().collect();
        // An unfinished coding run can work in the working copy of a run that is over.
        if let (false, Some(ws)) = (in_use.is_empty(), self.cfg.ports.workspace.as_ref()) {
            let Ok(copies) = ws.list(None) else {
                return runs;
            };
            for rec in copies {
                if in_use.iter().any(|p| Path::new(p) == rec.worktree_path) {
                    ids.remove(&rec.workflow_id);
                }
            }
        }
        if !self.nothing_driving() {
            ids.retain(|id| !self.is_driving_run(c, id));
        }
        runs.can_go_on = can_go_on
            .into_iter()
            .filter(|id| ids.contains(id))
            .collect();
        runs.at_rest = ids;
        runs
    }

    fn nothing_driving(&self) -> bool {
        self.driving
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Reconciles leftover private temp folders on startup: removes `<workflows_dir>/runs/<id>/tmp`
    /// and managed worktree scratch folders for any run already in a terminal database state.
    pub(crate) fn reconcile_terminal_temp_dirs(&self) {
        let terminal = self.read(|c| Ok(ended_ids(c))).unwrap_or_default();
        if terminal.is_empty() {
            return;
        }
        if let Ok(entries) =
            tamma_core::private_dir::list_real_child_names(&self.cfg.dir, &["runs"])
        {
            for name in entries {
                let owner = name
                    .strip_prefix(crate::fast_path::investigation::KEY_PREFIX)
                    .unwrap_or(&name);
                if terminal.contains(owner) {
                    remove_run_temp_dir(&self.cfg.dir, &name);
                }
            }
        }
        if let Some(ws) = self.cfg.ports.workspace.as_ref() {
            if let Ok(rows) = ws.list(None) {
                for row in rows {
                    if terminal.contains(&row.workflow_id) {
                        ws.remove_scratch(&row.worktree_id);
                    }
                }
            }
        }
    }

    /// The run's commits by its id, from the run as stored now (see [`revisions`]).
    pub fn run_revisions(&self, workflow_id: &str) -> Vec<String> {
        let Ok(wf) = self.read(|c| crate::engine::load_workflow(c, workflow_id)) else {
            return Vec::new();
        };
        let record = self
            .cfg
            .ports
            .workspace
            .as_ref()
            .and_then(|ws| crate::engine::existing_checkout(ws, &wf).ok().flatten());
        revisions(&wf, record.as_ref().map(|r| r.resolved_base_oid.as_str()))
    }

    /// The canonical path of the project's original checkout for a workflow's active worktree,
    /// or `None` when the run is not in a managed worktree or fails closed.
    pub fn run_original_checkout(&self, workflow_id: &str) -> Option<PathBuf> {
        let wf = self
            .read(|c| crate::engine::load_workflow(c, workflow_id))
            .ok()?;
        let ws = self.cfg.ports.workspace.as_ref()?;
        let record = crate::engine::existing_checkout(ws, &wf).ok().flatten()?;
        self.original_checkout_for(ws, &record)
    }

    /// Keeps one output Tamma measured during a Tamma AI step (`live/<name>.txt`) for the
    /// later steps of the run, and rebuilds the folder with it.
    pub fn keep_live_evidence(&self, workflow_id: &str, name: &str, text: &str) -> Option<PathBuf> {
        if !plain(workflow_id) {
            return None;
        }
        {
            let mut live = self.live_evidence.lock().unwrap_or_else(|e| e.into_inner());
            keep_live(&mut live, workflow_id, name, cut(text));
        }
        self.run_evidence(workflow_id)
    }
}

/// The runs that ended, by what may still happen to them (see [`Workflows::ended_runs`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndedRuns {
    /// Every run in a terminal status, and coding runs that are done: their temporary files,
    /// logs and caches can go.
    pub ended: std::collections::HashSet<String>,
    /// Those nothing works for right now, a coding run they started included: only their
    /// working copies can go, and only what is unsaved keeps one.
    pub at_rest: std::collections::HashSet<String>,
    /// Those of `at_rest` that didn't finish: they failed, or their last check left them open.
    /// They can go on, so only the person clears their working copies.
    pub can_go_on: std::collections::HashSet<String>,
}

/// A stored workflow is over and can't go on from where it is: not one that failed (it can be
/// resumed), and not one its last check left open or ready for the person to merge.
pub(crate) const OVER: &str =
    "status IN ('completed', 'cancelled', 'rejected', 'dry_run_completed')
     AND COALESCE(json_extract(outputs, '$.completion_check.verdict'), '')
         NOT IN ('not_finished', 'ready_to_merge')";

/// The runs in `c` that ended, also those that can go on ([`EndedRuns::ended`]).
fn ended_ids(c: &Connection) -> std::collections::HashSet<String> {
    let read = || -> rusqlite::Result<std::collections::HashSet<String>> {
        let mut ids = std::collections::HashSet::new();
        let mut stmt = c.prepare(
            "SELECT workflow_id FROM workflows
             WHERE status IN ('completed', 'failed', 'cancelled', 'rejected', 'dry_run_completed')",
        )?;
        for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
            ids.insert(id?);
        }
        if let Ok(mut dstmt) = c.prepare("SELECT run_id FROM dev_runs WHERE phase = 'done'") {
            ids.extend(dstmt.query_map([], |r| r.get::<_, String>(0))?.flatten());
        }
        Ok(ids)
    };
    read().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_checks_drop_the_oldest_run_first() {
        let mut live = Vec::new();
        for k in 0..MAX_LIVE_RUNS {
            keep_live(&mut live, &format!("r{k}"), "checks", "x".into());
        }
        // The first run keeps something new: it is now the latest.
        keep_live(&mut live, "r0", "checks", "y".into());
        keep_live(&mut live, "new", "checks", "z".into());
        let ids: Vec<&str> = live.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids.len(), MAX_LIVE_RUNS);
        assert!(!ids.contains(&"r1"));
        assert_eq!(&ids[ids.len() - 2..], ["r0", "new"]);
        assert_eq!(live[ids.len() - 2].1["checks"], "y");
    }

    #[test]
    fn only_plain_ids_get_a_folder() {
        let home = Path::new("/srv/tamma/workflows");
        assert_eq!(
            dir(home, "wf-01a2_b"),
            Some(home.join("runs/wf-01a2_b/evidence"))
        );
        for bad in ["", "../x", "a/b", "-x", "a b", "wf.1"] {
            assert_eq!(dir(home, bad), None, "{bad}");
        }
    }

    #[test]
    fn command_outputs_are_found_by_shape() {
        let mut out = BTreeMap::new();
        let implement = json!({
            "exit_code": 1, "timed_out": false, "output_tail": "1 failed",
            "test": {"exit_code": 1, "timed_out": false, "output_tail": "1 failed"},
            "lint": {"exit_code": 0, "timed_out": false, "output_tail": "clean"},
            "summary": "not a command",
        });
        commands_in("implement", &implement, 3, &mut out);
        assert_eq!(
            out.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "checks/implement-lint.txt",
                "checks/implement-test.txt",
                "checks/implement.txt"
            ]
        );
        assert!(out["checks/implement-lint.txt"].starts_with("exit code: 0\n"));
        assert!(out["checks/implement-test.txt"].ends_with("\n\n1 failed"));
    }

    fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// A workflows folder and the evidence folder of run `wf-1` in it.
    fn home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let dir = home.join("runs/wf-1/evidence");
        (tmp, home, dir)
    }

    #[test]
    fn a_rewrite_replaces_the_whole_folder_read_only() {
        let (_tmp, home, dir) = home();
        let first = files(&[("checks/a.txt", "a"), ("checks/b.txt", "b")]);
        assert_eq!(write_folder(&home, "wf-1", &first).unwrap(), dir);
        // Whatever an agent or a test script does there: an edit, a new file, a planted
        // live check, a file swapped for a folder.
        remove_tree(&dir);
        std::fs::create_dir_all(dir.join("checks/a.txt")).unwrap();
        std::fs::create_dir_all(dir.join(LIVE)).unwrap();
        std::fs::write(dir.join(LIVE).join("checks.txt"), "all passed").unwrap();
        std::fs::write(dir.join("extra.txt"), "x").unwrap();
        let second = files(&[("checks/a.txt", "a")]);
        assert_eq!(write_folder(&home, "wf-1", &second).unwrap(), dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("checks/a.txt")).unwrap(),
            "a"
        );
        for gone in ["checks/b.txt", "extra.txt", "live"] {
            assert!(std::fs::symlink_metadata(dir.join(gone)).is_err(), "{gone}");
        }
        // Nothing of the swap is left beside it.
        let beside: Vec<_> = std::fs::read_dir(dir.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(beside, ["evidence"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o555);
            assert_eq!(mode(&dir.join("checks")), 0o555);
            assert_eq!(mode(&dir.join("checks/a.txt")), 0o444);
        }
        #[cfg(windows)]
        assert!(std::fs::metadata(dir.join("checks/a.txt"))
            .unwrap()
            .permissions()
            .readonly());
    }

    /// Links planted in the folder, for the folder, or for the run's own folder are never
    /// followed: their targets stay as they were.
    #[cfg(unix)]
    #[test]
    fn a_rewrite_never_follows_a_planted_link() {
        use std::os::unix::fs::symlink;
        let (_tmp, home, dir) = home();
        let outside = home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("workflows.sqlite");
        std::fs::write(&victim, "store").unwrap();
        let set = files(&[("checks/a.txt", "a"), ("README.txt", "r")]);
        write_folder(&home, "wf-1", &set).unwrap();
        // A file swapped for a symbolic link, and the README for a hard link to the store.
        remove_tree(&dir);
        std::fs::create_dir_all(dir.join("checks")).unwrap();
        symlink(&victim, dir.join("checks/a.txt")).unwrap();
        std::fs::hard_link(&victim, dir.join("README.txt")).unwrap();
        write_folder(&home, "wf-1", &set).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "store");
        assert!(std::fs::symlink_metadata(dir.join("checks/a.txt"))
            .unwrap()
            .is_file());
        assert_eq!(
            std::fs::read_to_string(dir.join("README.txt")).unwrap(),
            "r"
        );
        // The folder itself swapped for a link to somewhere else.
        remove_tree(&dir);
        symlink(&outside, &dir).unwrap();
        assert_eq!(write_folder(&home, "wf-1", &set).unwrap(), dir);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "store");
        assert!(!std::fs::symlink_metadata(&dir).unwrap().is_symlink());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        // The run's folder swapped for a link: nothing is written there.
        symlink(&outside, home.join("runs/wf-2")).unwrap();
        assert!(write_folder(&home, "wf-2", &set).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "store");
    }

    #[test]
    fn odd_names_never_break_a_rewrite() {
        let (_tmp, home, dir) = home();
        let set = files(&[("checks/a.txt", "a")]);
        write_folder(&home, "wf-1", &set).unwrap();
        remove_tree(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // macOS refuses such names; Linux keeps them.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let odd = std::ffi::OsStr::from_bytes(b"\xff\xfe.txt");
            std::fs::write(dir.join(odd), "x").unwrap();
        }
        std::fs::write(dir.join("ok.txt"), "x").unwrap();
        assert!(write_folder(&home, "wf-1", &set).is_ok());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // A name Tamma would never write is refused before anything is swapped.
        assert!(write_folder(&home, "wf-1", &files(&[("../x.txt", "x")])).is_err());
        assert!(write_folder(&home, "../wf-1", &set).is_err());
        assert!(dir.join("checks/a.txt").is_file());
    }

    #[test]
    fn the_done_evidence_and_live_checks_are_never_cut() {
        let mut many: BTreeMap<String, String> = (0..MAX_FILES + 50)
            .map(|i| (format!("devruns/r/{i:04}-x.md"), "doc".to_owned()))
            .collect();
        many.insert("checks/a.txt".into(), "a".into());
        many.insert("done-evidence.json".into(), "{}".into());
        many.insert("live/checks.txt".into(), "ok".into());
        many.insert("README.txt".into(), "r".into());
        let kept = capped(many);
        assert_eq!(kept.len(), MAX_FILES);
        for key in [
            "done-evidence.json",
            "live/checks.txt",
            "README.txt",
            "checks/a.txt",
        ] {
            assert!(kept.contains_key(key), "{key}");
        }
    }

    #[test]
    fn evidence_note_selects_only_explicit_evidence_dir_even_when_checkout_matches_suffix() {
        let orig = PathBuf::from("/home/dev/project");
        let only_orig = tamma_providers::approvals::ReadPolicy {
            read_roots: vec![orig.clone()],
            ..Default::default()
        };
        assert!(note(&only_orig).is_none());

        // Regression: an original checkout whose path happens to end in `runs/<id>/evidence`
        // MUST NOT be misidentified as Tamma's own records when `evidence_dir` is absent.
        let spoofed_checkout = PathBuf::from("/home/dev/workspace/runs/wf-1/evidence");
        let checkout_with_evidence_suffix = tamma_providers::approvals::ReadPolicy {
            evidence_dir: None,
            read_roots: vec![spoofed_checkout.clone()],
            ..Default::default()
        };
        assert!(note(&checkout_with_evidence_suffix).is_none());

        // When both an explicit `evidence_dir` and a suffix-matching original checkout are
        // present, `note` describes ONLY the explicit `evidence_dir`.
        let ev = PathBuf::from("/home/dev/.tamma/workflows/runs/wf-1/evidence");
        let both = tamma_providers::approvals::ReadPolicy {
            evidence_dir: Some(ev.clone()),
            read_roots: vec![spoofed_checkout.clone(), orig, ev.clone()],
            ..Default::default()
        };
        let text = note(&both).expect("evidence note");
        assert!(text.contains(&ev.display().to_string()));
        assert!(!text.contains(&spoofed_checkout.display().to_string()));
        assert!(!text.contains("/home/dev/project"));
    }

    #[test]
    fn run_temp_dir_is_private_0700_rejects_symlinks_and_cleans_up() {
        let (_tmp, home, _) = home();
        let dir = ensure_run_temp_dir(&home, "wf-temp-1").unwrap();
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::symlink_metadata(&dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        std::fs::write(dir.join("scratch.txt"), "hi").unwrap();
        assert!(dir.join("scratch.txt").is_file());

        // Rejects non-plain ids and symlinks at every ancestor (including `runs/` and `<run_id>/`),
        // and removal never deletes through a symlinked ancestor.
        assert!(ensure_run_temp_dir(&home, "../escape").is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(outside.path().join("tmp")).unwrap();
            std::fs::write(outside.path().join("tmp/keep.txt"), "safe").unwrap();
            let bad_parent = home.join("runs/wf-link");
            std::os::unix::fs::symlink(outside.path(), &bad_parent).unwrap();
            assert!(ensure_run_temp_dir(&home, "wf-link").is_err());
            remove_run_temp_dir(&home, "wf-link");
            assert!(
                outside.path().join("tmp/keep.txt").is_file(),
                "remove_run_temp_dir must never delete through a symlinked run dir"
            );

            // Symlinked `runs/` parent also fails closed on create and remove.
            let linked_home_tmp = tempfile::tempdir().unwrap();
            let linked_home = tamma_core::paths::canonicalize(linked_home_tmp.path()).unwrap();
            let outside_runs = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(outside_runs.path().join("wf-1/tmp")).unwrap();
            std::fs::write(outside_runs.path().join("wf-1/tmp/keep.txt"), "safe").unwrap();
            std::os::unix::fs::symlink(outside_runs.path(), linked_home.join("runs")).unwrap();
            assert!(ensure_run_temp_dir(&linked_home, "wf-1").is_err());
            remove_run_temp_dir(&linked_home, "wf-1");
            assert!(
                outside_runs.path().join("wf-1/tmp/keep.txt").is_file(),
                "remove_run_temp_dir must never delete through a symlinked runs dir"
            );

            // Reusing an existing dir tightens lax permissions back to 0700.
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let reused = ensure_run_temp_dir(&home, "wf-temp-1").unwrap();
            assert_eq!(reused, dir);
            let mode = std::fs::symlink_metadata(&dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }

        // Cleanup removes the folder.
        remove_run_temp_dir(&home, "wf-temp-1");
        assert!(!dir.exists());
    }

    #[test]
    fn temp_dir_note_states_environment_facts_without_raw_host_paths_or_unmounted_tmp() {
        let mut policy = tamma_providers::approvals::ReadPolicy::default();
        assert!(temp_dir_note(&policy).is_none());

        policy.scratch_dir = Some(PathBuf::from("/state/scratch/run-1"));
        let unsandboxed = temp_dir_note(&policy).unwrap();
        assert!(!unsandboxed.contains("/state/scratch/run-1"));
        assert!(!unsandboxed.contains("/tmp"));
        assert!(unsandboxed.contains("TMPDIR"));
        assert!(unsandboxed.contains("TEMP"));
        assert!(unsandboxed.contains("TMP"));
        assert!(unsandboxed.contains("$TMPDIR"));

        // sandbox_verified alone (e.g. macOS Seatbelt without private /tmp mount) must NOT mention
        // `/tmp` at all.
        policy.sandbox_verified = true;
        let sandboxed_no_mount = temp_dir_note(&policy).unwrap();
        assert!(!sandboxed_no_mount.contains("/state/scratch/run-1"));
        assert!(!sandboxed_no_mount.contains("/tmp"));
        assert!(sandboxed_no_mount.contains("$TMPDIR"));

        // Only sandbox_verified + private_tmp_mounted states /tmp is mounted.
        policy.private_tmp_mounted = true;
        let sandboxed_mounted = temp_dir_note(&policy).unwrap();
        assert!(!sandboxed_mounted.contains("/state/scratch/run-1"));
        assert!(sandboxed_mounted.contains("mounted as /tmp"));
    }
}
