//! The `git-commit-push` workflow: an agent's commit (and push) through the staged-secret
//! guard (see `docs/spec/REPO-HYGIENE-CONTRACT.md`).
//!
//! Steps: `stage` → `hygiene-check` → `approve` → `commit` → `push` → `report`. Every step runs
//! on this computer as a [`StageDef::Local`] step, in the agent's own checkout (its top level,
//! never a parent repository), and every step that changes it holds the repository lock.
//!
//! * `stage` reads what `git commit` would record (the index against `HEAD`). It never stages
//!   anything itself. A detached `HEAD` fails.
//! * `hygiene-check` runs the shared name-only check over that set, and over the commits a push
//!   would send when the run pushes. A secret gives `secret-staged` (or `secret-tracked`) and
//!   the run ends `blocked-secret`. A check that cannot run gives `failed` (fail closed).
//! * `approve` follows the automation dial through the governed gate, at the highest of the
//!   run's actions (`effect:repo.commit`, `effect:repo.push`, `effect:repo.push.default`). Its
//!   revision is `g{generation}:{fingerprint}`, the fingerprint covering the action key, the
//!   staged (path, mode, blob) triples, and for a push the remote, its URL, the destination,
//!   whether it is the default branch, the tip and the commits it would send. Anything else
//!   is a new question; the old answer is void (and its card is closed).
//! * `commit` takes the lock and works the plan out again, asking again if it changed. The
//!   hook reader ([`crate::hook_commands`]) classifies what would run. The hook gate asks at
//!   the highest level, and a no commits with hooks disabled. An answer covers the setup and
//!   commands as checked. After the commit, each commit in `before..after` is checked: a
//!   secret, a commit of another shape, or an unapproved path is taken back by compare-and-swap
//!   on the starting branch. A failed commit that moved the branch is also taken back. On
//!   restart, recovery touches nothing when the branch moved elsewhere.
//! * The checkout guard ([`tamma_git::repo_guard`]) verifies the original git folders and
//!   protected settings before operations that can launch another program.
//! * `push` takes the lock, asks the remote again, checks the range again and pushes only
//!   what was approved (the target, and the approved commits plus the new one); anything else
//!   asks again. Never forced; no submodules or tags ride along.
//! * `report` records `REPO.COMMIT_PUSH.RECORDED`, closes leftover questions and clears the
//!   commit message.
//!
//! Privacy: the commit message lives only in the local `git_commit_push_runs` row until the
//! run ends. Run outputs, events, task text, receipts and tool answers carry enums and counts.
//! The names of changed hook files, and the commands the hooks run, are on the person's card
//! only (the task's subject, which events don't carry); `REPO.COMMIT_PUSH.HOOKS_CHECKED`
//! carries counts and closed codes. A failed commit's or push's own output goes to the agent that asked,
//! in its tool answer, and nowhere else.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::hook_commands::{HookInput, HookOp, HookReport};
use crate::repo_hygiene::LocalOp;
use crate::Workflows;
use tamma_git::hook_setup::HookBaseline;
use tamma_git::hygiene::{
    self as hy, ChangeSet, CheckOutcome, Counts, Hooks, PushRange, PushTarget, Ran, Report,
};

pub const DEFINITION_ID: &str = "git-commit-push";
pub const EVENT: &str = "REPO.COMMIT_PUSH.RECORDED";
pub const TRIGGERS: &[&str] = &["agent-commit", "agent-push"];
pub const SOURCES: &[&str] = crate::repo_hygiene::SOURCES;

/// `stage`: reading the index (`git.read`, level 1).
pub const STAGE_KEY: &str = "tool:git_status";
/// `hygiene-check` and `report`: the name-only check (`agent.audit.secrets`, level 10).
pub const CHECK_KEY: &str = "platform-task:repo.hygiene.check";
/// `commit` (`repo.commit`, level 40).
pub const COMMIT_KEY: &str = "effect:repo.commit";
/// `push` to a branch other than the remote's default (`repo.push`, level 60).
pub const PUSH_KEY: &str = "effect:repo.push";
/// `push` onto the remote's default branch (`git.push.default`, level 97).
pub const PUSH_DEFAULT_KEY: &str = "effect:repo.push.default";
/// Running the project's git hooks (`repo.commit.hooks_changed`), asked at the level of what
/// they run ([`crate::hook_commands`]).
pub const HOOKS_KEY: &str = "effect:repo.commit.hooks_changed";
/// What a hook check found: counts and closed codes only.
pub const HOOKS_EVENT: &str = "REPO.COMMIT_PUSH.HOOKS_CHECKED";

/// Longest commit message accepted (bytes).
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

/// Every step outcome a receipt may carry, per step (the contract's lists).
pub const STEP_OUTCOMES: &[(&str, &[&str])] = &[
    ("stage", &["staged", "nothing-to-commit", "failed"]),
    (
        "hygiene-check",
        &[
            "clean",
            "gaps-found",
            "secret-staged",
            "secret-tracked",
            "failed",
        ],
    ),
    (
        "approve",
        &["not-needed", "waiting-approval", "approved", "declined"],
    ),
    ("commit", &["committed", "failed"]),
    (
        "push",
        &[
            "pushed",
            "not-requested",
            "blocked-secret",
            "no-remote",
            "failed",
        ],
    ),
    ("report", &["reported"]),
];

/// Why a step stopped (`reason` in its output and in the run's status).
pub const REASONS: &[&str] = &[
    "unavailable",
    "unsafe-config",
    "detached",
    "off-branch",
    "nothing-to-commit",
    "already-staged",
    "invalid-paths",
    "secret",
    "declined",
    "hook-failed",
    "git",
    "changed",
];

/// The run outcomes (`waiting-approval` is the paused status, not a final one).
pub const WORKFLOW_OUTCOMES: &[&str] = &[
    "committed",
    "pushed",
    "nothing-to-commit",
    "blocked-secret",
    "waiting-approval",
    "declined",
    "failed",
];

pub fn definition() -> WorkflowDefinition {
    let step = |id: &str, op| StageDef::Local {
        stage_id: id.into(),
        op,
    };
    WorkflowDefinition {
        id: DEFINITION_ID.into(),
        version: 1,
        title: "Commit and push".into(),
        description: "Commit an agent's staged changes, and push them when asked, after a name-only check that no secret file is staged or pushed.".into(),
        stages: vec![
            step("stage", LocalOp::CommitStage),
            step("hygiene-check", LocalOp::CommitCheck),
            step("approve", LocalOp::CommitApprove),
            step("commit", LocalOp::CommitRun),
            step("push", LocalOp::CommitPush),
            step("report", LocalOp::CommitReport),
        ],
        deliverable_stage: None,
    }
}

fn done(output: Value) -> Step {
    Step::Done {
        capture: None,
        document_id: None,
        output: Some(output),
    }
}

fn failed(reason: &str) -> Result<Step> {
    Ok(done(json!({"outcome": "failed", "reason": reason})))
}

fn outcome<'a>(wf: &'a WorkflowRow, stage: &str) -> Option<&'a str> {
    wf.outputs.get(stage).and_then(|v| v["outcome"].as_str())
}

fn reason<'a>(wf: &'a WorkflowRow, stage: &str) -> Option<&'a str> {
    wf.outputs.get(stage).and_then(|v| v["reason"].as_str())
}

fn trigger_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["trigger"]
        .as_str()
        .filter(|t| TRIGGERS.contains(t))
        .unwrap_or("agent-commit")
}

fn source_of(wf: &WorkflowRow) -> &str {
    wf.params["input"]["source"]
        .as_str()
        .filter(|s| SOURCES.contains(s))
        .unwrap_or("agent-tool")
}

/// The agent asked for a push (whether or not one happens).
fn push_asked(wf: &WorkflowRow) -> bool {
    trigger_of(wf) == "agent-push" || wf.params["input"]["push"] == true
}

/// The run commits: an `agent-commit` run with something staged.
fn commit_needed(wf: &WorkflowRow) -> bool {
    trigger_of(wf) == "agent-commit" && outcome(wf, "stage") == Some("staged")
}

/// The run pushes: an `agent-push`, or an `agent-commit` that asked to push and has something
/// to commit. Only `agent-push` pushes without committing.
fn push_wanted(wf: &WorkflowRow) -> bool {
    trigger_of(wf) == "agent-push" || (wf.params["input"]["push"] == true && commit_needed(wf))
}

/// Secret files stopped the run (at the check, before asking, at the commit or at the push).
fn blocked_by_secret(wf: &WorkflowRow) -> bool {
    matches!(
        outcome(wf, "hygiene-check"),
        Some("secret-staged" | "secret-tracked")
    ) || reason(wf, "approve") == Some("secret")
        || reason(wf, "commit") == Some("secret")
        || outcome(wf, "push") == Some("blocked-secret")
}

