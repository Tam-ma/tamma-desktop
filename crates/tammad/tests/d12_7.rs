//! P5–P7 through the local RPC boundary, with a real workflow database and no vendor key.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, confirm_test_command, Home};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use tamma_decide::{
    test_support::ScriptedEngine, DecisionEngine, DecisionMode, DecisionPoint, DecisionState,
    Evaluation, NotificationClass, NotificationState, RulesEngine,
};
use tamma_workflows::{
    documents::DocumentTypeKey as K,
    ports::{PortError, Scripted, ScriptedAgent},
};
use tammad::{Client, RunningDaemon};

#[derive(Debug)]
struct Decisions {
    modes: BTreeMap<String, DecisionMode>,
    script: ScriptedEngine,
}
impl DecisionEngine for Decisions {
    fn configure(&self, p: &mut DecisionPoint) {
        p.mode = self.modes.get(&p.id).copied().unwrap_or_default();
    }
    fn evaluate(&self, p: &DecisionPoint, state: &DecisionState) -> Evaluation {
        self.script.evaluate(p, state)
    }
}
fn decisions(modes: &[(&str, DecisionMode)], actions: &[(&str, &str)]) -> Arc<Decisions> {
    Arc::new(Decisions {
        modes: modes.iter().map(|(id, m)| (id.to_string(), *m)).collect(),
        script: ScriptedEngine::new(actions.iter().map(|(id, action)| {
            let mut e = RulesEngine.evaluate(
                &DecisionPoint::new(*id),
                &DecisionState::Notification(NotificationState {
                    event_class: NotificationClass::Finished,
                }),
            );
            e.chosen_action = action.to_string();
            e
        })),
    })
}
async fn start(home: &Home, d: Arc<Decisions>, agent: Arc<ScriptedAgent>) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = agent;
    cfg.decision_engine = Some(d);
    cfg.schedule_tick = None;
    tammad::start(cfg).await.unwrap()
}
async fn call(c: &mut Client, m: &str, p: Value) -> Value {
    c.call(m, p).await.unwrap_or_else(|e| panic!("{m}: {e}"))
}
fn request(flow: &str) -> Value {
    json!({"definition_id":flow,"issue_id":"D12-7","project_id":"proj","wait":true})
}
fn failure(code: &str, unknown: bool) -> Scripted {
    Scripted::Fail(PortError {
        reason: Some(code.into()),
        retryable: true,
        outcome_unknown: unknown,
        message: "The original reason.".into(),
        data: None,
    })
}

