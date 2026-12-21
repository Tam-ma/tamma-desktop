//! A child thread's checkout comes from the worktree flow the host hands threads (here a
//! made-up one). The flow says
//! which repositories a child may work in: its parent's, or another one the project recorded.
//! A recorded repository's folder is read from the project's list and checked again at use.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::path::{Path, PathBuf};

use common::{err_code, flow_with_child_repos, git, ok, Fx};
use serde_json::{json, Value};

/// A repository with one commit (a worktree needs one).
fn committed_repo(dir: &Path, file: &str) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(dir, &["config", k, v]);
    }
    std::fs::write(dir.join(file), "x\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", "init"]);
}

/// The fixture's repository as a project that also holds `api`, a repository of its own that
/// the project recorded, and a parent thread working in the project folder.
fn project_with_api(fx: &Fx, t: &tamma_threads::Threads) -> (String, String, PathBuf) {
    let api = fx.repo.join("api");
    committed_repo(&api, "api.rs");
    let project = ok(t, "project.add", json!({"path": fx.repo}))["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        t,
        "project.repos.add",
        json!({"project_id": project, "path": api}),
    );
    let parent = ok(
        t,
        "thread.create",
        json!({"title": "Ship", "role": "orc", "project_id": project, "repo_path": fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (project, parent, api)
}

/// The fixture's threads, handed a worktree flow that lets a child work in another repository.
fn threads(fx: &Fx) -> tamma_threads::Threads {
    let mut cfg = fx.config();
    cfg.worktree_flow = Some(flow_with_child_repos("project"));
    tamma_threads::Threads::open(cfg, fx.sink()).unwrap()
}

#[test]
fn without_a_worktree_flow_children_stay_home_and_are_checked_out_as_before() {
    let fx = Fx::new();
    // As the app runs today: the host hands no flow.
    let t = fx.threads();
    let (_, parent, api) = project_with_api(&fx, &t);
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "THREAD.SCOPE_MISMATCH"
    );
    let d = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    let wt = PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("README.md").exists());
    let child = d["thread"]["thread_id"].as_str().unwrap();
    let ready = fx
        .events_of("THREAD.WORKSPACE.READY")
        .into_iter()
        .find(|e| e["threadId"] == child)
        .unwrap();
    for key in ["flowId", "flowVersion", "reused"] {
        assert!(ready.get(key).is_none(), "{key}");
    }
}

#[test]
fn a_restart_without_the_flow_refuses_a_child_waiting_for_another_repository() {
    let fx = Fx::new();
    let got = checkout_after_restart(&fx, None, |_, _, _, _| {});
    assert_eq!(got["thread"]["workspace_state"], "failed");
    assert!(got["thread"]["worktree_path"].is_null());
    untouched(&fx, &fx.repo.join("api"));
}

fn delegate(parent: &str, repo: &Path) -> Value {
    json!({"parent_thread_id": parent, "role": "developer", "task": "Fix the API", "repo_path": repo})
}

fn thread(t: &tamma_threads::Threads, id: &str) -> Value {
    ok(t, "thread.get", json!({"thread_id": id}))
}

#[test]
fn a_child_works_in_another_repository_the_project_recorded() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    assert_eq!(d["thread"]["workspace_state"], "ready", "{d}");
    // Its checkout is of `api`, not of the project folder.
    let wt = PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("api.rs").exists());
    assert!(!wt.join("README.md").exists());
    // The event says which flow made it, and that it is new.
    let child = d["thread"]["thread_id"].as_str().unwrap();
    let ready = fx
        .events_of("THREAD.WORKSPACE.READY")
        .into_iter()
        .find(|e| e["threadId"] == child)
        .unwrap();
    assert_eq!(ready["flowId"], "sample.worktrees.make");
    assert_eq!(ready["flowVersion"], "1.0.0");
    assert_eq!(ready["reused"], false);
}

#[test]
fn a_child_in_its_parents_repository_is_checked_out_as_before() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, _) = project_with_api(&fx, &t);
    let d = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    let wt = PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("README.md").exists());
}