/// The run outcome (see the contract).
fn workflow_outcome(wf: &WorkflowRow) -> &'static str {
    let check = outcome(wf, "hygiene-check");
    if matches!(outcome(wf, "stage"), None | Some("failed"))
        || matches!(check, None | Some("failed"))
    {
        return "failed";
    }
    if blocked_by_secret(wf) {
        return "blocked-secret";
    }
    if outcome(wf, "approve") == Some("declined")
        || reason(wf, "commit") == Some("declined")
        || reason(wf, "push") == Some("declined")
    {
        return "declined";
    }
    if reason(wf, "commit") == Some("nothing-to-commit")
        || (outcome(wf, "stage") == Some("nothing-to-commit") && trigger_of(wf) == "agent-commit")
    {
        return "nothing-to-commit";
    }
    let errored = ["approve", "commit", "push"].iter().any(|s| {
        outcome(wf, s) == Some("failed") || wf.outputs.get(*s).is_some_and(|v| v["error"] == true)
    });
    if errored {
        return "failed";
    }
    match (outcome(wf, "commit"), outcome(wf, "push")) {
        (_, Some("pushed")) => "pushed",
        (Some("committed"), _) => "committed",
        _ => "failed",
    }
}

/// The counts the run reports: those of the step a secret stopped it at, else the check's.
fn run_counts(wf: &WorkflowRow) -> Counts {
    let of = |stage: &str| -> Option<Counts> {
        serde_json::from_value(wf.outputs.get(stage)?.get("counts")?.clone()).ok()
    };
    ["push", "commit", "approve"]
        .iter()
        .filter_map(|s| of(s))
        .find(|c| c.secret > 0)
        .or_else(|| of("hygiene-check"))
        .unwrap_or_default()
}

/// A failed commit's or push's output, for the agent's tool answer only. In memory: never
/// stored, logged or sent.
static RUN_OUTPUT: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Requested paths that moved on disk after staging while the commit still succeeded (for example,
/// a hook that reformatted a file without staging it), for the agent's tool answer only. Never
/// stored, logged or sent in events or receipts.
static RUN_NEWER_FILES: Mutex<Vec<(String, Vec<String>)>> = Mutex::new(Vec::new());

/// Most outputs kept at once; past it, the oldest goes.
const KEPT_OUTPUTS: usize = 64;

fn keep_output(workflow_id: &str, text: String) {
    let mut all = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(id, _)| id != workflow_id);
    if all.len() >= KEPT_OUTPUTS {
        all.remove(0);
    }
    all.push((workflow_id.to_owned(), text));
}

fn keep_newer_files(workflow_id: &str, files: Vec<String>) {
    let mut all = RUN_NEWER_FILES.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(id, _)| id != workflow_id);
    if all.len() >= KEPT_OUTPUTS {
        all.remove(0);
    }
    all.push((workflow_id.to_owned(), files));
}

/// Serialises starts: two calls for one checkout never both start a run.
static STARTING: Mutex<()> = Mutex::new(());

/// The local record of a run (the commit message and paths never leave it).
struct RunRow {
    message: Option<String>,
    paths: Option<Vec<String>>,
    approved: Option<String>,
    approved_plan: Option<Value>,
    announced: Option<String>,
    original: Option<PathBuf>,
    baseline: Option<HookBaseline>,
    pre_commit_head: Option<String>,
    pre_commit_branch: Option<String>,
    commit_expect: Option<Expect>,
    committing: bool,
    commit_oid: Option<String>,
    commit_files: u64,
}

/// What a commit may record, saved before it starts: the approved staged set's fingerprint
/// (when no hook runs, the commit holds exactly that) and its paths, hashed (a hook may change
/// an approved file, never add another). Local only.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Expect {
    fingerprint: Option<String>,
    paths: BTreeSet<String>,
}

impl Expect {
    fn of(staged: &ChangeSet, hooks_run: bool) -> Self {
        Expect {
            fingerprint: (!hooks_run).then(|| staged.fingerprint()),
            paths: staged.entries.iter().map(|e| sha(&[&e.path])).collect(),
        }
    }

    /// Whether `recorded` is what this allows.
    fn allows(&self, recorded: &ChangeSet) -> bool {
        self.fingerprint
            .as_ref()
            .is_none_or(|fp| recorded.fingerprint() == *fp)
            && recorded
                .entries
                .iter()
                .all(|e| self.paths.contains(&sha(&[&e.path])))
    }
}

/// The agent's checkout, verified: its own top level, with the workspace that locks it.
struct Checkout {
    repo: PathBuf,
    git: tamma_git::Git,
    ws: Arc<tamma_git::Workspace>,
    id: tamma_git::RepoIdentity,
}

/// What a run would do now, and the fingerprint an approval of it covers.
struct Plan {
    key: String,
    staged: Option<ChangeSet>,
    target: Option<PushTarget>,
    range: Option<PushRange>,
    fingerprint: String,
}

impl Plan {
    fn files(&self) -> usize {
        match (&self.staged, &self.range) {
            (Some(s), _) => s.entries.len(),
            (None, Some(r)) => r.changes.entries.len(),
            _ => 0,
        }
    }

    /// The check that stops it, if a secret is staged or would be pushed.
    fn secret(&self) -> Option<Report> {
        if let Some(s) = &self.staged {
            let (r, _) = s.check(CheckOutcome::SecretStaged);
            if r.counts.secret > 0 {
                return Some(r);
            }
        }
        if let Some(range) = &self.range {
            let (r, _) = range.changes.check(CheckOutcome::SecretTracked);
            if r.counts.secret > 0 {
                return Some(r);
            }
        }
        None
    }

    /// What a later step checks the push against. Local only.
    fn record(&self) -> Value {
        json!({
            "key": self.key,
            "identity": self.target.as_ref().map(PushTarget::identity),
            "tip": self.target.as_ref().map(|t| t.tip.clone()),
            "commits": self.range.as_ref().map(|r| r.commits.clone()),
        })
    }
}

/// What a question asks for.
#[derive(Clone, Copy)]
enum Ask {
    Commit,
    CommitAndPush,
    Push,
}

/// Whether the hooks run.
enum HookChoice {
    Run,
    Off,
    Stop(Step),
}

fn sha(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    hex::encode(h.finalize())
}

