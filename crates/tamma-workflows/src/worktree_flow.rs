//! The worktree flow: a shared local flow that gives a run or a thread its checkout.
//!
//! The flow runs inline, inside the checkout step of a run (`workflow-checkout`) or a thread
//! (`thread-checkout`). Its definition decides; the code only runs the primitives, each with the
//! floors it already keeps (the repository lock, path safety, fail-closed checks):
//!
//! * `worktree.status` looks up the checkout already registered for the work, and says which
//!   repositories a child thread may work in (`child_repos`: only its parent's, or any active
//!   repository the project recorded);
//! * `worktree.reuse` adopts the checkout already registered for the same work;
//! * `worktree.create` makes one: from `base_ref` when the caller names none, from the fetched
//!   remote as the caller's setting says (`start_from_origin`), with its setup command read
//!   from the project folder, the repository the work is in, or the checkout it starts from
//!   (`setup_from`).
//!
//! The app ships no definition and nothing uses the flow yet: a host that hands threads no plan
//! (`ThreadsConfig::worktree_flow`) keeps the checkout code it has. A repository folder read
//! from the project's list is never trusted as stored: it is canonicalized again and must still
//! be inside the project folder, at use.
//!
//! Two things stay in code as safety floors, whatever a flow says: a checkout's branch is
//! `tamma/…` with a `-g<generation>` suffix for a run's later generations (cleanup recognises
//! Tamma's own branches by them), and its folder is `<repository id prefix>/<work id>`, so no
//! name a person or an agent chose becomes part of a path.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tamma_git::{GitError, Workspace, WorktreeRecord};

use crate::engine::StageDef;
use crate::shared_flows::{load, Runs, SharedFlow};

/// The trigger of a run's checkout.
pub const WORKFLOW_CHECKOUT: &str = crate::shared_flows::trigger::WORKFLOW_CHECKOUT;
/// The trigger of a thread's checkout.
pub const THREAD_CHECKOUT: &str = crate::shared_flows::trigger::THREAD_CHECKOUT;

/// Which repositories a child thread may work in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildRepos {
    /// Only its parent's.
    Parent,
    /// Its parent's, or any active repository the project recorded.
    Project,
}

/// `worktree.status`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {
    pub child_repos: ChildRepos,
}

/// `worktree.reuse`'s parameters: none. It always adopts the checkout already registered for
/// the same work (an earlier step of the run, or an attempt before a restart). A parameter
/// asking for a fresh checkout comes back only with a real case and its test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReuseParams {}

/// Whether a new checkout starts from the fetched remote default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFrom {
    /// As the caller's setting says (the thread's or the run's).
    Setting,
    Always,
    Never,
}

/// Where a new checkout's setup command is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupFrom {
    /// The project folder the caller names, else the repository the checkout starts from.
    /// Work in another repository of the project is refused: its setup is that repository's,
    /// which a flow asks for with `repository`.
    ProjectFolder,
    /// The repository the work is in: a repository read from the project's list, else the
    /// project folder the caller names.
    Repository,
    /// The checkout it starts from.
    Source,
}

/// Why work in another repository of the project is refused by a flow that reads the setup
/// command from the project folder.
const SETUP_FROM_PROJECT_FOLDER: &str = "the worktree flow reads the setup command from the \
    project folder (setup_from: project_folder), but this work is in another repository of the \
    project; a flow for such work says setup_from: repository";

/// `worktree.create`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateParams {
    /// The base when the caller names none.
    pub base_ref: String,
    pub start_from_origin: StartFrom,
    pub setup_from: SetupFrom,
}

/// The flow's decisions, read from its definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub flow: String,
    pub version: crate::shared_flows::FlowVersion,
    triggers: BTreeSet<String>,
    pub status: StatusParams,
    pub create: CreateParams,
}

