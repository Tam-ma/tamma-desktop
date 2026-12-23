//! Engine 15 through the daemon's own Brain glue ([`ChatPlanner`] over [`BrainService`] and
//! the mock Brain): a Brain run's wait with an option the flow flags `orchestrator` is held for
//! the Orchestrator (hidden from `brain.run.pending`, no "waiting for you" note, the
//! Orchestrator woken), and the Orchestrator's answer goes out as `answered_by: auto` only for
//! a flagged option: an unflagged one is refused before anything is sent.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::ExactCall;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, CallStatus, ConfigureParams, ExactCallExecutor,
    RegisterParams, RetryPolicy, RunPendingParams, RunStartParams,
};
use tamma_workflows::service::{CloudPlanner, CloudWait};
use tamma_workflows::{Workflows, WorkflowsConfig};

struct OkExec;
impl ExactCallExecutor for OkExec {
    fn execute(&self, _ctx: &tamma_brain_client::StepContext<'_>, call: &ExactCall) -> CallOutcome {
        match call {
            ExactCall::ProviderTurn { .. } => CallOutcome {
                status: CallStatus::Succeeded,
                ..Default::default()
            },
            ExactCall::VerifyGate { .. } => CallOutcome {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..Default::default()
            },
            _ => CallOutcome::default(),
        }
    }
}

/// [`super::super::ChatPlanner`], starting the mock's `await-human.v1` (it waits at `plan`
/// with `approve` / `reject`) in place of the issue cycle.
struct Planner {
    inner: Arc<super::super::ChatPlanner>,
    started: Mutex<Option<String>>,
}