#[test]
fn a_repository_the_project_did_not_record_is_refused() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, _) = project_with_api(&fx, &t);
    let web = fx.repo.join("web");
    committed_repo(&web, "web.rs");
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &web)),
        "THREAD.SCOPE_MISMATCH"
    );
    // Nor does a child of another repository share its parent's checkout.
    let mut shared = delegate(&parent, &fx.repo.join("api"));
    shared["isolation"] = json!("shared");
    assert_eq!(
        err_code(&t, "thread.delegate", shared),
        "THREAD.WORKSPACE_UNAVAILABLE"
    );
}

/// Delegates with the checkout held back (a crash before it), runs `between` (given the
/// project, `api` and the child), then lets the restart make it, and returns the child.
fn checkout_after(
    fx: &Fx,
    between: impl FnOnce(&tamma_threads::Threads, &str, &Path, &str),
) -> Value {
    checkout_after_restart(fx, Some(flow_with_child_repos("project")), between)
}

/// [`checkout_after`], with the restart running the worktree flow `flow`.
fn checkout_after_restart(
    fx: &Fx,
    flow: Option<tamma_workflows::worktree_flow::Plan>,
    between: impl FnOnce(&tamma_threads::Threads, &str, &Path, &str),
) -> Value {
    let t = threads(fx);
    let (project, parent, api) = project_with_api(fx, &t);
    fx.faults.arm("checkout.before", 1);
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(thread(&t, &child)["thread"]["workspace_state"], "pending");
    between(&t, &project, &api, &child);
    drop(t);
    let mut cfg = fx.config();
    cfg.worktree_flow = flow;
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    t.recover().unwrap();
    thread(&t, &child)
}

/// No branch Tamma made and no worktree entry in the repository at `dir`.
fn untouched(fx: &Fx, dir: &Path) {
    assert_eq!(git(dir, &["branch", "--list", "tamma/*"]).trim(), "");
    assert!(!dir.join(".git/worktrees").exists());
    assert!(fx.workspace.list(Some(dir)).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_recorded_repository_swapped_for_a_link_to_outside_is_refused_at_use() {
    let fx = Fx::new();
    let outside = fx.base.join("outside");
    committed_repo(&outside, "secret.rs");
    let got = checkout_after(&fx, |_, _, api, _| {
        std::fs::remove_dir_all(api).unwrap();
        std::os::unix::fs::symlink(&outside, api).unwrap();
    });
    assert_eq!(got["thread"]["workspace_state"], "failed", "{got}");
    assert!(got["thread"]["worktree_path"].is_null(), "{got}");
    assert!(
        got.to_string()
            .contains("no longer inside the project folder"),
        "{got}"
    );
    assert!(fx.workspace.list(Some(&outside)).unwrap().is_empty());
}

#[test]
fn a_repository_taken_off_the_list_before_the_checkout_is_refused() {
    let fx = Fx::new();
    let got = checkout_after(&fx, |t, project, _, _| {
        ok(
            t,
            "project.repos.remove",
            json!({"project_id": project, "name": "api"}),
        );
    });
    assert_eq!(got["thread"]["workspace_state"], "failed", "{got}");
    assert!(
        got.to_string().contains("no longer in the project's list"),
        "{got}"
    );
}

#[test]
fn a_checkout_held_back_by_a_crash_is_made_by_the_restart() {
    let fx = Fx::new();
    let got = checkout_after(&fx, |_, _, _, _| {});
    assert_eq!(got["thread"]["workspace_state"], "ready", "{got}");
    let wt = PathBuf::from(got["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("api.rs").exists());
}

#[cfg(unix)]
#[test]
fn a_recorded_repository_swapped_after_the_check_is_refused_by_the_checkout() {
    let fx = Fx::new();
    let outside = fx.base.join("outside");
    committed_repo(&outside, "secret.rs");
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    // Between the flow's check and the checkout, the folder becomes a link to outside.
    let (swap, to) = (api.clone(), outside.clone());
    fx.faults.on(
        "checkout.after_recheck",
        std::sync::Arc::new(move || {
            if swap.is_dir() && !swap.is_symlink() {
                std::fs::remove_dir_all(&swap).unwrap();
                std::os::unix::fs::symlink(&to, &swap).unwrap();
            }
        }),
    );
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    assert_eq!(d["thread"]["workspace_state"], "failed", "{d}");
    let child = d["thread"]["thread_id"].as_str().unwrap();
    assert!(
        thread(&t, child)
            .to_string()
            .contains("not inside the project folder"),
        "{d}"
    );
    untouched(&fx, &outside);
}

#[test]
fn a_child_admitted_to_another_repository_is_refused_once_the_flow_keeps_it_home() {
    let fx = Fx::new();
    let got = checkout_after_restart(&fx, Some(flow_with_child_repos("parent")), |_, _, _, _| {});
    assert_eq!(got["thread"]["workspace_state"], "failed", "{got}");
    assert!(got["thread"]["worktree_path"].is_null(), "{got}");
    assert_eq!(
        got["thread"]["last_error_code"], "THREAD.WORKSPACE_UNAVAILABLE",
        "{got}"
    );
    assert!(
        got["thread"]["last_error"]
            .as_str()
            .unwrap()
            .contains("THREAD.SCOPE_MISMATCH"),
        "{got}"
    );
}

#[test]
fn a_flow_that_keeps_children_home_refuses_another_repository_at_admission() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    cfg.worktree_flow = Some(flow_with_child_repos("parent"));
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let (_, parent, api) = project_with_api(&fx, &t);
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "THREAD.SCOPE_MISMATCH"
    );
    let d = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    assert_eq!(d["thread"]["workspace_state"], "ready", "{d}");
}

#[test]
fn a_child_in_another_repository_is_governed_by_that_repository() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "governance.denied_actions", "value": ["agent-action:delegate.implementer"]}),
    );
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "GOVERNANCE.DENIED"
    );
    // The project folder's own rules are unchanged.
    ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
}

