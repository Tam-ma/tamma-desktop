//! A project's recorded repositories: what the discovery flow found, what the person added or
//! took out, and what went missing. Paths and names stay local; events carry counts and
//! repository identities, and only when something changed.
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
        flow_id: "project.repos.discover".into(),
        flow_version: Some("1.0.0".into()),
        workflow_id: "wf-1".into(),
        trigger: Some("project-added".into()),
    }
}

/// What a search with the discovery flow's defaults finds under `root`.
fn search(root: &Path) -> Vec<tamma_git::repos::FoundRepo> {
    let params = tamma_git::repos::FindParams {
        roots: vec![".".into()],
        max_depth: 3,
        skip: vec![".*".into(), "node_modules".into()],
        skip_case: tamma_git::repos::SkipCase::Platform,
        descend_into_repos: false,
        max_entries: 20_000,
        deadline_ms: 10_000,
    };
    tamma_git::repos::find(&tamma_git::Git::system().unwrap(), root, &params)
        .unwrap()
        .repos
}

/// A plain project folder holding `web` and `services/api`, added as a project. It sits in a
/// visible temporary folder (kept alive by the returned guard): tempfile's default `.tmp…`
/// name is a hidden folder, which a project without Git may not be in.
fn shop(fx: &Fx) -> (tamma_threads::Threads, String, PathBuf, tempfile::TempDir) {
    let visible = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let root = tamma_core::paths::canonicalize(visible.path())
        .unwrap()
        .join("shop");
    repo(&root.join("web"));
    repo(&root.join("services/api"));
    let t = fx.threads();
    let added = ok(&t, "project.add", json!({"path": root}));
    (
        t,
        added["project_id"].as_str().unwrap().to_owned(),
        root,
        visible,
    )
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
    let (t, id, root, _visible) = shop(&fx);
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!((summary.added, summary.active), (2, 2));
    assert_eq!(summary.repo_ids.len(), 2);
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "active")]
    );
    let listed = ok(&t, "project.repos.list", json!({"project_id": id}));
    let web = &listed["repos"][1];
    assert_eq!(web["default_branch"], "main");
    assert_eq!(web["source"], "found");
    assert!(web["path"].as_str().unwrap().ends_with("web"));

    let events = fx.events_of(EVENT);
    assert_eq!(events.len(), 1);
    // The same search again changes nothing, and records nothing.
    let again = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!((again.added, again.changed, again.missing), (0, 0, 0));
    assert_eq!(fx.events_of(EVENT).len(), 1);

    let e = &events[0];
    assert_eq!(e["flowId"], "project.repos.discover");
    assert_eq!(e["flowVersion"], "1.0.0");
    assert_eq!(e["projectId"], id.as_str());
    // The store keys a PROJECT event by `project_id`; without it the event is refused.
    assert_eq!(e["project_id"], id.as_str());
    assert_eq!(e["repoIds"], json!(summary.repo_ids));
    let text = e.to_string();
    for path in [&fx.base, &root] {
        let path = path.to_string_lossy().into_owned();
        assert!(!text.contains(&path), "a path leaked: {e}");
    }
    // Names come from folder names: they stay local too.
    assert!(e.get("names").is_none() && !text.contains("\"web\""), "{e}");
    // The store took every event the flow's record produced.
    assert!(fx.rejected().is_empty(), "{:?}", fx.rejected());
}

#[test]
fn a_repository_the_person_took_out_stays_out() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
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
    assert_eq!((summary.excluded, summary.active), (1, 1));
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
    let (t, id, root, _visible) = shop(&fx);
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
    let (t, id, root, _visible) = shop(&fx);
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
    assert_eq!((summary.forgotten, summary.active), (0, 3));
    assert_eq!(
        names(&t, &id),
        [
            pair("api", "active"),
            pair("deep", "active"),
            pair("web", "active")
        ]
    );
}

