//! Deterministic tests for open-card and shown-to-person guards:
//! 1. Once an action card is open for the person, raising the automation level (or restarting
//!    the daemon) never bypasses or auto-approves it; only the person's explicit answer settles it.
//! 2. Once a server-flow wait that the Orchestrator may also answer (e.g., requirements approval
//!    with an action key) has been shown to the person, raising the automation level or restarting
//!    never sends an automatic answer; only the person's answer is sent once, as theirs.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_workflows::ports::PortError;
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::requirements::{
    policy, ActiveRun, Advance, ReqDecision, ReqReceipt, ReqWait, RequirementsBackend, RunContext,
    WaitChoice,
};
use tamma_workflows::{WorkflowEvent, Workflows};

fn dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn head(repo: &std::path::Path) -> String {
    git(repo, &["rev-parse", "HEAD"])
}

fn pending(wf: &Workflows, run: &str) -> Vec<Value> {
    wf.task_inbox_local(json!({"workflow_id": run})).unwrap()["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn open_action_card_stays_with_person_after_level_raise_and_restart() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    std::fs::write(repo.join("guard.rs"), "pub fn g() {}\n").unwrap();
    git(&repo, &["add", "guard.rs"]);
    let before = head(&repo);

    // Open commit approval card at dial 25.
    dial(&wf, 25);
    let started = wf
        .git_commit_push_start(
            json!({
                "project_id": "proj",
                "repo_path": repo,
                "trigger": "agent-commit",
                "source": "agent-tool",
                "message": "Guard test commit",
                "push": false,
                "wait": true,
            }),
            "agent:thread-1",
        )
        .unwrap();
    let run_id = started["workflow_id"].as_str().unwrap().to_owned();
    let tasks = pending(&wf, &run_id);
    assert_eq!(tasks.len(), 1, "commit card must open at dial 25");

    // Raise automation level to 100 while the card is open and re-drive.
    dial(&wf, 100);
    let _ = wf.drive(&run_id).unwrap();
    assert_eq!(
        head(&repo),
        before,
        "raising automation level while a card is open must never commit"
    );
    assert_eq!(
        pending(&wf, &run_id).len(),
        1,
        "open card must remain pending after dial raise"
    );

    // Reopen Workflows (simulated restart) and re-drive at dial 100.
    drop(wf);
    let wf = h.open();
    let _ = wf.drive(&run_id).unwrap();
    assert_eq!(
        head(&repo),
        before,
        "restarting at dial 100 while a card is open must never commit"
    );
    let tasks_after = pending(&wf, &run_id);
    assert_eq!(tasks_after.len(), 1);

    // Person's explicit refusal settles the run as declined with zero commits.
    wf.task_respond(
        json!({
            "task_id": tasks_after[0]["task_id"],
            "expected_revision": tasks_after[0]["revision"],
            "command_id": "cmd-reject-open-card",
            "response": "reject",
        }),
        "local:user",
    )
    .unwrap();
    assert_eq!(head(&repo), before);
    assert_eq!(
        wf.git_commit_push_status(json!({"workflow_id": run_id}))
            .unwrap()["outcome"],
        "declined"
    );
}

#[derive(Debug, Default)]
struct ScriptedModel;

impl RequirementsModel for ScriptedModel {
    fn turn(&self, turn: &RequirementsTurn) -> std::result::Result<String, PortError> {
        let val = match turn.stage.as_str() {
            "write" => json!({
                "issueId": "local",
                "criteria": [{
                    "id": "AC-1",
                    "form": "checklist",
                    "statement": "The feature works.",
                    "asks": ["ASK-1"],
                }],
                "summary": "Short summary.",
                "outOfScope": [],
                "assumptions": [],
            }),
            _ => {
                json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []})
            }
        };
        Ok(val.to_string())
    }
}

#[derive(Debug)]
struct RecordingReqBackend {
    remote_run_id: String,
    wait: ReqWait,
    respond_calls: Mutex<Vec<(String, String, Option<String>)>>,
}

impl RecordingReqBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            remote_run_id: "remote-req-1".into(),
            wait: ReqWait {
                wait_id: "w-approve-1".into(),
                stage_id: "approve".into(),
                kind: "plan_decision".into(),
                question: "Approve these requirements?".into(),
                options: vec![
                    WaitChoice {
                        id: policy::CHOICE_APPROVE.into(),
                        label: "Approve".into(),
                        orchestrator: true,
                        action_key: Some(policy::APPROVE_ACTION_KEY.into()),
                    },
                    WaitChoice {
                        id: policy::CHOICE_CHANGE.into(),
                        label: "Request changes".into(),
                        orchestrator: true,
                        action_key: None,
                    },
                ],
                questions: Vec::new(),
                assumed: false,
                assumption_reason: None,
                action_key: Some(policy::APPROVE_ACTION_KEY.into()),
                reason_code: None,
                expires_at_ms: None,
            },
            respond_calls: Mutex::new(Vec::new()),
        })
    }
}

impl RequirementsBackend for RecordingReqBackend {
    fn workflow_id(&self) -> &'static str {
        "desktop-requirements"
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn available(&self) -> bool {
        true
    }