#[test]
fn another_repository_cannot_loosen_the_projects_rules() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    // The project's runtime rules deny the child; `api` says nothing.
    ok(
        &t,
        "config.set_local",
        json!({"scope": "runtime", "repo_path": fx.repo, "path": "governance.denied_actions", "value": ["agent-action:delegate.implementer"]}),
    );
    for repo in [&fx.repo, &api] {
        assert_eq!(
            err_code(&t, "thread.delegate", delegate(&parent, repo)),
            "GOVERNANCE.DENIED"
        );
    }
}

#[test]
fn a_child_in_another_repository_runs_that_repositorys_setup() {
    let fx = Fx::new();
    let roots = std::sync::Arc::new(std::sync::Mutex::new(Vec::<PathBuf>::new()));
    let seen = roots.clone();
    fx.workspace.set_setup_hooks(
        std::sync::Arc::new(move |root: &Path| {
            seen.lock().unwrap().push(root.to_owned());
            tamma_git::SetupPlan::NoScript
        }),
        std::sync::Arc::new(|_, _| {}),
    );
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    assert_eq!(d["thread"]["workspace_state"], "ready", "{d}");
    let api = tamma_core::paths::canonicalize(&api).unwrap();
    assert_eq!(*roots.lock().unwrap(), [api]);
}