impl CloudPlanner for Planner {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        self.inner.enabled()
    }
    fn validate_request(&self, request: &str) -> tamma_workflows::Result<()> {
        self.inner.validate_request(request)
    }
    fn start(
        &self,
        _workflow: &tamma_workflows::engine::WorkflowRow,
        _playbook: &str,
    ) -> tamma_workflows::Result<String> {
        let params: RunStartParams = serde_json::from_value(json!({
            "workflow_id": "await-human.v1",
            "issue": {"title": "Plan wait", "summary": "An issue cycle's ask", "labels": [], "language": "rust"},
            "wait": false,
        }))
        .unwrap();
        let run = self
            .inner
            .runtime
            .block_on(self.inner.service.run_start(params))
            .map_err(super::super::workflow_error)?;
        let id = run["run_id"].as_str().unwrap().to_owned();
        *self.started.lock().unwrap() = Some(id.clone());
        Ok(id)
    }
    fn status(&self, run_id: &str) -> tamma_workflows::Result<String> {
        self.inner.status(run_id)
    }
    fn cancel(&self, run_id: &str) -> tamma_workflows::Result<()> {
        self.inner.cancel(run_id)
    }
    fn orchestrator_wait(&self, run_id: &str) -> tamma_workflows::Result<Option<CloudWait>> {
        self.inner.orchestrator_wait(run_id)
    }
    fn hold_wait(&self, run_id: &str, wait_id: &str, held: bool) -> bool {
        self.inner.hold_wait(run_id, wait_id, held)
    }
    fn answer_wait(
        &self,
        run_id: &str,
        wait_id: &str,
        choice: &str,
        note: Option<&str>,
    ) -> tamma_workflows::Result<()> {
        self.inner.answer_wait(run_id, wait_id, choice, note)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_brain_wait_with_a_flagged_option_asks_the_orchestrator_first() {
    let fixture = "h.e30.s";
    let mock = MockBrain::start(fixture, "MARKER-ORC-OPTIONS")
        .await
        .unwrap();
    mock.set_orchestrator_options(&["approve"]);
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 3,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg.event_poll = Duration::from_millis(20);
    let service = Arc::new(BrainService::open(cfg, Arc::new(OkExec)).unwrap());
    service
        .configure(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: Some(mock.url()),
            engine: None,
        })
        .unwrap();
    service.accept_workflow_consent().unwrap();
    service
        .set_session(serde_json::from_value(json!({"seat_jwt": fixture})).unwrap())
        .await
        .unwrap();
    service
        .register_device(RegisterParams {
            label: Some("test-host".into()),
        })
        .await
        .unwrap();

    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = events.clone();
    let wf = Arc::new(
        Workflows::open(
            WorkflowsConfig::new(
                dir.path().join("wf"),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            Arc::new(move |ev| {
                sink.lock().unwrap().push(serde_json::to_value(ev).unwrap());
                Ok(())
            }),
        )
        .unwrap(),
    );
    tamma_workflows::tutorial::testing::seed_finished(&dir.path().join("wf")).unwrap();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let woken = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let woken_sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        woken_sink.lock().unwrap().push((project, message));
    }));
    let planner = Arc::new(Planner {
        inner: Arc::new(super::super::ChatPlanner {
            workflows: Weak::new(),
            service: service.clone(),
            hub: None,
            runtime: tokio::runtime::Handle::current(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            shutdown: tokio_util::sync::CancellationToken::new(),
        }),
        started: Mutex::new(None),
    });
    wf.set_cloud_planner(planner.clone());

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git.cmd(&repo).args(["add", "README.md"]).run().unwrap();
    git.cmd(&repo)
        .args(["commit", "-q", "-m", "init"])
        .run()
        .unwrap();
    // A person's own run, not one the Orchestrator started.
    let (wf_bg, repo_bg) = (wf.clone(), repo.clone());
    let drive = tokio::task::spawn_blocking(move || {
        wf_bg.workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "repo_path": repo_bg,
                "project_id": "shop",
                "brief": "Move booking with a plan approval.",
                "test_command": ["true"],
            }),
            "local:test",
        )
    });

    let asks = |events: &[Value]| -> Vec<Value> {
        events
            .iter()
            .filter(|e| {
                e["event_type"] == "ORC.TRIGGER.RECEIVED" && e["payload"]["kind"] == "run.asks"
            })
            .cloned()
            .collect()
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        while woken.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the Orchestrator is woken for the flagged wait");
    let run_id = planner.started.lock().unwrap().clone().unwrap();
    assert_eq!(asks(&events.lock().unwrap()).len(), 1);
    assert_eq!(woken.lock().unwrap()[0].0, "shop");
    // Hidden from the person while held, and no "waiting for your answer" note.
    let pending = service
        .run_pending(RunPendingParams {
            run_id: Some(run_id.clone()),
        })
        .unwrap();
    assert_eq!(pending["count"], 0, "the held wait is on the person's list");
    assert!(events
        .lock()
        .unwrap()
        .iter()
        .all(|e| e["payload"]["kind"] != "tamma_ai.waiting"));
    let wait = planner.orchestrator_wait(&run_id).unwrap().unwrap();
    assert_eq!(wait.orchestrator_options(), ["approve"]);

    // The Brain client refuses an unflagged option from `auto` before anything is sent.
    let (p, w) = (planner.clone(), wait.clone());
    let refused =
        tokio::task::spawn_blocking(move || p.answer_wait(&w.run_id, &w.wait_id, "reject", None))
            .await
            .unwrap()
            .unwrap_err();
    assert!(
        refused
            .message
            .contains("only a person may give this answer"),
        "the unflagged answer was not refused as the person's"
    );
    let sent_auto = |mock: &MockBrain| {
        mock.request_bodies()
            .into_iter()
            .filter(|b| b["answered_by"] == "auto")
            .collect::<Vec<_>>()
    };
    assert!(sent_auto(&mock).is_empty());

    // The flagged option goes out as the Orchestrator's (`auto`) and the run carries on.
    let (p, w) = (planner.clone(), wait.clone());
    tokio::task::spawn_blocking(move || {
        p.answer_wait(
            &w.run_id,
            &w.wait_id,
            "approve",
            Some("The plan matches the request."),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let sent = sent_auto(&mock);
    assert_eq!(sent.len(), 1, "not exactly one answer was sent");
    assert_eq!(sent[0]["choice"], "approve");
    let _ = tokio::time::timeout(Duration::from_secs(15), drive)
        .await
        .expect("the run carries on once answered");
}
