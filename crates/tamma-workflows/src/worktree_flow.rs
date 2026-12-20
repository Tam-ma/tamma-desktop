//! `run.worktrees.prepare`: the shared local flow that gives a run or a thread its checkout.
//!
//! The flow runs inline, inside the checkout step of a run (`workflow-checkout`) or a thread
//! (`thread-checkout`). Its definition decides; the code only runs the primitives, each with the
//! floors it already keeps (the repository lock, path safety, fail-closed checks):
//!
//! * `worktree.status` looks up the checkout already registered for the work, and says which
//!   repositories a child thread may work in (`child_repos`: only its parent's, or any active
//!   repository the project recorded);
//! * `worktree.reuse` adopts the registered checkout (`registered: adopt`), or refuses it;
//! * `worktree.create` makes one: from `base_ref` when the caller names none, from the fetched
//!   remote as the caller's setting says (`start_from_origin`), with its setup command read
//!   from the project folder or from the checkout it starts from (`setup_from`).
//!
//! The shipped defaults are what Tamma did before the flow existed, so a single-repository
//! project sees no change. A repository folder read from the project's list is never trusted
//! as stored: it is canonicalized again and must still be inside the project folder, at use.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tamma_git::{GitError, Workspace, WorktreeRecord};

use crate::engine::StageDef;
use crate::shared_flows::{loaded, Runs, SharedFlow};

/// The worktree flow.
pub const WORKTREES_PREPARE: &str = "run.worktrees.prepare";
/// The trigger of a run's checkout.
pub const WORKFLOW_CHECKOUT: &str = "workflow-checkout";
/// The trigger of a thread's checkout.
pub const THREAD_CHECKOUT: &str = "thread-checkout";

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

/// What to do with a checkout already registered for the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Registered {
    /// Use it (an earlier attempt made it before a restart).
    Adopt,
    /// Refuse: the work must start from a new checkout.
    Refuse,
}

/// `worktree.reuse`'s parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReuseParams {
    pub registered: Registered,
}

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
    ProjectFolder,
    /// The checkout it starts from.
    Source,
}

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
    pub version: u32,
    triggers: BTreeSet<String>,
    pub status: StatusParams,
    pub reuse: ReuseParams,
    pub create: CreateParams,
}

/// One checkout the flow is asked for.
#[derive(Debug, Clone, Copy)]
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
    /// The caller's own start-from-origin setting.
    pub origin_setting: bool,
    /// A new generation's verified commit (`generation`, commit id), for a run's remediation.
    pub revision: Option<(i64, &'a str)>,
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
    /// The shipped flow's plan. A definition that did not load leaves checkouts refused, with
    /// its reason: nothing falls back to a hard-coded default.
    pub fn shipped() -> tamma_git::Result<Plan> {
        let off = |reason: &str| {
            GitError::Conflict(format!(
                "the worktree flow {WORKTREES_PREPARE} is off: {reason}"
            ))
        };
        let flow = loaded().get(WORKTREES_PREPARE).map_err(|e| off(&e))?;
        Plan::from_flow(flow).map_err(|e| off(&e))
    }

    /// The plan `flow` describes.
    pub fn from_flow(flow: &SharedFlow) -> Result<Plan, String> {
        if flow.runs != Runs::Inline {
            return Err("the worktree flow runs inline".into());
        }
        Ok(Plan {
            flow: flow.id.clone(),
            version: flow.version,
            triggers: flow.triggers.keys().cloned().collect(),
            status: params(flow, "worktree.status")?,
            reuse: params(flow, "worktree.reuse")?,
            create: params(flow, "worktree.create")?,
        })
    }

    /// Runs the flow for one checkout: the registered one, or a new one.
    pub fn prepare(&self, ws: &Workspace, c: &Checkout<'_>) -> tamma_git::Result<Prepared> {
        self.check(c)?;
        // `worktree.status`: an earlier attempt may have made it before a restart. A list that
        // cannot be read finds none, and the create below says what is wrong. A new generation
        // is always a new checkout (its previous one was removed first).
        let registered = ws
            .list(Some(c.source))
            .ok()
            .filter(|_| c.revision.is_none())
            .and_then(|l| l.into_iter().find(|w| w.workflow_id == c.owner));
        match registered {
            Some(record) => self.reuse(c, record),
            None => self.create(ws, c),
        }
    }

    /// The checks before any step: the trigger is one the flow runs on, and a folder read from
    /// the project's list is still inside the project folder.
    pub fn check(&self, c: &Checkout<'_>) -> tamma_git::Result<()> {
        if !self.triggers.contains(c.trigger) {
            return Err(GitError::Conflict(format!(
                "the worktree flow does not run on {}",
                c.trigger
            )));
        }
        match c.recorded_under {
            Some(root) => recheck(c.source, root),
            None => Ok(()),
        }
    }

    /// `worktree.reuse`: the checkout already registered for the work.
    pub fn reuse(&self, c: &Checkout<'_>, record: WorktreeRecord) -> tamma_git::Result<Prepared> {
        match self.reuse.registered {
            Registered::Adopt => Ok(Prepared {
                record,
                reused: true,
            }),
            Registered::Refuse => Err(GitError::Conflict(format!(
                "work {} already has a checkout, and the worktree flow makes a new one only",
                c.owner
            ))),
        }
    }

    /// `worktree.create`: a new checkout. A new generation's checkout starts from its verified
    /// commit, never from the remote, whatever the flow says.
    pub fn create(&self, ws: &Workspace, c: &Checkout<'_>) -> tamma_git::Result<Prepared> {
        let req = tamma_git::CreateRequest {
            repo_path: c.source.to_owned(),
            workflow_id: c.owner.to_owned(),
            base_ref: c.base_ref.unwrap_or(&self.create.base_ref).to_owned(),
            mode: tamma_git::CheckoutMode::Branch,
            start_from_origin: c.revision.is_none()
                && match self.create.start_from_origin {
                    StartFrom::Setting => c.origin_setting,
                    StartFrom::Always => true,
                    StartFrom::Never => false,
                },
        };
        let record = match (c.revision, self.create.setup_from, c.project_folder) {
            (Some((generation, revision)), ..) => ws.create_revision(&req, generation, revision)?,
            (None, SetupFrom::ProjectFolder, Some(folder)) => {
                ws.create_with_setup_root(&req, folder)?
            }
            (None, ..) => ws.create(&req)?,
        };
        Ok(Prepared {
            record,
            reused: false,
        })
    }
}