/// One checkout the flow is asked for.
#[derive(Clone, Copy)]
pub struct Checkout<'a> {
    pub trigger: &'a str,
    /// The run or thread the checkout is for.
    pub owner: &'a str,
    /// The checkout it starts from (a repository, or the parent's checkout).
    pub source: &'a Path,
    /// Set when `source` was read from the project's repository list: the project folder it
    /// must still be inside, checked at use.
    pub recorded_under: Option<&'a Path>,
    /// The project folder whose setup command applies, when the caller knows it.
    pub project_folder: Option<&'a Path>,
    /// The base the caller asked for.
    pub base_ref: Option<&'a str>,
    /// The caller's own start-from-origin setting. It may ask the forge, so it is asked only
    /// when the flow follows the setting and a new checkout is made.
    pub origin_setting: &'a dyn Fn() -> bool,
    /// A new generation's verified commit (`generation`, commit id), for a run's remediation.
    pub revision: Option<(i64, &'a str)>,
}

impl std::fmt::Debug for Checkout<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checkout")
            .field("trigger", &self.trigger)
            .field("owner", &self.owner)
            .field("source", &self.source)
            .field("recorded_under", &self.recorded_under)
            .field("project_folder", &self.project_folder)
            .field("base_ref", &self.base_ref)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

/// A checkout that passed [`Plan::check`], and the folder its steps use: canonical when it was
/// read from the project's list. Only `check` makes one, so no step runs on an unchecked folder.
#[derive(Debug, Clone)]
pub struct Checked {
    source: PathBuf,
}

impl Checked {
    /// The folder the steps use.
    pub fn source(&self) -> &Path {
        &self.source
    }
}

/// The checkout the flow gave, and whether it was already there.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub record: WorktreeRecord,
    pub reused: bool,
}

fn params<T: serde::de::DeserializeOwned>(flow: &SharedFlow, action: &str) -> Result<T, String> {
    let found = flow.stages.iter().find_map(|s| match s {
        StageDef::Action {
            action: a, params, ..
        } if a == action => Some(params),
        _ => None,
    });
    let raw = found.ok_or_else(|| format!("the flow has no {action} step"))?;
    serde_json::from_value(if raw.is_null() {
        Value::Object(Default::default())
    } else {
        raw.clone()
    })
    .map_err(|e| format!("the {action} step's parameters are not valid: {e}"))
}

impl Plan {
    /// The plan the definition `text` of the flow `id` describes, checked by the flow loader:
    /// a definition the loader refuses gives no plan.
    pub fn from_definition(id: &str, text: &str) -> Result<Plan, String> {
        let loaded = load(&[(id, text)]);
        Plan::from_flow(loaded.get(id)?)
    }

    /// The plan `flow` describes.
    fn from_flow(flow: &SharedFlow) -> Result<Plan, String> {
        if flow.runs != Runs::Inline {
            return Err("the worktree flow runs inline".into());
        }
        Ok(Plan {
            flow: flow.id.clone(),
            version: flow.version,
            triggers: flow.triggers.keys().cloned().collect(),
            status: params(flow, "worktree.status")?,
            create: params(flow, "worktree.create")?,
        })
    }

    /// Runs the flow for one checkout: the registered one, or a new one.
    pub fn prepare(&self, ws: &Workspace, c: &Checkout<'_>) -> tamma_git::Result<Prepared> {
        let checked = self.check(c)?;
        self.prepare_checked(ws, c, &checked)
    }

    /// [`Self::prepare`] after [`Self::check`], for a caller that reads the checked folder
    /// between the two.
    pub fn prepare_checked(
        &self,
        ws: &Workspace,
        c: &Checkout<'_>,
        checked: &Checked,
    ) -> tamma_git::Result<Prepared> {
        // `worktree.status`: an earlier attempt may have made it before a restart. A list that
        // cannot be read finds none, and the create below says what is wrong. A new generation
        // is always a new checkout (its previous one was removed first).
        let registered = ws
            .list(Some(checked.source()))
            .ok()
            .filter(|_| c.revision.is_none())
            .and_then(|l| l.into_iter().find(|w| w.workflow_id == c.owner));
        match registered {
            // `worktree.reuse`: the work's own checkout, adopted.
            Some(record) => Ok(Prepared {
                record,
                reused: true,
            }),
            None => self.create(ws, c, checked),
        }
    }

