//! A child thread's checkout comes from the shared flow `run.worktrees.prepare`. The flow says
//! which repositories a child may work in: its parent's, or another one the project recorded.
//! A recorded repository's folder is read from the project's list and checked again at use.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::path::{Path, PathBuf};

use common::{err_code, git, ok, Fx};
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

fn delegate(parent: &str, repo: &Path) -> Value {
    json!({"parent_thread_id": parent, "role": "developer", "task": "Fix the API", "repo_path": repo})
}

fn thread(t: &tamma_threads::Threads, id: &str) -> Value {
    ok(t, "thread.get", json!({"thread_id": id}))
}

#[test]
fn a_child_works_in_another_repository_the_project_recorded() {
    let fx = Fx::new();
    let t = fx.threads();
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
    assert_eq!(ready["flow"], "run.worktrees.prepare");
    assert_eq!(ready["flowVersion"], 1);
    assert_eq!(ready["reused"], false);
}

#[test]
fn a_child_in_its_parents_repository_is_checked_out_as_before() {
    let fx = Fx::new();
    let t = fx.threads();
    let (_, parent, _) = project_with_api(&fx, &t);
    let d = ok(&t, "thread.delegate", delegate(&parent, &fx.repo));
    let wt = PathBuf::from(d["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("README.md").exists());
}

#[test]
fn a_repository_the_project_did_not_record_is_refused() {
    let fx = Fx::new();
    let t = fx.threads();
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

/// Delegates with the checkout held back (a crash before it), runs `between`, then lets the
/// restart make it, and returns the child.
fn checkout_after(fx: &Fx, between: impl FnOnce(&tamma_threads::Threads, &str, &Path)) -> Value {
    let t = fx.threads();
    let (project, parent, api) = project_with_api(fx, &t);
    fx.faults.arm("checkout.before", 1);
    let d = ok(&t, "thread.delegate", delegate(&parent, &api));
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(thread(&t, &child)["thread"]["workspace_state"], "pending");
    between(&t, &project, &api);
    t.recover().unwrap();
    thread(&t, &child)
}

#[cfg(unix)]
#[test]
fn a_recorded_repository_swapped_for_a_link_to_outside_is_refused_at_use() {
    let fx = Fx::new();
    let outside = fx.base.join("outside");
    committed_repo(&outside, "secret.rs");
    let got = checkout_after(&fx, |_, _, api| {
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
    let got = checkout_after(&fx, |t, project, _| {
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
    let got = checkout_after(&fx, |_, _, _| {});
    assert_eq!(got["thread"]["workspace_state"], "ready", "{got}");
    let wt = PathBuf::from(got["thread"]["worktree_path"].as_str().unwrap());
    assert!(wt.join("api.rs").exists());
}