/// What the hooks for `op` in `co` would run (`None`: the hooks folder can't be found).
fn hook_report(co: &Checkout, op: HookOp, staged: &[String]) -> Option<HookReport> {
    let dir = tamma_git::hook_setup::hooks_dir(&co.git, &co.repo).ok()?;
    let git_dirs = tamma_git::hook_setup::git_dirs(&co.git, &co.repo).ok()?;
    Some(crate::hook_commands::resolve(&HookInput {
        top: &co.repo,
        hooks_dir: &dir,
        git_dirs: &git_dirs,
        op,
        staged,
        // An unknown home folder makes husky's startup files opaque.
        home: std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|h| !h.is_empty())
            .map(PathBuf::from),
        xdg_config: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        // Until the agent sandbox (#316) is verified, nothing runs in one.
        sandbox_verified: false,
    }))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Workflows {
    fn cp_intent(wf: &WorkflowRow) -> &str {
        wf.params["input"]["intent"].as_str().unwrap_or_default()
    }

    /// The agent's checkout, with the git its commands run with. Fails closed
    /// (`unavailable`) without the workspace that locks it, or when the folder isn't the top
    /// level of a repository (git would walk up to a parent one); `unsafe-config` when its git
    /// folders or its own settings fail [`tamma_git::repo_guard`].
    fn cp_checkout(&self, wf: &WorkflowRow) -> std::result::Result<Checkout, &'static str> {
        const UNAVAILABLE: &str = "unavailable";
        let ws = self.cfg.ports.workspace.clone().ok_or(UNAVAILABLE)?;
        let repo = wf.params["repo_path"]
            .as_str()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .ok_or(UNAVAILABLE)?;
        let plain = ws.git().clone();
        let id = tamma_git::RepoIdentity::discover(&plain, &repo).map_err(|_| UNAVAILABLE)?;
        if std::fs::canonicalize(&id.toplevel).ok().as_ref() != Some(&repo) {
            return Err(UNAVAILABLE);
        }
        let row = self
            .cp_row(wf)
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAVAILABLE)?;
        let recorded = row.baseline.as_ref().and_then(|b| b.repo.as_ref());
        let git = tamma_git::repo_guard::guard(&plain, &repo, row.original.as_deref(), recorded)
            .map_err(|_| "unsafe-config")?;
        Ok(Checkout { repo, git, ws, id })
    }

    fn cp_row(&self, wf: &WorkflowRow) -> Result<Option<RunRow>> {
        let intent = Self::cp_intent(wf).to_owned();
        self.read(|c| {
            Ok(c.query_row(
                "SELECT message, approved_fingerprint, approved_plan, announced, original_path,
                        hook_baseline, pre_commit_head, committing, commit_oid, commit_files,
                        pre_commit_branch, commit_expect, paths
                 FROM git_commit_push_runs WHERE intent_id = ?1",
                [&intent],
                |r| {
                    let json = |i: usize| -> rusqlite::Result<Option<Value>> {
                        Ok(r.get::<_, Option<String>>(i)?
                            .and_then(|s| serde_json::from_str(&s).ok()))
                    };
                    Ok(RunRow {
                        message: r.get(0)?,
                        paths: json(12)?.and_then(|v| serde_json::from_value(v).ok()),
                        approved: r.get(1)?,
                        approved_plan: json(2)?,
                        announced: r.get(3)?,
                        original: r.get::<_, Option<String>>(4)?.map(PathBuf::from),
                        baseline: json(5)?.and_then(|v| serde_json::from_value(v).ok()),
                        pre_commit_head: r.get(6)?,
                        committing: r.get::<_, i64>(7)? != 0,
                        commit_oid: r.get(8)?,
                        commit_files: r.get::<_, Option<i64>>(9)?.unwrap_or(0).max(0) as u64,
                        pre_commit_branch: r.get(10)?,
                        commit_expect: json(11)?.and_then(|v| serde_json::from_value(v).ok()),
                    })
                },
            )
            .optional()?)
        })
    }

    /// Sets local columns of the run's row.
    fn cp_update(&self, wf: &WorkflowRow, sets: &[(&str, rusqlite::types::Value)]) -> Result<()> {
        const COLUMNS: &[&str] = &[
            "approved_fingerprint",
            "approved_plan",
            "announced",
            "pre_commit_head",
            "pre_commit_branch",
            "commit_expect",
            "hook_files",
            "committing",
            "commit_oid",
            "commit_files",
            "message",
        ];
        let intent = Self::cp_intent(wf).to_owned();
        self.tx(|tx| {
            for (column, value) in sets {
                if !COLUMNS.contains(column) {
                    return Err(WorkflowError::internal("unknown column"));
                }
                tx.execute(
                    &format!("UPDATE git_commit_push_runs SET {column} = ?2 WHERE intent_id = ?1"),
                    params![intent, value],
                )?;
            }
            Ok(())
        })
    }

    pub(crate) fn run_commit_push(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        op: LocalOp,
    ) -> Result<Step> {
        match op {
            LocalOp::CommitStage => self.cp_stage(wf),
            LocalOp::CommitCheck => self.cp_check(wf),
            LocalOp::CommitApprove => self.cp_approve(wf),
            LocalOp::CommitRun => self.cp_commit(wf),
            LocalOp::CommitPush => self.cp_push(wf),
            LocalOp::CommitReport => self.cp_report(wf, stage_id),
            _ => Err(WorkflowError::internal("not a commit step")),
        }
    }

    /// Guarded git for daemon-side staging of agent-supplied paths: builds on `co.git`
    /// (`repo_guard::guard`, matching merge-back at `worktrees.rs`) so the person's own global
    /// filters (and standard Git LFS) stay active while hooks, lazy fetch, and transports are
    /// switched off and `programs::take_back` + `refuse_repo_only_filters` refuse any
    /// repository-defined filter driver.
    ///
    /// Uses [`tamma_git::programs::no_hooks`] (a non-directory path) rather than
    /// `Workspace::empty_hooks_dir` so `git-lfs filter-process` cannot write hooks into the
    /// shared empty-hooks directory while staging.
    fn cp_stage_git(co: &Checkout) -> std::result::Result<tamma_git::Git, &'static str> {
        let mut hooks_opt = std::ffi::OsString::from("core.hooksPath=");
        hooks_opt.push(tamma_git::programs::no_hooks());
        Ok(co
            .git
            .with_defaults([std::ffi::OsString::from("-c"), hooks_opt])
            .with_env("GIT_NO_LAZY_FETCH", "1")
            .with_env("GIT_ALLOW_PROTOCOL", ""))
    }

    /// Private (`0700`) temporary folder under `<state_root>/workflows/tmp/` for staging indexes,
    /// isolated from system `/tmp` and unreachable from sandboxed commands.
    fn cp_temp_index_dir(&self) -> std::result::Result<tempfile::TempDir, &'static str> {
        let root = tamma_core::private_dir::ensure_private_dir(&self.cfg.dir, &["tmp"])
            .map_err(|_| "unavailable")?;
        tempfile::Builder::new()
            .prefix("idx-")
            .tempdir_in(&root)
            .map_err(|_| "unavailable")
    }

    /// Maps a [`tamma_git::nested::stage_paths`] error to a closed workflow reason.
    fn cp_stage_error_reason(err: &tamma_git::GitError) -> &'static str {
        match err {
            tamma_git::GitError::RepositoryPrograms(_) => "unsafe-config",
            tamma_git::GitError::Conflict(_) | tamma_git::GitError::Command { .. } => {
                "invalid-paths"
            }
            _ => "unavailable",
        }
    }

    /// Stages `paths` into `tmp_index` seeded from `commit`, then verifies against a
    /// stat-cache-free tree index that every requested path matches disk. If anything still
    /// differs, restages once and refuses with `changed` if it still differs.
    fn cp_stage_into_temp_index(
        stage_git: &tamma_git::Git,
        repo: &Path,
        commit: Option<&str>,
        paths: &[String],
        work_dir: &Path,
        tmp_index: &Path,
    ) -> std::result::Result<(), &'static str> {
        for attempt in 0..2 {
            hy::seed_temp_index_at(stage_git, repo, commit, tmp_index)
                .map_err(|_| "unavailable")?;
            tamma_git::nested::stage_paths(stage_git, repo, Some(tmp_index), paths)
                .map_err(|e| Self::cp_stage_error_reason(&e))?;
            let differing =
                hy::paths_differing_from_index(stage_git, repo, tmp_index, paths, work_dir)
                    .map_err(|_| "unavailable")?;
            if differing.is_empty() {
                return Ok(());
            }
            if attempt == 1 {
                return Err("changed");
            }
        }
        Err("changed")
    }

    /// The [`ChangeSet`] that committing this run would record right now.
    ///
    /// * Without `paths`, reads the checkout's existing index (`hy::staged`).
    /// * With `paths`, refuses if the checkout's index already has staged changes
    ///   (`already-staged`, so nothing a person staged in a shared folder is ever swept in or
    ///   lost), then previews staging `paths` into a disposable private temporary index seeded
    ///   from a copy of the checkout's real index without touching `.git/index`.
    fn cp_staged_for(
        &self,
        co: &Checkout,
        row: &RunRow,
    ) -> std::result::Result<ChangeSet, &'static str> {
        let Some(paths) = row.paths.as_deref() else {
            return hy::staged(&co.git, &co.repo).map_err(|_| "unavailable");
        };
        let existing = hy::staged(&co.git, &co.repo).map_err(|_| "unavailable")?;
        if !existing.is_empty() {
            return Err("already-staged");
        }
        tamma_git::nested::validate_checkout_paths(&co.repo, paths).map_err(|_| "invalid-paths")?;
        let stage_git = Self::cp_stage_git(co)?;
        let head = hy::head_commit(&stage_git, &co.repo).map_err(|_| "unavailable")?;
        let tmp_dir = self.cp_temp_index_dir()?;
        let tmp_index = tmp_dir.path().join("index");
        Self::cp_stage_into_temp_index(
            &stage_git,
            &co.repo,
            head.as_deref(),
            paths,
            tmp_dir.path(),
            &tmp_index,
        )?;
        hy::staged_in(&stage_git, &co.repo, Some(&tmp_index)).map_err(|_| "unavailable")
    }

    /// The plan for a commit and/or a push as things are now. `Err(reason)` when any part of it
    /// can't be worked out (fail closed).
    fn cp_plan(
        &self,
        co: &Checkout,
        row: &RunRow,
        commit: bool,
        push: bool,
    ) -> Result<std::result::Result<Plan, &'static str>> {
        // Errors can name files: they are never logged or stored.
        let staged = match commit {
            true => match self.cp_staged_for(co, row) {
                Ok(s) => Some(s),
                Err(reason) => return Ok(Err(reason)),
            },
            false => None,
        };
        let (target, range) = match push {
            true => {
                let Ok(empty_hooks) = co.ws.empty_hooks_dir() else {
                    return Ok(Err("unavailable"));
                };
                let Ok(t) = hy::push_target(&co.git, &co.repo, &empty_hooks) else {
                    return Ok(Err("unavailable"));
                };
                let Ok(r) = hy::push_range(&co.git, &co.repo, &t) else {
                    return Ok(Err("unavailable"));
                };
                (Some(t), Some(r))
            }
            false => (None, None),
        };
        let mut keys: Vec<&str> = Vec::new();
        if commit {
            keys.push(COMMIT_KEY);
        }
        if let Some(t) = &target {
            keys.push(if t.is_default() {
                PUSH_DEFAULT_KEY
            } else {
                PUSH_KEY
            });
        }
        // Highest effective level first; a disabled action sorts first, so the gate refuses it.
        let mut ranked: Vec<(bool, u8, &str)> = Vec::new();
        for key in keys {
            let r = self.read(|c| crate::policy::decide(c, key))?;
            let denied = r.decision == crate::governance::Decision::Denied;
            ranked.push((denied, r.min_autonomy, key));
        }
        ranked.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        let Some(&(_, _, key)) = ranked.first() else {
            return Ok(Err("unavailable"));
        };
        let staged_fp = staged
            .as_ref()
            .map(ChangeSet::fingerprint)
            .unwrap_or_default();
        let identity = target
            .as_ref()
            .map(PushTarget::identity)
            .unwrap_or_default();
        let tip = target.as_ref().map(|t| t.tip.clone()).unwrap_or_default();
        let range_fp = range
            .as_ref()
            .map(PushRange::fingerprint)
            .unwrap_or_default();
        let fingerprint = sha(&["v2", key, &staged_fp, &identity, &tip, &range_fp]);
        Ok(Ok(Plan {
            key: key.to_owned(),
            staged,
            target,
            range,
            fingerprint,
        }))
    }

    fn cp_stage(&self, wf: &WorkflowRow) -> Result<Step> {
        let co = match self.cp_checkout(wf) {
            Ok(co) => co,
            Err(reason) => return failed(reason),
        };
        if trigger_of(wf) == "agent-push" {
            return Ok(done(json!({"outcome": "nothing-to-commit"})));
        }
        // A commit on a detached HEAD would land on no branch.
        if hy::current_branch(&co.git, &co.repo).is_err() {
            return failed("detached");
        }
        if !Self::cp_on_run_branch(&co) {
            return failed("off-branch");
        }
        let Some(row) = self.cp_row(wf)? else {
            return failed("unavailable");
        };
        match self.cp_staged_for(&co, &row) {
            Err(reason) => failed(reason),
            Ok(set) if set.is_empty() => Ok(done(json!({"outcome": "nothing-to-commit"}))),
            Ok(set) => Ok(done(
                json!({"outcome": "staged", "files": set.entries.len()}),
            )),
        }
    }

    fn cp_check(&self, wf: &WorkflowRow) -> Result<Step> {
        let report = |r: Report| -> Result<Step> { Ok(done(serde_json::to_value(r)?)) };
        let commit = match outcome(wf, "stage") {
            Some("staged") => true,
            Some("nothing-to-commit") if trigger_of(wf) == "agent-push" => false,
            Some("nothing-to-commit") => {
                return report(Report {
                    outcome: CheckOutcome::Clean,
                    counts: Counts::default(),
                    tracked_secret: 0,
                })
            }
            _ => return report(Report::failed()),
        };
        let Ok(co) = self.cp_checkout(wf) else {
            return report(Report::failed());
        };
        let Some(row) = self.cp_row(wf)? else {
            return report(Report::failed());
        };
        // A staged secret is reported whether or not the push can be worked out.
        if commit {
            match self.cp_plan(&co, &row, true, false)? {
                Ok(staged) => {
                    if let Some(blocked) = staged.secret() {
                        return report(blocked);
                    }
                }
                Err(_) => return report(Report::failed()),
            }
        }
        let Ok(plan) = self.cp_plan(&co, &row, commit, push_wanted(wf))? else {
            return report(Report::failed());
        };
        if let Some(blocked) = plan.secret() {
            return report(blocked);
        }
        // Clean, or names that only need a rule: the staged set's, else the push's.
        let (r, _) = match (&plan.staged, &plan.range) {
            (Some(s), _) => s.check(CheckOutcome::SecretStaged),
            (None, Some(r)) => r.changes.check(CheckOutcome::SecretTracked),
            _ => return report(Report::failed()),
        };
        report(r)
    }

    /// Asks (or not, per the dial) for `plan`. `Ok(None)` once approved.
    fn cp_gate(&self, wf: &WorkflowRow, plan: &Plan, ask: Ask) -> Result<Option<Step>> {
        let files = plan.files();
        let default = plan.target.as_ref().is_some_and(PushTarget::is_default);
        let onto = if default {
            "the remote's main branch"
        } else {
            "its remote"
        };
        let (title, what) = match ask {
            Ask::CommitAndPush => (
                "Commit and push the agent's changes?",
                format!(
                    "Commit {} and push the branch to {onto}.",
                    plural(files, "staged file", "staged files")
                ),
            ),
            Ask::Commit => (
                "Commit the agent's changes?",
                format!("Commit {}.", plural(files, "staged file", "staged files")),
            ),
            Ask::Push => (
                "Push the agent's commits?",
                format!(
                    "Push {} to {onto}.",
                    plural(
                        plan.range.as_ref().map_or(0, |r| r.commits.len()),
                        "commit",
                        "commits"
                    )
                ),
            ),
        };
        let summary = format!(
            "{what} The check found no secret files by name. An agent asked for this; only you can answer."
        );
        let target_key = plan
            .target
            .as_ref()
            .map(|t| format!("{}:{}", t.remote, t.dest))
            .unwrap_or_default();
        let subject = json!({
            "kind": DEFINITION_ID,
            "id": "approve",
            "action_key": plan.key,
            "workflow_id": wf.workflow_id,
            "target": target_key,
            "content_hash": plan.fingerprint,
            "files": files,
            "commit": !matches!(ask, Ask::Push),
            "push": !matches!(ask, Ask::Commit),
            "default_branch": default,
            "trigger": trigger_of(wf),
        });
        let gate = self.action_gate_at_revision(
            wf,
            "approve",
            &plan.key,
            title,
            &summary,
            subject,
            &plan.fingerprint,
        )?;
        match gate {
            None => {
                self.cp_update(
                    wf,
                    &[
                        ("approved_fingerprint", plan.fingerprint.clone().into()),
                        ("approved_plan", plan.record().to_string().into()),
                    ],
                )?;
                Ok(None)
            }
            Some(Step::Waiting { bookmark_id, kind }) => {
                self.cp_supersede(wf, "approve", &bookmark_id)?;
                self.cp_announce_waiting(wf, &bookmark_id)?;
                Ok(Some(Step::Waiting { bookmark_id, kind }))
            }
            Some(step) => Ok(Some(step)),
        }
    }

    /// Closes this run's other open questions at `subject_id`: only `keep` still needs an
    /// answer.
    fn cp_supersede(&self, wf: &WorkflowRow, subject_id: &str, keep: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            let ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT bookmark_id FROM bookmarks
                     WHERE workflow_id = ?1 AND subject_id = ?2 AND closed_at IS NULL
                       AND bookmark_id <> ?3",
                )?;
                let rows = stmt.query_map(params![wf.workflow_id, subject_id, keep], |r| {
                    r.get::<_, String>(0)
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in ids {
                crate::tasks::consume_bookmark(
                    tx,
                    &id,
                    "superseded",
                    &json!({"decision": "superseded"}),
                    &now,
                )?;
                crate::tasks::cancel_task_for_bookmark(tx, &id, &now)?;
            }
            Ok(())
        })
    }

    /// One `waiting-approval` record per open question (re-driving it adds none).
    fn cp_announce_waiting(&self, wf: &WorkflowRow, bookmark_id: &str) -> Result<()> {
        let row = self.cp_row(wf)?;
        if row.as_ref().and_then(|r| r.announced.as_deref()) == Some(bookmark_id) {
            return Ok(());
        }
        self.cp_update(wf, &[("announced", bookmark_id.to_owned().into())])?;
        self.cp_emit(wf, "approve", "waiting-approval")
    }

    /// Whether the project's hooks run for this commit or push (see the module docs): what
    /// they would run is read ([`crate::hook_commands`]) and the question asks at its level.
    fn cp_hooks(
        &self,
        wf: &WorkflowRow,
        co: &Checkout,
        row: &RunRow,
        op: HookOp,
        staged: &[String],
    ) -> Result<HookChoice> {
        let Ok(check) = tamma_git::hook_setup::check(
            &co.git,
            &co.repo,
            row.baseline.as_ref(),
            row.original.as_deref(),
        ) else {
            return Ok(HookChoice::Stop(failed("unavailable")?));
        };
        // Read every time: a setup that changed since the last check is checked again.
        let report = match hook_report(co, op, staged) {
            Some(r) => r,
            None => crate::hook_commands::HookReport {
                hooks: vec!["hooks".into()],
                opaque: vec![crate::hook_commands::OpaqueStep {
                    hook: "hooks".into(),
                    via: Vec::new(),
                    code: crate::hook_commands::Opaque::Unreadable,
                }],
                ..Default::default()
            },
        };
        if !report.any() {
            // None of this step's hooks is there.
            return Ok(HookChoice::Off);
        }
        let level = report.level();
        let policy = self.read(|c| crate::policy::decide_at_level(c, HOOKS_KEY, level))?;
        if policy.decision == crate::governance::Decision::Denied {
            return Ok(HookChoice::Off);
        }
        let summary = report.summary();
        self.cp_hooks_checked(wf, op, &summary)?;
        let n = report.commands.len();
        let opaque = report.opaque.len();
        let mut text = format!(
            "The project's {} would run {}",
            match op {
                HookOp::Commit => "commit hooks",
                HookOp::Push => "push hooks",
            },
            plural(n, "command", "commands"),
        );
        if opaque > 0 {
            text.push_str(&format!(
                ", and {} Tamma can't read",
                plural(opaque, "part", "parts")
            ));
        }
        text.push_str(&format!(
            " (level {level}). Approve to run them; decline to {} without running any hook. The staged-secret check runs either way.",
            match op {
                HookOp::Commit => "commit",
                HookOp::Push => "push",
            }
        ));
        if !check.changed.is_empty() {
            text.push_str(&format!(
                " The agent changed {} the hooks use in this run.",
                plural(check.changed.len(), "file", "files")
            ));
        }
        let names = (!check.changed.is_empty()).then(|| json!(check.changed).to_string());
        self.cp_update(wf, &[("hook_files", names.into())])?;
        let (stage, title, operation) = match op {
            HookOp::Commit => ("approve.hooks", "Run this repo's commit hooks?", "commit"),
            HookOp::Push => ("approve.push-hooks", "Run this repo's push hooks?", "push"),
        };
        let revision = sha(&[operation, &check.digest, &report.digest, &level.to_string()]);
        let subject = json!({
            "kind": DEFINITION_ID,
            "id": "hooks",
            "action_key": HOOKS_KEY,
            "workflow_id": wf.workflow_id,
            "target": operation,
            "content_hash": revision,
            "op": op,
            "files": check.changed.len(),
            "push": op == HookOp::Push,
            "hook_level": level,
            "hook_action": report.top_action(),
            "hook_commands": report.card(),
            "trigger": trigger_of(wf),
        });
        let gate = self.action_gate_at_level(
            wf, stage, HOOKS_KEY, level, title, &text, subject, &revision,
        )?;
        Ok(match gate {
            None => HookChoice::Run,
            Some(Step::Rejected { .. }) => HookChoice::Off,
            Some(Step::Waiting { bookmark_id, kind }) => {
                self.cp_supersede(wf, stage, &bookmark_id)?;
                self.cp_announce_waiting(wf, &bookmark_id)?;
                HookChoice::Stop(Step::Waiting { bookmark_id, kind })
            }
            Some(step) => HookChoice::Stop(step),
        })
    }

    /// `REPO.COMMIT_PUSH.HOOKS_CHECKED`: what the hook check found, as counts and closed codes.
    fn cp_hooks_checked(&self, wf: &WorkflowRow, op: HookOp, summary: &Value) -> Result<()> {
        self.tx(|tx| {
            ev(
                HOOKS_EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "workflow_id": wf.workflow_id,
                    "op": op,
                    "trigger": trigger_of(wf),
                    "hooks": summary["hooks"],
                    "commands": summary["commands"],
                    "opaque": summary["opaque"],
                    "opaque_codes": summary["opaque_codes"],
                    "raised_by": summary["raised_by"],
                    "level": summary["level"],
                }),
            )
            .tag("projectId", &wf.project_id)
            .tag("workflowId", &wf.workflow_id)
            .emit(tx)
        })
    }

    fn cp_emit(&self, wf: &WorkflowRow, step_id: &str, outcome: &str) -> Result<()> {
        let counts = run_counts(wf);
        let files = wf
            .outputs
            .get("stage")
            .and_then(|v| v["files"].as_u64())
            .unwrap_or(0);
        let newer_working_files_unknown = wf
            .outputs
            .get("commit")
            .and_then(|v| v["newer_working_files_unknown"].as_bool())
            .unwrap_or(false);
        let newer_working_files = if newer_working_files_unknown {
            Value::Null
        } else {
            json!(wf
                .outputs
                .get("commit")
                .and_then(|v| v["newer_working_files"].as_u64())
                .unwrap_or(0))
        };
        let mut payload = json!({
            "projectId": wf.project_id,
            "workflowId": wf.workflow_id,
            "workflow_id": wf.workflow_id,
            "stepId": step_id,
            "trigger": trigger_of(wf),
            "source": source_of(wf),
            "outcome": outcome,
            "secret": counts.secret,
            "generated": counts.generated,
            "local": counts.local,
            "files": files,
            "newer_working_files": newer_working_files,
            "push": push_asked(wf),
        });
        if newer_working_files_unknown {
            payload["newer_working_files_unknown"] = Value::Bool(true);
        }
        self.tx(|tx| {
            ev(EVENT, payload)
                .tag("projectId", &wf.project_id)
                .tag("workflowId", &wf.workflow_id)
                .emit(tx)
        })
    }

    fn cp_approve(&self, wf: &WorkflowRow) -> Result<Step> {
        if !matches!(outcome(wf, "hygiene-check"), Some("clean" | "gaps-found")) {
            return Ok(done(json!({"outcome": "not-needed"})));
        }
        let (commit, push) = (commit_needed(wf), push_wanted(wf));
        if !commit && !push {
            return Ok(done(json!({"outcome": "not-needed"})));
        }
        let unavailable = |reason: &str| {
            Ok(done(
                json!({"outcome": "not-needed", "error": true, "reason": reason}),
            ))
        };
        let Ok(co) = self.cp_checkout(wf) else {
            return unavailable("unavailable");
        };
        let Some(row) = self.cp_row(wf)? else {
            return unavailable("unavailable");
        };
        let plan = match self.cp_plan(&co, &row, commit, push)? {
            Ok(plan) => plan,
            Err(reason) => return unavailable(reason),
        };
        // Changed since the check: a secret now stops it before anyone is asked.
        if let Some(blocked) = plan.secret() {
            return Ok(done(json!({
                "outcome": "not-needed",
                "error": true,
                "reason": "secret",
                "counts": blocked.counts,
            })));
        }
        let ask = match (commit, push) {
            (true, true) => Ask::CommitAndPush,
            (true, false) => Ask::Commit,
            _ => Ask::Push,
        };
        Ok(match self.cp_gate(wf, &plan, ask)? {
            None => done(json!({"outcome": "approved", "action_key": plan.key})),
            Some(Step::Rejected { .. }) => done(json!({"outcome": "declined"})),
            Some(step) => step,
        })
    }

    fn cp_commit(&self, wf: &WorkflowRow) -> Result<Step> {
        if !commit_needed(wf) || outcome(wf, "approve") != Some("approved") {
            return Ok(done(json!({"skipped": true})));
        }
        let co = match self.cp_checkout(wf) {
            Ok(co) => co,
            Err(reason) => return failed(reason),
        };
        let _guard = co.ws.locks().lock(&co.id);
        let Some(row) = self.cp_row(wf)? else {
            return failed("unavailable");
        };
        // Already committed (a restart after the commit was recorded): never twice.
        if row.commit_oid.is_some() {
            return Ok(done(
                json!({"outcome": "committed", "files": row.commit_files}),
            ));
        }
        let Ok(empty) = co.ws.empty_hooks_dir() else {
            return failed("unavailable");
        };
        if row.committing {
            if let Some(step) = self.cp_recover(wf, &co, &empty, &row)? {
                return Ok(step);
            }
        }
        let Some(message) = row.message.clone().filter(|m| !m.trim().is_empty()) else {
            return failed("unavailable");
        };
        let push = push_wanted(wf);
        let plan = match self.cp_plan(&co, &row, true, push)? {
            Ok(plan) => plan,
            Err(reason) => return failed(reason),
        };
        let staged = plan.staged.clone().unwrap_or_default();
        if staged.is_empty() {
            return failed("nothing-to-commit");
        }
        if let Some(blocked) = plan.secret() {
            return Ok(done(json!({
                "outcome": "failed",
                "reason": "secret",
                "counts": blocked.counts,
            })));
        }
        if row.approved.as_deref() != Some(plan.fingerprint.as_str()) {
            // The files, the target or the action changed after the OK: it no longer applies.
            let ask = if push {
                Ask::CommitAndPush
            } else {
                Ask::Commit
            };
            match self.cp_gate(wf, &plan, ask)? {
                None => {}
                Some(Step::Rejected { .. }) => return failed("declined"),
                Some(step) => return Ok(step),
            }
        }
        let staged_paths: Vec<String> = staged.entries.iter().map(|e| e.path.clone()).collect();
        let hooks_run = match self.cp_hooks(wf, &co, &row, HookOp::Commit, &staged_paths)? {
            HookChoice::Stop(step) => return Ok(step),
            HookChoice::Run => true,
            HookChoice::Off => false,
        };
        let Ok(branch) = hy::current_branch(&co.git, &co.repo) else {
            return failed("detached");
        };
        if !Self::cp_on_run_branch(&co) {
            return failed("off-branch");
        }
        let Ok(before) = hy::head_commit(&co.git, &co.repo) else {
            return failed("unavailable");
        };
        let temp_stage = if let Some(paths) = row.paths.as_deref() {
            let Ok(existing) = hy::staged(&co.git, &co.repo) else {
                return failed("unavailable");
            };
            if !existing.is_empty() {
                return failed("already-staged");
            }
            let stage_git = match Self::cp_stage_git(&co) {
                Ok(g) => g,
                Err(reason) => return failed(reason),
            };
            let tmp_dir = match self.cp_temp_index_dir() {
                Ok(d) => d,
                Err(reason) => return failed(reason),
            };
            let tmp_index = tmp_dir.path().join("index");
            if let Err(reason) = Self::cp_stage_into_temp_index(
                &stage_git,
                &co.repo,
                before.as_deref(),
                paths,
                tmp_dir.path(),
                &tmp_index,
            ) {
                return failed(reason);
            }
            let actual = match hy::staged_in(&stage_git, &co.repo, Some(&tmp_index)) {
                Ok(s) => s,
                Err(_) => return failed("unavailable"),
            };
            let (check_report, _) = actual.check(CheckOutcome::SecretStaged);
            if check_report.counts.secret > 0 {
                return Ok(done(json!({
                    "outcome": "failed",
                    "reason": "secret",
                    "counts": check_report.counts,
                })));
            }
            if actual.fingerprint() != staged.fingerprint() {
                return failed("changed");
            }
            Some((tmp_dir, tmp_index))
        } else {
            None
        };
        let expect = Expect::of(&staged, hooks_run);
        self.cp_update(
            wf,
            &[
                ("pre_commit_head", before.clone().unwrap_or_default().into()),
                ("pre_commit_branch", branch.clone().into()),
                ("commit_expect", serde_json::to_string(&expect)?.into()),
                ("committing", 1_i64.into()),
            ],
        )?;
        let hooks = if hooks_run {
            Hooks::Run
        } else {
            Hooks::Off { empty_dir: &empty }
        };
        let sync_paths = temp_stage.is_some();
        let committed_index = temp_stage.as_ref().map(|(_, p)| p.as_path());
        let outcome = match committed_index {
            Some(tmp_index) => hy::commit_in_index(&co.git, &co.repo, tmp_index, &message, hooks),
            None => hy::commit_index(&co.git, &co.repo, &message, hooks),
        };
        match outcome {
            Ok(Ran::Done(after)) => self.cp_finish(
                wf,
                &co,
                &empty,
                &branch,
                before,
                after,
                &expect,
                sync_paths,
                committed_index,
                row.paths.as_deref(),
            ),
            other => {
                if let Ok(Ran::Failed(text)) = other {
                    keep_output(&wf.workflow_id, text);
                }
                self.cp_after_failure(wf, &co, &empty, &branch, before, hooks_run)
            }
        }
    }

    /// Whether a run's worktree is on the run's own branch, as the merge step checks: an agent
    /// may move `HEAD` to another local branch (`git.switch.ref`), and a commit there would land
    /// on a branch the run does not own. A checkout that is no run's worktree has no run branch.
    fn cp_on_run_branch(co: &Checkout) -> bool {
        let Some(rec) = co.ws.worktree_containing(&co.repo) else {
            return true;
        };
        let current = hy::current_branch(&co.git, &co.repo).ok();
        rec.branch
            .as_deref()
            .is_some_and(|b| Some(b.strip_prefix("refs/heads/").unwrap_or(b)) == current.as_deref())
    }

    /// The branch's tip now, if `HEAD` is still on `branch` (`Err` otherwise: touch nothing).
    fn cp_on_branch(co: &Checkout, branch: &str) -> std::result::Result<Option<String>, ()> {
        if hy::current_branch(&co.git, &co.repo).ok().as_deref() != Some(branch) {
            return Err(());
        }
        hy::head_commit(&co.git, &co.repo).map_err(|_| ())
    }

    /// What `before..moved` adds, checked by name (`None`: it can't be read).
    fn cp_check_moved(co: &Checkout, before: Option<&str>, moved: &str) -> Option<Report> {
        let commits = hy::commits_between(&co.git, &co.repo, before, moved).ok()?;
        let changes = hy::changes_of(&co.git, &co.repo, &commits).ok()?;
        Some(changes.check(CheckOutcome::SecretStaged).0)
    }

    /// `git commit` failed (a hook said no, or git did). If the branch moved anyway (a hook
    /// that commits), what it holds is checked and taken back: a failed commit is never kept.
    fn cp_after_failure(
        &self,
        wf: &WorkflowRow,
        co: &Checkout,
        empty: &Path,
        branch: &str,
        before: Option<String>,
        hooks_run: bool,
    ) -> Result<Step> {
        let reason = if hooks_run { "hook-failed" } else { "git" };
        let clear = || self.cp_update(wf, &[("committing", 0_i64.into())]);
        let now = match Self::cp_on_branch(co, branch) {
            Ok(now) => now,
            Err(()) => {
                // HEAD left the branch: nothing is touched.
                clear()?;
                return failed("changed");
            }
        };
        let Some(moved) = now.filter(|now| Some(now) != before.as_ref()) else {
            clear()?;
            return failed(reason);
        };
        let report = Self::cp_check_moved(co, before.as_deref(), &moved);
        if hy::undo_commit(&co.git, &co.repo, branch, &moved, before.as_deref(), empty).is_err() {
            tracing::warn!("a failed commit could not be taken back");
        }
        clear()?;
        match report {
            Some(r) if r.counts.secret > 0 => Ok(done(json!({
                "outcome": "failed",
                "reason": "secret",
                "counts": r.counts,
            }))),
            Some(_) => failed(reason),
            None => failed("changed"),
        }
    }

    /// After a commit: `before..after` must be exactly one commit on `branch` whose first parent
    /// is `before`, with no secret, holding what `expect` allows. Anything else is taken back
    /// (on `branch`, by compare-and-swap); if `HEAD` left the branch, nothing is touched.
    ///
    /// When `sync_paths` is true (the commit was built from a private temporary index), updates
    /// only the committed paths in the real `.git/index` under Git's own `index.lock` without
    /// touching any path a person staged concurrently. If syncing fails, the commit is taken back
    /// so `HEAD` and `.git/index` never diverge.
    #[allow(clippy::too_many_arguments)]
    fn cp_finish(
        &self,
        wf: &WorkflowRow,
        co: &Checkout,
        empty: &Path,
        branch: &str,
        before: Option<String>,
        after: String,
        expect: &Expect,
        sync_paths: bool,
        committed_index: Option<&Path>,
        requested_paths: Option<&[String]>,
    ) -> Result<Step> {
        if Self::cp_on_branch(co, branch).ok().flatten().as_ref() != Some(&after) {
            self.cp_update(wf, &[("committing", 0_i64.into())])?;
            return failed("changed");
        }
        let commits = hy::commits_between(&co.git, &co.repo, before.as_deref(), &after);
        let parent = hy::first_parent(&co.git, &co.repo, &after);
        let one = matches!(&commits, Ok(c) if c.len() == 1 && c[0] == after)
            && matches!(&parent, Ok(p) if *p == before);
        let recorded = match (&commits, one) {
            (_, true) => hy::committed(&co.git, &co.repo, before.as_deref(), &after),
            (Ok(c), false) => hy::changes_of(&co.git, &co.repo, c),
            (Err(_), false) => Err(tamma_git::GitError::Conflict("unreadable".into())),
        };
        let report = recorded
            .as_ref()
            .ok()
            .map(|r| r.check(CheckOutcome::SecretStaged).0);
        let secret = report.as_ref().is_none_or(|r| r.counts.secret > 0);
        // When a private temp index built the commit (even with hooks running), confirm the new
        // commit's tree matches the approved/staged temp index byte-for-byte (diff against HEAD
        // is empty). Working-tree edits made after staging (e.g. a hook reformatting a file
        // without staging it, or a person/dev server saving the file) keep the commit intact and
        // are reported as newer unsaved-in-Git changes below.
        let index_matches_commit = match committed_index {
            Some(tmp_index) => Self::cp_stage_git(co)
                .ok()
                .and_then(|stage_git| hy::staged_in(&stage_git, &co.repo, Some(tmp_index)).ok())
                .is_some_and(|diff| diff.is_empty()),
            None => true,
        };
        let allowed = index_matches_commit && recorded.as_ref().is_ok_and(|r| expect.allows(r));
        if secret || !one || !allowed {
            if hy::undo_commit(&co.git, &co.repo, branch, &after, before.as_deref(), empty).is_err()
            {
                tracing::warn!("a blocked commit could not be taken back");
            }
            self.cp_update(wf, &[("committing", 0_i64.into())])?;
            if secret {
                return Ok(done(json!({
                    "outcome": "failed",
                    "reason": "secret",
                    "counts": report.map(|r| r.counts).unwrap_or_default(),
                })));
            }
            return failed("changed");
        }
        let recorded = recorded.unwrap_or_default();
        if sync_paths {
            let synced = Self::cp_stage_git(co)
                .ok()
                .and_then(|stage_git| {
                    let work_dir = self.cp_temp_index_dir().ok()?;
                    hy::sync_index_paths(
                        &stage_git,
                        &co.repo,
                        before.as_deref(),
                        &recorded,
                        work_dir.path(),
                    )
                    .ok()
                })
                .is_some();
            if !synced {
                tracing::warn!(
                    "could not sync committed paths into checkout index; taking back commit"
                );
                if hy::undo_commit(&co.git, &co.repo, branch, &after, before.as_deref(), empty)
                    .is_err()
                {
                    tracing::warn!("commit could not be taken back after index sync failure");
                }
                self.cp_update(wf, &[("committing", 0_i64.into())])?;
                return failed("changed");
            }
        }
        let (newer_working_files, newer_working_files_unknown) = match requested_paths {
            Some(paths) => match Self::cp_stage_git(co).and_then(|stage_git| {
                let work_dir = self.cp_temp_index_dir()?;
                hy::paths_differing_from_tree(&stage_git, &co.repo, &after, paths, work_dir.path())
                    .map_err(|_| "check-failed")
            }) {
                Ok(files) => {
                    let count = files.len() as u64;
                    if !files.is_empty() {
                        keep_newer_files(&wf.workflow_id, files);
                    }
                    (json!(count), false)
                }
                Err(_) => {
                    tracing::warn!(
                        workflow_id = %wf.workflow_id,
                        "could not verify whether committed files have newer working-tree changes"
                    );
                    (Value::Null, true)
                }
            },
            None => (json!(0_u64), false),
        };
        let files = recorded.entries.len() as i64;
        self.cp_update(
            wf,
            &[
                ("commit_oid", after.into()),
                ("commit_files", files.into()),
                ("committing", 0_i64.into()),
            ],
        )?;
        let mut out = json!({
            "outcome": "committed",
            "files": files,
            "newer_working_files": newer_working_files,
        });
        if newer_working_files_unknown {
            out["newer_working_files_unknown"] = Value::Bool(true);
        }
        Ok(done(out))
    }

    /// A restart found a commit started and not recorded. `HEAD` off the branch it started on,
    /// or the branch behind or beside where it started: fail, touching nothing. Unmoved: nothing
    /// happened, carry on (`None`). Ahead: finish it as [`Self::cp_finish`] would.
    fn cp_recover(
        &self,
        wf: &WorkflowRow,
        co: &Checkout,
        empty: &Path,
        row: &RunRow,
    ) -> Result<Option<Step>> {
        let clear = || self.cp_update(wf, &[("committing", 0_i64.into())]);
        let pre = row.pre_commit_head.clone().filter(|s| !s.is_empty());
        let Some(branch) = row.pre_commit_branch.as_deref() else {
            clear()?;
            return Ok(Some(failed("changed")?));
        };
        let head = match Self::cp_on_branch(co, branch) {
            Ok(head) => head,
            Err(()) => {
                clear()?;
                return Ok(Some(failed("changed")?));
            }
        };
        if head == pre {
            clear()?;
            return Ok(None);
        }
        let ahead = match (&pre, &head) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(p), Some(h)) => co.git.is_ancestor(&co.repo, p, h).unwrap_or(false),
        };
        let (true, Some(head)) = (ahead, head) else {
            clear()?;
            return Ok(Some(failed("changed")?));
        };
        let expect = row.commit_expect.clone().unwrap_or_default();
        Ok(Some(self.cp_finish(
            wf,
            co,
            empty,
            branch,
            pre,
            head,
            &expect,
            row.paths.is_some(),
            None,
            None,
        )?))
    }

    fn cp_push(&self, wf: &WorkflowRow) -> Result<Step> {
        if blocked_by_secret(wf) {
            return Ok(done(json!({"outcome": "blocked-secret"})));
        }
        if !push_wanted(wf) {
            // Nothing was committed, so a commit's push has nothing to push.
            return Ok(done(if push_asked(wf) {
                json!({"skipped": true})
            } else {
                json!({"outcome": "not-requested"})
            }));
        }
        let ready = outcome(wf, "approve") == Some("approved")
            && (!commit_needed(wf) || outcome(wf, "commit") == Some("committed"));
        if !ready {
            return Ok(done(json!({"skipped": true})));
        }
        let co = match self.cp_checkout(wf) {
            Ok(co) => co,
            Err(reason) => return failed(reason),
        };
        let _guard = co.ws.locks().lock(&co.id);
        let Some(row) = self.cp_row(wf)? else {
            return failed("unavailable");
        };
        let Ok(plan) = self.cp_plan(&co, &row, false, true)? else {
            return failed("unavailable");
        };
        if let Some(blocked) = plan.secret() {
            return Ok(done(json!({
                "outcome": "blocked-secret",
                "counts": blocked.counts,
            })));
        }
        let (Some(target), Some(range)) = (&plan.target, &plan.range) else {
            return failed("unavailable");
        };
        let approved = if commit_needed(wf) {
            // The approval covered this target and the commits before the new one.
            let rec = row.approved_plan.clone().unwrap_or_default();
            let mut expected: BTreeSet<String> = rec["commits"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(oid) = &row.commit_oid {
                expected.insert(oid.clone());
            }
            let actual: BTreeSet<String> = range.commits.iter().cloned().collect();
            rec["identity"].as_str() == Some(target.identity().as_str())
                && row.commit_oid.as_deref() == Some(target.tip.as_str())
                && rec["commits"].is_array()
                && expected == actual
        } else {
            row.approved.as_deref() == Some(plan.fingerprint.as_str())
        };
        if !approved {
            match self.cp_gate(wf, &plan, Ask::Push)? {
                None => {}
                Some(Step::Rejected { .. }) => return failed("declined"),
                Some(step) => return Ok(step),
            }
        }
        let hooks_run = match self.cp_hooks(wf, &co, &row, HookOp::Push, &[])? {
            HookChoice::Stop(step) => return Ok(step),
            HookChoice::Run => true,
            HookChoice::Off => false,
        };
        let Ok(empty) = co.ws.empty_hooks_dir() else {
            return failed("unavailable");
        };
        let hooks = if hooks_run {
            Hooks::Run
        } else {
            Hooks::Off { empty_dir: &empty }
        };
        let counts = range.changes.check(CheckOutcome::SecretTracked).0.counts;
        match hy::push(&co.git, &co.repo, target, hooks, &empty) {
            Ok(Ran::Done(())) => Ok(done(json!({"outcome": "pushed", "counts": counts}))),
            Ok(Ran::Failed(text)) => {
                keep_output(&wf.workflow_id, text);
                failed(if hooks_run { "hook-failed" } else { "git" })
            }
            Err(_) => failed("git"),
        }
    }

    fn cp_report(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let result = workflow_outcome(wf);
        self.cp_emit(wf, stage_id, result)?;
        // The run is over: no question of it needs an answer, and the message is not kept.
        let now = self.now();
        let intent = Self::cp_intent(wf).to_owned();
        self.tx(|tx| {
            crate::tasks::cancel_tasks(tx, &wf.workflow_id, &now)?;
            tx.execute(
                "UPDATE git_commit_push_runs SET message = NULL, hook_files = NULL, paths = NULL
                 WHERE intent_id = ?1",
                [&intent],
            )?;
            Ok(())
        })?;
        Ok(done(json!({"outcome": "reported", "result": result})))
    }

    /// `repo.commit_push.start`: starts a run for an agent's checkout. `trigger` is
    /// `agent-commit` (with `message`, and `push` to push after) or `agent-push`. A run still
    /// going for the same checkout is returned instead of a second one. `original_path` (the
    /// person's checkout the agent's was made from) and `hook_baseline` come from the agent's
    /// thread.
    pub fn git_commit_push_start(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = raw["project_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WorkflowError::invalid("project_id is required"))?
            .to_owned();
        crate::service::stable_id("project_id", &project_id)?;
        let repo = raw["repo_path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WorkflowError::invalid("This agent is not working in a repository."))?
            .to_owned();
        let trigger = raw["trigger"].as_str().unwrap_or("agent-commit");
        if !TRIGGERS.contains(&trigger) {
            return Err(WorkflowError::invalid("unknown trigger"));
        }
        let source = raw["source"]
            .as_str()
            .filter(|s| SOURCES.contains(s))
            .unwrap_or("agent-tool");
        let message = if trigger == "agent-commit" {
            let m = raw["message"]
                .as_str()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .ok_or_else(|| WorkflowError::invalid("A commit message is required."))?;
            if m.len() > MAX_MESSAGE_BYTES || m.contains('\0') {
                return Err(WorkflowError::invalid("The commit message is too long."));
            }
            Some(m.to_owned())
        } else {
            None
        };
        let push = trigger == "agent-push" || raw["push"].as_bool() == Some(true);
        let paths = match raw.get("paths") {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) if trigger == "agent-commit" => {
                if arr.is_empty() || arr.len() > tamma_git::nested::MAX_STAGE_PATHS {
                    return Err(WorkflowError::invalid(
                        "paths must be a non-empty list of checkout-relative file paths",
                    ));
                }
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(s) = item.as_str().filter(|s| {
                        !s.is_empty()
                            && s.len() <= tamma_git::nested::MAX_STAGE_PATH_BYTES
                            && !s.contains('\0')
                    }) else {
                        return Err(WorkflowError::invalid(
                            "each entry in paths must be a non-empty string",
                        ));
                    };
                    list.push(s.to_owned());
                }
                Some(serde_json::to_string(&list)?)
            }
            Some(_) => {
                return Err(WorkflowError::invalid(
                    "paths must be a non-empty list of checkout-relative file paths",
                ));
            }
        };
        let original = raw["original_path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let baseline = raw
            .get("hook_baseline")
            .filter(|v| v.is_object())
            .map(Value::to_string);
        let wait = raw["wait"].as_bool().unwrap_or(true);

        let starting = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = self.git_commit_push_active(&project_id, &repo)? {
            drop(starting);
            let mut out = self.git_commit_push_status(json!({"workflow_id": active}))?;
            out["skipped"] = json!(true);
            return Ok(out);
        }
        let intent = crate::service::new_id();
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO git_commit_push_runs
                    (intent_id, workflow_id, project_id, repo_path, original_path, hook_baseline,
                     message, push, paths, created_at)
                 VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    intent,
                    project_id,
                    repo,
                    original,
                    baseline,
                    message,
                    i64::from(push),
                    paths,
                    now
                ],
            )?;
            Ok(())
        })?;
        // The run row (with its intent) exists before the lock is let go, so a second call
        // finds it; it is driven after.
        let started = self.workflow_start(
            json!({
                "definition_id": DEFINITION_ID,
                "project_id": project_id,
                "repo_path": repo,
                "input": {"trigger": trigger, "source": source, "push": push, "intent": intent},
                "wait": false,
            }),
            principal,
        );
        let started = match started {
            Ok(v) => v,
            Err(e) => {
                let _ = self.tx(|tx| {
                    tx.execute(
                        "DELETE FROM git_commit_push_runs WHERE intent_id = ?1",
                        [&intent],
                    )?;
                    Ok(())
                });
                return Err(e);
            }
        };
        let workflow_id = started["workflow_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.tx(|tx| {
            tx.execute(
                "UPDATE git_commit_push_runs SET workflow_id = ?2 WHERE intent_id = ?1",
                params![intent, workflow_id],
            )?;
            Ok(())
        })?;
        drop(starting);
        if wait {
            self.drive(&workflow_id)?;
        }
        let mut out = self.git_commit_push_status(json!({"workflow_id": workflow_id}))?;
        out["skipped"] = json!(false);
        Ok(out)
    }

    /// A run still going (running, or waiting for the person) for this checkout, matched by
    /// the intent its parameters carry (so one still starting counts too).
    fn git_commit_push_active(&self, project_id: &str, repo: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT w.workflow_id FROM workflows w
                 JOIN git_commit_push_runs r
                   ON r.intent_id = json_extract(w.params, '$.input.intent')
                 WHERE w.definition_id = ?1 AND w.project_id = ?2 AND r.repo_path = ?3
                   AND w.status IN ('running', 'waiting', 'escalated')
                 ORDER BY w.created_at DESC, w.rowid DESC LIMIT 1",
                params![DEFINITION_ID, project_id, repo],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
    }

    /// `task.inbox` for Tamma Desktop on this computer: [`Self::task_inbox`], plus the names of
    /// changed hook files on a pending hooks question and a card's local text
    /// ([`crate::tasks::LOCAL_SUMMARY`]). Never for a paired device, an agent or
    /// the orchestrator: they get [`Self::task_inbox`].
    pub fn task_inbox_local(&self, raw: Value) -> Result<Value> {
        let mut inbox = self.task_inbox_with_local_hook_details(raw, true)?;
        for task in inbox["tasks"].as_array_mut().into_iter().flatten() {
            let hooks = task["subject"]["kind"] == DEFINITION_ID
                && task["subject"]["id"] == "hooks"
                && task["state"] == "pending";
            let Some(workflow_id) = task["workflow_id"].as_str().filter(|_| hooks) else {
                continue;
            };
            let workflow_id = workflow_id.to_owned();
            let names: Option<String> = self.read(|c| {
                Ok(c.query_row(
                    "SELECT hook_files FROM git_commit_push_runs WHERE workflow_id = ?1",
                    [&workflow_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
            })?;
            if let Some(list) = names.and_then(|n| serde_json::from_str::<Value>(&n).ok()) {
                task["subject"]["hook_files"] = list;
            }
        }
        Ok(inbox)
    }

    /// The output of a run's failed commit or push, once, for the agent's tool answer.
    pub fn git_commit_push_take_output(&self, workflow_id: &str) -> Option<String> {
        let mut all = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
        let at = all.iter().position(|(id, _)| id == workflow_id)?;
        Some(all.remove(at).1)
    }

    /// Requested paths that have newer unsaved-in-Git changes on disk after a successful commit
    /// (taken once, for the agent's direct tool answer only).
    pub fn git_commit_push_take_newer_files(&self, workflow_id: &str) -> Option<Vec<String>> {
        let mut all = RUN_NEWER_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let at = all.iter().position(|(id, _)| id == workflow_id)?;
        Some(all.remove(at).1)
    }

    /// `repo.commit_push.status {workflow_id}`: enums and counts only. This is what the agent
    /// tools answer.
    pub fn git_commit_push_status(&self, raw: Value) -> Result<Value> {
        let workflow_id = raw["workflow_id"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("workflow_id is required"))?
            .to_owned();
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        if wf.definition_id != DEFINITION_ID {
            return Err(WorkflowError::invalid("not a commit run"));
        }
        let state = match wf.status.as_str() {
            "completed" => "done",
            "waiting" | "escalated" => "waiting",
            "running" => "running",
            _ => "failed",
        };
        let outcome = match state {
            "done" => wf.outputs["report"]["result"]
                .as_str()
                .unwrap_or("failed")
                .to_owned(),
            "waiting" => "waiting-approval".to_owned(),
            "running" => "running".to_owned(),
            _ => "failed".to_owned(),
        };
        let counts = run_counts(&wf);
        // Why it stopped, as one of a fixed set of words.
        let why = ["stage", "approve", "commit", "push"]
            .iter()
            .find_map(|s| reason(&wf, s))
            .filter(|r| REASONS.contains(r));
        let steps: Vec<Value> = definition()
            .stages
            .iter()
            .filter_map(|s| {
                let o = wf.outputs.get(s.id())?["outcome"].as_str()?;
                Some(json!({"step_id": s.id(), "outcome": o}))
            })
            .collect();
        let mut status = json!({
            "workflow_id": workflow_id,
            "project_id": wf.project_id,
            "state": state,
            "outcome": outcome,
            "trigger": trigger_of(&wf),
            "push": push_asked(&wf),
            "reason": why,
            "counts": {
                "secret": counts.secret,
                "generated": counts.generated,
                "local": counts.local,
            },
            "steps": steps,
        });
        if wf
            .outputs
            .get("commit")
            .and_then(|v| v["newer_working_files_unknown"].as_bool())
            .unwrap_or(false)
        {
            status["newer_working_files_unknown"] = Value::Bool(true);
        }
        Ok(status)
    }

    /// The Brain receipts for a run, in the contract's shape only:
    /// `{workflow_id, run_id, step_id, outcome, counts, rules_added, files_untracked}`.
    /// No path, name, glob, diff, digest or commit message can be in one. The `approve`
    /// receipt is the approval's latest state: waiting while the run waits, declined when a
    /// later question was declined.
    pub fn git_commit_push_receipts(&self, workflow_id: &str) -> Result<Vec<Value>> {
        let wf = self.read(|c| crate::engine::load_workflow(c, workflow_id))?;
        if wf.definition_id != DEFINITION_ID {
            return Err(WorkflowError::invalid("not a commit run"));
        }
        let waiting = matches!(wf.status.as_str(), "waiting" | "escalated");
        let count = |v: &Value, k: &str| v["counts"][k].as_u64().unwrap_or(0);
        let mut out = Vec::new();
        for (step_id, allowed) in STEP_OUTCOMES {
            let o = wf.outputs.get(*step_id).cloned().unwrap_or(Value::Null);
            let own = o["outcome"].as_str().filter(|s| allowed.contains(s));
            let step_outcome = match *step_id {
                // The only waits in this workflow are approvals.
                "approve" if waiting => Some("waiting-approval"),
                "approve"
                    if own.is_some()
                        && (reason(&wf, "commit") == Some("declined")
                            || reason(&wf, "push") == Some("declined")) =>
                {
                    Some("declined")
                }
                _ => own,
            };
            let Some(step_outcome) = step_outcome else {
                continue;
            };
            out.push(receipt(
                &wf.workflow_id,
                step_id,
                step_outcome,
                [
                    count(&o, "secret"),
                    count(&o, "generated"),
                    count(&o, "local"),
                ],
            ));
        }
        Ok(out)
    }
}

fn receipt(run_id: &str, step_id: &str, outcome: &str, counts: [u64; 3]) -> Value {
    json!({
        "workflow_id": DEFINITION_ID,
        "run_id": run_id,
        "step_id": step_id,
        "outcome": outcome,
        "counts": {"secret": counts[0], "generated": counts[1], "local": counts[2]},
        "rules_added": 0,
        "files_untracked": 0,
    })
}

#[cfg(test)]
mod tests {
    use super::{keep_output, KEPT_OUTPUTS, RUN_OUTPUT};

    /// L-1: past the limit, the oldest output goes; the others stay.
    #[test]
    fn the_oldest_kept_output_goes_first() {
        for i in 0..=KEPT_OUTPUTS {
            keep_output(&format!("wf-evict-{i}"), "x".into());
        }
        let all = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
        let has = |id: &str| all.iter().any(|(k, _)| k == id);
        assert!(!has("wf-evict-0"));
        assert!(has("wf-evict-1"));
        assert!(has(&format!("wf-evict-{KEPT_OUTPUTS}")));
        assert_eq!(all.len(), KEPT_OUTPUTS);
    }
}
