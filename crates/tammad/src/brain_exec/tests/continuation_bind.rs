//! A chat row's continuation through [`ChatPlanner`]: the run it starts replaces the run the
//! row was bound to, and only that one (#1099).

use super::*;
use serde_json::json;
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{ErrorCode, Role};
use tamma_brain_client::{BrainService, ConfigureParams, RegisterParams};
use tamma_workflows::service::CloudPlanner;

/// The playbook a `tamma-ai.issue-to-pr` row runs.
const PLAYBOOK: &str = "issue-to-pr";

struct World {
    _dir: tempfile::TempDir,
    wf: Arc<Workflows>,
    mock: MockBrain,
    planner: Arc<ChatPlanner>,
}

impl World {
    /// The run the row is bound to now.
    fn bound(&self, id: &str) -> Option<String> {
        self.wf.workflow_row(id).unwrap().outputs["cloud_binding"]["run_id"]
            .as_str()
            .map(str::to_owned)
    }

    /// The runs the mock started, in order.
    fn started(&self) -> Vec<String> {
        self.mock
            .responses()
            .iter()
            .filter(|(p, _)| p.ends_with("/workflows/start"))
            .filter_map(|(_, b)| b["run_id"].as_str().map(str::to_owned))
            .collect()
    }
}

/// Workflows whose cloud runs go through a real [`ChatPlanner`] and [`BrainService`] to the
/// loopback mock Brain. `tamma-ai.issue-to-pr` runs one stage, one planner turn, and does not
/// deliver changes. With no repo path and no hub that turn has no workspace, so a run that
/// reaches it fails with `TAMMA_AI.NO_WORKSPACE` after its step's receipt is sent.
async fn world() -> World {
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
    mock.set_playbook(
        PLAYBOOK,
        vec![("plan", Role::Planner, vec![])],
        "SENTINEL-continuation-1099",
    );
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
    let planner = Arc::new(ChatPlanner {
        service: svc,
        workflows: Arc::downgrade(&wf),
        hub: None,
        runtime: tokio::runtime::Handle::current(),
        agent_pids: pids,
        shutdown: tokio_util::sync::CancellationToken::new(),
    });
    World {
        _dir: dir,
        wf,
        mock,
        planner,
    }
}

/// The engine restarts an unfinished cloud run: it puts the next continuation on the row (its
/// binding still names run A) and starts again. The new run B replaces A on the row, so the
/// row ends bound to B, after exactly two starts. Without naming A as the run it replaces, the
/// bind refuses and the restart fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_continuation_rebinds_its_row_to_the_run_it_started() {
    let w = world().await;
    let started =
        w.wf.workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "billing",
               "brief": "Add a greeting", "dry_run": true, "wait": false}),
            "desktop",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();

    // Run A: the row's first start binds it.
    let row = w.wf.workflow_row(&id).unwrap();
    let p = w.planner.clone();
    let a = tokio::task::spawn_blocking(move || p.start_run(&row, PLAYBOOK))
        .await
        .unwrap()
        .unwrap()
        .run_id;
    assert_eq!(w.bound(&id).as_deref(), Some(a.as_str()));

    // A ended unfinished: the engine's next continuation, on the row still bound to A.
    let mut latest = w.wf.workflow_row(&id).unwrap();
    latest.outputs.insert(
        "cloud_binding".into(),
        json!({"run_id": a, "playbook": PLAYBOOK, "continuations": 1}),
    );
    let p = w.planner.clone();
    let b = match tokio::task::spawn_blocking(move || p.start_run(&latest, PLAYBOOK))
        .await
        .unwrap()
    {
        Ok(started) => started.run_id,
        Err(e) => panic!("the continuation did not start: {:?}", e.code),
    };
    assert_ne!(b, a, "the continuation replayed run A");
    assert_eq!(
        w.bound(&id).as_deref(),
        Some(b.as_str()),
        "the row is not bound to B"
    );
    assert_eq!(w.started(), [a, b], "expected exactly two starts");
}

/// The whole loop: a `tamma-ai.issue-to-pr` row drives run A, the cell no longer has A at
/// its first step (`404 unknown_instance`, so A is `expired` here), and the engine's own
/// continuation starts run B through the planner. B replaces A on the row: the row ends bound
/// to B, after exactly two starts. B's one planner turn has no workspace here, so the work
/// itself fails with `TAMMA_AI.NO_WORKSPACE`; the rebind is what this test is about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_restarts_an_expired_chat_run_and_binds_the_row_to_the_new_one() {
    let w = world().await;
    w.wf.set_cloud_planner(w.planner.clone());
    // Run A's first step reaches a cell that no longer has it.
    w.mock
        .inject("/v1/workflows/next-step", 404, ErrorCode::UnknownInstance);
    let started =
        w.wf.workflow_start(
            json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "billing",
               "brief": "Add a greeting", "wait": false}),
            "desktop",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf = w.wf.clone();
    let drive_id = id.clone();
    let drive = tokio::task::spawn_blocking(move || wf.drive(&drive_id));
    let driven = tokio::time::timeout(std::time::Duration::from_secs(120), drive)
        .await
        .expect("the drive did not end")
        .unwrap();
    // B's planner turn has no workspace: the drive ends with the row failed, not an error.
    match driven {
        Ok(status) => assert_eq!(status, "failed", "the work did not end failed"),
        Err(e) => panic!("the drive failed: {:?}", e.code),
    }
    let row = w.wf.workflow_row(&id).unwrap();
    assert_eq!(
        row.escalation.as_ref().and_then(|e| e["code"].as_str()),
        Some("TAMMA_AI.NO_WORKSPACE"),
        "the row did not fail for want of a workspace"
    );
    let started = w.started();
    assert_eq!(started.len(), 2, "expected exactly two starts");
    assert_ne!(started[0], started[1], "the continuation replayed run A");
    assert_eq!(
        w.bound(&id).as_deref(),
        Some(started[1].as_str()),
        "the row is not bound to the run the continuation started"
    );
}