#[tokio::test]
async fn reviews_keep_the_reviewers_vote() {
    for (verdict, action, mode, rounds) in [
        ("approve", "accept_nits", DecisionMode::Act, 1),
        // A review whose only issues are minor or nits approves, whatever its verdict: the
        // nits are follow-ups, never another round.
        ("request_changes", "accept_nits", DecisionMode::Act, 1),
        ("approve", "review_again", DecisionMode::Act, 2),
        ("approve", "review_again", DecisionMode::Observe, 1),
    ] {
        let home = Home::new();
        let d = decisions(&[("P5", mode)], &[("P5", action)]);
        let agent = ScriptedAgent::new();
        agent.push(K::Review,Scripted::Review { verdict: verdict.into(), issues:vec![json!({
            "id":"style-1","severity":"nit","category":"style","description":"Rename a heading.","proposedAction":"Use a shorter heading."
        })]});
        let daemon = start(&home, d.clone(), agent.clone()).await;
        let mut c = client(&daemon).await;
        call(&mut c, "governance.dial.set", json!({"value":100})).await;
        let wf = call(&mut c, "workflow.start", request("adl.plan")).await;
        common::assert_ended(&wf);
        assert_eq!(
            agent
                .calls()
                .iter()
                .filter(|r| r.document_type == K::Review)
                .count(),
            rounds
        );
        d.script.assert_exhausted();
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn retries_once_only_for_a_known_transient_outcome() {
    for (code, unknown, failures, mode, attempts, status) in [
        ("unavailable", false, 1, DecisionMode::Act, 2, "completed"),
        ("rate_limited", false, 2, DecisionMode::Act, 2, "failed"),
        ("auth_expired", false, 1, DecisionMode::Act, 1, "failed"),
        ("cancelled", false, 1, DecisionMode::Act, 1, "failed"),
        ("unavailable", true, 1, DecisionMode::Act, 1, "failed"),
        ("unavailable", false, 1, DecisionMode::Observe, 1, "failed"),
    ] {
        let home = Home::new();
        let d = decisions(&[("P6", mode)], &vec![("P6", "retry_once"); failures]);
        let agent = ScriptedAgent::new();
        for _ in 0..failures {
            agent.push(K::TriageDecision, failure(code, unknown));
        }
        let daemon = start(&home, d.clone(), agent.clone()).await;
        let mut c = client(&daemon).await;
        call(&mut c, "governance.dial.set", json!({"value":100})).await;
        let wf = call(&mut c, "workflow.start", request("adl.triage")).await;
        if status == "completed" {
            common::assert_ended(&wf);
        } else {
            assert_eq!(wf["status"], status, "{wf}");
        }
        if status == "failed" {
            assert_eq!(wf["escalation"]["code"], code);
            assert!(wf["escalation"]["message"]
                .as_str()
                .unwrap()
                .contains("The original reason."));
        }
        assert_eq!(agent.calls().len(), attempts);
        d.script.assert_exhausted();
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn a_reserved_retry_survives_restart() {
    let home = Home::new();
    let agent = ScriptedAgent::new();
    agent.push(K::TriageDecision, failure("unavailable", false));
    agent.push(K::TriageDecision, failure("unavailable", false));
    let d = decisions(
        &[("P6", DecisionMode::Act)],
        &[("P6", "retry_once"), ("P6", "retry_once")],
    );
    let mut cfg = home.config();
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = agent.clone();
    cfg.decision_engine = Some(d.clone());
    cfg.workflows.faults.arm("workflow.retry.after_marker", 1);
    let first = tammad::start(cfg).await.unwrap();
    let mut c = client(&first).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let _ = c.call("workflow.start", request("adl.triage")).await;
    let workflows = call(&mut c, "workflow.list", json!({})).await;
    let id = workflows["workflows"][0]["workflow_id"].clone();
    assert_eq!(agent.calls().len(), 1);
    first.shutdown().await;
    let second = start(&home, d.clone(), agent.clone()).await;
    let mut c = client(&second).await;
    tokio::time::timeout(common::WAIT, async {
        loop {
            let wf = call(&mut c, "workflow.status", json!({"workflow_id":id})).await;
            if wf["status"] == "failed" {
                assert_eq!(wf["escalation"]["code"], "unavailable");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(agent.calls().len(), 2);
    d.script.assert_exhausted();
    second.shutdown().await;
}

#[tokio::test]
async fn user_can_resume_a_failed_operation_from_its_task() {
    let home = Home::new();
    let agent = ScriptedAgent::new();
    agent.push(K::TriageDecision, failure("auth_expired", false));
    let d = decisions(&[("P6", DecisionMode::Act)], &[("P6", "ask")]);
    let daemon = start(&home, d.clone(), agent.clone()).await;
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let wf = call(&mut c, "workflow.start", request("adl.triage")).await;
    assert_eq!(wf["status"], "waiting");
    let task = call(
        &mut c,
        "task.inbox",
        json!({"workflow_id":wf["workflow_id"]}),
    )
    .await["tasks"][0]
        .clone();
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("The original reason."));
    let response = call(&mut c,"task.respond",json!({"command_id":tamma_core::CommandId::generate(),
        "task_id":task["task_id"],"expected_revision":task["revision"],"response":"request_revision","feedback":"Signed in again."})).await;
    common::assert_run_ended(&mut c, &response["workflow"]["workflow_id"]).await;
    assert_eq!(agent.calls().len(), 2);
    d.script.assert_exhausted();
    daemon.shutdown().await;
}

#[tokio::test]
async fn duplicate_events_reuse_a_decision_and_approval_always_notifies() {
    for mode in [DecisionMode::Act, DecisionMode::Recommend] {
        let home = Home::new();
        let d = decisions(&[("P7", mode)], &[("P7", "quiet"), ("P7", "quiet")]);
        let daemon = start(&home, d.clone(), ScriptedAgent::new()).await;
        let mut c = client(&daemon).await;
        let events = json!([
            {"type":"THREAD.TURN.COMPLETED","payload":{"threadId":"thread"}},
            {"type":"THREAD.STATE.CHANGED","payload":{"threadId":"thread","to":"waiting_for_approval"}},
            {"type":tamma_decide::DECISION_EVENT_TYPE,"payload":{}}
        ]);
        let receipt = call(
            &mut c,
            "command.submit",
            common::submit_params(tamma_core::CommandId::generate(), events),
        )
        .await;
        let first = receipt["receipt"]["first_seq"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        let page = call(
            &mut c,
            "events.replay",
            json!({"after_seq":(first-1).to_string(),"limit":3}),
        )
        .await;
        for (i, event) in page["events"].as_array().unwrap().iter().enumerate() {
            let p = json!({"event_id":event["event_id"],"seq":event["seq"]});
            for _ in 0..2 {
                let answer = call(&mut c, "notification.decide", p.clone()).await;
                assert_eq!(
                    answer["action"],
                    if i == 0 && mode == DecisionMode::Act {
                        "quiet"
                    } else {
                        "baseline"
                    }
                );
            }
        }
        d.script.assert_exhausted();
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn mixed_run_retries_a_turn_but_only_observes_the_review() {
    let home = Home::new();
    let agent = ScriptedAgent::new();
    agent.push(K::Findings, failure("rate_limited", false));
    agent.push(K::Review,Scripted::Review {
        verdict:"approve".into(),issues:vec![json!({"id":"n","severity":"nit","category":"style","description":"Shorten the label.","proposedAction":"Rename it."})]
    });
    let d = decisions(
        &[("P5", DecisionMode::Observe), ("P6", DecisionMode::Act)],
        &[("P6", "retry_once"), ("P5", "review_again")],
    );
    let daemon = start(&home, d.clone(), agent.clone()).await;
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let wf = call(&mut c, "workflow.start", request("adl.plan")).await;
    common::assert_ended(&wf);
    assert_eq!(
        agent
            .calls()
            .iter()
            .filter(|r| r.document_type == K::Review)
            .count(),
        1
    );
    d.script.assert_exhausted();
    daemon.shutdown().await;
}

#[tokio::test]
async fn exhausted_diff_review_retry_archives_the_worktree_once() {
    use tamma_workflows::ports::{ImplementPhase, ScriptedImplementer, ScriptedRunner};

    let home = Home::new();
    let repo = home.dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &[
            "commit",
            "--allow-empty",
            "--no-verify",
            "-qm",
            "Initial commit",
        ],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let d = decisions(&[("P6", DecisionMode::Act)], &[("P6", "retry_once"); 2]);
    let agent = ScriptedAgent::new();
    agent.push(
        K::Review,
        Scripted::Review {
            verdict: "approve".into(),
            issues: vec![],
        },
    );
    for _ in 0..2 {
        agent.push(K::Review, failure("unavailable", false));
    }
    let implementer = ScriptedImplementer::new();
    implementer.on(ImplementPhase::Green, &[("answer.txt", "42\n")]);
    let runner = ScriptedRunner::new();
    runner.outcomes(&[false, true]);
    let mut cfg = home.config();
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = agent.clone();
    cfg.workflows.ports.implementer = implementer;
    cfg.workflows.ports.runner = runner;
    cfg.decision_engine = Some(d.clone());
    cfg.schedule_tick = None;
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    confirm_test_command(&mut c, &repo, &["make", "test"]).await;
    let mut params = request("adl.issue-to-pr");
    params["repo_path"] = json!(repo);
    let wf = call(&mut c, "workflow.start", params).await;
    assert_eq!(wf["status"], "failed", "{wf}");
    assert_eq!(wf["escalation"]["stage_id"], "diff_review");
    assert_eq!(wf["escalation"]["code"], "unavailable");
    let attempts: Vec<_> = agent
        .calls()
        .into_iter()
        .filter(|r| r.action == "review-diff")
        .collect();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].op_id, attempts[1].op_id);
    let archived = &wf["escalation"]["archived_worktree"];
    assert!(!std::path::Path::new(archived["worktree_path"].as_str().unwrap()).exists());
    let page = call(
        &mut c,
        "events.replay",
        json!({"types":["CHECKPOINT.CAPTURE.SUCCEEDED"]}),
    )
    .await;
    let failures: Vec<_> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["payload"])
        .filter(|p| p["label"] == "Failed run")
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0]["checkpoint_id"],
        wf["escalation"]["checkpoint_id"]
    );
    let snapshot = failures[0]["after"]["commit"].as_str().unwrap();
    let saved = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["show", &format!("{snapshot}:answer.txt")])
        .output()
        .unwrap();
    assert!(saved.status.success());
    assert_eq!(saved.stdout, b"42\n");
    d.script.assert_exhausted();
    daemon.shutdown().await;
}
