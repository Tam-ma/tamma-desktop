use super::*;
use serde_json::json;
use tamma_workflows::shared_flows::{self, trigger, REPOS_DISCOVER};
use tokio::sync::broadcast::error::RecvError;

/// The made-up flow takes `project-added` only, and a start by any other trigger is refused: a
/// run of it means adding a project fired that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adding_a_project_fires_the_project_added_trigger() {
    // Not the default `.tmp…` name: a project is never added inside a hidden folder.
    let dir = tempfile::Builder::new().prefix("flow").tempdir().unwrap();
    let mut config = DaemonConfig::new(StateRoot::open(&dir.path().join("state")).unwrap());
    config.schedule_tick = None;
    config.workflow_ports_injected = true;
    let daemon = crate::start(config).await.unwrap();
    let workflows = daemon.state.workflows.as_ref().unwrap();
    let sample = json!({
        "id": REPOS_DISCOVER,
        "version": "1.0.0",
        "requires": {"engine": ">=1"},
        "title": "Sample",
        "description": "A made-up flow for a test.",
        "triggers": {trigger::PROJECT_ADDED: {}},
        "stages": [{
            "kind": "action",
            "stage_id": "find",
            "action": "repos.find",
            "params": {
                "roots": ["."],
                "max_depth": 1,
                "skip": [],
                "skip_case": "platform",
                "descend_into_repos": false,
                "max_entries": 10,
                "deadline_ms": 100
            }
        }],
    });
    let loaded = shared_flows::load(&[(REPOS_DISCOVER, &sample.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    workflows.set_shared_flows(loaded);

    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut client = crate::Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap();
    let mut updates = daemon.state.store.subscribe();
    let added = client
        .call("project.add", json!({"path": project}))
        .await
        .unwrap();
    let run = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let list = workflows.workflow_list(json!({})).unwrap();
            let rows = list["workflows"].as_array().unwrap();
            if let Some(run) = rows.iter().find(|w| w["definition_id"] == REPOS_DISCOVER) {
                break run.clone();
            }
            // Having missed some updates is as good as one: look again.
            if let Err(RecvError::Closed) = updates.recv().await {
                panic!("the store closed");
            }
        }
    })
    .await
    .expect("adding a project started no run");
    assert_eq!(run["project_id"], added["project_id"]);
    daemon.shutdown().await;
}