#[test]
fn only_repository_top_folders_inside_the_project_can_be_added() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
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
    let (t, id, root, _visible) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    ok(&t, "project.remove", json!({"project_id": id}));
    assert!(t.project_repo_list(&id).unwrap().is_empty());
}

#[test]
fn removing_and_adding_again_record_only_real_changes() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    let before = fx.events_of(EVENT).len();
    // Names compare without case.
    ok(
        &t,
        "project.repos.remove",
        json!({"project_id": id, "name": "WEB"}),
    );
    assert_eq!(fx.events_of(EVENT).len(), before + 1);
    ok(
        &t,
        "project.repos.remove",
        json!({"project_id": id, "name": "web"}),
    );
    assert_eq!(fx.events_of(EVENT).len(), before + 1);
    let web = root.join("web");
    ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": web}),
    );
    assert_eq!(fx.events_of(EVENT).len(), before + 2);
    ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": web}),
    );
    assert_eq!(fx.events_of(EVENT).len(), before + 2);
    for e in fx.events_of(EVENT) {
        assert!(e.get("names").is_none(), "{e}");
    }
}

/// `main` with a commit and a linked worktree of it at `linked`.
fn main_and_linked(main: &Path, linked: &Path) {
    repo(main);
    std::fs::write(main.join("f"), "x").unwrap();
    git(main, &["add", "f"]);
    git(
        main,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-qm",
            "x",
        ],
    );
    git(
        main,
        &["worktree", "add", "-q", linked.to_string_lossy().as_ref()],
    );
}

#[test]
fn one_repository_is_listed_once_at_its_main_checkout_when_recorded() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let main = root.join("tools");
    let linked = root.join("a-tools-copy");
    main_and_linked(&main, &linked);
    // A record that only reached the linked worktree lists it...
    let linked_only: Vec<_> = search(&root)
        .into_iter()
        .map(|mut f| {
            if f.rel == "tools" {
                f.path = tamma_core::paths::canonicalize(&linked).unwrap();
                f.rel = "a-tools-copy".into();
            }
            f
        })
        .collect();
    t.record_found(&id, &linked_only, OnGone::MarkMissing, &stamp())
        .unwrap();
    let listed = t.project_repo_list(&id).unwrap();
    let tools = listed
        .iter()
        .find(|r| r.path.ends_with("a-tools-copy"))
        .unwrap();
    let name = tools.name.clone();
    // ...and a record that finds the main checkout moves the same entry there.
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.changed, 1);
    let listed = t.project_repo_list(&id).unwrap();
    assert_eq!(listed.len(), 3);
    let tools = listed.iter().find(|r| r.name == name).unwrap();
    assert!(tools.path.ends_with("tools") && !tools.path.ends_with("copy"));
}

#[test]
fn adding_a_linked_worktree_of_a_listed_repository_adds_nothing_new() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let main = root.join("tools");
    let linked = root.join("tools-copy");
    main_and_linked(&main, &linked);
    let first = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": main}),
    );
    let again = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": linked}),
    );
    assert_eq!(again["name"], first["name"]);
    let listed = t.project_repo_list(&id).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].path.ends_with("tools"));
}

#[test]
fn adding_the_main_checkout_replaces_a_listed_linked_worktree() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let main = root.join("tools");
    let linked = root.join("tools-copy");
    main_and_linked(&main, &linked);
    let first = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": linked}),
    );
    let again = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": main}),
    );
    assert_eq!(again["name"], first["name"]);
    let listed = t.project_repo_list(&id).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].path.ends_with("tools"));
}

/// A repository whose main checkout is outside the project, with two linked worktrees inside
/// it, `copy-a` and `copy-b`.
fn two_linked_copies(fx: &Fx, root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let main = fx.base.join("elsewhere/tools");
    let (a, b) = (root.join("copy-a"), root.join("copy-b"));
    main_and_linked(&main, &a);
    git(
        &main,
        &["worktree", "add", "-q", b.to_string_lossy().as_ref()],
    );
    (main, a, b)
}

