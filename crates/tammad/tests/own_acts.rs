//! Tamma's own acts reach the event store: a program the daemon starts outside any agent turn
//! (here, its own git runs when a project is added) is an `ACT.PROCESS.STARTED` event, with the
//! action id and level from the shipped matrix and none of the program's arguments.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::json;
use tamma_core::Seq;
use tamma_store::{EventQuery, Store, StoreConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemons_own_git_runs_are_act_events_in_the_store() {
    let home = Home::new();
    let tmp = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("project");
    std::fs::create_dir_all(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(init.success());

    let mut config = home.config();
    config.record_own_acts = true;
    let daemon = tammad::start(config).await.unwrap();
    let mut desktop = client(&daemon).await;
    let added = desktop
        .call("project.add", json!({"path": repo}))
        .await
        .unwrap();
    assert_eq!(added["git"], true);
    drop(desktop);
    daemon.shutdown().await;

    let store = Store::open(&home.root, StoreConfig::default()).unwrap();
    let mut after = Seq::ZERO;
    let mut acts = Vec::new();
    loop {
        let page = store.read_page(&EventQuery::after(after)).unwrap();
        let Some(last) = page.events.last() else {
            break;
        };
        after = last.seq;
        acts.extend(
            page.events
                .into_iter()
                .filter(|e| e.event_type.as_str() == "ACT.PROCESS.STARTED"),
        );
    }
    let git: Vec<_> = acts
        .iter()
        .filter(|e| e.payload["program"] == "git")
        .collect();
    assert!(!git.is_empty(), "no git run was recorded: {acts:?}");
    for e in &git {
        let p = &e.payload;
        let full = tamma_core::act_events::full(
            e.event_type.as_str(),
            p,
            e.tags.iter().map(|t| (t.key.as_str(), t.value.as_str())),
        );
        assert_eq!(full["decidedBy"], "tamma", "{p}");
        assert!(p["actionId"].as_str().is_some_and(|a| !a.is_empty()), "{p}");
        assert!(tamma_core::act_events::missing_fields(&full).is_empty(), "{p}");
        assert!(tamma_core::act_events::content_keys(p).is_empty(), "{p}");
        assert!(
            !p.to_string().contains("project"),
            "no path past its redaction: {p}"
        );
    }
    assert!(
        git.iter()
            .any(|e| e.payload["actionId"] == "git.read" && e.payload["level"] == 1),
        "a read is `git.read` at its matrix level: {git:?}"
    );
}