#[test]
fn a_checkout_a_crashed_attempt_left_registered_is_adopted() {
    let fx = Fx::new();
    let mut made = None;
    let got = checkout_after(&fx, |_, _, api, child| {
        let rec = fx
            .workspace
            .create(&tamma_git::CreateRequest {
                repo_path: api.to_owned(),
                workflow_id: child.to_owned(),
                base_ref: "HEAD".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        made = Some(rec.worktree_path);
    });
    assert_eq!(got["thread"]["workspace_state"], "ready", "{got}");
    let made = made.unwrap();
    assert_eq!(
        got["thread"]["worktree_path"].as_str().unwrap(),
        made.to_string_lossy()
    );
    let ready = fx
        .events_of("THREAD.WORKSPACE.READY")
        .into_iter()
        .find(|e| e["threadId"] == got["thread"]["thread_id"])
        .unwrap();
    assert_eq!(ready["reused"], true);
}

#[test]
fn a_child_in_another_repository_never_goes_without_a_checkout() {
    let fx = Fx::new();
    let agents = fx.home.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("scout.toml"),
        "display_name = \"Scout\"\ndescription = \"Looks around.\"\nprompt_template = \"roles/reviewer\"\nrouting_role = \"developer\"\ndefault_workspace_mode = \"scratch\"\n",
    )
    .unwrap();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let scout = |repo: &Path| {
        let mut d = delegate(&parent, repo);
        d["role"] = json!("scout");
        d
    };
    // A role that works without a folder keeps it: there is no repository to carry.
    assert_eq!(
        err_code(&t, "thread.delegate", scout(&api)),
        "THREAD.WORKSPACE_UNAVAILABLE"
    );
    let home = ok(&t, "thread.delegate", scout(&fx.repo));
    assert_eq!(home["thread"]["workspace_mode"], "scratch", "{home}");
}

/// The thread id of `api`'s child (an implementer working in `api`).
fn child_in_api(t: &tamma_threads::Threads, parent: &str, api: &Path, one_shot: bool) -> String {
    let mut d = delegate(parent, api);
    d["one_shot"] = json!(one_shot);
    let d = ok(t, "thread.delegate", d);
    assert_eq!(d["thread"]["workspace_state"], "ready", "{d}");
    d["thread"]["thread_id"].as_str().unwrap().to_owned()
}

fn deny_in(t: &tamma_threads::Threads, repo: &Path, key: &str) {
    ok(
        t,
        "config.set_local",
        json!({"repo_path": repo, "path": "governance.denied_actions", "value": [key]}),
    );
}

#[test]
fn a_grandchild_works_under_the_rules_of_its_parents_repository() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, true);
    deny_in(&t, &api, "agent-action:delegate.reviewer");
    let grandchild = json!({"parent_thread_id": child, "role": "reviewer", "task": "Check it"});
    assert_eq!(
        err_code(&t, "thread.delegate", grandchild),
        "GOVERNANCE.DENIED"
    );
    let panel =
        json!({"parent_thread_id": child, "role": "reviewer", "subject": "Check it", "members": 2});
    assert_eq!(err_code(&t, "thread.panel", panel), "GOVERNANCE.DENIED");
    // A reviewer under the project folder's own thread is not under `api`'s rules.
    let mut home = delegate(&parent, &fx.repo);
    home["role"] = json!("reviewer");
    ok(&t, "thread.delegate", home);
}

#[test]
fn work_in_another_repository_resumes_only_if_that_repository_still_allows_it() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, false);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    assert_eq!(thread(&t, &child)["thread"]["work_state"], "idle");
    deny_in(&t, &api, "agent-action:delegate.implementer");
    assert!(!t.resume_one(&child).unwrap());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(blocked[0]["reason"], "the rules no longer allow this work");
}

#[test]
fn a_role_the_two_repositories_define_differently_is_refused() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    // In `api`, "developer" names another role than in the project folder.
    std::fs::create_dir_all(api.join(".tamma")).unwrap();
    std::fs::write(
        api.join(".tamma/local.toml"),
        "[config.aliases]\ndeveloper = \"reviewer\"\n",
    )
    .unwrap();
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "THREAD.SCOPE_MISMATCH"
    );
    ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
}

/// `api` and also `web`, a second repository the project recorded.
fn project_with_api_and_web(
    fx: &Fx,
    t: &tamma_threads::Threads,
) -> (String, String, PathBuf, PathBuf) {
    let (project, parent, api) = project_with_api(fx, t);
    let web = fx.repo.join("web");
    committed_repo(&web, "web.rs");
    ok(
        t,
        "project.repos.add",
        json!({"project_id": project, "path": web}),
    );
    (project, parent, api, web)
}

fn governance_file(repo: &Path, text: &str) {
    std::fs::create_dir_all(repo.join(".tamma")).unwrap();
    std::fs::write(repo.join(".tamma/governance.toml"), text).unwrap();
}