    fn start(
        &self,
        _run_id: &str,
        _ctx: &RunContext,
        _max_rounds: u32,
        _now_ms: i64,
    ) -> tamma_workflows::Result<Advance> {
        Ok(Advance {
            token: "tok-1".into(),
            decision: ReqDecision::Await(self.wait.clone()),
            remote_run_id: Some(self.remote_run_id.clone()),
        })
    }

    fn next_step(
        &self,
        token: &str,
        _step_seq: u32,
        _stage_id: &str,
        _receipt: &ReqReceipt,
        _now_ms: i64,
    ) -> tamma_workflows::Result<Advance> {
        Ok(Advance {
            token: token.to_owned(),
            decision: ReqDecision::Await(self.wait.clone()),
            remote_run_id: Some(self.remote_run_id.clone()),
        })
    }

    fn respond(
        &self,
        _run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<&str>,
        _now_ms: i64,
    ) -> tamma_workflows::Result<Advance> {
        self.respond_calls.lock().unwrap().push((
            wait_id.to_owned(),
            choice.to_owned(),
            answered_by.map(str::to_owned),
        ));
        Ok(Advance {
            token: token.to_owned(),
            decision: ReqDecision::Complete {
                document: None,
                assumed: false,
                next_workflow_id: None,
            },
            remote_run_id: Some(self.remote_run_id.clone()),
        })
    }

    fn cancel(&self, token: &str) -> tamma_workflows::Result<Advance> {
        Ok(Advance {
            token: token.to_owned(),
            decision: ReqDecision::Halt {
                code: "cancelled".into(),
                message: "Cancelled.".into(),
            },
            remote_run_id: Some(self.remote_run_id.clone()),
        })
    }

    fn active(&self, _thread_id: Option<&str>) -> tamma_workflows::Result<Option<Vec<ActiveRun>>> {
        Ok(Some(vec![ActiveRun {
            remote_run_id: self.remote_run_id.clone(),
            workflow_id: self.workflow_id().into(),
            stage_id: "approve".into(),
            stage_label: "Approve".into(),
            waiting_for: "human".into(),
            wait: Some(self.wait.clone()),
            round: 1,
            thread_id: Some("thread-1".into()),
            updated_at_ms: 1_700_000_000_000,
        }]))
    }
}

fn open_with_brain(
    h: &Harness,
    backend: &Arc<RecordingReqBackend>,
    model: &Arc<ScriptedModel>,
) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    wf.set_requirements_brain(backend.clone());
    wf
}

#[test]
fn shown_server_flow_question_never_auto_answers_after_level_raise_or_restart() {
    let h = Harness::new();
    let backend = RecordingReqBackend::new();
    let model = Arc::new(ScriptedModel);
    let wf = open_with_brain(&h, &backend, &model);
    // Dial 20 is below `doc.accept.acceptance_criteria` threshold -> card is shown to the person.
    dial(&wf, 20);
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Invoice export",
                "brief": "Add CSV export",
                "input": {"original_request": "Add CSV export"},
                "requirements": {"origin": "chat", "request_id": "msg-1"},
            }),
            "local:user",
        )
        .unwrap();
    let work_id = started["workflow_id"].as_str().unwrap().to_owned();
    let run_id = wf.requirements_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work_id)
        .and_then(|r| r["run_id"].as_str())
        .unwrap()
        .to_owned();
    let _ = wf.requirements_drive(&run_id).unwrap();
    assert!(
        backend.respond_calls.lock().unwrap().is_empty(),
        "must not auto-answer at dial 20"
    );

    // Raise dial to 100 and reconcile: because the wait was already shown to the person,
    // no automatic answer may be sent.
    dial(&wf, 100);
    wf.requirements_resume(json!({})).unwrap();
    assert!(
        backend.respond_calls.lock().unwrap().is_empty(),
        "raising automation level after showing card must never send an automatic answer"
    );

    // Simulate restart at dial 100 and reconcile again: STILL no automatic answer.
    drop(wf);
    let wf = open_with_brain(&h, &backend, &model);
    wf.requirements_resume(json!({})).unwrap();
    assert!(
        backend.respond_calls.lock().unwrap().is_empty(),
        "restarting at dial 100 after showing card must never send an automatic answer"
    );

    // Agent/Orchestrator principal attempting to answer via RPC must be refused.
    let orch_err = wf
        .requirements_respond(
            json!({
                "run_id": run_id,
                "wait_id": "w-approve-1",
                "choice": policy::CHOICE_APPROVE,
                "command_id": "cmd-orch-try",
            }),
            "agent:orchestrator",
        )
        .unwrap_err();
    assert!(
        orch_err.to_string().contains("Only the person"),
        "unexpected error: {orch_err}"
    );
    assert!(backend.respond_calls.lock().unwrap().is_empty());

    // Person's explicit approval is sent once, marked as `"person"`.
    wf.requirements_respond(
        json!({
            "run_id": run_id,
            "wait_id": "w-approve-1",
            "choice": policy::CHOICE_APPROVE,
            "command_id": "cmd-person-approve",
        }),
        "local:user",
    )
    .unwrap();
    let calls = backend.respond_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "w-approve-1");
    assert_eq!(calls[0].1, policy::CHOICE_APPROVE);
    assert_eq!(calls[0].2.as_deref(), Some("person"));
}