/// `source` canonicalized again, refused unless it is still inside `root` (a folder swapped
/// for a link that leads elsewhere is refused).
fn recheck(source: &Path, root: &Path) -> tamma_git::Result<()> {
    let refuse = || {
        GitError::UnsafePath("a recorded repository is no longer inside the project folder".into())
    };
    let root = tamma_core::paths::canonicalize(root).map_err(|_| refuse())?;
    let real = tamma_core::paths::canonicalize(source).map_err(|_| refuse())?;
    if real.starts_with(&root) {
        Ok(())
    } else {
        Err(refuse())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_flows::load;
    use serde_json::json;

    fn shipped_text() -> Value {
        serde_json::from_str(include_str!("../flows/run.worktrees.prepare.json")).unwrap()
    }

    fn plan_of(flow: &Value) -> Result<Plan, String> {
        let text = flow.to_string();
        let loaded = load(&[(WORKTREES_PREPARE, &text)]);
        match loaded.flow(WORKTREES_PREPARE) {
            Some(f) => Plan::from_flow(f),
            None => Err(loaded.broken[0].reason.clone()),
        }
    }

    #[test]
    fn the_shipped_plan_is_what_tamma_did_before() {
        let plan = Plan::shipped().unwrap();
        assert_eq!((plan.flow.as_str(), plan.version), (WORKTREES_PREPARE, 1));
        assert_eq!(plan.reuse.registered, Registered::Adopt);
        assert_eq!(plan.create.base_ref, "HEAD");
        assert_eq!(plan.create.start_from_origin, StartFrom::Setting);
        assert_eq!(plan.create.setup_from, SetupFrom::ProjectFolder);
        assert!(plan.triggers.contains(WORKFLOW_CHECKOUT));
        assert!(plan.triggers.contains(THREAD_CHECKOUT));
        // Inline: never in the catalog, never a run of its own.
        assert!(crate::engine::definition(WORKTREES_PREPARE).is_none());
    }

    #[test]
    fn a_worktree_step_belongs_only_in_an_inline_flow() {
        let mut flow = shipped_text();
        flow["runs"] = json!("workflow");
        assert!(plan_of(&flow).unwrap_err().contains("worktree.status"));
        let mut discover: Value =
            serde_json::from_str(include_str!("../flows/project.repos.discover.json")).unwrap();
        discover["runs"] = json!("inline");
        let text = discover.to_string();
        let loaded = load(&[(crate::shared_flows::REPOS_DISCOVER, &text)]);
        assert!(loaded.broken[0].reason.contains("repos.find"));
    }

    #[test]
    fn which_repositories_a_child_may_work_in_is_the_flows() {
        assert_eq!(
            Plan::shipped().unwrap().status.child_repos,
            ChildRepos::Project
        );
        let mut flow = shipped_text();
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
            origin_setting: false,
            revision: None,
        }
    }

    #[test]
    fn the_flow_runs_only_on_its_triggers() {
        let plan = Plan::shipped().unwrap();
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
    fn a_registered_checkout_is_adopted_or_refused_as_the_flow_says() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = repo_with_commit(&base, "project");
        let ws = workspace(&base);
        let plan = Plan::shipped().unwrap();
        let c = checkout(THREAD_CHECKOUT, &repo, None);
        let made = plan.prepare(&ws, &c).unwrap();
        assert!(!made.reused);
        let again = plan.prepare(&ws, &c).unwrap();
        assert!(again.reused);
        assert_eq!(again.record.worktree_id, made.record.worktree_id);
        let mut flow = shipped_text();
        flow["stages"][1]["params"]["registered"] = json!("refuse");
        let err = plan_of(&flow).unwrap().prepare(&ws, &c).unwrap_err();
        assert!(err.to_string().contains("makes a new one only"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_recorded_repository_swapped_for_a_link_to_outside_is_refused_at_use() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let project = base.join("project");
        let api = repo_with_commit(&base, "project/api");
        let ws = workspace(&base);
        let plan = Plan::shipped().unwrap();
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
        let mut flow = shipped_text();
        flow["stages"].as_array_mut().unwrap().remove(1);
        assert!(plan_of(&flow).unwrap_err().contains("worktree.reuse"));
        let mut flow = shipped_text();
        flow["stages"][2]["params"]["start_from_origin"] = json!("sometimes");
        assert!(plan_of(&flow).unwrap_err().contains("worktree.create"));
    }
}