#[test]
fn a_child_of_one_repository_working_in_another_is_under_the_rules_of_both() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api, web) = project_with_api_and_web(&fx, &t);
    let child = child_in_api(&t, &parent, &api, true);
    // `api` (where its parent works) denies reviewers; `web` says nothing.
    deny_in(&t, &api, "agent-action:delegate.reviewer");
    let to_web = json!({"parent_thread_id": child, "role": "reviewer", "task": "Check web", "repo_path": web});
    assert_eq!(
        err_code(&t, "thread.delegate", to_web.clone()),
        "GOVERNANCE.DENIED"
    );
    // Allowed again in `api`, a denial in `web` refuses it too.
    deny_in(&t, &api, "agent-action:delegate.nobody");
    deny_in(&t, &web, "agent-action:delegate.reviewer");
    assert_eq!(
        err_code(&t, "thread.delegate", to_web.clone()),
        "GOVERNANCE.DENIED"
    );
    deny_in(&t, &web, "agent-action:delegate.nobody");
    let d = ok(&t, "thread.delegate", to_web);
    // The grandchild carries both repositories' rules, the parent's first.
    let id = d["thread"]["thread_id"].as_str().unwrap();
    deny_in(&t, &api, "effect:model.turn.run");
    assert!(!t.resume_one(id).unwrap());
}

#[test]
fn a_repository_caps_the_autonomy_of_work_in_it() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let parent_level = thread(&t, &parent)["thread"]["autonomy_level"]
        .as_u64()
        .unwrap();
    assert!(parent_level > 50, "{parent_level}");
    // `api`'s own level sits within its bounds (else its config is refused as a whole).
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "config.autonomy", "value": 50}),
    );
    governance_file(&api, "max_autonomy = 50\n");
    // Taking its parent's level, the child gets the repository's maximum.
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    assert_eq!(d["thread"]["autonomy_level"], 50, "{d}");
    // Asking for more than that maximum is refused.
    let mut more = delegate(&parent, &api);
    more["autonomy"] = json!(parent_level);
    assert_eq!(
        err_code(&t, "thread.delegate", more),
        "THREAD.AUTONOMY_FLOOR"
    );
    // The project folder's own work keeps its parent's level.
    let home = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    assert_eq!(home["thread"]["autonomy_level"], parent_level);
}

#[test]
fn a_repository_floor_above_the_childs_level_is_refused() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let parent_level = thread(&t, &parent)["thread"]["autonomy_level"]
        .as_u64()
        .unwrap();
    assert!(parent_level < 95, "{parent_level}");
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "config.autonomy", "value": 95}),
    );
    governance_file(&api, "min_autonomy = 95\n");
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "THREAD.AUTONOMY_FLOOR"
    );
    ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
}

#[test]
fn a_repository_that_asks_a_person_keeps_the_question() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    governance_file(
        &api,
        "always_escalate = [\"agent-action:delegate.implementer\"]\n",
    );
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "GOVERNANCE.CONFIRMATION_REQUIRED"
    );
    let mut confirmed = delegate(&parent, &api);
    confirmed["confirmed"] = json!(true);
    let d = ok(&t, "thread.delegate", confirmed);
    assert_eq!(d["admission"]["decision"], "human", "{d}");
    ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
}

#[test]
fn a_grandchild_resumes_only_while_its_repositorys_rules_allow_it() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, true);
    let d = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id": child, "role": "reviewer", "task": "Check it"}),
    );
    let grandchild = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(&t, "thread.drive", json!({"thread_id": grandchild}));
    deny_in(&t, &api, "agent-action:delegate.reviewer");
    assert!(!t.resume_one(&grandchild).unwrap());
}

#[test]
fn a_panel_under_a_repository_has_the_narrowest_size_of_all_rules() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, true);
    let refused = |members: u8| {
        let p = json!({"parent_thread_id": child, "role": "reviewer", "subject": "Check it", "members": members});
        t.call("thread.panel", "test", p).unwrap_err().to_string()
    };
    governance_file(&api, "[panel]\nmin_members = 3\n");
    assert!(
        refused(2).contains("a review panel has 3-3 members"),
        "another refusal"
    );
    governance_file(&api, "[panel]\nmax_members = 2\n");
    assert!(
        refused(3).contains("a review panel has 2-2 members"),
        "another refusal"
    );
}

#[test]
fn a_role_the_repository_defines_differently_under_the_same_name_is_refused() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    // Same id, another definition: a different turn budget.
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "roles.implementer.max_turns", "value": 3}),
    );
    assert_eq!(
        err_code(&t, "thread.delegate", delegate(&parent, &api)),
        "THREAD.SCOPE_MISMATCH"
    );
    ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
}

