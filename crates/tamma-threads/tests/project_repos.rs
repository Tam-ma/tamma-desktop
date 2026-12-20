//! A project's recorded repositories: what the discovery flow found, what the person added or
//! took out, and what went missing. Paths stay local; events carry names and counts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::path::{Path, PathBuf};

use common::{err_code, git, ok, Fx};
use serde_json::{json, Value};
use tamma_threads::project_repos::EVENT;
use tamma_workflows::shared_flows::{FlowStamp, OnGone, RepoRegistry};

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
}

fn stamp() -> FlowStamp {
    FlowStamp {
        flow: "project.repos.discover".into(),
        flow_version: 1,
        workflow_id: "wf-1".into(),
        trigger: "project-added".into(),
    }
}

/// What a search with the discovery flow's defaults finds under `root`.
fn search(root: &Path) -> Vec<tamma_git::repos::FoundRepo> {
    let params = tamma_git::repos::FindParams {
        roots: vec![".".into()],
        max_depth: 3,
        skip: vec![".*".into(), "node_modules".into()],
        max_entries: 20_000,
        deadline_ms: 10_000,
    };
    tamma_git::repos::find(&tamma_git::Git::system().unwrap(), root, &params)
        .unwrap()
        .repos
}

/// A plain project folder holding `web` and `services/api`, added as a project.
fn shop(fx: &Fx) -> (tamma_threads::Threads, String, PathBuf) {
    let root = fx.base.join("shop");
    repo(&root.join("web"));
    repo(&root.join("services/api"));
    let t = fx.threads();
    let added = ok(&t, "project.add", json!({"path": root}));
    (t, added["project_id"].as_str().unwrap().to_owned(), root)
}

fn names(t: &tamma_threads::Threads, id: &str) -> Vec<(String, String)> {
    ok(t, "project.repos.list", json!({"project_id": id}))["repos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["name"].as_str().unwrap().to_owned(),
                r["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pair(name: &str, state: &str) -> (String, String) {
    (name.to_owned(), state.to_owned())
}

#[test]
fn found_repositories_are_recorded_once_with_names_and_facts() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!((summary.added, summary.active), (2, 2));
    assert_eq!(summary.names, ["api", "web"]);
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "active")]
    );
    let listed = ok(&t, "project.repos.list", json!({"project_id": id}));
    let web = &listed["repos"][1];
    assert_eq!(web["default_branch"], "main");
    assert_eq!(web["source"], "found");
    assert!(web["path"].as_str().unwrap().ends_with("web"));

    // The same search again changes nothing.
    let again = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!((again.added, again.changed, again.missing), (0, 0, 0));

    let events = fx.events_of(EVENT);
    let last = events.last().unwrap();
    assert_eq!(last["flow"], "project.repos.discover");
    assert_eq!(last["flowVersion"], 1);
    assert_eq!(last["names"], json!(["api", "web"]));
    let base = fx.base.to_string_lossy().into_owned();
    for e in &events {
        assert!(!e.to_string().contains(&base), "a path leaked: {e}");
    }
}

#[test]
fn a_repository_the_person_took_out_stays_out() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    ok(
        &t,
        "project.repos.remove",
        json!({"project_id": id, "name": "web"}),
    );
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.excluded, 1);
    assert_eq!(summary.names, ["api"]);
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "excluded")]
    );
    // Adding it again by hand brings it back.
    ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": root.join("web")}),
    );
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "active")]
    );
    assert_eq!(
        err_code(
            &t,
            "project.repos.remove",
            json!({"project_id": id, "name": "nope"})
        ),
        "none"
    );
}

#[test]
fn a_repository_gone_from_disk_is_marked_missing_or_dropped_as_the_flow_says() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    std::fs::remove_dir_all(root.join("web/.git")).unwrap();
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.missing, 1);
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "missing")]
    );
    // Found again: back in use.
    repo(&root.join("web"));
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.changed, 1);
    std::fs::remove_dir_all(root.join("web/.git")).unwrap();
    let summary = t
        .record_found(&id, &search(&root), OnGone::Forget, &stamp())
        .unwrap();
    assert_eq!(summary.forgotten, 1);
    assert_eq!(names(&t, &id), [pair("api", "active")]);
}

#[test]
fn a_repository_the_search_did_not_reach_is_kept() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    let deep = root.join("a/b/c/d/deep");
    repo(&deep);
    ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": deep}),
    );
    let summary = t
        .record_found(&id, &search(&root), OnGone::Forget, &stamp())
        .unwrap();
    assert_eq!(summary.forgotten, 0);
    assert_eq!(summary.names, ["api", "deep", "web"]);
}

#[test]
fn only_repository_top_folders_inside_the_project_can_be_added() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    let outside = fx.base.join("elsewhere");
    repo(&outside);
    assert_eq!(
        err_code(
            &t,
            "project.repos.add",
            json!({"project_id": id, "path": outside})
        ),
        "PROJECT.REPO_OUTSIDE"
    );
    let plain = root.join("docs");
    std::fs::create_dir_all(&plain).unwrap();
    assert_eq!(
        err_code(
            &t,
            "project.repos.add",
            json!({"project_id": id, "path": plain})
        ),
        "PROJECT.NOT_REPO_ROOT"
    );
    std::fs::create_dir_all(root.join("web/src")).unwrap();
    assert_eq!(
        err_code(
            &t,
            "project.repos.add",
            json!({"project_id": id, "path": root.join("web/src")})
        ),
        "PROJECT.NOT_REPO_ROOT"
    );
    let added = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": root.join("web")}),
    );
    assert_eq!(added["name"], "web");
    let e: Value = fx.events_of(EVENT).last().unwrap().clone();
    assert_eq!(e["by"], "person");
}

#[test]
fn removing_the_project_removes_its_repositories() {
    let fx = Fx::new();
    let (t, id, root) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    ok(&t, "project.remove", json!({"project_id": id}));
    assert!(t.project_repo_list(&id).unwrap().is_empty());
}