fn drop_worktree(main: &Path, linked: &Path) {
    git(
        main,
        &[
            "worktree",
            "remove",
            "--force",
            linked.to_string_lossy().as_ref(),
        ],
    );
}

#[test]
fn a_listed_checkout_that_is_gone_moves_to_a_live_linked_worktree_when_recorded() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let (main, a, _) = two_linked_copies(&fx, &root);
    // The search lists the repository once, at one of its copies; record it at `copy-a`.
    let only_a: Vec<_> = search(&root)
        .into_iter()
        .map(|mut f| {
            if f.rel.starts_with("copy") {
                f.path = tamma_core::paths::canonicalize(&a).unwrap();
                f.rel = "copy-a".into();
            }
            f
        })
        .collect();
    t.record_found(&id, &only_a, OnGone::MarkMissing, &stamp())
        .unwrap();
    let name = t
        .project_repo_list(&id)
        .unwrap()
        .into_iter()
        .find(|r| r.path.ends_with("copy-a"))
        .unwrap()
        .name;
    drop_worktree(&main, &a);
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.changed, 1);
    let listed = t.project_repo_list(&id).unwrap();
    assert_eq!(listed.len(), 3);
    let tools = listed.iter().find(|r| r.name == name).unwrap();
    assert!(tools.path.ends_with("copy-b"), "{}", tools.path);
    assert_eq!(tools.state, "active");
}

#[test]
fn adding_a_live_linked_worktree_moves_a_listed_checkout_that_is_gone() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let (main, a, b) = two_linked_copies(&fx, &root);
    let first = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": a}),
    );
    drop_worktree(&main, &a);
    let again = ok(
        &t,
        "project.repos.add",
        json!({"project_id": id, "path": b}),
    );
    assert_eq!(again["name"], first["name"]);
    let listed = t.project_repo_list(&id).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].path.ends_with("copy-b"), "{}", listed[0].path);
    assert_eq!(listed[0].state, "active");
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_outside_cannot_be_added() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    let outside = fx.base.join("outside-repo");
    repo(&outside);
    std::os::unix::fs::symlink(&outside, root.join("inside-link")).unwrap();
    assert_eq!(
        err_code(
            &t,
            "project.repos.add",
            json!({"project_id": id, "path": root.join("inside-link")})
        ),
        "PROJECT.REPO_OUTSIDE"
    );
}

#[cfg(unix)]
#[test]
fn a_repository_swapped_for_a_link_to_outside_is_missing() {
    let fx = Fx::new();
    let (t, id, root, _visible) = shop(&fx);
    t.record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    let outside = fx.base.join("outside-web");
    repo(&outside);
    std::fs::remove_dir_all(root.join("web")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("web")).unwrap();
    let summary = t
        .record_found(&id, &search(&root), OnGone::MarkMissing, &stamp())
        .unwrap();
    assert_eq!(summary.missing, 1);
    assert_eq!(
        names(&t, &id),
        [pair("api", "active"), pair("web", "missing")]
    );
}

#[test]
fn a_database_from_before_schema_7_opens_with_the_new_table_and_keeps_its_rows() {
    let fx = Fx::new();
    let id;
    {
        let (t, project, _, _visible) = shop(&fx);
        id = project;
        drop(t);
    }
    let path = fx.home.join("threads/threads.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "DROP TABLE project_repos;
         UPDATE meta SET value='6' WHERE key='schema_version';",
    )
    .unwrap();
    drop(db);
    let t = fx.threads();
    assert!(t.project_repo_list(&id).unwrap().is_empty());
    drop(t);
    let db = rusqlite::Connection::open(&path).unwrap();
    let kept: i64 = db
        .query_row("SELECT COUNT(*) FROM projects WHERE id = ?1", [&id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(kept, 1);
    let version: String = db
        .query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, tamma_threads::db::SCHEMA_VERSION.to_string());
}
