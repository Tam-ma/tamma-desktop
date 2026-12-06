//! The network worker must deliver the daemon's stage graph even after a rejected command.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use tamma_cli::tui::net::{self, NetCommand, NetConfig, NetEvent};

#[tokio::test]
async fn worker_delivers_the_daemons_stage_ids_and_states_after_an_unknown_workflow() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let mut client = common::client(&daemon).await;
    let run = client
        .call(
            "workflow.start",
            json!({"definition_id":"adl.issue-to-pr","dry_run":true}),
        )
        .await
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let status = client
        .call("workflow.status", json!({"workflow_id":id}))
        .await
        .unwrap();
    let expected: Vec<_> = status["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| {
            (
                stage["stage_id"].as_str().unwrap().to_owned(),
                stage["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(!expected.is_empty());
    let session = tamma_cli::session::try_attach_with_auth(
        &home.root,
        Some(tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().into(),
        }),
    )
    .await
    .unwrap();
    let (commands, requests) = tokio::sync::mpsc::channel(8);
    let (updates, mut events) = tokio::sync::mpsc::channel(64);
    let worker = tokio::spawn(net::run(
        home.root.clone(),
        Some(session),
        NetConfig::default(),
        requests,
        updates,
    ));
    commands
        .send(NetCommand::Stages("unknown".into()))
        .await
        .unwrap();
    commands
        .send(NetCommand::StopWorkflow("unknown".into()))
        .await
        .unwrap();
    commands.send(NetCommand::Stages(id.into())).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut saw_error = false;
        while let Some(event) = events.recv().await {
            match event {
                NetEvent::Notice { ok: false, text } => {
                    assert!(!text.is_empty());
                    saw_error = true;
                }
                NetEvent::Stages {
                    workflow_id,
                    stages,
                } => {
                    assert!(saw_error);
                    assert_eq!(workflow_id, id);
                    assert_eq!(stages, expected);
                    return;
                }
                NetEvent::Reconnecting { .. } => {
                    panic!("the rejected lookup disconnected the worker")
                }
                _ => {}
            }
        }
        panic!("worker stopped before delivering stages");
    })
    .await
    .unwrap();
    drop(commands);
    worker.await.unwrap();
    daemon.shutdown().await;
}