    /// The checks before any step: the trigger is one the flow runs on, and a folder read from
    /// the project's list is still inside the project folder. Run it before any Git read of
    /// the folder; the steps then use the canonical folder it gives.
    pub fn check(&self, c: &Checkout<'_>) -> tamma_git::Result<Checked> {
        if !self.triggers.contains(c.trigger) {
            return Err(GitError::Conflict(format!(
                "the worktree flow does not run on {}",
                c.trigger
            )));
        }
        if c.recorded_under.is_some() && self.create.setup_from == SetupFrom::ProjectFolder {
            return Err(GitError::Conflict(SETUP_FROM_PROJECT_FOLDER.into()));
        }
        let source = match c.recorded_under {
            Some(root) => recheck(c.source, root)?,
            None => c.source.to_owned(),
        };
        Ok(Checked { source })
    }

    /// `worktree.create`: a new checkout. A new generation's checkout starts from its verified
    /// commit, never from the remote, whatever the flow says. A folder read from the project's
    /// list is checked again by Git's own view of it (top folder and Git directory), before the
    /// fetch and under the repository lock.
    pub fn create(
        &self,
        ws: &Workspace,
        c: &Checkout<'_>,
        checked: &Checked,
    ) -> tamma_git::Result<Prepared> {
        let req = tamma_git::CreateRequest {
            repo_path: checked.source.clone(),
            workflow_id: c.owner.to_owned(),
            base_ref: c.base_ref.unwrap_or(&self.create.base_ref).to_owned(),
            mode: tamma_git::CheckoutMode::Branch,
            start_from_origin: c.revision.is_none()
                && match self.create.start_from_origin {
                    StartFrom::Setting => (c.origin_setting)(),
                    StartFrom::Always => true,
                    StartFrom::Never => false,
                },
        };
        // `check` refused work in another repository under `project_folder`.
        let setup_root = match (c.revision, self.create.setup_from) {
            (None, SetupFrom::ProjectFolder) => c.project_folder,
            (None, SetupFrom::Repository) => match c.recorded_under {
                Some(_) => Some(checked.source.as_path()),
                None => c.project_folder,
            },
            _ => None,
        };
        let record = ws.create_with(
            &req,
            tamma_git::CreateOptions {
                inside: c.recorded_under,
                revision: c.revision,
                setup_root,
            },
        )?;
        Ok(Prepared {
            record,
            reused: false,
        })
    }
}

/// `source` canonicalized again, refused unless it is still inside `root` (a folder swapped
/// for a link that leads elsewhere is refused).
fn recheck(source: &Path, root: &Path) -> tamma_git::Result<PathBuf> {
    let refuse = || {
        GitError::UnsafePath("a recorded repository is no longer inside the project folder".into())
    };
    let root = tamma_core::paths::canonicalize(root).map_err(|_| refuse())?;
    let real = tamma_core::paths::canonicalize(source).map_err(|_| refuse())?;
    if real.starts_with(&root) {
        Ok(real)
    } else {
        Err(refuse())
    }
}

