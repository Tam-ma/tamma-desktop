//! A workflow step's agent never puts itself to sleep (supervisor's ruling).
//!
//! In a step turn (`ReadPolicy::workflow_step`), a sleep, wake-up or schedule tool
//! (`schedule.create`: Claude Code's `ScheduleWakeup` and `CronCreate`, Tamma's
//! `tamma_wake_schedule`) is refused by rule at every dial: no person card, no model call, and
//! the agent is told to run the command in the foreground and wait on its exit. The
//! Orchestrator's chat and a person's own turn still schedule as the dial lets them.
use super::*;
use crate::orchestrator_judge::{ApprovalJudge, JudgeReply, JudgeRequest};

/// The guidance the agent reads.
const GUIDANCE: &str =
    "Do not sleep or schedule a wakeup in a workflow step; run the command in the foreground and wait on its exit.";

/// A judge that only counts: no ask here may reach it.
#[derive(Default)]
struct CountingJudge(Mutex<usize>);

impl ApprovalJudge for CountingJudge {
    fn judge(
        &self,
        _request: &JudgeRequest,
        _stopped: &dyn Fn() -> bool,
    ) -> Result<JudgeReply, String> {
        *self.0.lock().unwrap() += 1;
        Err("no judge call is expected".into())
    }
    fn cancel(&self, _key: &str) {}
}

/// Claude Code's wake-up tools and Tamma's own, as each harness names them.
fn wake_tools() -> Vec<ApprovalRequest> {
    [
        (
            "ScheduleWakeup",
            json!({"delaySeconds": 600, "prompt": "check the build", "reason": "waiting on CI"}),
        ),
        (
            "CronCreate",
            json!({"cron": "*/5 * * * *", "prompt": "check the build"}),
        ),
        (
            "mcp__tamma__tamma_wake_schedule",
            json!({"in_seconds": 600, "note": "check the build"}),
        ),
    ]
    .into_iter()
    .map(|(name, input)| ApprovalRequest {
        request_id: format!("wake-{name}"),
        tool_name: name.into(),
        input,
        tool_use_id: Some(format!("call-{name}")),
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    })
    .collect()
}

impl Run {
    /// A live turn at `dial`: a workflow step's (`step`), or the Orchestrator's chat turn.
    fn sleep_turn(
        &self,
        workflow: &str,
        dial: u8,
        step: bool,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        if step {
            spec.role = Some("implementer".into());
            spec.stage_id = Some("implement".into());
            spec.phase = Some("implement".into());
        } else {
            spec.role = Some(crate::hub::ORCHESTRATOR_ROLE.into());
        }
        spec.cwd = Some(self.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial,
            worktree_edits: step,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            workflow_step: step,
            ..Default::default()
        };
        let (turn, exec) = self
            .registry
            .register(
                self.engine.clone(),
                &spec,
                step.then(|| format!("{workflow}:implement")).as_deref(),
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap();
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }

    /// The `ACT.TOOL.STARTED` recorded for `call`.
    fn tool_started(&self, call: &str) -> Value {
        self.stored
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| {
                e.event_type == tamma_core::act_events::TOOL_STARTED
                    && e.payload["toolCallId"] == call
            })
            .map(|e| e.payload.clone())
            .expect("ACT.TOOL.STARTED")
    }
}