#[test]
fn work_in_a_repository_whose_folder_is_gone_does_not_resume() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, false);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    std::fs::remove_dir_all(&api).unwrap();
    // Its rules cannot be read from a folder that is not there: never the defaults instead.
    assert!(!t.resume_one(&child).unwrap());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(
        blocked[0]["reason"],
        "the repository it works in changed and needs a look first"
    );
}

#[cfg(unix)]
#[test]
fn work_in_a_repository_swapped_for_a_link_does_not_resume() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, false);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    // The link leads to a repository outside the project folder, with no rules of its own.
    let outside = fx.base.join("outside");
    committed_repo(&outside, "other.rs");
    std::fs::remove_dir_all(&api).unwrap();
    std::os::unix::fs::symlink(&outside, &api).unwrap();
    assert!(!t.resume_one(&child).unwrap());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(
        blocked[0]["reason"],
        "the repository it works in changed and needs a look first"
    );
}

#[test]
fn work_whose_role_a_repository_now_defines_differently_stops() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let parked = child_in_api(&t, &parent, &api, false);
    let queued = child_in_api(&t, &parent, &api, false);
    for child in [&parked, &queued] {
        ok(&t, "thread.drive", json!({"thread_id": child}));
    }
    // After admission, `api` gives the role another definition (a turn budget the project's
    // definition does not have).
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "roles.implementer.max_turns", "value": 50}),
    );
    assert!(!t.resume_one(&parked).unwrap());
    let blocked = fx.events_of("THREAD.RESUME.BLOCKED");
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(
        blocked[0]["reason"],
        "the project and the repository it works in define its role differently"
    );
    // A person's next message does not run it either.
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": queued, "text": "One more"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": queued}));
    let row = thread(&t, &queued)["thread"].clone();
    assert_eq!(row["work_state"], "failed", "{row}");
    assert!(
        row["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("define its role differently")),
        "{row}"
    );
}

/// Work in `api` that ran one turn, then `change` happens (given the project id, `api` and the
/// child's id), then a person's next message.
fn next_message_after(
    change: impl FnOnce(&Fx, &tamma_threads::Threads, &str, &Path, &str),
) -> Value {
    let fx = Fx::new();
    let t = threads(&fx);
    let (project, parent, api) = project_with_api(&fx, &t);
    let child = child_in_api(&t, &parent, &api, false);
    ok(&t, "thread.drive", json!({"thread_id": child}));
    change(&fx, &t, &project, &api, &child);
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": child, "text": "One more"}),
    );
    // The drive itself succeeds: the thread stops, it does not hang with its message queued.
    ok(&t, "thread.drive", json!({"thread_id": child}));
    thread(&t, &child)
}

fn stopped_because(got: &Value, why: &str) {
    let row = &got["thread"];
    assert_eq!(row["work_state"], "failed", "{got}");
    assert_eq!(row["last_error_code"], "THREAD.RESUME_BLOCKED", "{got}");
    assert_eq!(
        row["last_error"],
        format!("the repository it works in changed and needs a look first: {why}"),
        "{got}"
    );
    let messages = got["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .all(|m| m["state"] != "queued" && m["state"] != "active"),
        "{got}"
    );
}

/// A message an agent left for `thread`'s next turn (`pending`, as a steer to an idle thread
/// would be once its turn ended): its id.
fn agent_message_waiting(fx: &Fx, thread: &str) -> String {
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    let id = format!("agent-note-{thread}");
    db.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation,
            created_at, sender_kind)
         SELECT ?1, ?2, COALESCE(MAX(ordinal), 0) + 1, 'steer', 'look at the API too', 'pending',
            (SELECT generation FROM threads WHERE thread_id = ?2), '2026-12-20T00:00:00Z', 'agent'
         FROM thread_messages WHERE thread_id = ?2",
        [&id, thread],
    )
    .unwrap();
    id
}