/// A made-up worktree flow for the crate's tests (the app ships no definition).
#[cfg(test)]
pub(crate) const SAMPLE_ID: &str = "sample.worktrees.make";
#[cfg(test)]
pub(crate) const SAMPLE: &str =
    include_str!("../tests/fixtures/sample-flows/sample.worktrees.make/1.0.0.json");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_json() -> Value {
        serde_json::from_str(SAMPLE).unwrap()
    }

    fn plan_of(flow: &Value) -> Result<Plan, String> {
        Plan::from_definition(SAMPLE_ID, &flow.to_string())
    }

    fn sample_plan() -> Plan {
        plan_of(&sample_json()).unwrap()
    }

    #[test]
    fn a_plan_is_what_its_definition_says() {
        let plan = sample_plan();
        assert_eq!(
            (plan.flow.as_str(), plan.version.to_string().as_str()),
            (SAMPLE_ID, "1.0.0")
        );
        assert_eq!(plan.create.base_ref, "HEAD");
        assert_eq!(plan.create.start_from_origin, StartFrom::Setting);
        assert_eq!(plan.create.setup_from, SetupFrom::ProjectFolder);
        assert!(plan.triggers.contains(WORKFLOW_CHECKOUT));
        assert!(plan.triggers.contains(THREAD_CHECKOUT));
    }

    #[test]
    fn a_definition_that_still_says_what_to_do_with_a_registered_checkout_is_refused() {
        // `worktree.reuse` takes no parameter: it always adopts the work's own checkout.
        let mut flow = sample_json();
        flow["stages"][1]["params"] = json!({"registered": "adopt"});
        // The format schema refuses it at the step's parameters; a reason never names a key the
        // format does not declare.
        let why = plan_of(&flow).unwrap_err();
        assert_eq!(
            why, "it does not match the definition format, at /stages/1/params",
            "{why}"
        );
    }

    #[test]
    fn a_worktree_step_belongs_only_in_an_inline_flow() {
        let mut flow = sample_json();
        flow["runs"] = json!("workflow");
        assert!(plan_of(&flow).unwrap_err().contains("worktree.status"));
        let mut discover: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/sample-flows/sample.repos.scan/1.0.0.json"
        ))
        .unwrap();
        discover["runs"] = json!("inline");
        let text = discover.to_string();
        let loaded = load(&[("sample.repos.scan", &text)]);
        assert!(loaded.broken[0].reason.contains("repos.find"));
    }

    #[test]
    fn which_repositories_a_child_may_work_in_is_the_flows() {
        assert_eq!(sample_plan().status.child_repos, ChildRepos::Project);
        let mut flow = sample_json();
        flow["stages"][0]["params"]["child_repos"] = json!("parent");
        assert_eq!(
            plan_of(&flow).unwrap().status.child_repos,
            ChildRepos::Parent
        );
    }

    fn checkout<'a>(trigger: &'a str, source: &'a Path, root: Option<&'a Path>) -> Checkout<'a> {
        Checkout {
            trigger,
            owner: "t1",
            source,
            recorded_under: root,
            project_folder: None,
            base_ref: None,
            origin_setting: &|| false,
            revision: None,
        }
    }

    #[test]
    fn the_flow_runs_only_on_its_triggers() {
        let plan = sample_plan();
        let here = Path::new(".");
        assert!(plan.check(&checkout(THREAD_CHECKOUT, here, None)).is_ok());
        let err = plan.check(&checkout("schedule", here, None)).unwrap_err();
        assert!(
            err.to_string().contains("does not run on schedule"),
            "{err}"
        );
    }

    /// A temporary folder holding `project/` and a workspace, and a repository with one commit
    /// at `rel` under it.
    fn repo_with_commit(base: &Path, rel: &str) -> std::path::PathBuf {
        let dir = base.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        let git = tamma_git::Git::system().unwrap();
        let run = |args: &[&str]| git.cmd(&dir).args(args).run().unwrap();
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        run(&["add", "-A"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "x",
        ]);
        dir
    }

    fn workspace(base: &Path) -> Workspace {
        Workspace::open(tamma_git::WorkspaceConfig::new(base.join("worktrees"))).unwrap()
    }

    #[test]
    fn a_registered_checkout_is_adopted() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = repo_with_commit(&base, "project");
        let ws = workspace(&base);
        let plan = sample_plan();
        let c = checkout(THREAD_CHECKOUT, &repo, None);
        let made = plan.prepare(&ws, &c).unwrap();
        assert!(!made.reused);
        let again = plan.prepare(&ws, &c).unwrap();
        assert!(again.reused);
        assert_eq!(again.record.worktree_id, made.record.worktree_id);
    }

    #[cfg(unix)]
    #[test]
    fn a_recorded_repository_swapped_for_a_link_to_outside_is_refused_at_use() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let project = base.join("project");
        let api = repo_with_commit(&base, "project/api");
        let ws = workspace(&base);
        // Work in another repository of the project reads its setup from that repository.
        let mut flow = sample_json();
        flow["stages"][2]["params"]["setup_from"] = json!("repository");
        let plan = plan_of(&flow).unwrap();
        // While it is inside the project, it is checked out.
        assert!(plan
            .check(&checkout(THREAD_CHECKOUT, &api, Some(&project)))
            .is_ok());
        let outside = repo_with_commit(&base, "outside");
        std::fs::remove_dir_all(&api).unwrap();
        std::os::unix::fs::symlink(&outside, &api).unwrap();
        let err = plan
            .prepare(&ws, &checkout(THREAD_CHECKOUT, &api, Some(&project)))
            .unwrap_err();
        assert!(matches!(err, GitError::UnsafePath(_)), "{err}");
        assert!(ws.list(Some(&outside)).unwrap().is_empty());
        // A folder that is gone is refused the same way.
        std::fs::remove_file(&api).unwrap();
        let gone = plan.check(&checkout(THREAD_CHECKOUT, &api, Some(&project)));
        assert!(matches!(gone, Err(GitError::UnsafePath(_))));
    }

    #[test]
    fn a_missing_step_or_a_bad_parameter_leaves_no_plan() {
        let mut flow = sample_json();
        flow["stages"].as_array_mut().unwrap().remove(1);
        assert!(plan_of(&flow).unwrap_err().contains("worktree.reuse"));
        let mut flow = sample_json();
        flow["stages"][2]["params"]["start_from_origin"] = json!("sometimes");
        assert_eq!(
            plan_of(&flow).unwrap_err(),
            "a step's parameters are not what its action takes, at /stages/2/params/start_from_origin"
        );
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let git = tamma_git::Git::system().unwrap();
        git.cmd(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .run()
            .unwrap()
            .text()
    }

    /// `upstream` with one commit, `project` cloned from it, then a second commit on
    /// `upstream` only (what a fetch brings), and a tag `first` in `project` at its one commit
    /// under a second local commit.
    struct Clone {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        project: PathBuf,
        local_head: String,
        first: String,
        upstream_head: String,
    }

    fn clone_behind_upstream() -> Clone {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let upstream = repo_with_commit(&base, "upstream");
        git_in(&base, &["clone", "-q", "upstream", "project"]);
        let project = base.join("project");
        let first = git_in(&project, &["rev-parse", "HEAD"]);
        git_in(&project, &["tag", "first"]);
        git_in(&project, &["commit", "-q", "--allow-empty", "-m", "local"]);
        git_in(
            &upstream,
            &["commit", "-q", "--allow-empty", "-m", "upstream"],
        );
        Clone {
            local_head: git_in(&project, &["rev-parse", "HEAD"]),
            upstream_head: git_in(&upstream, &["rev-parse", "HEAD"]),
            first,
            base,
            project,
            _tmp: tmp,
        }
    }

    /// A workspace whose setup hook records the folder each setup is read from.
    fn recording_workspace(
        base: &Path,
    ) -> (
        std::sync::Arc<Workspace>,
        std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>>,
    ) {
        let ws = std::sync::Arc::new(workspace(base));
        let roots = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = roots.clone();
        ws.set_setup_hooks(
            std::sync::Arc::new(move |root: &Path| {
                seen.lock().unwrap().push(root.to_owned());
                tamma_git::SetupPlan::NoScript
            }),
            std::sync::Arc::new(|_, _| {}),
        );
        (ws, roots)
    }

    fn head_of(record: &WorktreeRecord) -> String {
        git_in(&record.worktree_path, &["rev-parse", "HEAD"])
    }

    #[test]
    fn where_a_new_checkout_starts_is_the_flows() {
        let fx = clone_behind_upstream();
        let (ws, _) = recording_workspace(&fx.base);
        let count = std::cell::Cell::new(0);
        let asked = &count;
        let setting = |on: bool| {
            move || {
                asked.set(asked.get() + 1);
                on
            }
        };
        let plan_with = |start: &str| {
            let mut flow = sample_json();
            flow["stages"][2]["params"]["start_from_origin"] = json!(start);
            plan_of(&flow).unwrap()
        };
        let made = |plan: &Plan, owner: &str, origin: &dyn Fn() -> bool| {
            let c = Checkout {
                owner,
                origin_setting: origin,
                ..checkout(THREAD_CHECKOUT, &fx.project, None)
            };
            head_of(&plan.prepare(&ws, &c).unwrap().record)
        };

        // The sample flow follows the setting, and asks it once.
        let sample = sample_plan();
        assert_eq!(made(&sample, "s-off", &setting(false)), fx.local_head);
        assert_eq!(made(&sample, "s-on", &setting(true)), fx.upstream_head);
        assert_eq!(asked.get(), 2);
        // `always` and `never` decide without asking: the setting may ask the forge.
        assert_eq!(
            made(&plan_with("always"), "always", &setting(false)),
            fx.upstream_head
        );
        assert_eq!(
            made(&plan_with("never"), "never", &setting(true)),
            fx.local_head
        );
        assert_eq!(asked.get(), 2);
        // A checkout already registered is reused without asking.
        assert_eq!(made(&sample, "s-off", &setting(true)), fx.local_head);
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_new_generation_never_asks_where_to_start() {
        let fx = clone_behind_upstream();
        let (ws, _) = recording_workspace(&fx.base);
        let asked = std::cell::Cell::new(0);
        let origin = || {
            asked.set(asked.get() + 1);
            true
        };
        let c = Checkout {
            base_ref: Some("refs/heads/main"),
            origin_setting: &origin,
            revision: Some((2, &fx.first)),
            ..checkout(WORKFLOW_CHECKOUT, &fx.project, None)
        };
        let record = sample_plan().prepare(&ws, &c).unwrap().record;
        assert_eq!(head_of(&record), fx.first);
        assert_eq!(asked.get(), 0);
    }

    #[test]
    fn the_base_when_none_is_named_is_the_flows() {
        let fx = clone_behind_upstream();
        let (ws, _) = recording_workspace(&fx.base);
        let sample = sample_plan();
        let c = checkout(THREAD_CHECKOUT, &fx.project, None);
        assert_eq!(
            head_of(&sample.prepare(&ws, &c).unwrap().record),
            fx.local_head
        );
        let mut flow = sample_json();
        flow["stages"][2]["params"]["base_ref"] = json!("first");
        let plan = plan_of(&flow).unwrap();
        let c = Checkout {
            owner: "t2",
            ..checkout(THREAD_CHECKOUT, &fx.project, None)
        };
        assert_eq!(head_of(&plan.prepare(&ws, &c).unwrap().record), fx.first);
        // A base the caller names wins over the flow's.
        let c = Checkout {
            owner: "t3",
            base_ref: Some("HEAD"),
            ..checkout(THREAD_CHECKOUT, &fx.project, None)
        };
        assert_eq!(
            head_of(&plan.prepare(&ws, &c).unwrap().record),
            fx.local_head
        );
    }

    #[test]
    fn where_the_setup_command_is_read_is_the_flows() {
        let fx = clone_behind_upstream();
        let (ws, roots) = recording_workspace(&fx.base);
        let folder = fx.base.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let c = Checkout {
            project_folder: Some(&folder),
            ..checkout(THREAD_CHECKOUT, &fx.project, None)
        };
        sample_plan().prepare(&ws, &c).unwrap();
        let mut flow = sample_json();
        flow["stages"][2]["params"]["setup_from"] = json!("source");
        let c = Checkout { owner: "t2", ..c };
        plan_of(&flow).unwrap().prepare(&ws, &c).unwrap();
        assert_eq!(*roots.lock().unwrap(), [folder, fx.project.clone()]);
    }

    #[test]
    fn work_in_another_repository_reads_its_setup_only_where_the_flow_says() {
        let fx = clone_behind_upstream();
        let (ws, roots) = recording_workspace(&fx.base);
        let folder = fx.base.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        // `project` read from the project's list (under `base`), the project folder elsewhere.
        let elsewhere = Checkout {
            project_folder: Some(&folder),
            ..checkout(THREAD_CHECKOUT, &fx.project, Some(&fx.base))
        };
        // `project_folder` would silently mean the other repository: refused, before any step.
        let refused = sample_plan().prepare(&ws, &elsewhere).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("a flow for such work says setup_from: repository"),
            "{refused}"
        );
        assert!(roots.lock().unwrap().is_empty());
        let mut flow = sample_json();
        flow["stages"][2]["params"]["setup_from"] = json!("repository");
        let plan = plan_of(&flow).unwrap();
        plan.prepare(&ws, &elsewhere).unwrap();
        // Work in the project's own repository reads the project folder's.
        let home = Checkout {
            owner: "t2",
            project_folder: Some(&folder),
            ..checkout(THREAD_CHECKOUT, &fx.project, None)
        };
        plan.prepare(&ws, &home).unwrap();
        assert_eq!(*roots.lock().unwrap(), [fx.project.clone(), folder]);
    }
}