/// `ScheduleWakeup`, `CronCreate` and `tamma_wake_schedule` in a step turn are refused by rule
/// at every dial, even 100 (and at 30, where `schedule.create`'s 40 would otherwise ask the
/// person): the exact foreground-wait guidance, no card, no model or judge call, and the turn
/// goes on.
#[test]
fn a_step_turn_s_wake_up_is_refused_by_rule_at_every_dial_with_the_foreground_guidance() {
    let counter = Arc::new(CountsModelCalls::default());
    let judge = Arc::new(CountingJudge::default());
    for dial in [30, 75, 100] {
        let run = Run::with_engine(counter.clone());
        run.registry
            .set_approval_judge(judge.clone(), Duration::from_secs(1));
        for req in wake_tools() {
            let name = req.tool_name.clone();
            let (turn, exec) = run.sleep_turn(&format!("wf-sleep-{dial}-{name}"), dial, true);
            let started = Instant::now();
            let ApprovalDecision::Deny { reason } = exec.decide(&req) else {
                panic!("{name} at dial {dial} was not refused");
            };
            assert!(started.elapsed() < Duration::from_secs(1), "{name}");
            assert!(reason.contains(GUIDANCE), "{name} at {dial}: {reason}");
            assert_eq!(reason, WORKFLOW_SLEEP_REFUSAL, "{name}");
            assert!(!carded(&turn, &req.request_id), "{name} at {dial}: a card");
            assert_eq!(turn.lock().status, LiveTurnStatus::Running, "{name}");
            let a = run.audits().pop().unwrap();
            assert_eq!(a["actionId"], "schedule.create", "{name}: {a}");
            assert_eq!(a["decider"], "rules", "{name}: {a}");
            assert_eq!(a["outcome"], "refuse", "{name}: {a}");
            assert_eq!(a["escalate"], false, "{name}: {a}");
            assert_eq!(a["reasonCode"], "policy_disabled", "{name}: {a}");
            assert!(a.get("routing").is_none(), "{name}: {a}");
            // The act events say the rules refused it: no person was asked.
            exec.sink.on_event(TurnEvent::ToolCallStarted {
                call_id: req.tool_use_id.clone().unwrap(),
                name: name.clone(),
                input: req.input.clone(),
                tool_set: req.tool_set,
            });
            let act = run.tool_started(req.tool_use_id.as_deref().unwrap());
            assert_eq!(act["decision"], "denied", "{name}: {act}");
            assert_eq!(act["actionId"], "schedule.create", "{name}: {act}");
        }
        assert!(
            !run.stored
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.event_type == crate::events::APPROVAL_REQUESTED),
            "a person was asked at dial {dial}"
        );
    }
    assert_eq!(counter.calls(), 0, "a model was asked");
    assert_eq!(*judge.0.lock().unwrap(), 0, "the judge was asked");
}

/// Only the wake-up tools: the step's other schedule reads and its foreground waits run as the
/// rules have them.
#[test]
fn a_step_turn_still_lists_schedules_and_waits_in_the_foreground() {
    let run = Run::new();
    let (_turn, exec) = run.sleep_turn("wf-sleep-other", 75, true);
    let list = ApprovalRequest {
        request_id: "cron-list".into(),
        tool_name: "CronList".into(),
        input: json!({}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    assert_eq!(exec.decide(&list), ApprovalDecision::AllowOnce);
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        workflow_step: true,
        ..Default::default()
    };
    // A foreground wait is what the guidance asks for: never this rule's to refuse.
    for command in ["sleep 30 && npm test", "npm test"] {
        assert!(!policy.sleep_refused(&bash("fg", command)), "{command}");
    }
    assert!(!policy.sleep_refused(&list));
    for req in wake_tools() {
        assert!(policy.sleep_refused(&req), "{}", req.tool_name);
        assert!(policy.refused(None, &req), "{}", req.tool_name);
    }
}

/// The Orchestrator's chat (no workflow step) still schedules a wake-up as the dial lets it:
/// at 75 the rules run `schedule.create` (40) outright; at 30 it is above the dial and the
/// person answers.
#[test]
fn outside_a_workflow_step_a_wake_up_follows_the_dial() {
    let run = Run::new();
    for req in wake_tools() {
        let name = req.tool_name.clone();
        let (turn, exec) = run.sleep_turn(&format!("wf-chat-75-{name}"), 75, false);
        assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce, "{name}");
        assert!(!carded(&turn, &req.request_id), "{name}");
        let a = run.audits().pop().unwrap();
        assert_eq!(a["actionId"], "schedule.create", "{name}: {a}");
        assert_eq!(a["decider"], "rules", "{name}: {a}");
        assert_eq!(a["outcome"], "proceed", "{name}: {a}");

        let (turn, exec) = run.sleep_turn(&format!("wf-chat-30-{name}"), 30, false);
        exec.sink
            .on_event(TurnEvent::ApprovalRequested(req.clone()));
        assert!(carded(&turn, &req.request_id), "{name}: no card at dial 30");
        let a = run.audits().pop().unwrap();
        assert_eq!(a["actionId"], "schedule.create", "{name}: {a}");
        assert_eq!(a["routing"]["to"], "person", "{name}: {a}");
        assert_eq!(a["routing"]["rule"], "above_dial", "{name}: {a}");
    }
    // Without the flag, nothing refuses it.
    let chat = crate::approvals::ReadPolicy {
        dial: 75,
        ..Default::default()
    };
    assert!(wake_tools().iter().all(|r| !chat.sleep_refused(r)));
}
