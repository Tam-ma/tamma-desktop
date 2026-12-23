//! A chat row's continuation through [`ChatPlanner`]: the run it starts replaces the run the
//! row was bound to, and only that one (#1099).

use super::*;
use serde_json::json;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::{BrainService, ConfigureParams, RegisterParams};
use tamma_workflows::service::CloudPlanner;

const PLAYBOOK: &str = "simple.v1";

/// The engine restarts an unfinished cloud run: it puts the next continuation on the row (its
/// binding still names run A) and starts again. The new run B replaces A on the row, so the
/// row ends bound to B, after exactly two starts. Without naming A as the run it replaces, the
/// bind refuses and the restart fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_continuation_rebinds_its_row_to_the_run_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();
    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();

    let mock = MockBrain::start(super::triage_run::SEAT, "SENTINEL-continuation-1099")
        .await
        .unwrap();
    mock.set_start_delivers_changes(PLAYBOOK, Some(false));
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let idle = Arc::new(DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        pids.clone(),
    ));
    let svc = Arc::new(
        BrainService::open(super::triage_run::brain_config(dir.path(), None), idle).unwrap(),
    );
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(serde_json::from_value(json!({"seat_jwt": super::triage_run::SEAT})).unwrap())
        .await
        .unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();

    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "billing",
               "brief": "Add a greeting", "dry_run": true, "wait": false}),
            "desktop",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let planner = Arc::new(ChatPlanner {
        service: svc.clone(),
        workflows: Arc::downgrade(&wf),
        hub: None,
        runtime: tokio::runtime::Handle::current(),
        agent_pids: pids,
        shutdown: tokio_util::sync::CancellationToken::new(),
    });
    let bound = |wf: &Workflows| {
        wf.workflow_row(&id).unwrap().outputs["cloud_binding"]["run_id"]
            .as_str()
            .map(str::to_owned)
    };

    // Run A: the row's first start binds it.
    let row = wf.workflow_row(&id).unwrap();
    let p = planner.clone();
    let a = tokio::task::spawn_blocking(move || p.start_run(&row, PLAYBOOK))
        .await
        .unwrap()
        .unwrap()
        .run_id;
    assert_eq!(bound(&wf).as_deref(), Some(a.as_str()));

    // A ended unfinished: the engine's next continuation, on the row still bound to A.
    let mut latest = wf.workflow_row(&id).unwrap();
    latest.outputs.insert(
        "cloud_binding".into(),
        json!({"run_id": a, "playbook": PLAYBOOK, "continuations": 1}),
    );
    let p = planner.clone();
    let b = match tokio::task::spawn_blocking(move || p.start_run(&latest, PLAYBOOK))
        .await
        .unwrap()
    {
        Ok(started) => started.run_id,
        Err(e) => panic!("the continuation did not start: {:?}", e.code),
    };
    assert_ne!(b, a, "the continuation replayed run A");
    assert_eq!(
        bound(&wf).as_deref(),
        Some(b.as_str()),
        "the row is not bound to B"
    );
    let starts = mock
        .requests()
        .iter()
        .filter(|(p, _)| p.ends_with("/workflows/start"))
        .count();
    assert_eq!(starts, 2, "expected exactly two starts");
}