#[test]
fn work_in_a_repository_taken_off_the_list_stops_at_its_next_message() {
    let waiting = std::cell::RefCell::new(None);
    let got = next_message_after(|fx, t, project, _, child| {
        ok(
            t,
            "project.repos.remove",
            json!({"project_id": project, "name": "api"}),
        );
        *waiting.borrow_mut() = Some(agent_message_waiting(fx, child));
    });
    stopped_because(&got, "the repository is no longer in the project's list");
    // What an agent left for its next turn stays waiting: a person who runs it again has it.
    let waiting = waiting.into_inner().unwrap();
    let left = got["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["message_id"] == waiting)
        .unwrap_or_else(|| panic!("{got}"));
    assert_eq!(left["state"], "pending", "{got}");
}

#[test]
fn work_whose_project_folder_is_gone_stops_at_its_next_message() {
    let got = next_message_after(|fx, _, _, _, _| {
        std::fs::rename(&fx.repo, fx.base.join("moved-away")).unwrap();
    });
    stopped_because(&got, "the project folder is not there");
}

#[test]
fn work_whose_project_is_gone_stops_at_its_next_message() {
    let got = next_message_after(|_, t, project, _, _| {
        ok(t, "project.remove", json!({"project_id": project}));
    });
    stopped_because(&got, "the project is no longer there");
}

#[test]
fn work_under_no_other_repository_stops_when_the_project_folder_is_gone() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, _) = project_with_api(&fx, &t);
    std::fs::rename(&fx.repo, fx.base.join("moved-away")).unwrap();
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": parent, "text": "Ship it"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": parent}));
    stopped_because(&thread(&t, &parent), "the project folder is not there");
}

#[test]
fn work_in_a_repository_whose_folder_is_gone_stops_at_its_next_message() {
    let got = next_message_after(|_, _, _, api, _| std::fs::remove_dir_all(api).unwrap());
    stopped_because(
        &got,
        "the repository's folder is no longer a checkout inside the project",
    );
}

#[cfg(unix)]
#[test]
fn work_in_a_repository_swapped_for_a_link_stops_at_its_next_message() {
    let got = next_message_after(|fx, _, _, api, _| {
        let outside = fx.base.join("outside");
        committed_repo(&outside, "other.rs");
        std::fs::remove_dir_all(api).unwrap();
        std::os::unix::fs::symlink(&outside, api).unwrap();
    });
    stopped_because(
        &got,
        "the repository's folder is no longer a checkout inside the project",
    );
}

#[test]
fn a_flow_reading_setup_from_the_project_folder_refuses_a_child_in_another_repository() {
    let fx = Fx::new();
    let mut cfg = fx.config();
    let mut flow: Value = serde_json::from_str(include_str!(
        "../../tamma-workflows/tests/fixtures/sample-flows/sample.worktrees.make/1.0.0.json"
    ))
    .unwrap();
    assert_eq!(flow["stages"][2]["params"]["setup_from"], "project_folder");
    flow["stages"][0]["params"]["child_repos"] = json!("project");
    cfg.worktree_flow = Some(
        tamma_workflows::worktree_flow::Plan::from_definition(
            "sample.worktrees.make",
            &flow.to_string(),
        )
        .unwrap(),
    );
    let t = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let (_, parent, api) = project_with_api(&fx, &t);
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    assert_eq!(d["thread"]["workspace_state"], "failed", "{d}");
    let child = d["thread"]["thread_id"].as_str().unwrap();
    assert!(
        thread(&t, child)
            .to_string()
            .contains("a flow for such work says setup_from: repository"),
        "{d}"
    );
    // A child in the parent's own repository is checked out as before.
    let home = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    assert_eq!(home["thread"]["workspace_state"], "ready", "{home}");
}

#[test]
fn a_repository_cap_below_the_floor_is_named_in_the_refusal() {
    let fx = Fx::new();
    let t = threads(&fx);
    let (_, parent, api) = project_with_api(&fx, &t);
    let parent_level = thread(&t, &parent)["thread"]["autonomy_level"]
        .as_u64()
        .unwrap();
    assert!(parent_level > 50, "{parent_level}");
    // The project folder's floor is 51; `api` allows at most 50.
    governance_file(&fx.repo, "min_autonomy = 51\n");
    ok(
        &t,
        "config.set_local",
        json!({"repo_path": api, "path": "config.autonomy", "value": 50}),
    );
    governance_file(&api, "max_autonomy = 50\n");
    let refused = t
        .call("thread.delegate", "test", delegate(&parent, &api))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("at most 50"), "another refusal");
    assert!(refused.contains("51"), "the floor is not named");
}
